//! Production HTTP/1.1 & HTTPS Client with:
//! - RFC 9111 HTTP Cache (fresh hits + conditional `304 Not Modified` revalidation)
//! - RFC 6265bis Cookies (`SameSite`, `HttpOnly`, `Secure`, eTLD+1)
//! - HSTS automatic HTTPS upgrade & Content-Security-Policy (`CSP`) extraction
//! - Hardened redirects (blocks `http/https -> file://` escalation, strips `Authorization` cross-origin)
//! - Bounded response/header/chunked limits & CRLF injection prevention

use crate::base64;
use crate::cache::{CacheLookup, HttpCache};
use crate::charset;
use crate::cookie::{CookieJar, SameSiteContext};
use crate::deflate;
use crate::security::{
    is_valid_header_name, is_valid_header_value, CspPolicy, HstsStore,
};
use crate::url::{percent_decode, Url};
use ferrum_platform::TlsStream;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

const MAX_RESPONSE_BODY_BYTES: usize = 64 * 1024 * 1024;
const MAX_HEADER_COUNT: usize = 256;
const MAX_HEADER_LINE_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub method: String,
    pub url: Url,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    /// Initiating page URL (used for `SameSite` cookie enforcement and `Referer` / `Origin`).
    pub initiator_url: Option<Url>,
    /// True for top-level document navigations (`GET` allows `SameSite=Lax`).
    pub is_top_level_nav: bool,
    /// When true, skips returning fresh cache hits (e.g. `Ctrl+Shift+R`).
    pub bypass_cache: bool,
}

impl HttpRequest {
    pub fn get(url: Url) -> Self {
        Self {
            method: String::from("GET"),
            url,
            headers: Vec::new(),
            body: None,
            initiator_url: None,
            is_top_level_nav: true,
            bypass_cache: false,
        }
    }

    pub fn subresource_get(url: Url, initiator: &Url) -> Self {
        Self {
            method: String::from("GET"),
            url,
            headers: Vec::new(),
            body: None,
            initiator_url: Some(initiator.clone()),
            is_top_level_nav: false,
            bypass_cache: false,
        }
    }

