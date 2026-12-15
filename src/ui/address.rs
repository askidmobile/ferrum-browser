//! Only the canonical URL held by the browser supplies the site identity.
//! Keep the registrable domain and non-default port in view. Remove path,
//! leftmost subdomain labels, then scheme, in that order. Editing and
//! copying still operate on the complete URL.
use super::*;
use crate::assets::FONT_UI;
use ferrum_net::Url;

#[derive(Debug)]
struct Parts {
    prefix: String,
    domain: String,
    path: String,
}

fn elide(s: &str, right: bool, mut fits: impl FnMut(&str) -> bool) -> String {
    // Bound measuring work even for an embedded data URL or a huge label.
    const LIMIT: usize = 768;
    let mut buf;
    let value = if right {
        let start = s.char_indices().rev().nth(LIMIT - 1).map_or(0, |(i, _)| i);
        &s[start..]
    } else {
        let end = s.char_indices().nth(LIMIT).map_or(s.len(), |(i, _)| i);
        &s[..end]
    };
    if value.len() == s.len() && fits(value) {
        return value.into();
    }
    if !fits("…") {
        return String::new();
    }
    let mut points = value.char_indices().map(|(i, _)| i).collect::<Vec<_>>();
    points.push(value.len());
    let mut low = 0;
    let mut high = points.len();
    while high - low > 1 {
        let middle = (low + high) / 2;
        buf = if right {
            format!("…{}", &value[points[points.len() - 1 - middle]..])
        } else {
            format!("{}…", &value[..points[middle]])
        };
        if fits(&buf) {
            low = middle;
        } else {
            high = middle;
        }
    }
    if right {
        format!("…{}", &value[points[points.len() - 1 - low]..])
    } else {
        format!("{}…", &value[..points[low]])
    }
}

pub(crate) fn suffix(
    s: &str,
    fonts: &mut FontSystem,
    size: f32,
    weight: u16,
    available: f32,
) -> String {
    elide(s, true, |text| {
        fonts.measure_text(text, FONT_UI, size, weight, false, 0.) <= available
    })
}

fn parts(url: &Url, full: &str, width: f32, mut measure: impl FnMut(&str, bool) -> f32) -> Parts {
    let scheme = format!("{}://", url.scheme);
    let domain = url.registrable_domain();
    let authority = url.host_header();
    let names = url.host.strip_suffix(&domain).unwrap_or("");
    let site = &authority[names.len()..];
    let mut path = String::new();
    if site.len() > 768 || measure(site, true) > width {
        return Parts {
            prefix: String::new(),
            domain: elide(site, true, |v| measure(v, true) <= width),
            path,
        };
    }
    let space = width - measure(site, true);
    let mut prefix = format!("{scheme}{names}");
    if prefix.len() > 768 || measure(&prefix, false) > space {
        prefix.clear();
        if !names.is_empty() {
            if measure(&format!("{scheme}…."), false) <= space {
                let mut start = names.len();
                // Keep complete labels nearest the registered site. Once
                // the next label would overflow, stop measuring.
                for (idx, _) in names[..names.len() - 1].rmatch_indices('.') {
                    let label = &names[idx + 1..];
                    if label.len() > 768 || measure(&format!("{scheme}….{label}"), false) > space
                    {
                        break;
                    }
                    start = idx + 1;
                }
                prefix = format!("{scheme}….{}", &names[start..]);
            } else if measure("….", false) <= space {
                prefix = "….".into();
            } else if measure("…", false) <= space {
                prefix = "…".into();
            }
        }
    }
    if let Some(raw) = full
        .strip_prefix(&scheme)
        .and_then(|tail| tail.strip_prefix(&authority))
        .filter(|_| prefix.starts_with(&scheme))
    {
        let available = space - measure(&prefix, false);
        path = elide(raw, false, |s| measure(s, false) <= available);
    }
    Parts {
        prefix,
        domain: site.to_owned(),
        path,
    }
}

pub(super) fn display(
    painter: &mut Painter,
    fonts: &mut FontSystem,
    rect: Rect,
    url: &Url,
    full: &str,
    pal: &UiPalette,
) {
    const SIZE: f32 = 14.0;
    let Parts {
        prefix,
        domain,
        path,
    } = parts(url, full, (rect.width - 1.).max(0.), |s, bold| {
        fonts.measure_text(s, FONT_UI, SIZE, if bold { 500 } else { 400 }, false, 0.)
    });
    let (asc, _) = fonts.font_vertical_metrics(FONT_UI, SIZE, 400, false);
    let y = rect.y + ((rect.height - SIZE) * 0.5).max(0.) + asc;
    painter.push_clip(rect.x, rect.y, rect.width, rect.height);
    let mut x = rect.x;
    for (s, w, c) in [
        (&prefix, 400, pal.muted),
        (&domain, 500, pal.text),
        (&path, 400, pal.muted),
    ] {
        x += painter.draw_text(fonts, x, y, s, FONT_UI, SIZE, w, false, 0., c);
    }
    painter.pop_clip();
}

pub(super) fn preview(raw: &str, fonts: &mut FontSystem, width: f32) -> String {
    let measure = |s: &str, _: bool| fonts.measure_text(s, FONT_UI, 12., 400, false, 0.);
    if raw.len() <= 64 * 1024
        && let Ok(url) = Url::parse_web(raw, None)
        && matches!(url.scheme.as_str(), "http" | "https")
    {
        let Parts {
            prefix,
            domain,
            path,
        } = parts(&url, raw, width, measure);
        return prefix + &domain + &path;
    }
    if raw.len() > 64 * 1024 {
        return "Длинная ссылка".into();
    }
    let clean = crate::storage::links::text(raw, 512);
    elide(&clean, false, |s| {
        fonts.measure_text(s, FONT_UI, 12., 400, false, 0.) <= width
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn shown(s: &str, n: usize) -> Parts {
        let url = Url::parse(s).unwrap();
        let p = parts(&url, &url.to_string(), n as f32, |v, _| {
            v.chars().count() as f32
        });
        assert!(p.prefix.chars().count() + p.domain.chars().count() + p.path.chars().count() <= n);
        p
    }
    #[test]
    fn keeps_registered_site_and_port_when_labels_would_hide_them() {
        let s = "https://store.example.com.long-subdomain.tenant.github.io:8443/orders#id";
        let p = shown(s, 34);
        assert_eq!(p.domain, "tenant.github.io:8443");
        assert_eq!(p.prefix, "https://….");
        assert_eq!(p.path, "/o…");
        let p = shown(s, 49);
        assert_eq!(p.prefix, "https://….long-subdomain.");
        let p = shown(s, 22);
        assert_eq!(
            (p.prefix.as_str(), p.domain.as_str()),
            ("…", "tenant.github.io:8443")
        );
        let p = shown(s, 15);
        assert!(p.domain.starts_with('…') && p.domain.ends_with("github.io:8443"));
        assert_eq!(
            shown("http://sub.example.co.uk/path", 32).domain,
            "example.co.uk"
        );
    }
    #[test]
    fn keeps_ascii_idns_and_ipv6_and_limits_long_paths() {
        assert_eq!(
            shown("https://пример.рф/", 34).domain,
            "xn--e1afmkfd.xn--p1ai"
        );
        assert_eq!(shown("http://[::1]:8100/", 25).domain, "[::1]:8100");
        let p = shown("https://important.example/123456789012345", 32);
        assert_eq!(p.path, "/12345…");
        assert_eq!(shown("https://example.com", 1).domain, "…");
        assert_eq!(elide("αβγδε", true, |s| s.chars().count() <= 3), "…δε");
    }
}
