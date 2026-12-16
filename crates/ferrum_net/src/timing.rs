//! Monotonic offsets (milliseconds) from the first fetch. These describe
//! this exchange, never a cached representation or an earlier connection.
use crate::{HttpResponse, HttpVersion, Sha2, Url};
use std::{
    sync::{Arc, Mutex},
    time::Instant,
};

/// An Instant is meaningful only in its own process. On IPC receipt,
/// anchor completion to the renderer's monotonic clock without sending
/// any browser clock or process lifetime over the wire.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Completion(pub Option<Instant>);

#[derive(Clone, Copy, Debug, Default)]
pub struct NetworkTiming {
    pub(crate) completion: Completion,
    pub(crate) grant: Option<Grant>,
    pub fetch_start: f64,
    pub dns_start: Option<f64>,
    pub dns_end: Option<f64>,
    pub connect_start: Option<f64>,
    pub secure_start: Option<f64>,
    pub connect_end: Option<f64>,
    pub request_start: Option<f64>,
    pub response_start: Option<f64>,
    pub response_end: f64,
    pub redirect_count: u32,
    pub masked: bool,
}

/// This travels with the completed fetch, never the cached representation.
/// Bind the decision to the initiating origin even when a wildcard matched.
/// Opaque responses can report a protocol without exposing their final URL.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Grant {
    pub recipient: [u8; 32],
    pub protocol: Option<HttpVersion>,
    pub secure: bool,
    pub readable: bool,
}

/// The phases can be exposed independently of response body information.
#[derive(Clone, Copy, Debug)]
pub struct ResourceTimingAccess {
    pub protocol: Option<HttpVersion>,
    pub secure: bool,
    pub readable: bool,
}

fn recipient(origin: &str) -> [u8; 32] {
    Sha2::Sha256.hash(origin.as_bytes()).try_into().unwrap()
}

impl HttpResponse {
    pub fn resource_timing_access(
        &self,
        document: &Url,
        initial: &Url,
    ) -> Option<ResourceTimingAccess> {
        if self.timing.masked || !matches!(document.scheme.as_str(), "http" | "https") {
            return None;
        }
        let readable = self.status != 0 && !self.origin_tainted;
        if let Some(grant) = self.timing.grant {
            return (grant.recipient == recipient(&document.origin())).then_some(
                ResourceTimingAccess {
                    protocol: grant.protocol,
                    secure: grant.secure,
                    readable: readable && grant.readable,
                },
            );
        }
        (readable && initial.same_origin(document) && self.final_url.same_origin(document))
            .then_some(ResourceTimingAccess {
                protocol: self.version,
                secure: self.final_url.is_https(),
                readable,
            })
    }
}

/// Fetch §4.11. Header fields are combined before splitting. A comma within
/// a quoted string cannot turn an embedded '*' or origin into a list item.
fn tao_allows(headers: &[(String, String)], origin: &str) -> bool {
    let mut fields = headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("timing-allow-origin"))
        .map(|(_, value)| value.as_str());
    let Some(first) = fields.next() else {
        return false;
    };
    let mut combined = std::borrow::Cow::Borrowed(first);
    for value in fields {
        let s = combined.to_mut();
        s.push_str(", ");
        s.push_str(value);
    }
    let mut quoted = false;
    let mut escaped = false;
    combined
        .split(|c| {
            if escaped {
                escaped = false;
            } else if quoted && c == '\\' {
                escaped = true;
            } else if c == '"' {
                quoted = !quoted;
            } else if c == ',' && !quoted {
                return true;
            }
            false
        })
        .any(|token| {
            let token = token.trim_matches([' ', '\t']);
            token == "*" || token == origin
        })
}

impl NetworkTiming {
    pub fn elapsed_since_completion_ms(&self) -> Option<f64> {
        self.completion
            .0
            .map(|end| end.elapsed().as_secs_f64() * 1000.)
    }

    pub(crate) fn mask(&mut self) {
        *self = Self {
            masked: true,
            response_end: self.response_end,
            completion: self.completion,
            ..Self::default()
        };
    }
}

#[derive(Clone, Copy, Debug)]
struct TaoCheck {
    serialize_null: bool,
    readable: bool,
}

