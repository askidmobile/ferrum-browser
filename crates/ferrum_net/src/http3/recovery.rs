//! Per-packet-space acknowledgment ranges and a connection-wide NewReno
//! window. No HTTP request is ever restarted when a packet is lost.
use super::{crypto::Keys, streams::Stream, wire::*};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Space {
    pub tx: Option<Keys>,
    pub rx: Option<Keys>,
    pub crypto: Stream,
    pub next: u64,
    pub expected: u64,
    received: BTreeSet<u64>,
    ack_due: Option<Instant>,
    floor: u64,
    probe_due: bool,
    pub pending: VecDeque<Vec<u8>>,
    sent: BTreeMap<u64, Sent>,
    largest_ack: Option<u64>,
}

struct Sent {
    time: Instant,
    len: usize,
    frames: Vec<u8>,
}

pub(super) struct Recovery {
    smoothed: Duration,
    variance: Duration,
    latest: Duration,
    minimum: Option<Duration>,
    in_flight: usize,
    window: usize,
    threshold: usize,
    reduced: Option<Instant>,
    last_probe: Option<Instant>,
    probes: u32,
    pub acks_ms: u64,
    pub ack_exponent: u32,
}

const MS: Duration = Duration::from_millis(1);
impl Default for Recovery {
    fn default() -> Self {
        let initial = Duration::from_millis(333);
        Self {
            smoothed: initial,
            variance: initial / 2,
            latest: initial,
            minimum: None,
            in_flight: 0,
            window: 10 * MAX_PACKET,
            threshold: usize::MAX,
            reduced: None,
            last_probe: None,
            probes: 0,
            acks_ms: 25,
            ack_exponent: 3,
        }
    }
}
impl Recovery {
    pub fn old_key_lifetime(&self) -> Duration {
        (self.smoothed + (self.variance * 4).max(MS) + Duration::from_millis(self.acks_ms)) * 3
    }
    fn sample(&mut self, latest: Duration, delay: u64, app: bool) {
        self.latest = latest;
        let Some(old_min) = self.minimum else {
            self.minimum = Some(latest);
            self.smoothed = latest;
            self.variance = latest / 2;
            return;
        };
        let min = old_min.min(latest);
        self.minimum = Some(min);
        let wait = Duration::from_micros(delay.saturating_mul(1 << self.ack_exponent))
            .min(Duration::from_millis(self.acks_ms));
        let measured = if app && latest >= min + wait {
            latest - wait
        } else {
            latest
        };
        self.variance = (self.variance * 3 + self.smoothed.abs_diff(measured)) / 4;
        self.smoothed = (self.smoothed * 7 + measured) / 8;
    }
    fn discard(&mut self, p: &Sent) {
        self.in_flight = self.in_flight.saturating_sub(p.len);
    }
    fn acknowledged(&mut self, p: Sent) {
        self.discard(&p);
        self.probes = 0;
        self.last_probe = None;
        if self.reduced.is_some_and(|t| t >= p.time) {
            return;
        }
        self.window += if self.window < self.threshold {
            p.len
        } else {
            (MAX_PACKET * p.len / self.window).max(1)
        };
        self.window = self.window.min(4 * 1024 * 1024);
    }
    pub fn tick(&mut self, spaces: &mut [Space; 3], now: Instant) {
        let mut next = None;
        for (id, space) in spaces.iter_mut().enumerate() {
            space.mark_lost(self, now);
            let Some((_, last)) = space.sent.last_key_value() else {
                continue;
            };
            let delay = if id == APP {
                Duration::from_millis(self.acks_ms)
            } else {
                Duration::ZERO
            };
            let timeout =
                (self.smoothed + (self.variance * 4).max(MS) + delay) * (1 << self.probes.min(5));
            let base = self.last_probe.map_or(last.time, |t| t.max(last.time));
            let deadline = base + timeout;
            if next.is_none_or(|(d, _)| deadline < d) {
                next = Some((deadline, id));
            }
        }
        if let Some((deadline, id)) = next
            && now >= deadline
            && let Some((_, probe)) = spaces[id].sent.first_key_value()
        {
            // Send the oldest outstanding data under a fresh packet number.
            // A PTO alone is not proof the original packet was lost.
            let frames = probe.frames.clone();
            spaces[id].pending.push_front(frames);
            spaces[id].probe_due = true;
            self.last_probe = Some(now);
            self.probes += 1;
        }
    }
}

