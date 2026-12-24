//! Shared connection setup, request fields and response policy. Transport
//! selection must happen before sending any request bytes.
use crate::http::{MAX_RESPONSE_BODY_BYTES, decode_content};
use crate::http1::{self, Fields, Head};
use crate::{
    CspPolicy, HttpClient, HttpRequest, HttpResponse, SameSiteContext, Url, is_valid_header_name,
    is_valid_header_value,
};
use ferrum_platform::TlsStream;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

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

#[test]
fn stream_body_has_no_known_content_length_even_if_staged() {
    let client = HttpClient::new();
    let page = Url::parse("https://sender.example/").unwrap();
    let mut req = HttpRequest::post(page, "application/octet-stream", vec![0, 255, 128]);
    for (streamed, expected) in [(false, Some("3")), (true, None)] {
        req.stream_body = streamed;
        let fields = client.request_fields(&req).unwrap();
        let length = fields
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-length"));
        assert_eq!(length.map(|(_, v)| v.as_str()), expected);
    }
}

#[test]
fn accept_language_defaults_propagates_overrides_and_validates() {
    let client = HttpClient::new();
    let cloned = client.clone();
    let isolated = HttpClient::new();
    let url = Url::parse("https://locale.example/").unwrap();
    let header_of = |c: &HttpClient, req: &HttpRequest| {
        c.request_fields(req)
            .unwrap()
            .into_iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("accept-language"))
            .map(|(_, v)| v)
    };

    // Default value is English.
    let req = HttpRequest::get(url.clone());
    assert_eq!(client.accept_language(), crate::http::DEFAULT_ACCEPT_LANGUAGE);
    assert_eq!(
        header_of(&client, &req).as_deref(),
        Some(crate::http::DEFAULT_ACCEPT_LANGUAGE)
    );

    // Live update propagates to cloned HttpClient handles but not separate clients.
    assert!(client.set_accept_language("ro-MD,ro;q=0.9,en-US;q=0.8,en;q=0.7"));
    assert_eq!(
        cloned.accept_language(),
        "ro-MD,ro;q=0.9,en-US;q=0.8,en;q=0.7"
    );
    assert_eq!(
        header_of(&cloned, &req).as_deref(),
        Some("ro-MD,ro;q=0.9,en-US;q=0.8,en;q=0.7")
    );
    assert_eq!(
        isolated.accept_language(),
        crate::http::DEFAULT_ACCEPT_LANGUAGE
    );

    // Explicit per-request Accept-Language header takes precedence.
    let mut explicit = HttpRequest::get(url);
    explicit
        .headers
        .push(("Accept-Language".into(), "ja-JP,ja;q=0.9".into()));
    assert_eq!(
        header_of(&cloned, &explicit).as_deref(),
        Some("ja-JP,ja;q=0.9")
    );

    // Invalid inputs are rejected without mutating the active value.
    for bad in [
        "",
        "   ",
        "en-US\r\nX-Injected: 1",
        "en-US\r\n",
        "en-US\nX-Injected: 1",
        "en-US\0",
        "en-US\x07",
        "en-US\tfr",
        "ru-RU,кириллица",
    ] {
        assert!(!client.set_accept_language(bad), "should reject {bad:?}");
        assert_eq!(
            client.accept_language(),
            "ro-MD,ro;q=0.9,en-US;q=0.8,en;q=0.7"
        );
    }
}

impl Stream {
    pub fn connect_partitioned(url: &Url, tcp: TcpStream, partition: &str) -> Result<Self, String> {
        if url.is_https() {
            TlsStream::connect_partitioned(url.host.trim_matches(['[', ']']), tcp, partition)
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

    pub(crate) fn tcp_ref(&self) -> &TcpStream {
        match self {
            Self::Plain(tcp) => tcp,
            Self::Secure(tls) => tls.tcp_ref(),
        }
    }

    pub(crate) fn has_buffered_data(&self) -> bool {
        match self {
            Self::Plain(_) => false,
            Self::Secure(tls) => tls.has_buffered_data(),
        }
    }

    pub(crate) fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        match self {
            Self::Plain(tcp) => tcp.set_nonblocking(nonblocking),
            Self::Secure(tls) => tls.set_nonblocking(nonblocking),
        }
    }

    pub(crate) fn summary(&self) -> Option<String> {
        match self {
            Self::Plain(_) => None,
            Self::Secure(tls) => Some(tls.connection_summary()),
        }
    }

    pub(crate) fn is_idle(&mut self) -> io::Result<bool> {
        match self {
            Self::Plain(tcp) => ferrum_platform::tcp_idle(tcp),
            Self::Secure(tls) => tls.is_idle(),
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

/// Check cancellation below HTTP framing. Retrying read_head or Body::read
/// after an idle interval would discard partial lines, CRLFs or trailers.
struct ResponseReader<'a> {
    stream: Stream,
    client: &'a HttpClient,
    request: &'a HttpRequest,
    poll: bool,
}

impl<'a> ResponseReader<'a> {
    fn new(
        stream: Stream,
        client: &'a HttpClient,
        request: &'a HttpRequest,
    ) -> Result<Self, String> {
        let interval = crate::resolver::RESPONSE_CANCEL_CHECK;
        let poll = client.request_lifetime(request).is_some() && interval < client.read_timeout;
        if poll {
            stream.timeout(interval)?;
        }
        Ok(Self {
            stream,
            client,
            request,
            poll,
        })
    }

    fn reusable(self) -> Option<Stream> {
        if self.poll {
            self.stream.timeout(self.client.read_timeout).ok()?;
        }
        Some(self.stream)
    }
}

impl Read for ResponseReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.poll {
            return self.stream.read(buf);
        }
        let start = Instant::now();
        loop {
            if self.client.request_cancelled(self.request) {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "Request cancelled",
                ));
            }
            match self.stream.read(buf) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) && start.elapsed() < self.client.read_timeout =>
                {
                    continue;
                }
                result => return result,
            }
        }
    }
}

