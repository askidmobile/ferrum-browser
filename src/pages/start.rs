//! Start page assets are local: opening a tab never contacts a search
//! provider or fetches icons for the user's bookmarks.
use super::{BrowserStorage, escape_html};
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
        glass = icon("search", 22)
    ))
}

fn icon(id: &str, size: u32) -> String {
    let path = match id {
        "search" => r#"<circle cx="10.5" cy="10.5" r="7"/><path d="M16 16 L21 21"/>"#,
        "bookmarks" => r#"<path d="M6 4 Q6 3 8 3 L16 3 Q18 3 18 5 L18 21 L12 17 L6 21 Z"/>"#,
        "history" => r#"<path d="M3 5 L3 10 L8 10 M3 10 A9 9 0 1 1 4 16 M12 7 L12 12 L15 14"/>"#,
        "downloads" => r#"<path d="M12 3 L12 15 M7 10 L12 15 L17 10 M4 15 L4 20 L20 20 L20 15"/>"#,
        "settings" => {
            r#"<path d="M3 7 H7 M13 7 H21 M3 17 H12 M18 17 H21"/><circle cx="10" cy="7" r="3"/><circle cx="15" cy="17" r="3"/>"#
        }
        _ => "",
    };
    format!(
        r#"<svg width="{size}" height="{size}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">{path}</svg>"#
    )
}
pub(super) fn mark() -> &'static str {
    r##"<svg width="58" height="58" viewBox="0 0 64 64" aria-hidden="true">
    <path fill="#3688ff" d="M6 16 L23 6 L59 6 L50 21 L23 21 L23 49 L6 59 Z"/>
    <path fill="#80e2ff" d="M6 16 L23 6 L59 6 L42 16 Z"/>
    <path fill="#335bdd" d="M6 16 L23 21 L23 49 L6 59 Z"/>
    <path fill="#42caff" d="M23 28 L45 28 L37 41 L23 41 Z"/>
    <path fill="#2564d6" d="M23 28 L37 41 L23 41 Z"/>
    </svg>"##
}
fn shortcut(i: usize, href: &str, title: &str, icon: &str) -> String {
    let full = escape_html(title);
    let mut short = title.chars().take(15).collect::<String>();
    if short.len() < title.len() {
        short.push('…');
    }
    format!(
        r#"<a class="shortcut" title="{full}" href="{link}"><div class="badge c{color}">{icon}</div><div class="caption">{caption}</div></a>"#,
        link = escape_html(href),
        color = i % 5,
        caption = escape_html(&short)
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
        &icon("bookmarks", 24),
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
            r#"<a href="about:{id}" aria-label="{name}" title="{name}">{}<span>{name}</span></a>"#,
            icon(id, 18)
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
    format!(
        r#"<!doctype html><html lang="ru"><head><meta charset="utf-8">
    <title>Новая вкладка</title><style>{css}</style></head>
    <body class="{theme}"><div class="background">{art}</div>
    <nav>{tools}</nav>
    <main>
    <h1>{mark}<span>Ferrum</span></h1>
    {form}
    <div class="shortcuts">{items}</div>
    </main></body></html>"#,
        css = include_str!("start.css"),
        art = landscape(dark),
        tools = tools(),
        mark = mark(),
        items = shortcuts(storage)
    )
}

// Panoramic ridgelines share a view box. Using paths keeps the artwork
// crisp at arbitrary scale without a full-window bitmap in the executable.
fn landscape(dark: bool) -> String {
    let [sun, far, rock, lit, snow, shadow, middle, front, ground] = if dark {
        [
            "#ffdeb2", "#4774a7", "#2e5386", "#4074aa", "#82a7d1", "#244578", "#1f3866", "#162a51",
            "#0c1a36",
        ]
    } else {
        [
            "#fff8d7", "#c5d7e8", "#a1bcd8", "#b4cce2", "#f9fbff", "#87a9ce", "#789dc5", "#537dae",
            "#395d8d",
        ]
    };
    format!(
        r##"<div class="ridge">
        <svg class="sun" width="162" height="162" viewBox="-81 -81 162 162" aria-hidden="true">
        <circle r="81" fill="{sun}" opacity="0.045"/>
        <circle r="58" fill="{sun}" opacity="0.08"/>
        <circle r="41" fill="{sun}"/>
        </svg>
        <svg class="hills" width="1440" height="414" viewBox="0 0 1440 414" preserveAspectRatio="none" aria-hidden="true">
        <path fill="{far}" d="M0 149L98 109L187 164L248 143L333 180L394 171L431 191L463 185L533 223L586 209L618 216L650 203L735 223L789 193L832 207L866 182L902 186L998 111L1038 127L1068 115L1108 143L1148 120L1273 154L1440 61V414H0Z"/>
        <path fill="{rock}" d="M0 69L91 127L134 97L167 109L216 73L298 142L328 138L415 193L455 209L498 210L611 251L714 242L858 258L944 199L998 182L1085 133L1113 143L1169 91L1205 84L1263 23L1291 52L1322 66L1350 104L1380 88L1440 119V414H0Z"/>
        <path fill="{lit}" d="M826 269L966 190L998 182L1085 133L1113 143L1169 91L1205 84L1263 23L1238 82L1217 106L1195 157L1147 180L1088 189L1048 213L1003 217L955 244Z"/>
        <path fill="{shadow}" d="M1263 23L1291 52L1322 66L1350 104L1380 88L1440 119V277L1280 214L1231 153L1244 122L1238 82Z"/>
        <path fill="{snow}" d="M1145 114L1169 91L1205 84L1263 23L1291 52L1322 66L1336 86L1306 70L1314 86L1281 63L1261 47L1267 66L1233 98L1242 72L1210 100L1190 129L1194 97L1174 104L1161 100Z"/>
        <path fill="{lit}" d="M1263 23L1261 47L1267 66L1233 98L1250 59L1243 60Z"/>
        <path fill="{shadow}" d="M0 69L91 127L134 97L167 109L216 73L170 130L153 190L196 219L256 225L418 285L0 246Z"/>
        <path fill="{snow}" d="M119 109L134 97L167 109L216 73L270 119L244 111L218 92L226 109L200 101L174 134L184 109L161 122L142 106Z"/>
        <path fill="{middle}" d="M0 153Q82 153 174 199T309 220Q328 207 361 223T471 239Q525 251 602 277L790 309Q860 279 917 268L963 242L1011 236L1053 215L1121 177L1173 165L1208 149L1287 148L1341 111L1380 122L1440 96V414H0Z"/>
        <path fill="{front}" d="M0 172C120 223 185 186 333 249C416 287 533 270 648 323L813 348C920 333 967 301 1033 282C1112 257 1159 209 1278 209C1343 209 1386 183 1440 156V414H0Z"/>
        <path fill="{ground}" d="M0 239C211 238 303 345 529 345C641 345 686 388 851 365C1038 339 1099 322 1248 274L1330 251L1440 229V414H0Z"/>
    </svg></div>"##
    )
}
