//! Synchronous, in-memory Media Foundation transforms. No URL source
//! resolver or pluggable third-party filter graph. Only the explicitly
//! selected OS decoder classes and approved video extensions are used.
use super::{Codec, Configuration, Format, Sample, com::*, dxva::{DxvaContext, MF_SA_D3D11_AWARE}};
use std::{cell::RefCell, ptr, rc::Rc, sync::OnceLock};

// Public GUIDs in Windows SDK mfapi.h, mftransform.h and wmcodecdsp.h.
const MAJOR_TYPE: Guid = guid(0x48eba18e_f8c9_4687_bf11_0a74c9f96a8f);
const SUBTYPE: Guid = guid(0xf7e34c9a_42e8_4714_b74b_cb29d72c35e5);
const AUDIO_NUM_CHANNELS: Guid = guid(0x37e48bf5_645e_4c5b_89de_ada9e29b696a);
const AUDIO_SAMPLES_PER_SECOND: Guid = guid(0x5faeeae7_0290_4c31_9e8a_c534f68d9dba);
const AUDIO_AVG_BYTES_PER_SECOND: Guid = guid(0x1aab75c8_cfef_451c_ab95_ac034b8e1731);
const AUDIO_BLOCK_ALIGNMENT: Guid = guid(0x322de230_9eeb_43bd_ab7a_ff412251541d);
const AUDIO_BITS_PER_SAMPLE: Guid = guid(0xf2deb57f_40fa_4764_aa33_ed4f2d1ff669);
const AAC_PAYLOAD_TYPE: Guid = guid(0xbfbabe79_7434_4d1c_94f0_72a3b9e17188);
const AAC_AUDIO_PROFILE_LEVEL_INDICATION: Guid = guid(0x7632f0e6_9538_4d61_acda_ea29c8c14456);
const FRAME_SIZE: Guid = guid(0x1652c33d_d6b2_4012_b834_72030849a37d);
const VIDEO_PROFILE: Guid = guid(0xad76a80b_2d5c_4e0b_b375_64e520137036);
const FRAME_RATE: Guid = guid(0xc459a2e8_3d2c_4e44_b132_fee5156c7bb0);
const PIXEL_ASPECT_RATIO: Guid = guid(0xc6376a1e_8d0a_4027_be45_6d9a0ad39bb6);
const INTERLACE_MODE: Guid = guid(0xe2724bb8_e676_4806_b4b2_a8d6efb44ccd);
const USER_DATA: Guid = guid(0xb6bc765f_4c3b_40a4_bd51_2535b66fe09d);
const DEFAULT_STRIDE: Guid = guid(0x644b4e48_1e02_4516_b0eb_c01ca9d49ac6);
const VIDEO_NOMINAL_RANGE: Guid = guid(0xc21b8ee5_b956_4071_8daf_325edf5cab11);
const YUV_MATRIX: Guid = guid(0x3e23d450_2c75_4d25_a00e_b91670d12327);
const MINIMUM_DISPLAY_APERTURE: Guid = guid(0xd7388766_18fe_48c6_a177_ee894867c8c4);
const GEOMETRIC_APERTURE: Guid = guid(0x66758743_7e5f_400d_980a_aa8596c85696);
const CLEANPOINT: Guid = guid(0x9cdf01d8_a0f0_43ba_b077_eaa06cbd728a);
const DISCONTINUITY: Guid = guid(0x9cdf01d9_a0f0_43ba_b077_eaa06cbd728a);
const MF_LOW_LATENCY: Guid = guid(0x9c27891a_ed7a_40e1_88e8_b22727a024ee);

const IMF_TRANSFORM: Guid = guid(0xbf94c121_5b05_4e6f_8000_ba598961414d);
fn class(codec: Codec) -> Guid {
    guid(match codec {
        Codec::Hevc | Codec::Vp8 | Codec::Vp9 | Codec::Av1 => unreachable!("uses a Windows video extension"),
        Codec::H264 => 0x62ce7e72_4c71_4d20_b15d_452831a87d9d,
        Codec::Aac => 0x32d186a7_218f_4c75_8876_dd77273a8999,
        Codec::Ac3 => 0x177c0afe_900b_48d4_9e4c_57add250b3d4, // CMSDDPlusDecMFT
        Codec::Mp3 => 0xbbeea841_0a63_4f52_a7ab_a9b3a84ed38a,
        Codec::Opus => 0x63e17c10_2d43_4c42_8fe3_8d8b63e46a6a,
    })
}
const fn subtype(v: u32) -> Guid {
    guid(((v as u128) << 96) | 0x0000_0010_8000_00aa00389b71)
}
const AUDIO: Guid = subtype(0x73647561);
const DOLBY_AC3: Guid = guid(0xe06d802c_db46_11cf_b4d1_00805f6cbbea);
const VIDEO: Guid = subtype(0x73646976);
const NV12: Guid = subtype(u32::from_le_bytes(*b"NV12"));
const H264: Guid = subtype(u32::from_le_bytes(*b"H264"));
const HEVC: Guid = subtype(u32::from_le_bytes(*b"HEVC"));
const VP8: Guid = subtype(u32::from_le_bytes(*b"VP80"));
const VP9: Guid = subtype(u32::from_le_bytes(*b"VP90"));
const AV1: Guid = subtype(u32::from_le_bytes(*b"AV01"));
const PCM: Guid = subtype(1);
const MFT_MESSAGE_SET_D3D_MANAGER: u32 = 0x0000_0002;
const MAX_INPUT: usize = 16 * 1024 * 1024;
const MAX_OUTPUT: usize = 32 * 1024 * 1024;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(path: *const u16, file: Raw, flags: u32) -> Raw;
    #[link_name = "GetProcAddress"]
    fn get_function(module: Raw, name: *const u8) -> Raw;
}
#[repr(C)]
struct RegisterType(Guid, Guid);
type Enumerate = unsafe extern "system" fn(
    Guid,
    u32,
    *const RegisterType,
    *const RegisterType,
    *mut *mut Raw,
    *mut u32,
) -> i32;
#[link(name = "ole32")]
unsafe extern "system" {
    fn CoTaskMemFree(pointer: Raw);
}

