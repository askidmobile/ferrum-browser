//! WHATWG URL parsing and resolution, shared by the network and the JavaScript URL API.
//! The network entry points reject controls and never retain user information.
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct Url {
    pub scheme: String,
    pub host: String,
    pub port: Option<u16>,
    pub path: String,
    pub query: Option<String>,
    pub fragment: Option<String>,
    /// Uninterpreted payload for browser-internal and opaque URLs.
    pub opaque: Option<String>,
    has_authority: bool,
    credentials: Option<Box<(String, String)>>,
}

impl Url {
    pub fn parse(raw: &str) -> Result<Self, String> {
        Self::navigation(raw, None)
    }

    pub fn join(&self, href: &str) -> Result<Self, String> {
        Self::navigation(href, Some(self))
    }

    pub fn parse_subresource(raw: &str) -> Result<Self, String> {
        Self::subresource(raw, None)
    }

    pub fn join_subresource(&self, href: &str) -> Result<Self, String> {
        Self::subresource(href, Some(self))
    }

    fn navigation(raw: &str, base: Option<&Self>) -> Result<Self, String> {
        let input = raw.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\r' | '\n'));
        if let Some((scheme, rest)) = split_scheme(input)
            && scheme == "data"
        {
            return Self::parse_data_scheme(rest);
        }
        if input.bytes().any(|b| b < 32 || b == 127) {
            return Err("URL contains forbidden control characters".into());
        }
        Self::parse_clean_navigation(input, base)
    }

    /// WHATWG URL §4.3 subresource URL parsing (`src`, `href`, CSS `url(...)`):
    /// strips ASCII tab & newline while still rejecting all other C0/DEL controls
    /// and stripping credentials.
    fn subresource(raw: &str, base: Option<&Self>) -> Result<Self, String> {
        let trimmed = raw.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\r' | '\n'));
        let cleaned;
        let input = if trimmed.contains(['\t', '\r', '\n']) {
            cleaned = trimmed.replace(['\t', '\r', '\n'], "");
            cleaned.as_str()
        } else {
            trimmed
        };
        if input.bytes().any(|b| b < 32 || b == 127) {
            return Err("URL contains forbidden control characters".into());
        }
        if let Some((scheme, rest)) = split_scheme(input)
            && scheme == "data"
        {
            return Self::parse_data_scheme(rest);
        }
        Self::parse_clean_navigation(input, base)
    }

    fn parse_data_scheme(rest: &str) -> Result<Self, String> {
        let cleaned;
        let body = if rest.contains(['\t', '\r', '\n']) {
            cleaned = rest.replace(['\t', '\r', '\n'], "");
            cleaned.as_str()
        } else {
            rest
        };
        if body.bytes().any(|b| b < 32 || b == 127) {
            return Err("URL contains forbidden control characters".into());
        }
        Ok(Self {
            scheme: String::from("data"),
            path: body.into(),
            fragment: None,
            opaque: Some(body.into()),
            ..Self::default()
        })
    }

    fn parse_clean_navigation(input: &str, base: Option<&Self>) -> Result<Self, String> {
        // Internal handlers need the original payload, e.g. an embedded SVG
        // with colors and fragment references or a nested view-source URL.
        if let Some((scheme, rest)) = split_scheme(input)
            && matches!(
                scheme.as_str(),
                "about" | "view-source" | "data" | "javascript"
            )
        {
            let (body, fragment) = if matches!(scheme.as_str(), "about" | "javascript") {
                split_at(rest, '#')
            } else {
                (rest, None)
            };
            return Ok(Self {
                scheme,
                path: body.into(),
                fragment: fragment.map(String::from),
                opaque: Some(body.into()),
                ..Self::default()
            });
        }
        let mut parsed = Self::resolve(input, base)?;
        parsed.clear_credentials();
        Ok(parsed)
    }

