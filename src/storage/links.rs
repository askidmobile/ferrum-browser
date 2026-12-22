//! All profile links are data, even when the author controls the title.
//! Never interpret them as script, search terms, or inline documents.
use crate::i18n::Language;
use ferrum_net::Url;

pub(crate) fn text(value: &str, limit: usize) -> String {
    let mut clean = value.chars().take(limit.saturating_mul(8).saturating_add(1))
        .filter(|c| !c.is_control() && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'));
    let mut s = clean.by_ref().take(limit).collect::<String>();
    if clean.next().is_some() {
        s.push('…');
    }
    s
}

// Profile entries are imported data. An untrusted heading cannot turn
// the browser's own history, downloads or bookmark view into a script.
pub(crate) fn destination(input: &str) -> Option<Url> {
    if input.len() > 64 * 1024 || input.chars().any(char::is_control) {
        return None;
    }
    let u = Url::parse_web(input, None).ok()?;
    match u.scheme.as_str() {
        "http" | "https" if !u.host.is_empty() && !u.includes_credentials() => Some(u),
        "about"
            if matches!(
                input,
                "about:bookmarks"
                    | "about:history"
                    | "about:downloads"
                    | "about:settings"
                    | "about:cache"
                    | "about:home"
                    | "about:blank"
                    | "about:webgl"
                    | "about:wasm"
                    | "about:demo"
                    | "about:ferrum"
                    | "about:help"
            ) =>
        {
            Some(u)
        }
        _ => None,
    }
}

pub(crate) fn display_address(raw: &str, lang: Language) -> String {
    if let Some(mut u) = destination(raw) {
        u.query = None;
        u.fragment = None;
        let origin = u.origin();
        if origin.len() > 140 && matches!(u.scheme.as_str(), "http" | "https") {
            return compact_host(&u.host_header(), 134);
        }
        return text(&u.to_string(), 148);
    }
    let s = lang.strings();
    match raw.split_once(':').map(|v| v.0) {
        Some("file") => s.address_local_file.to_owned(),
        Some("data") => s.address_embedded_doc.to_owned(),
        _ => s.address_unavailable.to_owned(),
    }
}

/// Native toolbar and home button can also open local sandbox documents.
/// A generated page must use destination() instead.
pub(crate) fn native_destination(raw: &str) -> Option<Url> {
    destination(raw).or_else(|| {
        if raw.len() > 64 * 1024 || !raw.starts_with("file:///") {
            return None;
        }
        let url = Url::parse(raw).ok()?;
        (url.scheme == "file" && url.host.is_empty()).then_some(url)
    })
}

// Keep the tail of a DNS name. Prefer dropping complete subdomain labels.
fn compact_host(host: &str, max: usize) -> String {
    if host.len() <= max {
        return host.to_owned();
    }
    let tail = host
        .char_indices()
        .rev()
        .nth(max.saturating_sub(4))
        .map_or(host, |(i, _)| &host[i..]);
    let end = tail
        .split_once('.')
        .map(|(_, r)| r)
        .filter(|r| r.contains('.'))
        .unwrap_or(tail);
    format!("…{end}")
}

pub(crate) fn suggested(title: &str, raw: &str, query: &str, lang: Language) -> Option<(String, String)> {
    if raw.len() > 64 * 1024 {
        return None;
    }
    let caption = text(title, 160);
    if !caption.to_lowercase().contains(query) && !raw.to_lowercase().contains(query) {
        return None;
    }
    let url = native_destination(raw)?;
    let caption = if title.trim().is_empty() || title == raw {
        display_address(raw, lang)
    } else {
        caption
    };
    Some((caption, url.to_string()))
}

impl super::BrowserSettings {
    pub(crate) fn home(&self) -> Url {
        native_destination(&self.home_url)
            .or_else(|| {
                // Preserve bare domains accepted by the legacy preferences file.
                let candidate = Url::from_user_input(&self.home_url, "");
                if matches!(candidate.scheme.as_str(), "http" | "https") {
                    Some(candidate)
                } else {
                    None
                }
            })
            .unwrap_or_else(|| Url::parse("about:home").unwrap())
    }
}
