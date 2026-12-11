//! Scratch-built HTTP/1.1 & HTTPS client supporting redirects, chunked encoding,
//! GZIP/DEFLATE decompression, Cookies, `data:` URIs, and sandboxed local `file://` URLs.

use crate::base64;
use crate::charset;
use crate::cookie::CookieJar;
use crate::deflate;
use crate::url::{percent_decode, Url};
use ferrum_platform::TlsStream;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub method: String,
    pub url: Url,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

impl HttpRequest {
    pub fn get(url: Url) -> Self {
        Self {
            method: String::from("GET"),
            url,
            headers: Vec::new(),
            body: None,
        }
    }

    pub fn post(url: Url, content_type: &str, body: Vec<u8>) -> Self {
        Self {
            method: String::from("POST"),
            url,
            headers: vec![(String::from("Content-Type"), content_type.to_string())],
            body: Some(body),
        }
    }
}

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub final_url: Url,
    pub status: u16,
    pub reason: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub duration_ms: u64,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn content_type(&self) -> Option<&str> {
        self.header("content-type")
    }

    pub fn text(&self) -> String {
        charset::decode_text(&self.body, self.content_type())
    }
}

#[derive(Clone)]
pub struct HttpClient {
    pub cookies: CookieJar,
    pub user_agent: String,
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
    pub max_redirects: usize,
}

impl Default for HttpClient {
    fn default() -> Self {
        Self {
            cookies: CookieJar::new(),
            user_agent: String::from(
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) FerrumBrowser/0.1",
            ),
            connect_timeout: Duration::from_secs(10),
            read_timeout: Duration::from_secs(15),
            max_redirects: 10,
        }
    }
}

impl HttpClient {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn fetch_url(&self, url: &Url) -> Result<HttpResponse, String> {
        self.send(HttpRequest::get(url.clone()))
    }

    pub fn send(&self, mut req: HttpRequest) -> Result<HttpResponse, String> {
        let start = Instant::now();

        for _ in 0..=self.max_redirects {
            match req.url.scheme.as_str() {
                "data" => return decode_data_url(&req.url, start.elapsed().as_millis() as u64),
                "file" => return load_sandboxed_file(&req.url, start.elapsed().as_millis() as u64),
                "http" | "https" => {}
                other => return Err(format!("Unsupported network scheme: {other}")),
            }

            let resp = self.send_single(&req, start)?;
            if matches!(resp.status, 301 | 302 | 303 | 307 | 308) {
                if let Some(loc) = resp.header("location") {
                    let next_url = req.url.join(loc)?;
                    if resp.status == 303 || ((resp.status == 301 || resp.status == 302) && req.method == "POST") {
                        req.method = String::from("GET");
                        req.body = None;
                        req.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-type"));
                    }
                    req.url = next_url;
                    continue;
                }
            }
            return Ok(resp);
        }

        Err(String::from("Too many HTTP redirects"))
    }

    fn send_single(&self, req: &HttpRequest, start: Instant) -> Result<HttpResponse, String> {
        let port = req.url.effective_port();
        let addr_str = format!("{}:{port}", req.url.host);
        let addrs: Vec<_> = addr_str
            .to_socket_addrs()
            .map_err(|e| format!("DNS resolution failed for '{}': {e}", req.url.host))?
            .collect();

        if addrs.is_empty() {
            return Err(format!("No IP addresses found for '{}'", req.url.host));
        }

        let mut last_err = None;
        let mut tcp_opt = None;
        for addr in addrs {
            match TcpStream::connect_timeout(&addr, self.connect_timeout) {
                Ok(s) => {
                    let _ = s.set_read_timeout(Some(self.read_timeout));
                    let _ = s.set_write_timeout(Some(self.read_timeout));
                    tcp_opt = Some(s);
                    break;
                }
                Err(e) => last_err = Some(e),
            }
        }
        let tcp = tcp_opt.ok_or_else(|| {
            format!(
                "TCP connect failed to '{}': {}",
                req.url.host,
                last_err
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| String::from("timeout"))
            )
        })?;