    pub fn post(url: Url, content_type: &str, body: Vec<u8>) -> Self {
        Self {
            method: String::from("POST"),
            url,
            headers: vec![(String::from("Content-Type"), content_type.to_string())],
            body: Some(body),
            initiator_url: None,
            is_top_level_nav: true,
            bypass_cache: true,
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
    pub from_cache: bool,
    pub tls_info: Option<String>,
    pub csp: Option<CspPolicy>,
    pub nosniff: bool,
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
    pub cache: HttpCache,
    pub hsts: HstsStore,
    pub user_agent: String,
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
    pub max_redirects: usize,
}

impl Default for HttpClient {
    fn default() -> Self {
        Self {
            cookies: CookieJar::new(),
            cache: HttpCache::new(),
            hsts: HstsStore::new(),
            user_agent: String::from(
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Ferrum/1.0",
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

    /// Creates a production persistent `HttpClient` storing cookies, cache, and HSTS inside `data_dir`.
    pub fn with_persistent_profile(data_dir: &Path) -> Self {
        Self {
            cookies: CookieJar::load_persistent(data_dir.join("cookies.tsv")),
            cache: HttpCache::new_persistent(data_dir.join("cache")),
            hsts: HstsStore::load_persistent(data_dir.join("hsts.tsv")),
            ..Self::default()
        }
    }

    pub fn fetch_url(&self, url: &Url) -> Result<HttpResponse, String> {
        self.send(HttpRequest::get(url.clone()))
    }

    pub fn send(&self, mut req: HttpRequest) -> Result<HttpResponse, String> {
        let start = Instant::now();

        // Validate custom request headers against CRLF injection
        for (k, v) in &req.headers {
            if !is_valid_header_name(k) || !is_valid_header_value(v) {
                return Err(format!("Blocked invalid/CRLF HTTP request header '{k}'"));
            }
        }

        for _ in 0..=self.max_redirects {
            // Automatic HSTS upgrade (`http://` -> `https://`)
            if req.url.scheme == "http" && self.hsts.should_upgrade_to_https(&req.url.host) {
                req.url.scheme = String::from("https");
                if req.url.port == Some(80) {
                    req.url.port = None;
                }
            }

            match req.url.scheme.as_str() {
                "data" => return decode_data_url(&req.url, start.elapsed().as_millis() as u64),
                "file" => return load_sandboxed_file(&req.url, start.elapsed().as_millis() as u64),
                "http" | "https" => {}
                other => return Err(format!("Unsupported network scheme: {other}")),
            }

            let is_cacheable_method = req.method == "GET";
            let cache_key = req.url.to_string();
            let mut stale_candidate = None;

            if is_cacheable_method && !req.bypass_cache {
                match self.cache.lookup(&cache_key) {
                    CacheLookup::Fresh(resp) => return Ok(resp),
                    CacheLookup::Stale {
                        entry,
                        if_none_match,
                        if_modified_since,
                    } => {
                        if let Some(etag) = if_none_match
                            && is_valid_header_value(&etag)
                        {
                            req.headers
                                .retain(|(k, _)| !k.eq_ignore_ascii_case("if-none-match"));
                            req.headers.push((String::from("If-None-Match"), etag));
                        }
                        if let Some(lm) = if_modified_since
                            && is_valid_header_value(&lm)
                        {
                            req.headers
                                .retain(|(k, _)| !k.eq_ignore_ascii_case("if-modified-since"));
                            req.headers.push((String::from("If-Modified-Since"), lm));
                        }
                        stale_candidate = Some(entry);
                    }
                    CacheLookup::Miss => {}
                }
            }

            let resp = self.send_single(&req, start)?;

            // Handle `304 Not Modified` conditional revalidation hit!
            if resp.status == 304
                && let Some(stale) = stale_candidate
            {
                return Ok(self.cache.revalidate_304(&cache_key, stale, &resp));
            }

            // Handle HTTP Redirects (`301`, `302`, `303`, `307`, `308`) with strict security checks
            if matches!(resp.status, 301 | 302 | 303 | 307 | 308) {
                if let Some(loc) = resp.header("location") {
                    let next_url = req.url.join(loc)?;

                    // CRITICAL SECURITY: Network origins MUST NOT redirect to local/privileged schemes!
                    if !matches!(next_url.scheme.as_str(), "http" | "https") {
                        return Err(format!(
                            "SecurityError: Blocked redirect from {} to forbidden scheme '{}'",
                            req.url.scheme, next_url.scheme
                        ));
                    }

                    // Strip sensitive credentials if crossing origins
                    if !req.url.same_origin(&next_url) {
                        req.headers.retain(|(k, _)| {
                            !k.eq_ignore_ascii_case("authorization")
                                && !k.eq_ignore_ascii_case("cookie")
                        });
                    }
                    // Strip conditional validation headers on redirect
                    req.headers.retain(|(k, _)| {
                        !k.eq_ignore_ascii_case("if-none-match")
                            && !k.eq_ignore_ascii_case("if-modified-since")
                    });

                    if resp.status == 303
                        || ((resp.status == 301 || resp.status == 302) && req.method == "POST")
                    {
                        req.method = String::from("GET");
                        req.body = None;
                        req.headers
                            .retain(|(k, _)| !k.eq_ignore_ascii_case("content-type"));
                    }
                    req.url = next_url;
                    continue;
                }
            }

            if is_cacheable_method && resp.status == 200 {
                self.cache.store(&cache_key, &resp);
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
            let tls_summary = tls.connection_summary();
            tls.write_all(&raw_req)
                .and_then(|_| tls.flush())
                .map_err(|e| format!("HTTPS write failed: {e}"))?;
            self.read_http_response(tls, &req.url, Some(tls_summary), start)
        } else {
            let mut stream = tcp;
            stream
                .write_all(&raw_req)
                .and_then(|_| stream.flush())
                .map_err(|e| format!("HTTP write failed: {e}"))?;
            self.read_http_response(stream, &req.url, None, start)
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

        // Compute SameSite cookie context
        let same_site = match &req.initiator_url {
            Some(init) => init.is_same_site(&req.url),
            None => true,
        };
        let is_safe = matches!(req.method.as_str(), "GET" | "HEAD" | "OPTIONS");
        let ss_ctx = SameSiteContext {
            same_site,
            is_top_level_safe_nav: req.is_top_level_nav && is_safe,
        };

        if let Some(cookie) = self.cookies.cookie_header_for_http(&req.url, ss_ctx) {
            out.push_str(&format!("Cookie: {cookie}\r\n"));
        }

        // Send `Sec-Fetch-Site` modern security metadata header
        let fetch_site = match &req.initiator_url {
            None => "none",
            Some(init) if init.same_origin(&req.url) => "same-origin",
            Some(init) if init.is_same_site(&req.url) => "same-site",
            Some(_) => "cross-site",
        };
        out.push_str(&format!("Sec-Fetch-Site: {fetch_site}\r\n"));

        for (k, v) in &req.headers {
            if is_valid_header_name(k) && is_valid_header_value(v) {
                out.push_str(&format!("{k}: {v}\r\n"));
            }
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
        tls_info: Option<String>,
        start: Instant,
    ) -> Result<HttpResponse, String> {
        let mut reader = BufReader::with_capacity(16 * 1024, stream);
        let status_line = read_bounded_line(&mut reader, MAX_HEADER_LINE_BYTES)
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
        let mut csp = None;
        let mut nosniff = false;

        loop {
            if headers.len() >= MAX_HEADER_COUNT {
                return Err(String::from("HTTP response exceeded maximum header count"));
            }
            let line = read_bounded_line(&mut reader, MAX_HEADER_LINE_BYTES)
                .map_err(|e| format!("Failed reading HTTP headers: {e}"))?;
            if line.is_empty() || line == "\r\n" || line == "\n" {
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
                    let parsed = val
                        .parse::<usize>()
                        .map_err(|_| format!("Invalid Content-Length header: '{val}'"))?;
                    if let Some(prev) = content_length
                        && prev != parsed
                    {
                        return Err(String::from(
                            "Blocked conflicting duplicate Content-Length headers",
                        ));
                    }
                    content_length = Some(parsed);
                } else if key.eq_ignore_ascii_case("content-encoding") {
                    content_encoding = val.to_ascii_lowercase();
                } else if key.eq_ignore_ascii_case("set-cookie") {
                    let _ = self.cookies.store_from_header(url, &val);
                } else if key.eq_ignore_ascii_case("strict-transport-security") {
                    self.hsts.record_header(url, &val);
                } else if key.eq_ignore_ascii_case("content-security-policy") && csp.is_none() {
                    csp = Some(CspPolicy::parse(&val));
                } else if key.eq_ignore_ascii_case("x-content-type-options")
                    && val.eq_ignore_ascii_case("nosniff")
                {
                    nosniff = true;
                }
                headers.push((key, val));
            }
        }

        let raw_body = if status == 204 || status == 304 {
            Vec::new()
        } else if is_chunked {
            read_chunked_body(&mut reader, MAX_RESPONSE_BODY_BYTES)
                .map_err(|e| format!("Chunked decode error: {e}"))?
        } else if let Some(len) = content_length {
            if len > MAX_RESPONSE_BODY_BYTES {
                return Err(format!(
                    "HTTP response Content-Length {len} exceeds 64 MiB safety cap"
                ));
            }
            // Read incrementally without pre-allocating `len` bytes upfront (blocks fake-CL OOM DoS)
            let mut limited = reader.take(len as u64);
            read_to_end_bounded(&mut limited, len)
                .map_err(|e| format!("Body read error: {e}"))?
        } else {
            read_to_end_bounded(&mut reader, MAX_RESPONSE_BODY_BYTES)
                .map_err(|e| format!("Body stream error: {e}"))?
        };

        let body = if raw_body.is_empty() {
            raw_body
        } else if content_encoding.contains("gzip") {
            deflate::decompress_gzip(&raw_body)
                .map_err(|e| format!("GZIP decompression blocked/failed: {e}"))?
        } else if content_encoding.contains("deflate") {
            deflate::decompress_http_deflate(&raw_body)
                .map_err(|e| format!("DEFLATE decompression blocked/failed: {e}"))?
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
            from_cache: false,
            tls_info,
            csp,
            nosniff,
        })
    }
}

fn read_bounded_line<R: BufRead>(reader: &mut R, max_len: usize) -> io::Result<String> {
    let mut buf = Vec::new();
    let mut total = 0usize;
    loop {
        let avail = reader.fill_buf()?;
        if avail.is_empty() {
            break;
        }
        if let Some(nl) = avail.iter().position(|&b| b == b'\n') {
            let take = nl + 1;
            if total + take > max_len {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "HTTP header line exceeds safety limit",
                ));
            }
            buf.extend_from_slice(&avail[..take]);
            reader.consume(take);
            break;
        } else {
            let take = avail.len();
            if total + take > max_len {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "HTTP header line exceeds safety limit",
                ));
            }
            buf.extend_from_slice(avail);
            total += take;
            reader.consume(take);
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn read_to_end_bounded<R: Read>(reader: &mut R, max_bytes: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if out.len().saturating_add(n) > max_bytes {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "HTTP response stream exceeded 64 MiB cap",
                    ));
                }
                out.extend_from_slice(&chunk[..n]);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

fn read_chunked_body<R: BufRead>(reader: &mut R, max_bytes: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let size_line = read_bounded_line(reader, 1024)?;
        if size_line.is_empty() {
            break;
        }
        let clean = size_line.trim().split(';').next().unwrap_or("").trim();
        if clean.is_empty() {
            continue;
        }
        let chunk_size = usize::from_str_radix(clean, 16)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Invalid hex chunk size"))?;
        if chunk_size == 0 {
            let _ = read_bounded_line(reader, 1024);
            break;
        }
        if out.len().saturating_add(chunk_size) > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Chunked HTTP body exceeded 64 MiB safety cap",
            ));
        }
        // Read chunk incrementally in 16 KiB slices to avoid upfront huge-chunk allocation DoS
        let mut remaining = chunk_size;
        let mut tmp = [0u8; 16 * 1024];
        while remaining > 0 {
            let want = remaining.min(tmp.len());
            reader.read_exact(&mut tmp[..want])?;
            out.extend_from_slice(&tmp[..want]);
            remaining -= want;
        }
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
        from_cache: false,
        tls_info: None,
        csp: None,
        nosniff: false,
    })
}

