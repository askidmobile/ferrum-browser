//! Production HTTP/1.1 & HTTPS Client with:
//! - RFC 9111 HTTP Cache (fresh hits + conditional `304 Not Modified` revalidation)
//! - RFC 6265bis Cookies (`SameSite`, `HttpOnly`, `Secure`, eTLD+1)
//! - HSTS automatic HTTPS upgrade & Content-Security-Policy (`CSP`) extraction
//! - Hardened redirects (blocks `http/https -> file://` escalation, strips `Authorization` cross-origin)
//! - Bounded response/header/chunked limits & CRLF injection prevention

use crate::{base64, ReferrerPolicy};
use crate::cache::HttpCache;
use crate::charset;
use crate::{CookieJar, HttpVersion};
use crate::deflate;
use crate::security::{
    is_valid_header_name, is_valid_header_value, CspPolicy, HstsStore,
};
use crate::url::{percent_decode, Url};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

pub(crate) const MAX_RESPONSE_BODY_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedirectMode {
    Follow,
    Error,
    Manual,
}

/// Fetch's Request.cache. Kept separate from the browser's explicit hard reload.
#[derive(Debug,Clone,Copy,PartialEq,Eq,Default)]
pub enum CacheMode {
    #[default]
    Default, NoStore, Reload, NoCache, ForceCache, OnlyIfCached
}
impl CacheMode {
    pub fn parse(s:&str)->Option<Self>{
        Some(match s{
            "default"=>Self::Default,
            "no-store"=>Self::NoStore,
            "reload"=>Self::Reload,
            "no-cache"=>Self::NoCache,
            "force-cache"=>Self::ForceCache,
            "only-if-cached"=>Self::OnlyIfCached,
            _=>return None
        })
    }
    pub fn as_str(self)->&'static str{
        match self{
            Self::Default=>"default",
            Self::NoStore=>"no-store",
            Self::Reload=>"reload",
            Self::NoCache=>"no-cache",
            Self::ForceCache=>"force-cache",
            Self::OnlyIfCached=>"only-if-cached",
        }
    }
}

/// Full Ferrum browser version reported in `User-Agent` and User-Agent Client Hints.
pub const FERRUM_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Major Ferrum browser version reported in low-entropy User-Agent Client Hints.
pub const FERRUM_MAJOR_VERSION: &str = env!("CARGO_PKG_VERSION_MAJOR");

/// Default `User-Agent` header value used by a fresh [`HttpClient`].
pub const DEFAULT_USER_AGENT: &str = concat!(
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Ferrum/",
    env!("CARGO_PKG_VERSION")
);

/// Default `Accept-Language` header value used by a fresh [`HttpClient`].
pub const DEFAULT_ACCEPT_LANGUAGE: &str = "en-US,en;q=0.9";

#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub method: String,
    pub url: Url,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    /// Initiating page URL (used for `SameSite` cookie enforcement and `Referer` / `Origin`).
    pub initiator_url: Option<Url>,
    pub referrer_policy: Option<ReferrerPolicy>,
    pub same_origin_only: bool,
    pub no_cors: bool,
    pub keepalive: bool,
    /// The body was supplied as a ReadableStream. Fetch forbids replay
    /// and HTTP/1.x even if the renderer has finished buffering it.
    pub stream_body: bool,
    /// Async XHR with a body and upload listeners at the time of send().
    pub track_upload: bool,
    pub cache_mode: CacheMode,
    pub redirect: RedirectMode,
    pub embedding: Option<crate::EmbedPolicy>,
    pub integrity: String,
    pub resource: Option<crate::ResourcePolicy>,
    /// Never populated from a script-controlled header.
    pub(crate) referrer: Option<Url>,
    /// Effective headers frozen during this cache lookup only.
    pub(crate) prepared: Option<Vec<(String,String)>>,
    pub(crate) history_entry: Option<(u32,u64,bool)>,
    pub(crate) progress: Option<crate::progress::Download>,
    pub(crate) clock: crate::timing::Clock,
    /// True for top-level document navigations (`GET` allows `SameSite=Lax`).
    pub is_top_level_nav: bool,
    /// When true, skips returning fresh cache hits (e.g. `Ctrl+Shift+R`).
    pub bypass_cache: bool,
}

