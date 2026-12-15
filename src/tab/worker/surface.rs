//! Incremental pixel transfer. The pipe carries one changed horizontal
//! span per 16 scanlines. The receiver validates all ranges and sizes
//! before reading pixel data into its own private buffer.
use super::{Frame, MAX_PIXELS};
use ferrum_platform::ipc::{self, Result};
use std::io::{Read, Write};

const BAND: usize = 16;
const TILE: usize = 64;
const MAX_DIM: usize = 32768;

#[derive(Clone, Debug)]
pub(super) struct Delta {
    pub w: u32,
    pub h: u32,
    ranges: Vec<(u32, u32)>,
}
ferrum_platform::wire_fields!(Delta { w, h, ranges });

impl Delta {
    pub(super) fn between(current: &Frame, last: Option<&Frame>) -> Self {
        let (w, h) = (current.w, current.h);
        let width = w as usize;
        let cur_px = current.pixels_slice();
        let num_bands = (h as usize).div_ceil(BAND);
        let last = last.filter(|f| (f.w, f.h) == (w, h));
        let Some(old) = last else {
            return Self {
                w,
                h,
                ranges: vec![(0, w); num_bands],
            };
        };
        let old_px = old.pixels_slice();
        let diff_band = |i: usize| -> (u32, u32) {
            let start = i * width * BAND;
            let end = (start + width * BAND).min(cur_px.len());
            let strip = &cur_px[start..end];
            let previous = &old_px[start..end];
            if previous == strip {
                return (0, 0);
            }
            let (mut left, mut right) = (width, 0usize);
            for (row, prev) in strip.chunks_exact(width).zip(previous.chunks_exact(width)) {
                let mut x = 0;
                while x < left {
                    let end = (x + TILE).min(left);
                    if row[x..end] != prev[x..end] {
                        left = x;
                        break;
                    }
                    x = end;
                }
                let mut x = width;
                while x > right {
                    let begin = x.saturating_sub(TILE).max(right);
                    if row[begin..x] != prev[begin..x] {
                        right = x;
                        break;
                    }
                    x = begin;
                }
                if left == 0 && right == width {
                    break;
                }
            }
            (left as u32, right as u32)
        };

        let mut ranges = vec![(0u32, 0u32); num_bands];
        let total_px = width.saturating_mul(h as usize);
        if total_px >= 400_000 && num_bands >= 16 {
            crate::tab::pool::TabPool::global().parallel_bands_mut(&mut ranges, 1, 16, |start_band, out| {
                for (off, slot) in out.iter_mut().enumerate() {
                    *slot = diff_band(start_band + off);
                }
            });
        } else {
            for (i, slot) in ranges.iter_mut().enumerate() {
                *slot = diff_band(i);
            }
        }
        Self { w, h, ranges }
    }
    fn validate(&self, fresh: bool) -> Result<usize> {
        let (w, h) = (self.w as usize, self.h as usize);
        let count = w.saturating_mul(h);
        if w == 0
            || h == 0
            || w > MAX_DIM
            || h > MAX_DIM
            || count > MAX_PIXELS
            || self.ranges.len() != h.div_ceil(BAND)
            || self
                .ranges
                .iter()
                .any(|&(x, end)| x > end || end > self.w || fresh && (x != 0 || end != self.w))
        {
            return Err(ipc::invalid());
        }
        Ok(count)
    }
    /// Packs all dirty strips and transfers them in a single bulk write (or
    /// zero-copy directly from `frame.pixels` when the whole frame changed).
    pub(super) fn send(
        &self,
        frame: &Frame,
        out: &mut impl Write,
        scratch: &mut Vec<u8>,
    ) -> Result<()> {
        let count = self.validate(false)?;
        let frame_px = frame.pixels_slice();
        if (self.w, self.h) != (frame.w, frame.h) || count != frame_px.len() {
            return Err(ipc::invalid());
        }
        let w = self.w as usize;
        let mut total_pixels = 0usize;
        let mut all_full = true;
        for (pixels, &(left, right)) in frame_px.chunks(w * BAND).zip(&self.ranges) {
            let (a, b) = (left as usize, right as usize);
            if a != 0 || b != w {
                all_full = false;
            }
            if a < b {
                total_pixels += (b - a) * (pixels.len() / w);
            }
        }
        if total_pixels == 0 {
            return Ok(());
        }

        #[cfg(target_endian = "little")]
        {
            if all_full {
                // SAFETY: `frame_px` holds `count` initialized `u32` values whose
                // native little-endian bytes match the wire representation directly.
                let bytes = unsafe {
                    std::slice::from_raw_parts(frame_px.as_ptr().cast::<u8>(), count * 4)
                };
                out.write_all(bytes)?;
                return out.flush();
            }
            scratch.resize(total_pixels * 4, 0);
            let mut off = 0usize;
            for (pixels, &(left, right)) in frame_px.chunks(w * BAND).zip(&self.ranges) {
                let (a, b) = (left as usize, right as usize);
                if a == b {
                    continue;
                }
                let stride = (b - a) * 4;
                for src in pixels.chunks_exact(w) {
                    let span = &src[a..b];
                    // SAFETY: `span` is a valid `&[u32]` of `b - a` elements on little-endian.
                    let raw = unsafe {
                        std::slice::from_raw_parts(span.as_ptr().cast::<u8>(), stride)
                    };
                    scratch[off..off + stride].copy_from_slice(raw);
                    off += stride;
                }
            }
            out.write_all(scratch)?;
            return out.flush();
        }

        #[cfg(not(target_endian = "little"))]
        {
            let _ = all_full;
            scratch.resize(total_pixels * 4, 0);
            let mut off = 0usize;
            for (pixels, &(left, right)) in frame_px.chunks(w * BAND).zip(&self.ranges) {
                let (a, b) = (left as usize, right as usize);
                if a == b {
                    continue;
                }
                let stride = 4 * (b - a);
                for src in pixels.chunks_exact(w) {
                    let dst = &mut scratch[off..off + stride];
                    for (p, bytes) in src[a..b].iter().zip(dst.chunks_exact_mut(4)) {
                        bytes.copy_from_slice(&p.to_le_bytes());
                    }
                    off += stride;
                }
            }
            out.write_all(scratch)?;
            out.flush()
        }
    }

