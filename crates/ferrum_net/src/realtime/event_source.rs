//! HTML server-sent events. Feed partial bytes and dispatch on each empty
//! line, including when a CRLF, BOM or UTF-8 scalar crosses a read boundary.
use super::{Event, Request, Worker};
use crate::{
    CookieJar, Credentials, HttpClient, HttpRequest, HttpVersion, Url, http1,
    transport::Stream,
    web_request::{Destination, Policy},
};
use std::io::{self, BufReader, Read};
use std::time::{Duration, Instant};

const MAX_FIELD: usize = 1024 * 1024;
const MAX_EVENT: usize = 4 * 1024 * 1024;
const MAX_ID: usize = 8192;
#[derive(Default)]
struct Parser {
    line: Vec<u8>,
    started: bool,
    cr: bool,
    data: String,
    event: String,
    next_id: String,
}

struct Session {
    id: String,
    delay: Duration,
    url: Url,
}
impl Parser {
    fn push(
        &mut self,
        input: &[u8],
        session: &mut Session,
        origin: &str,
        mut emit: impl FnMut(Event) -> Result<(), String>,
    ) -> Result<(), String> {
        for &b in input {
            if self.cr && b == b'\n' {
                self.cr = false;
                continue;
            }
            self.cr = b == b'\r';
            if !self.cr && b != b'\n' {
                if self.line.len() >= MAX_FIELD {
                    return Err("EventSource line limit".into());
                }
                self.line.push(b);
                continue;
            }
            let line = String::from_utf8_lossy(&self.line);
            let line = if self.started {
                line.as_ref()
            } else {
                self.started = true;
                line.strip_prefix('\u{feff}').unwrap_or(&line)
            };
            if line.is_empty() {
                session.id.clone_from(&self.next_id);
                if !self.data.is_empty() {
                    self.data.pop();
                    let name = if self.event.is_empty() {
                        "message".into()
                    } else {
                        std::mem::take(&mut self.event)
                    };
                    emit(Event::Message {
                        event: name,
                        data: std::mem::take(&mut self.data),
                        id: session.id.clone(),
                        origin: origin.to_owned(),
                    })?;
                }
                self.event.clear();
            } else if !line.starts_with(':') {
                let (key, value) = line.split_once(':').unwrap_or((line, ""));
                let value = value.strip_prefix(' ').unwrap_or(value);
                match key {
                    "data" => {
                        if self.data.len() + value.len() + 1 > MAX_EVENT {
                            return Err("EventSource message limit".into());
                        }
                        self.data.push_str(value);
                        self.data.push('\n');
                    }
                    "event" => self.event = value.to_owned(),
                    "id" if !value.contains('\0') && value.len() <= MAX_ID => {
                        self.next_id = value.to_owned()
                    }
                    "retry"
                        if value.bytes().all(|b| b.is_ascii_digit())
                            && let Ok(ms) = value.parse::<u64>() =>
                    {
                        session.delay = Duration::from_millis(ms.clamp(100, 3_600_000));
                    }
                    _ => {}
                }
            }
            self.line.clear();
        }
        Ok(())
    }
}

// A blocked socket read is not guaranteed to be woken immediately by
// shutdown on another handle. Check cancellation underneath the HTTP line
// reader so an idle timeout can never discard a partial chunk size or CRLF.
struct Cancellable<'a, R> {
    reader: R,
    worker: &'a Worker,
}
impl<R: Read> Read for Cancellable<'_, R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let since = Instant::now();
        loop {
            if self.worker.stopped() {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "EventSource closed",
                ));
            }
            match self.reader.read(bytes) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) && since.elapsed() < Duration::from_secs(300) =>
                {
                    continue;
                }
                result => return result,
            }
        }
    }
}

enum Outcome {
    Retry,
    Stop,
}

