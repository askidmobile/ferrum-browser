//! FLAC subframes, prediction, Rice residuals and channel reconstruction.
use super::{INVALID, Info, Res, update};

struct Bits<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn read(&mut self, width: u32) -> Res<u32> {
        if width > 32 {
            return Err(INVALID.into());
        }
        let end = self.pos + width as usize;
        let mut value = 0u64;
        for &b in self
            .bytes
            .get(self.pos / 8..end.div_ceil(8))
            .ok_or(INVALID)?
        {
            value = (value << 8) | u64::from(b);
        }
        self.pos = end;
        Ok(((value >> ((8 - end % 8) % 8)) & ((1u64 << width) - 1)) as u32)
    }

    fn signed(&mut self, width: u32) -> Res<i64> {
        if width == 0 {
            return Ok(0);
        }
        let bits = self.read(width)?;
        let shift = 32 - width;
        Ok(i64::from(((bits << shift) as i32) >> shift))
    }

    fn unary(&mut self) -> Res<u32> {
        let start = self.pos;
        loop {
            let byte = *self.bytes.get(self.pos / 8).ok_or(INVALID)?;
            let bit = self.pos % 8;
            let left = byte << bit;
            if left != 0 {
                self.pos += left.leading_zeros() as usize + 1;
                // Bounded by MAX_PACKET, including malformed frames.
                return Ok((self.pos - start - 1) as u32);
            }
            self.pos += 8 - bit;
        }
    }

    fn residual(&mut self, param: u32) -> Res<i64> {
        let quotient = self.unary()?;
        if quotient > (u32::MAX >> param) {
            return Err("FLAC residual overflow".into());
        }
        let folded = (quotient << param) | self.read(param)?;
        if folded == u32::MAX {
            return Err(INVALID.into());
        }
        Ok(i64::from(folded >> 1) ^ -i64::from(folded & 1))
    }

    fn predicted(&mut self, block: usize, width: u32, kind: u32) -> Res<Vec<i64>> {
        let fixed = kind < 32;
        let order = if fixed { kind - 8 } else { kind - 31 } as usize;
        if order >= block {
            return Err("Invalid FLAC predictor order".into());
        }
        let mut samples = Vec::with_capacity(block);
        for _ in 0..order {
            samples.push(self.signed(width)?);
        }
        // Both predictors use the same dot product. The fixed predictor
        // has implicit coefficients and no right shift (RFC 9639 §9.2.5).
        let mut coeffs = [0i64; 32];
        let shift = if fixed {
            let table: [&[i64]; 5] = [&[], &[1], &[2, -1], &[3, -3, 1], &[4, -6, 4, -1]];
            coeffs[..order].copy_from_slice(table[order]);
            0
        } else {
            let precision = self.read(4)? + 1;
            let shift = self.signed(5)?;
            if precision == 16 || shift < 0 {
                return Err("Invalid FLAC LPC parameters".into());
            }
            for c in &mut coeffs[..order] {
                *c = self.signed(precision)?;
            }
            shift as u32
        };
        let param_bits = match self.read(2)? {
            0 => 4,
            1 => 5,
            _ => return Err(INVALID.into()),
        };
        let parts = 1usize << self.read(4)?;
        let per_part = block / parts;
        if !block.is_multiple_of(parts) || per_part <= order {
            return Err("Invalid FLAC residual partition".into());
        }
        let limit = 1i64 << (width - 1);
        for part in 0..parts {
            let param = self.read(param_bits)?;
            let raw = if param == (1 << param_bits) - 1 {
                Some(self.read(5)?)
            } else {
                None
            };
            while samples.len() < (part + 1) * per_part {
                let error = match raw {
                    Some(bits) => self.signed(bits)?,
                    None => self.residual(param)?,
                };
                // At most 32 signed 15-bit coefficients and 17-bit samples.
                // Check each reconstruction before reusing it for prediction.
                let mut predicted = 0i64;
                for (j, &c) in coeffs[..order].iter().enumerate() {
                    predicted += c * samples[samples.len() - 1 - j];
                }
                let value = (predicted >> shift) + error;
                if !(-limit..limit).contains(&value) {
                    return Err("FLAC prediction out of range".into());
                }
                samples.push(value);
            }
        }
        Ok(samples)
    }

    fn subframe(&mut self, block: usize, mut width: u32) -> Res<Vec<i64>> {
        if self.read(1)? != 0 {
            return Err(INVALID.into());
        }
        let kind = self.read(6)?;
        let wasted = if self.read(1)? == 0 {
            0
        } else {
            self.unary()? + 1
        };
        if wasted >= width {
            return Err("Invalid FLAC wasted bits".into());
        }
        width -= wasted;
        let mut samples = match kind {
            0 => vec![self.signed(width)?; block],
            1 => (0..block)
                .map(|_| self.signed(width))
                .collect::<Res<Vec<_>>>()?,
            8..=12 | 32..=63 => self.predicted(block, width, kind)?,
            _ => return Err("Reserved FLAC subframe".into()),
        };
        if wasted != 0 {
            for s in &mut samples {
                *s <<= wasted;
            }
        }
        Ok(samples)
    }
}

impl Info {
    pub(crate) fn decode(&self, packet: &[u8]) -> Res<Vec<u8>> {
        let header = self.header(packet)?;
        let n = usize::from(header.block);
        // Packets from remote ranges may be fetched again after indexing.
        if packet.iter().copied().fold(0, update) != 0 {
            return Err("FLAC frame CRC mismatch".into());
        }
        let mut bits = Bits {
            bytes: packet.get(header.len..packet.len() - 2).ok_or(INVALID)?,
            pos: 0,
        };
        let assignment = packet[3] >> 4;
        let left = bits.subframe(n, if assignment == 9 { 17 } else { 16 })?;
        let mut out = Vec::with_capacity(n * usize::from(self.channels) * 2);
        let mut write = |value: i64| -> Res<()> {
            let sample = i16::try_from(value).map_err(|_| "FLAC channel overflow")?;
            out.extend_from_slice(&sample.to_le_bytes());
            Ok(())
        };
        if self.channels == 1 {
            for sample in left {
                write(sample)?;
            }
        } else {
            let right = bits.subframe(n, if matches!(assignment, 8 | 10) { 17 } else { 16 })?;
            for (a, b) in left.into_iter().zip(right) {
                let (l, r) = match assignment {
                    1 => (a, b),
                    8 => (a, a - b),
                    9 => (a + b, b),
                    10 => {
                        let mid = (a << 1) | (b & 1);
                        ((mid + b) >> 1, (mid - b) >> 1)
                    }
                    _ => return Err(INVALID.into()),
                };
                write(l)?;
                write(r)?;
            }
        }
        let padding = bits.bytes.len() * 8 - bits.pos;
        if padding > 7 || bits.read(padding as u32)? != 0 {
            return Err("Invalid FLAC frame padding".into());
        }
        Ok(out)
    }
}
