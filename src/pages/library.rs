//! Locally generated library and profile views. User and server supplied
//! values never enter scripts or styles, and cannot select action handlers.
use super::{BrowserStorage, HttpClient, escape_html as esc};
use crate::assets::{icon_svg, short_logo_data_url};
use crate::i18n::{Language, format_bytes_precise, format_download_size};
use crate::storage::links::{destination, display_address, text};
use ferrum_net::{SiteDataScope, Url};
use std::fmt::Write;

fn sections(lang: Language) -> [(&'static str, &'static str); 5] {
    let s = lang.strings();
    [
        ("bookmarks", s.bookmarks),
        ("history", s.history),
        ("downloads", s.downloads),
        ("cache", s.site_data),
        ("settings", s.settings),
    ]
}

pub(super) fn view(
    name: &str,
    storage: &BrowserStorage,
    http: &HttpClient,
    dark: bool,
) -> (String, String) {
    let lang = storage.settings.language;
    let s = lang.strings();
    let mut nav = String::new();
    let mut title = "";
    for (slug, label) in sections(lang) {
        let current = if slug == name {
            title = label;
            " aria-current=\"page\""
        } else {
            ""
        };
        let _ = write!(
            nav,
            r#"<a href="about:{slug}"{current}>{}</a>"#,
            esc(label)
        );
    }
    let content = match name {
        "settings" => preferences(storage, dark, lang),
        "cache" => cache(storage, http, lang),
        "ferrum" => about(lang),
        "help" => help(lang),
        _ => listing(name, storage, lang),
    };
    // About and Help sit beside the section row instead of inside it.
    let title = match name {
        "ferrum" => s.about_title,
        "help" => s.help_title,
        _ => title,
    };
    let theme = if dark { "dark" } else { "light" };
    let logo = short_logo_data_url(dark);
    let html = format!(
        r#"<!doctype html><html lang="{lang_code}" dir="{dir}"><head><meta charset="utf-8">
    <title>{title_esc}</title><style>{css}</style></head>
    <body class="{theme}"><header><div class="bar">
    <a class="brand" href="about:home" title="{new_tab}"><img class="logo" src="{logo}" alt="Ferrum" width="146" height="34"></a>
    <nav aria-label="{nav_aria}">{nav}</nav></div></header>
    <main><h1>{title_esc}</h1>{content}</main></body></html>"#,
        lang_code = lang.code(),
        dir = lang.dir(),
        title_esc = esc(title),
        new_tab = esc(s.new_tab),
        nav_aria = esc(s.lib_nav_aria),
        css = include_str!("library.css"),
    );
    (title.to_owned(), html)
}

fn value(label: &str, display: &str, ltr_value: bool) -> String {
    if ltr_value {
        format!(
            r#"<div class="row"><span>{}</span><strong dir="ltr">{}</strong></div>"#,
            esc(label),
            esc(display)
        )
    } else {
        format!(
            r#"<div class="row"><span>{}</span><strong>{}</strong></div>"#,
            esc(label),
            esc(display)
        )
    }
}

fn link(label: &str, slug: &str, action: &str, lang: Language) -> String {
    let chevron = if lang.is_rtl() { '‹' } else { '›' };
    format!(
        r#"<a class="row link" href="about:{slug}"><span>{}</span><strong>{} {chevron}</strong></a>"#,
        esc(label),
        esc(action)
    )
}

