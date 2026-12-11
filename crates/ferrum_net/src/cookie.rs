//! Thread-safe HTTP Cookie Jar with domain and path matching.

use crate::url::Url;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub secure: bool,
}

#[derive(Debug, Clone, Default)]
pub struct CookieJar {
    inner: Arc<Mutex<Vec<Cookie>>>,
}

impl CookieJar {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn store_from_header(&self, url: &Url, set_cookie: &str) {
        let mut parts = set_cookie.split(';');
        let Some(first) = parts.next() else {
            return;
        };
        let Some((name, value)) = first.split_once('=') else {
            return;
        };
        let name = name.trim().to_string();
        let value = value.trim().to_string();
        if name.is_empty() {
            return;
        }

        let mut domain = url.host.clone();
        let mut path = String::from("/");
        let mut secure = false;

        for attr in parts {
            let attr = attr.trim();
            if attr.eq_ignore_ascii_case("secure") {
                secure = true;
            } else if let Some((k, v)) = attr.split_once('=') {
                let k = k.trim();
                let v = v.trim();
                if k.eq_ignore_ascii_case("domain") {
                    domain = v.trim_start_matches('.').to_ascii_lowercase();
                } else if k.eq_ignore_ascii_case("path") && v.starts_with('/') {
                    path = v.to_string();
                }
            }
        }

        if let Ok(mut list) = self.inner.lock() {
            list.retain(|c| !(c.name == name && c.domain == domain && c.path == path));
            list.push(Cookie {
                name,
                value,
                domain,
                path,
                secure,
            });
        }
    }

    pub fn cookie_header_for(&self, url: &Url) -> Option<String> {
        let Ok(list) = self.inner.lock() else {
            return None;
        };
        let mut pairs = Vec::new();
        for c in list.iter() {
            if c.secure && !url.is_https() {
                continue;
            }
            let domain_matches = url.host == c.domain
                || (url.host.ends_with(&c.domain)
                    && url.host.as_bytes().get(url.host.len() - c.domain.len() - 1) == Some(&b'.'));
            if domain_matches && url.path.starts_with(&c.path) {
                pairs.push(format!("{}={}", c.name, c.value));
            }
        }
        if pairs.is_empty() {
            None
        } else {
            Some(pairs.join("; "))
        }
    }
}