    pub(super) fn receive(
        &self,
        prev: &mut Frame,
        input: &mut impl Read,
        scratch: &mut Vec<u8>,
    ) -> Result<()> {
        let fresh = (prev.w, prev.h) != (self.w, self.h);
        let count = self.validate(fresh)?;
        if fresh {
            let prev_px = prev.pixels_vec_mut().ok_or_else(ipc::invalid)?;
            prev_px
                .try_reserve_exact(count.saturating_sub(prev_px.len()))
                .map_err(|_| ipc::invalid())?;
            prev_px.resize(count, 0);
            (prev.w, prev.h) = (self.w, self.h);
        } else if prev.pixels_vec_mut().ok_or_else(ipc::invalid)?.len() != count {
            return Err(ipc::invalid());
        }
        let prev_px = prev.pixels_vec_mut().ok_or_else(ipc::invalid)?;
        let w = self.w as usize;
        let mut total_pixels = 0usize;
        let mut all_full = true;
        for (pixels, &(left, right)) in prev_px.chunks(w * BAND).zip(&self.ranges) {
            let (a, b) = (left as usize, right as usize);
            if a != 0 || b != w {
                all_full = false;
            }
            if a < b {
                total_pixels += (b - a) * (pixels.len() / w);
            }
        }
        if total_pixels == 0 {
            return Ok(());
        }

        #[cfg(target_endian = "little")]
        {
            if all_full {
                // SAFETY: `prev_px` is exclusively borrowed with `count` initialized `u32`s;
                // every byte pattern is valid for `u32` and matches little-endian wire layout.
                let dst_bytes = unsafe {
                    std::slice::from_raw_parts_mut(prev_px.as_mut_ptr().cast::<u8>(), count * 4)
                };
                return input.read_exact(dst_bytes);
            }
            let total_bytes = total_pixels * 4;
            scratch
                .try_reserve_exact(total_bytes.saturating_sub(scratch.len()))
                .map_err(|_| ipc::invalid())?;
            scratch.resize(total_bytes, 0);
            input.read_exact(scratch)?;
            let mut off = 0usize;
            for (pixels, &(left, right)) in prev_px.chunks_mut(w * BAND).zip(&self.ranges) {
                let (a, b) = (left as usize, right as usize);
                if a == b {
                    continue;
                }
                let stride = (b - a) * 4;
                for dst in pixels.chunks_exact_mut(w) {
                    let span = &mut dst[a..b];
                    // SAFETY: `span` is exclusively borrowed and holds `b - a` `u32` values.
                    let dst_raw = unsafe {
                        std::slice::from_raw_parts_mut(span.as_mut_ptr().cast::<u8>(), stride)
                    };
                    dst_raw.copy_from_slice(&scratch[off..off + stride]);
                    off += stride;
                }
            }
            return Ok(());
        }

        #[cfg(not(target_endian = "little"))]
        {
            let _ = all_full;
            let total_bytes = total_pixels * 4;
            scratch
                .try_reserve_exact(total_bytes.saturating_sub(scratch.len()))
                .map_err(|_| ipc::invalid())?;
            scratch.resize(total_bytes, 0);
            input.read_exact(scratch)?;
            let mut off = 0usize;
            for (pixels, &(left, right)) in prev_px.chunks_mut(w * BAND).zip(&self.ranges) {
                let (a, b) = (left as usize, right as usize);
                if a == b {
                    continue;
                }
                let stride = 4 * (b - a);
                for dst in pixels.chunks_exact_mut(w) {
                    let src = &scratch[off..off + stride];
                    for (p, bytes) in dst[a..b].iter_mut().zip(src.chunks_exact(4)) {
                        *p = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                    }
                    off += stride;
                }
            }
            Ok(())
        }
    }

