//! Whole-file decoding for Web Audio. No sound device or playback clock.
use super::{Bytes, Encoding, Format, INVALID, LIMIT, Movie, Res, Stream};
use crate::Configuration;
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
                pcm.append((rate, channels), bits, float, &data, None, max_samples)?;
            }
        } else if let Encoding::Vorbis { rate, channels } = *track.format() {
            let mut stream = Stream::open(Arc::new(track))?;
            while let Some((frame, samples)) = stream.next_vorbis(source)? {
                if cancelled() { return Err("Cancelled".into()); }
                let data: Vec<_> = samples.into_iter().flat_map(f32::to_le_bytes).collect();
                let time = PacketTime {
                    pts_us: frame.pts,
                    track_end_us: stream.track.duration,
                    coarse_opus: false,
                };
                pcm.append((rate, channels), 32, true, &data, Some(time), max_samples)?;
            }
        } else {
            // Opus carried on a millisecond timebase can round adjacent
            // timestamps in opposite directions. Only allow one tick of
            // jitter there; finer tracks keep sample-accurate edits.
            let coarse_opus = track.scale == 1_000
                && matches!(
                    track.format(),
                    Encoding::Encoded(Configuration::Opus { .. })
                );
            let mut stream = Stream::open(Arc::new(track))?;
            let mut reuse = Vec::new();
            while let Some(sample) = stream.next_into(source, true, &mut reuse)? {
                if cancelled() {
                    return Err("Cancelled".into());
                }
                let Format::Pcm { rate, channels } = sample.format else {
                    return Err(INVALID.into());
                };
                let time = PacketTime {
                    pts_us: sample.pts_us,
                    track_end_us: stream.track.duration,
                    coarse_opus,
                };
                pcm.append(
                    (rate, channels),
                    16,
                    false,
                    &sample.data,
                    Some(time),
                    max_samples,
                )?;
                reuse = sample.data;
            }
        }
        pcm.resample(target_rate, max_samples, cancelled)
    }
}

struct PacketTime {
    pts_us: i64,
    track_end_us: i64,
    coarse_opus: bool,
}

impl PacketTime {
    // Round absolute timestamps to the nearest frame. Summing per-packet
    // durations in microseconds would progressively shift e.g. 44.1 kHz AAC.
    fn frame(us: i64, rate: u32) -> i128 {
        let units = i128::from(us) * i128::from(rate);
        (units + units.signum() * 500_000) / 1_000_000
    }

