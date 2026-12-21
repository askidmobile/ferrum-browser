//! Media MIME strings for HTMLMediaElement and MediaSource. Be
//! conservative: accepting a prefix such as "avc1" is not sufficient to
//! promise support for arbitrary profiles or encrypted content.
use super::{Codec, Decoder};

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub enum Container {
    Mp4,
    Webm,
    Ogg,
    Wave,
    Mp3,
    Aac,
    Flac,
}
#[derive(PartialEq, Eq, Clone, Debug)]
pub struct MediaType {
    pub container: Container,
    pub video: bool,
    /// Native audio uses its own packet decoder, not a platform transform.
    pub vorbis: bool,
    pub codecs: Vec<Codec>,
}

// The video path emits 8-bit NV12 only. Limit the HEVC capability to
// Main, up to level 5.2, and reject High tier below level 4.
pub fn hevc_main_profile(profile: u8, level: u8) -> bool {
    profile & 0xdf == 1
        && matches!(level, 30 | 60 | 63 | 90 | 93 | 120 | 123 | 150 | 153 | 156)
        && (profile & 0x20 == 0 || level >= 120)
}

/// Check a single fully qualified WebCodecs HEVC identifier without
/// constructing a synthetic MIME string from script-supplied text.
pub fn hevc_main_codec(codec: &str) -> bool {
    let mut parts = codec.split('.');
    matches!(parts.next(), Some("hvc1" | "hev1")) && hevc_main(parts).is_some()
}

// ISO/IEC 14496-15 Annex E. Profile space 0, profile_idc 1 (Main),
// 32 compatibility flags in hex, tier/level, up to six constraint bytes.
fn hevc_main(mut parts: std::str::Split<'_, char>) -> Option<Codec> {
    if parts.next()? != "1" {
        return None;
    }
    let flags = parts.next()?;
    if !(1..=8).contains(&flags.len()) || !flags.bytes().all(|x| x.is_ascii_hexdigit()) {
        return None;
    }
    let tier_level = parts.next()?;
    let (tier, level) = tier_level.split_at_checked(1)?;
    if !matches!(tier, "l" | "h" | "L" | "H")
        || !(2..=3).contains(&level.len())
        || !level.bytes().all(|x| x.is_ascii_digit())
        || !hevc_main_profile(
            if tier.eq_ignore_ascii_case("h") {
                0x21
            } else {
                1
            },
            level.parse().ok()?,
        )
    {
        return None;
    }
    for (i, byte) in parts.enumerate() {
        if i >= 6 || byte.len() != 2 || !byte.bytes().all(|x| x.is_ascii_hexdigit()) {
            return None;
        }
    }
    Some(Codec::Hevc)
}

fn parse_codec(container: Container, raw: &str) -> Option<Codec> {
    let mut parts = raw.split('.');
    let id = parts.next()?;
    use Container::*;
    match (container, id) {
        (Mp4, "hvc1" | "hev1") => hevc_main(parts),
        (Mp4, "ac-3") if raw == "ac-3" => Some(Codec::Ac3),
        (Mp4, "avc1" | "avc3") => {
            if let Some(profile) = parts.next() {
                if profile.len() != 6
                    || !profile.bytes().all(|b| b.is_ascii_hexdigit())
                    || parts.next().is_some()
                {
                    return None;
                }
                if !matches!(&profile[..2], "42" | "4d" | "58" | "64")
                    || u8::from_str_radix(&profile[4..], 16).ok()? > 52
                {
                    return None;
                }
            }
            Some(Codec::H264)
        }
        (Mp4, "mp4a") if matches!(raw, "mp4a.40.2" | "mp4a.40.5" | "mp4a.40.29") => {
            Some(Codec::Aac)
        }
        (Webm, "vp8") if matches!(raw, "vp8" | "vp8.0") => Some(Codec::Vp8),
        (Webm, "vp9") if matches!(raw, "vp9" | "vp9.0") => Some(Codec::Vp9),
        (Webm | Mp4, "vp09") => {
            let p = parts.collect::<Vec<_>>();
            if !matches!(p.len(), 3 | 8)
                || p[0] != "00"
                || p[2] != "08"
                || p.iter().any(|v| v.len() != 2 || v.parse::<u8>().is_err())
            {
                return None;
            }
            Some(Codec::Vp9)
        }
        (Webm | Mp4, "av01") => {
            let p = parts.collect::<Vec<_>>();
            if !matches!(p.len(), 3 | 9)
                || p[0] != "0"
                || p[2] != "08"
                || p[1].len() != 3
                || !p[1].as_bytes()[..2].iter().all(u8::is_ascii_digit)
                || !matches!(p[1].as_bytes()[2], b'm' | b'h')
                || p[3..]
                    .iter()
                    .any(|v| v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()))
            {
                return None;
            }
            Some(Codec::Av1)
        }
        (Webm | Mp4 | Ogg, "opus") if raw == "opus" => Some(Codec::Opus),
        (Mp3, "mp3") if raw == "mp3" => Some(Codec::Mp3),
        _ => None,
    }
}