/// Interleaves resolved addresses across IPv6/IPv4 address families per RFC 8305 §4
/// while preserving relative DNS order within each family.
pub(crate) fn interleave_happy_eyeballs(addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    if addrs.len() <= 1 {
        return addrs;
    }
    let first_v6 = addrs[0].is_ipv6();
    let mut primary = Vec::with_capacity(addrs.len());
    let mut alternate = Vec::new();
    for addr in addrs {
        if addr.is_ipv6() == first_v6 {
            primary.push(addr);
        } else {
            alternate.push(addr);
        }
    }
    if alternate.is_empty() {
        return primary;
    }
    let mut out = Vec::with_capacity(primary.len() + alternate.len());
    let mut p_it = primary.into_iter();
    let mut a_it = alternate.into_iter();
    loop {
        match (p_it.next(), a_it.next()) {
            (Some(p), Some(a)) => {
                out.push(p);
                out.push(a);
            }
            (Some(p), None) => {
                out.push(p);
                out.extend(p_it);
                break;
            }
            (None, Some(a)) => {
                out.push(a);
                out.extend(a_it);
                break;
            }
            (None, None) => break,
        }
    }
    out
}

fn is_tls_handshake_reset(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::UnexpectedEof
    )
}

fn deprioritize_addr(addrs: &mut [SocketAddr], avoid: SocketAddr) {
    if addrs.len() > 1
        && let Some(pos) = addrs.iter().position(|&a| a == avoid)
    {
        addrs[pos..].rotate_left(1);
    }
}

impl HttpClient {
    /// No transport state is shared across origins or top-level sites,
    /// even when the two hostnames resolve to the same IP address.
    pub(crate) fn connection_key(&self, req: &HttpRequest) -> String {
        let site = self.cookies.for_request(req).partition_key(&req.url);
        format!("{}\0{site}", req.url.origin())
    }

    pub(crate) fn connect_tcp(&self, url: &Url, cancelled: impl Fn() -> bool) -> Result<TcpStream, String> {
        let partition = format!("{}\0{}", url.origin(), self.cookies.partition_key(url));
        self.connect_tcp_observed(url, &partition, &Default::default(), cancelled)
    }

    fn connect_tcp_observed(
        &self,
        url: &Url,
        key: &str,
        clock: &crate::timing::Clock,
        cancelled: impl Fn() -> bool,
    ) -> Result<TcpStream, String> {
        self.connect_tcp_observed_avoiding(url, key, clock, None, cancelled)
    }

