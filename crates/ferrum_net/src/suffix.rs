//! Registrable domains for cookies and schemeful site boundaries.
//! Exact, wildcard and exception rules include both ICANN and PRIVATE.
//! The unmodified MPL 2.0 data file is from https://publicsuffix.org/list/public_suffix_list.dat.
use std::{collections::HashSet, sync::OnceLock};

#[derive(Default)]
struct Rules {
    exact: HashSet<String>,
    wildcard: HashSet<String>,
    exception: HashSet<String>,
    depth: usize,
}

fn rules() -> &'static Rules {
    static RULES: OnceLock<Rules> = OnceLock::new();
    RULES.get_or_init(|| {
        let mut rules = Rules::default();
        for line in include_str!("public_suffix_list.dat")
            .lines()
            .map(str::trim)
        {
            if line.is_empty() || line.starts_with("//") {
                continue;
            }
            let (target, name) = if let Some(v) = line.strip_prefix('!') {
                (&mut rules.exception, v)
            } else if let Some(v) = line.strip_prefix("*.") {
                (&mut rules.wildcard, v)
            } else {
                (&mut rules.exact, line)
            };
            let ascii = crate::unicode::to_ascii(name).expect("invalid bundled public suffix");
            rules.depth = rules.depth.max(ascii.split('.').count());
            target.insert(ascii);
        }
        // Keep Ferrum's earlier conservative boundary for shared AWS services.
        rules.exact.insert("amazonaws.com".into());
        rules
    })
}

// Return offsets of the prevailing suffix and the registrable domain.
// Only inspect as many labels as can occur in a rule, even for non-DNS URLs.
fn boundaries(name: &str) -> (usize, usize) {
    if !name.contains('.') || name.starts_with('[') || name.parse::<std::net::Ipv4Addr>().is_ok() {
        return (0, 0);
    }
    let rules = rules();
    let starts = name
        .rmatch_indices('.')
        .map(|(i, _)| i + 1)
        .chain(std::iter::once(0))
        .take(rules.depth + 2)
        .collect::<Vec<_>>();
    let mut suffix = 0;
    for (i, &start) in starts.iter().take(rules.depth).enumerate() {
        let part = &name[start..];
        if rules.exception.contains(part) {
            suffix = i.saturating_sub(1);
            break;
        }
        if rules.exact.contains(part) {
            suffix = i;
        }
        if i + 1 < starts.len() && rules.wildcard.contains(part) {
            suffix = i + 1;
        }
    }
    (starts[suffix], starts.get(suffix + 1).copied().unwrap_or(0))
}

pub fn is_public_suffix(domain: &str) -> bool {
    let name = domain.trim_matches('.');
    if name.is_empty() || name.contains("..") {
        return true;
    }
    if name.eq_ignore_ascii_case("localhost")
        || name.starts_with('[')
        || name.parse::<std::net::Ipv4Addr>().is_ok()
    {
        return false;
    }
    crate::unicode::to_ascii(name).is_none_or(|d| boundaries(&d).0 == 0)
}

pub fn registrable_domain_for_host(host: &str) -> String {
    let Some(name) = crate::unicode::to_ascii(host) else {
        return host.to_owned();
    };
    let trimmed = name.strip_suffix('.').unwrap_or(&name);
    if trimmed.is_empty() || trimmed.starts_with('.') || trimmed.contains("..") {
        return name;
    }
    let start = boundaries(trimmed).1;
    name[start..].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wildcard_exceptions_private_names_and_idna() {
        assert!(rules().exact.len() > 9900);
        for (name, domain) in [
            ("a.b.example.co.uk", "example.co.uk"),
            ("a.city.kawasaki.jp", "city.kawasaki.jp"),
            ("a.b.c.kawasaki.jp", "b.c.kawasaki.jp"),
            ("y.x.www.ck", "www.ck"),
            ("x.a.b.ck", "a.b.ck"),
            ("shop.static.example.github.io", "example.github.io"),
            ("a.b.s3.amazonaws.com", "b.s3.amazonaws.com"),
            ("mail.ПРИМЕР.рф", "xn--e1afmkfd.xn--p1ai"),
            ("x.unknown.test.", "unknown.test."),
            ("127.0.0.1", "127.0.0.1"),
        ] {
            assert_eq!(registrable_domain_for_host(name), domain, "{name}");
        }
        for zone in [
            "a.kawasaki.jp",
            "co.uk",
            "blogspot.com",
            "рф",
            "公司.cn",
            "pages.dev",
            "github.io",
        ] {
            assert!(is_public_suffix(zone), "{zone}");
        }
        for host in [
            "www.ck",
            "alice.github.io",
            "example.org",
            "city.kawasaki.jp",
        ] {
            assert!(!is_public_suffix(host), "{host}");
        }
    }
}