/// Row that opens an external site in this tab without a referrer.
fn web_link(label: &str, url: &str, display: &str, ltr: bool, lang: Language) -> String {
    let chevron = if lang.is_rtl() { '‹' } else { '›' };
    let display = esc(display);
    let display = if ltr {
        format!(r#"<span dir="ltr">{display}</span>"#)
    } else {
        display
    };
    format!(
        r#"<a class="row link" href="{}" rel="noreferrer"><span>{}</span><strong>{display} {chevron}</strong></a>"#,
        esc(url),
        esc(label)
    )
}

/// `about:ferrum`: build version, project links and license.
fn about(lang: Language) -> String {
    let t = lang.strings();
    let mut out = format!(
        r#"<p class="lead">{}</p><section class="panel">"#,
        esc(t.about_tagline)
    );
    out.push_str(&value(t.about_version, super::VERSION, true));
    out.push_str(&web_link(
        t.about_website,
        super::WEBSITE_URL,
        &super::host_label(super::WEBSITE_URL),
        true,
        lang,
    ));
    out.push_str(&web_link(
        t.about_source_code,
        super::REPOSITORY_URL,
        "GitHub",
        false,
        lang,
    ));
    out.push_str(&web_link(
        t.about_license,
        &format!("{}/blob/HEAD/LICENSE", super::REPOSITORY_URL),
        super::LICENSE_ID,
        true,
        lang,
    ));
    out.push_str(&link(t.help_title, "help", t.settings_action_open, lang));
    out.push_str("</section>");
    out
}

/// `about:help`. The form opens GitHub's blank issue form with the title and
/// description already filled through GitHub's `title` and `body` query
/// parameters. Nothing leaves the browser until the user submits it there.
fn help(lang: Language) -> String {
    let t = lang.strings();
    let template = t.help_issue_body(super::VERSION, &platform(), lang.code());
    let mut out = format!(
        r#"<p class="lead">{lead}</p>
    <h2>{report}</h2><section class="panel form">
    <form action="{repo}/issues/new" method="get" rel="noreferrer">
    <label for="issue-title">{title_label}</label>
    <input id="issue-title" name="title" type="text" maxlength="256" placeholder="{placeholder}" autocomplete="off">
    <label for="issue-body">{body_label}</label>
    <textarea id="issue-body" name="body" rows="12">{template}</textarea>
    <div class="actions"><button type="submit">{submit}</button><span>{note}</span></div>
    </form></section>
    <h2>{links}</h2><section class="panel">"#,
        lead = esc(t.help_lead),
        report = esc(t.help_section_report),
        repo = esc(super::REPOSITORY_URL),
        title_label = esc(t.help_issue_title_label),
        placeholder = esc(t.help_issue_title_placeholder),
        body_label = esc(t.help_issue_body_label),
        template = esc(&template),
        submit = esc(t.help_issue_submit),
        note = esc(t.help_issue_account_note),
        links = esc(t.help_section_links),
    );
    let open = t.settings_action_open;
    out.push_str(&web_link(
        t.help_link_issues,
        &format!("{}/issues", super::REPOSITORY_URL),
        open,
        false,
        lang,
    ));
    out.push_str(&web_link(
        t.about_source_code,
        super::REPOSITORY_URL,
        "GitHub",
        false,
        lang,
    ));
    out.push_str(&web_link(
        t.about_website,
        super::WEBSITE_URL,
        &super::host_label(super::WEBSITE_URL),
        true,
        lang,
    ));
    out.push_str(&link(t.about_title, "ferrum", open, lang));
    out.push_str("</section>");
    out
}

/// Platform line for the issue template, e.g. `Windows x64`.
pub(super) fn platform() -> String {
    let os = match std::env::consts::OS {
        "macos" => "macOS".to_owned(),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        }
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "ARM64",
        "x86" => "x86",
        other => other,
    };
    format!("{os} {arch}")
}

