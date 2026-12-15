//! Fetch's resource policy check applies after cache lookup. The same
//! stored response can be usable by one page and blocked for another.
use crate::{HttpResponse, Url};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EmbedderPolicy {
    #[default]
    UnsafeNone,
    RequireCorp,
    Credentialless,
}

fn single<'a>(response: &'a HttpResponse, key: &str) -> Option<&'a str> {
    let mut fields = response
        .headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case(key));
    let value = fields.next()?.1.trim_matches([' ', '\t']);
    fields.next().is_none().then_some(value)
}

impl HttpResponse {
    /// Only a trustworthy top-level response can request an isolated
    /// browsing context group. Report-only fields do not grant access.
    /// The embedder must additionally check Permissions-Policy.
    pub fn requests_isolated_group(&self) -> bool {
        matches!(self.final_url.scheme.as_str(), "http" | "https")
            && EmbedderPolicy::from_response(self) != EmbedderPolicy::UnsafeNone
            && single(self, "Cross-Origin-Opener-Policy").and_then(item_token) == Some("same-origin")
    }
}

impl EmbedderPolicy {
    pub fn from_response(response: &HttpResponse) -> Self {
        if !(response.final_url.is_https() || response.final_url.is_loopback()) {
            return Self::UnsafeNone;
        }
        let Some(field) = single(response, "Cross-Origin-Embedder-Policy") else {
            return Self::UnsafeNone;
        };
        match item_token(field) {
            Some("require-corp") => Self::RequireCorp,
            Some("credentialless") => Self::Credentialless,
            _ => Self::UnsafeNone,
        }
    }
    pub(crate) fn check(
        self,
        origin: &Url,
        response: &HttpResponse,
        frame: bool,
        included_credentials: bool,
    ) -> Result<(), String> {
        if frame {
            if self == Self::UnsafeNone {
                return Ok(());
            }
            if Self::from_response(response) == Self::UnsafeNone {
                return Err("SecurityError: embedded document does not opt in to COEP".into());
            }
        }
        let target = &response.final_url;
        let allowed = match single(response, "Cross-Origin-Resource-Policy") {
            Some("cross-origin") => true,
            Some("same-origin") => origin.same_origin(target),
            Some("same-site") => {
                matches!(origin.scheme.as_str(), "http" | "https")
                    && (origin.is_https() || !target.is_https())
                    && (origin.host == target.host
                        || (!origin.host.is_empty()
                            && origin.registrable_domain() == target.registrable_domain()))
            }
            _ => {
                self == Self::UnsafeNone
                    || (self == Self::Credentialless && !frame && !included_credentials)
                    || origin.same_origin(target)
            }
        };
        if allowed {
            Ok(())
        } else {
            Err("SecurityError: Cross-Origin-Resource-Policy blocked resource".into())
        }
    }
}

// A COEP field is a single structured item. In particular, combining
// multiple directives with a comma cannot select a policy. Validate the
// parameter syntax even though reporting endpoints are not used here.
fn item_token(value: &str) -> Option<&str> {
    let (token, mut rest) = value.split_at(value.find(';').unwrap_or(value.len()));
    while !rest.is_empty() {
        rest = rest.strip_prefix(';')?.trim_start_matches(' ');
        if !matches!(rest.as_bytes().first(), Some(b'a'..=b'z' | b'*')) {
            return None;
        }
        rest = rest.trim_start_matches(|c: char| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || "_*-.".contains(c)
        });
        if let Some(input) = rest.strip_prefix('=') {
            rest = parameter(input)?;
        }
    }
    Some(token)
}