        let raw_req = self.build_request_bytes(req);

        if req.url.is_https() {
            let mut tls = TlsStream::connect(&req.url.host, tcp)
                .map_err(|e| format!("HTTPS/TLS error for '{}': {e}", req.url.host))?;
            tls.write_all(&raw_req)
                .and_then(|_| tls.flush())
                .map_err(|e| format!("HTTPS write failed: {e}"))?;
            self.read_http_response(tls, &req.url, start)
        } else {
            let mut stream = tcp;
            stream
                .write_all(&raw_req)
                .and_then(|_| stream.flush())
                .map_err(|e| format!("HTTP write failed: {e}"))?;
            self.read_http_response(stream, &req.url, start)
        }
    }

    fn build_request_bytes(&self, req: &HttpRequest) -> Vec<u8> {
        let mut out = String::with_capacity(512);
        out.push_str(&format!(
            "{} {} HTTP/1.1\r\n",
            req.method,
            req.url.request_target()
        ));
        out.push_str(&format!("Host: {}\r\n", req.url.host_header()));
        out.push_str(&format!("User-Agent: {}\r\n", self.user_agent));
        out.push_str("Accept: text/html,application/xhtml+xml,application/xml;q=0.9,image/*,*/*;q=0.8\r\n");
        out.push_str("Accept-Encoding: gzip, deflate\r\n");
        out.push_str("Accept-Language: ru-RU,ru;q=0.9,en-US;q=0.8,en;q=0.7\r\n");
        out.push_str("Connection: close\r\n");

        if let Some(cookie) = self.cookies.cookie_header_for(&req.url) {
            out.push_str(&format!("Cookie: {cookie}\r\n"));
        }

        for (k, v) in &req.headers {
            out.push_str(&format!("{k}: {v}\r\n"));
        }

        if let Some(body) = &req.body {
            out.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        out.push_str("\r\n");

        let mut bytes = out.into_bytes();
        if let Some(body) = &req.body {
            bytes.extend_from_slice(body);
        }
        bytes
    }

    fn read_http_response<R: Read>(
        &self,
        stream: R,
        url: &Url,
        start: Instant,
    ) -> Result<HttpResponse, String> {
        let mut reader = BufReader::with_capacity(16 * 1024, stream);
        let mut status_line = String::new();
        reader
            .read_line(&mut status_line)
            .map_err(|e| format!("Failed reading HTTP status line: {e}"))?;

        let status_trimmed = status_line.trim();
        let mut parts = status_trimmed.splitn(3, ' ');
        let _http_ver = parts
            .next()
            .ok_or_else(|| String::from("Empty HTTP response"))?;
        let status: u16 = parts
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| format!("Invalid HTTP status line: {status_trimmed}"))?;
        let reason = parts.next().unwrap_or("").to_string();

        let mut headers = Vec::new();
        let mut is_chunked = false;
        let mut content_length: Option<usize> = None;
        let mut content_encoding = String::new();

        loop {
            let mut line = String::new();
            let n = reader
                .read_line(&mut line)
                .map_err(|e| format!("Failed reading HTTP headers: {e}"))?;
            if n == 0 || line == "\r\n" || line == "\n" {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                let key = k.trim().to_string();
                let val = v.trim().to_string();
                if key.eq_ignore_ascii_case("transfer-encoding")
                    && val.to_ascii_lowercase().contains("chunked")
                {
                    is_chunked = true;
                } else if key.eq_ignore_ascii_case("content-length") {
                    content_length = val.parse::<usize>().ok();
                } else if key.eq_ignore_ascii_case("content-encoding") {
                    content_encoding = val.to_ascii_lowercase();
                } else if key.eq_ignore_ascii_case("set-cookie") {
                    self.cookies.store_from_header(url, &val);
                }
                headers.push((key, val));
            }
        }

        let raw_body = if status == 204 || status == 304 {
            Vec::new()
        } else if is_chunked {
            read_chunked_body(&mut reader).map_err(|e| format!("Chunked decode error: {e}"))?
        } else if let Some(len) = content_length {
            let capped = len.min(64 * 1024 * 1024);
            let mut buf = vec![0u8; capped];
            read_exact_or_eof(&mut reader, &mut buf)
                .map_err(|e| format!("Body read error: {e}"))?;
            buf
        } else {
            let mut buf = Vec::new();
            let _ = reader.read_to_end(&mut buf);
            buf
        };

        let body = if content_encoding.contains("gzip") {
            deflate::decompress_gzip(&raw_body).unwrap_or(raw_body)
        } else if content_encoding.contains("deflate") {
            deflate::decompress_http_deflate(&raw_body).unwrap_or(raw_body)
        } else {
            raw_body
        };

        Ok(HttpResponse {
            final_url: url.clone(),
            status,
            reason,
            headers,
            body,
            duration_ms: start.elapsed().as_millis() as u64,
        })
    }
}