impl MediaType {
    pub fn parse(s: &str) -> Option<Self> {
        if !s.is_ascii() || s.len() > 1024 {
            return None;
        }
        let text = s.to_ascii_lowercase();
        let mut params = text.split(';');
        let mime = params.next()?.trim();
        let video = mime.starts_with("video/");
        let container = match mime {
            "video/mp4" | "audio/mp4" | "video/x-m4v" | "audio/x-m4a" => Container::Mp4,
            "video/webm" | "audio/webm" => Container::Webm,
            "audio/ogg" => Container::Ogg,
            "audio/wav" | "audio/wave" | "audio/x-wav" => Container::Wave,
            "audio/mp3" | "audio/mpeg" => Container::Mp3,
            "audio/aac" => Container::Aac,
            "audio/flac" | "audio/x-flac" => Container::Flac,
            _ => return None,
        };
        let mut codecs = Vec::new();
        let mut vorbis = false;
        let mut seen = false;
        for param in params {
            if param.trim().is_empty() {
                continue;
            }
            let (name, value) = param.trim().split_once('=')?;
            if name.trim() != "codecs" {
                continue;
            }
            if seen {
                return None;
            }
            seen = true;
            let x = value.trim();
            let x = if let Some(x) = x.strip_prefix('"') {
                x.strip_suffix('"')?
            } else {
                x
            };
            if (container == Container::Wave && matches!(x, "1" | "3"))
                || (container == Container::Flac && x == "flac")
            {
                continue;
            }
            for raw in x.split(',') {
                if matches!(container, Container::Webm | Container::Ogg) && raw.trim() == "vorbis" {
                    vorbis = true;
                    continue;
                }
                let codec = parse_codec(container, raw.trim())?;
                if !video
                    && matches!(
                        codec,
                        Codec::H264 | Codec::Hevc | Codec::Vp8 | Codec::Vp9 | Codec::Av1
                    )
                {
                    return None;
                }
                if !codecs.contains(&codec) {
                    codecs.push(codec);
                }
            }
        }
        if vorbis && codecs.contains(&Codec::Opus) {
            return None;
        }
        Some(Self {
            container,
            video,
            vorbis,
            codecs,
        })
    }
    /// Restrictions on the audio configuration that the MIME label alone
    /// cannot express. Unspecified parameters leave the choice to the file.
    pub fn accepts_audio_config(&self, layout: Option<&str>, rate: Option<u32>) -> bool {
        // Ogg and WebM audio can only select Vorbis or Opus here. Both
        // decoders are mono/stereo. An unspecified codec can use the full
        // Vorbis range, which also includes the Opus 48 kHz output clock.
        if matches!(self.container, Container::Ogg | Container::Webm) {
            return layout.is_none_or(|s| matches!(s, "1" | "1.0" | "2" | "2.0"))
                && rate.is_none_or(|hz| {
                    if self.codecs.contains(&Codec::Opus) {
                        hz == 48_000
                    } else {
                        (7350..=192000).contains(&hz)
                    }
                });
        }
        if self.container == Container::Flac {
            return rate.is_none_or(|r| crate::flac::SAMPLE_RATES.contains(&r))
                && layout.is_none_or(|s| matches!(s, "1" | "1.0" | "2" | "2.0"));
        }
        if self.codecs.contains(&Codec::Ac3) {
            return rate.is_none_or(|r| matches!(r, 32000 | 44100 | 48000))
                && layout.is_none_or(|s| {
                    let (base, lfe) = s.split_once('.').unwrap_or((s, "0"));
                    matches!(base.parse::<u8>(), Ok(1..=5)) && matches!(lfe, "0" | "1") || s == "6"
                });
        }
        true
    }