struct Api {
    enumerate: Enumerate,
    startup: unsafe extern "system" fn(u32, u32) -> i32,
    shutdown: unsafe extern "system" fn() -> i32,
    create_type: unsafe extern "system" fn(*mut Raw) -> i32,
    sample: unsafe extern "system" fn(*mut Raw) -> i32,
    buffer: unsafe extern "system" fn(u32, u32, *mut Raw) -> i32,
}
impl Api {
    fn load() -> Option<Self> {
        let name: Vec<_> = "mfplat.dll\0".encode_utf16().collect();
        // SAFETY: NUL-terminated path, system directory only. Keep this
        // one module reference for the life of the process. This avoids a
        // loader failure on Windows installations without media features.
        unsafe {
            let dll = LoadLibraryExW(name.as_ptr(), ptr::null_mut(), 0x800);
            if dll.is_null() {
                return None;
            }
            macro_rules! load {
                ($name:literal,$ty:ty) => {{
                    let f = get_function(dll, concat!($name, "\0").as_ptr());
                    if f.is_null() {
                        return None;
                    }
                    std::mem::transmute::<Raw, $ty>(f)
                }};
            }
            Some(Self {
                enumerate: load!("MFTEnumEx", Enumerate),
                startup: load!("MFStartup", unsafe extern "system" fn(u32, u32) -> i32),
                shutdown: load!("MFShutdown", unsafe extern "system" fn() -> i32),
                create_type: load!(
                    "MFCreateMediaType",
                    unsafe extern "system" fn(*mut Raw) -> i32
                ),
                sample: load!("MFCreateSample", unsafe extern "system" fn(*mut Raw) -> i32),
                buffer: load!(
                    "MFCreateAlignedMemoryBuffer",
                    unsafe extern "system" fn(u32, u32, *mut Raw) -> i32
                ),
            })
        }
    }
}
struct Activation(Com);
impl Drop for Activation {
    fn drop(&mut self) {
        // SAFETY: IMFActivate::ShutdownObject after the decoder is done.
        unsafe {
            invoke!(self.0, 34);
        }
    }
}
struct Platform {
    api: &'static Api,
    _apartment: Apartment,
}
impl Platform {
    fn start() -> Res<Self> {
        static API: OnceLock<Option<Api>> = OnceLock::new();
        let api = API
            .get_or_init(Api::load)
            .as_ref()
            .ok_or("Media Foundation unavailable")?;
        let apt = Apartment::enter()?;
        // SAFETY: MF_VERSION, MFSTARTUP_NOSOCKET. No MF network access.
        check(unsafe { (api.startup)(0x20070, 1) }, "MFStartup")?;
        Ok(Self {
            api,
            _apartment: apt,
        })
    }
    // Allow only synchronous Windows video extensions on the system
    // policy's approved list. Do not enable untrusted Store or local MFTs.
    fn extension(&self, video: Guid) -> Res<(Com, Activation)> {
        const GROUP: Guid = guid(0xd6c02d4b_6833_45b4_971a_05a4b04bab91);
        const NAME: Guid = guid(0x314ffbae_5b41_4c95_9c19_4e7d586face3);
        let mut entries = ptr::null_mut();
        let mut len = 0;
        let mut candidates = Vec::new();
        // SAFETY: the API allocates an array of owned IMFActivate pointers
        // via CoTaskMemAlloc. Transfer all references before selecting.
        unsafe {
            check(
                (self.api.enumerate)(
                    GROUP,
                    0xc1,
                    &RegisterType(VIDEO, video),
                    ptr::null(),
                    &mut entries,
                    &mut len,
                ),
                "MFTEnumEx",
            )?;
            if !entries.is_null() {
                for &p in std::slice::from_raw_parts(entries, len as usize) {
                    if let Ok(item) = Com::take(p) {
                        candidates.push(item);
                    }
                }
                CoTaskMemFree(entries.cast());
            }
        }
        for a in candidates {
            let mut buf = [0u16; 128];
            let mut n = 0;
            // SAFETY: IMFAttributes::GetString with a bounded UTF-16 buffer.
            let hr = unsafe {
                invoke!(a,12,*const Guid=>&NAME,*mut u16=>buf.as_mut_ptr(),u32=>128,*mut u32=>&mut n)
            };
            if hr < 0 || n >= 128 {
                continue;
            }
            let name = String::from_utf16_lossy(&buf[..n as usize]);
            if !matches!(
                (video, name.as_str()),
                (VP8 | VP9, "VP9VideoExtensionDecoder")
                    | (AV1, "AV1VideoExtension")
                    | (HEVC, "HEVCVideoExtension")
            ) {
                continue;
            }
            let mut raw = ptr::null_mut();
            // SAFETY: IMFActivate::ActivateObject, requested IMFTransform.
            check(
                unsafe { invoke!(a,33,*const Guid=>&IMF_TRANSFORM,*mut Raw=>&mut raw) },
                "Activate video extension",
            )?;
            return Ok((unsafe { Com::take(raw)? }, Activation(a)));
        }
        Err("Windows video extension unavailable".into())
    }
    fn media_type(&self, major: &Guid, sub: &Guid) -> Res<Attributes> {
        let mut p = ptr::null_mut();
        // SAFETY: MFCreateMediaType writes an owning IMFMediaType.
        let a = unsafe {
            check((self.api.create_type)(&mut p), "MFCreateMediaType")?;
            Attributes(Com::take(p)?)
        };
        a.guid(&MAJOR_TYPE, major)?;
        a.guid(&SUBTYPE, sub)?;
        Ok(a)
    }
    fn video_input(&self, cfg: &Configuration) -> Res<Attributes> {
        let Configuration::Video { codec, width, height, fps_num, fps_den } = cfg else {
            return Err("Expected video configuration".into());
        };
        let sub = match codec {
            Codec::H264 => H264,
            Codec::Hevc => HEVC,
            Codec::Vp8 => VP8,
            Codec::Vp9 => VP9,
            Codec::Av1 => AV1,
            _ => return Err("Invalid video codec".into()),
        };
        let input = self.media_type(&VIDEO, &sub)?;
        if sub == HEVC {
            input.uint(&VIDEO_PROFILE, 1)?; // eAVEncH265VProfile_Main_420_8
        }
        input.pair(&FRAME_SIZE, *width, *height)?;
        input.pair(&FRAME_RATE, *fps_num, *fps_den)?;
        input.pair(&PIXEL_ASPECT_RATIO, 1, 1)?;
        input.uint(&INTERLACE_MODE, 7)?; // MFVideoInterlace_MixedInterlaceOrProgressive
        Ok(input)
    }
    fn sample(&self, size: usize, alignment: u32, data: Option<&[u8]>) -> Res<Attributes> {
        if !(1..=MAX_OUTPUT).contains(&size)
            || alignment > 65536
            || data.is_some_and(|d| d.len() > size)
        {
            return Err("Invalid sample buffer size".into());
        }
        let mask = (alignment + 1).next_power_of_two() - 1;
        let mut p = ptr::null_mut();
        // SAFETY: MFCreateSample/Buffer transfer one owned reference.
        // IMFSample::AddBuffer takes a separate reference.
        unsafe {
            check((self.api.sample)(&mut p), "MFCreateSample")?;
            let sample = Attributes(Com::take(p)?);
            p = ptr::null_mut();
            check(
                (self.api.buffer)(size as u32, mask, &mut p),
                "MFCreateAlignedMemoryBuffer",
            )?;
            let buffer = Com::take(p)?;
            if let Some(bytes) = data {
                let lock = Lock::new(&buffer)?;
                if lock.capacity < bytes.len() {
                    return Err("Short media input buffer".into());
                }
                ptr::copy_nonoverlapping(bytes.as_ptr(), lock.data, bytes.len());
                drop(lock);
                check(
                    invoke!(buffer,6,u32=>bytes.len() as u32),
                    "SetCurrentLength",
                )?;
            }
            check(invoke!(sample.0,42,Raw=>buffer.raw()), "AddBuffer")?;
            Ok(sample)
        }
    }
}
impl Drop for Platform {
    fn drop(&mut self) {
        // SAFETY: balanced after the transform's final Release.
        unsafe {
            (self.api.shutdown)();
        }
    }
}
// IMFMediaType and IMFSample derive from IMFAttributes.
struct Attributes(Com);
impl Attributes {
    fn guid(&self, key: &Guid, v: &Guid) -> Res<()> {
        // SAFETY: IMFAttributes::SetGUID.
        check(
            unsafe { invoke!(self.0,24,*const Guid=>key,*const Guid=>v) },
            "SetGUID",
        )
    }
    fn uint(&self, key: &Guid, v: u32) -> Res<()> {
        // SAFETY: IMFAttributes::SetUINT32.
        check(
            unsafe { invoke!(self.0,21,*const Guid=>key,u32=>v) },
            "SetUINT32",
        )
    }
    fn pair(&self, key: &Guid, x: u32, y: u32) -> Res<()> {
        // SAFETY: IMFAttributes::SetUINT64.
        check(
            unsafe { invoke!(self.0,22,*const Guid=>key,u64=>(u64::from(x)<<32)|u64::from(y)) },
            "SetUINT64",
        )
    }
    fn blob(&self, key: &Guid, v: &[u8]) -> Res<()> {
        // SAFETY: IMFAttributes::SetBlob copies the given slice.
        check(
            unsafe {
                invoke!(self.0,26,*const Guid=>key,*const u8=>v.as_ptr(),u32=>v.len() as u32)
            },
            "SetBlob",
        )
    }
    fn get(&self, key: &Guid) -> Option<u32> {
        let mut v = 0;
        // SAFETY: IMFAttributes::GetUINT32.
        (unsafe { invoke!(self.0,7,*const Guid=>key,*mut u32=>&mut v) } >= 0).then_some(v)
    }
    fn dimensions(&self) -> Res<(u32, u32)> {
        let mut v = 0;
        // SAFETY: IMFAttributes::GetUINT64.
        check(
            unsafe { invoke!(self.0,8,*const Guid=>&FRAME_SIZE,*mut u64=>&mut v) },
            "Get frame size",
        )?;
        Ok(((v >> 32) as u32, v as u32))
    }
    fn visible(&self) -> Option<(u32, u32)> {
        for key in [&MINIMUM_DISPLAY_APERTURE, &GEOMETRIC_APERTURE] {
            let mut area = [0u32; 4];
            let mut len = 0;
            // SAFETY: IMFAttributes::GetBlob, 16-byte MFVideoArea.
            let hr = unsafe {
                invoke!(self.0,15,*const Guid=>key,*mut u8=>area.as_mut_ptr().cast(),u32=>16,*mut u32=>&mut len)
            };
            if hr >= 0 && len == 16 && area[..2] == [0, 0] && area[2] > 0 && area[3] > 0 {
                return Some((area[2], area[3]));
            }
        }
        None
    }
    fn subtype(&self) -> Res<Guid> {
        let mut g = Guid::default();
        // SAFETY: IMFAttributes::GetGUID.
        check(
            unsafe { invoke!(self.0,10,*const Guid=>&SUBTYPE,*mut Guid=>&mut g) },
            "Get subtype",
        )?;
        Ok(g)
    }
}

