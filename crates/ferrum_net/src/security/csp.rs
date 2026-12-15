//! CSP source lists. Multiple policies are independent restrictions: every
//! policy must allow the resource. Nonces, hashes and paths are case-sensitive.
use crate::{Url, integrity, url::percent_decode};
use std::collections::HashMap;

#[derive(Debug, Clone, Default)]
pub struct CspPolicy {
    pub raw: String,
    pub directives: HashMap<String, Vec<String>>,
    additional: Vec<Self>,
}
impl CspPolicy {
    pub fn parse(value: &str) -> Self {
        let mut p = Self::default();
        for header in value.split(',') {
            p.append(header, false);
        }
        p
    }

    pub fn from_headers(headers: &[(String, String)]) -> Option<Self> {
        let mut p = Self::default();
        for (_, header) in headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("content-security-policy"))
        {
            for value in header.split(',') {
                p.append(value, false);
            }
        }
        (!p.raw.is_empty()).then_some(p)
    }

    pub fn add_meta(&mut self, value: &str) {
        for rule in value.split(',') {
            self.append(rule, true);
        }
    }
    fn append(&mut self, header: &str, meta: bool) {
        let header = header.trim();
        if header.is_empty() {
            return;
        }
        let mut directives = HashMap::new();
        for directive in header.split(';') {
            let mut words = directive.split_ascii_whitespace();
            let Some(first) = words.next() else {
                continue;
            };
            let name = first.to_ascii_lowercase();
            if meta
                && matches!(
                    name.as_str(),
                    "frame-ancestors" | "sandbox" | "report-uri" | "report-to"
                )
            {
                continue;
            }
            let trusted_names = name == "trusted-types";
            directives.entry(name).or_insert_with(|| {
                words
                    .map(|v| {
                        if let Some(quoted) = v.strip_prefix('\'')
                            && let Some((prefix, tail)) = quoted.split_once('-')
                            && (prefix.eq_ignore_ascii_case("nonce")
                                || crate::Sha2::parse(prefix).is_some())
                        {
                            format!("'{}-{tail}", prefix.to_ascii_lowercase())
                        } else if v.starts_with('\'') || (!trusted_names && v.ends_with(':')) {
                            v.to_ascii_lowercase()
                        } else {
                            v.to_owned()
                        }
                    })
                    .collect()
            });
        }
        if self.raw.is_empty() {
            self.raw = header.to_owned();
            self.directives = directives;
        } else {
            self.raw.push_str(", ");
            self.raw.push_str(header);
            self.additional.push(Self {
                raw: header.to_owned(),
                directives,
                additional: Vec::new(),
            });
        }
    }
    fn policies(&self) -> impl Iterator<Item = &Self> {
        std::iter::once(self).chain(&self.additional)
    }
    pub fn has_directive(&self, k: &str) -> bool {
        self.policies().any(|p| p.directives.contains_key(k))
    }

    fn sources(&self, key: &str) -> Option<&[String]> {
        let get = |key: &str| self.directives.get(key);
        let fields = match key {
            "frame-ancestors" | "form-action" | "base-uri" => return get(key).map(Vec::as_slice),
            "frame-src" => get(key).or_else(|| get("child-src")),
            "worker-src" => get(key)
                .or_else(|| get("child-src"))
                .or_else(|| get("script-src")),
            "script-src" | "script-src-elem" => {
                get("script-src-elem").or_else(|| get("script-src"))
            }
            "script-src-attr" => get(key).or_else(|| get("script-src")),
            "style-src" | "style-src-elem" => get("style-src-elem").or_else(|| get("style-src")),
            "style-src-attr" => get(key).or_else(|| get("style-src")),
            "eval" => get("script-src"),
            _ => get(key),
        };
        fields.or_else(|| get("default-src")).map(Vec::as_slice)
    }
    fn permits(&self, key: &str, check: impl Fn(&[String]) -> bool) -> bool {
        self.policies().all(|p| p.sources(key).is_none_or(&check))
    }
    fn matches_nonce(list: &[String], nonce: Option<&str>) -> bool {
        let Some(nonce) = nonce.filter(|s| !s.is_empty()) else {
            return false;
        };
        list.iter()
            .any(|s| s.strip_prefix("'nonce-").and_then(|s| s.strip_suffix('\'')) == Some(nonce))
    }
    fn inline(&self, key: &str, nonce: Option<&str>, code: Option<&str>, attr: bool) -> bool {
        self.permits(key, |list| {
            if !attr && Self::matches_nonce(list, nonce) {
                return true;
            }
            let has_hash = list.iter().any(|s| integrity::hash_source(s).is_some());
            if has_hash
                && (!attr || list.iter().any(|s| s == "'unsafe-hashes'"))
                && code.is_some_and(|code| integrity::inline_hash(list, code))
            {
                return true;
            }
            list.iter().any(|s| s == "'unsafe-inline'")
                && !has_hash
                && !list.iter().any(|s| {
                    s.starts_with("'nonce-")
                        || (s == "'strict-dynamic'" && key.starts_with("script"))
                })
        })
    }
    pub fn allows_event_handler(&self) -> bool {
        self.inline("script-src-attr", None, None, true)
    }
    pub fn allows_handler_source(&self, code: &str) -> bool {
        self.inline("script-src-attr", None, Some(code), true)
    }
    pub fn allows_inline_script(&self) -> bool {
        self.allows_inline_script_with_nonce(None)
    }
    pub fn allows_inline_script_with_nonce(&self, nonce: Option<&str>) -> bool {
        self.inline("script-src", nonce, None, false)
    }
    pub fn allows_script_source(&self, nonce: Option<&str>, code: &str) -> bool {
        self.inline("script-src", nonce, Some(code), false)
    }
    pub fn allows_style_source(&self, nonce: Option<&str>, code: &str) -> bool {
        self.inline("style-src", nonce, Some(code), false)
    }
    pub fn allows_script_url_with_nonce(
        &self,
        page: &Url,
        target: &Url,
        nonce: Option<&str>,
    ) -> bool {
        self.allows_script(page, target, nonce, "", true)
    }
    pub fn allows_script(
        &self,
        page: &Url,
        target: &Url,
        nonce: Option<&str>,
        metadata: &str,
        parser_inserted: bool,
    ) -> bool {
        self.permits("script-src", |list| {
            if Self::matches_nonce(list, nonce) || integrity::pins_all(list, metadata) {
                return true;
            }
            if list.iter().any(|s| s == "'strict-dynamic'") {
                return !parser_inserted;
            }
            list.iter().any(|expr| matches_source(expr, page, target))
        })
    }
    pub fn allows_stylesheet(&self, page: &Url, target: &Url, nonce: Option<&str>) -> bool {
        self.permits("style-src", |list| {
            Self::matches_nonce(list, nonce) || list.iter().any(|s| matches_source(s, page, target))
        })
    }

    /// Trusted Types directives are independent of default-src. A single
    /// enforcing header is enough to require the type at a script sink.
    pub fn requires_trusted_types(&self) -> bool {
        self.policies().any(|p| {
            p.directives
                .get("require-trusted-types-for")
                .is_some_and(|tokens| tokens.iter().any(|s| s == "'script'"))
        })
    }
    pub fn allows_trusted_policy(&self, name: &str, duplicate: bool) -> bool {
        self.policies().all(|p| {
            p.directives.get("trusted-types").is_none_or(|list| {
                (!duplicate || list.iter().any(|s| s == "'allow-duplicates'"))
                    && list.iter().any(|s| {
                        s == "*"
                            || (s == name
                                && !s.is_empty()
                                && s.bytes()
                                    .all(|b| b.is_ascii_alphanumeric() || b"-#=_/@.%".contains(&b)))
                    })
            })
        })
    }
    /// Callers must check trusted script input *before* compilation.
    pub fn allows_eval(&self) -> bool {
        let required = self.requires_trusted_types();
        self.permits("eval", |list| {
            list.iter()
                .any(|s| s == "'unsafe-eval'" || (required && s == "'trusted-types-eval'"))
        })
    }
    pub fn allows_wasm(&self) -> bool {
        self.permits("eval", |list| {
            list.iter()
                .any(|s| matches!(s.as_str(), "'unsafe-eval'" | "'wasm-unsafe-eval'"))
        })
    }
    pub(crate) fn allows_socket(&self, page: &Url, target: &Url) -> bool {
        let mut socket = target.clone();
        socket.scheme = if target.is_https() { "wss" } else { "ws" }.into();
        self.permits("connect-src", |list| {
            list.iter()
                .any(|s| matches_source(s, page, &socket) || matches_source(s, page, target))
        })
    }
    pub fn allows_url(&self, key: &str, page: &Url, target: &Url) -> bool {
        self.permits(key, |list| {
            list.iter().any(|s| matches_source(s, page, target))
        })
    }
}

