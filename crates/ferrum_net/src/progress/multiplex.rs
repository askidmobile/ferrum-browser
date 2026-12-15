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
        loop {
            let event = self
                .rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .map_err(|_| disconnected)?;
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
                Event::Bytes(data) => {
                    self.queued.fetch_sub(1, Ordering::Relaxed);
                    if let Some(progress) = observer {
                        progress.bytes(&data)?;
                        sent += data.len();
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
            return self.finish_response_decoded(req, head, decoded, tls, start);
        }
        self.finish_response(req, head, raw, tls, start)
    }
}
