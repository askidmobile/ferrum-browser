//! Opt-in loopback-only Chrome DevTools Protocol (CDP) / Remote Debugging
//! server (`--remote-debugging-port=<port>`, `APP-11`).
//!
//! Security guarantees:
//! - Disabled by default; never started unless `--remote-debugging-port` is explicitly passed.
//! - Binds strictly to `127.0.0.1:<port>` (never `0.0.0.0` or external interfaces).
//! - Validates `Host` header against loopback (`127.0.0.1:<port>` / `localhost:<port>`)
//!   to defeat DNS rebinding attacks.
//! - Reuses `ferrum_net::realtime::websocket_accept` for RFC 6455 SHA-1 handshake.
//! - Bounded request/frame sizes (max 1 MiB) and zero external crates.

use ferrum_net::realtime::websocket_accept;
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;
const MAX_WS_FRAME_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone)]
pub struct DebugTargetInfo {
    pub id: String,
    pub title: String,
    pub url: String,
}

pub trait DebugHandler: Send + 'static {
    fn list_targets(&mut self) -> Vec<DebugTargetInfo>;
    fn handle_cdp_method(&mut self, method: &str, params_json: &str) -> Result<String, (i32, String)>;
}

/// Queued live CDP command delivered from the WebSocket thread to `BrowserApp`.
#[derive(Debug, Clone)]
pub enum CdpCommand {
    RuntimeEvaluate { id: u64, expression: String },
    PageNavigate { id: u64, url: String },
    DomGetDocument { id: u64 },
    DebuggerEnable { id: u64 },
    DebuggerDisable { id: u64 },
    DebuggerSetBreakpointByUrl { id: u64, url: String, line: u32 },
    DebuggerResume { id: u64 },
    DebuggerPause { id: u64 },
    DebuggerStepOver { id: u64 },
}

impl CdpCommand {
    pub fn id(&self) -> u64 {
        match self {
            Self::RuntimeEvaluate { id, .. }
            | Self::PageNavigate { id, .. }
            | Self::DomGetDocument { id }
            | Self::DebuggerEnable { id }
            | Self::DebuggerDisable { id }
            | Self::DebuggerSetBreakpointByUrl { id, .. }
            | Self::DebuggerResume { id }
            | Self::DebuggerPause { id }
            | Self::DebuggerStepOver { id } => *id,
        }
    }
}

#[derive(Debug, Default)]
pub struct LiveDebugState {
    pub targets: Vec<DebugTargetInfo>,
    pub nav_entries: Vec<(String, String)>,
    pub a11y_json: String,
    pub dom_summary_json: String,
    pub breakpoints: Vec<(String, u32)>,
    next_cmd_id: u64,
    cmd_queue: VecDeque<CdpCommand>,
    replies: HashMap<u64, Result<String, (i32, String)>>,
}

/// Thread-safe live target registry & command queue shared between `BrowserApp`
/// and the loopback-only `RemoteDebugServer` worker thread.
#[derive(Clone, Default)]
pub struct LiveDebugBridge {
    inner: Arc<(Mutex<LiveDebugState>, Condvar)>,
}

impl LiveDebugBridge {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn update_targets(
        &self,
        targets: Vec<DebugTargetInfo>,
        nav_entries: Vec<(String, String)>,
        a11y_json: String,
        dom_summary_json: String,
    ) {
        let mut st = self.inner.0.lock().unwrap_or_else(|e| e.into_inner());
        st.targets = targets;
        st.nav_entries = nav_entries;
        st.a11y_json = a11y_json;
        st.dom_summary_json = dom_summary_json;
    }

    pub fn enqueue_and_wait(
        &self,
        make_cmd: impl FnOnce(u64) -> CdpCommand,
        timeout: Duration,
    ) -> Result<String, (i32, String)> {
        let (lock, cvar) = &*self.inner;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.next_cmd_id = st.next_cmd_id.wrapping_add(1).max(1);
        let id = st.next_cmd_id;
        st.cmd_queue.push_back(make_cmd(id));
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if let Some(reply) = st.replies.remove(&id) {
                return reply;
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return Err((-32000, String::from("CDP command timed out waiting for active tab")));
            }
            let (guard, timeout_res) = cvar
                .wait_timeout(st, remaining)
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
            if timeout_res.timed_out()
                && !st.replies.contains_key(&id)
            {
                return Err((-32000, String::from("CDP command timed out waiting for active tab")));
            }
        }
    }

    pub fn drain_commands(&self) -> Vec<CdpCommand> {
        let mut st = self.inner.0.lock().unwrap_or_else(|e| e.into_inner());
        st.cmd_queue.drain(..).collect()
    }

    pub fn complete_command(&self, id: u64, reply: Result<String, (i32, String)>) {
        let (lock, cvar) = &*self.inner;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.replies.insert(id, reply);
        cvar.notify_all();
    }

    pub fn list_targets(&self) -> Vec<DebugTargetInfo> {
        self.inner
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .targets
            .clone()
    }
}