    /// URL Web API parsing. Credentials in this object belong to script.
    /// Navigation and requests must discard or reject them before use.
    pub fn parse_web(input: &str, base: Option<&Self>) -> Result<Self, String> {
        let trimmed = input.trim_matches(|c: char| c <= ' ');
        if trimmed.contains(['\n', '\r', '\t']) {
            Self::resolve(&trimmed.replace(['\n', '\r', '\t'], ""), base)
        } else {
            Self::resolve(trimmed, base)
        }
    }

    fn resolve(input: &str, base: Option<&Self>) -> Result<Self, String> {
        let explicit = split_scheme(input);
        if explicit.is_none()
            && let Some(b) = base
            && b.opaque.is_some()
        {
            let frag = input
                .strip_prefix('#')
                .ok_or("Cannot resolve against opaque URL")?;
            let mut url = b.clone();
            url.fragment = Some(encode(frag, Part::Fragment));
            return Ok(url);
        }
        let (scheme, rest, relative) = if let Some((scheme, rest)) = explicit {
            let relative = special(&scheme) && base.is_some_and(|b| b.scheme == scheme);
            (scheme, rest, relative)
        } else {
            let b = base.ok_or("URL missing scheme")?;
            (b.scheme.clone(), input, true)
        };
        let (rest, fragment) = split_at(rest, '#');
        let (body, query) = split_at(rest, '?');
        let special = special(&scheme);
        let file = scheme == "file";
        let mut url = Self {
            scheme,
            query: query.map(|s| encode(s, Part::Query(special))),
            fragment: fragment.map(|s| encode(s, Part::Fragment)),
            ..Self::default()
        };
        let clean;
        let body = if special && body.contains('\\') {
            clean = body.replace('\\', "/");
            &clean
        } else {
            body
        };

        if !relative && !special && !body.starts_with('/') {
            let mut path = encode(body, Part::Opaque);
            if path.ends_with(' ') && (query.is_some() || fragment.is_some()) {
                path.pop();
                path.push_str("%20");
            }
            url.opaque = Some(path.clone());
            url.path = path;
            return Ok(url);
        }
        if body.starts_with("//") || special && !file && !relative {
            let host_path = if special && !file {
                body.trim_start_matches('/')
            } else {
                &body[2..]
            };
            let (authority, path) =
                host_path.split_at(host_path.find('/').unwrap_or(host_path.len()));
            url.has_authority = true;
            if file && drive(authority) {
                url.path = normalize(host_path, true);
            } else {
                url.parse_authority(authority)?;
                if special || !path.is_empty() {
                    url.path = normalize(path, file);
                }
            }
            return Ok(url);
        }
        if let Some(b) = base.filter(|_| relative) {
            url.host = b.host.clone();
            url.has_authority = b.has_authority;
            url.port = b.port;
            url.credentials = b.credentials.clone();
            if body.is_empty() {
                url.path = b.path.clone();
                if query.is_none() {
                    url.query = b.query.clone();
                }
                return Ok(url);
            }
            let volume = b
                .path
                .strip_prefix('/')
                .unwrap_or(&b.path)
                .split('/')
                .next()
                .unwrap_or("");
            if let Some(tail) = body.strip_prefix('/') {
                if file && drive(volume) && !starts_with_drive(tail) {
                    url.path = normalize(&format!("/{volume}{body}"), true);
                } else {
                    url.path = normalize(body, file);
                }
            } else if file && starts_with_drive(body) {
                url.path = normalize(body, true);
            } else {
                let dir = if file && drive(volume) && b.path.len() == 3 {
                    b.path.as_str()
                } else {
                    b.path.rsplit_once('/').map(|p| p.0).unwrap_or("")
                };
                url.path = normalize(&format!("{dir}/{body}"), file);
            }
        } else {
            url.has_authority = file;
            url.path = normalize(body, file);
        }
        Ok(url)
    }