    pub fn supported(&self) -> bool {
        if self.codecs.is_empty() && !self.vorbis {
            match self.container {
                Container::Wave | Container::Flac => true,
                Container::Mp3 => Decoder::supports(Codec::Mp3),
                Container::Mp4 if self.video => Decoder::supports(Codec::H264),
                Container::Mp4 | Container::Aac => Decoder::supports(Codec::Aac),
                Container::Webm if self.video => {
                    Decoder::supports(Codec::Vp9) || Decoder::supports(Codec::Vp8)
                }
                Container::Webm | Container::Ogg => true,
            }
        } else {
            self.codecs.iter().copied().all(Decoder::supports)
        }
    }
}
pub fn can_play_type(mime: &str) -> &'static str {
    let Some(kind) = MediaType::parse(mime) else {
        return "";
    };
    if !kind.supported() {
        return "";
    }
    if kind.codecs.is_empty()
        && !kind.vorbis
        && !matches!(
            kind.container,
            Container::Mp3 | Container::Aac | Container::Flac
        )
    {
        "maybe"
    } else {
        "probably"
    }
}

#[test]
fn audio_configuration_limits_match_the_decoder_paths() {
    for container in ["audio/ogg", "audio/webm"] {
        for suffix in ["", ";codecs=vorbis", ";codecs=opus"] {
            let kind = MediaType::parse(&format!("{container}{suffix}")).unwrap();
            assert!(kind.accepts_audio_config(None, None));
            for layout in ["1", "1.0", "2", "2.0"] {
                assert!(kind.accepts_audio_config(Some(layout), Some(48000)));
            }
            for layout in ["2.1", "4", "5.1", "6"] {
                assert!(!kind.accepts_audio_config(Some(layout), Some(48000)));
            }
            assert!(!kind.accepts_audio_config(None, Some(7349)));
            assert!(!kind.accepts_audio_config(None, Some(192001)));
            assert_eq!(kind.accepts_audio_config(Some("2"), Some(44100)), suffix != ";codecs=opus");
        }
    }
    let flac = MediaType::parse("audio/flac").unwrap();
    assert!(flac.accepts_audio_config(Some("1"), Some(7350)));
    assert!(flac.accepts_audio_config(Some("2.0"), Some(192000)));
    assert!(!flac.accepts_audio_config(Some("2.1"), Some(48000)));
    assert!(!flac.accepts_audio_config(None, Some(192001)));
    let ac3 = MediaType::parse("audio/mp4; codecs=ac-3").unwrap();
    assert!(ac3.accepts_audio_config(Some("2"), Some(44100)));
    assert!(ac3.accepts_audio_config(Some("5.1"), Some(48000)));
    assert!(!ac3.accepts_audio_config(Some("7.1"), Some(48000)));
    assert!(!ac3.accepts_audio_config(None, Some(96000)));
}

#[test]
fn mime_and_codec_labels() {
    for name in [
        r#"video/mp4; codecs="avc1.42E01E, mp4a.40.2""#,
        "audio/wav",
        "audio/mpeg",
        "audio/flac",
        "audio/x-flac",
        "audio/flac; codecs=flac",
        r#"audio/mp4; codecs="ac-3""#,
        "video/webm; codecs=vp09.00.10.08",
        r#"video/webm; codecs="vp8, opus""#,
        "video/webm; codecs=vp8.0",
        "video/mp4; codecs=av01.0.05M.08",
        "video/mp4; codecs=hev1.1.6.L93.B0",
        "video/mp4; codecs=hvc1.1.6.L60.90",
        "audio/webm; codecs=opus",
    ] {
        assert!(MediaType::parse(name).is_some(), "{name}");
    }
    for name in [
        "application/octet-stream",
        "video/mp4; codecs=hvc1",
        "video/mp4; codecs=hvc1.2.4.L93.B0",
        "video/mp4; codecs=hev1.1.6.H93.B0",
        "video/mp4; codecs=hev1.1.6.L90.00.00.00.00.00.00.01",
        "video/mp4; codecs=hvc1.1.6.L99.00",
        "video/mp4; codecs=hvc1.1.6.L90.ZZ",
        "video/webm; codecs=hvc1.1.6.L93.B0",
        "audio/mp4; codecs=hev1.1.6.L93.B0",
        "video/mp4; codecs=avc1.6E001F",
        "audio/webm; codecs=vp9",
        "audio/webm; codecs=ac-3",
        "audio/mp4; codecs=flac",
        "audio/flac; codecs=mp3",
        "video/flac",
        "audio/mp4; codecs=ec-3",
        "audio/mp4; codecs=ac-3.0",
        "audio/webm; codecs=vp8",
        "video/mp4; codecs=vp8",
        "video/webm; codecs=vp8.1",
        "audio/mpeg;codecs=mp4a.40.2",
        "video/mp4;codecs=unknown",
    ] {
        assert!(MediaType::parse(name).is_none(), "{name}");
    }
}