struct Lock<'a> {
    buffer: &'a Com,
    data: *mut u8,
    capacity: usize,
    len: usize,
}
impl<'a> Lock<'a> {
    // SAFETY: the reference must be an IMFMediaBuffer.
    unsafe fn new(buffer: &'a Com) -> Res<Self> {
        let mut data = ptr::null_mut();
        let mut cap = 0;
        let mut len = 0;
        check(
            unsafe {
                invoke!(buffer,3,*mut *mut u8=>&mut data,*mut u32=>&mut cap,*mut u32=>&mut len)
            },
            "MediaBuffer::Lock",
        )?;
        let lock = Self {
            buffer,
            data,
            capacity: cap as usize,
            len: len as usize,
        };
        if data.is_null() || len > cap || lock.len > MAX_OUTPUT {
            return Err("Invalid media buffer".into());
        }
        Ok(lock)
    }
}
impl Drop for Lock<'_> {
    fn drop(&mut self) {
        // SAFETY: unlock exactly once even on early return.
        unsafe {
            invoke!(self.buffer, 4);
        }
    }
}

#[repr(C)]
#[derive(Default)]
struct OutputInfo {
    flags: u32,
    size: u32,
    align: u32,
}
#[repr(C)]
struct Output {
    id: u32,
    sample: Raw,
    status: u32,
    events: Raw,
}