pub struct LiveDebugHandler {
    pub bridge: LiveDebugBridge,
}

impl DebugHandler for LiveDebugHandler {
    fn list_targets(&mut self) -> Vec<DebugTargetInfo> {
        self.bridge.list_targets()
    }

    fn handle_cdp_method(
        &mut self,
        method: &str,
        params_json: &str,
    ) -> Result<String, (i32, String)> {
        let wait = Duration::from_millis(1500);
        match method {
            "Browser.getVersion" => Ok(format!(
                r#"{{"protocolVersion":"1.3","product":"Ferrum/{}","userAgent":"Ferrum/{}"}}"#,
                crate::pages::VERSION,
                crate::pages::VERSION
            )),
            "Target.getTargets" => {
                let targets = self.bridge.list_targets();
                let items: Vec<String> = targets
                    .iter()
                    .map(|t| {
                        format!(
                            r#"{{"targetId":"{}","type":"page","title":"{}","url":"{}"}}"#,
                            json_escape(&t.id),
                            json_escape(&t.title),
                            json_escape(&t.url)
                        )
                    })
                    .collect();
                Ok(format!(r#"{{"targetInfos":[{}]}}"#, items.join(",")))
            }
            "Page.getNavigationHistory" => {
                let st = self.bridge.inner.0.lock().unwrap_or_else(|e| e.into_inner());
                let items: Vec<String> = st
                    .nav_entries
                    .iter()
                    .enumerate()
                    .map(|(i, (url, title))| {
                        format!(
                            r#"{{"id":{},"url":"{}","title":"{}"}}"#,
                            i + 1,
                            json_escape(url),
                            json_escape(title)
                        )
                    })
                    .collect();
                let cur = st.nav_entries.len().saturating_sub(1);
                Ok(format!(r#"{{"currentIndex":{cur},"entries":[{}]}}"#, items.join(",")))
            }
            "Accessibility.getFullAXTree" => {
                let st = self.bridge.inner.0.lock().unwrap_or_else(|e| e.into_inner());
                if st.a11y_json.is_empty() {
                    Ok(String::from(r#"{"nodes":[]}"#))
                } else {
                    Ok(st.a11y_json.clone())
                }
            }
            "Runtime.evaluate" => {
                let expression = extract_json_str(params_json, "expression").unwrap_or_default();
                if expression.is_empty() {
                    return Err((-32602, String::from("Runtime.evaluate requires 'expression'")));
                }
                self.bridge.enqueue_and_wait(|id| CdpCommand::RuntimeEvaluate { id, expression }, wait)
            }
            "Page.navigate" => {
                let url = extract_json_str(params_json, "url").unwrap_or_default();
                let allowed = url.starts_with("https://")
                    || url.starts_with("http://")
                    || url.starts_with("about:");
                if !allowed {
                    return Err((-32602, String::from("Page.navigate permits only http(s):// or about:")));
                }
                self.bridge.enqueue_and_wait(|id| CdpCommand::PageNavigate { id, url }, wait)
            }
            "DOM.getDocument" => {
                self.bridge.enqueue_and_wait(|id| CdpCommand::DomGetDocument { id }, wait)
            }
            "Debugger.enable" => {
                self.bridge.enqueue_and_wait(|id| CdpCommand::DebuggerEnable { id }, wait)
            }
            "Debugger.disable" => {
                self.bridge.enqueue_and_wait(|id| CdpCommand::DebuggerDisable { id }, wait)
            }
            "Debugger.setBreakpointByUrl" => {
                let url = extract_json_str(params_json, "url").unwrap_or_default();
                let line = extract_json_u64(params_json, "lineNumber").unwrap_or(0) as u32 + 1;
                self.bridge.enqueue_and_wait(
                    |id| CdpCommand::DebuggerSetBreakpointByUrl { id, url, line },
                    wait,
                )
            }
            "Debugger.resume" => {
                self.bridge.enqueue_and_wait(|id| CdpCommand::DebuggerResume { id }, wait)
            }
            "Debugger.pause" => {
                self.bridge.enqueue_and_wait(|id| CdpCommand::DebuggerPause { id }, wait)
            }
            "Debugger.stepOver" => {
                self.bridge.enqueue_and_wait(|id| CdpCommand::DebuggerStepOver { id }, wait)
            }
            other => Err((-32601, format!("Method '{other}' is not implemented"))),
        }
    }
}

/// Default read-only metadata snapshot handler used by standalone tests.
#[derive(Debug, Clone, Default)]
pub struct StaticDebugSnapshot {
    pub targets: Vec<DebugTargetInfo>,
    pub nav_entries: Vec<(String, String)>,
    pub a11y_json: String,
    pub dom_summary_json: String,
    pub breakpoints: Vec<(String, u32)>,
}

pub struct SharedSnapshotHandler {
    pub state: Arc<Mutex<StaticDebugSnapshot>>,
}

impl DebugHandler for SharedSnapshotHandler {
    fn list_targets(&mut self) -> Vec<DebugTargetInfo> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .targets
            .clone()
    }

    fn handle_cdp_method(
        &mut self,
        method: &str,
        params_json: &str,
    ) -> Result<String, (i32, String)> {
        dispatch_snapshot_cdp(&self.state, method, params_json)
    }
}

pub fn dispatch_snapshot_cdp(
    state: &Arc<Mutex<StaticDebugSnapshot>>,
    method: &str,
    params_json: &str,
) -> Result<String, (i32, String)> {
    match method {
        "Browser.getVersion" => Ok(format!(
            r#"{{"protocolVersion":"1.3","product":"Ferrum/{}","userAgent":"Ferrum/{}"}}"#,
            crate::pages::VERSION,
            crate::pages::VERSION
        )),
        "Target.getTargets" => {
            let guard = state.lock().unwrap_or_else(|e| e.into_inner());
            let items: Vec<String> = guard
                .targets
                .iter()
                .map(|t| {
                    format!(
                        r#"{{"targetId":"{}","type":"page","title":"{}","url":"{}"}}"#,
                        json_escape(&t.id),
                        json_escape(&t.title),
                        json_escape(&t.url)
                    )
                })
                .collect();
            Ok(format!(r#"{{"targetInfos":[{}]}}"#, items.join(",")))
        }
        "Page.getNavigationHistory" => {
            let guard = state.lock().unwrap_or_else(|e| e.into_inner());
            let items: Vec<String> = guard
                .nav_entries
                .iter()
                .enumerate()
                .map(|(i, (url, title))| {
                    format!(
                        r#"{{"id":{},"url":"{}","title":"{}"}}"#,
                        i + 1,
                        json_escape(url),
                        json_escape(title)
                    )
                })
                .collect();
            let cur = guard.nav_entries.len().saturating_sub(1);
            Ok(format!(r#"{{"currentIndex":{cur},"entries":[{}]}}"#, items.join(",")))
        }
        "DOM.getDocument" => {
            let guard = state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.dom_summary_json.is_empty() {
                Ok(String::from(r##"{"root":{"nodeId":1,"nodeType":9,"nodeName":"#document"}}"##))
            } else {
                Ok(guard.dom_summary_json.clone())
            }
        }
        "Accessibility.getFullAXTree" => {
            let guard = state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.a11y_json.is_empty() {
                Ok(String::from(r#"{"nodes":[]}"#))
            } else {
                Ok(guard.a11y_json.clone())
            }
        }
        "Debugger.enable" => Ok(String::from(r#"{"debuggerId":"ferrum-vm-1"}"#)),
        "Debugger.disable" | "Debugger.pause" | "Debugger.resume" => Ok(String::from("{}")),
        "Debugger.setBreakpointByUrl" => {
            let url = extract_json_str(params_json, "url").unwrap_or_default();
            let line = extract_json_u64(params_json, "lineNumber").unwrap_or(0) as u32 + 1;
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            guard.breakpoints.push((url.clone(), line));
            let bp_id = format!("bp-{}-{}", guard.breakpoints.len(), line);
            Ok(format!(
                r#"{{"breakpointId":"{}","locations":[{{"lineNumber":{},"columnNumber":0}}]}}"#,
                json_escape(&bp_id),
                line.saturating_sub(1)
            ))
        }
        other => Err((-32601, format!("Method '{other}' is not implemented"))),
    }
}

pub struct RemoteDebugServer {
    pub port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl RemoteDebugServer {
    /// Starts the loopback-only debug server on `127.0.0.1:<port>` (`port=0` picks an ephemeral port).
    pub fn start(port: u16, handler: Box<dyn DebugHandler>) -> Result<Self, String> {
        let listener = TcpListener::bind(("127.0.0.1", port))
            .map_err(|e| format!("Failed to bind remote debugger on 127.0.0.1:{port}: {e}"))?;
        let actual_port = listener
            .local_addr()
            .map_err(|e| format!("Failed to read bound port: {e}"))?
            .port();
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("Failed to configure nonblocking listener: {e}"))?;

        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let shared_handler = Arc::new(Mutex::new(handler));

        let thread = thread::spawn(move || {
            while !stop_bg.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, addr)) => {
                        if !addr.ip().is_loopback() {
                            continue;
                        }
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                        let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(5)));
                        let mut guard = shared_handler.lock().unwrap_or_else(|e| e.into_inner());
                        let _ = handle_connection(stream, actual_port, guard.as_mut());
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(std::time::Duration::from_millis(25));
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Self {
            port: actual_port,
            stop,
            thread: Some(thread),
        })
    }

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for RemoteDebugServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Validates `Host` header to defeat DNS rebinding against loopback debug ports.
pub fn is_allowed_host(host_header: &str, port: u16) -> bool {
    let h = host_header.trim().to_ascii_lowercase();
    h == format!("127.0.0.1:{port}")
        || h == format!("localhost:{port}")
        || h == format!("[::1]:{port}")
        || h == "127.0.0.1"
        || h == "localhost"
}

fn handle_connection(
    mut stream: TcpStream,
    port: u16,
    handler: &mut dyn DebugHandler,
) -> Result<(), std::io::Error> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line)? == 0 {
        return Ok(());
    }
    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 || parts[0] != "GET" {
        write_http_json(&mut stream, "405 Method Not Allowed", r#"{"error":"GET only"}"#)?;
        return Ok(());
    }
    let path = parts[1];

    let mut host = String::new();
    let mut ws_key = None;
    let mut is_upgrade = false;
    let mut header_bytes = request_line.len();
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        header_bytes += n;
        if header_bytes > MAX_HTTP_HEADER_BYTES {
            write_http_json(&mut stream, "431 Request Header Fields Too Large", r#"{"error":"headers too large"}"#)?;
            return Ok(());
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if key == "host" {
                host = val.to_owned();
            } else if key == "sec-websocket-key" {
                ws_key = Some(val.to_owned());
            } else if key == "upgrade" && val.eq_ignore_ascii_case("websocket") {
                is_upgrade = true;
            }
        }
    }

    if !is_allowed_host(&host, port) {
        write_http_json(&mut stream, "403 Forbidden", r#"{"error":"invalid host header"}"#)?;
        return Ok(());
    }

    if is_upgrade && let Some(key) = ws_key {
        let accept = websocket_accept(&key);
        write!(
            stream,
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
        )?;
        stream.flush()?;
        serve_websocket(&mut reader, &mut stream, handler)?;
        return Ok(());
    }

    match path {
        "/json/version" => {
            let body = format!(
                r#"{{"Browser":"Ferrum/{}","Protocol-Version":"1.3","webSocketDebuggerUrl":"ws://127.0.0.1:{port}/devtools/browser"}}"#,
                crate::pages::VERSION
            );
            write_http_json(&mut stream, "200 OK", &body)?;
        }
        "/json" | "/json/list" => {
            let items: Vec<String> = handler
                .list_targets()
                .into_iter()
                .map(|t| {
                    format!(
                        r#"{{"id":"{}","type":"page","title":"{}","url":"{}","webSocketDebuggerUrl":"ws://127.0.0.1:{port}/devtools/page/{}"}}"#,
                        json_escape(&t.id),
                        json_escape(&t.title),
                        json_escape(&t.url),
                        json_escape(&t.id)
                    )
                })
                .collect();
            write_http_json(&mut stream, "200 OK", &format!("[{}]", items.join(",")))?;
        }
        _ => {
            write_http_json(&mut stream, "404 Not Found", r#"{"error":"not found"}"#)?;
        }
    }
    Ok(())
}

fn write_http_json(stream: &mut TcpStream, status: &str, body: &str) -> Result<(), std::io::Error> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()
}

fn serve_websocket(
    reader: &mut BufReader<TcpStream>,
    writer: &mut TcpStream,
    handler: &mut dyn DebugHandler,
) -> Result<(), std::io::Error> {
    loop {
        let Some((opcode, payload)) = read_ws_frame(reader)? else {
            break;
        };
        match opcode {
            0x8 => {
                // Close frame
                write_ws_frame(writer, 0x8, &[])?;
                break;
            }
            0x9 => {
                // Ping -> Pong
                write_ws_frame(writer, 0xA, &payload)?;
            }
            0x1 => {
                let text = String::from_utf8_lossy(&payload);
                let reply = process_cdp_message(&text, handler);
                write_ws_frame(writer, 0x1, reply.as_bytes())?;
            }
            _ => {}
        }
    }
    Ok(())
}

pub fn process_cdp_message(msg: &str, handler: &mut dyn DebugHandler) -> String {
    let id = extract_json_u64(msg, "id").unwrap_or(0);
    let Some(method) = extract_json_str(msg, "method") else {
        return format!(
            r#"{{"id":{id},"error":{{"code":-32600,"message":"missing method"}}}}"#
        );
    };
    let params = extract_json_object_slice(msg, "params").unwrap_or("{}");
    match handler.handle_cdp_method(&method, params) {
        Ok(result) => format!(r#"{{"id":{id},"result":{result}}}"#),
        Err((code, message)) => format!(
            r#"{{"id":{id},"error":{{"code":{code},"message":"{}"}}}}"#,
            json_escape(&message)
        ),
    }
}

fn read_ws_frame(reader: &mut BufReader<TcpStream>) -> Result<Option<(u8, Vec<u8>)>, std::io::Error> {
    let mut hdr = [0u8; 2];
    if let Err(e) = reader.read_exact(&mut hdr) {
        if matches!(
            e.kind(),
            std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
        ) {
            return Ok(None);
        }
        return Err(e);
    }
    let opcode = hdr[0] & 0x0F;
    let masked = (hdr[1] & 0x80) != 0;
    let mut len = (hdr[1] & 0x7F) as u64;
    if len == 126 {
        let mut ext = [0u8; 2];
        reader.read_exact(&mut ext)?;
        len = u16::from_be_bytes(ext) as u64;
    } else if len == 127 {
        let mut ext = [0u8; 8];
        reader.read_exact(&mut ext)?;
        len = u64::from_be_bytes(ext);
    }
    if len > MAX_WS_FRAME_BYTES as u64 {
        return Ok(None);
    }
    let mut mask = [0u8; 4];
    if masked {
        reader.read_exact(&mut mask)?;
    }
    let mut data = vec![0u8; len as usize];
    reader.read_exact(&mut data)?;
    if masked {
        for (i, b) in data.iter_mut().enumerate() {
            *b ^= mask[i & 3];
        }
    }
    Ok(Some((opcode, data)))
}

fn write_ws_frame(writer: &mut TcpStream, opcode: u8, payload: &[u8]) -> Result<(), std::io::Error> {
    let len = payload.len();
    writer.write_all(&[0x80 | (opcode & 0x0F)])?;
    if len < 126 {
        writer.write_all(&[len as u8])?;
    } else if len <= u16::MAX as usize {
        writer.write_all(&[126])?;
        writer.write_all(&(len as u16).to_be_bytes())?;
    } else {
        writer.write_all(&[127])?;
        writer.write_all(&(len as u64).to_be_bytes())?;
    }
    writer.write_all(payload)?;
    writer.flush()
}

pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn extract_json_str(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let start = json.find(&needle)?;
    let rest = json[start + needle.len()..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                other => out.push(other),
            },
            c => out.push(c),
        }
    }
    None
}

fn extract_json_u64(json: &str, key: &str) -> Option<u64> {
    let needle = format!("\"{key}\"");
    let start = json.find(&needle)?;
    let rest = json[start + needle.len()..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u64>().ok()
}

fn extract_json_object_slice<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\"");
    let start = json.find(&needle)?;
    let rest = json[start + needle.len()..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    if !rest.starts_with('{') {
        return None;
    }
    let mut depth = 0i32;
    let mut in_str = false;
    let mut esc = false;
    for (i, ch) in rest.char_indices() {
        if in_str {
            if esc {
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&rest[..=i]);
                }
            }
            _ => {}
        }
    }
    None
}
