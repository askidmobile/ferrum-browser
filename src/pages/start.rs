//! Start page assets are local: opening a tab never contacts a search
//! provider or fetches icons for the user's bookmarks.
use super::{BrowserStorage, escape_html};
use crate::assets::{icon_svg, short_logo_data_url, summits_data_url};
use ferrum_net::{Url, url::percent_decode};

pub(super) fn label(host: &str) -> &str {
    match host {
        "html.duckduckgo.com" | "duckduckgo.com" => "DuckDuckGo",
        "google.com" | "www.google.com" => "Google",
        "yandex.ru" | "www.yandex.ru" | "ya.ru" => "Яндексе",
        "bing.com" | "www.bing.com" => "Bing",
        _ => host,
    }
}
fn param(encoded: &str) -> Option<String> {
    let text = String::from_utf8(percent_decode(&encoded.replace('+', " "))).ok()?;
    (!text.contains(['\r', '\n', '\0'])).then_some(text)
}
/// Keep existing fields in their original order, including duplicate
/// keys. A GET submission replaces the action's query in HTML.
fn search(template: &str) -> Option<String> {
    const TOKEN: &str = Url::SEARCH_SLOT;
    let mut url = Url::parse_search_template(template)?;
    let placeholder = format!("Поиск в {}", escape_html(label(&url.host)));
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
        <div class="glass">{glass}</div>{fields}<button id="go" class="go" type="submit">Найти</button>
    </form>{listener}"#,
        glass = icon("search", 20)
    ))
}

fn icon(id: &str, size: u32) -> String {
    let name = match id {
        "bookmarks" => "bookmark",
        other => other,
    };
    icon_svg(name, size)
}

fn shortcut(_i: usize, href: &str, title: &str, badge_html: &str) -> String {
    let full = escape_html(title);
    let mut short = title.chars().take(15).collect::<String>();
    if short.len() < title.len() {
        short.push('…');
    }
    format!(
        r#"<a class="shortcut" title="{full}" href="{link}"><div class="badge">{badge_html}</div><div class="caption">{caption}</div></a>"#,
        link = escape_html(href),
        caption = escape_html(&short),
        badge_html = badge_html,
    )
}

fn shortcuts(storage: &BrowserStorage) -> String {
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
        let letter = title
            .chars()
            .next()
            .unwrap_or('•')
            .to_uppercase()
            .to_string();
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
        "Закладки",
        &icon("bookmarks", 22),
    ));
    items.concat()
}

fn tools() -> String {
    [
        ("history", "История"),
        ("downloads", "Загрузки"),
        ("settings", "Настройки"),
    ]
    .into_iter()
    .map(|(id, name)| {
        format!(
            r#"<a href="about:{id}" aria-label="{name}" title="{name}">{icon}<span>{name}</span></a>"#,
            icon = icon(id, 18)
        )
    })
    .collect()
}

pub(super) fn home(storage: &BrowserStorage, dark: bool) -> String {
    let form = search(&storage.settings.search_template)
        .filter(|s| storage.settings.js_enabled || !s.contains("<script>"))
        .unwrap_or_else(|| {
            r#"<div class="hint">Для поиска в адресной строке нажмите Ctrl + L</div>"#.into()
        });
    let theme = if dark { "night" } else { "day" };
    let logo = short_logo_data_url(dark);
    let background = summits_data_url(dark);
    format!(
        r#"<!doctype html><html lang="ru"><head><meta charset="utf-8">
    <title>Новая вкладка</title><style>{css}
    .background{{background-image:url('{background}')}}</style></head>
    <body class="{theme}"><div class="background" aria-hidden="true"></div>
    <nav aria-label="Быстрые действия">{tools}</nav>
    <main>
    <h1><img class="logo" src="{logo}" alt="Ferrum" width="340" height="78"></h1>
    {form}
    <div class="shortcuts">{items}</div>
    </main></body></html>"#,
        css = include_str!("start.css"),
        tools = tools(),
        items = shortcuts(storage)
    )
}
