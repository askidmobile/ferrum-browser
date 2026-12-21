//! An isolated renderer can ask for the current page's public snapshot.
//! It cannot select a controller, grant focus or assert a user gesture.
use super::{Network, Permissions, Url};
use ferrum_js::fullscreen::PermissionsPolicy;
use ferrum_platform::gamepad::{self, Reply, Request, SLOTS, Sample, Samples};
use std::time::{Duration, Instant};

const MIN_POLL: Duration = Duration::from_millis(12);
const RESCAN: Duration = Duration::from_millis(750);

#[derive(Default)]
pub(super) struct Gate {
    access: Option<(u64, bool)>,
    observed: Samples,
    exposed: Samples,
    last_scan: Option<Instant>,
    last_poll: Option<Instant>,
}

impl Permissions {
    pub(in super::super) fn gamepad(&mut self, net: &Network, request: Request, focused: bool) -> Reply {
        if self.sandbox.is_some() {
            return Reply::Unavailable;
        }
        self.gamepad.handle(
            net.document,
            request,
            self.active && focused,
            || net.top_permissions(),
            gamepad::available,
            gamepad::read,
            Instant::now(),
        )
    }
}

impl Gate {
    pub(super) fn suspend(&mut self) {
        self.observed.fill(None);
        self.exposed.fill(None);
        self.last_scan = None;
        self.last_poll = None;
    }