    fn parse_authority(&mut self, authority: &str) -> Result<(), String> {
        let file = self.scheme == "file";
        let hostport = if let Some((info, remaining)) = authority.rsplit_once('@') {
            if file || remaining.is_empty() {
                return Err("Invalid URL authority".into());
            }
            let (user, pass) = split_at(info, ':');
            self.assign_credentials(
                encode(user, Part::User),
                encode(pass.unwrap_or(""), Part::User),
            );
            remaining
        } else {
            authority
        };
        let (name, port) = split_host_port(hostport)?;
        if file && port.is_some() || name.is_empty() && (port.is_some() || authority.contains('@'))
        {
            return Err("Invalid URL authority".into());
        }
        self.host = host(name, &self.scheme)?;
        if let Some(p) = port.filter(|p| !p.is_empty()) {
            self.port = Some(parse_port(p).ok_or("Invalid port")?);
            self.normalize_port();
        }
        Ok(())
    }

    fn normalize_port(&mut self) {
        if self.port == default_port(&self.scheme) {
            self.port = None;
        }
    }
    fn assign_credentials(&mut self, user: String, pass: String) {
        self.credentials = (!user.is_empty() || !pass.is_empty()).then(|| Box::new((user, pass)));
    }
    pub fn includes_credentials(&self) -> bool {
        self.credentials.is_some()
    }
    pub fn clear_credentials(&mut self) {
        self.credentials = None;
    }
    pub fn username(&self) -> &str {
        self.credentials.as_deref().map_or("", |p| &p.0)
    }
    pub fn password(&self) -> &str {
        self.credentials.as_deref().map_or("", |p| &p.1)
    }

    pub fn web_origin(&self) -> String {
        match self.scheme.as_str() {
            "https" | "http" | "ftp" | "ws" | "wss" => self.origin(),
            "blob" => Self::parse_web(&self.path, None)
                .ok()
                .filter(|u| matches!(u.scheme.as_str(), "http" | "https"))
                .map(|u| u.origin())
                .unwrap_or_else(|| "null".into()),
            _ => "null".into(),
        }
    }

    /// URL component setters have their own termination and error handling
    /// rules. In particular a valid host can be followed by an invalid port.
    pub fn set_component(&mut self, key: &str, raw: &str) {
        if matches!(key, "username" | "password") {
            if self.host.is_empty() || self.scheme == "file" {
                return;
            }
            let encoded = encode(raw, Part::User);
            if key == "username" {
                self.assign_credentials(encoded, self.password().into());
            } else {
                self.assign_credentials(self.username().into(), encoded);
            }
            return;
        }
        let cleared;
        let s = if raw.contains(['\t', '\n', '\r']) {
            cleared = raw.replace(['\t', '\n', '\r'], "");
            &cleared
        } else {
            raw
        };
        match key {
            "protocol" => {
                let name = split_at(s, ':').0.to_ascii_lowercase();
                if valid_scheme(&name)
                    && special(&name) == special(&self.scheme)
                    && !(name == "file" && (self.includes_credentials() || self.port.is_some()))
                    && !(self.scheme == "file" && self.host.is_empty())
                {
                    self.scheme = name;
                }
            }
            "host" | "hostname" if self.opaque.is_none() => {
                let authority = s
                    .split(|c| matches!(c, '/' | '?' | '#') || c == '\\' && special(&self.scheme))
                    .next()
                    .unwrap();
                let Ok((name, port)) = split_host_port(authority) else {
                    return;
                };
                if port.is_some() && (key == "hostname" || self.scheme == "file" || name.is_empty())
                    || name.is_empty() && (self.includes_credentials() || self.port.is_some())
                {
                    return;
                }
                let Ok(name) = host(name, &self.scheme) else {
                    return;
                };
                self.host = name;
                self.has_authority = true;
                if let Some(text) = port {
                    self.assign_port(text);
                }
            }
            "port" if !self.host.is_empty() && self.scheme != "file" => {
                if raw.is_empty() {
                    self.port = None;
                } else {
                    self.assign_port(s);
                }
            }
            "pathname" if self.opaque.is_none() => {
                self.path = if s.is_empty() && self.has_authority && !special(&self.scheme) {
                    String::new()
                } else if special(&self.scheme) && s.contains('\\') {
                    normalize(&s.replace('\\', "/"), self.scheme == "file")
                } else {
                    normalize(s, self.scheme == "file")
                };
            }
            "search" => {
                self.query = (!raw.is_empty()).then(|| {
                    encode(
                        s.strip_prefix('?').unwrap_or(s),
                        Part::Query(special(&self.scheme)),
                    )
                });
            }
            "hash" => {
                self.fragment = (!raw.is_empty())
                    .then(|| encode(s.strip_prefix('#').unwrap_or(s), Part::Fragment));
            }
            _ => return,
        }
        self.normalize_port();
    }
    fn assign_port(&mut self, s: &str) {
        let end = s.bytes().take_while(u8::is_ascii_digit).count();
        if let Some(p) = parse_port(&s[..end]) {
            self.port = Some(p);
        }
    }
    pub fn set_pathname(&mut self, path: &str) {
        self.set_component("pathname", path);
    }
    pub fn set_search(&mut self, s: &str) {
        self.set_component("search", s);
    }
    pub fn set_hash(&mut self, s: &str) {
        self.set_component("hash", s);
    }

