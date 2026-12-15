//! Shared connection setup, request fields and response policy. Transport
//! selection must happen before sending any request bytes.
use crate::http::{MAX_RESPONSE_BODY_BYTES, decode_content};
use crate::http1::{self, Fields, Head};
use crate::{
    CspPolicy, HttpClient, HttpRequest, HttpResponse, SameSiteContext, Url, is_valid_header_name,
    is_valid_header_value,
};
use ferrum_platform::TlsStream;
use std::io::{self, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpVersion {
    Http10,
    Http11,
    Http2,
    Http3,
}

impl HttpVersion {
    pub fn name(self) -> &'static str {
        match self {
            Self::Http10 => "HTTP/1.0",
            Self::Http11 => "HTTP/1.1",
            Self::Http2 => "HTTP/2",
            Self::Http3 => "HTTP/3",
        }
    }
    pub fn alpn(self) -> &'static str {
        match self {
            Self::Http10 => "http/1.0",
            Self::Http11 => "http/1.1",
            Self::Http2 => "h2",
            Self::Http3 => "h3",
        }
    }
}

pub(crate) enum Stream {
    Plain(TcpStream),
    Secure(Box<TlsStream>),
}

impl Stream {
    pub fn connect(url: &Url, tcp: TcpStream) -> Result<Self, String> {
        if url.is_https() {
            TlsStream::connect(url.host.trim_matches(['[', ']']), tcp)
                .map(|tls| Self::Secure(Box::new(tls)))
                .map_err(|e| format!("HTTPS/TLS error for '{}': {e}", url.host))
        } else {
            Ok(Self::Plain(tcp))
        }
    }

    pub fn timeout(&self, delay: std::time::Duration) -> Result<(), String> {
        match self {
            Self::Plain(tcp) => tcp.set_read_timeout(Some(delay)),
            Self::Secure(tls) => tls.set_read_timeout(Some(delay)),
        }
        .map_err(|e| e.to_string())
    }

    pub(crate) fn summary(&self) -> Option<String> {
        match self {
            Self::Plain(_) => None,
            Self::Secure(tls) => Some(tls.connection_summary()),
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(tcp) => tcp.read(buf),
            Self::Secure(tls) => tls.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(tcp) => tcp.write(buf),
            Self::Secure(tls) => tls.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(tcp) => tcp.flush(),
            Self::Secure(tls) => tls.flush(),
        }
    }
}

impl HttpClient {
    pub(crate) fn connect_tcp(&self, url: &Url) -> Result<TcpStream, String> {
        if !matches!(url.scheme.as_str(), "http" | "https") {
            return Err("HTTP URL required".into());
        }
        if url.blocked_port() {
            return Err("SecurityError: blocked request port".into());
        }
        let host = url.host.trim_matches(['[', ']']);
        let addrs = (host, url.effective_port())
            .to_socket_addrs()
            .map_err(|e| format!("DNS resolution failed for '{host}': {e}"))?;
        let mut error = "no addresses".to_owned();
        let start = Instant::now();
        for addr in addrs.take(32) {
            let Some(remaining) = self.connect_timeout.checked_sub(start.elapsed()) else {
                break;
            };
            match TcpStream::connect_timeout(&addr, remaining) {
                Ok(tcp) => {
                    tcp.set_read_timeout(Some(self.read_timeout))
                        .map_err(|e| e.to_string())?;
                    tcp.set_write_timeout(Some(self.read_timeout))
                        .map_err(|e| e.to_string())?;
                    let _ = tcp.set_nodelay(true);
                    return Ok(tcp);
                }
                Err(err) => error = err.to_string(),
            }
        }
        Err(format!("TCP connect failed to '{host}': {error}"))
    }