pub struct Decoder {
    // Fields drop in declaration order. Release the transform before the D3D11
    // DXVA context, and release both before MFShutdown / CoUninitialize.
    transform: Com,
    dxva: Option<Rc<RefCell<DxvaContext>>>,
    _activation: Option<Activation>,
    platform: Platform,
    input: Configuration,
    format: Option<Format>,
    floating: bool,
    stream: OutputInfo,
    discontinuity: bool,
    draining: bool,
    fallback_pts: i64,
}
impl Decoder {
    // For standard-definition AVC the D3D video surfaces must be copied
    // straight back to CPU memory for cross-process presentation. The software
    // MFT avoids that readback and surface-pool allocation at each ABR switch.
    fn prefer_software(cfg: &Configuration) -> bool {
        matches!(cfg, Configuration::Video {
            codec: Codec::H264, width, height, fps_num, fps_den
        } if u64::from(*width) * u64::from(*height) <= 854 * 480
            && u64::from(*fps_num) <= 60 * u64::from(*fps_den))
    }
    pub fn supports(codec: Codec) -> bool {
        static H: OnceLock<bool> = OnceLock::new();
        static H265: OnceLock<bool> = OnceLock::new();
        static V8: OnceLock<bool> = OnceLock::new();
        static V: OnceLock<bool> = OnceLock::new();
        static A1: OnceLock<bool> = OnceLock::new();
        static A: OnceLock<bool> = OnceLock::new();
        static AC3: OnceLock<bool> = OnceLock::new();
        static M: OnceLock<bool> = OnceLock::new();
        static O: OnceLock<bool> = OnceLock::new();
        let cell = match codec {
            Codec::H264 => &H,
            Codec::Hevc => &H265,
            Codec::Vp8 => &V8,
            Codec::Vp9 => &V,
            Codec::Av1 => &A1,
            Codec::Aac => &A,
            Codec::Ac3 => &AC3,
            Codec::Mp3 => &M,
            Codec::Opus => &O,
        };
        *cell.get_or_init(|| {
            let config = match codec {
                Codec::H264 | Codec::Hevc | Codec::Vp8 | Codec::Vp9 | Codec::Av1 => Configuration::Video {
                    codec,
                    width: 640,
                    height: 360,
                    fps_num: 30,
                    fps_den: 1,
                },
                Codec::Aac => Configuration::Aac {
                    rate: 44100,
                    channels: 2,
                    config: vec![0x12, 0x10],
                },
                Codec::Ac3 => Configuration::Ac3 { rate: 48000, channels: 2 },
                Codec::Mp3 => Configuration::Mp3 {
                    rate: 44100,
                    channels: 2,
                    bytes_per_second: 16000,
                },
                Codec::Opus => Configuration::Opus { channels: 2 },
            };
            // A UI thread may already be in the STA, probe in a fresh MTA.
            std::thread::Builder::new()
                .name("codec-probe".into())
                .spawn(move || Self::open_inner(&config, false, None).is_ok())
                .is_ok_and(|j| j.join().unwrap_or(false))
        })
    }
    pub fn is_hardware_accelerated(&self) -> bool {
        self.dxva.is_some()
    }
    pub fn open(cfg: &Configuration) -> Res<Self> {
        Self::open_after(cfg, None)
    }
    /// After draining a representation (or seeking), try renegotiating a
    /// same-codec video stream in place. Otherwise reuse the DXGI manager
    /// when creating the replacement. No context crosses a thread boundary.
    pub fn open_after(cfg: &Configuration, mut previous: Option<Self>) -> Res<Self> {
        cfg.validate()?;
        let software = Self::prefer_software(cfg);
        if let Some(decoder) = &mut previous
            && matches!(cfg, Configuration::Video { .. })
            && decoder.input.codec() == cfg.codec()
            && Self::prefer_software(&decoder.input) == software
            && decoder.change_video_format(cfg).is_ok()
        {
            return Ok(previous.unwrap());
        }
        if software && let Ok(sw) = Self::open_inner(cfg, false, None) {
            return Ok(sw);
        }
        if matches!(cfg, Configuration::Video { .. })
            && let Ok(hw) = Self::open_inner(cfg, true, previous.as_ref())
        {
            return Ok(hw);
        }
        Self::open_inner(cfg, false, None)
    }
    fn change_video_format(&mut self, cfg: &Configuration) -> Res<()> {
        let input = self.platform.video_input(cfg)?;
        self.message(0)?; // MFT_MESSAGE_COMMAND_FLUSH
        // SAFETY: SetInputType for the same video decoder, after drain/flush.
        check(
            unsafe { invoke!(self.transform,15,u32=>0,Raw=>input.0.raw(),u32=>0) },
            "SetInputType",
        )?;
        self.input = cfg.clone();
        self.choose_output()?;
        self.message(0x10000003)?; // MFT_MESSAGE_NOTIFY_START_OF_STREAM
        self.draining = false;
        self.discontinuity = true;
        self.fallback_pts = 0;
        Ok(())
    }
    fn open_inner(cfg: &Configuration, allow_hw: bool, previous: Option<&Self>) -> Res<Self> {
        cfg.validate()?;
        let platform = Platform::start()?;
        let sub = match cfg.codec() {
            Codec::Hevc => HEVC,
            Codec::Vp8 => VP8,
            Codec::Vp9 => VP9,
            Codec::Av1 => AV1,
            _ => H264,
        };
        let (transform, activation) = if sub == H264 {
            (Com::create(&class(cfg.codec()), &IMF_TRANSFORM)?, None)
        } else {
            let (t, a) = platform.extension(sub)?;
            (t, Some(a))
        };
        let mut dxva = None;
        if matches!(cfg, Configuration::Video { .. }) {
            // Request low-latency video decoding and probe D3D11/DXVA hardware
            // acceleration when the MFT advertises MF_SA_D3D11_AWARE.
            let mut raw_attrs = ptr::null_mut();
            let mut d3d11_aware = false;
            // SAFETY: IMFTransform::GetAttributes (slot 8) returns an owned IMFAttributes.
            if unsafe { invoke!(transform, 8, *mut Raw => &mut raw_attrs) } >= 0
                && let Ok(attrs) = unsafe { Com::take(raw_attrs) }
            {
                let a = Attributes(attrs);
                let _ = a.uint(&MF_LOW_LATENCY, 1);
                d3d11_aware = a.get(&MF_SA_D3D11_AWARE) == Some(1);
            }
            if allow_hw && d3d11_aware {
                let ctx = previous
                    .and_then(|decoder| decoder.dxva.clone())
                    .or_else(|| DxvaContext::create().ok().map(|c| Rc::new(RefCell::new(c))));
                if let Some(ctx) = ctx {
                    // SAFETY: IMFTransform::ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, IMFDXGIDeviceManager*).
                    let hr = unsafe {
                        invoke!(
                            transform,
                            23,
                            u32 => MFT_MESSAGE_SET_D3D_MANAGER,
                            usize => ctx.borrow().manager_raw() as usize
                        )
                    };
                    if hr >= 0 {
                        dxva = Some(ctx);
                    }
                }
            }
        }
        let audio = |fmt, rate: u32, channels: u16| -> Res<Attributes> {
            let t = platform.media_type(&AUDIO, &subtype(fmt))?;
            t.uint(&AUDIO_NUM_CHANNELS, channels as u32)?;
            t.uint(&AUDIO_SAMPLES_PER_SECOND, rate)?;
            t.uint(&AUDIO_BITS_PER_SAMPLE, 16)?;
            t.uint(&AUDIO_BLOCK_ALIGNMENT, 1)?;
            Ok(t)
        };
        let input = match cfg {
            Configuration::Video { .. } => platform.video_input(cfg)?,
            Configuration::Aac {
                rate,
                channels,
                config,
            } => {
                let t = audio(0x1610, *rate, *channels)?;
                t.uint(&AAC_PAYLOAD_TYPE, 0)?;
                t.uint(&AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0xfe)?;
                // 12-byte HEAACWAVEINFO extension, then AudioSpecificConfig.
                let mut user_data = vec![0u8; 12];
                user_data[2] = 0xfe;
                user_data.extend_from_slice(config);
                t.blob(&USER_DATA, &user_data)?;
                t
            }
            Configuration::Ac3 { rate, channels } => {
                let t = platform.media_type(&AUDIO, &DOLBY_AC3)?;
                t.uint(&AUDIO_NUM_CHANNELS, u32::from(*channels))?;
                t.uint(&AUDIO_SAMPLES_PER_SECOND, *rate)?;
                t
            }
            Configuration::Mp3 {
                rate,
                channels,
                bytes_per_second,
            } => {
                let t = audio(0x55, *rate, *channels)?;
                t.uint(&AUDIO_AVG_BYTES_PER_SECOND, *bytes_per_second)?;
                t.uint(&AUDIO_BITS_PER_SAMPLE, 0)?;
                t
            }
            Configuration::Opus { channels } => {
                let t = audio(0x704f, 48000, *channels)?;
                let mut head = b"OpusHead\x01\0\0\0\x80\xbb\0\0\0\0\0".to_vec();
                head[9] = *channels as u8;
                t.blob(&USER_DATA, &head)?;
                t
            }
        };
        // SAFETY: IMFTransform::SetInputType, stream zero, valid IMFMediaType.
        check(
            unsafe { invoke!(transform,15,u32=>0,Raw=>input.0.raw(),u32=>0) },
            "SetInputType",
        )?;
        drop(input);
        let mut result = Self {
            platform,
            transform,
            dxva,
            input: cfg.clone(),
            _activation: activation,
            format: None,
            floating: false,
            stream: Default::default(),
            discontinuity: true,
            draining: false,
            fallback_pts: 0,
        };
        result.choose_output()?;
        result.message(0x10000000)?;
        result.message(0x10000003)?;
        Ok(result)
    }
    fn choose_output(&mut self) -> Res<()> {
        let video = matches!(self.input, Configuration::Video { .. });
        for i in 0..64 {
            let mut p = ptr::null_mut();
            // SAFETY: GetOutputAvailableType returns one reference on success.
            let hr = unsafe { invoke!(self.transform,14,u32=>0,u32=>i,*mut Raw=>&mut p) };
            if hr as u32 == 0xc00d36b9 {
                break;
            }
            check(hr, "GetOutputAvailableType")?;
            let t = unsafe { Attributes(Com::take(p)?) };
            let sub = t.subtype()?;
            let format = if video && sub == NV12 {
                let (w, h) = t.dimensions()?;
                let raw_pitch = t.get(&DEFAULT_STRIDE).unwrap_or(w.saturating_add(1) & !1);
                let pitch = if self.dxva.is_some() && (raw_pitch < w || raw_pitch > 8192) {
                    w.next_multiple_of(16)
                } else {
                    raw_pitch
                };
                if w == 0
                    || h == 0
                    || w > 4096
                    || h > 4096
                    || pitch < w
                    || pitch > 8192
                    || w * h > 4096 * 2304
                {
                    continue;
                }
                let (width, height) = t.visible().unwrap_or((w, h));
                if width > w || height > h {
                    continue;
                }
                Format::Nv12 {
                    width,
                    height,
                    pitch,
                    rows: h.next_multiple_of(2),
                    bt709: t.get(&YUV_MATRIX).map_or(height >= 720, |m| m == 1),
                    full: t.get(&VIDEO_NOMINAL_RANGE) == Some(1),
                }
            } else if !video
                && ((sub == PCM && t.get(&AUDIO_BITS_PER_SAMPLE) == Some(16))
                    || (sub == subtype(3) && t.get(&AUDIO_BITS_PER_SAMPLE) == Some(32)))
            {
                let rate = t.get(&AUDIO_SAMPLES_PER_SECOND).unwrap_or(0);
                let channels = t.get(&AUDIO_NUM_CHANNELS).unwrap_or(0);
                if !(1..=2).contains(&channels) || !(7350..=192000).contains(&rate) {
                    continue;
                }
                Format::Pcm {
                    rate,
                    channels: channels as u16,
                }
            } else {
                continue;
            };
            // SAFETY: SetOutputType uses the type from this same transform.
            unsafe {
                check(
                    invoke!(self.transform,16,u32=>0,Raw=>t.0.raw(),u32=>0),
                    "SetOutputType",
                )?;
            }
            let mut out = OutputInfo::default();
            // SAFETY: MFT_OUTPUT_STREAM_INFO contains three DWORDs.
            unsafe {
                check(
                    invoke!(self.transform,7,u32=>0,*mut OutputInfo=>&mut out),
                    "GetOutputStreamInfo",
                )?;
            }
            if out.size as usize > MAX_OUTPUT {
                return Err("Oversized decoded sample".into());
            }
            self.stream = out;
            self.format = Some(format);
            self.floating = sub == subtype(3);
            return Ok(());
        }
        Err("No supported output format".into())
    }
    fn message(&mut self, msg: u32) -> Res<()> {
        // SAFETY: IMFTransform::ProcessMessage with no pointer payload.
        check(
            unsafe { invoke!(self.transform,23,u32=>msg,usize=>0) },
            "ProcessMessage",
        )
    }
    pub fn submit(&mut self, data: &[u8], time: i64, duration: i64, key: bool) -> Res<()> {
        if self.draining || data.is_empty() || data.len() > MAX_INPUT {
            return Err("Invalid media access unit".into());
        }
        let sample = self.platform.sample(data.len(), 31, Some(data))?;
        if key {
            sample.uint(&CLEANPOINT, 1)?;
        }
        if self.discontinuity {
            sample.uint(&DISCONTINUITY, 1)?;
        }
        let pts = time
            .checked_mul(10)
            .ok_or("Invalid presentation timestamp")?;
        let span = duration
            .max(1)
            .checked_mul(10)
            .ok_or("Invalid sample duration")?;
        // SAFETY: IMFSample::SetSampleTime/Duration take 100 ns units.
        // ProcessInput retains its own reference if it defers processing.
        unsafe {
            check(invoke!(sample.0,36,i64=>pts), "SetSampleTime")?;
            check(invoke!(sample.0,38,i64=>span), "SetSampleDuration")?;
            check(
                invoke!(self.transform,24,u32=>0,Raw=>sample.0.raw(),u32=>0),
                "ProcessInput",
            )?;
        }
        self.fallback_pts = time;
        self.discontinuity = false;
        Ok(())
    }
    pub fn finish(&mut self) -> Res<()> {
        if !self.draining {
            self.message(0x10000002)?;
            self.message(1)?;
            self.draining = true;
        }
        Ok(())
    }
    pub fn flush(&mut self) -> Res<()> {
        self.message(0)?;
        self.message(0x10000003)?;
        self.draining = false;
        self.discontinuity = true;
        self.fallback_pts = 0;
        Ok(())
    }

