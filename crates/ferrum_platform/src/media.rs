//! Narrow OS codec interface. The caller owns fetching, parsing, timing,
//! seeking and playback. Only compressed access units enter the decoder.
//! The platform never sees a URL, filename, DOM node or network handle.
mod color;
#[cfg(windows)]
mod com;
#[cfg(windows)]
mod dxva;
#[cfg(windows)]
mod sound;
#[cfg(windows)]
pub use sound::AudioOutput;
mod timer;
pub use timer::{Waiter, WakeSignal};
#[cfg(windows)]
mod transform;
#[cfg(windows)]
pub use transform::Decoder;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioError {
    pub message: String,
    pub recoverable: bool,
}
impl AudioError {
    pub fn recoverable(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            recoverable: true,
        }
    }
    pub fn fatal(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            recoverable: false,
        }
    }
}
impl std::fmt::Display for AudioError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for AudioError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Codec {
    H264,
    Hevc,
    Vp8,
    Vp9,
    Av1,
    Aac,
    Ac3,
    Mp3,
    Opus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Configuration {
    /// H.264/HEVC Annex B, VP8/VP9 frames or AV1 temporal units.
    Video {
        codec: Codec,
        width: u32,
        height: u32,
        fps_num: u32,
        fps_den: u32,
    },
    /// Raw MPEG-4 AAC access units and AudioSpecificConfig.
    Aac {
        rate: u32,
        channels: u16,
        config: Vec<u8>,
    },
    /// One big-endian Dolby Digital syncframe per access unit.
    Ac3 {
        rate: u32,
        channels: u16,
    },
    Mp3 {
        rate: u32,
        channels: u16,
        bytes_per_second: u32,
    },
    Opus {
        channels: u16,
    },
}
impl Configuration {
    pub fn codec(&self) -> Codec {
        match self {
            Self::Video { codec, .. } => *codec,
            Self::Aac { .. } => Codec::Aac,
            Self::Ac3 { .. } => Codec::Ac3,
            Self::Mp3 { .. } => Codec::Mp3,
            Self::Opus { .. } => Codec::Opus,
        }
    }
    pub fn validate(&self) -> Result<(), String> {
        let audio = |rate: u32, channels: u16| {
            (7350..=192000).contains(&rate) && (1..=2).contains(&channels)
        };
        let ok = match self {
            Self::Video {
                codec,
                width,
                height,
                fps_num,
                fps_den,
            } => {
                matches!(codec, Codec::H264 | Codec::Hevc | Codec::Vp8 | Codec::Vp9 | Codec::Av1)
                    && (1..=4096).contains(width)
                    && (1..=4096).contains(height)
                    && u64::from(*width) * u64::from(*height) <= 4096 * 2304
                    && *fps_den != 0
                    && *fps_num != 0
                    && u64::from(*fps_num) <= u64::from(*fps_den) * 240
            }
            Self::Aac {
                rate,
                channels,
                config,
            } => audio(*rate, *channels) && (2..=64).contains(&config.len()),
            Self::Ac3 { rate, channels } => {
                matches!(rate, 32000 | 44100 | 48000) && (1..=6).contains(channels)
            }
            Self::Mp3 {
                rate,
                channels,
                bytes_per_second,
            } => audio(*rate, *channels) && *bytes_per_second <= 64000,
            Self::Opus { channels } => audio(48000, *channels),
        };
        ok.then_some(())
            .ok_or_else(|| "Unsupported decoder configuration".into())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// 8-bit Y plane followed by interleaved U,V. Pitch and rows can
    /// include macroblock padding outside the visible area.
    Nv12 {
        width: u32,
        height: u32,
        pitch: u32,
        rows: u32,
        bt709: bool,
        full: bool,
    },
    /// Interleaved signed 16-bit little-endian audio.
    Pcm { rate: u32, channels: u16 },
}

#[derive(Debug)]
pub struct Sample {
    pub format: Format,
    pub pts_us: i64,
    pub duration_us: i64,
    pub data: Vec<u8>,
}
#[cfg(not(windows))]
pub struct Decoder;
#[cfg(not(windows))]
impl Decoder {
    pub fn supports(_: Codec) -> bool {
        false
    }
    pub fn is_hardware_accelerated(&self) -> bool {
        false
    }
    pub fn open(_: &Configuration) -> Result<Self, String> {
        Err("No platform decoder".into())
    }
    pub fn open_after(cfg: &Configuration, _: Option<Self>) -> Result<Self, String> {
        Self::open(cfg)
    }
    pub fn submit(
        &mut self,
        _data: &[u8],
        _time: i64,
        _duration: i64,
        _key: bool,
    ) -> Result<(), String> {
        Err("No platform decoder".into())
    }
    pub fn receive(&mut self) -> Result<Option<Sample>, String> {
        Ok(None)
    }
    pub fn receive_into(&mut self, _reuse: &mut Vec<u8>) -> Result<Option<Sample>, String> {
        Ok(None)
    }
    pub fn finish(&mut self) -> Result<(), String> {
        Ok(())
    }
    pub fn flush(&mut self) -> Result<(), String> {
        Ok(())
    }
}

#[cfg(not(windows))]
pub struct AudioOutput;
#[cfg(not(windows))]
impl AudioOutput {
    pub fn open(_rate: u32, _channels: u16) -> Result<Self, AudioError> {
        Err(AudioError::fatal("No audio device"))
    }
    pub fn queued(&self) -> Result<u32, AudioError> {
        Ok(0)
    }
    pub fn buffered_us(&self) -> Result<i64, AudioError> {
        Ok(0)
    }
    pub fn played_us(&self) -> Option<i64> {
        None
    }
    pub fn capacity_us(&self) -> i64 {
        0
    }
    pub fn submit(&mut self, _samples: &[i16]) -> Result<usize, AudioError> {
        Err(AudioError::fatal("No audio device"))
    }
    pub fn submit_scaled(&mut self, _samples: &[i16], _gain: f32) -> Result<usize, AudioError> {
        Err(AudioError::fatal("No audio device"))
    }
    pub fn reset(&mut self) -> Result<(), AudioError> {
        Ok(())
    }
}
