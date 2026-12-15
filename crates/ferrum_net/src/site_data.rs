//! Scope of an explicit action in the browser's UI. Never accept a site
//! name or a partition key from the renderer for this operation.
use crate::{Url, registrable_domain_for_host};
use std::{collections::VecDeque, time::Instant};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SiteDataScope(Option<String>);

impl SiteDataScope {
    /// A registrable domain (including private PSL suffixes) across ports
    /// and schemes. Non-web documents cannot select a scope.
    pub fn site(url: &Url) -> Option<Self> {
        if !matches!(url.scheme.as_str(), "http" | "https") || url.host.is_empty() {
            return None;
        }
        let name = url.registrable_domain();
        let domain = name.trim_end_matches('.');
        (!domain.is_empty()).then(|| Self(Some(domain.into())))
    }
    pub fn all() -> Self {
        Self(None)
    }
    pub fn domain(&self) -> Option<&str> {
        self.0.as_deref()
    }
    fn matches_host(&self, host: &str) -> bool {
        self.domain()
            .is_none_or(|name| registrable_domain_for_host(host).trim_end_matches('.') == name)
    }
    pub(crate) fn cookie(&self, domain: &str, top: Option<&str>) -> bool {
        match top {
            Some(top) => self.matches_storage(top),
            None => self.matches_host(domain),
        }
    }
    /// Cross-site state belongs to the top-level partition. In particular
    /// clearing one site cannot empty another site's third-party storage.
    pub fn matches_storage(&self, key: &str) -> bool {
        let Some(name) = self.domain() else {
            return true;
        };
        let top = key.split_once('|').map_or(key, |(top, _)| top);
        Url::parse(top)
            .ok()
            .and_then(|u| Self::site(&u))
            .as_ref()
            .and_then(Self::domain)
            == Some(name)
    }
}

/// A Set-Cookie or cache write from an older, still-running request must
/// not undo a clear that has already completed. Limit metadata even for
/// repeatedly cleared profiles and never retain a raw request URL.
#[derive(Default, Debug)]
pub(crate) struct Removals {
    recent: VecDeque<(Instant, SiteDataScope)>,
    through: Option<Instant>,
}
impl Removals {
    pub fn record(&mut self, scope: &SiteDataScope) {
        let now = Instant::now();
        if scope.domain().is_none() {
            self.through = Some(now);
            self.recent.clear();
            return;
        }
        self.recent.retain(|(_, s)| s != scope);
        if self.recent.len() >= 64 {
            self.through = self.recent.pop_front().map(|(at, _)| at);
        }
        self.recent.push_back((now, scope.clone()))
    }
    pub fn removed(&self, start: Instant, matches: impl Fn(&SiteDataScope) -> bool) -> bool {
        self.through.is_some_and(|at| start <= at)
            || self
                .recent
                .iter()
                .rev()
                .take_while(|(at, _)| start <= *at)
                .any(|(_, s)| matches(s))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scope_is_a_site_not_a_suffix_match_or_a_third_party() {
        let scope = |s: &str| SiteDataScope::site(&Url::parse(s).unwrap()).unwrap();
        let a = scope("https://www.foo.github.io:8443/");
        assert_eq!(a.domain(), Some("foo.github.io"));
        assert!(a.matches_storage("http://app.foo.github.io:3000"));
        assert!(a.matches_storage("https://foo.github.io|https://bank.test"));
        assert!(!a.matches_storage("https://bank.test|https://foo.github.io"));
        for other in [
            "https://bar.github.io",
            "https://notfoo.github.io",
            "https://foo.github.io.example.org",
            "file:///note",
        ] {
            assert!(!a.matches_storage(other));
        }
        assert_ne!(scope("http://127.0.0.1"), scope("http://127.0.1.1"));
        assert_eq!(
            scope("https://поддомен.пример.рф"),
            scope("http://xn--e1afmkfd.xn--p1ai")
        );
        assert!(SiteDataScope::site(&Url::parse("about:home").unwrap()).is_none());
    }
}
