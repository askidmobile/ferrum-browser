//! The Cache API copies the internal request/response data. It never calls
//! author-defined getters to discover a status, method or readable payload.
//! A key restored from disk is rebuilt as an unprivileged GET request.
use super::*;
use ferrum_net::{
    ReferrerPolicy, forbidden_request_header, is_valid_header_name, is_valid_header_value,
    is_valid_reason_phrase,
};
use ferrum_platform::wire_fields;

type Headers = Vec<(String, String)>;
#[derive(Clone)]
pub(crate) struct Key {
    url: Url,
    method: String,
    headers: Headers,
    credentials: Credentials,
    redirect: RedirectMode,
    cors: bool,
    same: bool,
    integrity: String,
    keepalive: bool,
    mode: ferrum_net::CacheMode,
    policy: Option<ReferrerPolicy>,
}
wire_fields!(Key {
    url,
    method,
    headers,
    credentials,
    redirect,
    cors,
    same,
    integrity,
    keepalive,
    mode,
    policy
});

#[derive(Clone)]
pub(crate) struct Reply {
    status: u16,
    reason: String,
    headers: Headers,
    url: String,
    ty: String,
    redirected: bool,
    pub(crate) bytes: Option<Vec<u8>>,
}
wire_fields!(Reply {
    status,
    reason,
    headers,
    url,
    ty,
    redirected,
    bytes
});

