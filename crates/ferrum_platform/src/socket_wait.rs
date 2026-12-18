//! Cross-platform wakeable TCP socket readability waiter.
//!
//! Allows an HTTP/2 session loop to sleep until either the peer sends bytes
//! (or closes the socket) OR another thread wakes the loop to enqueue a new
//! request — eliminating blocking `SO_RCVTIMEO` write-starvation without
//! polling or external crates.

/// Outcome of [`SocketWaiter::wait`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitResult {
    /// The socket has data ready to read or the peer closed/errored it.
    Readable,
    /// [`SocketWaker::wake`] was called.
    Woken,
    /// Neither event occurred before the timeout elapsed.
    TimedOut,
}

#[cfg(target_os = "windows")]
mod imp {
    use super::WaitResult;
    use std::ffi::c_void;
    use std::io;
    use std::net::TcpStream;
    use std::os::windows::io::AsRawSocket;
    use std::ptr::null_mut;
    use std::sync::Arc;
    use std::time::Duration;

    type HANDLE = *mut c_void;
    type WSAEVENT = *mut c_void;
    type SOCKET = usize;
    type DWORD = u32;
    type BOOL = i32;

    const FD_READ: i32 = 1 << 0;
    const FD_CLOSE: i32 = 1 << 5;
    const WAIT_OBJECT_0: DWORD = 0x0000_0000;
    const WAIT_TIMEOUT: DWORD = 0x0000_0102;
    const WAIT_FAILED: DWORD = 0xFFFF_FFFF;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateEventW(
            lpEventAttributes: *const c_void,
            bManualReset: BOOL,
            bInitialState: BOOL,
            lpName: *const u16,
        ) -> HANDLE;
        fn SetEvent(hEvent: HANDLE) -> BOOL;
        fn ResetEvent(hEvent: HANDLE) -> BOOL;
        fn CloseHandle(hObject: HANDLE) -> BOOL;
        fn WaitForMultipleObjects(
            nCount: DWORD,
            lpHandles: *const HANDLE,
            bWaitAll: BOOL,
            dwMilliseconds: DWORD,
        ) -> DWORD;
    }

    #[link(name = "ws2_32")]
    unsafe extern "system" {
        fn WSACreateEvent() -> WSAEVENT;
        fn WSACloseEvent(hEvent: WSAEVENT) -> BOOL;
        fn WSAResetEvent(hEvent: WSAEVENT) -> BOOL;
        fn WSAEventSelect(s: SOCKET, hEventObject: WSAEVENT, lNetworkEvents: i32) -> i32;
        fn WSAGetLastError() -> i32;
    }

    struct WakeEvent(HANDLE);
    // SAFETY: Win32 Event handles are kernel objects safe to signal/reset/close
    // from any thread in the process.
    unsafe impl Send for WakeEvent {}
    unsafe impl Sync for WakeEvent {}
    impl Drop for WakeEvent {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    #[derive(Clone)]
    pub struct SocketWaker {
        wake: Arc<WakeEvent>,
    }

    impl SocketWaker {
        #[inline]
        pub fn wake(&self) {
            unsafe {
                let _ = SetEvent(self.wake.0);
            }
        }
    }

    pub struct SocketWaiter {
        wake: Arc<WakeEvent>,
        sock_event: WSAEVENT,
    }
    // SAFETY: `WSAEVENT` is a Win32 Event handle owned exclusively by this waiter.
    unsafe impl Send for SocketWaiter {}

    impl Drop for SocketWaiter {
        fn drop(&mut self) {
            if !self.sock_event.is_null() {
                unsafe {
                    let _ = WSACloseEvent(self.sock_event);
                }
            }
        }
    }

    impl SocketWaiter {
        pub fn new() -> io::Result<(Self, SocketWaker)> {
            // Manual-reset event: stays signaled until the waiter explicitly
            // calls `clear_wake()` BEFORE draining the job queue, preventing
            // lost wakeups.
            let wake_handle = unsafe { CreateEventW(null_mut(), 1, 0, null_mut()) };
            if wake_handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            let wake = Arc::new(WakeEvent(wake_handle));
            let sock_event = unsafe { WSACreateEvent() };
            if sock_event.is_null() {
                let code = unsafe { WSAGetLastError() };
                return Err(io::Error::from_raw_os_error(code));
            }
            let waker = SocketWaker {
                wake: Arc::clone(&wake),
            };
            Ok((Self { wake, sock_event }, waker))
        }

        /// Reset the wake signal. Callers MUST invoke this BEFORE checking
        /// their job queue so any concurrent `wake()` stays latched.
        #[inline]
        pub fn clear_wake(&self) {
            unsafe {
                let _ = ResetEvent(self.wake.0);
            }
        }

        /// Wait until `tcp` becomes readable/closed, `waker.wake()` is signaled
        /// (when `listen_wake` is true), or `timeout` elapses.
        ///
        /// Always restores `tcp` to blocking mode before returning.
        pub fn wait(
            &mut self,
            tcp: &TcpStream,
            listen_wake: bool,
            timeout: Duration,
        ) -> io::Result<WaitResult> {
            let sock = tcp.as_raw_socket() as SOCKET;
            unsafe {
                let _ = WSAResetEvent(self.sock_event);
                if WSAEventSelect(sock, self.sock_event, FD_READ | FD_CLOSE) != 0 {
                    let code = WSAGetLastError();
                    return Err(io::Error::from_raw_os_error(code));
                }
            }
            // WSAEventSelect already placed `tcp` into non-blocking mode and
            // armed notifications for any future packet/FIN. Peek once now to
            // convert edge-triggered notifications into race-free level check
            // for bytes or EOF that arrived before WSAEventSelect was armed.
            let mut probe = [0u8; 1];
            match tcp.peek(&mut probe) {
                Ok(_) => {
                    unsafe {
                        let _ = WSAEventSelect(sock, null_mut(), 0);
                    }
                    tcp.set_nonblocking(false)?;
                    return Ok(WaitResult::Readable);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(_) => {
                    unsafe {
                        let _ = WSAEventSelect(sock, null_mut(), 0);
                    }
                    tcp.set_nonblocking(false)?;
                    return Ok(WaitResult::Readable);
                }
            }
            let timeout_ms = timeout
                .as_millis()
                .min(u32::MAX as u128 - 1) as DWORD;
            let wait_res = if listen_wake {
                // Place `sock_event` first? Wait: placing `wake` first prioritizes
                // flushing newly queued requests immediately; both are checked by
                // the caller loop on every iteration anyway.
                let handles = [self.wake.0, self.sock_event];
                unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, timeout_ms) }
            } else {
                let handles = [self.sock_event];
                unsafe { WaitForMultipleObjects(1, handles.as_ptr(), 0, timeout_ms) }
            };
            // Detach WSAEventSelect and restore blocking mode so subsequent
            // `write_all` / TLS renegotiation calls behave deterministically.
            unsafe {
                let _ = WSAEventSelect(sock, null_mut(), 0);
            }
            tcp.set_nonblocking(false)?;

            if wait_res == WAIT_FAILED {
                return Err(io::Error::last_os_error());
            }
            if wait_res == WAIT_TIMEOUT {
                return Ok(WaitResult::TimedOut);
            }
            if listen_wake {
                if wait_res == WAIT_OBJECT_0 {
                    return Ok(WaitResult::Woken);
                }
                if wait_res == WAIT_OBJECT_0 + 1 {
                    return Ok(WaitResult::Readable);
                }
            } else if wait_res == WAIT_OBJECT_0 {
                return Ok(WaitResult::Readable);
            }
            Ok(WaitResult::TimedOut)
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    use super::WaitResult;
    use std::io;
    use std::net::TcpStream;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    #[derive(Clone)]
    pub struct SocketWaker {
        woken: Arc<AtomicBool>,
    }

    impl SocketWaker {
        #[inline]
        pub fn wake(&self) {
            self.woken.store(true, Ordering::Release);
        }
    }

    pub struct SocketWaiter {
        woken: Arc<AtomicBool>,
    }

    impl SocketWaiter {
        pub fn new() -> io::Result<(Self, SocketWaker)> {
            let woken = Arc::new(AtomicBool::new(false));
            Ok((
                Self {
                    woken: Arc::clone(&woken),
                },
                SocketWaker { woken },
            ))
        }

        #[inline]
        pub fn clear_wake(&self) {
            self.woken.store(false, Ordering::Release);
        }

        pub fn wait(
            &mut self,
            tcp: &TcpStream,
            listen_wake: bool,
            timeout: Duration,
        ) -> io::Result<WaitResult> {
            let deadline = Instant::now() + timeout;
            loop {
                if listen_wake && self.woken.load(Ordering::Acquire) {
                    return Ok(WaitResult::Woken);
                }
                tcp.set_nonblocking(true)?;
                let peek = tcp.peek(&mut [0u8; 1]);
                tcp.set_nonblocking(false)?;
                match peek {
                    Ok(_) => return Ok(WaitResult::Readable),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(_) => return Ok(WaitResult::Readable),
                }
                let rem = deadline.saturating_sub(Instant::now());
                if rem.is_zero() {
                    return Ok(WaitResult::TimedOut);
                }
                std::thread::sleep(rem.min(Duration::from_millis(1)));
            }
        }
    }
}

pub use imp::{SocketWaiter, SocketWaker};

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};
    use std::time::{Duration, Instant};

    #[test]
    fn socket_waiter_wakes_immediately_on_waker_signal() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).unwrap();
        let (_server, _) = listener.accept().unwrap();

        let (mut waiter, waker) = SocketWaiter::new().unwrap();
        waiter.clear_wake();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            waker.wake();
        });
        let start = Instant::now();
        let res = waiter
            .wait(&client, true, Duration::from_secs(2))
            .unwrap();
        handle.join().unwrap();
        assert_eq!(res, WaitResult::Woken);
        assert!(
            start.elapsed() < Duration::from_millis(200),
            "expected fast wake, took {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn socket_waiter_detects_already_buffered_data_and_peer_close() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client = TcpStream::connect(addr).unwrap();
        let (mut server, _) = listener.accept().unwrap();

        // Data already in kernel buffer before wait() is called
        server.write_all(b"ping").unwrap();
        server.flush().unwrap();
        std::thread::sleep(Duration::from_millis(5));

        let (mut waiter, _waker) = SocketWaiter::new().unwrap();
        waiter.clear_wake();
        assert_eq!(
            waiter.wait(&client, true, Duration::from_secs(1)).unwrap(),
            WaitResult::Readable
        );
        let mut buf = [0u8; 4];
        std::io::Read::read_exact(&mut client, &mut buf).unwrap();
        assert_eq!(&buf, b"ping");

        // Peer close wakes immediately
        drop(server);
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(
            waiter.wait(&client, true, Duration::from_secs(1)).unwrap(),
            WaitResult::Readable
        );
    }

    #[test]
    fn socket_waiter_respects_timeout_and_clear_wake() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).unwrap();
        let (_server, _) = listener.accept().unwrap();

        let (mut waiter, waker) = SocketWaiter::new().unwrap();
        waker.wake();
        // Signal set before wait must wake immediately (no lost wakeup)
        assert_eq!(
            waiter.wait(&client, true, Duration::from_secs(1)).unwrap(),
            WaitResult::Woken
        );
        // After clear_wake(), should time out cleanly
        waiter.clear_wake();
        assert_eq!(
            waiter
                .wait(&client, true, Duration::from_millis(15))
                .unwrap(),
            WaitResult::TimedOut
        );
    }
}
