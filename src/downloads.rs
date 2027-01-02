//! Streaming download manager with real progress tracking (bytes received,
//! total size, speed, ETA), pause/resume using HTTP `Range: bytes=N-` with
//! `If-Range` validator verification (RFC 9110 §13.1.5 / §14.2), cancel,
//! retry, Mark-of-the-Web tagging, and incognito in-memory isolation.

use ferrum_net::{sanitize_filename, HttpClient, HttpRequest, ResponsePart, Url};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadState {
    Queued,
    Downloading,
    Paused,
    Completed,
    Failed,
    Canceled,
}

impl DownloadState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Downloading => "downloading",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Canceled => "canceled",
        }
    }

    pub fn from_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "queued" => Self::Queued,
            "downloading" => Self::Downloading,
            "paused" => Self::Paused,
            "failed" => Self::Failed,
            "canceled" | "cancelled" => Self::Canceled,
            _ => Self::Completed,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DownloadTask {
    pub id: u64,
    pub filename: String,
    pub url: String,
    pub saved_rel_path: String,
    pub part_rel_path: String,
    pub received_bytes: u64,
    pub total_bytes: Option<u64>,
    pub speed_bps: u64,
    pub eta_secs: Option<u64>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub accept_ranges: bool,
    pub state: DownloadState,
    pub error: Option<String>,
    pub started_at_ms: u64,
    pub completed_at_ms: Option<u64>,
}

impl DownloadTask {
    pub fn progress_fraction(&self) -> Option<f32> {
        let total = self.total_bytes?;
        if total == 0 {
            return Some(if self.state == DownloadState::Completed { 1.0 } else { 0.0 });
        }
        Some((self.received_bytes as f32 / total as f32).clamp(0.0, 1.0))
    }

    pub fn can_pause(&self) -> bool {
        matches!(self.state, DownloadState::Downloading | DownloadState::Queued)
    }

    pub fn can_resume(&self) -> bool {
        self.state == DownloadState::Paused
    }

    pub fn can_cancel(&self) -> bool {
        matches!(
            self.state,
            DownloadState::Downloading | DownloadState::Queued | DownloadState::Paused
        )
    }

    pub fn can_retry(&self) -> bool {
        matches!(self.state, DownloadState::Failed | DownloadState::Canceled)
    }

    pub fn eta_display(&self) -> Option<String> {
        self.eta_secs.map(format_eta)
    }
}

pub fn format_eta(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m {}s", secs / 60, secs % 60)
    } else {
        format!("{}h {}m", secs / 3600, (secs % 3600) / 60)
    }
}