    /// A validated template has one replaceable text slot outside the
    /// authority. Parse it before adding any text entered by the user.
    pub const SEARCH_SLOT: &'static str = "ferrum_409f8e7a_query";
    pub fn parse_search_template(template: &str) -> Option<Self> {
        if template.len() > 16 * 1024
            || template.matches("{query}").count() != 1
            || template.contains(Self::SEARCH_SLOT)
            || template.chars().any(char::is_control)
        {
            return None;
        }
        let pattern = template.trim().replace("{query}", Self::SEARCH_SLOT);
        let url = Self::parse_web(&pattern, None).ok()?;
        if !matches!(url.scheme.as_str(), "http" | "https")
            || url.includes_credentials()
            || url.host.is_empty()
            || url.host.contains(Self::SEARCH_SLOT)
            || url.to_string().matches(Self::SEARCH_SLOT).count() != 1
        {
            return None;
        }
        Some(url)
    }

    /// Omnibox resolution. Do not send a malformed explicit URL or an
    /// apparent credential-bearing address to the configured search service.
    pub fn from_user_input(raw: &str, search_template: &str) -> Self {
        let input = raw.trim();
        let invalid = || Self::parse("about:invalid-url").unwrap();
        if input.is_empty() {
            return Self::parse("about:home").unwrap();
        }
        if input.bytes().any(|b| b < 32 || b == 127) {
            return invalid();
        }
        let explicit = split_scheme(input).is_some_and(|(scheme, rest)| {
            rest.starts_with("//")
                || special(&scheme)
                || matches!(
                    scheme.as_str(),
                    "about" | "data" | "view-source" | "javascript"
                )
        });
        let first = input.split(['/', '?', '#', '\\']).next().unwrap_or("");
        if first.contains('@')
            && first
                .split_once('@')
                .is_some_and(|(user, _)| user.contains(':'))
        {
            return invalid();
        }
        let local = first
            .split(':')
            .next()
            .is_some_and(|s| s.eq_ignore_ascii_case("localhost") || s == "127.0.0.1")
            || first.starts_with("[::1]");
        let resembles_url = !first.contains(char::is_whitespace)
            && (local
                || first.contains(['.', '\u{3002}', '\u{ff0e}', '\u{ff61}'])
                || first.starts_with('['));
        if explicit || resembles_url {
            let expanded;
            let candidate = if explicit {
                input
            } else {
                expanded = format!("{}://{input}", if local { "http" } else { "https" });
                &expanded
            };
            if let Some((scheme, _)) = split_scheme(candidate)
                && special(&scheme)
                && Self::parse_web(candidate, None).is_ok_and(|url| url.includes_credentials())
            {
                return invalid();
            }
            if let Ok(url) = Self::parse(candidate) {
                return url;
            }
            if explicit
                || first.contains('@')
                || first.contains(|c| matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
            {
                return invalid();
            }
        }
        let Some(template) = Self::parse_search_template(search_template) else {
            return invalid();
        };
        let search = template.to_string().replace(Self::SEARCH_SLOT, &percent_encode_query(input));
        Self::parse(&search).unwrap_or_else(|_| invalid())
    }

    /// Block ports reserved for non-HTTP protocols (Fetch, section 2.9).
    pub(crate) fn blocked_port(&self) -> bool {
        matches!(self.effective_port(), 0 | 1 | 7 | 9 | 11 | 13 | 15 | 17 | 19..=23 | 25 | 37 | 42
            | 43 | 53 | 69 | 77 | 79 | 87 | 95 | 101..=104 | 109..=111 | 113 | 115 | 117 | 119
            | 123 | 135 | 137 | 139 | 143 | 161 | 179 | 389 | 427 | 465 | 512..=515 | 526
            | 530..=532 | 540 | 548 | 554 | 556 | 563 | 587 | 601 | 636 | 989 | 990 | 993 | 995
            | 1719 | 1720 | 1723 | 2049 | 3659 | 4045 | 4190 | 5060 | 5061 | 6000 | 6566
            | 6665..=6669 | 6679 | 6697 | 10080)
    }

    pub fn effective_port(&self) -> u16 {
        self.port
            .or_else(|| default_port(&self.scheme))
            .unwrap_or(0)
    }

    pub fn host_header(&self) -> String {
        if let Some(p) = self.port
            && Some(p) != default_port(&self.scheme)
        {
            format!("{}:{p}", self.host)
        } else {
            self.host.clone()
        }
    }

    pub fn request_target(&self) -> String {
        let path = if self.path.is_empty() {
            "/"
        } else {
            &self.path
        };
        match &self.query {
            Some(q) => format!("{path}?{q}"),
            None => path.to_string(),
        }
    }

    pub fn origin(&self) -> String {
        if self.opaque.is_some() {
            format!("{}:{}", self.scheme, self.path)
        } else {
            format!("{}://{}", self.scheme, self.host_header())
        }
    }

    /// Applies to content-initiated transitions only. The address bar can
    /// still open local documents and internal browser pages directly.
    pub fn allows_navigation_to(&self, target: &Self) -> bool {
        matches!(target.scheme.as_str(), "http" | "https" | "javascript")
            || (self.scheme == "about"
                && !self.opaque.as_deref().is_some_and(|s| s.eq_ignore_ascii_case("blank")))
            || self.scheme == "view-source"
            || (self.scheme == "file" && target.scheme == "file")
    }

    pub fn is_loopback(&self) -> bool {
        let host = self.host.trim_matches(['[', ']']);
        host.eq_ignore_ascii_case("localhost")
            || host.ends_with(".localhost")
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    }

    pub fn is_https(&self) -> bool {
        self.scheme == "https"
    }

    pub fn same_origin(&self, other: &Self) -> bool {
        self.scheme == other.scheme
            && self.host == other.host
            && self.effective_port() == other.effective_port()
            && self.opaque == other.opaque
    }

    /// Returns the eTLD+1 registrable domain (e.g. `sub.example.co.uk` -> `example.co.uk`).
    pub fn registrable_domain(&self) -> String {
        registrable_domain_for_host(&self.host)
    }

    pub fn is_same_site(&self, other: &Self) -> bool {
        if self.host.is_empty() || other.host.is_empty() {
            return self.same_origin(other);
        }
        fn site_scheme(s: &str) -> &str {
            match s {
                "ws" => "http",
                "wss" => "https",
                _ => s,
            }
        }
        site_scheme(&self.scheme) == site_scheme(&other.scheme)
            && (self.host == other.host || self.registrable_domain() == other.registrable_domain())
    }
}

pub use crate::suffix::{is_public_suffix, registrable_domain_for_host};

impl fmt::Display for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:", self.scheme)?;
        if self.has_authority {
            f.write_str("//")?;
            if let Some((name, pass)) = self.credentials.as_deref() {
                f.write_str(name)?;
                if !pass.is_empty() {
                    write!(f, ":{pass}")?;
                }
                f.write_str("@")?;
            }
            f.write_str(&self.host_header())?;
        } else if self.opaque.is_none() && self.path.starts_with("//") {
            f.write_str("/.")?;
        }
        f.write_str(&self.path)?;
        if let Some(q) = &self.query {
            write!(f, "?{q}")?;
        }
        if let Some(h) = &self.fragment {
            write!(f, "#{h}")?;
        }
        Ok(())
    }
}