fn preferences(storage: &BrowserStorage, dark: bool, lang: Language) -> String {
    let s = &storage.settings;
    let t = lang.strings();
    let mut result = format!(
        r#"<div class="lead"><button type="button" id="edit-preferences" aria-haspopup="menu">{edit}</button>
        <kbd dir="ltr">Ctrl+,</kbd></div>
    <h2>{browser}</h2><section class="panel">"#,
        edit = esc(t.settings_edit_btn),
        browser = esc(t.settings_section_browser),
    );
    let provider = Url::parse_search_template(&s.search_template)
        .map(|u| {
            if s.custom_engine() == Some(&s.search_template) {
                u.host_header()
            } else {
                s.engine_name(lang).to_owned()
            }
        })
        .unwrap_or_else(|| t.settings_check_search_template.to_owned());
    let home_display = display_address(&s.home().to_string(), lang);
    let home_is_url = destination(&s.home().to_string()).is_some();
    for (label, display, ltr) in [
        (t.settings_language_label, lang.native_name().to_owned(), false),
        (t.settings_search_engine, provider, false),
        (t.settings_home_page, home_display, home_is_url),
        (
            t.theme,
            if dark { t.theme_dark } else { t.theme_light }.to_owned(),
            false,
        ),
        (
            t.bookmark_bar,
            if s.show_bookmark_bar {
                t.settings_shown
            } else {
                t.settings_hidden
            }
            .to_owned(),
            false,
        ),
        (
            t.settings_default_zoom,
            format!("{:.0}%", s.default_zoom * 100.),
            true,
        ),
        (
            t.js_in_new_tabs,
            if s.js_enabled {
                t.settings_enabled
            } else {
                t.settings_disabled
            }
            .to_owned(),
            false,
        ),
        (t.reduced_motion, s.reduced_motion.label(t).to_owned(), false),
    ] {
        result.push_str(&value(label, &display, ltr));
    }
    result.push_str(&value(
        "Profile",
        if storage.incognito {
            "Incognito (ephemeral)"
        } else {
            storage.profile_id.as_str()
        },
        true,
    ));
    result.push_str(&value(
        "Vertical tabs",
        if s.vertical_tabs {
            t.settings_enabled
        } else {
            t.settings_disabled
        },
        false,
    ));
    let _ = write!(
        result,
        "</section><h2>{}</h2><section class=\"panel\">",
        esc(t.settings_section_profile)
    );
    result.push_str(&link("Passwords", "passwords", t.settings_action_open, lang));
    result.push_str(&link("Extensions", "extensions", t.settings_action_open, lang));
    result.push_str(&link("Updates", "updates", t.settings_action_open, lang));
    result.push_str(&link(t.settings_link_cache, "cache", t.settings_action_open, lang));
    result.push_str(&link(t.browsing_history, "history", t.settings_action_open, lang));
    result.push_str(&link(
        t.settings_link_downloads,
        "downloads",
        t.settings_action_open,
        lang,
    ));
    result.push_str("</section>");
    let _ = write!(
        result,
        r#"<p class="lead">{}</p>"#,
        esc(t.settings_site_data_hint)
    );
    result
}

