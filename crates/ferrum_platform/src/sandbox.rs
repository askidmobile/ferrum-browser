//! Windows desktop isolation for the browser's own renderer executable.
//! The only inherited handles are the two ends of a private pipe pair
//! and a NUL sink. Every worker has a unique temporary AppContainer.
use std::ffi::{OsStr, OsString, c_void};
use std::fs::File;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use std::time::Duration;

pub const SWITCH: &str = "--ferrum-renderer";
type Handle = RawHandle;

#[repr(C)]
struct Capabilities {
    sid: *mut c_void,
    entries: *mut c_void,
    count: u32,
    reserved: u32,
}

#[repr(C)]
#[derive(Default)]
struct StartupInfo {
    cb: u32,
    reserved: *mut u16,
    desktop: *mut u16,
    title: *mut u16,
    geometry: [u32; 7],
    flags: u32,
    show: u16,
    reserved_len: u16,
    reserved2: *mut u8,
    input: Handle,
    output: Handle,
    error: Handle,
    list: *mut c_void,
}
#[repr(C)]
#[derive(Default)]
struct ProcessInfo {
    process: Handle,
    thread: Handle,
    pid: u32,
    tid: u32,
}
#[repr(C)]
#[derive(Default)]
struct ProcessMemoryCountersEx {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
    private_usage: usize,
}
#[cfg(target_pointer_width = "64")]
const _: () = assert!(
    size_of::<StartupInfo>() == 112
        && size_of::<Capabilities>() == 24
        && size_of::<ProcessInfo>() == 24
        && size_of::<ProcessMemoryCountersEx>() == 80
);

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreatePipe(read: *mut Handle, write: *mut Handle, attrs: *const c_void, size: u32) -> i32;
    fn SetHandleInformation(handle: Handle, mask: u32, flags: u32) -> i32;
    fn InitializeProcThreadAttributeList(
        list: *mut c_void,
        count: u32,
        flags: u32,
        bytes: *mut usize,
    ) -> i32;
    fn DeleteProcThreadAttributeList(list: *mut c_void);
    fn UpdateProcThreadAttribute(
        list: *mut c_void,
        flags: u32,
        attribute: usize,
        value: *mut c_void,
        size: usize,
        previous: *mut c_void,
        required: *mut usize,
    ) -> i32;
    fn CreateProcessW(
        exe: *const u16,
        cmd: *mut u16,
        pa: *const c_void,
        ta: *const c_void,
        inherit: i32,
        flags: u32,
        env: *const c_void,
        dir: *const u16,
        startup: *mut StartupInfo,
        out: *mut ProcessInfo,
    ) -> i32;
    fn GetSystemWindowsDirectoryW(dir: *mut u16, count: u32) -> u32;
    fn GetCurrentProcess() -> Handle;
    fn WaitForSingleObject(handle: Handle, ms: u32) -> u32;
    fn GetExitCodeProcess(process: Handle, code: *mut u32) -> i32;
    fn TerminateJobObject(job: Handle, code: u32) -> i32;
    fn SetErrorMode(mode: u32) -> u32;
    fn K32GetProcessMemoryInfo(
        process: Handle,
        counters: *mut ProcessMemoryCountersEx,
        cb: u32,
    ) -> i32;
}
#[link(name = "userenv")]
unsafe extern "system" {
    fn CreateAppContainerProfile(
        name: *const u16,
        display: *const u16,
        description: *const u16,
        capabilities: *const c_void,
        count: u32,
        sid: *mut *mut c_void,
    ) -> i32;
    fn DeleteAppContainerProfile(name: *const u16) -> i32;
}
#[link(name = "advapi32")]
unsafe extern "system" {
    fn FreeSid(sid: *mut c_void) -> *mut c_void;
    fn OpenProcessToken(process: Handle, access: u32, token: *mut Handle) -> i32;
    fn GetTokenInformation(
        token: Handle,
        kind: u32,
        info: *mut c_void,
        size: u32,
        actual: *mut u32,
    ) -> i32;
}
fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(Some(0)).collect()
}
/// Creates the anonymous byte pipe pair used for renderer IPC: the read end is
/// first and the write end is second. The 4 MiB buffer lets an entire 1320x860
/// BGRA frame transfer without dozens of 64 KiB round-trip stalls. Exposed for
/// the resource-cache probe so transport measurements use the renderer's pipe
/// geometry.
pub fn pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
    // 4 MiB pipe buffer lets an entire 1320x860 BGRA frame (~4.5 MiB or less
    // for the content viewport) transfer without dozens of 64 KiB round-trip stalls.
    const PIPE_BUF_BYTES: u32 = 4 * 1024 * 1024;
    let (mut read, mut write) = (null_mut(), null_mut());
    // SAFETY: both result slots are valid. On success ownership of two
    // independent handles is transferred to the two wrappers.
    unsafe {
        check(CreatePipe(&mut read, &mut write, null(), PIPE_BUF_BYTES))?;
        Ok((
            OwnedHandle::from_raw_handle(read),
            OwnedHandle::from_raw_handle(write),
        ))
    }
}