fn read_exact_or_eof<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<()> {
    let mut read_total = 0;
    while read_total < buf.len() {
        match reader.read(&mut buf[read_total..]) {
            Ok(0) => break,
            Ok(n) => read_total += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn read_chunked_body<R: BufRead>(reader: &mut R) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let mut size_line = String::new();
        let n = reader.read_line(&mut size_line)?;
        if n == 0 {
            break;
        }
        let clean = size_line
            .trim()
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        if clean.is_empty() {
            continue;
        }
        let chunk_size = usize::from_str_radix(clean, 16)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Invalid hex chunk size"))?;
        if chunk_size == 0 {
            let mut trailer = String::new();
            let _ = reader.read_line(&mut trailer);
            break;
        }
        let old_len = out.len();
        out.resize(old_len + chunk_size, 0);
        reader.read_exact(&mut out[old_len..])?;
        let mut crlf = [0u8; 2];
        let _ = reader.read_exact(&mut crlf);
    }
    Ok(out)
}

fn decode_data_url(url: &Url, duration_ms: u64) -> Result<HttpResponse, String> {
    let payload = url.opaque.as_deref().unwrap_or("");
    let (meta, data) = payload
        .split_once(',')
        .ok_or_else(|| String::from("Invalid data: URL (missing comma)"))?;
    let is_base64 = meta.to_ascii_lowercase().ends_with(";base64");
    let mime = if is_base64 {
        &meta[..meta.len() - 7]
    } else {
        meta
    };
    let content_type = if mime.is_empty() {
        String::from("text/plain;charset=US-ASCII")
    } else {
        mime.to_string()
    };

    let body = if is_base64 {
        let pct_decoded = String::from_utf8_lossy(&percent_decode(data)).into_owned();
        base64::decode(&pct_decoded)?
    } else {
        percent_decode(data)
    };

    Ok(HttpResponse {
        final_url: url.clone(),
        status: 200,
        reason: String::from("OK"),
        headers: vec![(String::from("Content-Type"), content_type)],
        body,
        duration_ms,
    })
}

/// Loads local `file://` URLs strictly confined within the current working directory.
fn load_sandboxed_file(url: &Url, duration_ms: u64) -> Result<HttpResponse, String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let rel_str = url.path.trim_start_matches('/');
    let rel_path = Path::new(rel_str);

    let mut clean = PathBuf::from(&cwd);
    for comp in rel_path.components() {
        match comp {
            Component::Normal(p) => clean.push(p),
            Component::CurDir => {}
            Component::ParentDir | Component::Prefix(_) | Component::RootDir => {
                return Err(String::from(
                    "Access outside project folder is blocked by sandbox policy",
                ));
            }
        }
    }

    let body = std::fs::read(&clean)
        .map_err(|e| format!("Failed reading local project file '{}': {e}", clean.display()))?;
    let ext = clean
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mime = match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "wasm" => "application/wasm",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        _ => "text/plain; charset=utf-8",
    };

    Ok(HttpResponse {
        final_url: url.clone(),
        status: 200,
        reason: String::from("OK"),
        headers: vec![(String::from("Content-Type"), mime.to_string())],
        body,
        duration_ms,
    })
}