    #[allow(clippy::too_many_arguments)]
    fn handle(
        &mut self,
        document: u64,
        request: Request,
        focused: bool,
        response: impl FnOnce() -> Option<(Url, Vec<String>)>,
        available: impl FnOnce() -> bool,
        mut read: impl FnMut(usize) -> Option<Sample>,
        now: Instant,
    ) -> Reply {
        if self.access.is_some_and(|(id, _)| id != document) {
            *self = Self::default();
        }
        if !focused {
            self.suspend();
        }
        let (Request::Probe(id) | Request::Poll(id)) = request;
        if id != document {
            return Reply::Unavailable;
        }
        if self.access.is_none() && matches!(request, Request::Probe(_)) {
            let Some((url, fields)) = response() else {
                return Reply::Unavailable;
            };
            if !url.is_https() || !available() {
                return Reply::Unavailable;
            }
            let mut policy = PermissionsPolicy::default();
            for field in fields {
                policy.apply_header(&field);
            }
            self.access = Some((id, policy.allows_self("gamepad", &url.web_origin())));
        }
        match self.access {
            None => return Reply::Unavailable,
            Some((_, false)) => return Reply::Denied,
            Some(_) if !focused || matches!(request, Request::Probe(_)) => return Reply::Ready,
            _ => {}
        }
        if self
            .last_poll
            .is_none_or(|last| now.duration_since(last) >= MIN_POLL)
        {
            let scan = self
                .last_scan
                .is_none_or(|last| now.duration_since(last) >= RESCAN);
            if scan {
                self.last_scan = Some(now);
            }
            self.last_poll = Some(now);
            for i in 0..SLOTS {
                if !scan && self.observed[i].is_none() {
                    continue;
                }
                let next = read(i);
                // A held button or displaced stick at focus time isn't a new
                // interaction. Each device needs its own subsequent gesture.
                if self.exposed[i].is_some()
                    || next
                        .zip(self.observed[i])
                        .is_some_and(|(v, old)| v.gesture_since(old))
                {
                    self.exposed[i] = next;
                }
                self.observed[i] = next;
            }
        }
        let [a, b, c, d] = self.exposed;
        Reply::Samples(a, b, c, d)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_document_response_policy_and_availability_before_polling() {
        let mut gate = Gate::default();
        let now = Instant::now();
        let response = || Some((Url::parse("https://example.test/").unwrap(), vec![]));
        let read = |_| panic!("no hardware access");
        assert_eq!(
            gate.handle(1, Request::Probe(0), true, response, || true, read, now),
            Reply::Unavailable
        );
        assert_eq!(
            gate.handle(1, Request::Poll(1), true, response, || true, read, now),
            Reply::Unavailable
        );
        assert_eq!(
            gate.handle(1, Request::Probe(1), true, || None, || true, read, now),
            Reply::Unavailable
        );
        assert_eq!(
            gate.handle(1, Request::Probe(1), true, response, || false, read, now),
            Reply::Unavailable
        );
        let insecure = || Some((Url::parse("http://example.test/").unwrap(), vec![]));
        assert_eq!(
            gate.handle(1, Request::Probe(1), true, insecure, || true, read, now),
            Reply::Unavailable
        );
        let blocked = || {
            Some((
                response().unwrap().0,
                vec!["gamepad=()".into(), "gamepad=*".into()],
            ))
        };
        assert_eq!(
            gate.handle(1, Request::Probe(1), true, blocked, || true, read, now),
            Reply::Denied
        );
        assert_eq!(
            gate.handle(1, Request::Poll(1), true, response, || true, read, now),
            Reply::Denied
        );
        assert_eq!(
            gate.handle(2, Request::Probe(2), false, response, || true, read, now),
            Reply::Ready
        );
        assert_eq!(
            gate.handle(2, Request::Poll(2), false, response, || true, read, now),
            Reply::Ready
        );
    }

    #[test]
    fn gesture_is_per_controller_and_forgotten_on_blur_and_navigation() {
        let mut gate = Gate::default();
        let idle = Sample::default();
        let held = Sample {
            buttons: 0x1000,
            ..idle
        };
        let start = Instant::now();
        let empty = Reply::Samples(None, None, None, None);
        let visible = Reply::Samples(Some(held), None, None, None);
        let reads = std::cell::Cell::new(0);
        let mut run = |time, id, req, focused, sample| {
            gate.handle(
                id,
                req,
                focused,
                || Some((Url::parse("https://example.test").unwrap(), vec![])),
                || true,
                |i| {
                    reads.set(reads.get() + 1);
                    match i {
                        0 => sample,
                        1 => Some(idle),
                        _ => None,
                    }
                },
                start + Duration::from_millis(time),
            )
        };
        assert_eq!(run(0, 4, Request::Probe(4), true, None), Reply::Ready);
        assert_eq!(reads.get(), 0);
        assert_eq!(run(1, 4, Request::Poll(4), true, Some(held)), empty);
        assert_eq!(run(2, 4, Request::Poll(4), true, Some(idle)), empty);
        assert_eq!(reads.get(), 4);
        assert_eq!(run(21, 4, Request::Poll(4), true, Some(idle)), empty);
        assert_eq!(run(42, 4, Request::Poll(4), true, Some(held)), visible);
        assert_eq!(reads.get(), 8);
        assert_eq!(run(45, 4, Request::Poll(4), false, Some(held)), Reply::Ready);
        assert_eq!(reads.get(), 8);
        assert_eq!(run(51, 4, Request::Poll(4), true, Some(held)), empty);
        assert_eq!(run(80, 4, Request::Poll(4), true, Some(idle)), empty);
        assert_eq!(run(120, 4, Request::Poll(4), true, Some(held)), visible);
        assert_eq!(
            run(150, 5, Request::Poll(4), true, Some(held)),
            Reply::Unavailable
        );
        assert_eq!(run(151, 5, Request::Probe(5), true, None), Reply::Ready);
        assert_eq!(run(155, 5, Request::Poll(5), true, Some(held)), empty);
        assert_eq!(run(195, 5, Request::Poll(5), true, Some(idle)), empty);
        assert_eq!(run(225, 5, Request::Poll(5), true, Some(held)), visible);
        assert_eq!(run(250, 5, Request::Poll(5), true, None), empty);
        assert_eq!(run(1200, 5, Request::Poll(5), true, Some(held)), empty);
    }
}