fn receive(
    worker: &Worker,
    request: &Request,
    session: &mut Session,
    with_credentials: bool,
) -> Result<Outcome, String> {
    let credentials = if with_credentials {
        Credentials::Include
    } else {
        Credentials::SameOrigin
    };
    let policy = Policy {
        origin: &request.origin,
        csp: request.csp.as_ref(),
        credentials,
        destination: Destination::Connect,
    };
    let mut url = session.url.clone();
    let mut referrer = Some(request.origin.clone());
    let mut referrer_policy = worker.client.referrer_policy;
    for _ in 0..=worker.client.max_redirects {
        worker.upgrade(&mut url);
        if !matches!(url.scheme.as_str(), "http" | "https") || url.blocked_port() {
            return Ok(Outcome::Stop);
        }
        policy.check_url(&url)?;
        let mut req = HttpRequest::subresource_get(url.clone(), &request.origin);
        referrer = referrer.and_then(|r| referrer_policy.apply(&r, &url));
        req.referrer = referrer.clone();
        req.headers = vec![
            ("Accept".into(), "text/event-stream".into()),
            ("Accept-Encoding".into(), "identity".into()),
            ("Cache-Control".into(), "no-cache".into()),
        ];
        let cross = policy.cross_origin(&url);
        if cross {
            req.headers.push(("Origin".into(), policy.origin_value()));
        }
        if !session.id.is_empty() && crate::is_valid_header_value(&session.id) {
            req.headers
                .push(("Last-Event-ID".into(), session.id.clone()));
        }
        let anonymous;
        let client = if !with_credentials && cross {
            anonymous = HttpClient {
                cookies: CookieJar::new(),
                ..worker.client.clone()
            };
            &anonymous
        } else {
            &worker.client
        };
        let start = Instant::now();
        let partition = worker.client.cookies.for_request(&req).partition_key(&url);
        let Ok(tcp) = worker.tcp(&url) else {
            return Ok(Outcome::Retry);
        };
        let stream = Stream::connect_partitioned(&url, tcp, &partition)?;
        worker.check()?;
        let Ok((head, reader)) = client.send_h1_head(stream, &req, HttpVersion::Http11, false)
        else {
            return Ok(Outcome::Retry);
        };
        reader.get_ref().timeout(Duration::from_millis(250))?;
        let reader = BufReader::new(Cancellable { reader, worker });
        let body = http1::Body::new(reader, &head, "GET", u64::MAX).map_err(|e| e.to_string())?;
        let resp = client.finish_response(&req, head, Vec::new(), None, start)?;
        policy.check_cors(&resp)?;
        if matches!(resp.status, 301 | 302 | 303 | 307 | 308) {
            let Some(loc) = resp.header("location") else {
                return Ok(Outcome::Stop);
            };
            if let Some(p) = resp
                .header("referrer-policy")
                .and_then(crate::ReferrerPolicy::parse)
            {
                referrer_policy = p;
            }
            url = url.join(loc)?;
            if matches!(resp.status, 301 | 308) {
                session.url = url.clone();
            }
            continue;
        }
        if resp.status != 200
            || !resp.content_type().is_some_and(|v| {
                v.split(';')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .eq_ignore_ascii_case("text/event-stream")
            })
            || resp.headers.iter().any(|(k, v)| {
                k.eq_ignore_ascii_case("content-encoding") && !v.eq_ignore_ascii_case("identity")
            })
        {
            return Ok(Outcome::Stop);
        }
        worker.emit(Event::Open {
            protocol: String::new(),
        })?;
        let origin = url.origin();
        let mut parser = Parser {
            next_id: session.id.clone(),
            ..Default::default()
        };
        let mut body = body;
        let mut buf = [0u8; 8192];
        loop {
            worker.check()?;
            match body.read(&mut buf) {
                Ok(0) | Err(_) => return Ok(Outcome::Retry),
                Ok(n) => parser.push(&buf[..n], session, &origin, |ev| worker.emit(ev))?,
            }
        }
    }
    Ok(Outcome::Stop)
}

pub(super) fn run(
    worker: &Worker,
    request: &Request,
    with_credentials: bool,
) -> Result<(), String> {
    let mut session = Session {
        id: String::new(),
        delay: Duration::from_secs(3),
        url: request.url.clone(),
    };
    loop {
        worker.check()?;
        let outcome = receive(worker, request, &mut session, with_credentials)?;
        worker.release();
        match outcome {
            Outcome::Stop => return Err("Event stream closed".into()),
            Outcome::Retry => {
                worker.emit(Event::Retrying)?;
                match worker.commands.recv_timeout(session.delay) {
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    _ => return Ok(()),
                }
            }
        }
    }
}

#[test]
fn every_split_preserves_bom_utf8_crlf_event_name_and_id() {
    let input="\u{feff}: hello\rid: 7\nretry: 330\nevent: progress\r\ndata: текст\rdata:test\n\nid: bad\0data\ndata\n\ndata: unfinished".as_bytes();
    for at in 0..=input.len() {
        let mut session = Session {
            delay: Duration::ZERO,
            id: String::new(),
            url: Url::parse("http://localhost/").unwrap(),
        };
        let mut p = Parser::default();
        let mut output = Vec::new();
        for part in [&input[..at], &input[at..]] {
            p.push(part, &mut session, "http://localhost", |evt| {
                if let Event::Message {
                    event, data, id, ..
                } = evt
                {
                    output.push((event, data, id));
                }
                Ok(())
            })
            .unwrap();
        }
        assert_eq!(session.delay.as_millis(), 330);
        assert_eq!(
            output,
            [
                ("progress".into(), "текст\ntest".into(), "7".into()),
                ("message".into(), String::new(), "7".into())
            ]
        );
    }
}