fn scheme_matches(src: &str, dest: &str) -> bool {
    src.eq_ignore_ascii_case(dest)
        || matches!(
            (src.to_ascii_lowercase().as_str(), dest),
            ("http", "https") | ("ws", "wss" | "http" | "https") | ("wss", "https")
        )
}
fn matches_source(expr: &str, page: &Url, target: &Url) -> bool {
    match expr {
        "*" => {
            return matches!(target.scheme.as_str(), "http" | "https" | "ws" | "wss")
                || target.scheme == page.scheme && !target.host.is_empty();
        }
        "'self'" => {
            return page.same_origin(target)
                || (page.scheme == "http"
                    && target.is_https()
                    && page.host == target.host
                    && (page.effective_port() == target.effective_port()
                        || page.effective_port() == 80 && target.effective_port() == 443));
        }
        _ if expr.starts_with('\'') => return false,
        _ => {}
    }
    if let Some(scheme) = expr.strip_suffix(':')
        && !scheme.contains('/')
    {
        return scheme_matches(scheme, &target.scheme);
    }
    if target.host.is_empty() {
        return false;
    }
    let (scheme, rest) = expr.split_once("://").unwrap_or((&page.scheme, expr));
    if !scheme_matches(scheme, &target.scheme) {
        return false;
    }
    let (host_port, path) = rest
        .split_once('/')
        .map_or((rest, ""), |(host, _)| (host, &rest[host.len()..]));
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) if !h.contains('[') || h.ends_with(']') => (h, Some(p)),
        _ => (host_port, None),
    };
    if let Some(suffix) = host.strip_prefix("*.") {
        if suffix.is_empty()
            || !target
                .host
                .ends_with(&format!(".{}", suffix.to_ascii_lowercase()))
        {
            return false;
        }
    } else if host != "*" && !target.host.eq_ignore_ascii_case(host) {
        return false;
    }
    match port {
        Some("*") => {}
        Some(val) if val.parse::<u16>().ok() != Some(target.effective_port()) => return false,
        None if target.effective_port()
            != if matches!(target.scheme.as_str(), "https" | "wss") {
                443
            } else {
                80
            } =>
        {
            return false;
        }
        _ => {}
    }
    if path.is_empty() {
        return true;
    }
    let parts = path.split('/').collect::<Vec<_>>();
    let target_parts = target.path.split('/').collect::<Vec<_>>();
    let prefix = path.ends_with('/');
    if parts.len() > target_parts.len() || (!prefix && parts.len() != target_parts.len()) {
        return false;
    }
    parts
        .iter()
        .zip(target_parts)
        .take(parts.len() - usize::from(prefix))
        .all(|(x, y)| percent_decode(x) == percent_decode(y))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sources_match_full_origin_port_and_path() {
        let p = CspPolicy::parse(
            "default-src 'none'; script-src 'self' https://*.example.org:8443/A/ https://cdn.test/exact.js",
        );
        let page = Url::parse("https://app.test/").unwrap();
        let allow = |s: &str| p.allows_url("script-src", &page, &Url::parse(s).unwrap());
        assert!(allow("https://a.example.org:8443/A/app.js"));
        assert!(allow("https://app.test/content.js"));
        assert!(!allow("https://example.org:8443/A/x"));
        assert!(!allow("https://a.example.org/A/x"));
        assert!(!allow("https://a.example.org:8443/a/x"));
        assert!(!allow("https://cdn.test:81/exact.js"));
        assert!(!allow("https://cdn.test/exact.js.more"));
        assert!(!allow("http://app.test/content.js"));
    }
    #[test]
    fn multiple_headers_nonce_hash_handlers_and_eval_are_independent() {
        let a = CspPolicy::from_headers(&[
            (
                "Content-Security-Policy".into(),
                "script-src 'unsafe-inline' 'nonce-Case'; script-src 'none'".into(),
            ),
            (
                "Content-Security-Policy".into(),
                "script-src-elem 'nonce-Case' 'unsafe-eval', connect-src 'none'".into(),
            ),
        ])
        .unwrap();
        assert!(a.allows_script_source(Some("Case"), "test"));
        assert!(!a.allows_script_source(Some("case"), "test"));
        assert!(!a.allows_script_source(None, "test"));
        assert!(!a.allows_event_handler());
        assert!(!a.allows_eval());
        let hash = crate::base64::encode(&crate::Sha2::Sha256.hash(b"abc"));
        let p = CspPolicy::parse(&format!("script-src 'sha256-{hash}' 'unsafe-inline'"));
        assert!(p.allows_script_source(None, "abc"));
        assert!(!p.allows_script_source(None, "abcd"));
        assert!(!p.allows_handler_source("abc"));
        let p = CspPolicy::parse(&format!("script-src 'unsafe-hashes' 'sha256-{hash}'"));
        assert!(p.allows_handler_source("abc"));
        assert!(!p.allows_handler_source("ABC"));
    }
}
