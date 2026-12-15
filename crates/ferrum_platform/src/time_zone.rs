//! Retrieve the system time zone identifier. Conversion to historical and
//! future offsets is handled by the Rust engine with its own tzdb tables.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemZone {
    Windows(String),
    Iana(String),
    Fixed(i32),
}

#[cfg(windows)]
pub fn system_zone() -> Option<SystemZone> {
    // DYNAMIC_TIME_ZONE_INFORMATION. SYSTEMTIME consists of eight WORDs.
    #[repr(C)]
    struct Information {
        bias: i32,
        standard_name: [u16; 32],
        standard_date: [u16; 8],
        standard_bias: i32,
        daylight_name: [u16; 32],
        daylight_date: [u16; 8],
        daylight_bias: i32,
        key_name: [u16; 128],
        dynamic_daylight_disabled: u8,
    }
    const _: () = assert!(std::mem::size_of::<Information>() == 432);
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDynamicTimeZoneInformation(info: *mut Information) -> u32;
    }
    // SAFETY: Information has the documented C layout and no invalid bit
    // patterns. The API writes into this local struct and retains no pointer.
    let mut info: Information = unsafe { std::mem::zeroed() };
    if unsafe { GetDynamicTimeZoneInformation(&mut info) } == u32::MAX {
        return None;
    }
    let len = info
        .key_name
        .iter()
        .position(|&x| x == 0)
        .unwrap_or(info.key_name.len());
    if len == 0 || (info.dynamic_daylight_disabled != 0 && info.daylight_date[1] != 0) {
        let bias = info.bias.checked_add(info.standard_bias)?;
        return bias
            .checked_mul(-60)
            .filter(|s| s.unsigned_abs() < 86_400)
            .map(SystemZone::Fixed);
    }
    String::from_utf16(&info.key_name[..len])
        .ok()
        .map(SystemZone::Windows)
}

#[cfg(not(windows))]
pub fn system_zone() -> Option<SystemZone> {
    std::env::var("TZ").ok().map(SystemZone::Iana)
}
