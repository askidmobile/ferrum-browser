//! Whole-file decoding for Web Audio. No sound device or playback clock.
use super::{Bytes, Encoding, Format, INVALID, LIMIT, Movie, Res, Stream};
use std::sync::Arc;

impl Movie {
    /// Decode the first audio track to non-interleaved floats. Bound both
    /// intermediate and resampled signal sizes, including all channels.
    pub fn decode_audio_data(
        source: &mut dyn Bytes,
        target_rate: f32,
        max_samples: usize,
        cancelled: impl Fn() -> bool,
    ) -> Res<Vec<Vec<f32>>> {
        if !target_rate.is_finite() || target_rate <= 0.0 || cancelled() {
            return Err(INVALID.into());
        }
        let track = Self::open(source)?
            .tracks
            .into_iter()
            .find(|t| !t.is_video())
            .ok_or("No audio track")?;
        let mut pcm = Pcm::default();
        if let Encoding::Pcm {
            rate,
            channels,
            bits,
            float,
        } = *track.format()
        {
            // Playback converts raw PCM to i16 for the device. Retain the
            // original 24/32-bit precision when producing a float buffer.
            for frame in &track.frames {
                if cancelled() {
                    return Err("Cancelled".into());
                }
                let data = track.packet(frame, source)?;
                pcm.append(rate, channels, bits, float, &data, max_samples)?;
            }
        } else {
            let mut stream = Stream::open(Arc::new(track))?;
            let mut reuse = Vec::new();
            while let Some(sample) = stream.next_into(source, true, &mut reuse)? {
                if cancelled() {
                    return Err("Cancelled".into());
                }
                let Format::Pcm { rate, channels } = sample.format else {
                    return Err(INVALID.into());
                };
                pcm.append(rate, channels, 16, false, &sample.data, max_samples)?;
                reuse = sample.data;
            }
        }
        pcm.resample(target_rate, max_samples, cancelled)
    }
}

#[derive(Default)]
struct Pcm {
    rate: u32,
    planes: Vec<Vec<f32>>,
}

impl Pcm {
    fn append(
        &mut self,
        rate: u32,
        channels: u16,
        bits: u16,
        float: bool,
        data: &[u8],
        max: usize,
    ) -> Res<()> {
        let channels = usize::from(channels);
        let bytes = usize::from(bits) / 8;
        if !(1..=32).contains(&channels)
            || rate == 0
            || !matches!(bits, 8 | 16 | 24 | 32)
            || (float && bits != 32)
            || data.is_empty()
            || !data.len().is_multiple_of(channels * bytes)
        {
            return Err(INVALID.into());
        }
        if self.planes.is_empty() {
            self.rate = rate;
            self.planes.resize_with(channels, Vec::new);
        }
        let frames = data.len() / (channels * bytes);
        if self.rate != rate || self.planes.len() != channels {
            return Err("Audio format changed".into());
        }
        if self.planes[0].len().saturating_add(frames) > max / channels {
            return Err(LIMIT.into());
        }
        for plane in &mut self.planes {
            plane.try_reserve(frames).map_err(|_| LIMIT)?;
        }
        for frame in data.chunks_exact(channels * bytes) {
            for (plane, sample) in self.planes.iter_mut().zip(frame.chunks_exact(bytes)) {
                let value = match *sample {
                    [a] => (a as f32 - 128.) / 128.,
                    [a, b] => i16::from_le_bytes([a, b]) as f32 / 32768.,
                    [a, b, c] => i32::from_le_bytes([0, a, b, c]) as f32 / 2147483648.,
                    [a, b, c, d] if float => f32::from_le_bytes([a, b, c, d]),
                    [a, b, c, d] => i32::from_le_bytes([a, b, c, d]) as f32 / 2147483648.,
                    _ => return Err(INVALID.into()),
                };
                if !value.is_finite() {
                    return Err(INVALID.into());
                }
                plane.push(value);
            }
        }
        Ok(())
    }

    fn resample(
        mut self,
        target: f32,
        max: usize,
        cancelled: impl Fn() -> bool,
    ) -> Res<Vec<Vec<f32>>> {
        let frames = self.planes.first().ok_or(INVALID)?.len();
        if self.rate as f32 == target {
            return Ok(self.planes);
        }
        let step = f64::from(self.rate) / f64::from(target);
        let count = (frames as f64 / step).round().max(1.) as usize;
        if count > max / self.planes.len() {
            return Err(LIMIT.into());
        }
        for plane in &mut self.planes {
            let mut out = Vec::new();
            out.try_reserve_exact(count).map_err(|_| LIMIT)?;
            for i in 0..count {
                if i % 4096 == 0 && cancelled() {
                    return Err("Cancelled".into());
                }
                let pos = i as f64 * step;
                let left = (pos as usize).min(frames - 1);
                if step < 1. {
                    let a = f64::from(plane[left]);
                    let b = f64::from(plane[(left + 1).min(frames - 1)]);
                    out.push((a + (b - a) * pos.fract()) as f32);
                } else {
                    // Average the input interval, including fractional edges.
                    let end = (pos + step).min(frames as f64);
                    let mut sum = 0.;
                    for (offset, &sample) in plane[left..end.ceil() as usize].iter().enumerate() {
                        let at = (left + offset) as f64;
                        sum += f64::from(sample) * ((at + 1.).min(end) - at.max(pos));
                    }
                    out.push((sum / (end - pos)) as f32);
                }
            }
            *plane = out;
        }
        Ok(self.planes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integral_and_float_pcm_preserve_sub_i16_precision() {
        for (bits, float, bytes, expected) in [
            (8, false, vec![0, 128, 192], vec![-1., 0., 0.5]),
            (
                24,
                false,
                vec![1, 0, 0, 0, 0, 128],
                vec![1. / 8388608., -1.],
            ),
            (32, false, vec![1, 0, 0, 0], vec![1. / 2147483648.]),
            (32, true, 0.234567f32.to_le_bytes().to_vec(), vec![0.234567]),
        ] {
            let mut pcm = Pcm::default();
            pcm.append(48_000, 1, bits, float, &bytes, 16).unwrap();
            assert_eq!(pcm.planes[0], expected);
        }
    }

    #[test]
    fn whole_file_limits_cover_all_channels_before_and_after_resampling() {
        let mut pcm = Pcm::default();
        pcm.append(24_000, 2, 16, false, &[0; 8], 4).unwrap();
        assert!(pcm.append(24_000, 2, 16, false, &[0; 4], 4).is_err());
        assert!(pcm.append(24_000, 2, 16, false, &[0; 3], 8).is_err());
        assert!(pcm.append(24_000, 1, 16, false, &[0; 4], 8).is_err());
        assert!(pcm.append(48_000, 2, 16, false, &[0; 4], 8).is_err());
        assert!(pcm.resample(48_000., 7, || false).is_err());
    }
}