/// Shortens a long filename in the middle at grapheme cluster boundaries while preserving the extension.
fn middle_shorten(name: &str, max_clusters: usize) -> String {
    let clusters: Vec<&str> = {
        let mut bounds = ferrum_render::text::grapheme_boundaries(name);
        let mut out = Vec::new();
        if let Some(mut prev) = bounds.next() {
            for next in bounds {
                out.push(&name[prev..next]);
                prev = next;
            }
        }
        out
    };
    if clusters.len() <= max_clusters {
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
    let ext_clusters = ferrum_render::text::grapheme_boundaries(ext)
        .count()
        .saturating_sub(1);
    let keep = max_clusters.saturating_sub(ext_clusters + 1);
    if keep < 4 {
        let take = max_clusters.saturating_sub(1);
        let prefix: String = clusters.into_iter().take(take).collect();
        return format!("{prefix}…");
    }
    let stem = &name[..name.len() - ext.len()];
    let stem_clusters: Vec<&str> = {
        let mut bounds = ferrum_render::text::grapheme_boundaries(stem);
        let mut out = Vec::new();
        if let Some(mut prev) = bounds.next() {
            for next in bounds {
                out.push(&stem[prev..next]);
                prev = next;
            }
        }
        out
    };
    let stem_count = stem_clusters.len();
    let left = keep.div_ceil(2);
    let right = keep - left;
    let prefix: String = stem_clusters.iter().take(left).copied().collect();
    let suffix: String = stem_clusters
        .iter()
        .skip(stem_count.saturating_sub(right))
        .copied()
        .collect();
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

fn meter(
    label: &str,
    n: usize,
    limit: usize,
    count: usize,
    adaptive: bool,
    extra: Option<&str>,
    lang: Language,
) -> String {
    let t = lang.strings();
    let percent = if limit == 0 {
        0.
    } else {
        (100. * n as f64 / limit as f64).clamp(0., 100.)
    };
    let mut sub = t.cache_meter_sub_label(limit >> 20, count);
    if adaptive {
        sub.push_str(" · ");
        sub.push_str(t.cache_limit_auto);
    }
    let extra_html = extra.map_or_else(String::new, |line| {
        format!(r#"<div class="sub">{}</div>"#, esc(line))
    });
    format!(
        r#"<div class="meter"><div>{label}</div><div class="amount" dir="ltr">{used}</div>
       <div class="track"><div class="used" style="width:{percent:.2}%"></div></div>
       <div class="sub">{sub}</div>{extra_html}</div>"#,
        label = esc(label),
        used = esc(&format_bytes_precise(lang, n as u64)),
        sub = esc(&sub),
    )
}

fn cache(storage: &BrowserStorage, http: &HttpClient, lang: Language) -> String {
    let t = lang.strings();
    let stats = http.cache.stats();
    let local = storage.origin_storage.scope_bytes(&SiteDataScope::all());
    let mut out = format!(
        r#"<p class="lead"><span>{lead}</span><a class="refresh" href="about:cache">{refresh}</a><kbd dir="ltr">F5</kbd></p>
    <div class="meters">"#,
        lead = esc(t.cache_snapshot_lead),
        refresh = esc(t.reload),
    );
    let ram_extra = (stats.compressed_entries > 0 && stats.logical_bytes > stats.total_bytes).then(
        || {
            let pct = ((stats.logical_bytes - stats.total_bytes) * 100) / stats.logical_bytes;
            t.cache_meter_uncompressed_label(
                &format_bytes_precise(lang, stats.logical_bytes as u64),
                pct,
            )
        },
    );
    let disk_extra = (stats.prefetched_entries > 0).then(|| {
        t.cache_meter_prefetched_label(
            stats.prefetched_entries,
            &format_bytes_precise(lang, stats.prefetched_bytes),
        )
    });
    out.push_str(&meter(
        t.cache_http_memory,
        stats.total_bytes,
        stats.memory_limit,
        stats.entries,
        stats.adaptive_limits,
        ram_extra.as_deref(),
        lang,
    ));
    out.push_str(&meter(
        t.cache_http_disk,
        stats.disk_bytes,
        stats.disk_limit,
        stats.disk_entries,
        stats.adaptive_limits,
        disk_extra.as_deref(),
        lang,
    ));
    let _ = write!(
        out,
        r#"</div><h2>{}</h2><section class="panel cache-counts">"#,
        esc(t.cache_section_requests)
    );
    for (label, n) in [
        (t.cache_hits, stats.hits),
        (t.cache_revalidations, stats.revalidations),
        (t.cache_misses, stats.misses),
    ] {
        let _ = write!(
            out,
            r#"<div class="counter"><strong dir="ltr">{n}</strong><span>{}</span></div>"#,
            esc(label)
        );
    }
    let _ = write!(
        out,
        r#"</section><p>{}</p>
    <h2>{}</h2><section class="panel">"#,
        esc(t.cache_requests_note),
        esc(t.cache_section_storage),
    );
    out.push_str(&value(
        t.cache_cookies,
        &http.cookies.total_count().to_string(),
        true,
    ));
    out.push_str(&value(
        t.cache_local_storage,
        &format_bytes_precise(lang, local as u64),
        true,
    ));
    let _ = write!(
        out,
        r#"</section><p>{}</p>
    <p class="note">{}</p>
    <h2>{}</h2><section class="panel">"#,
        esc(t.cache_storage_note),
        esc(t.cache_clear_note),
        esc(t.cache_section_media),
    );
    for (label, display) in [
        (
            t.cache_mse_active,
            format_bytes_precise(lang, stats.mse_retained as u64),
        ),
        (
            t.cache_mse_appended,
            format_bytes_precise(lang, stats.mse_appended),
        ),
        (
            t.cache_range_memory,
            format_bytes_precise(lang, stats.range_bytes as u64),
        ),
        (
            t.cache_range_disk,
            format_bytes_precise(lang, stats.disk_range_bytes as u64),
        ),
        (t.cache_range_hits, stats.range_hits.to_string()),
    ] {
        out.push_str(&value(label, &display, true));
    }
    let _ = write!(
        out,
        r#"</section><p>{}</p>
    <h2>{}</h2><p class="lead">{}</p><section class="panel resources">"#,
        esc(t.cache_media_note),
        esc(t.cache_section_memory),
        esc(t.cache_memory_lead),
    );
    let items = http.cache.list_entries();
    if items.is_empty() {
        let _ = write!(
            out,
            r#"<div class="empty">{}</div>"#,
            esc(t.cache_memory_empty)
        );
    }
    for (address, size, tag, fresh) in items.into_iter().take(60) {
        let address = esc(&display_address(&address, lang));
        let status = if fresh {
            t.cache_entry_fresh
        } else {
            t.cache_entry_stale
        };
        let validator = if tag.is_some() { " · ETag" } else { "" };
        let _ = write!(
            out,
            r#"<div class="entry"><div class="badge">{}</div><div class="info"><div class="title" dir="ltr">{address}</div>
          <div class="sub">{}{validator}</div></div><div class="minor" dir="ltr">{}</div></div>"#,
            icon_svg("file", 20),
            esc(status),
            esc(&format_bytes_precise(lang, size as u64))
        );
    }
    out.push_str("</section>");
    out
}

/// Short source label for downloads list: `host / directory`.
fn source_label(raw: &str, lang: Language) -> String {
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
        display_address(raw, lang)
    }
}

fn entry(
    out: &mut String,
    raw: &str,
    name: &str,
    download: Option<usize>,
    kind: &str,
    lang: Language,
) {
    let link = if download.is_none() {
        destination(raw)
    } else {
        None
    };
    let address = display_address(raw, lang);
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
        source_label(raw, lang)
    } else {
        address
    };
    let minor = download
        .map(|sz| format_download_size(lang, sz as u64))
        .unwrap_or_default();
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
       <div class="sub" dir="ltr">{}</div></div><div class="minor" dir="ltr">{}</div>"#,
        esc(&title),
        esc(&sub),
        esc(&minor)
    );
    out.push_str(if link.is_some() { "</a>" } else { "</div>" });
}

