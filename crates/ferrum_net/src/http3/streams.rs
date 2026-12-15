//! Bounded reassembly shared by CRYPTO and STREAM frames. Keep disjoint
//! intervals. Duplicate/overlapping fragments never count against flow
//! control twice, and contiguous data is delivered only once.
use super::wire::Res;
use std::collections::BTreeMap;
#[derive(Default)]
pub(super) struct Stream {
    pending: BTreeMap<u64, Vec<u8>>,
    pub ready: Vec<u8>,
    pub received: u64,
    pub highest: u64,
    final_size: Option<u64>,
    pub reset: Option<u64>,
    discarded: bool,
}

impl Stream {
    pub fn done(&self) -> bool {
        self.final_size == Some(self.received)
    }
    /// Retain the advertised final offset for connection flow control
    /// and retransmissions after cancellation, without buffering again.
    pub fn discard(&mut self) {
        self.discarded = true;
        self.ready = Vec::new();
        self.pending.clear();
    }
    pub fn reset(&mut self, code: u64, size: u64, limit: u64) -> Res<u64> {
        let added = self.insert(size, &[], true, limit)?;
        self.discard();
        self.reset.get_or_insert(code);
        Ok(added)
    }
    pub fn insert(&mut self, at: u64, data: &[u8], fin: bool, limit: u64) -> Res<u64> {
        let end = at
            .checked_add(data.len() as u64)
            .ok_or("Invalid stream offset")?;
        if end > limit || end >= 1 << 62 {
            return Err("QUIC flow control limit exceeded".into());
        }
        if self
            .final_size
            .is_some_and(|size| end > size || fin && size != end)
            || fin && end < self.highest
        {
            return Err("QUIC final size changed".into());
        }
        if fin {
            self.final_size = Some(end);
        }
        let delta = end.saturating_sub(self.highest);
        self.highest = end.max(self.highest);
        let mut pos = at.max(self.received);
        if self.discarded || data.is_empty() || pos >= end {
            return Ok(delta);
        }
        while pos < end {
            if let Some((&start, bytes)) = self.pending.range(..=pos).next_back() {
                let edge = start + bytes.len() as u64;
                if edge > pos {
                    let n = (edge.min(end) - pos) as usize;
                    let i = (pos - start) as usize;
                    let j = (pos - at) as usize;
                    if bytes[i..i + n] != data[j..j + n] {
                        return Err("Conflicting QUIC stream data".into());
                    }
                    pos = edge;
                    continue;
                }
            }
            let edge = self
                .pending
                .range(pos..)
                .next()
                .map_or(end, |(&next, _)| next.min(end));
            let bytes = &data[(pos - at) as usize..(edge - at) as usize];
            if pos == self.received {
                self.ready.extend_from_slice(bytes);
                self.received = edge;
            } else {
                if self.pending.len() >= 4096 {
                    return Err("Too many QUIC stream gaps".into());
                }
                self.pending.insert(pos, bytes.to_vec());
            }
            pos = edge;
        }
        while let Some(block) = self.pending.remove(&self.received) {
            self.received += block.len() as u64;
            self.ready.extend_from_slice(&block);
        }
        Ok(delta)
    }
}
#[test]
fn reassembly_counts_highest_offset_and_rejects_conflicting_fin() {
    let mut s = Stream::default();
    assert_eq!(s.insert(5, b"fgh", true, 9), Ok(8));
    assert_eq!(s.insert(3, b"def", false, 9), Ok(0));
    assert!(s.insert(5, b"X", false, 9).is_err());
    assert_eq!(s.insert(0, b"abcd", false, 9), Ok(0));
    assert!(s.done());
    assert_eq!(s.ready, b"abcdefgh");
    assert!(s.insert(7, b"", true, 9).is_err());
    assert!(s.insert(8, b"i", false, 9).is_err());
}

#[test]
fn reset_accounts_final_size_once_and_releases_unread_bytes() {
    let mut s = Stream::default();
    assert_eq!(s.insert(0, b"hello", false, 24), Ok(5));
    assert_eq!(s.insert(9, b"there", false, 24), Ok(9));
    assert!(s.reset(0x10c, 13, 24).is_err());
    assert!(s.reset(0x10c, 25, 24).is_err());
    assert_eq!(s.reset(0x10c, 18, 24), Ok(4));
    assert_eq!(s.reset(0x10c, 18, 24), Ok(0));
    assert_eq!(s.insert(5, b"late", false, 24), Ok(0));
    assert!(s.ready.is_empty() && s.pending.is_empty());
    assert!(s.insert(18, b"x", false, 24).is_err());
}
