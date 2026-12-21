//! Configuration and random access checks for supported 8-bit video profiles.
//! No container parsing is performed here. AVC without a description uses
//! Annex B, as specified by the WebCodecs AVC registration.
use ferrum_media::{Codec, Configuration, Decoder};

#[derive(Copy, Clone)]
pub(super) enum StreamFormat {
    Vp9,
    Avc(u32, u32),
    Av1(u32, u32),
}
impl StreamFormat {
    pub(super) fn for_codec(
        codec: &str,
        size: Option<(u32, u32)>,
        description: bool,
    ) -> Option<Self> {
        let candidate = if vp9(codec) {
            Self::Vp9
        } else {
            let (w, h) = size?;
            if !description && avc(codec) {
                Self::Avc(w, h)
            } else if av1(codec) {
                Self::Av1(w, h)
            } else {
                return None;
            }
        };
        if let Some((w, h)) = size {
            candidate.config(w, h).validate().ok()?;
        }
        Some(candidate)
    }
    pub(super) fn supported(self) -> bool {
        Decoder::supports(self.codec())
    }
    fn codec(self) -> Codec {
        match self {
            Self::Vp9 => Codec::Vp9,
            Self::Avc(..) => Codec::H264,
            Self::Av1(..) => Codec::Av1,
        }
    }
    pub(super) fn config(self, width: u32, height: u32) -> Configuration {
        Configuration::Video {
            codec: self.codec(),
            width,
            height,
            fps_num: 30,
            fps_den: 1,
        }
    }
    pub(super) fn dimensions(self, data: &[u8]) -> Option<(u32, u32)> {
        let (w, h) = match self {
            Self::Vp9 => vp9_dimensions(data)?,
            Self::Avc(w, h) if avc_key(data) => (w, h),
            Self::Av1(w, h) if av1_key(data) => (w, h),
            _ => return None,
        };
        self.config(w, h).validate().ok()?;
        Some((w, h))
    }
    pub(super) fn visible(self, data: &[u8]) -> bool {
        // A VP9 frame with show_existing_frame or show_frame set yields
        // a presentation timestamp. An AV1 chunk contains a temporal unit.
        !matches!(self, Self::Vp9) || data.first().is_some_and(|b| b & 0x0a != 0)
    }
}

fn avc(codec: &str) -> bool {
    let Some(profile) = codec
        .strip_prefix("avc1.")
        .or_else(|| codec.strip_prefix("avc3."))
    else {
        return false;
    };
    profile.len() == 6
        && profile.as_bytes().iter().all(u8::is_ascii_hexdigit)
        && matches!(
            u8::from_str_radix(&profile[..2], 16),
            Ok(0x42 | 0x4d | 0x58 | 0x64)
        )
        && matches!(
            u8::from_str_radix(&profile[4..], 16),
            Ok(10..=13 | 20..=22 | 30..=32 | 40..=42 | 50..=52)
        )
}
fn av1(codec: &str) -> bool {
    let Some(tier) = codec
        .strip_prefix("av01.0.")
        .and_then(|s| s.strip_suffix(".08"))
    else {
        return false;
    };
    let [a, b, t] = tier.as_bytes() else {
        return false;
    };
    if !a.is_ascii_digit() || !b.is_ascii_digit() {
        return false;
    }
    let level = (a - b'0') * 10 + (b - b'0');
    level <= 19 && (*t == b'M' || (*t == b'H' && level >= 8))
}

// An IDR access unit must include both parameter sets before the slice.
fn avc_key(data: &[u8]) -> bool {
    let mut sps = false;
    let mut pps = false;
    let mut zeros = 0usize;
    for (i, &b) in data.iter().enumerate() {
        if b == 0 {
            zeros += 1;
            continue;
        }
        if b == 1 && zeros >= 2 {
            let Some(&nal) = data.get(i + 1) else {
                return false;
            };
            if nal & 0x80 != 0 {
                return false;
            }
            match nal & 0x1f {
                7 => sps = true,
                8 => pps = true,
                5 => return sps && pps,
                1..=4 => return false,
                _ => {}
            }
        }
        zeros = 0;
    }
    false
}