/// Loads local `file://` URLs strictly confined within the current working directory.
fn load_sandboxed_file(url: &Url, duration_ms: u64) -> Result<HttpResponse, String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let canon_cwd = std::fs::canonicalize(&cwd).map_err(|e| e.to_string())?;

    let decoded_bytes = percent_decode(&url.path);
    if decoded_bytes.contains(&0) {
        return Err(String::from(
            "Access blocked: NUL byte in file:// path",
        ));
    }
    let decoded = String::from_utf8_lossy(&decoded_bytes);
    let rel_str = decoded.trim_start_matches(['/', '\\']);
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

    let canon_target = std::fs::canonicalize(&clean)
        .map_err(|e| format!("Failed reading local project file '{}': {e}", clean.display()))?;
    if !canon_target.starts_with(&canon_cwd) {
        return Err(String::from(
            "Access outside project folder is blocked by sandbox policy",
        ));
    }

    let meta = std::fs::metadata(&canon_target)
        .map_err(|e| format!("Failed reading local project file '{}': {e}", clean.display()))?;
    if meta.len() as usize > MAX_RESPONSE_BODY_BYTES {
        return Err(String::from("Local file exceeds 64 MiB safety cap"));
    }

    let body = std::fs::read(&canon_target)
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
        from_cache: false,
        tls_info: None,
        csp: None,
        nosniff: false,
    })
}