    fn connect_tcp_observed_avoiding(
        &self,
        url: &Url,
        key: &str,
        clock: &crate::timing::Clock,
        avoid: Option<SocketAddr>,
        cancelled: impl Fn() -> bool,
    ) -> Result<TcpStream, String> {
        if !matches!(url.scheme.as_str(), "http" | "https") {
            return Err("HTTP URL required".into());
        }
        if url.blocked_port() {
            return Err("SecurityError: blocked request port".into());
        }
        let host = url.host.trim_matches(['[', ']']);
        let start = Instant::now();
        let mut addrs = interleave_happy_eyeballs(self.resolver.resolve(
            key,
            host,
            url.effective_port(),
            self.connect_timeout,
            clock,
            &cancelled,
        )?);
        if let Some(prev) = avoid {
            deprioritize_addr(&mut addrs, prev);
        }
        let configure_tcp = |tcp: TcpStream| -> Result<TcpStream, String> {
            tcp.set_read_timeout(Some(self.read_timeout))
                .map_err(|e| e.to_string())?;
            tcp.set_write_timeout(Some(self.read_timeout))
                .map_err(|e| e.to_string())?;
            let _ = tcp.set_nodelay(true);
            Ok(tcp)
        };
        if addrs.len() <= 1 {
            let mut error = "connection timed out".to_owned();
            if let Some(&addr) = addrs.first() {
                if cancelled() {
                    return Err("Connection cancelled".into());
                }
                let remaining = self.connect_timeout.saturating_sub(start.elapsed());
                if !remaining.is_zero() {
                    clock.stamp(|t, at| t.connect_start = Some(at));
                    match TcpStream::connect_timeout(&addr, remaining) {
                        Ok(tcp) => return configure_tcp(tcp),
                        Err(err) => error = err.to_string(),
                    }
                }
            }
            self.resolver.invalidate(key);
            return Err(format!("TCP connect failed to '{host}': {error}"));
        }

        // RFC 8305 Happy Eyeballs v2: race staggered TCP connection attempts across
        // interleaved IPv6/IPv4 addresses with a 250 ms fallback delay (or immediate
        // failover when an in-flight attempt fails in <250 ms) so a single blackholed
        // route never stalls page loading for the full 10,000 ms connect timeout.
        const HAPPY_EYEBALLS_DELAY: Duration = Duration::from_millis(250);
        const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(50);
        const MAX_PARALLEL_ATTEMPTS: usize = 4;

        clock.stamp(|t, at| t.connect_start = Some(at));
        let (tx, rx) = std::sync::mpsc::channel::<Result<TcpStream, String>>();
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut next_idx = 0usize;
        let mut in_flight = 0usize;
        let mut next_stagger_at = Instant::now();
        let mut error = "connection timed out".to_owned();

        let launch_attempt = |addr: SocketAddr,
                              rem: Duration,
                              tx: &std::sync::mpsc::Sender<Result<TcpStream, String>>,
                              done: &Arc<std::sync::atomic::AtomicBool>|
         -> bool {
            let tx_c = tx.clone();
            let done_c = Arc::clone(done);
            std::thread::Builder::new()
                .name("ferrum-he".into())
                .spawn(move || {
                    if done_c.load(std::sync::atomic::Ordering::Acquire) {
                        return;
                    }
                    let res = TcpStream::connect_timeout(&addr, rem)
                        .map_err(|e| e.to_string());
                    if !done_c.load(std::sync::atomic::Ordering::Acquire) {
                        let _ = tx_c.send(res);
                    }
                })
                .is_ok()
        };

        loop {
            if cancelled() {
                done.store(true, std::sync::atomic::Ordering::Release);
                return Err("Connection cancelled".into());
            }
            let now = Instant::now();
            let remaining = self.connect_timeout.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                done.store(true, std::sync::atomic::Ordering::Release);
                break;
            }
            while next_idx < addrs.len()
                && in_flight < MAX_PARALLEL_ATTEMPTS
                && (in_flight == 0 || now >= next_stagger_at)
            {
                let addr = addrs[next_idx];
                next_idx += 1;
                if launch_attempt(addr, remaining, &tx, &done) {
                    in_flight += 1;
                    next_stagger_at = Instant::now() + HAPPY_EYEBALLS_DELAY;
                } else {
                    // Thread spawn fallback: try synchronously so connect never silently drops.
                    match TcpStream::connect_timeout(&addr, remaining) {
                        Ok(tcp) => {
                            done.store(true, std::sync::atomic::Ordering::Release);
                            return configure_tcp(tcp);
                        }
                        Err(err) => error = err.to_string(),
                    }
                }
            }
            if in_flight == 0 && next_idx >= addrs.len() {
                break;
            }
            let mut wait = remaining.min(CANCEL_POLL_INTERVAL);
            if next_idx < addrs.len() && in_flight < MAX_PARALLEL_ATTEMPTS {
                let until_stagger = next_stagger_at.saturating_duration_since(Instant::now());
                wait = wait.min(until_stagger);
            }
            match rx.recv_timeout(wait) {
                Ok(Ok(tcp)) => {
                    done.store(true, std::sync::atomic::Ordering::Release);
                    return configure_tcp(tcp);
                }
                Ok(Err(err)) => {
                    in_flight = in_flight.saturating_sub(1);
                    error = err;
                    // RFC 8305 §5: if an attempt fails before the 250 ms timer expires,
                    // start the next candidate immediately without waiting out the delay.
                    if next_idx < addrs.len() {
                        next_stagger_at = Instant::now();
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        done.store(true, std::sync::atomic::Ordering::Release);
        self.resolver.invalidate(key);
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
        let is_nav = req.is_top_level_nav || req.embedding.is_some();
        if !has("accept") {
            let accept = if is_nav {
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"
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
            let accept_language = self.accept_language();
            if !accept_language.is_empty() {
                push("Accept-Language", &accept_language);
            }
        }
        if is_nav && !has("upgrade-insecure-requests") {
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
        let resource_no_cors = req.resource.as_ref().is_some_and(|r| {
            r.cors.is_none()
                && matches!(
                    r.kind,
                    crate::ResourceKind::Script
                        | crate::ResourceKind::Style
                        | crate::ResourceKind::Image
                        | crate::ResourceKind::Media
                )
        });
        if !has("sec-fetch-mode") {
            push(
                "Sec-Fetch-Mode",
                if is_nav {
                    "navigate"
                } else if req.no_cors || resource_no_cors {
                    "no-cors"
                } else {
                    "cors"
                },
            );
        }
        if !has("sec-fetch-dest") {
            let dest = if req.is_top_level_nav {
                "document"
            } else if let Some(embed) = &req.embedding {
                if embed.object {
                    "object"
                } else {
                    "iframe"
                }
            } else {
                match req.resource.as_ref().map(|r| r.kind) {
                    Some(crate::ResourceKind::Image) => "image",
                    Some(crate::ResourceKind::Style) => "style",
                    Some(crate::ResourceKind::Script) => "script",
                    Some(crate::ResourceKind::Worker) => "worker",
                    Some(crate::ResourceKind::Media) => "video",
                    Some(crate::ResourceKind::Font) => "font",
                    _ => "empty",
                }
            };
            push("Sec-Fetch-Dest", dest);
        }
        if req.is_top_level_nav && !has("sec-fetch-user") {
            push("Sec-Fetch-User", "?1");
        }
        let is_cross_site = req.initiator_url.as_ref().is_some_and(|init| !init.is_same_site(&req.url));
        if is_cross_site && !is_nav && !has("sec-fetch-storage-access") {
            push("Sec-Fetch-Storage-Access", "active");
        }
        // WICG User-Agent Client Hints §3.1: send only the three low-entropy
        // headers over HTTPS when advertising a Ferrum User-Agent (never on
        // insecure HTTP, non-Ferrum custom UAs, or unsolicited high-entropy
        // hints). High-entropy hints are sent only after the origin opted in
        // through a secure `Accept-CH` response (RFC 8942).
        if req.url.is_https()
            && let Some(major) = ferrum_ua_major(&self.user_agent)
        {
            if !has("sec-ch-ua") {
                push(
                    "Sec-CH-UA",
                    &format!("\"Not.A/Brand\";v=\"99\", \"Ferrum\";v=\"{major}\""),
                );
            }
            if !has("sec-ch-ua-mobile") {
                push("Sec-CH-UA-Mobile", "?0");
            }
            if !has("sec-ch-ua-platform") {
                push("Sec-CH-UA-Platform", "\"Windows\"");
            }
            // Chrome and Google's servers use the bare `dark`/`light` value
            // for this hint, so mirror the real browser rather than quoting it.
            if !has("sec-ch-prefers-color-scheme")
                && self.client_hints.accepts_color_scheme(&req.url)
            {
                push(
                    "Sec-CH-Prefers-Color-Scheme",
                    if self.dark_mode() { "dark" } else { "light" },
                );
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
        // Fetch §4.6: a ReadableStream source has null length, even when
        // the implementation has already staged its chunks for upload.
        if !req.stream_body {
            if let Some(body) = &req.body {
                push("Content-Length", &body.len().to_string());
            } else if matches!(req.method.as_str(), "POST" | "PUT") {
                push("Content-Length", "0");
            }
        }
        if !is_valid_header_name(&req.method)
            || req.url.host_header().bytes().any(|b| b <= 32 || b == 127)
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
        stream: Stream,
        req: &HttpRequest,
        version: HttpVersion,
        upgrade: bool,
    ) -> Result<(Head, BufReader<Stream>), String> {
        let connection = if upgrade {
            "Connection: Upgrade\r\nUpgrade: websocket"
        } else {
            "Connection: close"
        };
        let stream = self.write_h1(stream, req, version, connection)?;
        let mut reader = BufReader::with_capacity(16 * 1024, stream);
        let head = http1::read_head(&mut reader, upgrade)
            .map_err(|e| format!("HTTP response error: {e}"))?;
        Ok((head, reader))
    }

    fn write_h1(
        &self,
        mut stream: Stream,
        req: &HttpRequest,
        version: HttpVersion,
        connection: &'static str,
    ) -> Result<Stream, String> {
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
        if self.request_cancelled(req) {
            return Err("Request cancelled".into());
        }
        req.clock.request();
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
        Ok(stream)
    }

    pub(crate) fn open_stream(&self, req: &HttpRequest, negotiate: bool) -> Result<Stream, String> {
        let conn_key = self.connection_key(req);
        let tcp = self.connect_tcp_observed(&req.url, &conn_key, &req.clock, || {
            self.request_cancelled(req)
        })?;
        if self.request_cancelled(req) {
            return Err("Connection cancelled".into());
        }
        if !req.url.is_https() {
            req.clock.stamp(|t, at| t.connect_end = Some(at));
            return Ok(Stream::Plain(tcp));
        }

        req.clock.stamp(|t, at| t.secure_start = Some(at));
        let partition = self.cookies.for_request(req).partition_key(&req.url);
        let host = req.url.host.trim_matches(['[', ']']);
        let protocols: &[&[u8]] = if !negotiate {
            &[]
        } else if self.force_version.is_some() {
            &[b"h2"]
        } else {
            &[b"h2", b"http/1.1"]
        };

        let first_peer = tcp.peer_addr().ok();
        let tls = match TlsStream::connect_alpn_partitioned(host, tcp, protocols, &partition) {
            Ok(tls) => tls,
            Err(first_err) if is_tls_handshake_reset(&first_err) => {
                // Retry once on a fresh TCP connection with TLS 1.2 (still enforcing
                // strong ciphers >= 128-bit and full OS certificate validation) when
                // a peer/middlebox forcibly resets the initial TLS 1.3 handshake
                // (e.g. WSAECONNRESET / os error 10054) before any HTTP bytes are sent.
                if self.request_cancelled(req) {
                    return Err("Connection cancelled".into());
                }
                let retry_tcp = self.connect_tcp_observed_avoiding(
                    &req.url,
                    &conn_key,
                    &req.clock,
                    first_peer,
                    || self.request_cancelled(req),
                )?;
                if self.request_cancelled(req) {
                    return Err("Connection cancelled".into());
                }
                let second_peer = retry_tcp.peer_addr().ok();
                req.clock.stamp(|t, at| t.secure_start = Some(at));
                match TlsStream::connect_alpn_tls12_partitioned(
                    host,
                    retry_tcp,
                    protocols,
                    &partition,
                ) {
                    Ok(tls) => tls,
                    Err(second_err)
                        if is_tls_handshake_reset(&second_err)
                            && negotiate
                            && self.force_version.is_none()
                            && protocols.len() > 1 =>
                    {
                        // Some legacy HTTP/1.1-only edge nodes also reset when `h2` ALPN
                        // is advertised alongside TLS; try once more with `http/1.1` ALPN.
                        if self.request_cancelled(req) {
                            return Err("Connection cancelled".into());
                        }
                        let h1_tcp = self.connect_tcp_observed_avoiding(
                            &req.url,
                            &conn_key,
                            &req.clock,
                            second_peer.or(first_peer),
                            || self.request_cancelled(req),
                        )?;
                        if self.request_cancelled(req) {
                            return Err("Connection cancelled".into());
                        }
                        req.clock.stamp(|t, at| t.secure_start = Some(at));
                        TlsStream::connect_alpn_tls12_partitioned(
                            host,
                            h1_tcp,
                            &[b"http/1.1"],
                            &partition,
                        )
                        .map_err(|e| format!("HTTPS/TLS error for '{}': {e}", req.url.host))?
                    }
                    Err(second_err) => {
                        return Err(format!(
                            "HTTPS/TLS error for '{}': {second_err}",
                            req.url.host
                        ));
                    }
                }
            }
            Err(e) => {
                return Err(format!("HTTPS/TLS error for '{}': {e}", req.url.host));
            }
        };
        req.clock.stamp(|t, at| t.connect_end = Some(at));
        Ok(Stream::Secure(Box::new(tls)))
    }

    pub(crate) fn send_uncached(
        &self,
        req: &HttpRequest,
        start: Instant,
    ) -> Result<HttpResponse, String> {
        if self.request_cancelled(req) {
            return Err("Request cancelled".into());
        }
        if matches!(self.force_version, None | Some(HttpVersion::Http3))
            && let Some(resp) = self.http3.exchange(self, req, start)?
        {
            return Ok(resp);
        }
        let pool_key = (matches!(self.force_version, None | Some(HttpVersion::Http11))
            && req.method == "GET"
            && req.body.is_none()
            && !req.stream_body
            && !req
                .headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("authorization")))
        .then(|| self.connection_key(req));
        if let Some(key) = &pool_key
            && let Some(stream) = self.http1.take(key)
            && let Some(response) = self.exchange_h1(req, start, stream, Some(key), true)?
        {
            return Ok(response);
        }
        // Cleartext HTTP/2 is opt-in prior knowledge, never an unsolicited
        // upgrade of a normal http:// navigation.
        let negotiate = self.force_version == Some(HttpVersion::Http2)
            || (self.force_version.is_none() && req.url.is_https());
        let stream = if negotiate {
            match self.http2.exchange(self, req, start)? {
                crate::http2::Negotiated::Http2(response) => return Ok(response),
                crate::http2::Negotiated::Http1(stream) => stream,
            }
        } else {
            self.open_stream(req, false)?
        };
        self.exchange_h1(req, start, stream, pool_key.as_deref(), false)?
            .ok_or_else(|| "New HTTP/1 connection closed".into())
    }

    fn exchange_h1(
        &self,
        req: &HttpRequest,
        start: Instant,
        stream: Stream,
        pool_key: Option<&str>,
        reused: bool,
    ) -> Result<Option<HttpResponse>, String> {
        let summary = stream.summary();
        let version = self.force_version.unwrap_or(HttpVersion::Http11);
        if !matches!(version, HttpVersion::Http10 | HttpVersion::Http11) {
            return Err("HTTP version was not negotiated".into());
        }
        if req.stream_body {
            return Err("Fetch stream upload requires HTTP/2 or HTTP/3".into());
        }
        let connection = if pool_key.is_some() {
            "Connection: keep-alive"
        } else {
            "Connection: close"
        };
        // An idle socket can close between the probe and our request.
        // Only bodyless GETs enter this path, and only before a single
        // response byte was observed. Never replay a malformed response.
        let stream = match self.write_h1(stream, req, version, connection) {
            Ok(stream) => stream,
            Err(_) if reused => return Ok(None),
            Err(e) => return Err(e),
        };
        let mut reader =
            BufReader::with_capacity(16 * 1024, ResponseReader::new(stream, self, req)?);
        if reused {
            match reader.fill_buf() {
                Ok([]) => return Ok(None),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::ConnectionReset
                            | io::ErrorKind::ConnectionAborted
                            | io::ErrorKind::BrokenPipe
                    ) =>
                {
                    return Ok(None);
                }
                Err(e) => return Err(format!("HTTP response error: {e}")),
                Ok(_) => {}
            }
        }
        let head = http1::read_head(&mut reader, false)
            .map_err(|e| format!("HTTP response error: {e}"))?;
        req.clock.headers();
        let reuse = pool_key.and_then(|key| head.keep_alive().map(|ttl| (key, ttl)));
        let mut raw = Vec::new();
        let body_error = |e| format!("HTTP body error: {e}");
        let mut body = http1::Body::new(reader, &head, &req.method, MAX_RESPONSE_BODY_BYTES as u64)
            .map_err(body_error)?;
        let result =
            if let Some(progress) = self.begin_download(req, &head, summary.as_deref(), start)? {
                let mut chunk = [0; 16 * 1024];
                let mut encoded = 0;
                loop {
                    let n = body.read(&mut chunk).map_err(body_error)?;
                    if n == 0 {
                        break;
                    }
                    encoded += n;
                    progress.bytes(&chunk[..n])?;
                }
                let decoded = progress.finish()?;
                self.finish_response_decoded(req, head, decoded, encoded, summary, start)?
            } else {
                body.read_to_end(&mut raw).map_err(body_error)?;
                self.finish_response(req, head, raw, summary, start)?
            };
        if let Some((key, ttl)) = reuse
            && let Some(reader) = body.complete_reader()
            && reader.buffer().is_empty()
            && let Some(stream) = reader.into_inner().reusable()
        {
            self.http1.put(key.to_owned(), stream, ttl);
        }
        Ok(Some(result))
    }

    pub(crate) fn record_headers(&self, req: &HttpRequest, fields: &Fields, start: Instant) {
        let url = &req.url;
        self.client_hints.observe(url, fields);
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
        let (body, encoded) = if head.bodyless(&req.method) {
            (Vec::new(), 0)
        } else {
            let encoded = raw.len();
            (decode_content(raw, &encoding)?, encoded)
        };
        self.finish_response_decoded(req, head, body, encoded, tls_info, start)
    }

    pub(crate) fn finish_response_decoded(
        &self,
        req: &HttpRequest,
        head: Head,
        body: Vec<u8>,
        encoded_body_size: usize,
        tls_info: Option<String>,
        start: Instant,
    ) -> Result<HttpResponse, String> {
        // A streaming response already recorded the header side effects.
        if !req.progress.as_ref().is_some_and(|p| p.started()) {
            if tls_info.is_some() {
                self.http3.observe(self, req, &head.fields);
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
            encoded_body_size,
            duration_ms: start.elapsed().as_millis() as u64,
            timing: req.clock.finish(),
            from_cache: false,
            origin_tainted: false,
            tls_info,
            csp,
            nosniff,
        })
    }
}

fn ferrum_ua_major(user_agent: &str) -> Option<&str> {
    for token in user_agent.split_ascii_whitespace() {
        if let Some(rest) = token.strip_prefix("Ferrum/") {
            let major = rest.split(|c: char| !c.is_ascii_digit()).next()?;
            if !major.is_empty() {
                return Some(major);
            }
        }
    }
    None
}

#[cfg(test)]
mod identity_and_metadata_tests {
    use super::*;
    use crate::{Credentials, EmbedPolicy, ResourceKind, ResourcePolicy};

    fn field<'a>(fields: &'a [(String, String)], name: &str) -> Option<&'a str> {
        fields
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    #[test]
    fn default_user_agent_is_honest_ferrum_without_chrome_or_safari() {
        let client = HttpClient::new();
        let expected = format!(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Ferrum/{}",
            crate::http::FERRUM_VERSION
        );
        assert_eq!(client.user_agent, expected);
        assert!(!client.user_agent.contains("Chrome/"));
        assert!(!client.user_agent.contains("Safari/"));
        assert!(!client.user_agent.contains("158"));
    }

    #[test]
    fn https_sends_only_three_low_entropy_sec_ch_ua_headers_and_http_sends_none() {
        let client = HttpClient::new();

        let https_req = HttpRequest::get(Url::parse("https://example.test/page").unwrap());
        let https_fields = client.request_fields(&https_req).unwrap();
        let expected_ua_ch = format!(
            "\"Not.A/Brand\";v=\"99\", \"Ferrum\";v=\"{}\"",
            crate::http::FERRUM_MAJOR_VERSION
        );
        assert_eq!(field(&https_fields, "sec-ch-ua"), Some(expected_ua_ch.as_str()));
        assert_eq!(field(&https_fields, "sec-ch-ua-mobile"), Some("?0"));
        assert_eq!(field(&https_fields, "sec-ch-ua-platform"), Some("\"Windows\""));

        for forbidden in [
            "device-memory",
            "sec-ch-dpr",
            "sec-ch-viewport-width",
            "sec-ch-ua-model",
            "sec-ch-ua-arch",
            "sec-ch-ua-bitness",
            "sec-ch-ua-full-version",
            "sec-ch-ua-full-version-list",
            "sec-ch-ua-form-factors",
            "sec-ch-ua-wow64",
            "sec-ch-ua-platform-version",
            "sec-ch-prefers-color-scheme",
        ] {
            assert_eq!(
                field(&https_fields, forbidden),
                None,
                "HTTPS request must not send unsolicited {forbidden}"
            );
        }

        let http_req = HttpRequest::get(Url::parse("http://example.test/page").unwrap());
        let http_fields = client.request_fields(&http_req).unwrap();
        for (k, _) in &http_fields {
            let lower = k.to_ascii_lowercase();
            assert!(
                !lower.starts_with("sec-ch-") && lower != "device-memory",
                "Insecure HTTP request must not send client hint header {k}"
            );
        }

        // Custom Ferrum/<major> UA aligns Sec-CH-UA brand major version.
        let mut custom_ferrum = HttpClient::new();
        custom_ferrum.user_agent =
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Ferrum/2.7.1".into();
        let custom_ferrum_fields = custom_ferrum.request_fields(&https_req).unwrap();
        assert_eq!(
            field(&custom_ferrum_fields, "sec-ch-ua"),
            Some("\"Not.A/Brand\";v=\"99\", \"Ferrum\";v=\"2\"")
        );
        assert_eq!(field(&custom_ferrum_fields, "sec-ch-ua-mobile"), Some("?0"));
        assert_eq!(
            field(&custom_ferrum_fields, "sec-ch-ua-platform"),
            Some("\"Windows\"")
        );

        // Non-Ferrum or malformed custom UAs omit automatic Sec-CH-UA* on HTTPS.
        for custom_ua in [
            "CustomClient/1.0",
            "NotFerrum/2.0",
            "Mozilla/5.0 Ferrum/",
            "Mozilla/5.0 Ferrum/dev",
        ] {
            let mut custom_client = HttpClient::new();
            custom_client.user_agent = custom_ua.into();
            let custom_fields = custom_client.request_fields(&https_req).unwrap();
            for (k, _) in &custom_fields {
                let lower = k.to_ascii_lowercase();
                assert!(
                    !lower.starts_with("sec-ch-") && lower != "device-memory",
                    "Custom UA '{custom_ua}' must not emit automatic client hint {k}"
                );
            }
        }
    }

    fn accept_ch(fields: &[&str]) -> Fields {
        fields
            .iter()
            .map(|value| ("Accept-CH".to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn accept_ch_opts_in_prefers_color_scheme_only_for_same_https_origin() {
        let client = HttpClient::new();
        let origin = Url::parse("https://scheme.example/page").unwrap();
        let origin_req = HttpRequest::get(origin.clone());
        let hint = |client: &HttpClient, url: &Url| {
            client
                .request_fields(&HttpRequest::get(url.clone()))
                .unwrap()
                .into_iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("sec-ch-prefers-color-scheme"))
                .map(|(_, v)| v)
        };

        assert!(client.dark_mode());
        assert_eq!(hint(&client, &origin), None);

        // Multiple Accept-CH header fields, tokens, and mixed case combine.
        let response = accept_ch(&[
            "Downlink, SEC-CH-PREFERS-COLOR-SCHEME",
            "  sec-ch-prefers-color-scheme , Sec-CH-UA-Arch",
        ]);
        client.record_headers(&origin_req, &response, Instant::now());
        assert_eq!(hint(&client, &origin).as_deref(), Some("dark"));

        // The low-entropy headers are still present alongside the opted-in hint.
        let fields = client.request_fields(&origin_req).unwrap();
        assert_eq!(
            field(&fields, "sec-ch-ua"),
            Some(
                format!(
                    "\"Not.A/Brand\";v=\"99\", \"Ferrum\";v=\"{}\"",
                    crate::http::FERRUM_MAJOR_VERSION
                )
                .as_str()
            )
        );
        assert_eq!(field(&fields, "sec-ch-ua-mobile"), Some("?0"));
        assert_eq!(field(&fields, "sec-ch-ua-platform"), Some("\"Windows\""));

        // Another origin, port or scheme does not inherit the opt-in.
        for other in [
            "https://other.example/page",
            "https://scheme.example:8443/page",
            "http://scheme.example/page",
        ] {
            assert_eq!(
                hint(&client, &Url::parse(other).unwrap()),
                None,
                "opt-in must not leak to {other}"
            );
        }

        // Accept-CH delivered over plain HTTP is ignored, as is the insecure request.
        let insecure = Url::parse("http://plain.example/page").unwrap();
        let insecure_req = HttpRequest::get(insecure.clone());
        let plain_response = accept_ch(&["Sec-CH-Prefers-Color-Scheme"]);
        client.record_headers(&insecure_req, &plain_response, Instant::now());
        assert_eq!(hint(&client, &insecure), None);
        assert_eq!(
            hint(&client, &Url::parse("https://plain.example/page").unwrap()),
            None
        );

        // The live color-scheme preference is shared by all client clones.
        let cloned = client.clone();
        client.set_dark_mode(false);
        assert!(!cloned.dark_mode());
        assert_eq!(hint(&cloned, &origin).as_deref(), Some("light"));
        cloned.set_dark_mode(true);
        assert!(client.dark_mode());
        assert_eq!(hint(&client, &origin).as_deref(), Some("dark"));

        // A response without Accept-CH keeps the opt-in.
        client.record_headers(
            &origin_req,
            &vec![("Cache-Control".into(), "no-store".into())],
            Instant::now(),
        );
        assert_eq!(hint(&client, &origin).as_deref(), Some("dark"));

        // Accept-CH replaces the origin's hint set; an empty value clears it.
        client.record_headers(&origin_req, &accept_ch(&["Downlink"]), Instant::now());
        assert_eq!(hint(&client, &origin), None);
        client.record_headers(
            &origin_req,
            &accept_ch(&["Sec-CH-Prefers-Color-Scheme"]),
            Instant::now(),
        );
        assert_eq!(hint(&client, &origin).as_deref(), Some("dark"));
        client.record_headers(&origin_req, &accept_ch(&[""]), Instant::now());
        assert_eq!(hint(&client, &origin), None);

        // Re-opt in, then verify clear() drops it and HTTP/2 fields carry it.
        client.record_headers(
            &origin_req,
            &accept_ch(&["Sec-CH-Prefers-Color-Scheme"]),
            Instant::now(),
        );
        let h2 = crate::http2::fields(&client, &origin_req).unwrap();
        assert_eq!(field(&h2, "sec-ch-prefers-color-scheme"), Some("dark"));
        let other_scope =
            crate::SiteDataScope::site(&Url::parse("https://other.example/").unwrap()).unwrap();
        client.client_hints.clear_scope(&other_scope);
        assert_eq!(hint(&client, &origin).as_deref(), Some("dark"));
        let origin_scope = crate::SiteDataScope::site(&origin).unwrap();
        client.client_hints.clear_scope(&origin_scope);
        assert_eq!(hint(&client, &origin), None);
        client.record_headers(
            &origin_req,
            &accept_ch(&["Sec-CH-Prefers-Color-Scheme"]),
            Instant::now(),
        );
        client.client_hints.clear();
        assert_eq!(hint(&client, &origin), None);

        // Opt-in does not make non-Ferrum custom UAs advertise client hints.
        let mut custom = HttpClient::new();
        custom.record_headers(
            &origin_req,
            &accept_ch(&["Sec-CH-Prefers-Color-Scheme"]),
            Instant::now(),
        );
        assert_eq!(hint(&custom, &origin).as_deref(), Some("dark"));
        custom.user_agent = "CustomClient/1.0".into();
        assert_eq!(hint(&custom, &origin), None);
    }

    #[test]
    fn http2_request_fields_include_only_opted_in_color_scheme() {
        let client = HttpClient::new();
        let origin = Url::parse("https://h2.example/page").unwrap();
        let req = HttpRequest::get(origin.clone());

        let before = crate::http2::fields(&client, &req).unwrap();
        assert_eq!(field(&before, "sec-ch-prefers-color-scheme"), None);

        client.record_headers(
            &req,
            &accept_ch(&["Sec-CH-Prefers-Color-Scheme"]),
            Instant::now(),
        );
        let after = crate::http2::fields(&client, &req).unwrap();
        assert_eq!(field(&after, "sec-ch-prefers-color-scheme"), Some("dark"));
    }

    #[test]
    fn navigation_and_subresource_fetch_metadata_match_spec() {
        let client = HttpClient::new();
        let parent = Url::parse("https://parent.test/index.html").unwrap();

        // Top-level navigation
        let top = HttpRequest::get(parent.clone());
        let top_f = client.request_fields(&top).unwrap();
        assert_eq!(field(&top_f, "sec-fetch-mode"), Some("navigate"));
        assert_eq!(field(&top_f, "sec-fetch-dest"), Some("document"));
        assert_eq!(field(&top_f, "sec-fetch-user"), Some("?1"));
        assert_eq!(field(&top_f, "upgrade-insecure-requests"), Some("1"));
        assert_eq!(
            field(&top_f, "accept"),
            Some("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8")
        );

        // Iframe navigation
        let mut iframe_req = HttpRequest::subresource_get(
            Url::parse("https://frame.test/embed").unwrap(),
            &parent,
        );
        iframe_req.embedding = Some(EmbedPolicy {
            ancestors: vec![parent.clone()],
            parent_policy: None,
            object: false,
        });
        let iframe_f = client.request_fields(&iframe_req).unwrap();
        assert_eq!(field(&iframe_f, "sec-fetch-site"), Some("cross-site"));
        assert_eq!(field(&iframe_f, "sec-fetch-mode"), Some("navigate"));
        assert_eq!(field(&iframe_f, "sec-fetch-dest"), Some("iframe"));
        assert_eq!(field(&iframe_f, "sec-fetch-user"), None);
        assert_eq!(field(&iframe_f, "sec-fetch-storage-access"), None);
        assert_eq!(field(&iframe_f, "upgrade-insecure-requests"), Some("1"));
        assert_eq!(
            field(&iframe_f, "accept"),
            Some("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8")
        );

        // Object navigation
        let mut obj_req = HttpRequest::subresource_get(
            Url::parse("https://parent.test/widget.svg").unwrap(),
            &parent,
        );
        obj_req.embedding = Some(EmbedPolicy {
            ancestors: vec![parent.clone()],
            parent_policy: None,
            object: true,
        });
        obj_req.same_origin_only = true;
        let obj_f = client.request_fields(&obj_req).unwrap();
        assert_eq!(field(&obj_f, "sec-fetch-mode"), Some("navigate"));
        assert_eq!(field(&obj_f, "sec-fetch-dest"), Some("object"));

        // Classic no-cors subresources vs CORS subresources
        for (kind, expected_dest) in [
            (ResourceKind::Script, "script"),
            (ResourceKind::Style, "style"),
            (ResourceKind::Image, "image"),
        ] {
            let mut no_cors_req = HttpRequest::subresource_get(
                Url::parse("https://cdn.test/asset").unwrap(),
                &parent,
            );
            no_cors_req.no_cors = true;
            no_cors_req.resource = Some(ResourcePolicy::new(kind, None));
            let f = client.request_fields(&no_cors_req).unwrap();
            assert_eq!(field(&f, "sec-fetch-mode"), Some("no-cors"));
            assert_eq!(field(&f, "sec-fetch-dest"), Some(expected_dest));

            let mut cors_req = HttpRequest::subresource_get(
                Url::parse("https://cdn.test/asset").unwrap(),
                &parent,
            );
            let mut pol = ResourcePolicy::new(kind, None);
            pol.cors = Some(Credentials::SameOrigin);
            cors_req.resource = Some(pol);
            let f2 = client.request_fields(&cors_req).unwrap();
            assert_eq!(field(&f2, "sec-fetch-mode"), Some("cors"));
            assert_eq!(field(&f2, "sec-fetch-dest"), Some(expected_dest));
        }

        // Plain fetch() defaults to cors + empty
        let fetch_req = HttpRequest::subresource_get(
            Url::parse("https://api.test/data").unwrap(),
            &parent,
        );
        let fetch_f = client.request_fields(&fetch_req).unwrap();
        assert_eq!(field(&fetch_f, "sec-fetch-mode"), Some("cors"));
        assert_eq!(field(&fetch_f, "sec-fetch-dest"), Some("empty"));

        // Explicit fetch(url, { mode: 'no-cors' }) sends no-cors + empty
        let mut fetch_no_cors = HttpRequest::subresource_get(
            Url::parse("https://api.test/ping").unwrap(),
            &parent,
        );
        fetch_no_cors.no_cors = true;
        let fetch_nc_f = client.request_fields(&fetch_no_cors).unwrap();
        assert_eq!(field(&fetch_nc_f, "sec-fetch-mode"), Some("no-cors"));
        assert_eq!(field(&fetch_nc_f, "sec-fetch-dest"), Some("empty"));
    }

    #[test]
    fn happy_eyeballs_interleaves_address_families_and_fails_over_within_stagger_window() {
        let v6_1: SocketAddr = "[2001:db8::1]:443".parse().unwrap();
        let v6_2: SocketAddr = "[2001:db8::2]:443".parse().unwrap();
        let v6_3: SocketAddr = "[2001:db8::3]:443".parse().unwrap();
        let v4_1: SocketAddr = "198.51.100.1:443".parse().unwrap();
        let v4_2: SocketAddr = "198.51.100.2:443".parse().unwrap();

        assert_eq!(
            interleave_happy_eyeballs(vec![v6_1, v6_2, v6_3, v4_1, v4_2]),
            vec![v6_1, v4_1, v6_2, v4_2, v6_3]
        );
        assert_eq!(
            interleave_happy_eyeballs(vec![v4_1, v4_2, v6_1]),
            vec![v4_1, v6_1, v4_2]
        );
        assert_eq!(
            interleave_happy_eyeballs(vec![v4_1, v4_2]),
            vec![v4_1, v4_2]
        );

        // Live listener on 127.0.0.1 placed AFTER a refused address AND a TEST-NET-2
        // blackhole address (`198.51.100.1:6553`). With a 6s connect_timeout, sequential
        // connect would burn all 6,000 ms on `198.51.100.1` and fail; RFC 8305 Happy
        // Eyeballs staggers at 250 ms and connects to `127.0.0.1` in <1,200 ms.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let live_addr = listener.local_addr().unwrap();
        let accept_thread = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let _ = sock.write_all(b"HE-OK");
        });

        let dead_closed: SocketAddr = "127.0.0.1:1".parse().unwrap();
        let blackhole: SocketAddr = SocketAddr::new("198.51.100.1".parse().unwrap(), live_addr.port());
        let mut client = HttpClient::new();
        client.connect_timeout = Duration::from_secs(6);
        let url = Url::parse(&format!("http://dualstack.example.test:{}/", live_addr.port())).unwrap();
        let partition = format!("{}\0{}", url.origin(), client.cookies.partition_key(&url));
        client
            .resolver
            .seed_for_test(&partition, vec![dead_closed, blackhole, live_addr]);

        let t0 = Instant::now();
        let mut tcp = client
            .connect_tcp(&url, || false)
            .expect("Happy Eyeballs must fail over past blackholed IP to live fallback");
        let elapsed = t0.elapsed();
        assert!(
            elapsed < Duration::from_millis(1500),
            "Happy Eyeballs failover took {elapsed:?} (expected ~250ms, well below 6s connect_timeout)"
        );
        let mut buf = [0u8; 5];
        tcp.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"HE-OK");
        accept_thread.join().unwrap();
    }

    #[test]
    fn tls_handshake_reset_predicate_and_addr_deprioritization_are_exact() {
        assert!(is_tls_handshake_reset(&io::Error::new(
            io::ErrorKind::ConnectionReset,
            "os error 10054"
        )));
        assert!(is_tls_handshake_reset(&io::Error::new(
            io::ErrorKind::ConnectionAborted,
            "aborted"
        )));
        assert!(is_tls_handshake_reset(&io::Error::new(
            io::ErrorKind::BrokenPipe,
            "broken"
        )));
        assert!(is_tls_handshake_reset(&io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "eof"
        )));
        // Certificate/trust/protocol errors and timeouts must never trigger TLS retry/downgrade.
        assert!(!is_tls_handshake_reset(&io::Error::other(
            "TLS handshake failed for host: SSPI status 0x80090325"
        )));
        assert!(!is_tls_handshake_reset(&io::Error::new(
            io::ErrorKind::TimedOut,
            "timed out"
        )));

        let a: SocketAddr = "[2001:db8::1]:443".parse().unwrap();
        let b: SocketAddr = "198.51.100.1:443".parse().unwrap();
        let c: SocketAddr = "198.51.100.2:443".parse().unwrap();
        let mut list = vec![a, b, c];
        deprioritize_addr(&mut list, a);
        assert_eq!(list, vec![b, c, a]);
        deprioritize_addr(&mut list, c);
        assert_eq!(list, vec![b, a, c]);
        let mut single = vec![b];
        deprioritize_addr(&mut single, b);
        assert_eq!(single, vec![b]);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn open_stream_retries_tls_handshake_on_peer_reset_with_tls12_and_h1_alpn() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen_bg = Arc::clone(&seen);
        let server = std::thread::spawn(move || {
            for _ in 0..3 {
                let Ok((mut sock, _)) = listener.accept() else {
                    break;
                };
                let _ = sock.set_read_timeout(Some(Duration::from_secs(2)));
                let mut ch = [0u8; 2048];
                let n = sock.read(&mut ch).unwrap_or(0);
                if n > 0 {
                    seen_bg.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
                // Immediately drop the socket before completing TLS handshake to simulate
                // peer EOF/reset (e.g., TLS 1.3-intolerant edge closing during ClientHello).
                drop(sock);
            }
        });

        let mut client = HttpClient::new();
        client.connect_timeout = Duration::from_secs(3);
        client.read_timeout = Duration::from_secs(3);
        let url = Url::parse(&format!("https://reset.example.test:{}/img", addr.port())).unwrap();
        let req = HttpRequest::get(url);
        let key = client.connection_key(&req);
        client.resolver.seed_for_test(&key, vec![addr]);

        let err = client.open_stream(&req, true).err().expect("peer dropped all attempts");
        assert!(
            err.contains("HTTPS/TLS error for 'reset.example.test'"),
            "unexpected error: {err}"
        );
        server.join().unwrap();
        // Attempt 1 (Default TLS 1.2+1.3 [h2, http/1.1])
        // -> Attempt 2 (TLS 1.2 [h2, http/1.1])
        // -> Attempt 3 (TLS 1.2 [http/1.1])
        assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), 3);
    }
}
