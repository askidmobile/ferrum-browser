//! RFC 3986 / WHATWG URL parser, relative resolver, percent encoder, and Omnibox resolver.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Url {
    pub scheme: String,
    pub host: String,
    pub port: Option<u16>,
    pub path: String,
    pub query: Option<String>,
    pub fragment: Option<String>,
    /// Raw opaque payload for schemes like `about:`, `data:`, `javascript:`, `view-source:`
    pub opaque: Option<String>,
}

impl Url {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let input = raw.trim();
        if input.is_empty() {
            return Err(String::from("Empty URL"));
        }
        // Reject ASCII control characters (`\r`, `\n`, `\0`, etc.) to block CRLF/Request Smuggling
        if input.bytes().any(|b| b < 0x20 || b == 0x7F) {
            return Err(String::from("URL contains forbidden control characters"));
        }

        // Special nested `view-source:https://...`
        if let Some(rest) = strip_prefix_ci(input, "view-source:") {
            return Ok(Self {
                scheme: String::from("view-source"),
                host: String::new(),
                port: None,
                path: String::new(),
                query: None,
                fragment: None,
                opaque: Some(rest.trim().to_string()),
            });
        }

        for opaque_scheme in ["about", "data", "javascript"] {
            let prefix = format!("{opaque_scheme}:");
            if let Some(rest) = strip_prefix_ci(input, &prefix) {
                let (body, fragment) = match rest.find('#') {
                    Some(i) if opaque_scheme != "data" => {
                        (&rest[..i], Some(rest[i + 1..].to_string()))
                    }
                    _ => (rest, None),
                };
                return Ok(Self {
                    scheme: opaque_scheme.to_string(),
                    host: String::new(),
                    port: None,
                    path: body.to_string(),
                    query: None,
                    fragment,
                    opaque: Some(body.to_string()),
                });
            }
        }

        let scheme_end = input
            .find("://")
            .ok_or_else(|| format!("URL missing scheme: {input}"))?;
        let scheme = input[..scheme_end].to_ascii_lowercase();
        let mut rest = &input[scheme_end + 3..];

        let fragment = if let Some(hash_idx) = rest.find('#') {
            let frag = rest[hash_idx + 1..].to_string();
            rest = &rest[..hash_idx];
            Some(frag)
        } else {
            None
        };

        let query = if let Some(q_idx) = rest.find('?') {
            let q = rest[q_idx + 1..].to_string();
            rest = &rest[..q_idx];
            Some(q)
        } else {
            None
        };

        if scheme == "file" {
            let path = normalize_path(if rest.starts_with('/') { rest } else { rest });
            return Ok(Self {
                scheme,
                host: String::new(),
                port: None,
                path,
                query,
                fragment,
                opaque: None,
            });
        }

        let (authority, raw_path) = match rest.find('/') {
            Some(slash) => (&rest[..slash], &rest[slash..]),
            None => (rest, "/"),
        };

        // Strip optional user:pass@
        let host_port = match authority.rfind('@') {
            Some(at) => &authority[at + 1..],
            None => authority,
        };

        let (host, port) = parse_host_port(host_port)?;
        if host.is_empty() {
            return Err(String::from("URL missing host"));
        }

        let path = normalize_path(raw_path);

