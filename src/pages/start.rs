//! Start page assets are local: opening a tab never contacts a search
//! provider or fetches icons for the user's bookmarks.
use super::{BrowserStorage, escape_html};
use crate::assets::{icon_svg, short_logo_data_url, summits_data_url};
use crate::i18n::Language;
use ferrum_net::{Url, url::percent_decode};

pub(super) fn label(host: &str, lang: Language) -> (&str, bool) {
    match host {
        "html.duckduckgo.com" | "duckduckgo.com" => ("DuckDuckGo", false),
        "google.com" | "www.google.com" => ("Google", false),
        "yandex.ru" | "www.yandex.ru" | "ya.ru" => (lang.strings().engine_yandex, true),
        "bing.com" | "www.bing.com" => ("Bing", false),
        _ => (host, false),
    }
}

fn param(encoded: &str) -> Option<String> {
    let text = String::from_utf8(percent_decode(&encoded.replace('+', " "))).ok()?;
    (!text.contains(['\r', '\n', '\0'])).then_some(text)
}

/// Keep existing fields in their original order, including duplicate
/// keys. A GET submission replaces the action's query in HTML.
fn search(template: &str, lang: Language) -> Option<String> {
    const TOKEN: &str = Url::SEARCH_SLOT;
    let s = lang.strings();
    let mut url = Url::parse_search_template(template)?;
    let (engine, is_yandex) = label(&url.host, lang);
    let placeholder = escape_html(&s.search_placeholder(engine, is_yandex));
    let mut fields = String::new();
    let mut found = false;
    let query = url.query.take().unwrap_or_default();
    for field in query.split('&').filter(|s| !s.is_empty()) {
        let (name, value) = field.split_once('=').unwrap_or((field, ""));
        let name = param(name)?;
        if name.is_empty() || name.contains(TOKEN) {
            return None;
        }
        let name = escape_html(&name);
        if value == TOKEN {
            found = true;
            fields.push_str(&format!(r#"<input id="term" type="search" class="query" name="{name}" placeholder="{placeholder}" aria-label="{placeholder}" autocomplete="off" required>"#));
        } else {
            let value = escape_html(&param(value)?);
            fields.push_str(&format!(
                r#"<input type="hidden" name="{name}" value="{value}">"#
            ));
        }
    }
    let mut listener = "";
    if !found {
        // Templates with path or fragment placeholders need explicit
        // substitution. Keep data in an escaped attribute, never in code.
        let action = escape_html(template);
        fields = format!(
            r#"<input id="term" type="search" class="query" data-address="{action}" placeholder="{placeholder}" aria-label="{placeholder}" autocomplete="off" required>"#
        );
        listener = r#"<script>
        document.getElementById('search').addEventListener('submit',e=>{
          e.preventDefault();
          const field=document.getElementById('term');
          const q=encodeURIComponent(field.value.trim()).replace(/%20/g,'+');
          if(q) location.assign(field.getAttribute('data-address').replace('{query}',q));
        });
        </script>"#;
    }
    let action = if found {
        escape_html(&url.to_string())
    } else {
        "about:blank".into()
    };
    Some(format!(
        r#"<form id="search" role="search" action="{action}" method="get" rel="noreferrer">
        <div class="glass">{glass}</div>{fields}<button id="go" class="go" type="submit">{btn}</button>
    </form>{listener}"#,
        glass = icon("search", 20),
        btn = escape_html(s.start_search_btn),
    ))
}

fn icon(id: &str, size: u32) -> String {
    let name = match id {
        "bookmarks" => "bookmark",
        other => other,
    };
    icon_svg(name, size)
}

fn truncate_graphemes(text: &str, max_clusters: usize) -> String {
    let mut boundaries = ferrum_render::text::grapheme_boundaries(text);
    // `grapheme_boundaries` yields 0, end_of_1, end_of_2, ..., text.len().
    if let Some(cut) = boundaries.nth(max_clusters)
        && cut < text.len()
    {
        return format!("{}…", &text[..cut]);
    }
    text.to_owned()
}

fn first_grapheme_upper(text: &str) -> String {
    let mut boundaries = ferrum_render::text::grapheme_boundaries(text);
    let _ = boundaries.next();
    let end = boundaries.next().unwrap_or(0);
    if end == 0 {
        return "•".to_owned();
    }
    text[..end].to_uppercase()
}

fn shortcut(_i: usize, href: &str, title: &str, badge_html: &str) -> String {
    let full = escape_html(title);
    let short = truncate_graphemes(title, 15);
    format!(
        r#"<a class="shortcut" title="{full}" href="{link}"><div class="badge">{badge_html}</div><div class="caption">{caption}</div></a>"#,
        link = escape_html(href),
        caption = escape_html(&short),
        badge_html = badge_html,
    )
}

fn shortcuts(storage: &BrowserStorage, lang: Language) -> String {
    let mut items = Vec::new();
    for b in &storage.bookmarks {
        let Some(url) = crate::storage::links::destination(&b.url) else {
            continue;
        };
        if !matches!(url.scheme.as_str(), "http" | "https") {
            continue;
        }
        let title = if b.title.trim().is_empty() {
            &url.host
        } else {
            b.title.trim()
        };
        let title = crate::storage::links::text(title, 160);
        let letter = first_grapheme_upper(&title);
        items.push(shortcut(
            items.len(),
            &url.to_string(),
            &title,
            &escape_html(&letter),
        ));
        if items.len() == 5 {
            break;
        }
    }
    items.push(shortcut(
        5,
        "about:bookmarks",
        lang.strings().bookmarks,
        &icon("bookmarks", 22),
    ));
    items.concat()
}

fn tools(lang: Language) -> String {
    let s = lang.strings();
    [
        ("history", s.history),
        ("downloads", s.downloads),
        ("settings", s.settings),
    ]
    .into_iter()
    .map(|(id, name)| {
        let name = escape_html(name);
        format!(
            r#"<a href="about:{id}" aria-label="{name}" title="{name}">{icon}<span>{name}</span></a>"#,
            icon = icon(id, 18)
        )
    })
    .collect()
}

/// Footer of the start page: build version, author's website and repository.
/// Links make no requests until the user clicks one.
fn footer() -> String {
    format!(
        r#"<a href="about:ferrum">Ferrum Browser {version}</a><a href="{website}" rel="noreferrer">{website_label}</a><a href="{repository}" rel="noreferrer">GitHub</a>"#,
        version = super::VERSION,
        website = escape_html(super::WEBSITE_URL),
        website_label = escape_html(&super::host_label(super::WEBSITE_URL)),
        repository = escape_html(super::REPOSITORY_URL),
    )
}

pub(super) fn home(storage: &BrowserStorage, dark: bool) -> String {
    let lang = storage.settings.language;
    let s = lang.strings();
    let form = search(&storage.settings.search_template, lang)
        .filter(|s| storage.settings.js_enabled || !s.contains("<script>"))
        .unwrap_or_else(|| {
            format!(
                r#"<div class="hint">{}</div>"#,
                escape_html(s.start_no_search_hint)
            )
        });
    let theme = if dark { "night" } else { "day" };
    let logo = short_logo_data_url(dark);
    let background = summits_data_url(dark);
    let motion = if storage.settings.home_motion_override() {
        r#" data-motion="on""#
    } else {
        ""
    };
    let parallax = if storage.settings.js_enabled {
        concat!("<script>", include_str!("start.js"), "</script>")
    } else {
        ""
    };
    format!(
        r#"<!doctype html><html lang="{lang_code}" dir="{dir}"><head><meta charset="utf-8">
    <title>{title}</title><style>{css}</style></head>
    <body class="{theme}"{motion}><div class="scene" aria-hidden="true"><img class="background" src="{background}" alt=""></div>
    <nav aria-label="{nav_aria}">{tools}</nav>
    <main>
    <h1><span class="logo"><img src="{logo}" alt="Ferrum" width="340" height="78">
    <canvas class="shine" width="680" height="156" aria-hidden="true"></canvas></span></h1>
    {form}
    <div class="shortcuts">{items}</div>
    </main>{parallax}<footer>{footer}</footer></body></html>"#,
        lang_code = lang.code(),
        dir = lang.dir(),
        title = escape_html(s.new_tab),
        nav_aria = escape_html(s.start_quick_actions_aria),
        css = include_str!("start.css"),
        tools = tools(lang),
        items = shortcuts(storage, lang),
        footer = footer()
    )
}
