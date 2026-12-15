//! Shared-mode, nonblocking WASAPI sink. No microphone, exclusive mode,
//! session level or endpoint volume APIs are used.
//! Requests a 250 ms buffer for stall resilience, falls back to the endpoint's
//! native mix format with linear resampling if AUTOCONVERTPCM is rejected,
//! applies click-free software gain ramping, and exposes `IAudioClock` timing.
use super::{AudioError, com::*};
use std::ptr;

const ENUM: Guid = guid(0xbcde0395_e52f_467c_8e3d_c4579291692e);
const I_ENUM: Guid = guid(0xa95664d2_9614_4f35_a746_de8db63617e6);
const CLIENT: Guid = guid(0x1cb9ad4c_dbfa_4c32_b178_c2f568a703b2);
const RENDER: Guid = guid(0xf294acfc_3146_4483_a7bf_addca7c260e2);
const CLOCK: Guid = guid(0xcd63314f_3fba_4a1b_812c_ef96358728e7);
const SUBTYPE_PCM: Guid = guid(0x00000001_0000_0010_8000_00aa00389b71);
const SUBTYPE_IEEE_FLOAT: Guid = guid(0x00000003_0000_0010_8000_00aa00389b71);

// 250 ms in 100-nanosecond units: absorbs brief OS/decode hiccups without underrun.
const BUFFER_DURATION_100NS: i64 = 2_500_000;
const GAIN_RAMP_FRAMES: u32 = 128;

#[repr(C, packed(1))]
struct Wave {
    tag: u16,
    channels: u16,
    rate: u32,
    bytes: u32,
    block: u16,
    bits: u16,
    extra: u16,
}

#[repr(C, packed(1))]
struct WaveExtensible {
    wave: Wave,
    valid_bits: u16,
    channel_mask: u32,
    sub_format: Guid,
}

struct CoMem(*mut u8);
impl Drop for CoMem {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: pointer returned by CoTaskMemAlloc (e.g. GetMixFormat).
            unsafe {
                CoTaskMemFree(self.0.cast());
            }
        }
    }
}

fn is_recoverable_hr(hr: i32) -> bool {
    matches!(
        hr as u32,
        0x8889_0001 // AUDCLNT_E_NOT_INITIALIZED
            | 0x8889_0004 // AUDCLNT_E_DEVICE_INVALIDATED
            | 0x8889_000f // AUDCLNT_E_ENDPOINT_CREATE_FAILED
            | 0x8889_0010 // AUDCLNT_E_SERVICE_NOT_RUNNING
            | 0x8889_0026 // AUDCLNT_E_RESOURCES_INVALIDATED
            | 0x8007_0490 // E_NOTFOUND (default audio device temporarily absent)
            | 0x8001_0108 // RPC_E_DISCONNECTED
            | 0x8007_06ba // RPC_S_SERVER_UNAVAILABLE
    )
}

fn check_audio(hr: i32, op: &str) -> Result<(), AudioError> {
    if hr < 0 {
        Err(AudioError {
            message: format!("{op}: HRESULT {hr:#010x}"),
            recoverable: is_recoverable_hr(hr),
        })
    } else {
        Ok(())
    }
}

enum Mode {
    /// Device accepts our exact `(src_rate, src_channels)` interleaved i16 PCM.
    DirectI16,
    /// Endpoint rejected AUTOCONVERTPCM; convert/resample to the shared mix format.
    MixConvert {
        mix_rate: u32,
        mix_channels: u16,
        float32: bool,
        frac: f64,
    },
}

pub struct AudioOutput {
    clock: Option<(Com, u64)>,
    renderer: Com,
    client: Com,
    _apartment: Apartment,
    capacity: u32,
    src_rate: u32,
    src_channels: u16,
    device_rate: u32,
    mode: Mode,
    current_gain: f32,
    started: bool,
    submitted_device_frames: u64,
}