/// Parses `Content-Range: bytes <start>-<end>/<total|*>`, returning `(start, total)`.
pub fn parse_content_range(header: &str) -> Option<(u64, Option<u64>)> {
    let rest = header.trim().strip_prefix("bytes ")?;
    let (range_part, total_part) = rest.split_once('/')?;
    let (start_s, _end_s) = range_part.split_once('-')?;
    let start = start_s.trim().parse::<u64>().ok()?;
    let total = if total_part.trim() == "*" {
        None
    } else {
        Some(total_part.trim().parse::<u64>().ok()?)
    };
    Some((start, total))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

struct ControlFlags {
    pause: AtomicBool,
    cancel: AtomicBool,
}

#[derive(Default)]
struct ManagerInner {
    tasks: Vec<DownloadTask>,
    controls: HashMap<u64, Arc<ControlFlags>>,
}

/// Coordinates active background HTTP downloads and exposes live snapshots to UI.
#[derive(Clone, Default)]
pub struct DownloadManager {
    inner: Arc<Mutex<ManagerInner>>,
    next_id: Arc<AtomicU64>,
}

impl DownloadManager {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(ManagerInner::default())),
            next_id: Arc::new(AtomicU64::new(1)),
        }
    }

    pub fn snapshot(&self) -> Vec<DownloadTask> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .tasks
            .clone()
    }

    pub fn get(&self, id: u64) -> Option<DownloadTask> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .tasks
            .iter()
            .find(|t| t.id == id)
            .cloned()
    }

    pub fn start(
        &self,
        http: HttpClient,
        url: Url,
        raw_filename: &str,
        downloads_dir: PathBuf,
        persistent: bool,
    ) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let safe_name = sanitize_filename(raw_filename);
        let part_name = format!("{safe_name}.{id}.part");
        let saved_rel_path = if persistent {
            format!("browser_data/downloads/{safe_name}")
        } else {
            downloads_dir.join(&safe_name).to_string_lossy().into_owned()
        };
        let part_rel_path = if persistent {
            format!("browser_data/downloads/{part_name}")
        } else {
            downloads_dir.join(&part_name).to_string_lossy().into_owned()
        };
        let task = DownloadTask {
            id,
            filename: safe_name,
            url: url.to_string(),
            saved_rel_path,
            part_rel_path,
            received_bytes: 0,
            total_bytes: None,
            speed_bps: 0,
            eta_secs: None,
            etag: None,
            last_modified: None,
            accept_ranges: false,
            state: DownloadState::Queued,
            error: None,
            started_at_ms: now_ms(),
            completed_at_ms: None,
        };
        let flags = Arc::new(ControlFlags {
            pause: AtomicBool::new(false),
            cancel: AtomicBool::new(false),
        });
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.tasks.push(task);
            inner.controls.insert(id, Arc::clone(&flags));
        }
        self.spawn_worker(id, http, url, downloads_dir, persistent, false, flags);
        id
    }

    pub fn pause(&self, id: u64) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(idx) = inner.tasks.iter().position(|t| t.id == id) else {
            return false;
        };
        if !inner.tasks[idx].can_pause() {
            return false;
        }
        if let Some(flags) = inner.controls.get(&id) {
            flags.pause.store(true, Ordering::Release);
        }
        let task = &mut inner.tasks[idx];
        task.state = DownloadState::Paused;
        task.speed_bps = 0;
        task.eta_secs = None;
        true
    }

    pub fn resume(&self, id: u64, http: HttpClient, downloads_dir: PathBuf, persistent: bool) -> bool {
        let url_str = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(task) = inner.tasks.iter_mut().find(|t| t.id == id) else {
                return false;
            };
            if !task.can_resume() {
                return false;
            }
            task.state = DownloadState::Queued;
            task.error = None;
            task.url.clone()
        };
        let Ok(url) = Url::parse(&url_str) else {
            self.mark_failed(id, "Invalid download URL");
            return false;
        };
        let flags = Arc::new(ControlFlags {
            pause: AtomicBool::new(false),
            cancel: AtomicBool::new(false),
        });
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .controls
            .insert(id, Arc::clone(&flags));
        self.spawn_worker(id, http, url, downloads_dir, persistent, true, flags);
        true
    }

    pub fn cancel(&self, id: u64, downloads_dir: PathBuf) -> bool {
        let part_path = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(idx) = inner.tasks.iter().position(|t| t.id == id) else {
                return false;
            };
            if !inner.tasks[idx].can_cancel() {
                return false;
            }
            if let Some(flags) = inner.controls.get(&id) {
                flags.cancel.store(true, Ordering::Release);
            }
            let task = &mut inner.tasks[idx];
            task.state = DownloadState::Canceled;
            task.speed_bps = 0;
            task.eta_secs = None;
            format!("{}.{}.part", task.filename, task.id)
        };
        let _ = fs::remove_file(downloads_dir.join(part_path));
        true
    }

    pub fn retry(&self, id: u64, http: HttpClient, downloads_dir: PathBuf, persistent: bool) -> bool {
        let url_str = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(task) = inner.tasks.iter_mut().find(|t| t.id == id) else {
                return false;
            };
            if !task.can_retry() {
                return false;
            }
            task.received_bytes = 0;
            task.total_bytes = None;
            task.speed_bps = 0;
            task.eta_secs = None;
            task.error = None;
            task.state = DownloadState::Queued;
            task.url.clone()
        };
        let Ok(url) = Url::parse(&url_str) else {
            self.mark_failed(id, "Invalid download URL");
            return false;
        };
        let flags = Arc::new(ControlFlags {
            pause: AtomicBool::new(false),
            cancel: AtomicBool::new(false),
        });
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .controls
            .insert(id, Arc::clone(&flags));
        self.spawn_worker(id, http, url, downloads_dir, persistent, false, flags);
        true
    }

    fn mark_failed(&self, id: u64, msg: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(task) = inner.tasks.iter_mut().find(|t| t.id == id) {
            task.state = DownloadState::Failed;
            task.error = Some(msg.to_owned());
            task.speed_bps = 0;
            task.eta_secs = None;
        }
        inner.controls.remove(&id);
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_worker(
        &self,
        id: u64,
        http: HttpClient,
        url: Url,
        downloads_dir: PathBuf,
        persistent: bool,
        attempt_resume: bool,
        flags: Arc<ControlFlags>,
    ) {
        let inner = Arc::clone(&self.inner);
        std::thread::spawn(move || {
            let _ = fs::create_dir_all(&downloads_dir);
            let (filename, resume_offset, validator) = {
                let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
                let Some(task) = g.tasks.iter_mut().find(|t| t.id == id) else {
                    return;
                };
                task.state = DownloadState::Downloading;
                let part_path = downloads_dir.join(format!("{}.{}.part", task.filename, task.id));
                let offset = if attempt_resume {
                    fs::metadata(&part_path)
                        .map(|m| m.len().min(task.received_bytes))
                        .unwrap_or(0)
                } else {
                    0
                };
                let validator = task
                    .etag
                    .clone()
                    .or_else(|| task.last_modified.clone());
                (task.filename.clone(), offset, validator)
            };

            let part_path = downloads_dir.join(format!("{filename}.{id}.part"));
            let mut req = HttpRequest::get(url);
            req.bypass_cache = true;
            if attempt_resume && resume_offset > 0 {
                req.headers
                    .push((String::from("Range"), format!("bytes={resume_offset}-")));
                if let Some(val) = validator {
                    req.headers.push((String::from("If-Range"), val));
                }
            }

            let file_slot: Arc<Mutex<Option<fs::File>>> = Arc::new(Mutex::new(None));
            let inner_cb = Arc::clone(&inner);
            let flags_cb = Arc::clone(&flags);
            let file_cb = Arc::clone(&file_slot);
            let part_cb = part_path.clone();
            let last_sample = Arc::new(Mutex::new((Instant::now(), resume_offset)));
            let last_sample_cb = Arc::clone(&last_sample);
            let received_acc = Arc::new(AtomicU64::new(resume_offset));
            let received_cb = Arc::clone(&received_acc);
            let headers_seen = Arc::new(AtomicBool::new(false));
            let headers_cb = Arc::clone(&headers_seen);

            let res = http.send_streaming(
                req,
                Arc::new(move |part| {
                    if flags_cb.cancel.load(Ordering::Acquire)
                        || flags_cb.pause.load(Ordering::Acquire)
                    {
                        return false;
                    }
                    match part {
                        ResponsePart::Headers(resp) => {
                            headers_cb.store(true, Ordering::Release);
                            if resp.status == 416 {
                                let mut g = inner_cb.lock().unwrap_or_else(|e| e.into_inner());
                                if let Some(t) = g.tasks.iter_mut().find(|t| t.id == id) {
                                    t.state = DownloadState::Failed;
                                    t.error = Some(String::from("Range not satisfiable (416)"));
                                }
                                return false;
                            }
                            if resp.status >= 400 {
                                let mut g = inner_cb.lock().unwrap_or_else(|e| e.into_inner());
                                if let Some(t) = g.tasks.iter_mut().find(|t| t.id == id) {
                                    t.state = DownloadState::Failed;
                                    t.error = Some(format!("HTTP {}", resp.status));
                                }
                                return false;
                            }
                            let etag = resp.header("etag").map(str::to_owned);
                            let last_mod = resp.header("last-modified").map(str::to_owned);
                            let accept_ranges = resp
                                .header("accept-ranges")
                                .is_some_and(|v| v.eq_ignore_ascii_case("bytes"));
                            let mut start_offset = 0u64;
                            let mut total_bytes = resp
                                .header("content-length")
                                .and_then(|v| v.trim().parse::<u64>().ok());

                            let appending = if resp.status == 206 {
                                if let Some((s, total)) = resp
                                    .header("content-range")
                                    .and_then(parse_content_range)
                                    && s == resume_offset
                                {
                                    start_offset = s;
                                    total_bytes = total;
                                    true
                                } else {
                                    false
                                }
                            } else {
                                false
                            };

                            let opened = if appending {
                                OpenOptions::new()
                                    .create(true)
                                    .write(true)
                                    .open(&part_cb)
                                    .and_then(|mut f| {
                                        f.seek(SeekFrom::Start(start_offset))?;
                                        Ok(f)
                                    })
                            } else {
                                start_offset = 0;
                                OpenOptions::new()
                                    .create(true)
                                    .write(true)
                                    .truncate(true)
                                    .open(&part_cb)
                            };
                            let Ok(file) = opened else {
                                return false;
                            };
                            *file_cb.lock().unwrap_or_else(|e| e.into_inner()) = Some(file);
                            received_cb.store(start_offset, Ordering::Release);
                            *last_sample_cb.lock().unwrap_or_else(|e| e.into_inner()) =
                                (Instant::now(), start_offset);

                            let mut g = inner_cb.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(t) = g.tasks.iter_mut().find(|t| t.id == id) {
                                t.received_bytes = start_offset;
                                t.total_bytes = total_bytes;
                                t.etag = etag;
                                t.last_modified = last_mod;
                                t.accept_ranges = accept_ranges || resp.status == 206;
                            }
                            true
                        }
                        ResponsePart::Bytes(chunk) => {
                            if let Some(file) =
                                file_cb.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
                            {
                                if file.write_all(&chunk).is_err() {
                                    return false;
                                }
                            } else {
                                return false;
                            }
                            let total_now =
                                received_cb.fetch_add(chunk.len() as u64, Ordering::AcqRel)
                                    + chunk.len() as u64;
                            let mut ls = last_sample_cb.lock().unwrap_or_else(|e| e.into_inner());
                            let elapsed = ls.0.elapsed().as_secs_f64();
                            let speed_opt = if elapsed >= 0.1 {
                                let delta = total_now.saturating_sub(ls.1);
                                let bps = (delta as f64 / elapsed) as u64;
                                *ls = (Instant::now(), total_now);
                                Some(bps)
                            } else {
                                None
                            };
                            drop(ls);
                            let mut g = inner_cb.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(t) = g.tasks.iter_mut().find(|t| t.id == id) {
                                t.received_bytes = total_now;
                                if let Some(bps) = speed_opt {
                                    t.speed_bps = bps;
                                    t.eta_secs = t.total_bytes.and_then(|tot| {
                                        (bps > 0).then(|| tot.saturating_sub(total_now) / bps)
                                    });
                                }
                            }
                            true
                        }
                        ResponsePart::Uploaded(_) => true,
                    }
                }),
            );

            // Handle buffered (non-streamed) fallback responses cleanly (e.g. data: URL or cache).
            if !headers_seen.load(Ordering::Acquire)
                && !flags.cancel.load(Ordering::Acquire)
                && !flags.pause.load(Ordering::Acquire)
                && let Ok(resp) = &res
            {
                if resp.status >= 400 {
                    let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(t) = g.tasks.iter_mut().find(|t| t.id == id) {
                        t.state = DownloadState::Failed;
                        t.error = Some(format!("HTTP {}", resp.status));
                    }
                    g.controls.remove(&id);
                    return;
                }
                if let Ok(mut f) = fs::File::create(&part_path)
                    && f.write_all(&resp.body).is_ok()
                {
                    let _ = f.flush();
                    received_acc.store(resp.body.len() as u64, Ordering::Release);
                    let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(t) = g.tasks.iter_mut().find(|t| t.id == id) {
                        t.received_bytes = resp.body.len() as u64;
                        t.total_bytes = Some(resp.body.len() as u64);
                    }
                }
            }

            if let Some(mut f) = file_slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = f.flush();
            }

            if flags.cancel.load(Ordering::Acquire) {
                let _ = fs::remove_file(&part_path);
                let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(t) = g.tasks.iter_mut().find(|t| t.id == id) {
                    t.state = DownloadState::Canceled;
                    t.speed_bps = 0;
                    t.eta_secs = None;
                }
                g.controls.remove(&id);
                return;
            }
            if flags.pause.load(Ordering::Acquire) {
                let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(t) = g.tasks.iter_mut().find(|t| t.id == id) {
                    t.state = DownloadState::Paused;
                    t.speed_bps = 0;
                    t.eta_secs = None;
                }
                g.controls.remove(&id);
                return;
            }

            match res {
                Ok(_) => {
                    let final_path = unique_target_path(&downloads_dir, &filename);
                    let final_name = final_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&filename)
                        .to_owned();
                    let ok = ferrum_platform::files::mark_download(&part_path)
                        .and_then(|_| fs::rename(&part_path, &final_path))
                        .is_ok();
                    let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(t) = g.tasks.iter_mut().find(|t| t.id == id) {
                        if ok {
                            let bytes = received_acc.load(Ordering::Acquire);
                            t.filename = final_name.clone();
                            t.saved_rel_path = if persistent {
                                format!("browser_data/downloads/{final_name}")
                            } else {
                                final_path.to_string_lossy().into_owned()
                            };
                            t.received_bytes = bytes;
                            t.total_bytes = Some(bytes);
                            t.speed_bps = 0;
                            t.eta_secs = Some(0);
                            t.state = DownloadState::Completed;
                            t.completed_at_ms = Some(now_ms());
                        } else {
                            t.state = DownloadState::Failed;
                            t.error = Some(String::from("Failed to finalize downloaded file"));
                        }
                    }
                    g.controls.remove(&id);
                }
                Err(err) => {
                    let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(t) = g.tasks.iter_mut().find(|t| t.id == id)
                        && t.state != DownloadState::Failed
                    {
                        t.state = DownloadState::Failed;
                        t.error = Some(err);
                    }
                    g.controls.remove(&id);
                }
            }
        });
    }
}

