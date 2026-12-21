//! The browser process is the sole caller of the system controller API.
//! IPC carries a fixed-size sample without hardware identifiers or packet counters.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct Sample {
    pub buttons: u16,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub left_x: i16,
    pub left_y: i16,
    pub right_x: i16,
    pub right_y: i16,
}

crate::wire_fields!(Sample {
    buttons,
    left_trigger,
    right_trigger,
    left_x,
    left_y,
    right_x,
    right_y
});

pub const SLOTS: usize = 4;
pub type Samples = [Option<Sample>; SLOTS];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    Probe(u64),
    Poll(u64),
}
crate::wire_enum!(Request { 1=>Probe(id), 2=>Poll(id) });

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reply {
    Unavailable,
    Denied,
    Ready,
    Samples(Option<Sample>, Option<Sample>, Option<Sample>, Option<Sample>),
}
crate::wire_enum!(Reply { 1=>Unavailable, 2=>Denied, 3=>Ready, 4=>Samples(a,b,c,d) });

impl Sample {
    /// Require a fresh action, not an axis already held when focus changed.
    pub fn gesture_since(self, old: Self) -> bool {
        const TRIGGER: u8 = 127;
        const AXIS: u16 = 16_384;
        (self.buttons & !old.buttons) != 0
            || (self.left_trigger > TRIGGER && old.left_trigger <= TRIGGER)
            || (self.right_trigger > TRIGGER && old.right_trigger <= TRIGGER)
            || [
                (self.left_x, old.left_x),
                (self.left_y, old.left_y),
                (self.right_x, old.right_x),
                (self.right_y, old.right_y),
            ]
            .into_iter()
            .any(|(v, last)| v.unsigned_abs() >= AXIS && last.unsigned_abs() < AXIS)
    }

    pub fn axes(self) -> [f64; 4] {
        fn unit(v: i16) -> f64 {
            f64::from(v) / if v < 0 { 32768. } else { 32767. }
        }
        // XInput's positive Y points up, whereas the standard mapping points down.
        [
            unit(self.left_x),
            -unit(self.left_y),
            unit(self.right_x),
            -unit(self.right_y),
        ]
    }

    /// Standard mapping through D-pad right. XInput does not expose a home button.
    pub fn values(self) -> [f64; 16] {
        let bit = |mask: u16| f64::from(u8::from(self.buttons & mask != 0));
        [
            bit(0x1000),
            bit(0x2000),
            bit(0x4000),
            bit(0x8000), // A, B, X, Y
            bit(0x0100),
            bit(0x0200), // shoulders
            f64::from(self.left_trigger) / 255.,
            f64::from(self.right_trigger) / 255.,
            bit(0x0020),
            bit(0x0010), // back, start
            bit(0x0040),
            bit(0x0080), // sticks
            bit(1),
            bit(2),
            bit(4),
            bit(8), // D-pad
        ]
    }
}

/// Only resolves the system entry point. Probing never polls any devices.
pub fn available() -> bool {
    #[cfg(windows)]
    {
        windows::entry().is_some()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub fn read(slot: usize) -> Option<Sample> {
    if slot >= SLOTS {
        return None;
    }
    #[cfg(windows)]
    {
        windows::read(slot as u32)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(windows)]
mod windows {
    use super::Sample;
    use std::{ffi::c_void, ptr, sync::OnceLock};

    #[derive(Default)]
    #[repr(C)]
    pub(super) struct State {
        packet: u32,
        gamepad: Sample,
    }
    type Entry = unsafe extern "system" fn(u32, *mut State) -> u32;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
        fn FreeLibrary(module: *mut c_void) -> i32;
    }

    pub(super) fn entry() -> Option<Entry> {
        static ENTRY: OnceLock<Option<Entry>> = OnceLock::new();
        *ENTRY.get_or_init(|| {
            for dll in ["xinput1_4.dll", "xinput9_1_0.dll"] {
                let name: Vec<u16> = dll.encode_utf16().chain([0]).collect();
                // LOAD_LIBRARY_SEARCH_SYSTEM32. Keep the successful module
                // referenced for the lifetime of the cached function pointer.
                unsafe {
                    let handle = LoadLibraryExW(name.as_ptr(), ptr::null_mut(), 0x800);
                    if handle.is_null() {
                        continue;
                    }
                    let addr = GetProcAddress(handle, b"XInputGetState\0".as_ptr());
                    if !addr.is_null() {
                        return Some(std::mem::transmute::<*mut c_void, Entry>(addr));
                    }
                    FreeLibrary(handle);
                }
            }
            None
        })
    }

    pub(super) fn read(index: u32) -> Option<Sample> {
        let get = entry()?;
        let mut state = State::default();
        if unsafe { get(index, &mut state) } != 0 {
            return None;
        }
        state.gamepad.buttons &= 0xf3ff; // mask reserved bits
        Some(state.gamepad)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::Wire;

    #[test]
    fn standard_mapping_gesture_and_wire() {
        assert_eq!(std::mem::size_of::<Sample>(), 12);
        let sample = Sample {
            buttons: 0x1019,
            left_trigger: 255,
            right_trigger: 51,
            left_x: i16::MIN,
            left_y: i16::MAX,
            right_x: i16::MAX,
            right_y: i16::MIN,
        };
        assert_eq!(sample.axes(), [-1., -1., 1., 1.]);
        assert_eq!(
            sample.values(),
            [1., 0., 0., 0., 0., 0., 1., 0.2, 0., 1., 0., 0., 1., 0., 0., 1.]
        );
        let idle = Sample::default();
        assert!(sample.gesture_since(idle));
        assert!(!sample.gesture_since(sample));
        assert!(!idle.gesture_since(sample));
        assert!(!Sample { left_y: 4096, ..idle }.gesture_since(idle));
        assert!(
            Sample {
                left_y: i16::MIN,
                ..idle
            }
            .gesture_since(idle)
        );
        assert!(
            Sample {
                right_trigger: 128,
                ..idle
            }
            .gesture_since(idle)
        );
        let msg = Reply::Samples(None, Some(sample), None, None);
        assert_eq!(Reply::decode(&msg.encode().unwrap()).unwrap(), msg);
    }
}