    pub(super) fn ranges(&self) -> &[(u32, u32)] {
        &self.ranges
    }

    /// Returns the tight `[dirty_y0, dirty_y1)` scanline bounds spanned by non-empty strips.
    pub(super) fn dirty_row_bounds(&self) -> (u32, u32) {
        let mut first: Option<usize> = None;
        let mut last: usize = 0;
        for (i, &(a, b)) in self.ranges.iter().enumerate() {
            if a < b {
                if first.is_none() {
                    first = Some(i);
                }
                last = i;
            }
        }
        match first {
            Some(i) => (
                (i * BAND) as u32,
                (((last + 1) * BAND) as u32).min(self.h),
            ),
            None => (0, 0),
        }
    }

    /// Updates a recycled double-buffer `dst` (`dst_meta = (seq, w, h)`) to match
    /// `src` (at `src_seq`) by copying only the changed horizontal spans when `dst`
    /// is at most 2 frames behind (`src_seq - 1` or `src_seq - 2`). Falls back to
    /// a full slice copy on resize or older buffers.
    pub(super) fn copy_dirty_to(
        &self,
        src: &Frame,
        src_seq: u64,
        prev_ranges: &[(u32, u32)],
        dst: &mut Vec<u32>,
        dst_meta: (u64, u32, u32),
    ) {
        let (dst_seq, dst_w, dst_h) = dst_meta;
        let src_px = src.pixels_slice();
        let count = src_px.len();
        let can_incremental = dst_w == src.w
            && dst_h == src.h
            && dst.len() == count
            && src_seq > 0
            && dst_seq > 0
            && (dst_seq + 1 == src_seq
                || (dst_seq + 2 == src_seq && prev_ranges.len() == self.ranges.len()));
        if !can_incremental {
            dst.clear();
            dst.extend_from_slice(src_px);
            return;
        }
        let w = src.w as usize;
        let merge_prev = dst_seq + 2 == src_seq;
        for (idx, (s_strip, d_strip)) in src_px
            .chunks(w * BAND)
            .zip(dst.chunks_mut(w * BAND))
            .enumerate()
        {
            let (mut a, mut b) = self.ranges[idx];
            if merge_prev {
                let (pa, pb) = prev_ranges[idx];
                if pa < pb {
                    if a == b {
                        a = pa;
                        b = pb;
                    } else {
                        a = a.min(pa);
                        b = b.max(pb);
                    }
                }
            }
            let (a, b) = (a as usize, b as usize);
            if a == b {
                continue;
            }
            if a == 0 && b == w {
                d_strip.copy_from_slice(s_strip);
            } else {
                for (srow, drow) in s_strip.chunks_exact(w).zip(d_strip.chunks_exact_mut(w)) {
                    drow[a..b].copy_from_slice(&srow[a..b]);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_incremental_transfer_with_reuse_and_resize() {
        let mut received = Frame::default();
        let mut scratch = Vec::new();
        let mut previous = None;
        for (w, h) in [
            (1, 1),
            (35, 77),
            (64, 32),
            (65, 17),
            (773, 212),
            (1320, 860),
            (2011, 1133),
        ] {
            let mut frame = Frame::from_owned(w, h, vec![0xffce42d1; (w * h) as usize], 0);
            for i in 0..9usize {
                if i != 1 {
                    let px = frame.pixels_vec_mut().unwrap();
                    let n = px.len();
                    for k in 0..i * 5 {
                        px[(i * 937 + k * 13173) % n] ^= (k + 1) as u32;
                    }
                }
                let delta = Delta::between(&frame, previous.as_ref());
                let mut bytes = vec![];
                delta.send(&frame, &mut bytes, &mut scratch).unwrap();
                if i == 1 {
                    assert!(bytes.is_empty());
                }
                if i == 0 {
                    assert_eq!(bytes.len(), frame.pixels_slice().len() * 4);
                }
                if i == 2 && w > 1000 {
                    assert!(bytes.len() < frame.pixels_slice().len() / 4);
                }
                let mut input = bytes.as_slice();
                delta
                    .receive(&mut received, &mut input, &mut scratch)
                    .unwrap();
                assert!(input.is_empty());
                assert!(received.pixels_slice() == frame.pixels_slice());
                previous = Some(Frame::from_owned(w, h, frame.pixels_slice().to_vec(), 0));
            }
        }
    }
    #[test]
    fn invalid_metadata_cannot_reach_pixel_copy() {
        for (w, h, ranges) in [
            (u32::MAX, u32::MAX, vec![]),
            (1, 1, vec![(0, 2)]),
            (4, 1, vec![(3, 1)]),
            (1, 0, vec![]),
            (1, 17, vec![(0, 1)]),
            (2, 1, vec![(1, 2)]),
        ] {
            assert!(Delta { w, h, ranges }.validate(true).is_err());
        }
        let valid = Delta {
            w: 1,
            h: 1,
            ranges: vec![(0, 1)],
        };
        assert!(
            valid
                .receive(&mut Frame::default(), &mut &[0; 3][..], &mut Vec::new())
                .is_err()
        );
    }

    #[test]
    fn double_buffered_dirty_copy_stays_bit_exact() {
        let mut surface = Frame::default();
        let mut prev_ranges: Vec<(u32, u32)> = Vec::new();
        let mut surface_seq = 0u64;
        let mut ui_held: Option<Frame> = None;
        let mut spare_pixels: Vec<u32> = Vec::new();
        let mut spare_meta = (0u64, 0u32, 0u32);
        let mut scratch = Vec::new();
        let mut sender_prev: Option<Frame> = None;

        for (step, &(w, h)) in [(320u32, 180u32), (320, 180), (320, 180), (320, 180), (240, 180), (240, 180), (240, 180)].iter().enumerate() {
            let mut next = if let Some(p) = sender_prev.as_ref().filter(|f| (f.w, f.h) == (w, h)) {
                Frame::from_owned(w, h, p.pixels_slice().to_vec(), 0)
            } else {
                Frame::from_owned(w, h, vec![0xFF10_2030; (w * h) as usize], 0)
            };
            // Mutate distinct localized spots on each step
            let row = ((step * 23) % h as usize) * w as usize;
            let col = (step * 41) % (w as usize - 8);
            for dx in 0..8 {
                next.pixels_vec_mut().unwrap()[row + col + dx] = 0xFF00_0000 | ((step as u32 + 1) * 0x11_2233);
            }
            let delta = Delta::between(&next, sender_prev.as_ref());
            let mut wire = Vec::new();
            delta.send(&next, &mut wire, &mut scratch).unwrap();
            let resized = (surface.w, surface.h) != (delta.w, delta.h);
            delta.receive(&mut surface, &mut wire.as_slice(), &mut scratch).unwrap();
            surface_seq += 1;
            if resized {
                prev_ranges.clear();
            }

            let mut out_pixels = std::mem::take(&mut spare_pixels);
            let meta = std::mem::take(&mut spare_meta);
            delta.copy_dirty_to(&surface, surface_seq, &prev_ranges, &mut out_pixels, meta);
            assert_eq!(out_pixels, surface.pixels_slice(), "mismatch at step {step}");

            prev_ranges.clear();
            prev_ranges.extend_from_slice(delta.ranges());

            let delivered = Frame::from_owned(surface.w, surface.h, out_pixels, surface_seq);
            // Simulate UI consuming on most frames, and displacing on step 2
            if step == 2 {
                spare_meta = (delivered.seq, delivered.w, delivered.h);
                spare_pixels = delivered.into_owned_pixels().unwrap();
            } else if let Some(old) = ui_held.replace(delivered) {
                spare_meta = (old.seq, old.w, old.h);
                spare_pixels = old.into_owned_pixels().unwrap();
            }
            sender_prev = Some(next);
        }
    }
}
