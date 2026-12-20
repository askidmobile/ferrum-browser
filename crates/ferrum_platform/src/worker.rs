//! Process-wide limits for dedicated short-lived workers. Do not attach
//! the interactive browser or another user's process to the worker job.
#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use std::ptr::null;

    #[repr(C)]
    #[derive(Default)]
    struct BasicLimit {
        process_time: i64,
        job_time: i64,
        flags: u32,
        min_working_set: usize,
        max_working_set: usize,
        active: u32,
        affinity: usize,
        priority: u32,
        scheduling: u32,
    }
    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimit {
        basic: BasicLimit,
        io_counters: [u64; 6],
        process_memory: usize,
        job_memory: usize,
        peak_process: usize,
        peak_job: usize,
    }
    const JOB_OBJECT_LIMIT_PROCESS_MEMORY: u32 = 0x100;
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: i32 = 9;
    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(size_of::<ExtendedLimit>() == 144);

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(attrs: *const c_void, name: *const u16) -> RawHandle;
        fn SetInformationJobObject(
            job: RawHandle,
            kind: i32,
            info: *const c_void,
            size: u32,
        ) -> i32;
        fn QueryInformationJobObject(
            job: RawHandle,
            kind: i32,
            info: *mut c_void,
            size: u32,
            return_len: *mut u32,
        ) -> i32;
        fn AssignProcessToJobObject(job: RawHandle, process: RawHandle) -> i32;
        fn GetCurrentProcess() -> RawHandle;
    }

    pub(crate) fn job_peak_memory(job: RawHandle) -> Option<u64> {
        let mut info = ExtendedLimit::default();
        let mut actual = 0u32;
        // SAFETY: `info` is sized for `JOB_OBJECT_EXTENDED_LIMIT_INFORMATION` and valid for writes.
        let ok = unsafe {
            QueryInformationJobObject(
                job,
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                std::ptr::from_mut(&mut info).cast(),
                size_of::<ExtendedLimit>() as u32,
                &mut actual,
            )
        };
        if ok == 0 {
            return None;
        }
        let bytes = info.peak_process.max(info.peak_job) as u64;
        (bytes > 0).then_some(bytes)
    }
    pub(crate) fn job(memory: usize, isolated: bool) -> io::Result<OwnedHandle> {
        const SINGLE_PROCESS: u32 = 0x8;
        const NO_FAULT_DIALOG: u32 = 0x400;
        const KILL_ON_CLOSE: u32 = 0x2000;
        let info = ExtendedLimit {
            basic: BasicLimit {
                flags: JOB_OBJECT_LIMIT_PROCESS_MEMORY
                    | if isolated {
                        SINGLE_PROCESS | NO_FAULT_DIALOG | KILL_ON_CLOSE
                    } else {
                        0
                    },
                active: u32::from(isolated),
                ..Default::default()
            },
            process_memory: memory,
            ..Default::default()
        };
        // SAFETY: an unnamed job is fresh, non-inheritable, and owned by us.
        // The limit structure is valid for the entire synchronous kernel call.
        // GetCurrentProcess returns a pseudo handle that must not be closed.
        unsafe {
            let raw = CreateJobObjectW(null(), null());
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = OwnedHandle::from_raw_handle(raw);
            if SetInformationJobObject(
                job.as_raw_handle(),
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                std::ptr::from_ref(&info).cast(),
                size_of::<ExtendedLimit>() as u32,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(job)
        }
    }
    pub fn limit(memory: usize) -> io::Result<()> {
        let job = job(memory, false)?;
        // SAFETY: the job is live and GetCurrentProcess is a pseudo handle.
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), GetCurrentProcess()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // An assigned process remains in the job after we close its handle.
        Ok(())
    }
}

/// Bound the current worker's committed memory on Windows. The limit
/// lasts until process exit. It does not restrict access to files or I/O.
#[cfg(windows)]
pub use win::limit as limit_worker_memory;

#[cfg(windows)]
pub(crate) use win::{job, job_peak_memory};