    /// Pull one output sample. Call until None before submitting more input.
    pub fn receive(&mut self) -> Res<Option<Sample>> {
        let mut buf = Vec::new();
        self.receive_into(&mut buf)
    }

    /// Pull one output sample reusing `reuse`'s heap capacity (avoids per-frame
    /// multi-megabyte NV12 allocations on 720p/1080p video streams).
    pub fn receive_into(&mut self, reuse: &mut Vec<u8>) -> Res<Option<Sample>> {
        for _ in 0..8 {
            let provided = if self.stream.flags & 0x100 == 0
                && (self.stream.size != 0 || self.stream.flags & 0x200 == 0)
            {
                Some(
                    self.platform
                        .sample(self.stream.size as usize, self.stream.align, None)?,
                )
            } else {
                None
            };
            let supplied = provided.as_ref().map_or(ptr::null_mut(), |s| s.0.raw());
            let mut output = Output {
                id: 0,
                sample: supplied,
                status: 0,
                events: ptr::null_mut(),
            };
            let mut status = 0;
            // SAFETY: one output stream. ProcessOutput either fills our
            // sample or returns a newly owned reference. Events are always
            // released, including on a format change or an error.
            let hr = unsafe {
                invoke!(self.transform,25,u32=>0,u32=>1,*mut Output=>&mut output,*mut u32=>&mut status)
            };
            if !output.events.is_null() {
                drop(unsafe { Com::take(output.events)? });
            }
            let sample = if output.sample == supplied {
                provided
            } else if output.sample.is_null() {
                None
            } else {
                Some(Attributes(unsafe { Com::take(output.sample)? }))
            };
            match hr as u32 {
                0xc00d6d72 => return Ok(None), // NEED_MORE_INPUT
                0xc00d6d61 => {
                    self.choose_output()?;
                    continue;
                }
                _ => check(hr, "ProcessOutput")?,
            }
            if output.status & 0x300 == 0x300 {
                continue;
            }
            let sample = sample.ok_or("No media sample")?;
            let mut time = 0i64;
            let mut duration = 0i64;
            // SAFETY: IMFSample time and duration are optional.
            unsafe {
                if invoke!(sample.0,35,*mut i64=>&mut time) < 0 {
                    time = self.fallback_pts.saturating_mul(10);
                }
                if invoke!(sample.0,37,*mut i64=>&mut duration) < 0 {
                    duration = 0;
                }
            }
            let mut format = self.format.ok_or("Missing output media type")?;
            let read_dxva = if let Some(dxva) = &self.dxva {
                dxva.borrow_mut().read_nv12_sample(&sample.0, &mut format, reuse)?
            } else {
                false
            };
            if !read_dxva {
                let mut buf = ptr::null_mut();
                // SAFETY: A successful ConvertToContiguousBuffer returns an owned IMFMediaBuffer.
                let floating = self.floating;
                unsafe {
                    check(
                        invoke!(sample.0,41,*mut Raw=>&mut buf),
                        "ConvertToContiguousBuffer",
                    )?;
                    let buffer = Com::take(buf)?;
                    let lock = Lock::new(&buffer)?;
                    let raw = std::slice::from_raw_parts(lock.data, lock.len);
                    reuse.clear();
                    if floating {
                        if !raw.len().is_multiple_of(4) {
                            return Err("Truncated floating point audio".into());
                        }
                        reuse.reserve(raw.len() / 2);
                        for chunk in raw.chunks_exact(4) {
                            let value = f32::from_le_bytes(chunk.try_into().unwrap());
                            let clamped = if value.is_finite() {
                                value.clamp(-1.0, 1.0)
                            } else {
                                0.0
                            };
                            reuse.extend_from_slice(
                                &((clamped * 32767.0).round() as i16).to_le_bytes(),
                            );
                        }
                    } else {
                        reuse.extend_from_slice(raw);
                    }
                }
            }
            if reuse.is_empty() {
                continue;
            }
            match format {
                Format::Nv12 { pitch, rows, .. }
                    if (pitch as usize) * (rows as usize) * 3 / 2 > reuse.len() =>
                {
                    return Err("Truncated NV12 frame".into());
                }
                Format::Pcm { channels, .. } if reuse.len() % (usize::from(channels) * 2) != 0 => {
                    return Err("Truncated audio sample".into());
                }
                _ => {}
            }
            return Ok(Some(Sample {
                format,
                pts_us: time / 10,
                duration_us: duration.max(0) / 10,
                data: std::mem::take(reuse),
            }));
        }
        Err("Excessive media stream changes".into())
    }
}
impl Drop for Decoder {
    fn drop(&mut self) {
        let _ = self.message(0x10000001);
    }
}

#[test]
#[ignore = "Requires installed Windows media codecs"]
fn system_codec_probe() {
    for cfg in [
        Configuration::Video {
            codec: Codec::Vp9,
            width: 640,
            height: 360,
            fps_num: 30,
            fps_den: 1,
        },
        Configuration::Video {
            codec: Codec::Av1,
            width: 640,
            height: 360,
            fps_num: 30,
            fps_den: 1,
        },
        Configuration::Video {
            codec: Codec::H264,
            width: 640,
            height: 360,
            fps_num: 30,
            fps_den: 1,
        },
        Configuration::Aac {
            rate: 44100,
            channels: 2,
            config: vec![0x12, 0x10],
        },
        Configuration::Mp3 {
            rate: 44100,
            channels: 2,
            bytes_per_second: 16000,
        },
        Configuration::Opus { channels: 2 },
    ] {
        let result = Decoder::open(&cfg);
        println!("{:?} {:?}", cfg.codec(), result.as_ref().map(|d| d.format));
        if matches!(cfg.codec(), Codec::H264 | Codec::Aac) {
            assert!(result.is_ok())
        }
    }
}