impl HttpRequest {
    /// Only the browsing context can associate a GET with a history entry.
    pub fn bind_history(&mut self,tab:u32,document:u64,traversal:bool) {
        self.history_entry=Some((tab,document,traversal));
    }

    pub fn get(url: Url) -> Self {
        Self {
            method: String::from("GET"),
            url,
            headers: Vec::new(),
            body: None,
            initiator_url: None,
            referrer_policy: None,
            same_origin_only: false,
            no_cors: false,
            keepalive: false,
            stream_body: false,
            track_upload: false,
            cache_mode: CacheMode::Default,
            redirect: RedirectMode::Follow,
            embedding: None,
            integrity:String::new(),
            resource:None,
            referrer: None,
            prepared: None,
            history_entry: None,
            progress: None,
            clock: Default::default(),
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
            referrer_policy: None,
            same_origin_only: false,
            no_cors: false,
            keepalive: false,
            stream_body: false,
            track_upload: false,
            cache_mode: CacheMode::Default,
            redirect: RedirectMode::Follow,
            embedding: None,
            integrity:String::new(),
            resource:None,
            referrer: None,
            prepared: None,
            history_entry: None,
            progress: None,
            clock: Default::default(),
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
            referrer_policy: None,
            same_origin_only: false,
            no_cors: false,
            keepalive: false,
            stream_body: false,
            track_upload: false,
            cache_mode: CacheMode::Default,
            redirect: RedirectMode::Follow,
            embedding: None,
            integrity:String::new(),
            resource:None,
            referrer: None,
            prepared: None,
            history_entry: None,
            progress: None,
            clock: Default::default(),
            is_top_level_nav: true,
            bypass_cache: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub final_url: Url,
    /// Actual response on the wire. Local resources and cache hits have no new transport.
    pub version: Option<HttpVersion>,
    pub status: u16,
    pub reason: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Representation bytes after removing transfer framing, before decoding
    /// Content-Encoding. Still available after streaming the body to script.
    pub encoded_body_size: usize,
    pub duration_ms: u64,
    pub timing: crate::NetworkTiming,
    pub from_cache: bool,
    /// Cross-origin data received without CORS. May be displayed but
    /// must not be read back through canvas, including via redirects.
    pub origin_tainted: bool,
    pub tls_info: Option<String>,
    pub csp: Option<CspPolicy>,
    pub nosniff: bool,
}

impl HttpResponse {
    /// Resource Timing uses a fixed overhead in place of actual header bytes.
    /// Revalidation (304) keeps the original representation size but only
    /// transfers headers. A local hit has no new transport.
    pub fn transfer_size(&self) -> usize {
        match (self.version, self.from_cache) {
            (None, _) => 0,
            (Some(_), true) => 300,
            (Some(_), false) => self.encoded_body_size.saturating_add(300),
        }
    }

    /// A no-CORS or manual redirect response must not expose its internal
    /// headers, body or the redirect destination to the requesting page.
    fn opaque(mut self, manual: bool) -> Self {
        self.status = 0;
        self.version = None;
        self.reason = if manual { "opaqueredirect" } else { "opaque" }.into();
        if !manual {
            self.final_url = Url::parse("about:blank").unwrap();
        }
        self.headers.clear();
        self.body.clear();
        self.encoded_body_size = 0;
        // An explicit TAO grant may survive a no-CORS filter. It exposes
        // only timing, never the body, status, headers or redirect target.
        if manual || self.timing.grant.is_none() {
            self.timing.mask();
        }
        self.from_cache = false;
        self.csp = None;
        self.tls_info = None;
        self.nosniff = false;
        self
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// True when any `Cache-Control` response field carries the `no-store`
    /// directive. Every repeated field is inspected because [`Self::header`]
    /// returns only the first matching value.
    pub fn cache_control_no_store(&self) -> bool {
        cache_control_no_store(&self.headers)
    }

    pub fn content_type(&self) -> Option<&str> {
        self.header("content-type")
    }

    pub fn text(&self) -> String {
        charset::decode_text(&self.body, self.content_type())
    }
}

fn cache_control_no_store(headers: &[(String, String)]) -> bool {
    headers
        .iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case("cache-control"))
        .flat_map(|(_, value)| value.split(','))
        .any(|part| {
            let (key, _) = part.split_once('=').unwrap_or((part, ""));
            key.trim().eq_ignore_ascii_case("no-store")
        })
}

/// Per-origin opt-in state for high-entropy Client Hints (RFC 8942 / WICG
/// Client Hints Infrastructure). The map is shared between all clones of an
/// [`HttpClient`] and lives for the client/session lifetime.
///
/// Only hints actually implemented by Ferrum are stored: currently
/// `Sec-CH-Prefers-Color-Scheme`. The origin is `scheme://host[:port]`, so a
/// subdomain, another port or another scheme is a distinct origin and never
/// inherits the opt-in. Non-HTTPS responses are ignored.
#[derive(Debug, Clone, Default)]
pub struct ClientHintsStore {
    origins: Arc<RwLock<HashMap<String, u8>>>,
}

const HINT_PREFERS_COLOR_SCHEME: u8 = 1 << 0;

impl ClientHintsStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record an `Accept-CH` response header for the response URL's origin.
    /// Multiple header fields are combined. A response without `Accept-CH`
    /// leaves the existing opt-in untouched; an `Accept-CH` response replaces
    /// the origin's previous hint set (an empty value clears it), as required
    /// by RFC 8942 §3.
    pub fn observe(&self, url: &Url, fields: &[(String, String)]) {
        if !url.is_https() || url.host.is_empty() {
            return;
        }
        let mut seen = false;
        let mut mask = 0u8;
        for (name, value) in fields {
            if !name.eq_ignore_ascii_case("accept-ch") {
                continue;
            }
            seen = true;
            for token in value.split(',') {
                let token = token.trim_matches([' ', '\t']);
                if token.eq_ignore_ascii_case("sec-ch-prefers-color-scheme") {
                    mask |= HINT_PREFERS_COLOR_SCHEME;
                }
                // Unsupported or malformed tokens are ignored instead of
                // being persisted or echoed back as request headers.
            }
        }
        if !seen {
            return;
        }
        let origin = url.origin();
        let mut map = self.origins.write().unwrap_or_else(|e| e.into_inner());
        if mask == 0 {
            map.remove(&origin);
        } else {
            map.insert(origin, mask);
        }
    }

    /// True when `url`'s origin opted in to `Sec-CH-Prefers-Color-Scheme`
    /// over HTTPS and the request is itself HTTPS.
    pub fn accepts_color_scheme(&self, url: &Url) -> bool {
        if !url.is_https() || url.host.is_empty() {
            return false;
        }
        let map = self.origins.read().unwrap_or_else(|e| e.into_inner());
        map.get(&url.origin())
            .is_some_and(|mask| mask & HINT_PREFERS_COLOR_SCHEME != 0)
    }

    /// Drop every stored opt-in, e.g. when clearing browsing data.
    pub fn clear(&self) {
        self.origins
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// Drop opt-ins for every origin covered by `scope` (all when the scope
    /// has no site domain). Origins are stored as `scheme://host[:port]`.
    pub fn clear_scope(&self, scope: &crate::SiteDataScope) {
        self.origins
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|origin, _| !scope.matches_storage(origin));
    }
}

#[derive(Clone)]
pub struct HttpClient {
    #[doc(hidden)]
    pub renderer: Option<crate::broker::Renderer>,
    pub cookies: CookieJar,
    pub cache: HttpCache,
    /// Optional owning browser tab ID used by [`HttpCache`] for per-tab
    /// working-set tracking and background disk warming on tab switch.
    pub cache_tab: Option<u32>,
    pub hsts: HstsStore,
    pub user_agent: String,
    pub accept_language: Arc<RwLock<String>>,
    /// User's preferred color scheme shared with all clones of this client;
    /// read live on every request for `Sec-CH-Prefers-Color-Scheme`.
    pub dark_mode: Arc<RwLock<bool>>,
    /// Per-origin Client Hints opt-in collected from `Accept-CH` responses.
    pub client_hints: ClientHintsStore,
    /// Set for protocol tests or servers requiring a specific version.
    pub force_version: Option<HttpVersion>,
    pub resolver: crate::Resolver,
    pub http1: crate::Http1Pool,
    pub http2: crate::Http2Pool,
    pub http3: crate::Http3Pool,
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
    pub max_redirects: usize,
    pub referrer_policy: ReferrerPolicy,
    pub embedder_policy: crate::EmbedderPolicy,
}

impl Default for HttpClient {
    fn default() -> Self {
        Self {
            renderer: None,
            cookies: CookieJar::new(),
            cache: HttpCache::new(),
            cache_tab: None,
            hsts: HstsStore::new(),
            user_agent: String::from(DEFAULT_USER_AGENT),
            accept_language: Arc::new(RwLock::new(String::from(DEFAULT_ACCEPT_LANGUAGE))),
            dark_mode: Arc::new(RwLock::new(true)),
            client_hints: ClientHintsStore::new(),
            force_version: None,
            resolver: Default::default(),
            http1: crate::Http1Pool::default(),
            http2: crate::Http2Pool::default(),
            http3: crate::Http3Pool::default(),
            connect_timeout: Duration::from_secs(10),
            read_timeout: Duration::from_secs(15),
            max_redirects: 10,
            referrer_policy: ReferrerPolicy::default(),
            embedder_policy: crate::EmbedderPolicy::default(),
        }
    }
}

impl HttpClient {
    pub const DEFAULT_ACCEPT_LANGUAGE: &str = DEFAULT_ACCEPT_LANGUAGE;

    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the active default `Accept-Language` header value shared across
    /// all clones of this client.
    pub fn accept_language(&self) -> String {
        self.accept_language
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Updates the default `Accept-Language` header value for this client and
    /// all its clones. Returns `false` without mutating if the value is empty
    /// or contains invalid HTTP header / control / non-ASCII bytes.
    pub fn set_accept_language(&self, value: impl Into<String>) -> bool {
        let raw = value.into();
        if !is_valid_header_value(&raw) || !raw.bytes().all(|b| (0x20..0x7f).contains(&b)) {
            return false;
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return false;
        }
        let mut guard = self
            .accept_language
            .write()
            .unwrap_or_else(|e| e.into_inner());
        guard.clear();
        guard.push_str(trimmed);
        true
    }

    /// Returns the active color-scheme preference shared across all clones.
    pub fn dark_mode(&self) -> bool {
        *self.dark_mode.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Updates the color-scheme preference for this client and all its clones.
    /// Subsequent requests use the new value for `Sec-CH-Prefers-Color-Scheme`.
    pub fn set_dark_mode(&self, dark: bool) {
        *self.dark_mode.write().unwrap_or_else(|e| e.into_inner()) = dark;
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

    pub fn send(&self, req: HttpRequest) -> Result<HttpResponse, String> {
        self.send_impl(req, None)
    }

    /// Script requests must go through this path to enforce origin isolation.
    pub fn send_for_script(
        &self, mut req: HttpRequest, origin: &Url, csp: Option<&CspPolicy>,
        credentials: crate::Credentials,
    ) -> Result<HttpResponse, String> {
        if matches!(req.method.to_ascii_uppercase().as_str(), "CONNECT" | "TRACE" | "TRACK") {
            return Err("SecurityError: forbidden request method".into());
        }
        req.headers.retain(|(k,v)| !crate::web_request::blocked_on_wire(k,v));
        req.initiator_url = Some(origin.clone());
        req.is_top_level_nav = false;
        self.send_impl(req, Some(crate::web_request::Policy {
            origin, csp, credentials, destination: crate::web_request::Destination::Connect,
        }))
    }

    /// Anonymous CORS fetch for CSS web fonts. Apply font-src on every hop.
    pub fn fetch_font(
        &self, url: Url, origin: &Url, csp: Option<&CspPolicy>,
    ) -> Result<HttpResponse, String> {
        let req = HttpRequest::subresource_get(url, origin);
        let policy = crate::web_request::Policy {
            origin, csp, credentials: crate::Credentials::SameOrigin,
            destination: crate::web_request::Destination::Font,
        };
        self.send_impl(req, Some(policy))
    }

    /// Module requests require CORS and use the script policy on each hop.
    pub fn fetch_module(
        &self, url: Url, origin:&Url, csp: Option<&CspPolicy>, nonce:Option<&str>,
        credentials: crate::Credentials, referrer_policy:Option<crate::ReferrerPolicy>,
    )->Result<HttpResponse,String>{
        let mut req=HttpRequest::subresource_get(url,origin);
        req.referrer_policy=referrer_policy;
        let policy=crate::web_request::Policy{
            origin, csp, credentials,
            destination:crate::web_request::Destination::Module(nonce),
        };
        self.send_impl(req, Some(policy))
    }

    fn send_impl(
        &self, req: HttpRequest, script: Option<crate::web_request::Policy<'_>>,
    ) -> Result<HttpResponse, String> {
        if req.url.includes_credentials() {
            return Err("NetworkError: URL credentials are not allowed".into());
        }
        // Data URLs are decoded locally. Any operation that may require a
        // socket or a file is mediated by the browser in a renderer.
        if let Some(remote) = &self.renderer && req.url.scheme!="data" {
            return remote.send(self, req, script);
        }
        let integrity = req.integrity.clone();
        let origin = req.initiator_url.clone();
        let resource_policy = origin.as_ref().and_then(|origin| {
            let credentials = req.resource.as_ref()?.cors?;
            Some(crate::web_request::Policy {
                origin, credentials, csp:None, destination:crate::web_request::Destination::Resource,
            })
        });
        let response = self.follow_redirects(req, script.or(resource_policy))?;
        if !integrity.is_empty() && (response.status==0 || !crate::verify_integrity(&integrity,&response.body)) {
            return Err("NetworkError: Subresource integrity check failed".into());
        }
        Ok(response)
    }

    fn follow_redirects(
        &self, mut req: HttpRequest, script: Option<crate::web_request::Policy<'_>>,
    ) -> Result<HttpResponse, String> {
        let start = Instant::now();

        if !is_valid_header_name(&req.method) || !is_valid_header_value(&self.user_agent) {
            return Err("Invalid HTTP method or user agent".into());
        }
        // Validate custom request headers against CRLF injection
        for (k, v) in &req.headers {
            if !is_valid_header_name(k) || !is_valid_header_value(v) {
                return Err(format!("Blocked invalid/CRLF HTTP request header '{k}'"));
            }
        }

        if req.no_cors {
            if !matches!(req.method.as_str(), "GET" | "HEAD" | "POST") || req.redirect != RedirectMode::Follow {
                return Err("Invalid no-cors request".into());
            }
            req.headers.retain(|(name, value)| crate::web_request::simple_header(name, value));
        }
        let mut opaque = false;
        let mut origin_tainted = false;
        let mut crossed_origin = false;
        let mut timing_failed = false;
        let mut redirect_tainted = false;
        let mut fetch_start = 0.;
        let mut referrer = req.initiator_url.clone();
        let mut referrer_policy = req.referrer_policy.unwrap_or(self.referrer_policy);
        for redirects in 0..=self.max_redirects {
            // Automatic HSTS upgrade (`http://` -> `https://`)
            if req.url.scheme == "http" && self.hsts.should_upgrade_to_https(&req.url.host) {
                req.url.scheme = String::from("https");
                if req.url.port == Some(80) {
                    req.url.port = None;
                }
            }

            if let Some(policy) = &req.resource {
                policy.check(&req)?;
                origin_tainted |= policy.cors.is_none()
                    && req.url.scheme != "data"
                    && req.initiator_url.as_ref().is_some_and(|page| !page.same_origin(&req.url));
            }
            if let Some(policy) = &script {
                policy.check_url(&req.url)?;
                opaque |= req.no_cors && policy.cross_origin(&req.url);
            }
            if let Some(policy) = &req.embedding && !policy.allows(&req.url) {
                return Err("SecurityError: frame navigation is blocked".into());
            }
            if req.same_origin_only && !req.initiator_url.as_ref().is_some_and(|page| page.same_origin(&req.url)) {
                return Err("SecurityError: cross-origin request in same-origin mode".into());
            }
            referrer = referrer.and_then(|url| referrer_policy.apply(&url, &req.url));
            req.referrer = referrer.clone();
            match req.url.scheme.as_str() {
                "data" => return decode_data_url(&req.url, start.elapsed().as_millis() as u64),
                "file" if req.initiator_url.as_ref().is_some_and(|u| !u.allows_navigation_to(&req.url)) =>
                    return Err("SecurityError: page cannot load a local resource".into()),
                "file" => return load_sandboxed_file(&req.url, start.elapsed().as_millis() as u64),
                "http" | "https" => {}
                other => return Err(format!("Unsupported network scheme: {other}")),
            }

            if req.url.host.bytes().any(|b| b <= 32 || b == 127)
                || req.url.request_target().bytes().any(|b| b <= 32 || b == 127)
            {
                return Err("Invalid HTTP request target".into());
            }
            // COEP credentialless applies to no-CORS resources on every
            // hop. Cross-origin credentials cannot reappear after redirects.
            let omit = self.embedder_policy == crate::EmbedderPolicy::Credentialless
                && (origin_tainted || opaque);
            let anonymous;
            let client = if omit {
                req.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("authorization")
                    && !k.eq_ignore_ascii_case("cookie"));
                let jar = self.cookies.without_cookies();
                anonymous = Self {
                    cookies: req.initiator_url.as_ref().map_or_else(|| jar.clone(), |u| jar.for_top_level(u)),
                    ..self.clone()
                };
                &anonymous
            } else {
                self
            };
            let mut refused_retries = 0u8;
            let mut resp = loop {
                // A retry or redirect starts a fresh set of connection
                // samples. Only the final hop supplies transport metadata.
                let navigation = req.is_top_level_nav || req.embedding.is_some();
                let masked = !navigation && (timing_failed || crossed_origin
                    || req.initiator_url.as_ref().is_some_and(|u| !u.same_origin(&req.url)));
                // Navigations may describe their final document's transport
                // but must not expose redirects through another origin.
                let count = if navigation && crossed_origin { 0 } else { redirects as u32 };
                req.clock = crate::timing::Clock::new(start, fetch_start, count, masked);
                if masked && !timing_failed {
                    let readable = script.is_some() && !opaque && !origin_tainted
                        && !req.no_cors && !redirect_tainted;
                    req.clock.check_tao(redirect_tainted, readable);
                }
                let result = match &script {
                    Some(policy) => policy.send_hop(client, &req, start),
                    None => client.send_single(&req, start),
                };
                match result {
                    Ok(resp) => break resp,
                    // The peer disclaimed these streams with REFUSED_STREAM
                    // or GOAWAY. Retry only bodyless reads, before any
                    // response reached the consumer. Never replay an upload.
                    Err(err)
                        if refused_retries < 2
                            && matches!(req.method.as_str(), "GET" | "HEAD")
                            && req.body.is_none()
                            && !req.stream_body
                            && !req.progress.as_ref().is_some_and(|p| p.started())
                            && matches!(err.as_str(),
                                "HTTP/2 stream reset (7)" | "HTTP/2 connection draining") =>
                    {
                        refused_retries += 1;
                    }
                    Err(err) => return Err(err),
                }
            };

            if script.is_none() {
                req.clock.authorize_response(req.initiator_url.as_ref(), &mut resp);
            }
            // A later wildcard cannot repair a failed intermediate check.
            timing_failed |= resp.timing.masked;

            // Handle HTTP Redirects (`301`, `302`, `303`, `307`, `308`) with strict security checks
            if matches!(resp.status, 301 | 302 | 303 | 307 | 308) {
                if let Some(loc) = resp.header("location") {
                    match req.redirect {
                        RedirectMode::Error => return Err("Redirects are not allowed".into()),
                        RedirectMode::Manual => return Ok(resp.opaque(true)),
                        RedirectMode::Follow => {}
                    }
                    if req.stream_body && resp.status != 303 {
                        return Err("Fetch cannot replay a stream after redirect".into());
                    }
                    let next_url = Url::parse_web(loc, Some(&req.url))?;
                    if next_url.includes_credentials() {
                        return Err("SecurityError: Blocked redirect with URL credentials".into());
                    }
                    if let Some(next) = resp.header("referrer-policy").and_then(ReferrerPolicy::parse) {
                        referrer_policy = next;
                    }

                    // CRITICAL SECURITY: Network origins MUST NOT redirect to local/privileged schemes!
                    if !matches!(next_url.scheme.as_str(), "http" | "https") {
                        return Err(format!(
                            "SecurityError: Blocked redirect from {} to forbidden scheme '{}'",
                            req.url.scheme, next_url.scheme
                        ));
                    }

                    // Strip sensitive credentials if crossing origins
                    if !req.url.same_origin(&next_url) {
                        crossed_origin = true;
                        // Fetch redirect-taint changes the serialized origin
                        // to "null" when leaving an already foreign origin.
                        redirect_tainted |= req.initiator_url.as_ref()
                            .is_some_and(|origin| !origin.same_origin(&req.url));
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

                    if (resp.status == 303 && !matches!(req.method.as_str(), "GET" | "HEAD"))
                        || ((resp.status == 301 || resp.status == 302) && req.method == "POST")
                    {
                        req.method = String::from("GET");
                        req.body = None;
                        req.stream_body = false;
                        // Fetch §4.5: remove every request-body header when
                        // changing to GET. Body-preserving redirects skip this.
                        req.headers.retain(|(k, _)| {
                            !["content-encoding", "content-language", "content-location", "content-type"]
                                .iter().any(|name| k.eq_ignore_ascii_case(name))
                        });
                    }
                    req.url = next_url;
                    fetch_start = start.elapsed().as_secs_f64() * 1000.;
                    continue;
                }
            }

            if let Some(parent) = req.embedding.as_ref().and_then(|p| p.ancestors.last()) {
                self.embedder_policy.check(parent, &resp, true, true)?;
            }
            if (origin_tainted || opaque) && let Some(origin) = &req.initiator_url {
                self.embedder_policy.check(origin, &resp, false, !omit)?;
                if origin_tainted && let Some(resource) = &req.resource {
                    crate::resource::check_opaque(&resp, resource.kind)?;
                }
            }
            if opaque {
                return Ok(resp.opaque(false));
            }
            resp.origin_tainted |= origin_tainted;
            return Ok(resp);
        }

        Err(String::from("Too many HTTP redirects"))
    }

}

pub(crate) fn decode_content(mut body: Vec<u8>, encodings: &str) -> Result<Vec<u8>, String> {
    if body.is_empty() {
        return Ok(body);
    }
    // Content-Encoding lists transformations in the order applied.
    for (i, coding) in encodings.rsplit(',').map(str::trim).enumerate() {
        if i >= 8 {
            return Err("Too many HTTP content encodings".into());
        }
        body = match coding {
            "" | "identity" => continue,
            "gzip" | "x-gzip" => deflate::decompress_gzip(&body)?,
            "deflate" => deflate::decompress_http_deflate(&body)?,
            "br" => crate::brotli::decompress(&body, MAX_RESPONSE_BODY_BYTES)?,
            _ => return Err("Unsupported HTTP content encoding".into()),
        };
    }
    Ok(body)
}

#[test]
fn stacked_content_encodings_are_reversed_and_validated() {
    let data = vec![
        120, 156, 147, 159, 207, 250, 163, 119, 74, 222, 61, 151, 208, 182, 105, 10, 57, 249,
        166, 221, 201, 91, 29, 216, 66, 110, 107, 50, 0, 0, 144, 218, 10, 79,
    ];
    assert_eq!(decode_content(data, "br, deflate").unwrap(), b"hello world ".repeat(120));
    assert!(decode_content(vec![1], "br").is_err());
    assert!(decode_content(vec![1], "not-gzip").is_err());
    assert!(decode_content(vec![], "br").unwrap().is_empty());
}

fn decode_data_url(url: &Url, duration_ms: u64) -> Result<HttpResponse, String> {
    let payload = url.opaque.as_deref().unwrap_or("");
    let (meta, data) = payload
        .split_once(',')
        .ok_or_else(|| String::from("Invalid data: URL (missing comma)"))?;
    let meta_trimmed = meta.trim();
    let (mime, is_base64) = match meta_trimmed.rsplit_once(';') {
        Some((head, tail)) if tail.trim().eq_ignore_ascii_case("base64") => (head.trim(), true),
        _ if meta_trimmed.eq_ignore_ascii_case(";base64") => ("", true),
        _ => (meta_trimmed, false),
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
        encoded_body_size: body.len(),
        body,
        duration_ms,
        timing: Default::default(),
        from_cache: false,
        origin_tainted: false,
        version: None,
        tls_info: None,
        csp: None,
        nosniff: false,
    })
}

/// Loads local `file://` URLs strictly confined within the current working directory.
fn load_sandboxed_file(url: &Url, duration_ms: u64) -> Result<HttpResponse, String> {
    if !url.host.is_empty() {
        return Err("Remote file hosts are not allowed".into());
    }
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;

    let decoded_bytes = percent_decode(&url.path);
    let decoded = std::str::from_utf8(&decoded_bytes)
        .map_err(|_| "Access blocked: invalid file path".to_owned())?;
    let clean = Path::new(decoded.strip_prefix('/').unwrap_or(decoded));
    let body = ferrum_platform::files::read_public(&cwd, clean, MAX_RESPONSE_BODY_BYTES)
        .map_err(|err| match err.kind() {
            std::io::ErrorKind::FileTooLarge => "Local file exceeds 64 MiB safety cap".to_owned(),
            _ => "Access blocked or local file unavailable".to_owned(),
        })?;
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
        "apng" => "image/apng",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        _ => "text/plain; charset=utf-8",
    };

    Ok(HttpResponse {
        final_url: url.clone(),
        status: 200,
        reason: String::from("OK"),
        headers: vec![(String::from("Content-Type"), mime.to_string())],
        encoded_body_size: body.len(),
        body,
        duration_ms,
        timing: Default::default(),
        from_cache: false,
        origin_tainted: false,
        version: None,
        tls_info: None,
        csp: None,
        nosniff: false,
    })
}

#[test]
fn cache_control_no_store_scans_repeated_fields() {
    let field = |name: &str, value: &str| (name.to_owned(), value.to_owned());
    assert!(cache_control_no_store(&[
        field("Cache-Control", "private"),
        field("cache-control", "no-store"),
    ]));
    assert!(cache_control_no_store(&[field(
        "Cache-Control",
        "private, max-age=0, no-store",
    )]));
    assert!(!cache_control_no_store(&[
        field("Cache-Control", "private"),
        field("Cache-Control", "no-cache"),
    ]));
    assert!(!cache_control_no_store(&[]));
}

#[test]
fn data_url_handles_whitespace_and_base64_params() {
    let u = Url::parse("data:image/png; charset=utf-8; BASE64 ,\nSGVs\r\nbG8=").unwrap();
    let resp = decode_data_url(&u, 0).unwrap();
    assert_eq!(resp.content_type(), Some("image/png; charset=utf-8"));
    assert_eq!(resp.body, b"Hello");

    let u2 = Url::parse("data:image/webp; base64,SGk=").unwrap();
    let resp2 = decode_data_url(&u2, 0).unwrap();
    assert_eq!(resp2.content_type(), Some("image/webp"));
    assert_eq!(resp2.body, b"Hi");
}
