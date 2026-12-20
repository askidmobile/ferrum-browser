//! The JS Self-Profiling subset of Document Policy. Only the enforcing
//! response field can grant the capability. Do not interpret text inside
//! strings or unrecognised structured field syntax as a grant.
use crate::HttpResponse;

impl HttpResponse {
    pub fn allows_js_profiling(&self) -> bool {
        allows_profiling(self.headers.iter().filter_map(|(key, value)| {
            key.eq_ignore_ascii_case("document-policy")
                .then_some(value.as_str())
        }))
    }
}

fn allows_profiling<'a>(values: impl Iterator<Item = &'a str>) -> bool {
    let mut enabled = false;
    let mut mode = None;
    for field in values {
        // Accept token, boolean and numeric members. For more complex
        // dictionaries, fail closed instead of splitting quoted commas.
        if field.contains(['"', '(', ')', '\\']) {
            return false;
        }
        for member in field.split(',') {
            let mut parts = member.trim().split(';');
            let item = parts.next().unwrap().trim_end();
            let (key, value) = item.split_once('=').unwrap_or((item, "?1"));
            if !valid_key(key)
                || !valid_value(value)
                || !parts.all(|p| {
                    let p = p.trim_start();
                    let (k, v) = p.split_once('=').unwrap_or((p, "?1"));
                    valid_key(k) && valid_value(v)
                })
            {
                return false;
            }
            match key {
                "js-profiling" => enabled = value == "?1",
                "js-profiling-mode" => mode = Some(matches!(value, "lazy" | "eager")),
                _ => {}
            }
        }
    }
    mode.unwrap_or(enabled)
}

fn valid_key(key: &str) -> bool {
    key.starts_with(|c: char| c.is_ascii_lowercase() || c == '*')
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.*-".contains(&b))
}

fn valid_value(s: &str) -> bool {
    matches!(s, "?0" | "?1")
        || (!s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.*-".contains(&b)))
}

#[test]
fn document_policy_requires_an_explicit_profiling_grant() {
    for value in [
        "js-profiling",
        "js-profiling=?1",
        "js-profiling-mode=eager",
        "js-profiling=?0, js-profiling-mode=lazy",
        "other=?1, js-profiling;report-to=endpoint",
    ] {
        assert!(allows_profiling([value].into_iter()), "{value}");
    }
    for value in [
        "",
        "js-profiling=?0",
        "js-profiling=true",
        "js-profiling-mode",
        "js-profiling-mode=unknown, js-profiling",
        "not-js-profiling",
        "js-profiling;=bad",
        r#"other="abc, js-profiling, xyz""#,
    ] {
        assert!(!allows_profiling([value].into_iter()), "{value}");
    }
    assert!(!allows_profiling(
        ["js-profiling", "js-profiling=?0"].into_iter()
    ));
}
