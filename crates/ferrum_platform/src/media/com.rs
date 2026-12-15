//! Windows x64, COM interfaces from unknwn.h, mfobjects.h, mftransform.h
//! and audioclient.h. No apartment-bound pointer crosses a Rust thread.
use core::ffi::c_void;
use std::ptr::{self, NonNull};
pub(super) type Raw = *mut c_void;
pub(super) type Res<T> = Result<T, String>;
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Guid(u32, u16, u16, [u8; 8]);
pub(super) const fn guid(n: u128) -> Guid {
    Guid(
        (n >> 96) as u32,
        (n >> 80) as u16,
        (n >> 64) as u16,
        (n as u64).to_be_bytes(),
    )
}
#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(reserved: Raw, flags: u32) -> i32;
    fn CoUninitialize();
    fn CoCreateInstance(
        class: *const Guid,
        outer: Raw,
        context: u32,
        id: *const Guid,
        out: *mut Raw,
    ) -> i32;
    pub(super) fn CoTaskMemFree(pointer: Raw);
}
pub(super) fn check(hr: i32, op: &str) -> Res<()> {
    if hr < 0 {
        Err(format!("{op}: HRESULT {hr:#010x}"))
    } else {
        Ok(())
    }
}
pub(super) struct Apartment(std::marker::PhantomData<Raw>);
impl Apartment {
    pub fn enter() -> Res<Self> {
        // SAFETY: COM requires a null first parameter. Enter the MTA.
        check(
            unsafe { CoInitializeEx(ptr::null_mut(), 0) },
            "CoInitializeEx",
        )?;
        Ok(Self(std::marker::PhantomData))
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: one matching successful call on this same thread.
        unsafe { CoUninitialize() }
    }
}

pub(super) struct Com(NonNull<c_void>);
impl Com {
    /// SAFETY: p is a new owned reference from the requested COM interface.
    pub unsafe fn take(p: Raw) -> Res<Self> {
        NonNull::new(p)
            .map(Self)
            .ok_or_else(|| "Null COM interface".to_string())
    }
    pub fn create(class: &Guid, iid: &Guid) -> Res<Self> {
        let mut p = ptr::null_mut();
        // SAFETY: CLSCTX_INPROC_SERVER, no aggregation, valid out parameter.
        check(
            unsafe { CoCreateInstance(class, ptr::null_mut(), 1, iid, &mut p) },
            "CoCreateInstance",
        )?;
        unsafe { Self::take(p) }
    }
    pub fn raw(&self) -> Raw {
        self.0.as_ptr()
    }
    pub fn query(&self, iid: &Guid) -> Res<Self> {
        let mut out = ptr::null_mut();
        // SAFETY: slot 0 of every COM interface is IUnknown::QueryInterface.
        let hr = unsafe { invoke!(*self, 0, *const Guid => iid, *mut Raw => &mut out) };
        check(hr, "QueryInterface")?;
        unsafe { Self::take(out) }
    }
    /// SAFETY: index and signature must match this object's interface.
    pub unsafe fn slot(&self, index: usize) -> Raw {
        unsafe { *(*self.raw().cast::<*const Raw>()).add(index) }
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: slot 2 of every COM interface is IUnknown::Release.
        unsafe {
            let release: unsafe extern "system" fn(Raw) -> u32 = std::mem::transmute(self.slot(2));
            release(self.raw());
        }
    }
}
// This macro is used only within unsafe blocks. All signatures are spelled
// out at the callsite to keep the ABI visible during review.
macro_rules! invoke {
    ($obj:expr,$slot:expr $(, $ty:ty => $arg:expr)* $(,)?)=>{
        {
            let object:&$crate::media::com::Com=&$obj;
            let method:unsafe extern "system" fn($crate::media::com::Raw $(,$ty)*)->i32=
                std::mem::transmute(object.slot($slot));
            method(object.raw() $(,$arg)*)
        }
    }
}
pub(super) use invoke;