impl Space {
    // Each retransmission entry carries precisely one frame. Keep
    // congestion accounting for in-flight packets, replacing cancelled
    // STREAM data with PING so it can never be retransmitted.
    pub fn retire_stream(&mut self, id: u64) {
        let belongs =
            |mut bytes: &[u8]| matches!(get(&mut bytes), Ok(8..=15)) && get(&mut bytes) == Ok(id);
        self.pending.retain(|b| !belongs(b));
        for p in self.sent.values_mut() {
            if belongs(&p.frames) {
                p.frames = vec![1];
            }
        }
    }
    pub fn discard(&mut self, cc: &mut Recovery) {
        for packet in self.sent.values() {
            cc.discard(packet);
        }
        *self = Self {
            next: self.next,
            ..Self::default()
        };
    }
    pub fn note(&mut self, pn: u64) -> bool {
        if pn < self.floor || !self.received.insert(pn) {
            return false;
        }
        self.expected = self.expected.max(pn + 1);
        if self.received.len() > 4096
            && let Some(low) = self.received.pop_first()
        {
            self.floor = low + 1;
        }
        true
    }
    pub fn acknowledge(&mut self, immediate: bool) {
        let now = Instant::now();
        self.ack_due = Some(if immediate || self.ack_due.is_some() {
            now
        } else {
            now + Duration::from_millis(12)
        });
    }
    fn ack(&self) -> Vec<u8> {
        let mut itr = self.received.iter().rev().copied();
        let Some(high) = itr.next() else {
            return vec![];
        };
        let mut spans = vec![(high, high)];
        for n in itr {
            let last = spans.last_mut().unwrap();
            if n + 1 == last.0 {
                last.0 = n;
            } else if spans.len() >= 8 {
                break;
            } else {
                spans.push((n, n));
            }
        }
        let mut ack = values(&[2, high, 0, (spans.len() - 1) as u64, high - spans[0].0]);
        for pairs in spans.windows(2) {
            put(&mut ack, pairs[0].0 - pairs[1].1 - 2);
            put(&mut ack, pairs[1].1 - pairs[1].0);
        }
        ack
    }
    pub fn transmit(
        &mut self,
        cc: &mut Recovery,
        space: usize,
        dest: &[u8],
        src: &[u8],
        token: &[u8],
    ) -> Res<Option<Vec<u8>>> {
        let Some(keys) = &self.tx else {
            return Ok(None);
        };
        let now = Instant::now();
        let data =
            !self.pending.is_empty() && (cc.in_flight + MAX_PACKET <= cc.window || self.probe_due);
        let include_ack = self.ack_due.is_some_and(|at| data || at <= now);
        if !data && !include_ack {
            return Ok(None);
        }
        let mut plain = if include_ack {
            self.ack_due = None;
            self.ack()
        } else {
            vec![]
        };
        let frames = if data {
            self.pending.pop_front().unwrap()
        } else {
            vec![]
        };
        plain.extend_from_slice(&frames);
        let h = header(space, dest, src, token, &mut plain)?;
        // Retire the whole connection with room for a close packet
        // before any key reaches RFC 9001's AES-GCM packet limit.
        if self.next >= 1 << 22 {
            return Err("QUIC key lifetime limit".into());
        }
        let bytes = keys
            .protect(h, self.next, &plain)
            .map_err(|e| e.to_string())?;
        if data {
            self.probe_due = false;
            cc.in_flight += bytes.len();
            self.sent.insert(
                self.next,
                Sent {
                    time: now,
                    len: bytes.len(),
                    frames,
                },
            );
        }
        self.next += 1;
        Ok(Some(bytes))
    }