fn special(s: &str) -> bool {
    s == "file" || default_port(s).is_some()
}
fn default_port(s: &str) -> Option<u16> {
    match s {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        "ftp" => Some(21),
        _ => None,
    }
}
fn parse_port(s: &str) -> Option<u16> {
    s.bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| s.parse().ok())
        .flatten()
}
fn split_at(s: &str, separator: char) -> (&str, Option<&str>) {
    s.split_once(separator)
        .map_or((s, None), |(a, b)| (a, Some(b)))
}
fn valid_scheme(s: &str) -> bool {
    s.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'+' | b'.'))
}
fn split_scheme(s: &str) -> Option<(String, &str)> {
    let (name, rest) = s.split_once(':')?;
    valid_scheme(name).then(|| (name.to_ascii_lowercase(), rest))
}
fn drive(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && matches!(b[1], b':' | b'|')
}
fn starts_with_drive(s: &str) -> bool {
    drive(s.split('/').next().unwrap_or(""))
}

fn split_host_port(s: &str) -> Result<(&str, Option<&str>), String> {
    if s.starts_with('[') {
        let end = s.find(']').ok_or("Missing IPv6 bracket")? + 1;
        if end == s.len() {
            return Ok((s, None));
        }
        return Ok((
            &s[..end],
            Some(s[end..].strip_prefix(':').ok_or("Invalid IPv6 suffix")?),
        ));
    }
    Ok(split_at(s, ':'))
}
fn ipv6(ip: std::net::Ipv6Addr) -> String {
    // The URL serializer uses hexadecimal pieces even for IPv4-mapped
    // addresses. std::net::Ipv6Addr::fmt uses dotted decimal for those.
    if ip.to_ipv4_mapped().is_some() {
        let parts = ip.segments();
        format!("[::ffff:{:x}:{:x}]", parts[6], parts[7])
    } else {
        format!("[{ip}]")
    }
}

