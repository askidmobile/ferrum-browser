//! Media MIME strings for HTMLMediaElement and MediaSource. Be
//! conservative: accepting a prefix such as "avc1" is not sufficient to
//! promise support for arbitrary profiles or encrypted content.
use super::{Codec, Decoder};

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub enum Container {
    Mp4,
    Webm,
    Wave,
    Mp3,
    Aac,
}
#[derive(PartialEq, Eq, Clone, Debug)]
pub struct MediaType {
    pub container: Container,
    pub video: bool,
    pub codecs: Vec<Codec>,
}

fn parse_codec(container: Container, raw: &str) -> Option<Codec> {
    let mut parts = raw.split('.');
    let id = parts.next()?;
    use Container::*;
    match (container, id) {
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
        (Webm | Mp4, "opus") if raw == "opus" => Some(Codec::Opus),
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
            "audio/wav" | "audio/wave" | "audio/x-wav" => Container::Wave,
            "audio/mp3" | "audio/mpeg" => Container::Mp3,
            "audio/aac" => Container::Aac,
            _ => return None,
        };
        let mut codecs = Vec::new();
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
            if container == Container::Wave && matches!(x, "1" | "3") {
                continue;
            }
            for raw in x.split(',') {
                let codec = parse_codec(container, raw.trim())?;
                if !video && matches!(codec, Codec::H264 | Codec::Vp8 | Codec::Vp9 | Codec::Av1) {
                    return None;
                }
                if !codecs.contains(&codec) {
                    codecs.push(codec);
                }
            }
        }
        Some(Self {
            container,
            video,
            codecs,
        })
    }
    pub fn supported(&self) -> bool {
        if self.codecs.is_empty() {
            match self.container {
                Container::Wave => true,
                Container::Mp3 => Decoder::supports(Codec::Mp3),
                Container::Mp4 if self.video => Decoder::supports(Codec::H264),
                Container::Mp4 | Container::Aac => Decoder::supports(Codec::Aac),
                Container::Webm if self.video => Decoder::supports(Codec::Vp9) || Decoder::supports(Codec::Vp8),
                Container::Webm => Decoder::supports(Codec::Opus),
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
    if kind.codecs.is_empty() && !matches!(kind.container, Container::Mp3 | Container::Aac) {
        "maybe"
    } else {
        "probably"
    }
}

#[test]
fn mime_and_codec_labels() {
    for name in [
        r#"video/mp4; codecs="avc1.42E01E, mp4a.40.2""#,
        "audio/wav",
        "audio/mpeg",
        "video/webm; codecs=vp09.00.10.08",
        r#"video/webm; codecs="vp8, opus""#,
        "video/webm; codecs=vp8.0",
        "video/mp4; codecs=av01.0.05M.08",
        "audio/webm; codecs=opus",
    ] {
        assert!(MediaType::parse(name).is_some(), "{name}");
    }
    for name in [
        "application/octet-stream",
        "video/mp4; codecs=hvc1",
        "video/mp4; codecs=avc1.6E001F",
        "audio/webm; codecs=vp9",
        "audio/webm; codecs=vp8",
        "video/mp4; codecs=vp8",
        "video/webm; codecs=vp8.1",
        "audio/mpeg;codecs=mp4a.40.2",
        "video/mp4;codecs=unknown",
    ] {
        assert!(MediaType::parse(name).is_none(), "{name}");
    }
}