struct Sid(*mut c_void);
struct Profile(Vec<u16>);
impl Profile {
    fn new() -> io::Result<(Self, Sid)> {
        let mut random = [0u8; 16];
        crate::secure_random(&mut random)?;
        let name = wide(format!(
            "Ferrum.Renderer.{:032x}",
            u128::from_ne_bytes(random)
        ));
        let mut sid = null_mut();
        // SAFETY: all metadata strings are terminated. Only successful
        // creation transfers ownership, never reuse an existing profile.
        let hr = unsafe {
            CreateAppContainerProfile(
                name.as_ptr(),
                name.as_ptr(),
                name.as_ptr(),
                null(),
                0,
                &mut sid,
            )
        };
        if hr < 0 || sid.is_null() {
            return Err(io::Error::from_raw_os_error(hr));
        }
        Ok((Self(name), Sid(sid)))
    }
}
impl Drop for Profile {
    fn drop(&mut self) {
        // SAFETY: only a fresh unique name owned by this worker.
        let hr = unsafe { DeleteAppContainerProfile(self.0.as_ptr()) };
        if hr < 0 {
            eprintln!("AppContainer cleanup failed: {hr:#x}");
        }
    }
}
impl Drop for Sid {
    fn drop(&mut self) {
        // SAFETY: the SID was returned by CreateAppContainerProfile exactly once.
        unsafe {
            FreeSid(self.0);
        }
    }
}

struct Attributes(Vec<usize>);
impl Attributes {
    fn new(count: u32) -> io::Result<Self> {
        let mut bytes = 0;
        // SAFETY: the sizing call accepts a null list. Storage is pointer
        // aligned and remains live until after DeleteProcThreadAttributeList.
        unsafe {
            InitializeProcThreadAttributeList(null_mut(), count, 0, &mut bytes);
            if bytes == 0 || bytes > 1024 * 1024 {
                return Err(io::Error::last_os_error());
            }
            let mut list = vec![0; bytes.div_ceil(size_of::<usize>())];
            check(InitializeProcThreadAttributeList(
                list.as_mut_ptr().cast(),
                count,
                0,
                &mut bytes,
            ))?;
            Ok(Self(list))
        }
    }
    fn ptr(&mut self) -> *mut c_void {
        self.0.as_mut_ptr().cast()
    }
    /// The caller keeps the typed storage alive up to CreateProcessW and
    /// the destruction of this attribute list.
    unsafe fn add<T>(&mut self, index: usize, value: &T) -> io::Result<()> {
        const INPUT: usize = 0x20000;
        // SAFETY: this is an input-only attribute and the caller upholds
        // the lifetime and size contract for its specific attribute.
        unsafe {
            check(UpdateProcThreadAttribute(
                self.ptr(),
                0,
                INPUT | index,
                std::ptr::from_ref(value).cast_mut().cast(),
                size_of::<T>(),
                null_mut(),
                null_mut(),
            ))
        }
    }
}
impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: only a successfully initialized list is wrapped.
        unsafe {
            DeleteProcThreadAttributeList(self.ptr());
        }
    }
}
fn windows_dir() -> io::Result<OsString> {
    let mut bytes = vec![0u16; 32768];
    // SAFETY: the supplied length is in UTF-16 code units.
    let n = unsafe { GetSystemWindowsDirectoryW(bytes.as_mut_ptr(), bytes.len() as u32) } as usize;
    if n == 0 || n >= bytes.len() {
        return Err(io::Error::last_os_error());
    }
    Ok(OsString::from_wide(&bytes[..n]))
}
fn environment(root: &OsStr) -> Vec<u16> {
    let mut env = Vec::new();
    // Windows needs LOCALAPPDATA to locate the temporary container.
    // Do not pass through arbitrary environment variables or search paths.
    if let Some(path) = std::env::var_os("LOCALAPPDATA") {
        let mut value = OsString::from("LOCALAPPDATA=");
        value.push(path);
        env.extend(wide(value));
    }
    for (var, suffix) in [
        ("PATH=", r"\System32"),
        ("SystemRoot=", ""),
        ("windir=", ""),
    ] {
        let mut value = OsString::from(var);
        value.push(root);
        value.push(suffix);
        env.extend(wide(value));
    }
    env.push(0);
    env
}