fn format_speed(lang: Language, bps: u64) -> String {
    if bps == 0 {
        String::new()
    } else {
        format!("{}/s", format_download_size(lang, bps))
    }
}

fn render_download_task_row(out: &mut String, task: &crate::downloads::DownloadTask, lang: Language) {
    let title = middle_shorten(&text(&task.filename, 220), 60);
    let sub = source_label(&task.url, lang);
    let pct = task.progress_fraction().map(|f| (f * 100.0).clamp(0.0, 100.0));
    let received_lbl = format_download_size(lang, task.received_bytes);
    let size_lbl = if let Some(total) = task.total_bytes {
        format!("{received_lbl} / {}", format_download_size(lang, total))
    } else {
        received_lbl
    };
    let mut meta = vec![task.state.as_str().to_owned()];
    let speed = format_speed(lang, task.speed_bps);
    if !speed.is_empty() {
        meta.push(speed);
    }
    if let Some(eta) = task.eta_display()
        && task.state == crate::downloads::DownloadState::Downloading
    {
        meta.push(format!("ETA {eta}"));
    }
    if let Some(err) = &task.error {
        meta.push(text(err, 80));
    }
    let meta_str = meta.join(" · ");
    let bar_html = if let Some(p) = pct {
        format!(r#"<div class="dl-track"><div class="dl-fill" style="width:{p:.1}%"></div></div>"#)
    } else if task.state == crate::downloads::DownloadState::Downloading {
        String::from(r#"<div class="dl-track"><div class="dl-fill" style="width:35%"></div></div>"#)
    } else {
        String::new()
    };
    let _ = write!(
        out,
        r#"<div class="entry dl-task"><div class="badge">{}</div><div class="info"><div class="title">{}</div>
       <div class="sub" dir="ltr">{} · {}</div>{bar_html}</div><div class="minor" dir="ltr">{}</div></div>"#,
        icon_svg(file_icon(&title), 22),
        esc(&title),
        esc(&sub),
        esc(&meta_str),
        esc(&size_lbl),
    );
}

fn listing(name: &str, storage: &BrowserStorage, lang: Language) -> String {
    let t = lang.strings();
    let active_tasks: Vec<&crate::downloads::DownloadTask> = if name == "downloads" {
        storage
            .download_tasks
            .iter()
            .filter(|dt| {
                dt.state != crate::downloads::DownloadState::Completed
                    || !storage
                        .downloads
                        .iter()
                        .any(|d| d.url == dt.url && d.filename == dt.filename)
            })
            .collect()
    } else {
        Vec::new()
    };
    let (count, desc, empty) = match name {
        "bookmarks" => (
            storage.bookmarks.len(),
            esc(t.bookmarks_desc),
            t.bookmarks_empty,
        ),
        "history" => (
            storage.history.len(),
            esc(t.history_desc),
            t.history_empty,
        ),
        _ => (
            storage.downloads.len() + active_tasks.len(),
            format!(
                r#"{} <span class="mono" dir="ltr">browser_data/downloads</span>"#,
                esc(t.downloads_folder_label)
            ),
            t.downloads_empty,
        ),
    };
    let mut out = format!(r#"<p class="lead">{desc}</p>"#);
    if count == 0 {
        let _ = write!(out, r#"<div class="panel empty">{}</div>"#, esc(empty));
        return out;
    }
    let filter = storage.settings.js_enabled;
    if filter {
        let _ = write!(
            out,
            r#"<div class="search">{}<input type="search" id="filter" placeholder="{}" aria-label="{}" autocomplete="off"></div>"#,
            icon_svg("search", 18),
            esc(t.list_filter_placeholder),
            esc(t.list_filter_aria),
        );
    } else {
        let _ = write!(out, "<p>{}</p>", esc(t.list_no_js_find_hint));
    }
    out.push_str(r#"<section id="items" class="panel">"#);
    let mut n = 0;
    // Bound the generated document even for a manually imported profile.
    let add = |out: &mut String,
               n: &mut usize,
               url: &str,
               title: &str,
               size: Option<usize>,
               kind: &str| {
        if out.len() > 4 * 1024 * 1024 || *n >= 1000 {
            return false;
        }
        entry(out, url, title, size, kind, lang);
        *n += 1;
        true
    };
    match name {
        "bookmarks" => {
            let has_folders = storage
                .bookmarks
                .iter()
                .any(|b| !storage.bookmark_folder(&b.url).is_empty())
                || !storage.explicit_folders.is_empty();
            if has_folders {
                let mut grouped: std::collections::BTreeMap<&str, Vec<&crate::storage::Bookmark>> =
                    std::collections::BTreeMap::new();
                for f in &storage.explicit_folders {
                    if !f.is_empty() {
                        grouped.entry(f.as_str()).or_default();
                    }
                }
                for b in &storage.bookmarks {
                    let folder = storage.bookmark_folder(&b.url);
                    grouped.entry(folder).or_default().push(b);
                }
                for (folder, items) in grouped {
                    if !folder.is_empty() {
                        let _ = write!(
                            out,
                            r#"<div class="folder-heading">{} <span>({})</span></div>"#,
                            esc(folder),
                            items.len()
                        );
                    }
                    for b in items {
                        if !add(&mut out, &mut n, &b.url, &b.title, None, "bookmarks") {
                            break;
                        }
                    }
                }
            } else {
                for b in &storage.bookmarks {
                    if !add(&mut out, &mut n, &b.url, &b.title, None, "bookmarks") {
                        break;
                    }
                }
            }
        }
        "history" => {
            for h in storage.history.iter().rev() {
                if !add(&mut out, &mut n, &h.url, &h.title, None, "history") {
                    break;
                }
            }
        }
        _ => {
            for task in active_tasks.into_iter().rev() {
                if out.len() > 4 * 1024 * 1024 || n >= 1000 {
                    break;
                }
                render_download_task_row(&mut out, task, lang);
                n += 1;
            }
            for d in storage.downloads.iter().rev() {
                if !add(
                    &mut out,
                    &mut n,
                    &d.url,
                    &d.filename,
                    Some(d.size_bytes),
                    "downloads",
                ) {
                    break;
                }
            }
        }
    }
    let _ = write!(
        out,
        r#"<div id="no-results" class="empty" hidden>{}</div></section>"#,
        esc(t.list_no_results)
    );
    if n < count {
        let _ = write!(out, "<p>{}</p>", esc(&t.list_showing_of_label(n, count)));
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

        // Thai grapheme clusters (consonant + vowel + tone mark) are never split mid-cluster.
        let thai = "น้ำดื่มสะอาดสำหรับการใช้งานประจำวัน-2026.pdf";
        let shortened = middle_shorten(thai, 16);
        assert!(shortened.ends_with(".pdf"));
        assert!(!shortened.contains("…\u{0E49}") && !shortened.contains("…\u{0E33}"));
    }

    #[test]
    fn download_size_and_icons_match_design() {
        assert_eq!(format_download_size(Language::Ru, 390), "390 Б");
        assert_eq!(format_download_size(Language::Ru, 486 * 1024), "486 КБ");
        assert_eq!(format_download_size(Language::Ru, 7_760_000), "7,4 МБ");
        assert_eq!(format_download_size(Language::En, 390), "390 B");
        assert_eq!(format_download_size(Language::En, 486 * 1024), "486 KB");
        assert_eq!(format_download_size(Language::En, 7_760_000), "7.4 MB");
        assert_eq!(file_icon("summits.png"), "photo");
        assert_eq!(file_icon("icons.zip"), "archive");
        assert_eq!(file_icon("brandbook.pdf"), "file");
    }

    #[test]
    fn about_cache_shows_adaptive_badge_and_uncompressed_savings() {
        let mut storage = BrowserStorage::in_memory();
        storage.settings.language = Language::Ru;
        let dir = std::env::temp_dir().join(format!(
            "ferrum-about-cache-ui-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut http = HttpClient::new();
        http.cache = ferrum_net::HttpCache::new_persistent(dir.clone());
        let url = "https://example.test/bundle.js";
        let resp = ferrum_net::HttpResponse {
            final_url: Url::parse(url).unwrap(),
            status: 200,
            reason: "OK".into(),
            headers: vec![
                ("Cache-Control".into(), "public, max-age=600".into()),
                ("Content-Type".into(), "application/javascript".into()),
            ],
            body: b"function renderItem(x) { return '<p>' + x + '</p>'; }\n".repeat(300),
            encoded_body_size: 4000,
            duration_ms: 1,
            timing: Default::default(),
            from_cache: false,
            origin_tainted: false,
            csp: None,
            nosniff: false,
            version: None,
            tls_info: None,
        };
        http.cache.store(url, &resp);

        let (_, html) = view("cache", &storage, &http, true);
        assert!(html.contains("Без сжатия"), "expected uncompressed logical size line in about:cache");
        assert!(html.contains("−"), "expected compression savings percentage in about:cache");
        if http.cache.stats().adaptive_limits {
            assert!(html.contains("Авто"), "expected adaptive Auto badge in about:cache");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
