//! Server side of a tab's network capability. A renderer never receives a
//! socket, profile paths, the cookie database or a prepared HTTP request.
//! Each top-level navigation replaces the entire document authorization.
//! Even a late reply to a previous document cannot change its successor.
mod realtime;
mod wire;
pub(crate) use realtime::RemoteConnection;
pub use realtime::Sockets;

use crate::web_request::{Destination, Policy};
use crate::{
    Credentials, CspPolicy, HttpCache, HttpClient, HttpRequest, HttpResponse, HttpVersion, Url,
    extract_attachment_filename,
};
use ferrum_platform::ipc::{self, Peer, Service, Wire};
use ferrum_platform::{wire_enum, wire_fields};
use std::sync::{Arc, Mutex};

const DENIED: &str = "SecurityError: request outside this document";
const DISCONNECTED: &str = "NetworkError: browser connection lost";
type Reply = Result<HttpResponse, String>;

#[derive(Clone)]
pub struct Renderer {
    pub peer: Peer,
    pub document: u64,
    data_worker_creator: Option<Url>,
}
impl std::fmt::Debug for Renderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Renderer")
            .field("document", &self.document)
            .finish_non_exhaustive()
    }
}
impl HttpClient {
    pub fn for_renderer(peer: Peer) -> Self {
        let mut client = Self::new();
        client.renderer = Some(Renderer { peer, document: 0, data_worker_creator: None });
        client.cookies.renderer = client.renderer.clone();
        client
    }
    /// A data: worker inherits policy from its creator but uses an opaque
    /// origin and has no access to the creator's cookies or response cache.
    pub fn isolate_data_worker(&mut self, creator: &Url) {
        self.cookies = crate::CookieJar::new();
        self.cache = HttpCache::new();
        self.cache_tab = None;
        if let Some(renderer) = &mut self.renderer {
            renderer.data_worker_creator = Some(creator.clone());
        }
    }
    pub fn set_document_id(&mut self, document: u64) {
        if let Some(c) = &mut self.renderer {
            c.document = document;
        }
        if let Some(c) = &mut self.cookies.renderer {
            c.document = document;
        }
    }
}
enum Mode {
    Element,
    Connect(Credentials, Option<CspPolicy>, bool),
    Font(Option<CspPolicy>),
    Module(Option<CspPolicy>, Option<String>, Credentials),
    DataWorkerModule(Url),
}
wire_enum!(Mode {0=>Element,1=>Connect(credentials,csp,streaming),2=>Font(csp),3=>Module(csp,nonce,credentials),4=>DataWorkerModule(creator)});
struct Request {
    document: u64,
    anonymous: bool,
    req: HttpRequest,
    mode: Mode,
}
wire_fields!(Request {
    document,
    anonymous,
    req,
    mode
});
impl Renderer {
    pub(crate) fn send(
        &self,
        client: &HttpClient,
        mut req: HttpRequest,
        policy: Option<Policy<'_>>,
    ) -> Reply {
        let progress = req.progress.take().map(|download| {
            Arc::new(move |bytes: &[u8]| {
                crate::ResponsePart::decode(bytes).is_ok_and(|part| (download.receive)(part))
            }) as ipc::Progress
        });
        let mode = if let Some(p) = policy {
            req.initiator_url = Some(p.origin.clone());
            match p.destination {
                Destination::Connect => Mode::Connect(p.credentials, p.csp.cloned(), progress.is_some()),
                Destination::Font => Mode::Font(p.csp.cloned()),
                Destination::Module(nonce) => {
                    Mode::Module(p.csp.cloned(), nonce.map(str::to_owned), p.credentials)
                }
                Destination::Resource => return Err(DENIED.into()),
            }
        } else if let Some(creator) = &self.data_worker_creator {
            Mode::DataWorkerModule(creator.clone())
        } else {
            Mode::Element
        };
        req.referrer_policy.get_or_insert(client.referrer_policy);
        let lifetime = client.request_lifetime(&req).cloned();
        self.peer
            .request_with_options(
                Service::Http,
                &Request {
                    document: self.document,
                    anonymous: client.cookies.renderer.is_none(),
                    req,
                    mode,
                },
                ipc::RequestOptions { progress, lifetime },
            )
            .map_err(|_| DISCONNECTED.to_owned())?
    }
    pub(crate) fn cookie(&self, url: &Url, change: Option<String>) -> Option<String> {
        self.peer
            .request(Service::Cookie, &(self.document, url.clone(), change))
            .ok()
            .flatten()
    }
}