fn ipv4_number(s: &str) -> Option<u32> {
    if s.is_empty() {
        return None;
    }
    let (base, digits) = if let Some(rest) = s.strip_prefix("0x") {
        (16, rest)
    } else if s.len() >= 2 && s.starts_with('0') {
        (8, &s[1..])
    } else {
        (10, s)
    };
    if digits.is_empty() {
        return Some(0);
    }
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(digits, base).ok()
}

fn ipv4_or_domain(domain: String) -> Result<String, String> {
    let raw = domain.strip_suffix('.').unwrap_or(&domain);
    let last = raw.rsplit('.').next().unwrap_or("");
    if last.is_empty()
        || !(last.bytes().all(|b| b.is_ascii_digit())
            || last
                .strip_prefix("0x")
                .is_some_and(|h| h.bytes().all(|b| b.is_ascii_hexdigit())))
    {
        return Ok(domain);
    }
    let mut address = 0u32;
    let mut parts = raw.split('.').peekable();
    let mut shift = 32;
    while let Some(part) = parts.next() {
        let value = ipv4_number(part).ok_or("Invalid IPv4 part")?;
        if parts.peek().is_some() {
            if value > 255 || shift <= 8 {
                return Err("Invalid IPv4 address".into());
            }
            shift -= 8;
            address |= value << shift;
        } else {
            if shift < 32 && value >= 1u32 << shift {
                return Err("IPv4 overflow".into());
            }
            address |= value;
        }
    }
    Ok(std::net::Ipv4Addr::from(address).to_string())
}
fn forbidden(b: u8) -> bool {
    matches!(
        b,
        0 | 9
            | 10
            | 13
            | b' '
            | b'#'
            | b'/'
            | b':'
            | b'<'
            | b'>'
            | b'?'
            | b'@'
            | b'['
            | b'\\'
            | b']'
            | b'^'
            | b'|'
    )
}
fn host(raw: &str, scheme: &str) -> Result<String, String> {
    if raw.is_empty() {
        if !special(scheme) || scheme == "file" {
            return Ok(String::new());
        }
        return Err("Missing host".into());
    }
    if raw.starts_with('[') {
        let ip = raw
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .and_then(|s| s.parse().ok())
            .ok_or("Invalid IPv6 address")?;
        return Ok(ipv6(ip));
    }
    if !special(scheme) {
        if raw.bytes().any(forbidden) {
            return Err("Invalid host".into());
        }
        return Ok(encode(raw, Part::Opaque));
    }
    let decoded;
    let domain = if raw.contains('%') {
        decoded = percent_decode(raw);
        std::str::from_utf8(&decoded).map_err(|_| "Invalid UTF-8 in domain")?
    } else {
        raw
    };
    let domain = crate::unicode::to_ascii(domain).ok_or("Invalid international domain")?;
    if domain.is_empty()
        || domain
            .bytes()
            .any(|b| b <= 32 || b == 127 || b == b'%' || forbidden(b))
    {
        return Err("Invalid domain".into());
    }
    if scheme == "file" && domain == "localhost" {
        return Ok(String::new());
    }
    ipv4_or_domain(domain)
}