impl AudioOutput {
    pub fn open(rate: u32, channels: u16) -> Result<Self, AudioError> {
        if !(7350..=192000).contains(&rate) || !(1..=2).contains(&channels) {
            return Err(AudioError::fatal("Unsupported PCM format"));
        }
        let apt = Apartment::enter().map_err(AudioError::fatal)?;
        let registry = Com::create(&ENUM, &I_ENUM).map_err(AudioError::recoverable)?;
        let wave = Wave {
            tag: 1,
            channels,
            rate,
            bytes: rate * 2 * u32::from(channels),
            block: channels * 2,
            bits: 16,
            extra: 0,
        };
        // SAFETY: methods follow mmdeviceapi.h and audioclient.h. Each
        // successful out parameter returns one owned COM reference.
        let (client, renderer, clock, capacity, device_rate, mode) = unsafe {
            let mut p = ptr::null_mut();
            // IMMDeviceEnumerator::GetDefaultAudioEndpoint, render/multimedia.
            check_audio(
                invoke!(registry, 4, u32 => 0, u32 => 1, *mut Raw => &mut p),
                "Default audio endpoint",
            )?;
            let device = Com::take(p).map_err(AudioError::recoverable)?;

            let activate_client = || -> Result<Com, AudioError> {
                let mut cp = ptr::null_mut();
                check_audio(
                    invoke!(
                        device,
                        3,
                        *const Guid => &CLIENT,
                        u32 => 23,
                        Raw => ptr::null_mut(),
                        *mut Raw => &mut cp
                    ),
                    "Audio endpoint activation",
                )?;
                Com::take(cp).map_err(AudioError::recoverable)
            };

            let mut client = activate_client()?;
            // Primary: Shared mode with OS sample-rate/channel conversion (250 ms).
            let init_hr = invoke!(
                client,
                3,
                u32 => 0,
                u32 => 0x8800_0000,
                i64 => BUFFER_DURATION_100NS,
                i64 => 0,
                *const Wave => &wave,
                *const Guid => ptr::null()
            );

            let (device_rate, mode) = if init_hr >= 0 {
                (rate, Mode::DirectI16)
            } else {
                // Fallback: fresh IAudioClient using the endpoint's native shared mix format.
                client = activate_client()?;
                let mut mix_raw: *mut u8 = ptr::null_mut();
                check_audio(
                    invoke!(client, 8, *mut *mut u8 => &mut mix_raw),
                    "AudioClient::GetMixFormat",
                )?;
                let _mix_guard = CoMem(mix_raw);
                if mix_raw.is_null() {
                    return Err(AudioError::recoverable("Null audio mix format"));
                }
                let base = ptr::read_unaligned(mix_raw.cast::<Wave>());
                let mix_tag = base.tag;
                let mix_rate = base.rate;
                let mix_channels = base.channels;
                let mix_bits = base.bits;
                let mix_extra = base.extra;
                let float32 = if mix_tag == 0xfffe && mix_extra >= 22 {
                    let ext = ptr::read_unaligned(mix_raw.cast::<WaveExtensible>());
                    let sub_format = ext.sub_format;
                    if sub_format == SUBTYPE_IEEE_FLOAT && mix_bits == 32 {
                        true
                    } else if sub_format == SUBTYPE_PCM && mix_bits == 16 {
                        false
                    } else {
                        return Err(AudioError::fatal(format!(
                            "Unsupported extensible mix format ({mix_bits} bits)"
                        )));
                    }
                } else if mix_tag == 3 && mix_bits == 32 {
                    true
                } else if mix_tag == 1 && mix_bits == 16 {
                    false
                } else {
                    return Err(AudioError::fatal(format!(
                        "Unsupported mix format tag={mix_tag} bits={mix_bits}"
                    )));
                };
                if !(7350..=384000).contains(&mix_rate) || !(1..=8).contains(&mix_channels) {
                    return Err(AudioError::fatal("Out-of-range audio mix format"));
                }
                check_audio(
                    invoke!(
                        client,
                        3,
                        u32 => 0,
                        u32 => 0,
                        i64 => BUFFER_DURATION_100NS,
                        i64 => 0,
                        *const u8 => mix_raw,
                        *const Guid => ptr::null()
                    ),
                    "AudioClient::Initialize(MixFormat)",
                )?;
                (
                    mix_rate,
                    Mode::MixConvert {
                        mix_rate,
                        mix_channels,
                        float32,
                        frac: 0.0,
                    },
                )
            };

            let mut capacity = 0u32;
            check_audio(
                invoke!(client, 4, *mut u32 => &mut capacity),
                "AudioClient::GetBufferSize",
            )?;
            if capacity == 0 || capacity > device_rate.saturating_mul(4) {
                return Err(AudioError::fatal("Invalid audio buffer"));
            }
            p = ptr::null_mut();
            check_audio(
                invoke!(client, 14, *const Guid => &RENDER, *mut Raw => &mut p),
                "Get audio renderer",
            )?;
            let renderer = Com::take(p).map_err(AudioError::recoverable)?;

            // Optional smooth hardware clock (IAudioClock).
            let mut clk_p = ptr::null_mut();
            let clock = if invoke!(client, 14, *const Guid => &CLOCK, *mut Raw => &mut clk_p) >= 0
                && let Ok(clk) = Com::take(clk_p)
            {
                let mut freq = 0u64;
                if invoke!(clk, 3, *mut u64 => &mut freq) >= 0 && freq > 0 {
                    Some((clk, freq))
                } else {
                    None
                }
            } else {
                None
            };
            (client, renderer, clock, capacity, device_rate, mode)
        };
        Ok(Self {
            clock,
            renderer,
            client,
            _apartment: apt,
            capacity,
            src_rate: rate,
            src_channels: channels,
            device_rate,
            mode,
            current_gain: 1.0,
            started: false,
            submitted_device_frames: 0,
        })
    }