// Low-overhead AV1 OBUs carry a LEB128 payload size, up to eight bytes.
// A key chunk starts with a sequence header before the first frame header.
fn av1_key(mut data: &[u8]) -> bool {
    let mut reduced = None;
    while let Some((&header, rest)) = data.split_first() {
        if header & 0x83 != 0x02 {
            return false;
        }
        data = if header & 4 != 0 {
            let Some(tail) = rest.get(1..) else {
                return false;
            };
            tail
        } else {
            rest
        };
        let mut size = 0u64;
        let mut shift = 0;
        loop {
            let Some((&part, tail)) = data.split_first() else {
                return false;
            };
            data = tail;
            size |= u64::from(part & 0x7f) << shift;
            if part & 0x80 == 0 {
                break;
            }
            shift += 7;
            if shift >= 56 {
                return false;
            }
        }
        if size > data.len() as u64 {
            return false;
        }
        let (payload, tail) = data.split_at(size as usize);
        data = tail;
        match (header >> 3) & 0xf {
            1 => {
                let Some(&seq) = payload.first() else {
                    return false;
                };
                if seq >> 5 != 0 {
                    return false;
                }
                reduced = Some(seq & 8 != 0);
            }
            3 | 6 => {
                return reduced
                    .is_some_and(|still| payload.first().is_some_and(|v| still || v & 0xe0 == 0));
            }
            _ => {}
        }
    }
    false
}

fn vp9(codec: &str) -> bool {
    let Some(rest) = codec.strip_prefix("vp09.00.") else {
        return false;
    };
    let mut fields = rest.split('.');
    if !matches!(
        fields.next(),
        Some("10" | "11" | "20" | "21" | "30" | "31" | "40" | "41" | "50" | "51" | "52")
    ) || fields.next() != Some("08")
    {
        return false;
    }
    // Optional chroma, primaries, transfer, matrix, and range fields.
    let Some(chroma) = fields.next() else {
        return true;
    };
    matches!(chroma, "00" | "01")
        && matches!(fields.next(), Some("01" | "02" | "06"))
        && matches!(fields.next(), Some("01" | "02" | "06" | "13"))
        && matches!(fields.next(), Some("01" | "02" | "06"))
        && matches!(fields.next(), Some("00" | "01"))
        && fields.next().is_none()
}

// VP9 profile 0 key frame. The width and height fields follow the sync
// code, color space and range flags. These are the actual coded dimensions,
// even when a caller omits the size hint in VideoDecoderConfig.
fn vp9_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    if data.len() < 9
        || data[0] & 0xfc != 0x80
        || data[1..4] != [0x49, 0x83, 0x42]
        || data[4] >> 5 == 7
    {
        return None;
    }
    let bits = u64::from_be_bytes([0, 0, 0, data[4], data[5], data[6], data[7], data[8]]);
    let width = ((bits >> 20) & 0xffff) as u32 + 1;
    let height = ((bits >> 4) & 0xffff) as u32 + 1;

    Some((width, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_access_requires_in_band_headers_and_bounded_payload_sizes() {
        let annex_b = [0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 1, 0, 0, 1, 0x65, 1];
        assert!(avc_key(&annex_b));
        assert!(!avc_key(&annex_b[6..]));
        assert!(!avc_key(&annex_b[..11]));
        assert!(!avc_key(&[0, 0, 1]));
        let temporal_unit = [0x0a, 1, 0x00, 0x32, 1, 0x10];
        assert!(av1_key(&temporal_unit));
        assert!(!av1_key(&temporal_unit[3..]));
        assert!(!av1_key(&[0x0a, 1, 0x00, 0x32, 1, 0x80]));
        assert!(!av1_key(&[0x0a, 1, 0x00, 0x32, 2, 0x10]));
        assert!(!av1_key(&[0x0a, 255, 255, 255, 255, 255, 255, 255, 255, 0]));
        assert_eq!(
            StreamFormat::Vp9.dimensions(&[0x82, 0x49, 0x83, 0x42, 0, 0x13, 0xf0, 0x0e, 0xf6]),
            Some((320, 240))
        );
        assert_eq!(
            StreamFormat::Vp9.dimensions(&[0x82, 0x49, 0x83, 0x42, 0, 0xff, 0xf0, 0xff, 0xf6]),
            None
        );
    }
}
