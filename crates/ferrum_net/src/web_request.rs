//! Network policy shared by fetch and XMLHttpRequest. Checked at each redirect.
use crate::{CspPolicy, HttpClient, HttpRequest, HttpResponse, Url};
use std::time::Instant;
pub(crate) mod preflight;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Credentials {
    Omit,
    SameOrigin,
    Include,
}

pub fn is_forbidden_script_header(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with("proxy-")
        || name.starts_with("sec-")
        || matches!(
            name.as_str(),
            "accept-charset"
                | "accept-encoding"
                | "access-control-request-headers"
                | "access-control-request-method"
                | "connection"
                | "content-length"
                | "cookie"
                | "cookie2"
                | "set-cookie"
                | "set-cookie2"
                | "available-dictionary"
                | "dictionary-id"
                | "date"
                | "dnt"
                | "expect"
                | "host"
                | "keep-alive"
                | "origin"
                | "permissions-policy"
                | "referer"
                | "te"
                | "trailer"
                | "transfer-encoding"
                | "upgrade"
                | "via"
                | "user-agent"
        )
}

/// Fetch tests method override headers token by token. Quoted commas
/// are data, not method separators. User-Agent may exist in a Headers
/// object, but only the browser chooses the actual on-wire User-Agent.
pub fn forbidden_request_header(name: &str, value: &str) -> bool {
    if name.eq_ignore_ascii_case("user-agent") || name.eq_ignore_ascii_case("set-cookie2") {
        return false;
    }
    if is_forbidden_script_header(name) {
        return true;
    }
    if !matches!(
        name.to_ascii_lowercase().as_str(),
        "x-http-method" | "x-http-method-override" | "x-method-override"
    ) {
        return false;
    }
    let (mut quoted, mut escape, mut at) = (false, false, 0);
    for (i, b) in value.bytes().chain([b',']).enumerate() {
        if escape {
            escape = false;
            continue;
        }
        match b {
            b'"' => quoted = !quoted,
            b'\\' if quoted => escape = true,
            b',' if !quoted => {
                if matches!(
                    value[at..i]
                        .trim_matches([' ', '\t'])
                        .to_ascii_uppercase()
                        .as_str(),
                    "CONNECT" | "TRACE" | "TRACK"
                ) {
                    return true;
                }
                at = i + 1;
            }
            _ => {}
        }
    }
    false
}
pub(crate) fn blocked_on_wire(name: &str, value: &str) -> bool {
    is_forbidden_script_header(name) || forbidden_request_header(name, value)
}
pub fn simple_header(name: &str, value: &str) -> bool {
    if value.chars().count() > 128 {
        return false;
    }
    let unsafe_byte = |c: u8| matches!(c,0..=8|10..=31|127|b'"'|b'('|b')'|b':'|b'<'|b'>'|b'?'|b'@'|b'['|b'\\'|b']'|b'{'|b'}'|96);
    match name.to_ascii_lowercase().as_str() {
        "accept" => !value.bytes().any(unsafe_byte),
        "accept-language" | "content-language" => value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" *,-.;=".contains(&b)),
        "content-type" => {
            !value.bytes().any(unsafe_byte)
                && matches!(
                    value
                        .split(';')
                        .next()
                        .unwrap_or_default()
                        .trim()
                        .to_ascii_lowercase()
                        .as_str(),
                    "text/plain" | "multipart/form-data" | "application/x-www-form-urlencoded"
                )
        }
        _ => false,
    }
}

// A single explicit-start byte range is CORS-safelisted but is not
// a no-CORS-safelisted request header. Keep the two lists separate.
fn simple_range(value: &str) -> bool {
    if value.chars().count() > 128 {
        return false;
    }
    let Some((unit, span)) = value.split_once('=') else {
        return false;
    };
    let Some((start, end)) = span.split_once('-') else {
        return false;
    };
    if !unit.eq_ignore_ascii_case("bytes")
        || !start.bytes().chain(end.bytes()).all(|b| b.is_ascii_digit())
    {
        return false;
    }
    let Ok(a) = start.parse::<u64>() else {
        return false;
    };
    end.is_empty() || end.parse::<u64>().is_ok_and(|b| b >= a)
}

pub(super) struct Policy<'a> {
    pub origin: &'a Url,
    pub csp: Option<&'a CspPolicy>,
    pub credentials: Credentials,
    pub destination: Destination<'a>,
}

#[derive(Clone, Copy)]
pub(super) enum Destination<'a> {
    Connect,
    Resource,
    Font,
    Module(Option<&'a str>),
}

fn tokens<'a>(resp: &'a HttpResponse, name: &'a str) -> impl Iterator<Item = &'a str> {
    resp.headers
        .iter()
        .filter(move |(k, _)| k.eq_ignore_ascii_case(name))
        .flat_map(|(_, v)| v.split(',').map(str::trim))
}