/// Closing the last owner of the job tears down the worker, even when it
/// is blocked, busy or the browser closes without an orderly shutdown.
pub struct Process {
    job: OwnedHandle,
    process: OwnedHandle,
    pid: u32,
    _profile: Profile,
}
impl Process {
    pub fn id(&self) -> u32 {
        self.pid
    }
    /// Queries `(working_set_bytes, private_commit_bytes)` of this sandboxed renderer
    /// process from the trusted broker without requiring child cooperation.
    pub fn memory_bytes(&self) -> Option<(u64, u64)> {
        query_process_memory(self.process.as_raw_handle()).or_else(|| {
            crate::worker::job_peak_memory(self.job.as_raw_handle()).map(|b| (b, b))
        })
    }
    /// Duplicates a broker-owned anonymous shared-memory section into this
    /// zero-capability AppContainer child with non-inheritable read/write access.
    pub fn duplicate_shm(&self, region: &crate::shm::ShmBrokerRegion) -> io::Result<u64> {
        // SAFETY: `self.process` is the owned handle returned by `CreateProcessW`
        // (with PROCESS_DUP_HANDLE) and stays live for the duration of `&self`.
        unsafe { region.duplicate_for_process(self.process.as_raw_handle()) }
    }
    pub fn stop(&self) {
        // SAFETY: this job was created specifically for this process.
        unsafe {
            TerminateJobObject(self.job.as_raw_handle(), 1);
        }
    }
    /// Query the child's OS exit code without blocking; returns `Ok(None)` if
    /// the process is still running.
    pub fn exit_code(&self) -> io::Result<Option<u32>> {
        self.wait(Duration::ZERO)
    }