fn parameter(input: &str) -> Option<&str> {
    let bytes = input.as_bytes();
    match *bytes.first()? {
        b'"' | b'%' => {
            let display = bytes[0] == b'%';
            let mut i = usize::from(display);
            if *bytes.get(i)? != b'"' {
                return None;
            }
            i += 1;
            let mut text = Vec::new();
            loop {
                let b = *bytes.get(i)?;
                i += 1;
                match b {
                    b'"' => {
                        if display {
                            std::str::from_utf8(&text).ok()?;
                        }
                        return input.get(i..);
                    }
                    b'\\' if !display => {
                        if !matches!(*bytes.get(i)?, b'\\' | b'"') {
                            return None;
                        }
                        i += 1;
                    }
                    b'%' if display => {
                        let hex = input.get(i..i + 2)?;
                        if hex
                            .bytes()
                            .any(|b| !b.is_ascii_hexdigit() || b.is_ascii_uppercase())
                        {
                            return None;
                        }
                        text.push(u8::from_str_radix(hex, 16).ok()?);
                        i += 2;
                    }
                    0x20..=0x7e => {
                        if display {
                            text.push(b)
                        }
                    }
                    _ => return None,
                }
            }
        }
        b'?' => input
            .strip_prefix("?0")
            .or_else(|| input.strip_prefix("?1")),
        b':' => {
            let (raw, rest) = input[1..].split_once(':')?;
            if raw
                .bytes()
                .any(|b| !b.is_ascii_alphanumeric() && !b"+/=".contains(&b))
            {
                return None;
            }
            crate::base64::decode(raw).ok()?;
            Some(rest)
        }
        b'@' | b'-' | b'0'..=b'9' => {
            let date = input.starts_with('@');
            let s = input.strip_prefix('@').unwrap_or(input);
            let digits = s.strip_prefix('-').unwrap_or(s);
            let rest = digits.trim_start_matches(|c: char| c.is_ascii_digit());
            let length = digits.len() - rest.len();
            if !(1..=15).contains(&length) {
                return None;
            }
            if let Some(fraction) = rest.strip_prefix('.') {
                if date || length > 12 {
                    return None;
                }
                let tail = fraction.trim_start_matches(|c: char| c.is_ascii_digit());
                return (1..=3)
                    .contains(&(fraction.len() - tail.len()))
                    .then_some(tail);
            }
            Some(rest)
        }
        b'a'..=b'z' | b'A'..=b'Z' | b'*' => Some(input.trim_start_matches(|c: char| {
            c.is_ascii_alphanumeric() || "!#$%&'*+-.^_|~:/".contains(c) || c == '\u{60}'
        })),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn single_item_with_valid_parameters() {
        for header in [
            "require-corp",
            "require-corp; report-to=\"a,b;c\"",
            "require-corp;a=?0;b=token;d=-3.5;flag",
            "require-corp;k=%\"%c3%a9\"",
        ] {
            assert_eq!(item_token(header), Some("require-corp"));
        }
        for header in [
            "require-corp, credentialless",
            "require-corp;",
            "require-corp; report-to=\"open",
            "require-corp; bad=1.55555",
            "require-corp;a=2;Bad",
            "require-corp;a=bad,token",
        ] {
            assert_ne!(item_token(header), Some("require-corp"));
        }
    }
}

#[cfg(test)]
#[test]
fn same_site_policy_accounts_for_transport_and_private_suffixes() {
    use EmbedderPolicy::*;
    let mut r = crate::HttpClient::new()
        .fetch_url(&Url::parse("data:,ok").unwrap())
        .unwrap();
    let from = |s| Url::parse(s).unwrap();
    let policy = "Cross-Origin-Resource-Policy".to_string();
    r.headers.push((policy.clone(), "same-site".to_string()));
    r.final_url = from("https://cdn.example.org/item");
    assert!(
        UnsafeNone
            .check(&from("https://a.example.org:9443/"), &r, false, true)
            .is_ok()
    );
    assert!(
        UnsafeNone
            .check(&from("http://a.example.org/"), &r, false, true)
            .is_err()
    );
    assert!(
        UnsafeNone
            .check(&from("https://example.org.evil.example/"), &r, false, true)
            .is_err()
    );
    r.final_url = from("https://one.github.io/s");
    let other = from("https://two.github.io/");
    assert!(UnsafeNone.check(&other, &r, false, true).is_err());
    // Multiple conflicting fields do not select a directive. COEP
    // require-corp still needs an explicit, valid opt-in.
    r.headers.push((policy, "cross-origin".to_string()));
    assert!(UnsafeNone.check(&other, &r, false, true).is_ok());
    assert!(RequireCorp.check(&other, &r, false, true).is_err());
    r.headers = vec![("Cross-Origin-Embedder-Policy".into(), "require-corp".into())];
    assert_eq!(EmbedderPolicy::from_response(&r), RequireCorp);
    r.final_url = from("http://one.github.io/s");
    assert_eq!(EmbedderPolicy::from_response(&r), UnsafeNone);
}