    fn mark_lost(&mut self, cc: &mut Recovery, now: Instant) {
        let Some(top) = self.largest_ack else {
            return;
        };
        let delay = (cc.latest.max(cc.smoothed) * 9 / 8).max(MS);
        while let Some((&pn, p)) = self.sent.first_key_value() {
            if pn > top || (pn + 3 > top && p.time + delay > now) {
                break;
            }
            let (_, lost) = self.sent.pop_first().unwrap();
            cc.discard(&lost);
            if cc.reduced.is_none_or(|t| lost.time > t) {
                cc.window = (cc.window / 2).max(2 * MAX_PACKET);
                cc.threshold = cc.window;
                cc.reduced = Some(now);
            }
            self.pending.push_front(lost.frames);
        }
    }
    pub fn on_ack(
        &mut self,
        cc: &mut Recovery,
        input: &mut &[u8],
        ecn: bool,
        app: bool,
    ) -> Res<()> {
        let top = get(input)?;
        let delay = get(input)?;
        let count = get(input)?;
        if count > 4096 || top >= self.next {
            return Err("ACK of unsent packet or invalid ranges".into());
        }
        let mut hi = top;
        let now = Instant::now();
        for i in 0..=count {
            if i != 0 {
                hi = hi.checked_sub(get(input)? + 2).ok_or(INVALID)?;
            }
            let first = hi.checked_sub(get(input)?).ok_or(INVALID)?;
            // Never iterate over a peer-supplied numeric range.
            while let Some((&pn, _)) = self.sent.range(first..=hi).next() {
                let sent = self.sent.remove(&pn).unwrap();
                if pn == top && self.largest_ack.is_none_or(|n| pn > n) {
                    cc.sample(now.duration_since(sent.time), delay, app);
                }
                cc.acknowledged(sent);
            }
            hi = first;
        }
        if ecn {
            for _ in 0..3 {
                get(input)?;
            }
        }
        self.largest_ack = Some(self.largest_ack.map_or(top, |n| n.max(top)));
        self.mark_lost(cc, now);
        Ok(())
    }
}
#[test]
fn ack_ranges_do_not_credit_missing_packets() {
    let mut rx = Space::default();
    for n in [1, 2, 3, 7, 8, 10] {
        assert!(rx.note(n));
    }
    assert!(!rx.note(3));
    let mut tx = Space {
        next: 11,
        ..Default::default()
    };
    let mut cc = Recovery::default();
    for pn in 0..11 {
        tx.sent.insert(
            pn,
            Sent {
                time: Instant::now(),
                len: 100,
                frames: vec![pn as u8],
            },
        );
        cc.in_flight += 100;
    }
    tx.on_ack(&mut cc, &mut &rx.ack()[1..], false, true)
        .unwrap();
    assert!(tx.sent.keys().all(|n| *n == 9));
    assert_eq!(cc.in_flight, tx.sent.len() * 100);
    for n in [0, 4, 5, 6] {
        assert!(tx.pending.contains(&vec![n]));
    }
    assert!(
        tx.on_ack(&mut cc, &mut &[99, 0, 0, 0][..], false, true)
            .is_err()
    );
}

#[test]
fn cancellation_does_not_retransmit_or_remove_neighbor() {
    let mut s = Space::default();
    let a = values(&[14, 0, 0, 1, 1]);
    let b = values(&[15, 4, 0, 1, 2]);
    s.pending
        .extend([a.clone(), b.clone(), values(&[5, 0, 0x10c])]);
    s.sent.insert(
        7,
        Sent {
            time: Instant::now(),
            len: 64,
            frames: a,
        },
    );
    s.retire_stream(0);
    assert_eq!(s.pending[0], b);
    assert_eq!(s.pending.len(), 2);
    assert_eq!(s.sent[&7].frames, [1]);
}