        Ok(Self {
            scheme,
            host: host.to_ascii_lowercase(),
            port,
            path,
            query,
            fragment,
            opaque: None,
        })
    }

    /// Resolves a relative or absolute `href` against `self` as base URL.
    pub fn join(&self, href: &str) -> Result<Self, String> {
        let trimmed = href.trim();
        if trimmed.is_empty() {
            return Ok(self.clone());
        }
        if trimmed.starts_with('#') {
            let mut copy = self.clone();
            copy.fragment = Some(trimmed[1..].to_string());
            return Ok(copy);
        }
        if let Some(rest) = trimmed.strip_prefix("//") {
            let scheme = if self.scheme == "http" || self.scheme == "https" {
                self.scheme.as_str()
            } else {
                "https"
            };
            return Self::parse(&format!("{scheme}://{rest}"));
        }
        if has_explicit_scheme(trimmed) {
            return Self::parse(trimmed);
        }
        if self.opaque.is_some() {
            return Err(format!("Cannot join relative URL '{trimmed}' onto opaque base"));
        }
        if trimmed.starts_with('?') {
            let (q_part, frag) = match trimmed[1..].find('#') {
                Some(h) => (
                    trimmed[1..1 + h].to_string(),
                    Some(trimmed[2 + h..].to_string()),
                ),
                None => (trimmed[1..].to_string(), None),
            };
            let mut copy = self.clone();
            copy.query = Some(q_part);
            copy.fragment = frag;
            return Ok(copy);
        }

        let (rel_part, fragment) = match trimmed.find('#') {
            Some(h) => (&trimmed[..h], Some(trimmed[h + 1..].to_string())),
            None => (trimmed, None),
        };
        let (rel_path, query) = match rel_part.find('?') {
            Some(q) => (&rel_part[..q], Some(rel_part[q + 1..].to_string())),
            None => (rel_part, None),
        };

        let merged_path = if rel_path.starts_with('/') {
            normalize_path(rel_path)
        } else {
            let base_dir = match self.path.rfind('/') {
                Some(idx) => &self.path[..=idx],
                None => "/",
            };
            normalize_path(&format!("{base_dir}{rel_path}"))
        };

        Ok(Self {
            scheme: self.scheme.clone(),
            host: self.host.clone(),
            port: self.port,
            path: merged_path,
            query,
            fragment,
            opaque: None,
        })
    }

    /// Converts user Omnibox address/search input into a navigable `Url`.
    pub fn from_user_input(raw: &str, search_template: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Self::parse("about:home").unwrap();
        }
        if has_explicit_scheme(trimmed) {
            if let Ok(u) = Self::parse(trimmed) {
                return u;
            }
        }

        let looks_like_url = !trimmed.contains(' ')
            && (trimmed.starts_with("localhost")
                || trimmed.starts_with("127.0.0.1")
                || trimmed.contains('.'));

        if looks_like_url {
            let default_scheme =
                if trimmed.starts_with("localhost") || trimmed.starts_with("127.0.0.1") {
                    "http"
                } else {
                    "https"
                };
            if let Ok(u) = Self::parse(&format!("{default_scheme}://{trimmed}")) {
                return u;
            }
        }

        let encoded = percent_encode_query(trimmed);
        let search_url = search_template.replace("{query}", &encoded);
        Self::parse(&search_url)
            .unwrap_or_else(|_| Self::parse("about:home").unwrap())
    }

    pub fn effective_port(&self) -> u16 {
        if let Some(p) = self.port {
            p
        } else if self.scheme == "https" {
            443
        } else {
            80
        }
    }

    pub fn host_header(&self) -> String {
        match (self.scheme.as_str(), self.port) {
            ("http", Some(80)) | ("https", Some(443)) | (_, None) => self.host.clone(),
            (_, Some(p)) => format!("{}:{p}", self.host),
        }
    }

    pub fn request_target(&self) -> String {
        let path = if self.path.is_empty() { "/" } else { &self.path };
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
        self.registrable_domain() == other.registrable_domain()
    }
}

/// Checks if a domain string is a well-known Public Suffix (eTLD) where cookies must NOT be set.
pub fn is_public_suffix(domain: &str) -> bool {
    let d = domain.trim_matches('.').to_ascii_lowercase();
    if d.is_empty() {
        return true;
    }
    // Single-label TLDs (`.com`, `.org`, `.ru`, `.net`, `.gov`, etc.) except `localhost`
    if !d.contains('.') {
        return d != "localhost";
    }
    matches!(
        d.as_str(),
        "co.uk"
            | "org.uk"
            | "gov.uk"
            | "ac.uk"
            | "com.au"
            | "net.au"
            | "org.au"
            | "co.jp"
            | "ne.jp"
            | "or.jp"
            | "com.cn"
            | "net.cn"
            | "org.cn"
            | "com.br"
            | "co.in"
            | "com.ua"
            | "org.ua"
            | "com.ru"
            | "net.ru"
            | "org.ru"
            | "spb.ru"
            | "msk.ru"
            | "github.io"
            | "gitlab.io"
            | "pages.dev"
            | "workers.dev"
            | "vercel.app"
            | "netlify.app"
            | "herokuapp.com"
            | "appspot.com"
            | "cloudfront.net"
            | "amazonaws.com"
            | "azurewebsites.net"
    )
}

