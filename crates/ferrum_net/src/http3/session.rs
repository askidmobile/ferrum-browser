//! Single-owner UDP worker. Requests and replies are independent streams.
//! A failure after a stream is opened is never retried over TCP.
use super::{
    Job, Reply,
    connection::Connection,
    framing::{Control, Fragment, Response},
    qpack,
    wire::*,
};
use crate::http1::MAX_HEADER_BYTES;
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};

const MAX_ACTIVE: usize = 12;
const MAX_BUFFERED: u64 = 128 * 1024 * 1024;
const MAX_WIRE: u64 = crate::http::MAX_RESPONSE_BODY_BYTES as u64 + 4 * 1024 * 1024;
const CANCELLED: u64 = 0x10c;
const MAX_JOBS: u64 = 256;

struct Pending {
    job: Job,
    outgoing: Vec<u8>,
    body_start: usize,
    offset: usize,
    response: Response,
}
struct Session {
    conn: Connection,
    control: Control,
    streams: BTreeMap<u64, Pending>,
    open: Arc<AtomicBool>,
    jobs: Receiver<Job>,
    last: Instant,
}
impl Connection {
    fn send_stream(&mut self, id: u64, off: u64, bytes: &[u8], fin: bool) {
        let mut out = values(&[if fin { 15 } else { 14 }, id, off, bytes.len() as u64]);
        out.extend_from_slice(bytes);
        self.sent += bytes.len() as u64;
        if id % 4 == 0 {
            self.send_offsets.insert(id, Some(off + bytes.len() as u64));
        }
        self.queue(out);
    }
    pub fn initialize(&mut self, deadline: Instant) -> Res<()> {
        let mut control = vec![0];
        control.extend(frame(
            4,
            &values(&[
                1,
                qpack::ADVERTISED_TABLE_CAPACITY,
                7,
                0,
                6,
                MAX_HEADER_BYTES as u64,
            ]),
        ));
        while self.limits.uni_count < 3
            || self.limits.count == 0
            || self.limits.connection < control.len() as u64 + 2
            || self.limits.uni < control.len() as u64
        {
            self.progress(deadline)?;
        }
        self.send_stream(2, 0, &control, false);
        self.send_stream(6, 0, &[2], false);
        self.send_stream(10, 0, &[3], false);
        self.flush()
    }
}
impl Session {
    fn poll(&mut self) -> Res<()> {
        let c = &mut self.conn;
        for (&id, stream) in &mut c.received {
            if id % 4 == 3 {
                let done = stream.done() || stream.reset.is_some();
                self.control.parse(id, &mut stream.ready, done)?;
            }
        }
        if self.control.goaway.is_some() {
            c.accepting = false;
            self.open.store(false, Ordering::Release);
        }
        let now = Instant::now();
        let mut complete = Vec::new();
        let mut buffered = 0;
        for (&id, pending) in &mut self.streams {
            let mut error = None;
            if self.control.goaway.is_some_and(|first| id >= first) {
                error = Some("Peer refused HTTP/3 request via GOAWAY".to_owned());
            } else if pending.job.tx.abandoned() {
                error = Some("HTTP/3 download cancelled".to_owned());
            } else if now >= pending.job.deadline {
                error = Some("HTTP/3 response timeout".to_owned());
            } else if let Some(stream) = c.received.get_mut(&id) {
                if let Some(code) = stream.reset {
                    error = Some(format!("Peer reset HTTP/3 stream {id} ({code:#x})"));
                } else if stream.highest > MAX_WIRE || buffered + stream.highest > MAX_BUFFERED {
                    error = Some("HTTP/3 response limit".to_owned());
                } else {
                    let fin = stream.done();
                    let job = &mut pending.job;
                    let reply =
                        pending
                            .response
                            .parse(&mut stream.ready, &job.method, fin, |part| match part {
                                Fragment::Headers(head) => {
                                    job.tx.headers(head, &job.method, Some(c.bits))
                                }
                                Fragment::Body(body) => job.tx.data(body),
                            });
                    if let Ok(Some((head, body))) = reply {
                        pending.job.tx.send(Reply::Complete(head, body, c.bits));
                        complete.push(id);
                        if pending.offset < pending.outgoing.len() {
                            c.stop_upload(id, 0x100);
                        }
                    } else if let Err(e) = reply {
                        error = Some(e)
                    } else {
                        buffered += stream.highest;
                    }
                }
            }
            if let Some(e) = error {
                pending.job.tx.send(Reply::Failed(e));
                c.cancel(id, CANCELLED);
                complete.push(id);
            }
        }
        for id in complete {
            self.streams.remove(&id);
            c.max_send.remove(&id);
            if let Some(stream) = c.received.get_mut(&id) {
                stream.discard();
            }
            self.last = Instant::now();
        }
        Ok(())
    }
    fn submit(&mut self) -> Res<()> {
        let c = &mut self.conn;
        if !self.open.load(Ordering::Acquire) || c.next_request / 4 >= MAX_JOBS {
            c.accepting = false;
        }
        while c.accepting && self.streams.len() < MAX_ACTIVE && c.next_request / 4 < c.limits.count
        {
            let mut job = match self.jobs.try_recv() {
                Ok(job) => job,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    c.accepting = false;
                    break;
                }
            };
            if job.tx.abandoned() {
                continue;
            }
            if Instant::now() >= job.deadline {
                job.tx.send(Reply::Failed("HTTP/3 queue timeout".into()));
                continue;
            }
            let headers =
                match qpack::encode(&job.fields, self.control.limit.unwrap_or(MAX_HEADER_BYTES)) {
                    Ok(h) => h,
                    Err(e) => {
                        job.tx.send(Reply::Failed(e));
                        continue;
                    }
                };
            let body_length = job.payload.len();
            let mut outgoing = frame(1, &headers);
            if !job.payload.is_empty() {
                put(&mut outgoing, 0);
                put(&mut outgoing, job.payload.len() as u64);
                outgoing.append(&mut job.payload);
            }
            let id = c.next_request;
            c.next_request += 4;
            self.streams.insert(
                id,
                Pending {
                    job,
                    body_start: outgoing.len() - body_length,
                    outgoing,
                    offset: 0,
                    response: Response::default(),
                },
            );
        }
        for (&id, p) in &mut self.streams {
            if p.offset == p.outgoing.len() || c.send_offsets.get(&id) == Some(&None) {
                continue;
            }
            let max = c
                .max_send
                .get(&id)
                .copied()
                .unwrap_or(0)
                .max(c.limits.stream);
            // Keep at most a few packets per stream ready at once so a
            // large upload cannot monopolize the send queue.
            for _ in 0..4 {
                if c.queued() >= 96 || p.offset >= p.outgoing.len() {
                    break;
                }
                let left = c
                    .limits
                    .connection
                    .saturating_sub(c.sent)
                    .min(max.saturating_sub(p.offset as u64));
                if left == 0 {
                    break;
                }
                let end = (p.offset + left.min(960) as usize).min(p.outgoing.len());
                if p.offset == 0 {
                    p.job.tx.request();
                }
                c.send_stream(
                    id,
                    p.offset as u64,
                    &p.outgoing[p.offset..end],
                    end == p.outgoing.len(),
                );
                p.offset = end;
                if end >= p.body_start {
                    p.job.tx.upload(end - p.body_start)
                }
            }
        }
        Ok(())
    }
    fn run(&mut self) -> Res<()> {
        let idle = match self.conn.limits.idle {
            0 => Duration::from_secs(15),
            n => Duration::from_millis((n / 2).clamp(200, 15000)),
        };
        loop {
            self.poll()?;
            self.submit()?;
            if self.streams.is_empty() && (!self.conn.accepting || self.last.elapsed() > idle) {
                return Ok(());
            }
            // The next poll cancels only the stream whose deadline
            // expired. Never let that deadline tear down the connection.
            let deadline = Instant::now() + idle;
            self.conn.progress(deadline)?;
        }
    }
}

pub(super) fn drive(conn: Connection, jobs: Receiver<Job>, open: Arc<AtomicBool>) {
    let mut session = Session {
        conn,
        jobs,
        streams: BTreeMap::new(),
        open,
        last: Instant::now(),
        control: Control::default(),
    };
    let result = session.run();
    session.open.store(false, Ordering::Release);
    let err = result
        .err()
        .unwrap_or_else(|| "HTTP/3 connection ended".into());
    for pending in session.streams.into_values() {
        pending.job.tx.send(Reply::Failed(err.clone()));
    }
    for job in session.jobs.try_iter() {
        job.tx.send(Reply::NotSent(err.clone()));
    }
}
