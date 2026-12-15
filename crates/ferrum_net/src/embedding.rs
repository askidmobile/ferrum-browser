//! Policies enforced on every frame load, including the final URL of redirects.
use crate::{CspPolicy, HttpResponse, Url};

#[derive(Clone, Debug)]
pub struct EmbedPolicy {
    pub ancestors: Vec<Url>,
    pub parent_policy: Option<CspPolicy>,
    pub object: bool,
}
impl EmbedPolicy {
    pub fn allows(&self, url: &Url) -> bool {
        let Some(parent) = self.ancestors.last() else {
            return false;
        };
        if !matches!(url.scheme.as_str(), "https" | "http") {
            return false;
        }
        if parent.is_https()
            && !url.is_https()
            && !matches!(url.host.as_str(), "localhost" | "127.0.0.1" | "[::1]")
        {
            return false;
        }
        let directive = if self.object {
            "object-src"
        } else {
            "frame-src"
        };
        self.parent_policy
            .as_ref()
            .is_none_or(|p| p.allows_url(directive, parent, url))
    }

    pub fn check_response(&self, response: &HttpResponse) -> bool {
        if !self.allows(&response.final_url) {
            return false;
        }
        let mut enforced = false;
        for (_, value) in response
            .headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("content-security-policy"))
        {
            for rule in value.split(',') {
                let p = CspPolicy::parse(rule);
                if p.directives.contains_key("frame-ancestors") {
                    enforced = true;
                    if self
                        .ancestors
                        .iter()
                        .any(|parent| !p.allows_url("frame-ancestors", &response.final_url, parent))
                    {
                        return false;
                    }
                }
            }
        }
        if enforced {
            return true;
        }
        for token in response
            .headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("x-frame-options"))
            .flat_map(|(_, v)| v.split(','))
            .map(str::trim)
        {
            if token.eq_ignore_ascii_case("DENY") {
                return false;
            }
            if token.eq_ignore_ascii_case("SAMEORIGIN")
                && self
                    .ancestors
                    .iter()
                    .any(|url| !url.same_origin(&response.final_url))
            {
                return false;
            }
        }
        true
    }
}