    pub fn wait(&self, timeout: Duration) -> io::Result<Option<u32>> {
        let ms = timeout.as_millis().min((u32::MAX - 1) as u128) as u32;
        // SAFETY: the handle stays live during both calls.
        unsafe {
            match WaitForSingleObject(self.process.as_raw_handle(), ms) {
                258 => Ok(None),
                0 => {
                    let mut status = 0;
                    check(GetExitCodeProcess(
                        self.process.as_raw_handle(),
                        &mut status,
                    ))?;
                    Ok(Some(status))
                }
                _ => Err(io::Error::last_os_error()),
            }
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if self.wait(Duration::ZERO).ok().flatten().is_none() {
            self.stop();
            let _ = self.wait(Duration::from_secs(2));
        }
    }
}

pub struct Child {
    pub process: Process,
    pub send: File,
    pub receive: File,
}

static SPAWN: Mutex<()> = Mutex::new(());

/// Spawn exactly the current image. The command line contains no URL,
/// path from a page or session secret. The sandbox has no network capability.
pub fn spawn(memory: usize) -> io::Result<Child> {
    // CREATE_NO_WINDOW still requires console setup for console-subsystem
    // embedders. A detached worker uses only the supplied pipe handles.
    const DETACHED_PROCESS: u32 = 8;
    const STARTF_USESTDHANDLES: u32 = 0x100;
    const CREATE_UNICODE_ENVIRONMENT: u32 = 0x400;
    const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x80000;
    const INHERIT: u32 = 1;
    let (profile, sid) = Profile::new()?;
    let executable = std::env::current_exe()?;
    let app = wide(executable.as_os_str());
    let mut args = OsString::from("\"");
    args.push(executable);
    args.push("\" ");
    args.push(SWITCH);
    let mut cmd = wide(args);
    let system = windows_dir()?;
    let env = environment(&system);
    let current = wide(system);
    let job = crate::worker::job(memory, true)?;
    let caps = Capabilities {
        sid: sid.0,
        entries: null_mut(),
        count: 0,
        reserved: 0,
    };
    let _guard = SPAWN.lock().unwrap_or_else(|p| p.into_inner());
    let (input, tx) = pipe()?;
    let (rx, output) = pipe()?;
    let err = std::fs::OpenOptions::new().write(true).open("NUL")?;
    let handles = [
        input.as_raw_handle(),
        output.as_raw_handle(),
        err.as_raw_handle(),
    ];
    let no_children = 1u32;
    let jobs = [job.as_raw_handle()];
    // Disable extension points and dynamic executable pages. Only load
    // local images above low integrity, preferring the system directory.
    let mitigations: u64 = (1 << 32) | (1 << 36) | (1 << 52) | (1 << 56) | (1 << 60);
    let mut attrs = Attributes::new(5)?;
    // SAFETY: the five input buffers and all referenced handles live
    // through CreateProcessW and attribute cleanup. No handle other than
    // the child pipe ends and its error sink is on the inheritance list.
    unsafe {
        for &handle in &handles {
            check(SetHandleInformation(handle, INHERIT, INHERIT))?;
        }
        attrs.add(2, &handles)?;
        attrs.add(7, &mitigations)?;
        attrs.add(9, &caps)?;
        attrs.add(13, &jobs)?;
        attrs.add(14, &no_children)?;
        let mut si = StartupInfo {
            cb: size_of::<StartupInfo>() as u32,
            flags: STARTF_USESTDHANDLES,
            input: handles[0],
            output: handles[1],
            error: handles[2],
            list: attrs.ptr(),
            ..Default::default()
        };
        let mut pi = ProcessInfo::default();
        check(CreateProcessW(
            app.as_ptr(),
            cmd.as_mut_ptr(),
            null(),
            null(),
            1,
            DETACHED_PROCESS | EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
            env.as_ptr().cast(),
            current.as_ptr(),
            &mut si,
            &mut pi,
        ))
        .map_err(|e| io::Error::new(e.kind(), format!("CreateProcessW: {e}")))?;
        drop(attrs);
        let _thread = OwnedHandle::from_raw_handle(pi.thread);
        let process = OwnedHandle::from_raw_handle(pi.process);
        Ok(Child {
            process: Process {
                job,
                process,
                pid: pi.pid,
                _profile: profile,
            },
            send: File::from(tx),
            receive: File::from(rx),
        })
    }
}

/// Never serve a worker endpoint in a normally launched, unrestricted
/// process. Verify the OS token before reading any renderer message.
pub fn verify_worker() -> io::Result<()> {
    let mut raw = null_mut();
    // SAFETY: the pseudo handle denotes this process, the query token
    // is wrapped once, and all output buffers are of the documented sizes.
    unsafe {
        check(OpenProcessToken(GetCurrentProcess(), 8, &mut raw))?;
        let token = OwnedHandle::from_raw_handle(raw);
        let mut is_container = 0u32;
        let mut actual = 0;
        check(GetTokenInformation(
            token.as_raw_handle(),
            29,
            std::ptr::addr_of_mut!(is_container).cast(),
            4,
            &mut actual,
        ))?;
        if is_container == 0 || actual != 4 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "renderer requires AppContainer",
            ));
        }
        let mut caps = [0usize; 4];
        check(GetTokenInformation(
            token.as_raw_handle(),
            30,
            caps.as_mut_ptr().cast(),
            size_of_val(&caps) as u32,
            &mut actual,
        ))?;
        if actual < 4 || caps[0] as u32 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "unexpected renderer capabilities",
            ));
        }
        SetErrorMode(0x0001 | 0x0002 | 0x8000);
    }
    Ok(())
}

fn query_process_memory(handle: Handle) -> Option<(u64, u64)> {
    let mut counters = ProcessMemoryCountersEx {
        cb: size_of::<ProcessMemoryCountersEx>() as u32,
        ..Default::default()
    };
    // SAFETY: `counters` is valid and sized to `ProcessMemoryCountersEx`.
    let ok = unsafe {
        K32GetProcessMemoryInfo(
            handle,
            &mut counters,
            size_of::<ProcessMemoryCountersEx>() as u32,
        )
    };
    if ok == 0 {
        return None;
    }
    let working_set = counters.working_set_size as u64;
    let private_bytes = counters.private_usage.max(counters.pagefile_usage) as u64;
    Some((working_set, private_bytes))
}

/// Queries `(working_set_bytes, private_commit_bytes)` for the current process.
pub fn current_process_memory_bytes() -> Option<(u64, u64)> {
    // SAFETY: `GetCurrentProcess` returns the pseudo-handle for this process.
    query_process_memory(unsafe { GetCurrentProcess() })
}