#[derive(Debug, Clone, Default)]
pub struct Transport {
    pub tls: Option<String>,
    pub version: Option<HttpVersion>,
    pub from_cache: bool,
    pub csp: bool,
}
pub struct Attachment {
    pub url: Url,
    pub filename: String,
    pub data: Vec<u8>,
}
struct Context {
    top: Url,
    main: Option<HttpRequest>,
    // Keep the server's fields in the browser. Device access cannot be
    // authorized by a permission assertion from the sandbox.
    top_permissions: Option<Vec<String>>,
    sources: Vec<(Url, Option<CspPolicy>, crate::EmbedderPolicy)>,
    transport: Transport,
    attachment: Option<Attachment>,
}
impl Context {
    fn embedder(&self, origin: &Url) -> crate::EmbedderPolicy {
        self.sources
            .iter()
            .find(|(url, _, _)| same_document_origin(url, origin))
            .map(|(_, _, p)| *p)
            .unwrap_or_default()
    }
    fn source(&self, origin: &Url) -> Option<&Option<CspPolicy>> {
        self.sources
            .iter()
            .find(|(page, _, _)| same_document_origin(page, origin))
            .map(|(_, c, _)| c)
    }
}
fn same_document_origin(a: &Url, b: &Url) -> bool {
    if matches!(a.scheme.as_str(), "http" | "https") {
        a.same_origin(b)
    } else {
        a == b
    }
}
#[derive(Clone)]
pub struct Network {
    tab: u32,
    pub document: u64,
    client: HttpClient,
    /// RAM-only cache for opaque/anonymous documents in this top-level
    /// document. Isolated from the persistent site cache, but still shared
    /// between repeated requests of the same document instead of being
    /// discarded after every fetch.
    anonymous_cache: HttpCache,
    ctx: Arc<Mutex<Context>>,
}
impl Network {
    /// Called only after the browser has approved a top-level navigation.
    /// The URL of a view-source request is distinct from the visible URL.
    pub fn new(
        client: HttpClient,
        tab: u32,
        document: u64,
        top: Url,
        main: Option<HttpRequest>,
    ) -> Self {
        let sources = if main.is_none() {
            vec![(top.clone(), None, crate::EmbedderPolicy::default())]
        } else {
            vec![]
        };
        Self {
            tab,
            document,
            client,
            anonymous_cache: HttpCache::new(),
            ctx: Arc::new(Mutex::new(Context {
                top,
                main,
                top_permissions: None,
                sources,
                transport: Transport::default(),
                attachment: None,
            })),
        }
    }
    /// Registers the broker-verified inherited HTTP(S) origin of an unsandboxed
    /// `about:blank` document so same-origin script fetches and storage succeed.
    pub fn allow_inherited_origin(&self, origin: &Url) {
        let mut ctx = self.context();
        if ctx.top.scheme == "about"
            && ctx.top.opaque.as_deref() == Some("blank")
            && matches!(origin.scheme.as_str(), "http" | "https")
            && ctx.source(origin).is_none()
        {
            ctx.sources
                .push((origin.clone(), None, crate::EmbedderPolicy::default()));
        }
    }
    fn context(&self) -> std::sync::MutexGuard<'_, Context> {
        self.ctx.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn top(&self) -> Url {
        self.context().top.clone()
    }
    /// Only populated for the response to the authorized top-level request.
    pub fn top_permissions(&self) -> Option<(Url, Vec<String>)> {
        let ctx = self.context();
        Some((ctx.top.clone(), ctx.top_permissions.clone()?))
    }
    pub fn transport(&self) -> Transport {
        self.context().transport.clone()
    }
    pub fn attachment(&self) -> Option<Attachment> {
        self.context().attachment.take()
    }
    pub fn permits(&self, url: &Url) -> bool {
        self.context().source(url).is_some()
    }
    pub fn permits_form(&self, target: &Url) -> bool {
        let ctx = self.context();
        ctx.source(&ctx.top).is_some_and(|policy| {
            policy.as_ref().is_none_or(|csp| {
                !csp.has_directive("form-action") || csp.allows_url("form-action", &ctx.top, target)
            })
        })
    }
    pub fn permits_origin(&self, origin: &str) -> bool {
        self.context().sources.iter().any(|(url, _, _)| {
            matches!(url.scheme.as_str(), "https" | "http") && url.origin() == origin
        })
    }
    fn client_for(&self, anonymous: bool) -> HttpClient {
        let mut client = self.client.clone();
        if anonymous {
            client.cookies = self
                .client
                .cookies
                .without_cookies()
                .for_top_level(&self.top());
            client.cache = self.anonymous_cache.clone();
            client.cache_tab = None;
        } else {
            client.cookies = client.cookies.for_top_level(&self.top());
            client.cache_tab = Some(self.tab);
        }
        client
    }
    pub fn cookie(&self, bytes: &[u8]) -> ipc::Result<Vec<u8>> {
        let (document, url, change) = <(u64, Url, Option<String>)>::decode(bytes)?;
        let reply = if document != self.document || !self.permits(&url) {
            None
        } else {
            let jar = self.client.cookies.for_top_level(&self.top());
            match change {
                None => Some(jar.cookie_header_for_js(&url)),
                Some(v) => jar.store_from_js(&url, &v).then(String::new),
            }
        };
        reply.encode()
    }
    pub fn fetch(&self, bytes: &[u8]) -> Reply {
        self.fetch_impl(bytes, None)
    }
    pub fn with_request_lifetime(mut self, document: std::sync::Weak<()>, request: std::sync::Weak<()>) -> Self {
        self.client = self.client.with_request_lifetime(request);
        self.client.resolver.document = Some(document);
        self
    }
    pub fn fetch_streaming(&self, bytes: &[u8], receive: crate::ResponseReceiver) -> Reply {
        self.fetch_impl(bytes, Some(receive))
    }
    fn fetch_impl(&self, bytes: &[u8], receive: Option<crate::ResponseReceiver>) -> Reply {
        let r = Request::decode(bytes).map_err(|_| DENIED)?;
        if r.document != self.document
            || !matches!(r.req.url.scheme.as_str(), "http" | "https" | "file")
        {
            return Err(DENIED.into());
        }
        let mut req = r.req;
        if req
            .headers
            .iter()
            .any(|(k,v)| crate::web_request::blocked_on_wire(k,v))
            || matches!(
                req.method.to_ascii_uppercase().as_str(),
                "CONNECT" | "TRACE" | "TRACK"
            )
        {
            return Err(DENIED.into());
        }
        let element = matches!(r.mode, Mode::Element | Mode::DataWorkerModule(_));
        if element
            && req.headers.iter().any(|(name, _)| {
                !matches!(
                    name.to_ascii_lowercase().as_str(),
                    "content-type" | "range" | "accept"
                )
            })
        {
            return Err(DENIED.into());
        }
        if req.is_top_level_nav {
            if !matches!(r.mode, Mode::Element)
                || req.embedding.is_some()
                || req.resource.is_some()
                || r.anonymous
                || !matches!(req.method.as_str(), "GET" | "POST")
            {
                return Err(DENIED.into());
            }
            {
                let mut ctx = self.context();
                if ctx.main.as_ref().map(|approved| &approved.url) != Some(&req.url) {
                    return Err(DENIED.into());
                }
                // Only a one-use URL handle comes from the sandbox. The
                // method, body, initiator and history cache key stay here.
                req = ctx.main.take().ok_or(DENIED)?;
            }
            if let Some((id, _, _)) = &mut req.history_entry {
                *id = self.tab;
            }
            let mut resp = self.client.send(req)?;
            let mut ctx = self.context();
            if ctx.top.scheme != "view-source" {
                ctx.top = resp.final_url.clone();
                ctx.sources.push((
                    resp.final_url.clone(),
                    resp.csp.clone(),
                    crate::EmbedderPolicy::from_response(&resp),
                ));
                ctx.transport = Transport {
                    version: resp.version,
                    tls: resp.tls_info.clone(),
                    from_cache: resp.from_cache,
                    csp: resp.csp.is_some(),
                };
                if (200..300).contains(&resp.status)
                    && !matches!(resp.status, 204 | 205)
                    && !resp.csp.as_ref().is_some_and(|p| p.has_directive("sandbox"))
                    && resp.header("content-disposition").is_none()
                {
                    ctx.top_permissions = Some(
                        resp.headers.iter()
                            .filter(|(key, _)| key.eq_ignore_ascii_case("Permissions-Policy"))
                            .map(|(_, value)| value.clone())
                            .collect(),
                    );
                }
                // Save only the actual response the browser received. The
                // renderer cannot submit bytes, a filename or a destination.
                if let Some(filename) = resp
                    .header("content-disposition")
                    .and_then(|h| extract_attachment_filename(h, &resp.final_url))
                {
                    ctx.attachment = Some(Attachment {
                        url: resp.final_url.clone(),
                        filename,
                        data: std::mem::take(&mut resp.body),
                    });
                }
            } else {
                let top = ctx.top.clone();
                ctx.sources
                    .push((top, None, crate::EmbedderPolicy::default()));
            }
            return Ok(strip_private(resp));
        }
        let origin = req.initiator_url.clone().ok_or(DENIED)?;
        // The creator must be an authorized document. Only an anonymous
        // module GET is permitted here. Keep the opaque initiator for CORS
        // and never add the worker to the authorized document origins.
        let policy_origin = if let Mode::DataWorkerModule(creator) = &r.mode {
            if !r.anonymous || req.embedding.is_some() || req.no_cors
                || !matches!(creator.scheme.as_str(), "http" | "https")
                || origin != Url::parse("data:,").map_err(|_| DENIED)?
                || !req.resource.as_ref().is_some_and(|p| {
                    p.kind == crate::ResourceKind::Script && p.cors == Some(Credentials::Omit)
                })
            {
                return Err(DENIED.into());
            }
            creator
        } else {
            &origin
        };
        let policy = self.context().source(policy_origin).ok_or(DENIED)?.clone();
        if matches!(r.mode, Mode::DataWorkerModule(_))
            && policy.as_ref().is_some_and(|p| !p.allows_url("worker-src", policy_origin, &origin))
        {
            return Err(DENIED.into());
        }
        if req.url.scheme == "file" && self.top().scheme != "file" {
            return Err(DENIED.into());
        }
        req.history_entry = None;
        let mut client = self.client_for(r.anonymous);
        client.embedder_policy = self.context().embedder(policy_origin);
        let frame = req.embedding.clone();
        if let Some(embed) = &mut req.embedding {
            if !element
                || embed.ancestors.is_empty()
                || embed.ancestors.len() > 3
                || !embed
                    .ancestors
                    .first()
                    .is_some_and(|u| same_document_origin(&self.top(), u))
                || !embed.ancestors.iter().all(|u| self.permits(u))
                || !matches!(req.method.as_str(), "GET" | "POST")
            {
                return Err(DENIED.into());
            }
            let parent = embed.ancestors.last().ok_or(DENIED)?;
            client.embedder_policy = self.context().embedder(parent);
            let csp = self.context().source(parent).ok_or(DENIED)?.clone();
            combine(&mut embed.parent_policy, csp);
        } else if element && (req.method != "GET" || req.body.is_some() || req.resource.is_none()) {
            return Err(DENIED.into());
        }
        // An opaque document cannot claim its container URL as the
        // recipient of a timing grant, including on an early streamed head.
        let hide_timing = r.anonymous && frame.is_none();
        let receive = receive.map(|send| {
            if !hide_timing {
                return send;
            }
            Arc::new(move |mut part| {
                if let crate::ResponsePart::Headers(response) = &mut part {
                    response.timing.mask();
                }
                send(part)
            }) as crate::ResponseReceiver
        });
        let mut resp = match r.mode {
            Mode::Element | Mode::DataWorkerModule(_) => {
                if let Some(resource) = &mut req.resource {
                    combine(&mut resource.csp, policy);
                }
                client.send(req)
            }
            Mode::Connect(credentials, mut csp, streaming) => {
                combine(&mut csp, policy);
                if streaming && let Some(receive) = receive {
                    client.send_for_script_streaming(req, &origin, csp.as_ref(), credentials, receive)
                } else {
                    client.send_for_script(req, &origin, csp.as_ref(), credentials)
                }
            }
            Mode::Font(mut csp) => {
                combine(&mut csp, policy);
                client.fetch_font(req.url, &origin, csp.as_ref())
            }
            Mode::Module(mut csp, nonce, credentials) => {
                combine(&mut csp, policy);
                client.fetch_module(
                    req.url,
                    &origin,
                    csp.as_ref(),
                    nonce.as_deref(),
                    credentials,
                    req.referrer_policy,
                )
            }
        }?;
        if hide_timing {
            resp.timing.mask();
        }
        if let Some(policy) = frame {
            if !policy.check_response(&resp)
                || resp
                    .header("content-disposition")
                    .is_some_and(|v| v.to_ascii_lowercase().contains("attachment"))
            {
                return Err(DENIED.into());
            }
            let mut ctx = self.context();
            if !r.anonymous && ctx.source(&resp.final_url).is_none() && ctx.sources.len() <= 64 {
                ctx.sources.push((
                    resp.final_url.clone(),
                    resp.csp.clone(),
                    crate::EmbedderPolicy::from_response(&resp),
                ));
            }
        }
        Ok(strip_private(resp))
    }
}
fn combine(slot: &mut Option<CspPolicy>, required: Option<CspPolicy>) {
    if let Some(policy) = required {
        if let Some(other) = slot {
            if other.raw != policy.raw
                && !other
                    .raw
                    .strip_prefix(&policy.raw)
                    .is_some_and(|rest| rest.starts_with(", "))
            {
                *other = CspPolicy::parse(&format!("{}, {}", policy.raw, other.raw));
            }
        } else {
            *slot = Some(policy);
        }
    }
}
fn strip_private(mut response: HttpResponse) -> HttpResponse {
    response.headers.retain(|(k, _)| {
        !k.eq_ignore_ascii_case("set-cookie") && !k.eq_ignore_ascii_case("set-cookie2")
    });
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::realtime::{Connection, Event, Kind, Request as LiveRequest, websocket_accept};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::time::{Duration, Instant};

    fn server(
        count: usize,
        f: impl Fn(usize, String, TcpStream) + Send + 'static,
    ) -> (Url, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let join = std::thread::spawn(move || {
            let start = Instant::now();
            for i in 0..count {
                let (c, _) = loop {
                    if let Ok(c) = listener.accept() {
                        break c;
                    }
                    assert!(start.elapsed() < Duration::from_secs(5));
                    std::thread::sleep(Duration::from_millis(2));
                };
                c.set_nonblocking(false).unwrap();
                c.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
                let mut r = BufReader::new(&c);
                let mut h = String::new();
                while !h.ends_with("\r\n\r\n") {
                    assert!(r.read_line(&mut h).unwrap() > 0);
                }
                f(i, h, c);
            }
        });
        (url, join)
    }

    fn pair(top: &Url, load: bool) -> (Network, HttpClient) {
        let net = Network::new(
            HttpClient::new(),
            2,
            7,
            top.clone(),
            load.then(|| HttpRequest::get(top.clone())),
        );
        let sockets = Mutex::new(Sockets::default());
        let local = net.clone();
        let peer = Peer::new(move |service, bytes| match service {
            Service::Http => local.fetch(&bytes).encode(),
            Service::Cookie => local.cookie(&bytes),
            Service::Socket => sockets.lock().unwrap().handle(&local, &bytes),
            _ => Err(ipc::invalid()),
        });
        let mut client = HttpClient::for_renderer(peer);
        client.set_document_id(7);
        (net, client)
    }

    #[test]
    fn top_permissions_come_only_from_the_main_response() {
        let (url, server) = server(2, |index, _, mut s| {
            let fields = if index == 0 {
                "Permissions-Policy: camera=()\r\npermissions-policy: gamepad=()"
            } else {
                "Permissions-Policy: gamepad=*"
            };
            write!(s, "HTTP/1.1 200 OK\r\nConnection: close\r\n{fields}\r\nContent-Length: 2\r\n\r\nok").unwrap();
        });
        let (net, client) = pair(&url, true);
        assert!(net.top_permissions().is_none());
        client.fetch_url(&url).unwrap();
        let policy = net.top_permissions().unwrap();
        assert_eq!(policy.0, url);
        assert_eq!(policy.1, ["camera=()", "gamepad=()"]);
        let req = HttpRequest::subresource_get(url.join("item").unwrap(), &url);
        client.send_for_script(req, &url, None, Credentials::SameOrigin).unwrap();
        assert_eq!(net.top_permissions(), Some(policy));
        server.join().unwrap();
    }

    #[test]
    fn http_only_cookies_never_cross_the_renderer_boundary() {
        let (url, server) = server(2, |index, headers, mut s| {
            if index == 0 {
                write!(s,"HTTP/1.1 200 OK\r\nConnection: close\r\nSet-Cookie: session=abc; HttpOnly; Path=/\r\nContent-Length: 2\r\nContent-Security-Policy: img-src 'none'\r\n\r\nok").unwrap();
            } else {
                assert!(headers.contains("session=abc"), "{headers}");
                assert!(headers.contains("theme=dark"), "{headers}");
                write!(
                    s,
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 2\r\n\r\nok"
                )
                .unwrap();
            }
        });
        let (net, mut client) = pair(&url, true);
        let response = client.fetch_url(&url).unwrap();
        assert!(net.transport().csp);
        assert_eq!(response.text(), "ok");
        assert!(response.header("Set-Cookie").is_none());
        assert_eq!(client.cookies.cookie_header_for_js(&url), "");
        assert!(!client.cookies.store_from_js(&url, "session=other; Path=/"));
        assert!(client.cookies.store_from_js(&url, "theme=dark; Path=/"));
        assert_eq!(client.cookies.cookie_header_for_js(&url), "theme=dark");
        let mut r = HttpRequest::subresource_get(url.clone(), &url);
        r.resource = Some(crate::ResourcePolicy::new(crate::ResourceKind::Image, None));
        assert!(
            client
                .send(r)
                .unwrap_err()
                .contains("Content Security Policy")
        );
        let r = HttpRequest::subresource_get(url.join("test").unwrap(), &url);
        let resp = client
            .send_for_script(r, &url, None, Credentials::SameOrigin)
            .unwrap();
        assert_eq!(resp.body, b"ok");
        server.join().unwrap();
        client.set_document_id(1);
        assert!(client.cookies.cookie_header_for_js(&url).is_empty());
        assert!(!client.cookies.store_from_js(&url, "theme=other"));
    }

    #[test]
    fn messages_cannot_choose_a_different_origin_or_local_file() {
        let origin = Url::parse("https://a.invalid/").unwrap();
        let unrelated = Url::parse("https://b.invalid/").unwrap();
        let (_, client) = pair(&origin, false);
        assert!(!client.cookies.store_from_js(&unrelated, "theme=red"));
        assert_eq!(client.fetch_url(&unrelated).unwrap_err(), DENIED);
        let other = HttpRequest::subresource_get(origin.clone(), &unrelated);
        assert_eq!(
            client
                .send_for_script(other, &unrelated, None, Credentials::Include)
                .unwrap_err(),
            DENIED
        );
        let file = Url::parse("file:///not-a-resource").unwrap();
        let sub = HttpRequest::subresource_get(file.clone(), &origin);
        assert_eq!(client.fetch_url(&file).unwrap_err(), DENIED);
        assert_eq!(
            client
                .send_for_script(sub, &origin, None, Credentials::Include)
                .unwrap_err(),
            DENIED
        );
        let mut r = HttpRequest::subresource_get(origin.clone(), &origin);
        r.headers.push(("Cookie".into(), "bogus=1".into()));
        assert_eq!(client.send(r).unwrap_err(), DENIED);
    }

    fn poll(conn: &Connection) -> Event {
        let start = Instant::now();
        loop {
            if let Some(e) = conn.poll() {
                return e;
            }
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    #[test]
    fn event_source_and_websocket_use_the_broker() {
        let (url, server) = server(2, |index, h, mut c| {
            if index == 0 {
                let key = h
                    .lines()
                    .find_map(|s| s.strip_prefix("Sec-WebSocket-Key: "))
                    .unwrap();
                write!(c,"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {}\r\n\r\n",websocket_accept(key)).unwrap();
                let mut data = [0u8; 8];
                c.read_exact(&mut data).unwrap();
                assert_eq!(&data[..2], &[130, 130]);
                assert_eq!([data[6] ^ data[2], data[7] ^ data[3]], [4, 5]);
                c.write_all(&[130, 2, 6, 7, 136, 2, 3, 232]).unwrap();
            } else {
                let data = "data: привет\nid: 3\n\n";
                write!(c,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",data.len(),data).unwrap();
            }
        });
        let (_, client) = pair(&url, false);
        let mut ws = url.clone();
        ws.scheme = "ws".into();
        let c = Connection::start(
            client.clone(),
            LiveRequest {
                url: ws,
                origin: url.clone(),
                csp: None,
                kind: Kind::WebSocket(vec![]),
            },
        )
        .unwrap();
        assert!(matches!(poll(&c), Event::Open { .. }));
        assert!(c.send(true, vec![4, 5]));
        assert!(matches!(poll(&c),Event::Binary(v) if v==[6,7]));
        assert!(matches!(poll(&c), Event::Closed { code: 1000, .. }));
        drop(c);
        let c = Connection::start(
            client,
            LiveRequest {
                url: url.clone(),
                origin: url,
                csp: None,
                kind: Kind::EventSource {
                    with_credentials: false,
                },
            },
        )
        .unwrap();
        assert!(matches!(poll(&c), Event::Open { .. }));
        assert!(matches!(poll(&c),Event::Message{data,id,..} if data=="привет"&&id=="3"));
        drop(c);
        server.join().unwrap();
    }

    #[test]
    fn data_worker_module_requires_authorized_creator_and_anonymous_cors() {
        let (asset, peer) = server(1, |_, headers, mut socket| {
            assert!(headers.to_ascii_lowercase().contains("origin: null"));
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/javascript\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").unwrap();
        });
        let creator = Url::parse("https://page.example/").unwrap();
        let opaque = Url::parse("data:,").unwrap();
        let (_, mut client) = pair(&creator, false);
        let mut req = HttpRequest::subresource_get(asset, &opaque);
        req.resource = Some(crate::ResourcePolicy::new(crate::ResourceKind::Script, None));
        client.isolate_data_worker(&creator);
        assert_eq!(client.send(req.clone()).unwrap_err(), DENIED);
        req.resource.as_mut().unwrap().cors = Some(Credentials::Include);
        assert_eq!(client.send(req.clone()).unwrap_err(), DENIED);
        req.resource.as_mut().unwrap().cors = Some(Credentials::Omit);
        let mut unauthorized = client.clone();
        unauthorized.isolate_data_worker(&Url::parse("https://elsewhere.example/").unwrap());
        assert_eq!(unauthorized.send(req.clone()).unwrap_err(), DENIED);
        // The module response has no Access-Control-Allow-Origin.
        assert!(client.send(req).is_err());
        peer.join().unwrap();
    }

    #[test]
    fn timing_grants_cross_ipc_without_removing_canvas_taint_or_opaque_filtering() {
        let (asset, peer) = server(3, |_, _, mut socket| {
            write!(socket, "HTTP/1.1 200 OK\r\nTiming-Allow-Origin: *\r\nAccess-Control-Allow-Origin: *\r\nContent-Type: text/javascript\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").unwrap();
        });
        let origin = Url::parse("http://page.example/").unwrap();
        let different = Url::parse("http://elsewhere.example/").unwrap();
        let (_, client) = pair(&origin, false);
        let request = HttpRequest::subresource_get(asset.clone(), &origin);
        let mut script = request.clone();
        script.resource = Some(crate::ResourcePolicy::new(
            crate::ResourceKind::Script,
            None,
        ));
        let resource = client.send(script).unwrap();
        assert!(resource.origin_tainted);
        assert_eq!(resource.body, b"ok");
        let exposure = resource.resource_timing_access(&origin, &asset).unwrap();
        assert!(!exposure.readable);
        assert_eq!(exposure.protocol, Some(HttpVersion::Http11));
        assert!(
            resource
                .resource_timing_access(&different, &asset)
                .is_none()
        );

        let mut opaque = request.clone();
        opaque.no_cors = true;
        let hidden = client
            .send_for_script(opaque, &origin, None, Credentials::Omit)
            .unwrap();
        assert!(hidden.body.is_empty() && hidden.headers.is_empty());
        assert_eq!(hidden.status, 0);
        assert_eq!(hidden.encoded_body_size, 0);
        assert!(hidden.version.is_none());
        assert_eq!(hidden.final_url.to_string(), "about:blank");
        assert!(
            !hidden
                .resource_timing_access(&origin, &asset)
                .unwrap()
                .readable
        );

        let cors = client
            .send_for_script(request, &origin, None, Credentials::Omit)
            .unwrap();
        assert!(cors.header("timing-allow-origin").is_none());
        assert!(
            cors.resource_timing_access(&origin, &asset)
                .unwrap()
                .readable
        );
        assert!(cors.timing.response_start.is_some());
        peer.join().unwrap();
    }

    #[test]
    fn streamed_headers_and_completion_use_same_timing_policy_for_sandbox() {
        let (asset, peer) = server(3, |i, _, mut socket| {
            let tao = if i == 2 {
                ""
            } else {
                "Timing-Allow-Origin: *\r\n"
            };
            write!(socket, "HTTP/1.1 200 OK\r\n{tao}Access-Control-Allow-Origin: *\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").unwrap();
        });
        let origin = Url::parse("http://page.example/").unwrap();
        let (net, _) = pair(&origin, false);
        for (anonymous, visible) in [(false, true), (true, false), (false, false)] {
            let request = Request {
                document: 7,
                anonymous,
                req: HttpRequest::subresource_get(asset.clone(), &origin),
                mode: Mode::Connect(Credentials::Omit, None, true),
            };
            let heads = Arc::new(Mutex::new(Vec::new()));
            let captured = heads.clone();
            let completion = net
                .fetch_streaming(
                    &request.encode().unwrap(),
                    Arc::new(move |part| {
                        if let crate::ResponsePart::Headers(header) = part {
                            captured.lock().unwrap().push(header);
                        }
                        true
                    }),
                )
                .unwrap();
            let mut heads = heads.lock().unwrap();
            assert_eq!(heads.len(), 1);
            for r in [heads.pop().unwrap(), completion] {
                assert!(r.header("timing-allow-origin").is_none());
                assert_eq!(r.timing.masked, !visible);
                assert_eq!(r.timing.response_start.is_some(), visible);
                assert_eq!(r.resource_timing_access(&origin, &asset).is_some(), visible);
            }
        }
        peer.join().unwrap();
    }

    #[test]
    fn opaque_renderer_requests_reuse_isolated_broker_cache() {
        let (url, server) = server(1, |_, _, mut s| {
            write!(
                s,
                "HTTP/1.1 200 OK\r\nCache-Control: max-age=600\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
            )
            .unwrap();
        });
        let (_, mut client) = pair(&url, false);
        // An opaque sandboxed frame loses the cookie bridge. Its requests
        // must still hit one document-scoped isolated cache, not bypass the
        // cache completely on every fetch.
        client.cookies = crate::CookieJar::new();
        let request = HttpRequest::subresource_get(url.clone(), &url);
        let first = client
            .send_for_script(request.clone(), &url, None, Credentials::SameOrigin)
            .unwrap();
        assert_eq!(first.body, b"ok");
        assert!(!first.from_cache);
        let second = client
            .send_for_script(request, &url, None, Credentials::SameOrigin)
            .unwrap();
        assert_eq!(second.body, b"ok");
        assert!(second.from_cache);
        server.join().unwrap();
    }
}