fn unique_target_path(dir: &PathBuf, safe_name: &str) -> PathBuf {
    for index in 0..1000 {
        let candidate = if index == 0 {
            safe_name.to_owned()
        } else {
            format!("{index}_{safe_name}")
        };
        let path = dir.join(candidate);
        if !path.exists() {
            return path;
        }
    }
    dir.join(format!("{}_{safe_name}", now_ms()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpListener;
    use std::time::Duration;

    #[test]
    fn parse_content_range_and_eta_formatting() {
        assert_eq!(parse_content_range("bytes 100-199/500"), Some((100, Some(500))));
        assert_eq!(parse_content_range("bytes 0-9/*"), Some((0, None)));
        assert_eq!(parse_content_range("invalid"), None);
        assert_eq!(format_eta(42), "42s");
        assert_eq!(format_eta(125), "2m 5s");
        assert_eq!(format_eta(3720), "1h 2m");
    }

    #[test]
    fn download_pause_resume_verifies_if_range_and_completes() {
        let payload = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ".repeat(20);
        let payload_srv = payload.clone();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut req = [0u8; 2048];
                let n = stream.read(&mut req).unwrap_or(0);
                let text = String::from_utf8_lossy(&req[..n]).to_ascii_lowercase();
                let mut start = 0usize;
                let mut is_range = false;
                for line in text.lines() {
                    if let Some(rest) = line.strip_prefix("range: bytes=") {
                        if let Some((s, _)) = rest.split_once('-') {
                            if let Ok(v) = s.trim().parse::<usize>() {
                                start = v.min(payload_srv.len());
                                is_range = true;
                            }
                        }
                    }
                }
                if is_range && text.contains("if-range: \"v1\"") {
                    let body = &payload_srv[start..];
                    let hdr = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nETag: \"v1\"\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                        body.len(),
                        start,
                        payload_srv.len() - 1,
                        payload_srv.len()
                    );
                    let _ = stream.write_all(hdr.as_bytes());
                    let _ = stream.write_all(body);
                } else {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"v1\"\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                        payload_srv.len()
                    );
                    let _ = stream.write_all(hdr.as_bytes());
                    let _ = stream.write_all(&payload_srv);
                }
            }
        });

        let dir = std::env::temp_dir().join(format!("ferrum-dl-test-{}", now_ms()));
        fs::create_dir_all(&dir).unwrap();
        let mgr = DownloadManager::new();
        let http = HttpClient::new();
        let url = Url::parse(&format!("http://127.0.0.1:{port}/file.bin")).unwrap();

        // Seed a paused task with partial bytes + matching ETag to deterministically test 206 append.
        let part_path = dir.join("file.bin.1.part");
        let split = 100usize;
        fs::write(&part_path, &payload[..split]).unwrap();
        mgr.inner.lock().unwrap().tasks.push(DownloadTask {
            id: 1,
            filename: String::from("file.bin"),
            url: url.to_string(),
            saved_rel_path: dir.join("file.bin").to_string_lossy().into_owned(),
            part_rel_path: part_path.to_string_lossy().into_owned(),
            received_bytes: split as u64,
            total_bytes: Some(payload.len() as u64),
            speed_bps: 0,
            eta_secs: None,
            etag: Some(String::from("\"v1\"")),
            last_modified: None,
            accept_ranges: true,
            state: DownloadState::Paused,
            error: None,
            started_at_ms: now_ms(),
            completed_at_ms: None,
        });
        assert!(mgr.resume(1, http, dir.clone(), false));

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(t) = mgr.get(1)
                && t.state == DownloadState::Completed
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        let done = mgr.get(1).unwrap();
        assert_eq!(done.state, DownloadState::Completed);
        assert_eq!(done.received_bytes, payload.len() as u64);
        assert_eq!(fs::read(dir.join("file.bin")).unwrap(), payload);
        let _ = fs::remove_dir_all(dir);
        let _ = srv.join();
    }

    #[test]
    fn download_resume_truncates_and_restarts_on_200_if_range_mismatch() {
        let new_payload = b"fresh-v2-server-body-after-etag-changed-".repeat(25);
        let srv_body = new_payload.clone();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut req = [0u8; 2048];
                let _ = stream.read(&mut req);
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"v2\"\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                    srv_body.len()
                );
                let _ = stream.write_all(hdr.as_bytes());
                let _ = stream.write_all(&srv_body);
            }
        });

        let dir = std::env::temp_dir().join(format!("ferrum-dl-mismatch-{}", now_ms()));
        fs::create_dir_all(&dir).unwrap();
        let mgr = DownloadManager::new();
        let url = Url::parse(&format!("http://127.0.0.1:{port}/file.bin")).unwrap();
        let part_path = dir.join("file.bin.1.part");
        fs::write(&part_path, b"stale-v1-prefix-that-must-be-truncated").unwrap();
        mgr.inner.lock().unwrap().tasks.push(DownloadTask {
            id: 1,
            filename: String::from("file.bin"),
            url: url.to_string(),
            saved_rel_path: dir.join("file.bin").to_string_lossy().into_owned(),
            part_rel_path: part_path.to_string_lossy().into_owned(),
            received_bytes: 38,
            total_bytes: Some(500),
            speed_bps: 0,
            eta_secs: None,
            etag: Some(String::from("\"v1\"")),
            last_modified: None,
            accept_ranges: true,
            state: DownloadState::Paused,
            error: None,
            started_at_ms: now_ms(),
            completed_at_ms: None,
        });
        assert!(mgr.resume(1, HttpClient::new(), dir.clone(), false));

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(t) = mgr.get(1)
                && t.state == DownloadState::Completed
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        let done = mgr.get(1).unwrap();
        assert_eq!(done.state, DownloadState::Completed);
        assert_eq!(done.received_bytes, new_payload.len() as u64);
        assert_eq!(fs::read(dir.join("file.bin")).unwrap(), new_payload);
        let _ = fs::remove_dir_all(dir);
        let _ = srv.join();
    }
}