    fn range(self, rate: u32, cursor: i128, frames: i128) -> (i128, i128) {
        let mut start = Self::frame(self.pts_us, rate);
        if self.coarse_opus
            && cursor > 0
            && start > 0
            && (start - cursor).abs() <= i128::from(rate) / 1_000
        {
            start = cursor;
        }
        // A decoder may return a full final packet even if the container
        // signalled a shorter duration (e.g. WebM DiscardPadding).
        let end = (start + frames).min(Self::frame(self.track_end_us, rate));
        (start, end)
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
        (rate, channels): (u32, u16),
        bits: u16,
        float: bool,
        data: &[u8],
        time: Option<PacketTime>,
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
        if self.rate != rate || self.planes.len() != channels {
            return Err("Audio format changed".into());
        }
        let stride = channels * bytes;
        let frames = (data.len() / stride) as i128;
        let cursor = self.planes[0].len() as i128;
        let (start, end) = time.map_or((cursor, cursor + frames), |time| {
            time.range(rate, cursor, frames)
        });
        // Drop pre-roll and previously written frames, and preserve silence
        // for real gaps, including positive edit offsets at the beginning.
        let first = start.max(cursor);
        if end <= first {
            return Ok(());
        }
        if end > (max / channels) as i128 {
            return Err(LIMIT.into());
        }
        let data = &data[(first - start) as usize * stride..(end - start) as usize * stride];
        for plane in &mut self.planes {
            plane
                .try_reserve((end - cursor) as usize)
                .map_err(|_| LIMIT)?;
            plane.resize(first as usize, 0.);
        }
        for frame in data.chunks_exact(stride) {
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
        let frames = self
            .planes
            .first()
            .filter(|p| !p.is_empty())
            .ok_or(INVALID)?
            .len();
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

    fn time(pts_us: i64) -> PacketTime {
        PacketTime {
            pts_us,
            track_end_us: i64::MAX,
            coarse_opus: false,
        }
    }

    #[test]
    fn trim_negative_pts_and_trailing_padding_before_resampling_and_quota() {
        let mut pcm = Pcm::default();
        let left_right = |frames: &[i16]| {
            frames
                .iter()
                .flat_map(|&s| [s, -s])
                .flat_map(i16::to_le_bytes)
                .collect::<Vec<_>>()
        };
        // A packet completely before zero must not create a silent buffer.
        pcm.append(
            (8_000, 2),
            16,
            false,
            &left_right(&[10, 20]),
            Some(time(-500)),
            4,
        )
        .unwrap();
        assert!(pcm.planes[0].is_empty());
        let packet = PacketTime {
            track_end_us: 250,
            ..time(-250)
        };
        pcm.append(
            (8_000, 2),
            16,
            false,
            &left_right(&[30, 40, 8192, 16384, 50]),
            Some(packet),
            4,
        )
        .unwrap();
        let planes = pcm.resample(16_000., 8, || false).unwrap();
        assert_eq!(planes[0], [0.25, 0.375, 0.5, 0.5]);
        assert_eq!(planes[1], [-0.25, -0.375, -0.5, -0.5]);

        let mut before_zero = Pcm::default();
        before_zero
            .append((48_000, 1), 16, false, &[0; 16], Some(time(i64::MIN)), 8)
            .unwrap();
        assert!(before_zero.resample(48_000., 8, || false).is_err());
    }

    #[test]
    fn preserve_gaps_clip_overlaps_and_bound_silence() {
        let mut pcm = Pcm::default();
        let mut append =
            |us, values: &[u8]| pcm.append((8_000, 1), 8, false, values, Some(time(us)), 8);
        append(125, &[160, 192]).unwrap(); // first frame silent
        append(625, &[224, 64]).unwrap(); // two-frame gap
        append(500, &[255, 255]).unwrap(); // already covered
        append(750, &[255, 0]).unwrap(); // one overlapping frame
        assert!(append(1000, &[160]).is_err());
        assert!(append(i64::MAX / 2, &[160]).is_err());
        assert_eq!(pcm.planes[0], [0., 0.25, 0.5, 0., 0., 0.75, -0.5, -1.]);
    }

    #[test]
    fn absolute_pts_avoid_drift_at_fractional_frame_durations() {
        let mut pcm = Pcm::default();
        // 1024/44100 seconds is not an integer number of microseconds.
        for i in 0..128 {
            let stamp = i * 1024 * 1_000_000 / 44_100;
            pcm.append(
                (44_100, 1),
                8,
                false,
                &[192; 1024],
                Some(time(stamp)),
                128 * 1024,
            )
            .unwrap();
        }
        assert_eq!(pcm.planes[0].len(), 128 * 1024);
        assert!(pcm.planes[0].iter().all(|&s| s == 0.5));
    }

    #[test]
    fn millisecond_opus_timestamp_jitter_does_not_insert_or_drop_samples() {
        let mut pcm = Pcm::default();
        // Each Opus packet spans 2.5 ms. Integer timestamps alternate
        // between 2 and 3 ms steps after subtracting the codec delay.
        for i in 0..400 {
            let stamp = (i * 5 + 1) / 2 * 1000 - 250;
            let packet = PacketTime {
                coarse_opus: true,
                ..time(stamp)
            };
            pcm.append((48_000, 1), 8, false, &[192; 120], Some(packet), 48_000)
                .unwrap();
        }
        assert_eq!(pcm.planes[0].len(), 48_000 - 12);
        assert!(pcm.planes[0].iter().all(|&s| s == 0.5));
    }

    #[test]
    #[ignore = "Requires WPT movie_5.webm and the platform Opus decoder"]
    fn wpt_opus_starts_after_codec_delay_and_ends_before_discard_padding() {
        let path = std::path::PathBuf::from(std::env::var_os("FERRUM_WPT_MEDIA").unwrap())
            .join("movie_5.webm");
        let mut bytes: Arc<[u8]> = std::fs::read(path).unwrap().into();
        let track = Movie::open(&mut bytes)
            .unwrap()
            .tracks
            .into_iter()
            .find(|t| !t.is_video())
            .unwrap();
        assert_eq!(track.delay, -3_250);
        assert_eq!(track.duration, 5_004_500);
        let mut stream = Stream::open(Arc::new(track)).unwrap();
        let first = stream
            .next_into(&mut bytes, true, &mut Vec::new())
            .unwrap()
            .unwrap();
        assert_eq!(first.pts_us, -3_250);
        let raw: Vec<_> = first
            .data
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.)
            .collect();
        let planes = Movie::decode_audio_data(&mut bytes, 48_000., 240_216, || false).unwrap();
        assert_eq!(planes[0].len(), 240_216);
        // The first 156 samples precede t=0. Compare with this machine's
        // decoder instead of assuming one particular codec implementation.
        assert_eq!(&planes[0][..raw.len() - 156], &raw[156..]);
    }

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
            pcm.append((48_000, 1), bits, float, &bytes, None, 16)
                .unwrap();
            assert_eq!(pcm.planes[0], expected);
        }
    }

    #[test]
    fn whole_file_limits_cover_all_channels_before_and_after_resampling() {
        let mut pcm = Pcm::default();
        pcm.append((24_000, 2), 16, false, &[0; 8], None, 4)
            .unwrap();
        assert!(
            pcm.append((24_000, 2), 16, false, &[0; 4], None, 4)
                .is_err()
        );
        assert!(
            pcm.append((24_000, 2), 16, false, &[0; 3], None, 8)
                .is_err()
        );
        assert!(
            pcm.append((24_000, 1), 16, false, &[0; 4], None, 8)
                .is_err()
        );
        assert!(
            pcm.append((48_000, 2), 16, false, &[0; 4], None, 8)
                .is_err()
        );
        assert!(pcm.resample(48_000., 7, || false).is_err());
    }
}