    pub(crate) fn request_fields(&self, req: &HttpRequest) -> Result<Fields, String> {
        if let Some(fields) = &req.prepared {
            return Ok(fields.clone());
        }
        let has = |name: &str| {
            req.headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case(name))
        };
        let mut fields = Vec::with_capacity(req.headers.len() + 10);
        let mut push = |k: &str, v: &str| fields.push((k.to_owned(), v.to_owned()));
        push("User-Agent", &self.user_agent);
        if !has("accept") {
            let accept = if req.is_top_level_nav {
                "text/html,application/xhtml+xml,application/xml;q=0.9,image/jxl,image/avif,image/webp,image/apng,*/*;q=0.8,application/signed-exchange;v=b3;q=0.7"
            } else {
                match req.resource.as_ref().map(|r| r.kind) {
                    Some(crate::ResourceKind::Image) => {
                        "image/webp,image/png,image/jpeg,image/gif,image/svg+xml,image/*;q=0.8,*/*;q=0.5"
                    }
                    Some(crate::ResourceKind::Style) => "text/css,*/*;q=0.1",
                    _ => "*/*",
                }
            };
            push("Accept", accept);
        }
        if !has("accept-encoding") {
            push(
                "Accept-Encoding",
                if has("range") {
                    "identity"
                } else if req.url.is_https() {
                    "gzip, deflate, br"
                } else {
                    "gzip, deflate"
                },
            );
        }
        if !has("accept-language") {
            push("Accept-Language", "ru-RU,ru;q=0.9,en-US;q=0.8,en;q=0.7");
        }
        if req.is_top_level_nav && !has("upgrade-insecure-requests") {
            push("Upgrade-Insecure-Requests", "1");
        }
        if let Some(referrer) = &req.referrer
            && !has("referer")
        {
            push("Referer", &referrer.to_string());
        }
        if !matches!(req.method.as_str(), "GET" | "HEAD" | "OPTIONS")
            && !has("origin")
            && let Some(source) = &req.initiator_url
        {
            if req.referrer.is_some() && matches!(source.scheme.as_str(), "http" | "https") {
                push("Origin", &source.origin());
            } else {
                push("Origin", "null");
            }
        }
        let context = SameSiteContext {
            same_site: req
                .initiator_url
                .as_ref()
                .is_none_or(|init| init.is_same_site(&req.url)),
            is_top_level_safe_nav: req.is_top_level_nav
                && matches!(req.method.as_str(), "GET" | "HEAD" | "OPTIONS"),
        };
        if let Some(cookie) = self
            .cookies
            .for_request(req)
            .cookie_header_for_http(&req.url, context)
        {
            push("Cookie", &cookie);
        }
        push(
            "Sec-Fetch-Site",
            match &req.initiator_url {
                None => "none",
                Some(init) if init.same_origin(&req.url) => "same-origin",
                Some(init) if init.is_same_site(&req.url) => "same-site",
                Some(_) => "cross-site",
            },
        );
        let is_nav = req.is_top_level_nav;
        if !has("sec-fetch-mode") {
            push(
                "Sec-Fetch-Mode",
                if is_nav {
                    "navigate"
                } else if req.no_cors {
                    "no-cors"
                } else {
                    "cors"
                },
            );
        }
        if !has("sec-fetch-dest") {
            let dest = if is_nav {
                "document"
            } else {
                match req.resource.as_ref().map(|r| r.kind) {
                    Some(crate::ResourceKind::Image) => "image",
                    Some(crate::ResourceKind::Style) => "style",
                    Some(crate::ResourceKind::Script) => "script",
                    Some(crate::ResourceKind::Worker) => "worker",
                    Some(crate::ResourceKind::Media) => "video",
                    _ => "empty",
                }
            };
            push("Sec-Fetch-Dest", dest);
        }
        if is_nav && !has("sec-fetch-user") {
            push("Sec-Fetch-User", "?1");
        }
        let is_cross_site = req.initiator_url.as_ref().is_some_and(|init| !init.is_same_site(&req.url));
        if is_cross_site && !is_nav && !has("sec-fetch-storage-access") {
            push("Sec-Fetch-Storage-Access", "active");
        }
        if !has("device-memory") {
            push("Device-Memory", "32");
        }
        if !has("sec-ch-dpr") {
            push("Sec-CH-DPR", "1");
        }
        // Chromium sends User-Agent Client Hints alongside a Chrome UA string.
        // Sites compare them with the UA to distinguish real browsers from bots.
        if self.user_agent.contains("Chrome/")
            && let Some(version) = self
                .user_agent
                .split("Chrome/")
                .nth(1)
                .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit() && c != '.').next())
        {
            let major = version.split('.').next().unwrap_or(version);
            if !has("sec-ch-ua") {
                push(
                    "Sec-CH-UA",
                    &format!("\"Chromium\";v=\"{major}\", \"Not.A/Brand\";v=\"24\", \"Google Chrome\";v=\"{major}\""),
                );
            }
            if !has("sec-ch-ua-mobile") {
                push("Sec-CH-UA-Mobile", "?0");
            }
            if !has("sec-ch-ua-model") {
                push("Sec-CH-UA-Model", "\"\"");
            }
            if !has("sec-ch-ua-platform") {
                push("Sec-CH-UA-Platform", "\"Windows\"");
            }
            if !has("sec-ch-ua-arch") {
                push("Sec-CH-UA-Arch", "\"x86\"");
            }
            if !has("sec-ch-ua-bitness") {
                push("Sec-CH-UA-Bitness", "\"64\"");
            }
            let full_version = if major == "158" {
                crate::http::CHROME_FULL_VERSION
            } else {
                version
            };
            if !has("sec-ch-ua-full-version") {
                push("Sec-CH-UA-Full-Version", &format!("\"{full_version}\""));
            }
            if !has("sec-ch-ua-full-version-list") {
                push(
                    "Sec-CH-UA-Full-Version-List",
                    &format!("\"Chromium\";v=\"{full_version}\", \"Not.A/Brand\";v=\"24.0.0.0\", \"Google Chrome\";v=\"{full_version}\""),
                );
            }
            if !has("sec-ch-ua-form-factors") {
                push("Sec-CH-UA-Form-Factors", "\"Desktop\"");
            }
            if !has("sec-ch-ua-wow64") {
                push("Sec-CH-UA-WoW64", "?0");
            }
            if !has("sec-ch-ua-platform-version") {
                push("Sec-CH-UA-Platform-Version", "\"19.0.0\"");
            }
        }
        for (k, v) in &req.headers {
            if matches!(
                k.to_ascii_lowercase().as_str(),
                "content-length"
                    | "transfer-encoding"
                    | "connection"
                    | "keep-alive"
                    | "proxy-connection"
                    | "host"
                    | "upgrade"
                    | "te"
                    | "trailer"
                    | "user-agent"
                    | "cookie"
                    | "sec-fetch-site"
            ) {
                continue;
            }
            push(k, v);
        }
        if let Some(body) = &req.body {
            push("Content-Length", &body.len().to_string());
        } else if matches!(req.method.as_str(), "POST" | "PUT") {
            push("Content-Length", "0");
        }
        if !is_valid_header_name(&req.method)
            || !is_valid_header_value(&req.url.host_header())
            || req
                .url
                .request_target()
                .bytes()
                .any(|b| b <= 32 || b == 127)
            || fields
                .iter()
                .any(|(k, v)| !is_valid_header_name(k) || !is_valid_header_value(v))
        {
            return Err("Invalid HTTP request metadata".into());
        }
        Ok(fields)
    }

    pub(crate) fn send_h1_head(
        &self,
        mut stream: Stream,
        req: &HttpRequest,
        version: HttpVersion,
        upgrade: bool,
    ) -> Result<(Head, BufReader<Stream>), String> {
        let connection = if upgrade {
            "Connection: Upgrade\r\nUpgrade: websocket"
        } else {
            "Connection: close"
        };
        let fields = self.request_fields(req)?;
        let wire = format!(
            "{} {} {}\r\nHost: {}\r\n{connection}\r\n",
            req.method,
            req.url.request_target(),
            version.name(),
            req.url.host_header()
        );
        let mut wire = wire.into_bytes();
        for (k, v) in fields {
            wire.extend_from_slice(k.as_bytes());
            wire.extend_from_slice(b": ");
            wire.extend_from_slice(&http1::field_bytes(&v));
            wire.extend_from_slice(b"\r\n");
        }
        wire.extend_from_slice(b"\r\n");
        let error = |e| format!("HTTP write failed: {e}");
        stream.write_all(&wire).map_err(error)?;
        let data = req.body.as_deref().unwrap_or_default();
        if req.track_upload
            && req.body.is_some()
            && let Some(progress) = &req.progress
        {
            let mut at = 0;
            let mut last = Instant::now();
            for part in data.chunks(64 * 1024) {
                stream.write_all(part).map_err(error)?;
                at += part.len();
                if at < data.len() && last.elapsed() >= std::time::Duration::from_millis(50) {
                    progress.uploaded(at)?;
                    last = Instant::now();
                }
            }
            stream.flush().map_err(error)?;
            progress.uploaded(at)?;
        } else {
            stream
                .write_all(data)
                .and_then(|_| stream.flush())
                .map_err(error)?;
        }
        let mut reader = BufReader::with_capacity(16 * 1024, stream);
        let head = http1::read_head(&mut reader, upgrade)
            .map_err(|e| format!("HTTP response error: {e}"))?;
        Ok((head, reader))
    }

    pub(crate) fn send_uncached(
        &self,
        req: &HttpRequest,
        start: Instant,
    ) -> Result<HttpResponse, String> {
        if matches!(self.force_version, None | Some(HttpVersion::Http3))
            && let Some(resp) = self.http3.exchange(self, req, start)?
        {
            return Ok(resp);
        }
        let negotiate = self.force_version == Some(HttpVersion::Http2)
            || (self.force_version.is_none() && req.url.is_https());
        if negotiate && let Some(response) = self.http2.exchange(self, req, start, None)? {
            return Ok(response);
        }
        let tcp = self.connect_tcp(&req.url)?;
        let stream = if req.url.is_https() && negotiate {
            let protocols: &[&[u8]] = if self.force_version.is_some() {
                &[b"h2"]
            } else {
                &[b"h2", b"http/1.1"]
            };
            let tls =
                TlsStream::connect_alpn(req.url.host.trim_matches(['[', ']']), tcp, protocols)
                    .map_err(|e| format!("HTTPS/TLS error for '{}': {e}", req.url.host))?;
            Stream::Secure(Box::new(tls))
        } else {
            Stream::connect(&req.url, tcp)?
        };
        // Cleartext HTTP/2 is opt-in prior knowledge, never an unsolicited
        // upgrade of a normal http:// navigation.
        let h2 = match &stream {
            Stream::Secure(tls) => tls.negotiated_protocol() == b"h2",
            Stream::Plain(_) => self.force_version == Some(HttpVersion::Http2),
        };
        if h2 {
            return self
                .http2
                .exchange(self, req, start, Some(stream))?
                .ok_or_else(|| "HTTP/2 worker unavailable".into());
        }
        let summary = stream.summary();
        let version = self.force_version.unwrap_or(HttpVersion::Http11);
        if !matches!(version, HttpVersion::Http10 | HttpVersion::Http11) {
            return Err("HTTP version was not negotiated".into());
        }
        if req.stream_body {
            return Err("Fetch stream upload requires HTTP/2 or HTTP/3".into());
        }
        let (head, reader) = self.send_h1_head(stream, req, version, false)?;
        let mut raw = Vec::new();
        let body_error = |e| format!("HTTP body error: {e}");
        let mut body = http1::Body::new(reader, &head, &req.method, MAX_RESPONSE_BODY_BYTES as u64)
            .map_err(body_error)?;
        if let Some(progress) = self.begin_download(req, &head, summary.as_deref(), start)? {
            let mut chunk = [0; 16 * 1024];
            loop {
                let n = body.read(&mut chunk).map_err(body_error)?;
                if n == 0 {
                    break;
                }
                progress.bytes(&chunk[..n])?;
            }
            let decoded = progress.finish()?;
            return self.finish_response_decoded(req, head, decoded, summary, start);
        } else {
            body.read_to_end(&mut raw).map_err(body_error)?;
        }
        self.finish_response(req, head, raw, summary, start)
    }

    pub(crate) fn record_headers(&self, req: &HttpRequest, fields: &Fields, start: Instant) {
        let url = &req.url;
        let jar = self.cookies.for_request(req);
        for (k, v) in fields {
            if k.eq_ignore_ascii_case("set-cookie") {
                let _ = jar.store_response(url, v, start);
            } else if k.eq_ignore_ascii_case("strict-transport-security") {
                self.hsts.record_header(url, v);
            }
        }
    }

    pub(crate) fn finish_response(
        &self,
        req: &HttpRequest,
        head: Head,
        raw: Vec<u8>,
        tls_info: Option<String>,
        start: Instant,
    ) -> Result<HttpResponse, String> {
        let encoding = head
            .fields
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("content-encoding"))
            .map(|(_, v)| v.to_ascii_lowercase())
            .collect::<Vec<_>>()
            .join(",");
        let body = if head.bodyless(&req.method) {
            Vec::new()
        } else {
            decode_content(raw, &encoding)?
        };
        self.finish_response_decoded(req, head, body, tls_info, start)
    }

    pub(crate) fn finish_response_decoded(
        &self,
        req: &HttpRequest,
        head: Head,
        body: Vec<u8>,
        tls_info: Option<String>,
        start: Instant,
    ) -> Result<HttpResponse, String> {
        // A streaming response already recorded the header side effects.
        if !req.progress.as_ref().is_some_and(|p| p.started()) {
            if tls_info.is_some() {
                self.http3.observe(&req.url, &head.fields);
            }
            self.record_headers(req, &head.fields, start);
        }
        let csp = CspPolicy::from_headers(&head.fields);
        let nosniff = head.fields.iter().any(|(k, v)| {
            k.eq_ignore_ascii_case("x-content-type-options") && v.eq_ignore_ascii_case("nosniff")
        });
        Ok(HttpResponse {
            final_url: req.url.clone(),
            version: Some(head.version),
            status: head.status,
            reason: head.reason,
            headers: head.fields,
            body,
            duration_ms: start.elapsed().as_millis() as u64,
            from_cache: false,
            origin_tainted: false,
            tls_info,
            csp,
            nosniff,
        })
    }
}
