//! Bridge the single-owner HTTP/2 and HTTP/3 sessions to their individual
//! request workers. The session must never block on a tab's IPC pipe.
//!
//! One producer per stream. Keep at most 32 fragment copies queued; if the
//! consumer falls behind, the unsent suffix stays in the bounded HTTP body.
//! A subsequent DATA frame or the final reply delivers that suffix in order.
use super::{Head, HttpClient, HttpRequest, HttpResponse, eligible};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
    mpsc,
};
use std::time::Instant;

const WINDOW: usize = 32;
const BLOCK: usize = 64 * 1024;
enum Event<T> {
    Headers(Head, Option<usize>),
    Uploaded(usize),
    Bytes(Vec<u8>),
    Done(T),
}
pub(crate) struct Sender<T> {
    clock: crate::timing::Clock,
    tx: mpsc::Sender<Event<T>>,
    queued: Arc<AtomicUsize>,
    interested: bool,
    upload: Option<(usize, usize, Instant)>,
    offset: Option<usize>,
}
pub(crate) struct Reply<T> {
    rx: mpsc::Receiver<Event<T>>,
    queued: Arc<AtomicUsize>,
}

pub(crate) fn channel<T>(req: &HttpRequest) -> (Sender<T>, Reply<T>) {
    let (tx, rx) = mpsc::channel();
    let queued = Arc::new(AtomicUsize::new(0));
    (
        Sender {
            clock: req.clock.clone(),
            tx,
            queued: queued.clone(),
            interested: req.progress.is_some(),
            upload: req
                .body
                .as_ref()
                .filter(|_| req.progress.is_some() && req.track_upload)
                .map(|body| (body.len(), 0, Instant::now())),
            offset: None,
        },
        Reply { rx, queued },
    )
}

impl<T> Sender<T> {
    pub fn request(&self) {
        self.clock.request();
    }
    pub fn abandoned(&self) -> bool {
        Arc::strong_count(&self.queued) == 1
    }
    pub fn upload(&mut self, n: usize) {
        let Some((total, last, when)) = self.upload else {
            return;
        };
        if n == total || (n > last && when.elapsed() >= std::time::Duration::from_millis(50)) {
            self.upload = (n != total).then(|| (total, n, Instant::now()));
            let _ = self.tx.send(Event::Uploaded(n));
        }
    }
    pub fn headers(&mut self, head: &Head, method: &str, bits: Option<usize>) {
        self.clock.headers();
        if self.interested && eligible(head, method) {
            self.offset = Some(0);
            let _ = self.tx.send(Event::Headers(head.clone(), bits));
        }
    }
    pub fn data(&mut self, body: &[u8]) {
        let Some(offset) = &mut self.offset else {
            return;
        };
        while *offset < body.len() && self.queued.load(Ordering::Relaxed) < WINDOW {
            let end = (*offset + BLOCK).min(body.len());
            self.queued.fetch_add(1, Ordering::Relaxed);
            if self
                .tx
                .send(Event::Bytes(body[*offset..end].to_vec()))
                .is_err()
            {
                break;
            }
            *offset = end;
        }
    }
    pub fn send(&self, reply: T) {
        let _ = self.tx.send(Event::Done(reply));
    }
}
impl<T> Reply<T> {
    pub fn wait(
        self,
        client: &HttpClient,
        req: &HttpRequest,
        tls: Option<&str>,
        start: Instant,
        deadline: Instant,
        disconnected: &'static str,
    ) -> Result<(T, usize), String> {
        let mut observer = None;
        let mut sent = 0;
        let mut pending = None;
        let cancellable = client.request_lifetime(req).is_some();
        loop {
            if cancellable && client.request_cancelled(req) {
                // Dropping this receiver abandons just its stream. The
                // connection owner performs HTTP/2 or HTTP/3 cancellation.
                return Err("Request cancelled".into());
            }
            let event = if let Some(event) = pending.take() {
                event
            } else {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let wait = if cancellable {
                    remaining.min(crate::resolver::RESPONSE_CANCEL_CHECK)
                } else {
                    remaining
                };
                match self.rx.recv_timeout(wait) {
                    Ok(event) => event,
                    Err(mpsc::RecvTimeoutError::Timeout) if wait < remaining => continue,
                    Err(_) => return Err(disconnected.into()),
                }
            };
            match event {
                Event::Uploaded(n) => {
                    if let Some(progress) = &req.progress {
                        progress.uploaded(n)?
                    }
                }
                Event::Headers(head, bits) => {
                    let summary = bits.map(|size| format!("TLS 1.3 ({size}-bit)"));
                    observer =
                        client.begin_download(req, &head, summary.as_deref().or(tls), start)?;
                }
                Event::Bytes(mut data) => {
                    self.queued.fetch_sub(1, Ordering::Relaxed);
                    // Merge only fragments already available, never wait for
                    // a minimum size. An application may be waiting for one
                    // byte before it lets the server continue the stream.
                    while data.len() < BLOCK {
                        match self.rx.try_recv() {
                            Ok(Event::Bytes(next)) if data.len() + next.len() <= BLOCK => {
                                self.queued.fetch_sub(1, Ordering::Relaxed);
                                data.extend_from_slice(&next);
                            }
                            Ok(event) => {
                                pending = Some(event);
                                break;
                            }
                            Err(_) => break,
                        }
                    }
                    if let Some(progress) = observer {
                        sent += data.len();
                        progress.owned_bytes(data)?;
                    }
                }
                Event::Done(value) => return Ok((value, sent)),
            }
        }
    }
}

impl HttpClient {
    pub(crate) fn finish_multiplexed(
        &self,
        req: &HttpRequest,
        head: Head,
        raw: Vec<u8>,
        tls: Option<String>,
        start: Instant,
        sent: usize,
    ) -> Result<HttpResponse, String> {
        if let Some(progress) = &req.progress
            && progress.started()
        {
            progress.bytes(raw.get(sent..).ok_or("Invalid network stream offset")?)?;
            let decoded = progress.finish()?;
            return self.finish_response_decoded(req, head, decoded, raw.len(), tls, start);
        }
        self.finish_response(req, head, raw, tls, start)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HttpVersion, Url};

    #[test]
    fn http2_response_accept_ch_is_recorded_and_sent_on_followup_request() {
        let client = HttpClient::new();
        let req = HttpRequest::get(Url::parse("https://h2.example/page").unwrap());

        let head = Head {
            version: HttpVersion::Http2,
            status: 200,
            reason: "OK".to_owned(),
            fields: vec![(
                "Accept-CH".to_owned(),
                "Downlink, Sec-CH-Prefers-Color-Scheme".to_owned(),
            )],
        };
        let response = client
            .finish_multiplexed(&req, head, b"ok".to_vec(), None, Instant::now(), 0)
            .unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.version, Some(HttpVersion::Http2));

        let followup = client.request_fields(&req).unwrap();
        let hint = followup
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("sec-ch-prefers-color-scheme"))
            .map(|(_, v)| v.as_str());
        assert_eq!(hint, Some("dark"));

        client.set_dark_mode(false);
        let light = client.request_fields(&req).unwrap();
        let hint = light
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("sec-ch-prefers-color-scheme"))
            .map(|(_, v)| v.as_str());
        assert_eq!(hint, Some("light"));
    }
}
