//! Locally generated library and profile views. User and server supplied
//! values never enter scripts or styles, and cannot select action handlers.
use super::{BrowserStorage, HttpClient, escape_html as esc};
use crate::assets::{icon_svg, short_logo_data_url};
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
    let logo = short_logo_data_url(dark);
    let html = format!(
        r#"<!doctype html><html lang="ru"><head><meta charset="utf-8">
    <title>{title}</title><style>{css}</style></head>
    <body class="{theme}"><header><div class="bar">
    <a class="brand" href="about:home" title="Новая вкладка"><img class="logo" src="{logo}" alt="Ferrum" width="146" height="34"></a>
    <nav aria-label="Разделы">{nav}</nav></div></header>
    <main><h1>{title}</h1>{content}</main></body></html>"#,
        css = include_str!("library.css"),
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
        r#"<div class="lead"><button type="button" id="edit-preferences" aria-haspopup="menu">Изменить настройки</button>
        <kbd>Ctrl+,</kbd></div>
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
    result.push_str(r#"<p class="lead">Чтобы очистить данные одного сайта, откройте его и нажмите значок слева от адреса. Здесь и на странице «Данные сайтов» этот значок управляет всем профилем.</p>"#);
    result
}

fn bytes(n: u64) -> String {
    match n {
        0..=1023 => format!("{n} Б"),
        1024..=1048575 => format!("{:.1} КиБ", n as f64 / 1024.).replace('.', ","),
        _ => format!("{:.2} МиБ", n as f64 / 1048576.).replace('.', ","),
    }
}

/// Размер загруженного файла в десятичных единицах, как в макете.
fn download_size(n: usize) -> String {
    if n < 1024 {
        format!("{n} Б")
    } else if n < 1024 * 1024 {
        format!("{} КБ", (n as f64 / 1024.0).round() as u64)
    } else {
        format!("{:.1} МБ", n as f64 / 1048576.0).replace('.', ",")
    }
}

/// Сокращает длинное имя файла посередине, сохраняя расширение.
fn middle_shorten(name: &str, max_chars: usize) -> String {
    let count = name.chars().count();
    if count <= max_chars {
        return name.to_owned();
    }
    let ext = match name.rfind('.') {
        Some(pos)
            if pos > 0
                && pos + 1 < name.len()
                && name[pos + 1..].chars().count() <= 12
                && !name[pos + 1..].contains(['/', '\\']) =>
        {
            &name[pos..]
        }
        _ => "",
    };
    let ext_len = ext.chars().count();
    let keep = max_chars.saturating_sub(ext_len + 1);
    if keep < 4 {
        return format!(
            "{}…",
            name.chars().take(max_chars.saturating_sub(1)).collect::<String>()
        );
    }
    let stem = &name[..name.len() - ext.len()];
    let stem_count = stem.chars().count();
    let left = keep.div_ceil(2);
    let right = keep - left;
    let prefix: String = stem.chars().take(left).collect();
    let suffix: String = stem.chars().skip(stem_count.saturating_sub(right)).collect();
    format!("{prefix}…{suffix}{ext}")
}

fn file_icon(name: &str) -> &'static str {
    let ext = name
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "avif" => "photo",
        "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" => "archive",
        _ => "file",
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
        r#"<p class="lead"><span>Данные на момент открытия страницы</span><a class="refresh" href="about:cache">Обновить</a><kbd>F5</kbd></p>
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
    out.push_str(r#"</div><h2>Запросы за сеанс</h2><section class="panel cache-counts">"#);
    for (label, n) in [
        ("Из кэша без сети", stats.hits),
        ("Подтверждено сервером", stats.revalidations),
        ("Промахи кэша", stats.misses),
    ] {
        let _ = write!(out, r#"<div class="counter"><strong>{n}</strong><span>{label}</span></div>"#);
    }
    out.push_str(r#"</section><p>При ответе 304 браузер использует сохранённую копию. Если в кэше нет подходящей записи, браузер запрашивает ресурс у сервера.</p>
    <h2>Хранилище сайтов</h2><section class="panel">"#);
    out.push_str(&value(
        "Файлы cookie",
        &http.cookies.total_count().to_string(),
    ));
    out.push_str(&value("localStorage во всём профиле", &bytes(local as u64)));
    out.push_str(r#"</section><p>Для localStorage действует лимит 5 МиБ на область хранения. Кэш страниц и видеобуферы учитываются отдельно.</p>
    <p class="note">Чтобы очистить кэш или данные всех сайтов, нажмите значок Ferrum слева от адреса. Чтобы выбрать один сайт, откройте его и нажмите значок рядом с адресом.</p>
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
    <h2>Ресурсы в памяти</h2><p class="lead">До 60 записей без параметров запроса и фрагментов адресов.</p><section class="panel resources">"#);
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
            r#"<div class="entry"><div class="badge">{}</div><div class="info"><div class="title">{address}</div>
          <div class="sub">{status}{validator}</div></div><div class="minor">{}</div></div>"#,
            icon_svg("file", 20),
            bytes(size as u64)
        );
    }
    out.push_str("</section>");
    out
}

/// Короткий адрес источника для списка загрузок: `хост / каталог`.
fn source_label(raw: &str) -> String {
    if let Ok(url) = Url::parse_web(raw, None) {
        let host = url.host_header();
        let path = url.path.trim_matches('/');
        let dir = path.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("");
        if dir.is_empty() {
            format!("{host} /")
        } else {
            format!("{host} / {dir}")
        }
    } else {
        display_address(raw)
    }
}

fn entry(out: &mut String, raw: &str, name: &str, download: Option<usize>, kind: &str) {
    let link = if download.is_none() {
        destination(raw)
    } else {
        None
    };
    let address = display_address(raw);
    let title = if download.is_some() {
        let base = if name.is_empty() || raw == name {
            text(&address, 128)
        } else {
            text(name, 220)
        };
        middle_shorten(&base, 60)
    } else if name.is_empty() || raw == name {
        text(&address, 128)
    } else {
        text(name, 220)
    };
    let sub = if download.is_some() {
        source_label(raw)
    } else {
        address
    };
    let minor = download.map(download_size).unwrap_or_default();
    let icon_name = if download.is_some() {
        file_icon(&title)
    } else if kind == "bookmarks" {
        "bookmark"
    } else {
        "history"
    };
    let badge = icon_svg(icon_name, 22);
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
            "Чтобы добавить или убрать закладку на открытой странице, нажмите Ctrl + D.".to_owned(),
            "Пока нет закладок",
        ),
        "history" => (
            storage.history.len(),
            "Последние посещения в этом профиле. Новые записи вверху.".to_owned(),
            "История посещений пуста",
        ),
        _ => (
            storage.downloads.len(),
            r#"Папка для файлов <span class="mono">browser_data/downloads</span>"#.to_owned(),
            "Загруженных файлов пока нет",
        ),
    };
    let mut out = format!(r#"<p class="lead">{desc}</p>"#);
    if count == 0 {
        let _ = write!(out, r#"<div class="panel empty">{empty}</div>"#);
        return out;
    }
    let filter = storage.settings.js_enabled;
    if filter {
        let _ = write!(
            out,
            r#"<div class="search">{}<input type="search" id="filter" placeholder="Поиск по названию или адресу" aria-label="Поиск в списке" autocomplete="off"></div>"#,
            icon_svg("search", 18)
        );
    } else {
        out.push_str("<p>Для поиска по странице нажмите Ctrl + F.</p>");
    }
    out.push_str(r#"<section id="items" class="panel">"#);
    let mut n = 0;
    // Bound the generated document even for a manually imported profile.
    let mut add = |url: &str, title: &str, size: Option<usize>, kind: &str| {
        if out.len() > 4 * 1024 * 1024 || n >= 1000 {
            return false;
        }
        entry(&mut out, url, title, size, kind);
        n += 1;
        true
    };
    match name {
        "bookmarks" => {
            for b in &storage.bookmarks {
                if !add(&b.url, &b.title, None, "bookmarks") {
                    break;
                }
            }
        }
        "history" => {
            for h in storage.history.iter().rev() {
                if !add(&h.url, &h.title, None, "history") {
                    break;
                }
            }
        }
        _ => {
            for d in storage.downloads.iter().rev() {
                if !add(&d.url, &d.filename, Some(d.size_bytes), "downloads") {
                    break;
                }
            }
        }
    }
    out.push_str(r#"<div id="no-results" class="empty" hidden>Ничего не найдено. Попробуйте другой запрос</div></section>"#);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_names_keep_extension_when_shortened() {
        let name = "very-long-report-name-with-many-parts-2026-final.pdf";
        let short = middle_shorten(name, 24);
        assert!(short.ends_with(".pdf"));
        assert!(short.contains('…'));
        assert!(short.chars().count() <= 24);
        assert_eq!(middle_shorten("short.txt", 24), "short.txt");
    }

    #[test]
    fn download_size_and_icons_match_design() {
        assert_eq!(download_size(390), "390 Б");
        assert_eq!(download_size(486 * 1024), "486 КБ");
        assert_eq!(download_size(7_760_000), "7,4 МБ");
        assert_eq!(file_icon("summits.png"), "photo");
        assert_eq!(file_icon("icons.zip"), "archive");
        assert_eq!(file_icon("brandbook.pdf"), "file");
    }
}
