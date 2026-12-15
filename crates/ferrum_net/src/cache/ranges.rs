//! Only cache complete, independently usable responses to a single byte
//! range. Never synthesize a 200 or splice different representations.
use crate::HttpResponse;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ByteRange {
    pub first: u64,
    pub last: u64,
    pub total: u64,
}
fn number(s: &str) -> Option<u64> {
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}
impl ByteRange {
    pub fn from_response(response: &HttpResponse) -> Option<Self> {
        if response.status != 206
            || response
                .headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("content-range"))
                .count()
                != 1
            || response.headers.iter().any(|(k, v)| {
                k.eq_ignore_ascii_case("content-encoding")
                    && !v.trim().eq_ignore_ascii_case("identity")
            })
        {
            return None;
        }
        let (unit, raw) = response.header("content-range")?.trim().split_once(' ')?;
        if !unit.eq_ignore_ascii_case("bytes") {
            return None;
        }
        let (span, total) = raw.trim().split_once('/')?;
        let (first, last) = span.split_once('-')?;
        let (first, last, total) = (number(first)?, number(last)?, number(total)?);
        if first > last || last >= total || last - first + 1 != response.body.len() as u64 {
            return None;
        }
        Some(Self { first, last, total })
    }
    pub(crate) fn satisfies(&self, request: &str) -> bool {
        let Some((unit, span)) = request.trim().split_once('=') else {
            return false;
        };
        let Some((a, b)) = span.split_once('-') else {
            return false;
        };
        if !unit.eq_ignore_ascii_case("bytes") {
            return false;
        }
        if a.is_empty() {
            return number(b).is_some_and(|n| {
                n > 0 && self.first == self.total.saturating_sub(n) && self.last == self.total - 1
            });
        }
        if number(a) != Some(self.first) {
            return false;
        }
        if b.is_empty() {
            return self.last == self.total - 1;
        }
        number(b).is_some_and(|n| n.min(self.total - 1) == self.last)
    }
}
pub(super) fn strong_etag(s: &str) -> bool {
    s.len() >= 2
        && s.starts_with('"')
        && s.ends_with('"')
        && s[1..s.len() - 1]
            .bytes()
            .all(|b| b != b'"' && b > 32 && b != 127)
}