impl Policy<'_> {
    pub(super) fn cross_origin(&self, target: &Url) -> bool {
        matches!(target.scheme.as_str(), "http" | "https") && !self.origin.same_origin(target)
    }
    pub(crate) fn origin_value(&self) -> String {
        if matches!(self.origin.scheme.as_str(), "http" | "https") {
            self.origin.origin()
        } else {
            "null".into()
        }
    }
    pub(crate) fn check_cors(&self, resp: &HttpResponse) -> Result<(), String> {
        if !self.cross_origin(&resp.final_url) {
            return Ok(());
        }
        let mut origins = tokens(resp, "access-control-allow-origin");
        let first = origins.next().unwrap_or_default();
        let include = self.credentials == Credentials::Include;
        if origins.next().is_some()
            || !(first == self.origin_value() || (first == "*" && !include))
            || (include && resp.header("access-control-allow-credentials") != Some("true"))
        {
            return Err("CORS: origin not allowed by server".into());
        }
        Ok(())
    }
    pub fn filter_response(&self, resp: &mut HttpResponse) -> Result<(), String> {
        self.check_cors(resp)?;
        let cross = self.cross_origin(&resp.final_url);
        let exposed: Vec<_> = tokens(resp, "access-control-expose-headers")
            .map(str::to_ascii_lowercase)
            .collect();
        let all = (!cross)
            || (self.credentials != Credentials::Include && exposed.iter().any(|k| k == "*"));
        resp.headers.retain(|(key, _)| {
            let k = key.to_ascii_lowercase();
            !matches!(k.as_str(), "set-cookie" | "set-cookie2")
                && (all
                    || matches!(
                        k.as_str(),
                        "cache-control"
                            | "content-language"
                            | "content-length"
                            | "content-type"
                            | "expires"
                            | "last-modified"
                            | "pragma"
                    )
                    || exposed.contains(&k))
        });
        Ok(())
    }
    pub fn check_url(&self, url: &Url) -> Result<(), String> {
        if !matches!(url.scheme.as_str(), "http" | "https" | "data")
            && !(url.scheme == "file" && self.origin.scheme == "file")
        {
            return Err("SecurityError: forbidden request scheme".into());
        }
        if crate::resource::mixed_content(self.origin, url) {
            return Err("SecurityError: insecure active content".into());
        }
        if let Some(policy) = self.csp {
            match self.destination {
                Destination::Connect if !policy.allows_url("connect-src", self.origin, url) => {
                    return Err("SecurityError: blocked by CSP connect-src".into());
                }
                Destination::Font if !policy.allows_url("font-src", self.origin, url) => {
                    return Err("SecurityError: blocked by CSP font-src".into());
                }
                Destination::Module(nonce)
                    if !policy.allows_script_url_with_nonce(self.origin, url, nonce) =>
                {
                    return Err("SecurityError: blocked by CSP script-src".into());
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub fn send_hop(
        &self,
        client: &HttpClient,
        req: &HttpRequest,
        start: Instant,
    ) -> Result<HttpResponse, String> {
        let cross = self.cross_origin(&req.url);
        let anonymous = || {
            let mut client = client.clone();
            client.cookies = client.cookies.without_cookies();
            client
        };
        let mut actual = req.clone();
        // Only the network policy identifies the destination for fonts and
        // modules. Scripts cannot set Sec-Fetch-Dest on their own requests.
        match self.destination {
            Destination::Font => actual
                .headers
                .push(("Sec-Fetch-Dest".into(), "font".into())),
            Destination::Module(_) => actual
                .headers
                .push(("Sec-Fetch-Dest".into(), "script".into())),
            _ => {}
        }
        if (cross && !req.no_cors) || !matches!(req.method.as_str(), "GET" | "HEAD") {
            actual.headers.push(("Origin".into(), self.origin_value()));
        }
        if cross && !req.no_cors {
            self.preflight(client, req, start)?;
        }
        let result = if self.credentials == Credentials::Omit
            || (cross && self.credentials == Credentials::SameOrigin)
        {
            anonymous().send_single(&actual, start)
        } else {
            client.send_single(&actual, start)
        };
        let forget = || {
            if cross && !req.no_cors {
                client.cache.preflight.forget(client, req, self)
            }
        };
        let mut resp = result.inspect_err(|_| forget())?;
        req.clock.authorize_response(Some(self.origin), &mut resp);
        // HttpClient follows redirects internally, keeping the taint flag
        // even on a redirect back to the page's origin. It returns only a
        // filtered opaque result to a no-cors caller.
        if req.no_cors && cross {
            return Ok(resp);
        }
        self.check_cors(&resp).inspect_err(|_| forget())?;
        // The internal resource loader needs Content-Range and validators.
        // Restrict script-visible response headers only after CORS succeeded.
        if !matches!(self.destination, Destination::Resource)
            && (!matches!(resp.status, 301 | 302 | 303 | 307 | 308)
                || resp.header("location").is_none())
        {
            self.filter_response(&mut resp)?;
        }
        Ok(resp)
    }
}

#[test]
fn simple_ranges_are_not_no_cors_headers() {
    for value in ["bytes=0-", "bytes=123-123", "BYTES=0-9"] {
        assert!(simple_range(value));
        assert!(!simple_header("range", value));
    }
    for value in [
        "bytes=-20",
        "bytes=3-2",
        "bytes=+1-2",
        "bytes=1-2,3-4",
        "bytes= 1-2",
        "items=0-1",
    ] {
        assert!(!simple_range(value));
    }
}