#[derive(Clone, Copy)]
enum Part {
    Opaque,
    Fragment,
    Query(bool),
    Path,
    User,
}
fn encode(raw: &str, part: Part) -> String {
    fn escape(b: u8, part: Part) -> bool {
        if !(0x20..=0x7e).contains(&b) {
            return true;
        }
        if matches!(part, Part::Opaque) {
            return false;
        }
        if matches!(b, b' ' | b'"' | b'<' | b'>') {
            return true;
        }
        match part {
            Part::Opaque => false,
            Part::Fragment => b == 96,
            Part::Query(special) => b == b'#' || special && b == 39,
            Part::Path | Part::User => {
                matches!(b, b'#' | b'?' | b'^' | 96 | b'{' | b'}')
                    || matches!(part, Part::User)
                        && matches!(
                            b,
                            b'/' | b':' | b';' | b'=' | b'@' | b'[' | b'\\' | b']' | b'|'
                        )
            }
        }
    }
    const HEX: &[u8] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if escape(b, part) {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 15) as usize] as char);
        } else {
            out.push(b as char);
        }
    }
    out
}

pub fn normalize_path(raw: &str) -> String {
    normalize(raw, false)
}
fn normalize(raw: &str, file: bool) -> String {
    let mut stack: Vec<&str> = Vec::new();
    let mut iter = raw.strip_prefix('/').unwrap_or(raw).split('/').peekable();
    while let Some(seg) = iter.next() {
        if seg == "." || seg.eq_ignore_ascii_case("%2e") {
            if iter.peek().is_none() {
                stack.push("");
            }
        } else if seg == ".."
            || seg.eq_ignore_ascii_case(".%2e")
            || seg.eq_ignore_ascii_case("%2e.")
            || seg.eq_ignore_ascii_case("%2e%2e")
        {
            if !(file && stack.len() == 1 && drive(stack[0])) {
                stack.pop();
            }
            if iter.peek().is_none() {
                stack.push("");
            }
        } else {
            stack.push(seg);
        }
    }
    let mut path = format!("/{}", stack.join("/"));
    if file
        && stack
            .first()
            .is_some_and(|seg| drive(seg) && seg.ends_with('|'))
    {
        path.replace_range(2..3, ":");
    }
    encode(&path, Part::Path)
}

/// Encode a single name or value for application/x-www-form-urlencoded.
pub fn encode_form_component(input: &str) -> String {
    percent_encode_query(input)
        .replace('~', "%7E")
        .replace("%2A", "*")
}