    fn raw_padding(&self) -> Result<u32, AudioError> {
        let mut frames = 0;
        // SAFETY: IAudioClient::GetCurrentPadding.
        check_audio(
            unsafe { invoke!(self.client, 6, *mut u32 => &mut frames) },
            "Audio padding",
        )?;
        Ok(frames)
    }

    /// Frames waiting at the device, expressed in input sample-rate units.
    pub fn queued(&self) -> Result<u32, AudioError> {
        let pad = self.raw_padding()?;
        if self.device_rate == self.src_rate {
            Ok(pad)
        } else {
            Ok((u64::from(pad) * u64::from(self.src_rate) / u64::from(self.device_rate)) as u32)
        }
    }

    /// Approximate microseconds of audio currently buffered inside the device.
    /// Uses `IAudioClock::GetPosition` when available for sub-millisecond
    /// smoothness, falling back to `GetCurrentPadding`.
    pub fn buffered_us(&self) -> Result<i64, AudioError> {
        let pad = self.raw_padding()?;
        if pad == 0 {
            return Ok(0);
        }
        let pad_us = (i64::from(pad) * 1_000_000) / i64::from(self.device_rate);
        if let Some(played_us) = self.played_us() {
            let submitted_us =
                (u128::from(self.submitted_device_frames) * 1_000_000 / u128::from(self.device_rate))
                    as i64;
            let clock_buffered = submitted_us.saturating_sub(played_us).max(0);
            // Use smooth IAudioClock estimate while it tracks hardware padding closely;
            // fall back to exact padding if an underrun or driver quirk causes drift.
            if clock_buffered.abs_diff(pad_us) <= 45_000 {
                return Ok(clock_buffered);
            }
        }
        Ok(pad_us)
    }

    /// Smooth elapsed playback microseconds reported by `IAudioClock`.
    pub fn played_us(&self) -> Option<i64> {
        if !self.started {
            return Some(0);
        }
        let (clk, freq) = self.clock.as_ref()?;
        let mut pos = 0u64;
        let mut qpc = 0u64;
        // SAFETY: IAudioClock::GetPosition (slot 4).
        let hr = unsafe { invoke!(clk, 4, *mut u64 => &mut pos, *mut u64 => &mut qpc) };
        if hr < 0 {
            return None;
        }
        Some((u128::from(pos) * 1_000_000 / u128::from(*freq)) as i64)
    }

