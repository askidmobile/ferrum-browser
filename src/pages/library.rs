//! Locally generated library and profile views. User and server supplied
//! values never enter scripts or styles, and cannot select action handlers.
use super::{BrowserStorage, HttpClient, escape_html as esc, start};
use crate::storage::links::{destination, display_address, text};
use ferrum_net::{SiteDataScope, Url};
use std::fmt::Write;

const SECTIONS: [(&str, &str); 5] = [
    ("bookmarks", "Закладки"),
    ("history", "История"),
    ("downloads", "Загрузки"),
    ("cache", "Данные сайтов"),
    ("settings", "Настройки"),
];

pub(super) fn view(
    name: &str,
    storage: &BrowserStorage,
    http: &HttpClient,
    dark: bool,
) -> (String, String) {
    let mut nav = String::new();
    let mut title = "";
    for (slug, label) in SECTIONS {
        let current = if slug == name {
            title = label;
            " aria-current=\"page\""
        } else {
            ""
        };
        let _ = write!(nav, r#"<a href="about:{slug}"{current}>{label}</a>"#);
    }
    let content = match name {
        "settings" => preferences(storage, dark),
        "cache" => cache(storage, http),
        _ => listing(name, storage),
    };
    let theme = if dark { "dark" } else { "light" };
    let html = format!(
        r#"<!doctype html><html lang="ru"><head><meta charset="utf-8">
    <title>{title}</title><style>{css}</style></head>
    <body class="{theme}"><header><div class="bar">
    <a class="brand" href="about:home" title="Новая вкладка">{mark}<span>Ferrum</span></a>
    <nav>{nav}</nav></div></header>
    <main><h1>{title}</h1>{content}</main></body></html>"#,
        css = include_str!("library.css"),
        mark = start::mark()
    );
    (title.to_owned(), html)
}

fn value(label: &str, display: &str) -> String {
    format!(
        r#"<div class="row"><span>{}</span><strong>{}</strong></div>"#,
        esc(label),
        esc(display)
    )
}
fn link(label: &str, slug: &str, action: &str) -> String {
    format!(
        r#"<a class="row link" href="about:{slug}"><span>{label}</span><strong>{action} ›</strong></a>"#
    )
}
fn preferences(storage: &BrowserStorage, dark: bool) -> String {
    let s = &storage.settings;
    let mut result = String::from(
        r#"<p>Чтобы изменить параметры, нажмите <kbd>Ctrl+,</kbd> или откройте меню справа и выберите «Настройки».</p>
    <h2>Браузер</h2><section class="panel">"#,
    );
    let provider = Url::parse_search_template(&s.search_template)
        .map(|u| {
            if s.custom_engine() == Some(&s.search_template) {
                u.host_header()
            } else {
                s.engine_name().to_owned()
            }
        })
        .unwrap_or_else(|| "Проверьте шаблон поиска".to_owned());
    for (label, display) in [
        ("Поисковая система", provider),
        ("Домашняя страница", display_address(&s.home().to_string())),
        (
            "Тема",
            if dark {
                "Тёмная"
            } else {
                "Светлая"
            }
            .to_owned(),
        ),
        (
            "Панель закладок",
            if s.show_bookmark_bar {
                "Показана"
            } else {
                "Скрыта"
            }
            .to_owned(),
        ),
        (
            "Масштаб новых вкладок",
            format!("{:.0}%", s.default_zoom * 100.),
        ),
        (
            "JavaScript в новых вкладках",
            if s.js_enabled {
                "Включён"
            } else {
                "Отключён"
            }
            .to_owned(),
        ),
    ] {
        result.push_str(&value(label, &display));
    }
    result.push_str("</section><h2>Профиль</h2><section class=\"panel\">");
    result.push_str(&link(
        "Кэш, cookie и локальное хранилище",
        "cache",
        "Открыть",
    ));
    result.push_str(&link("История посещений", "history", "Открыть"));
    result.push_str(&link("Загруженные файлы", "downloads", "Открыть"));
    result.push_str("</section>");
    result.push_str(r#"<p>Чтобы очистить данные одного сайта, откройте его и нажмите значок слева от адреса. Здесь и на странице «Данные сайтов» этот значок управляет всем профилем.</p>"#);
    result
}

fn bytes(n: u64) -> String {
    match n {
        0..=1023 => format!("{n} Б"),
        1024..=1048575 => format!("{:.1} КиБ", n as f64 / 1024.),
        _ => format!("{:.2} МиБ", n as f64 / 1048576.),
    }
}
fn meter(label: &str, n: usize, limit: usize, count: usize) -> String {
    let percent = if limit == 0 {
        0.
    } else {
        (100. * n as f64 / limit as f64).clamp(0., 100.)
    };
    format!(
        r#"<div class="meter"><div>{label}</div><div class="amount">{used}</div>
       <div class="track"><div class="used" style="width:{percent:.2}%"></div></div>
       <div class="sub">Лимит {max} МиБ · Записей {count}</div></div>"#,
        used = bytes(n as u64),
        max = limit >> 20
    )
}
fn cache(storage: &BrowserStorage, http: &HttpClient) -> String {
    let stats = http.cache.stats();
    let local = storage.origin_storage.scope_bytes(&SiteDataScope::all());
    let mut out = String::from(
        r#"<p>Значения на момент открытия страницы. Для обновления нажмите <kbd>F5</kbd>.</p>
    <div class="meters">"#,
    );
    out.push_str(&meter(
        "HTTP-кэш в памяти",
        stats.total_bytes,
        stats.memory_limit,
        stats.entries,
    ));
    out.push_str(&meter(
        "HTTP-кэш на диске",
        stats.disk_bytes,
        stats.disk_limit,
        stats.disk_entries,
    ));
    out.push_str(r#"</div><p class="note">Для очистки всего профиля нажмите значок слева от адреса. Чтобы удалить данные только одного сайта, откройте этот сайт и нажмите тот же значок.</p>
    <h2>Хранилище сайтов</h2><section class="panel">"#);
    out.push_str(&value(
        "Файлы cookie",
        &http.cookies.total_count().to_string(),
    ));
    out.push_str(&value("localStorage во всём профиле", &bytes(local as u64)));
    out.push_str(r#"</section><p>Лимит 5 МиБ относится к строкам localStorage в отдельной области хранения. Кэш страниц и видеобуферы учитываются отдельно.</p>
    <h2>Видео и аудио</h2><section class="panel">"#);
    for (label, display) in [
        (
            "В активных буферах Media Source Extensions",
            bytes(stats.mse_retained as u64),
        ),
        ("Передано в буферы за сеанс", bytes(stats.mse_appended)),
        (
            "Фрагменты HTTP Range в памяти",
            bytes(stats.range_bytes as u64),
        ),
        (
            "Фрагменты HTTP Range на диске",
            bytes(stats.disk_range_bytes as u64),
        ),
        ("Диапазонов получено из кэша", stats.range_hits.to_string()),
    ] {
        out.push_str(&value(label, &display));
    }
    out.push_str(r#"</section><p>Фрагменты входят в объём HTTP-кэша. Буферы плеера освобождаются при закрытии страницы. При повторном открытии сайт может запросить видео заново.</p>
    <h2>Запросы</h2><section class="panel">"#);
    for (label, n) in [
        ("Из кэша", stats.hits),
        ("Подтверждено сервером", stats.revalidations),
        ("Промахи кэша", stats.misses),
    ] {
        out.push_str(&value(label, &n.to_string()));
    }
    out.push_str(r#"</section><h2>Ресурсы в памяти</h2><p>До 60 записей без параметров запроса и фрагментов адресов.</p><section class="panel resources">"#);
    let items = http.cache.list_entries();
    if items.is_empty() {
        out.push_str(r#"<div class="empty">Кэш в памяти пока пуст</div>"#);
    }
    for (address, size, tag, fresh) in items.into_iter().take(60) {
        let address = esc(&display_address(&address));
        let status = if fresh {
            "Готов"
        } else {
            "Нужна проверка"
        };
        let validator = if tag.is_some() { " · ETag" } else { "" };
        let _ = write!(
            out,
            r#"<div class="entry"><div class="info"><div class="title">{address}</div>
          <div class="sub">{status}{validator}</div></div><div class="minor">{}</div></div>"#,
            bytes(size as u64)
        );
    }
    out.push_str("</section>");
    out
}

fn entry(out: &mut String, raw: &str, name: &str, download: Option<(&str, usize)>) {
    let link = if download.is_none() {
        destination(raw)
    } else {
        None
    };
    let address = display_address(raw);
    let title = if name.is_empty() || raw == name {
        text(&address, 128)
    } else {
        text(name, 220)
    };
    let badge = esc(&title
        .trim_start()
        .chars()
        .next()
        .unwrap_or('•')
        .to_uppercase()
        .to_string());
    let mut sub = address;
    let mut minor = String::new();
    if let Some((path, size)) = download {
        sub.push_str("  ·  ");
        sub.push_str(&text(path, 160));
        minor = bytes(size as u64);
    }
    if let Some(url) = &link {
        let _ = write!(
            out,
            r#"<a class="entry" rel="noreferrer" href="{}">"#,
            esc(&url.to_string())
        );
    } else {
        out.push_str(r#"<div class="entry">"#);
    }
    let _ = write!(
        out,
        r#"<div class="badge">{badge}</div><div class="info"><div class="title">{}</div>
       <div class="sub">{}</div></div><div class="minor">{minor}</div>"#,
        esc(&title),
        esc(&sub)
    );
    out.push_str(if link.is_some() { "</a>" } else { "</div>" });
}

fn listing(name: &str, storage: &BrowserStorage) -> String {
    let (count, desc, empty) = match name {
        "bookmarks" => (
            storage.bookmarks.len(),
            "Чтобы добавить или убрать закладку на открытой странице, нажмите Ctrl + D.",
            "Пока нет закладок",
        ),
        "history" => (
            storage.history.len(),
            "Последние посещения в этом профиле. Новые записи вверху.",
            "История посещений пуста",
        ),
        _ => (
            storage.downloads.len(),
            "Файлы сохраняются в папку browser_data/downloads.",
            "Загруженных файлов пока нет",
        ),
    };
    let mut out = format!("<p>{desc}</p>");
    if count == 0 {
        let _ = write!(out, r#"<div class="panel empty">{empty}</div>"#);
        return out;
    }
    let filter = storage.settings.js_enabled;
    if filter {
        out.push_str(r#"<input type="search" id="filter" placeholder="Поиск по названию или адресу" aria-label="Поиск в списке" autocomplete="off">"#);
    } else {
        out.push_str("<p>Для поиска по странице нажмите Ctrl + F.</p>");
    }
    out.push_str(r#"<section id="items" class="panel">"#);
    let mut n = 0;
    // Bound the generated document even for a manually imported profile.
    let mut add = |url: &str, title: &str, details: Option<(&str, usize)>| {
        if out.len() > 4 * 1024 * 1024 || n >= 1000 {
            return false;
        }
        entry(&mut out, url, title, details);
        n += 1;
        true
    };
    match name {
        "bookmarks" => {
            for b in &storage.bookmarks {
                if !add(&b.url, &b.title, None) {
                    break;
                }
            }
        }
        "history" => {
            for h in storage.history.iter().rev() {
                if !add(&h.url, &h.title, None) {
                    break;
                }
            }
        }
        _ => {
            for d in storage.downloads.iter().rev() {
                if !add(&d.url, &d.filename, Some((&d.saved_rel_path, d.size_bytes))) {
                    break;
                }
            }
        }
    }
    out.push_str(r#"<div id="no-results" class="empty" hidden>Ничего не найдено</div></section>"#);
    if n < count {
        let _ = write!(out, "<p>Показано {n} из {count}</p>");
    }
    if filter {
        out.push_str(
            r#"<script>
        const box=document.getElementById('filter');
        const rows=document.querySelectorAll('#items .entry');
        const empty=document.getElementById('no-results');
        box.addEventListener('input',()=>{
            const q=box.value.trim().toLowerCase();
            let found=false;
            for(const row of rows) {
                if(row.textContent.toLowerCase().includes(q)) {
                    row.removeAttribute('hidden');
                    found=true;
                } else row.setAttribute('hidden','');
            }
            if(found) empty.setAttribute('hidden','');
            else empty.removeAttribute('hidden');
        });
        </script>"#,
        );
    }
    out
}