pub fn registrable_domain_for_host(host: &str) -> String {
    let clean = host.trim_matches('.').to_ascii_lowercase();
    if clean.is_empty() || clean == "localhost" || clean.parse::<std::net::IpAddr>().is_ok() {
        return clean;
    }
    let labels: Vec<&str> = clean.split('.').collect();
    if labels.len() <= 2 {
        return clean;
    }
    let last_two = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
    if is_public_suffix(&last_two) && labels.len() >= 3 {
        format!("{}.{last_two}", labels[labels.len() - 3])
    } else {
        last_two
    }
}

impl fmt::Display for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(op) = &self.opaque {
            write!(f, "{}:{op}", self.scheme)?;
            if let Some(frag) = &self.fragment {
                write!(f, "#{frag}")?;
            }
            return Ok(());
        }
        if self.scheme == "file" {
            write!(f, "file://{}", self.path)?;
        } else {
            write!(f, "{}://{}{}", self.scheme, self.host_header(), self.path)?;
        }
        if let Some(q) = &self.query {
            write!(f, "?{q}")?;
        }
        if let Some(frag) = &self.fragment {
            write!(f, "#{frag}")?;
        }
        Ok(())
    }
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn has_explicit_scheme(s: &str) -> bool {
    if let Some(colon) = s.find(':') {
        if colon == 0 {
            return false;
        }
        let scheme = &s[..colon];
        // Avoid treating `localhost:8080` as scheme `localhost`
        if s[colon + 1..].starts_with("//") {
            return scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.');
        }
        matches!(
            scheme.to_ascii_lowercase().as_str(),
            "about" | "data" | "javascript" | "view-source"
        )
    } else {
        false
    }
}

fn parse_host_port(authority: &str) -> Result<(String, Option<u16>), String> {
    if authority.starts_with('[') {
        // IPv6 `[::1]:8080`
        let end = authority
            .find(']')
            .ok_or_else(|| String::from("Unclosed IPv6 bracket"))?;
        let host = authority[..=end].to_string();
        let rem = &authority[end + 1..];
        if let Some(port_str) = rem.strip_prefix(':') {
            let p = port_str
                .parse::<u16>()
                .map_err(|_| format!("Invalid port: {port_str}"))?;
            Ok((host, Some(p)))
        } else {
            Ok((host, None))
        }
    } else if let Some(colon) = authority.rfind(':') {
        let host = authority[..colon].to_string();
        let port_str = &authority[colon + 1..];
        if port_str.is_empty() {
            Ok((host, None))
        } else {
            let p = port_str
                .parse::<u16>()
                .map_err(|_| format!("Invalid port: {port_str}"))?;
            Ok((host, Some(p)))
        }
    } else {
        Ok((authority.to_string(), None))
    }
}

pub fn normalize_path(raw: &str) -> String {
    let trailing_slash = raw.ends_with('/');
    let mut stack: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            s => stack.push(s),
        }
    }
    if stack.is_empty() {
        String::from("/")
    } else {
        let mut out = String::with_capacity(raw.len() + 2);
        for s in stack {
            out.push('/');
            out.push_str(s);
        }
        if trailing_slash && !out.ends_with('/') {
            out.push('/');
        }
        out
    }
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
                out.push(char::from_digit(((b >> 4) & 0xF) as u32, 16).unwrap().to_ascii_uppercase());
                out.push(char::from_digit((b & 0xF) as u32, 16).unwrap().to_ascii_uppercase());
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
        let base = Url::parse("https://Example.COM:8443/docs/guide/index.html?lang=ru#top").unwrap();
        assert_eq!(base.scheme, "https");
        assert_eq!(base.host, "example.com");
        assert_eq!(base.port, Some(8443));
        assert_eq!(base.path, "/docs/guide/index.html");
        assert_eq!(base.query.as_deref(), Some("lang=ru"));

        let rel = base.join("../assets/app.css?v=2").unwrap();
        assert_eq!(rel.to_string(), "https://example.com:8443/docs/assets/app.css?v=2");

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
