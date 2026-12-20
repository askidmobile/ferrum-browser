//! Security metadata captured when the element's load starts. Redirects and
//! cache lookups must not escape the source document's policy.
use crate::{Credentials, CspPolicy, HttpRequest, Url};
mod embedder;
mod opaque;
pub use embedder::EmbedderPolicy;
pub(crate) use opaque::check as check_opaque;
pub use opaque::javascript_mime;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceKind {
    Script,
    Worker,
    Style,
    Image,
    Media,
    Font,
    Fetch,
}

#[derive(Debug, Clone)]
pub struct ResourcePolicy {
    pub kind: ResourceKind,
    pub csp: Option<CspPolicy>,
    pub nonce: Option<String>,
    pub parser_inserted: bool,
    pub cors: Option<Credentials>,
}
impl ResourcePolicy {
    pub fn new(kind: ResourceKind, csp: Option<CspPolicy>) -> Self {
        Self {
            kind,
            csp,
            nonce: None,
            parser_inserted: true,
            cors: None,
        }
    }

    pub fn check(&self, req: &HttpRequest) -> Result<(), String> {
        let Some(origin) = req.initiator_url.as_ref() else {
            return Err("Missing resource initiator".into());
        };
        let target = &req.url;
        if !matches!(target.scheme.as_str(), "https" | "http" | "data")
            && !(origin.scheme == "file" && target.scheme == "file")
        {
            return Err("SecurityError: Forbidden resource scheme".into());
        }
        // Check every hop in the network process, including cached
        // redirects. A worker script executes with its owner's authority.
        if self.kind == ResourceKind::Worker
            && (target.includes_credentials()
                || !matches!(target.scheme.as_str(), "http" | "https")
                || !origin.same_origin(target))
        {
            return Err("SecurityError: invalid worker origin".into());
        }
        if mixed_content(origin, target)
            || (origin.scheme == "data" && self.kind == ResourceKind::Script
                && target.scheme == "http" && !target.is_loopback())
        {
            return Err("SecurityError: Insecure subresource".into());
        }
        if self.cors.is_none()
            && !req.integrity.is_empty()
            && matches!(target.scheme.as_str(), "http" | "https")
            && !origin.same_origin(target)
        {
            return Err("Integrity check requires CORS for cross-origin resources".into());
        }
        let Some(csp) = &self.csp else {
            return Ok(());
        };
        let allowed = match self.kind {
            ResourceKind::Worker => csp.allows_url("worker-src", origin, target),
            ResourceKind::Script => csp.allows_script(
                origin,
                target,
                self.nonce.as_deref(),
                &req.integrity,
                self.parser_inserted,
            ),
            ResourceKind::Style => csp.allows_stylesheet(origin, target, self.nonce.as_deref()),
            ResourceKind::Image => csp.allows_url("img-src", origin, target),
            ResourceKind::Media => csp.allows_url("media-src", origin, target),
            ResourceKind::Font => csp.allows_url("font-src", origin, target),
            ResourceKind::Fetch => csp.allows_url("connect-src", origin, target),
        };
        if allowed {
            Ok(())
        } else {
            Err("SecurityError: Content Security Policy blocked resource".into())
        }
    }
}

pub(crate) fn mixed_content(origin: &Url, target: &Url) -> bool {
    origin.is_https() && target.scheme == "http" && !target.is_loopback()
}