    /// Device buffer capacity in microseconds.
    pub fn capacity_us(&self) -> i64 {
        (i64::from(self.capacity) * 1_000_000) / i64::from(self.device_rate)
    }

    /// Returns the number of interleaved i16 input samples consumed at full gain.
    pub fn submit(&mut self, samples: &[i16]) -> Result<usize, AudioError> {
        self.submit_scaled(samples, 1.0)
    }

    /// Submits interleaved i16 samples with smooth click-free software gain scaling.
    /// Returns the number of interleaved i16 input samples consumed.
    pub fn submit_scaled(&mut self, samples: &[i16], target_gain: f32) -> Result<usize, AudioError> {
        let target = if target_gain.is_finite() {
            target_gain.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let available = self.capacity.saturating_sub(self.raw_padding()?) as usize;
        let ch = self.src_channels as usize;
        let in_frames = samples.len() / ch;
        if available == 0 || in_frames == 0 {
            return Ok(0);
        }
        // Snap initial gain before first audio frame starts playing.
        if !self.started {
            self.current_gain = target;
        }
        let ramp_step = if (target - self.current_gain).abs() > 1e-4 {
            (target - self.current_gain) / GAIN_RAMP_FRAMES as f32
        } else {
            self.current_gain = target;
            0.0
        };
        let mut gain = self.current_gain;
        let advance_gain = |g: &mut f32| {
            if ramp_step != 0.0 {
                let next = *g + ramp_step;
                *g = if (ramp_step > 0.0 && next >= target) || (ramp_step < 0.0 && next <= target) {
                    target
                } else {
                    next
                };
            }
            *g
        };

        let (out_frames, consumed_in_frames) = match &mut self.mode {
            Mode::DirectI16 => {
                let frames = available.min(in_frames);
                let n = frames * ch;
                // SAFETY: GetBuffer reserves exactly `frames * ch * 2` bytes,
                // released on this thread before returning.
                unsafe {
                    let mut data = ptr::null_mut();
                    check_audio(
                        invoke!(self.renderer, 3, u32 => frames as u32, *mut *mut u8 => &mut data),
                        "Audio GetBuffer",
                    )?;
                    if data.is_null() {
                        invoke!(self.renderer, 4, u32 => 0, u32 => 0);
                        return Err(AudioError::recoverable("Null audio buffer"));
                    }
                    if ramp_step == 0.0 && (gain - 1.0).abs() < 1e-4 {
                        ptr::copy_nonoverlapping(samples.as_ptr().cast(), data, n * 2);
                    } else if ramp_step == 0.0 && gain <= 1e-5 {
                        ptr::write_bytes(data, 0, n * 2);
                    } else {
                        let dst = data.cast::<i16>();
                        for frame in 0..frames {
                            let g = advance_gain(&mut gain);
                            let base = frame * ch;
                            for c in 0..ch {
                                let v = (f32::from(samples[base + c]) * g)
                                    .round()
                                    .clamp(-32768.0, 32767.0)
                                    as i16;
                                ptr::write_unaligned(dst.add(base + c), v);
                            }
                        }
                    }
                    check_audio(
                        invoke!(self.renderer, 4, u32 => frames as u32, u32 => 0),
                        "Audio ReleaseBuffer",
                    )?;
                }
                (frames, frames)
            }
            Mode::MixConvert {
                mix_rate,
                mix_channels,
                float32,
                frac,
            } => {
                let step = f64::from(self.src_rate) / f64::from(*mix_rate);
                let mut max_out =
                    (((in_frames as f64 - *frac) / step).ceil().max(0.0) as usize).min(available);
                while max_out > 0 && *frac + (max_out - 1) as f64 * step >= in_frames as f64 {
                    max_out -= 1;
                }
                if max_out == 0 {
                    return Ok(0);
                }
                let out_ch = usize::from(*mix_channels);
                let mut pos = *frac;
                // SAFETY: GetBuffer reserves `max_out * out_ch * sample_bytes`.
                unsafe {
                    let mut data = ptr::null_mut();
                    check_audio(
                        invoke!(self.renderer, 3, u32 => max_out as u32, *mut *mut u8 => &mut data),
                        "Audio GetBuffer",
                    )?;
                    if data.is_null() {
                        invoke!(self.renderer, 4, u32 => 0, u32 => 0);
                        return Err(AudioError::recoverable("Null audio buffer"));
                    }
                    let sample_at = |fi: usize, c: usize| -> f32 {
                        let c_idx = if ch == 1 { 0 } else { c.min(1) };
                        f32::from(samples[fi * ch + c_idx])
                    };
                    if *float32 {
                        let dst = data.cast::<f32>();
                        for f in 0..max_out {
                            let g = advance_gain(&mut gain) / 32768.0;
                            let i = (pos.floor() as usize).min(in_frames - 1);
                            let next = (i + 1).min(in_frames - 1);
                            let t = (pos - i as f64) as f32;
                            let base = f * out_ch;
                            for c in 0..out_ch {
                                let v = if c < 2 {
                                    let a = sample_at(i, c);
                                    let b = sample_at(next, c);
                                    ((a + (b - a) * t) * g).clamp(-1.0, 1.0)
                                } else {
                                    0.0
                                };
                                ptr::write_unaligned(dst.add(base + c), v);
                            }
                            pos += step;
                        }
                    } else {
                        let dst = data.cast::<i16>();
                        for f in 0..max_out {
                            let g = advance_gain(&mut gain);
                            let i = (pos.floor() as usize).min(in_frames - 1);
                            let next = (i + 1).min(in_frames - 1);
                            let t = (pos - i as f64) as f32;
                            let base = f * out_ch;
                            for c in 0..out_ch {
                                let v = if c < 2 {
                                    let a = sample_at(i, c);
                                    let b = sample_at(next, c);
                                    ((a + (b - a) * t) * g).round().clamp(-32768.0, 32767.0) as i16
                                } else {
                                    0
                                };
                                ptr::write_unaligned(dst.add(base + c), v);
                            }
                            pos += step;
                        }
                    }
                    check_audio(
                        invoke!(self.renderer, 4, u32 => max_out as u32, u32 => 0),
                        "Audio ReleaseBuffer",
                    )?;
                }
                let consumed = (pos.floor() as usize).min(in_frames);
                *frac = (pos - consumed as f64).clamp(0.0, 1.0 - f64::EPSILON);
                (max_out, consumed)
            }
        };

        self.current_gain = gain;
        self.submitted_device_frames = self
            .submitted_device_frames
            .saturating_add(out_frames as u64);
        if !self.started {
            // SAFETY: IAudioClient::Start (slot 10).
            check_audio(unsafe { invoke!(self.client, 10) }, "AudioClient::Start")?;
            self.started = true;
        }
        Ok(consumed_in_frames * ch)
    }

    pub fn reset(&mut self) -> Result<(), AudioError> {
        // SAFETY: IAudioClient::Stop then Reset; no buffer is outstanding.
        unsafe {
            if self.started {
                check_audio(invoke!(self.client, 11), "AudioClient::Stop")?;
                self.started = false;
            }
            check_audio(invoke!(self.client, 12), "AudioClient::Reset")?;
        }
        self.submitted_device_frames = 0;
        if let Mode::MixConvert { frac, .. } = &mut self.mode {
            *frac = 0.0;
        }
        Ok(())
    }
}

impl Drop for AudioOutput {
    fn drop(&mut self) {
        let _ = self.reset();
    }
}

#[test]
#[ignore = "Requires default Windows render endpoint"]
fn enqueue_silence_and_stop() {
    let mut output = AudioOutput::open(44100, 2).unwrap();
    let n = output.submit(&[0; 8820]).unwrap();
    assert!(n > 0 && n <= 8820);
    println!("WASAPI accepted {} stereo frames", n / 2);
    std::thread::sleep(std::time::Duration::from_millis(260));
    assert_eq!(output.queued().unwrap(), 0);
    output.reset().unwrap();
}