pub fn percent_encode_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => {
                out.push('%');
                out.push(
                    char::from_digit(((b >> 4) & 0xF) as u32, 16)
                        .unwrap()
                        .to_ascii_uppercase(),
                );
                out.push(
                    char::from_digit((b & 0xF) as u32, 16)
                        .unwrap()
                        .to_ascii_uppercase(),
                );
            }
        }
    }
    out
}

pub fn percent_decode(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            ) {
                out.push(((hi << 4) | lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_url_parse_and_join() {
        let base =
            Url::parse("https://Example.COM:8443/docs/guide/index.html?lang=ru#top").unwrap();
        assert_eq!(base.scheme, "https");
        assert_eq!(base.host, "example.com");
        assert_eq!(base.port, Some(8443));
        assert_eq!(base.path, "/docs/guide/index.html");
        assert_eq!(base.query.as_deref(), Some("lang=ru"));

        let rel = base.join("../assets/app.css?v=2").unwrap();
        assert_eq!(
            rel.to_string(),
            "https://example.com:8443/docs/assets/app.css?v=2"
        );

        let proto_rel = base.join("//cdn.example.com/lib.js").unwrap();
        assert_eq!(proto_rel.to_string(), "https://cdn.example.com/lib.js");
    }

    #[test]
    fn test_omnibox_resolution() {
        let search = "https://html.duckduckgo.com/html/?q={query}";
        let u1 = Url::from_user_input("news.ycombinator.com", search);
        assert_eq!(u1.to_string(), "https://news.ycombinator.com/");

        let u2 = Url::from_user_input("localhost:3000/test", search);
        assert_eq!(u2.to_string(), "http://localhost:3000/test");

        let u3 = Url::from_user_input("rust webgl browser", search);
        assert_eq!(
            u3.to_string(),
            "https://html.duckduckgo.com/html/?q=rust+webgl+browser"
        );
    }
}

#[cfg(test)]
mod unicode_url_tests {
    use super::Url;
    #[test]
    fn international_paths_and_empty_segments() {
        let base = Url::parse("https://example.org/dir//a/page?x=a b#old").unwrap();
        assert_eq!(base.request_target(), "/dir//a/page?x=a%20b");
        assert_eq!(
            base.join("../тя +?q=ж").unwrap().request_target(),
            "/dir//%D1%82%D1%8F%20+?q=%D0%B6"
        );
        assert_eq!(base.join("%2E%2e").unwrap().path, "/dir//");
        assert_eq!(base.join("").unwrap().fragment, None);
        assert!(Url::parse("дерево без схемы").is_err());
        assert!(Url::parse("http://[::1]invalid/").is_err());
        assert_eq!(
            Url::parse("https://example.org/a%20b//").unwrap().path,
            "/a%20b//"
        );
        assert!(base.join("q?a\r\nb").is_err());

        // Multiline data: URLs and whitespace-padded URLs per WHATWG URL §4.3
        let multiline_data = Url::parse("data:image/png;base64,\n  iVBORw0K\r\n\tGgo=").unwrap();
        assert_eq!(multiline_data.scheme, "data");
        assert_eq!(
            multiline_data.opaque.as_deref(),
            Some("image/png;base64,  iVBORw0KGgo=")
        );
        let joined_data = base
            .join("\n  data:image/svg+xml,<svg>\n<rect/>\n</svg>\r\n")
            .unwrap();
        assert_eq!(joined_data.scheme, "data");
        assert_eq!(
            joined_data.opaque.as_deref(),
            Some("image/svg+xml,<svg><rect/></svg>")
        );
        let padded = base.join("\n\t /img/tile.webp \r\n").unwrap();
        assert_eq!(padded.to_string(), "https://example.org/img/tile.webp");
        let sub = base.join_subresource("img/\ntile\t1.png").unwrap();
        assert_eq!(sub.to_string(), "https://example.org/dir//a/img/tile1.png");
        assert!(base.join_subresource("img/bad\x00.png").is_err());
    }
}