#[derive(Default, Clone, Debug)]
pub(crate) struct Clock(
    Option<Arc<(Instant, Mutex<NetworkTiming>)>>,
    Option<TaoCheck>,
);

impl Clock {
    pub fn new(start: Instant, fetch_start: f64, redirects: u32, masked: bool) -> Self {
        let timing = NetworkTiming {
            fetch_start,
            redirect_count: redirects,
            masked,
            ..Default::default()
        };
        Self(Some(Arc::new((start, Mutex::new(timing)))), None)
    }

    /// A pending TAO check always starts masked. Only a positive check
    /// against the raw headers can publish the measured phases.
    pub fn check_tao(&mut self, serialize_null: bool, readable: bool) {
        self.1 = Some(TaoCheck {
            serialize_null,
            readable,
        });
    }

    /// Run for both the streamed head and the complete response. By here a
    /// 304 has already been merged, but CORS has not filtered the headers.
    pub fn authorize_response(&self, initiator: Option<&Url>, response: &mut HttpResponse) {
        if response.from_cache && response.version.is_none() {
            self.headers();
            response.timing = self.finish();
        }
        let (Some(check), Some(initiator)) = (self.1, initiator) else {
            return;
        };
        if !matches!(initiator.scheme.as_str(), "http" | "https") || initiator.opaque.is_some() {
            return;
        }
        let origin = initiator.origin();
        let serialized = if check.serialize_null {
            "null"
        } else {
            &origin
        };
        if !tao_allows(&response.headers, serialized) {
            return;
        }
        let grant = Grant {
            recipient: recipient(&origin),
            protocol: response.version,
            secure: response.final_url.is_https(),
            readable: check.readable,
        };
        self.stamp(|sample, _| {
            response.timing = NetworkTiming {
                masked: false,
                grant: Some(grant),
                completion: response.timing.completion,
                response_end: response.timing.response_end,
                ..*sample
            };
        });
    }

    pub fn stamp(&self, set: impl FnOnce(&mut NetworkTiming, f64)) {
        if let Some(inner) = &self.0 {
            let at = inner.0.elapsed().as_secs_f64() * 1000.;
            set(&mut inner.1.lock().unwrap_or_else(|p| p.into_inner()), at);
        }
    }

    pub fn request(&self) {
        self.stamp(|t, at| t.request_start = Some(at));
    }

    pub fn headers(&self) {
        self.stamp(|t, at| t.response_start = Some(at));
    }

    pub fn finish(&self) -> NetworkTiming {
        let mut result = NetworkTiming::default();
        self.stamp(|t, at| {
            result = *t;
            result.response_end = at;
            result.completion = Completion(Some(Instant::now()));
            if result.masked {
                result.mask();
            }
        });
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timing_allow_origin_matches_complete_serialized_origins() {
        let origin = Url::parse("https://Page.Example:443/some/path")
            .unwrap()
            .origin();
        assert_eq!(origin, "https://page.example");
        for (field, expected) in [
            ("*", true),
            ("", false),
            ("  https://page.example\t", true),
            ("https://other.example,\t*,", true),
            ("https://other.example, https://page.example", true),
            ("https://PAGE.example", false),
            ("https://page.example:443", false),
            ("http://page.example", false),
            ("https://page.example/", false),
            ("https://page.example.org", false),
            ("https://page.example:4433", false),
            ("null", false),
            ("https://*.example", false),
            ("\"https://page.example\"", false),
            ("\u{00a0}*", false),
            (r#""x, *, y""#, false),
            (r#""a\", https://page.example, y""#, false),
            (r#""x, y", https://page.example"#, true),
        ] {
            let headers = [("TiMiNg-AlLoW-OrIgIn".into(), field.into())];
            assert_eq!(tao_allows(&headers, &origin), expected, "{field:?}");
        }
        let mut headers = vec![
            ("Access-Control-Allow-Origin".into(), "*".into()),
            ("Timing-Allow-Origin".into(), "https://other.example".into()),
        ];
        assert!(!tao_allows(&headers, &origin));
        headers.push(("Timing-Allow-Origin".into(), origin.clone()));
        assert!(tao_allows(&headers, &origin));
        headers[1].1 = "\"unterminated".into();
        assert!(!tao_allows(&headers, &origin));
        headers[1].1 = "null".into();
        assert!(tao_allows(&headers, "null"));
    }
}