#[derive(Default)]
pub(crate) struct Options {
    pub ignore_search: bool,
    pub ignore_method: bool,
    pub ignore_vary: bool,
}
fn valid(list: &Headers, request: bool) -> bool {
    list.len() <= 1024
        && list.iter().all(|(name, value)| {
            is_valid_header_name(name)
                && is_valid_header_value(value)
                && if request {
                    !forbidden_request_header(name, value)
                } else {
                    !name.eq_ignore_ascii_case("set-cookie")
                        && !name.eq_ignore_ascii_case("set-cookie2")
                }
        })
}
fn header(list: &Headers, name: &str) -> Option<String> {
    let mut fields = list.iter().filter(|(k, _)| k.eq_ignore_ascii_case(name));
    let mut value = fields.next()?.1.clone();
    for (_, v) in fields {
        value.push_str(", ");
        value.push_str(v);
    }
    Some(value)
}
fn vary(list: &Headers) -> impl Iterator<Item = &str> {
    list.iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("vary"))
        .flat_map(|(_, v)| v.split(','))
        .map(str::trim)
        .filter(|v| !v.is_empty())
}
impl Key {
    pub(crate) fn parse(rt: &mut JsRuntime, input: &JsVal) -> Result<(Self, Option<ObjId>), JsVal> {
        let (req, credentials, signal) = if let Some((req, c, s, _)) = request_input(rt, input) {
            (req, c, Some(s))
        } else {
            let text = rt.checked_text(input)?;
            let url = Url::parse_web(&text, Some(&rt.document_base_url))
                .map_err(|_| rt.throw_str("TypeError: Invalid URL"))?;
            if url.includes_credentials() {
                return Err(rt.throw_str("TypeError: URL contains credentials"));
            }
            (
                HttpRequest::subresource_get(url, &rt.base_url),
                Credentials::SameOrigin,
                None,
            )
        };
        Ok((
            Self {
                url: req.url,
                method: req.method,
                headers: req.headers,
                credentials,
                redirect: req.redirect,
                cors: !req.no_cors,
                same: req.same_origin_only,
                integrity: req.integrity,
                keepalive: req.keepalive,
                mode: req.cache_mode,
                policy: req.referrer_policy,
            },
            signal,
        ))
    }
    pub(crate) fn valid(&self) -> bool {
        self.method == "GET"
            && matches!(self.url.scheme.as_str(), "http" | "https")
            && !self.url.includes_credentials()
            && valid(&self.headers, true)
            && (self.cors
                || self
                    .headers
                    .iter()
                    .all(|(k, v)| ferrum_net::simple_header(k, v)))
    }
    pub(crate) fn matches(&self, stored: &Key, r: &Reply, opts: &Options) -> bool {
        if !opts.ignore_method && self.method != "GET" {
            return false;
        }
        let (a, b) = (&self.url, &stored.url);
        if !a.same_origin(b) || a.path != b.path || !opts.ignore_search && a.query != b.query {
            return false;
        }
        opts.ignore_vary
            || vary(&r.headers).all(|name| {
                name != "*" && header(&self.headers, name) == header(&stored.headers, name)
            })
    }
    fn request(&self, rt: &JsRuntime) -> HttpRequest {
        let mut r = HttpRequest::subresource_get(self.url.clone(), &rt.base_url);
        r.headers = self.headers.clone();
        r.redirect = self.redirect;
        r.no_cors = !self.cors;
        r.same_origin_only = self.same;
        r.integrity = self.integrity.clone();
        r.keepalive = self.keepalive;
        r.cache_mode = self.mode;
        r.referrer_policy = self.policy;
        r
    }
    pub(crate) fn fetch(&self, rt: &mut JsRuntime, signal: Option<ObjId>) -> ObjId {
        let req = self.request(rt);
        requests::submit(rt, Ok((req, self.credentials, signal)))
    }
    pub(crate) fn restore(&self, rt: &mut JsRuntime) -> ResultVal {
        let mut req = self.request(rt);
        let signal = events::follow_signal(rt, None)?;
        let headers = pairs::headers(rt, &req.headers, Guard::Immutable);
        req.headers.clear();
        Ok(Body {
            kind: Kind::Request {
                req,
                credentials: self.credentials,
                signal,
            },
            headers,
            stream: None,
        }
        .allocate(rt))
    }
}
impl Reply {
    fn kind(&self) -> Option<&'static str> {
        [
            "default",
            "basic",
            "error",
            "opaque",
            "opaqueredirect",
            "cors",
        ]
        .into_iter()
        .find(|k| *k == self.ty)
    }
    pub(crate) fn valid(&self) -> bool {
        if !valid(&self.headers, false)
            || !is_valid_reason_phrase(&self.reason)
            || self.kind().is_none()
            || self.status == 206
            || vary(&self.headers).any(|k| k == "*")
        {
            return false;
        }
        if self.status == 0 {
            return matches!(self.ty.as_str(), "opaque" | "opaqueredirect" | "error")
                && self.bytes.is_none()
                && self.headers.is_empty()
                && self.reason.is_empty();
        }
        (200..=599).contains(&self.status)
            && matches!(self.ty.as_str(), "default" | "basic" | "cors")
            && (!matches!(self.status, 204 | 205 | 304) || self.bytes.is_none())
    }
    pub(crate) fn head(
        rt: &mut JsRuntime,
        v: &JsVal,
        from_add: bool,
    ) -> Result<(Self, Option<ObjId>), JsVal> {
        let Some(b) = receiver(rt, v) else {
            return Err(rt.throw_str("TypeError: Expected Response"));
        };
        let Kind::Response {
            status,
            reason,
            ty,
            url,
            redirected,
        } = b.kind
        else {
            return Err(rt.throw_str("TypeError: Expected Response"));
        };
        let out = Self {
            status,
            reason,
            ty: ty.into(),
            url,
            redirected,
            headers: header_list(rt, b.headers),
            bytes: None,
        };
        if !out.valid() || from_add && !(200..300).contains(&out.status) {
            return Err(rt.throw_str("TypeError: Cache cannot store this response"));
        }
        Ok((out, b.stream))
    }
    pub(crate) fn restore(self, rt: &mut JsRuntime) -> JsVal {
        let ty = self.kind().expect("validated cache entry");
        let headers = pairs::headers(rt, &self.headers, Guard::Immutable);
        let stream = self.bytes.map(|data| byte_stream::make(rt, Rc::new(data)));
        Body {
            kind: Kind::Response {
                status: self.status,
                reason: self.reason,
                ty,
                url: self.url,
                redirected: self.redirected,
            },
            headers,
            stream,
        }
        .allocate(rt)
    }
}
