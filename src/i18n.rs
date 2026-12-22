//! Zero-dependency internationalization (i18n) core for Ferrum Browser.
//!
//! Provides compile-time-complete static UI string catalogs across 36 languages,
//! BCP-47 / POSIX OS locale matching, HTTP `Accept-Language` and Web
//! `navigator.languages` derivation, RTL metadata, and locale-aware formatting.

mod catalog;
mod locales;

use ferrum_platform::ipc::{self, Decoder, Encoder, Wire};

/// Supported Ferrum Browser interface languages.
///
/// The discriminant values (`0..36`) match [`Language::ALL`] indices and form
/// the compact 1-byte wire representation across AppContainer IPC boundaries.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Language {
    #[default]
    En = 0,
    Ar = 1,
    Az = 2,
    Be = 3,
    Bg = 4,
    Cs = 5,
    Da = 6,
    De = 7,
    El = 8,
    Es = 9,
    Fi = 10,
    Fr = 11,
    Id = 12,
    It = 13,
    Ja = 14,
    Ka = 15,
    Kk = 16,
    Ko = 17,
    Ky = 18,
    Nb = 19,
    Nl = 20,
    Pl = 21,
    Pt = 22,
    Ro = 23,
    RoMd = 24,
    Ru = 25,
    Sv = 26,
    Tg = 27,
    Th = 28,
    Tr = 29,
    Tt = 30,
    Uk = 31,
    Uz = 32,
    Vi = 33,
    ZhCn = 34,
    ZhTw = 35,
}

impl Language {
    /// Deterministic list of all 36 supported languages (`En` first, then sorted by `code()`).
    pub const ALL: [Language; 36] = [
        Self::En,
        Self::Ar,
        Self::Az,
        Self::Be,
        Self::Bg,
        Self::Cs,
        Self::Da,
        Self::De,
        Self::El,
        Self::Es,
        Self::Fi,
        Self::Fr,
        Self::Id,
        Self::It,
        Self::Ja,
        Self::Ka,
        Self::Kk,
        Self::Ko,
        Self::Ky,
        Self::Nb,
        Self::Nl,
        Self::Pl,
        Self::Pt,
        Self::Ro,
        Self::RoMd,
        Self::Ru,
        Self::Sv,
        Self::Tg,
        Self::Th,
        Self::Tr,
        Self::Tt,
        Self::Uk,
        Self::Uz,
        Self::Vi,
        Self::ZhCn,
        Self::ZhTw,
    ];

    /// Canonical BCP-47 preference code persisted in `settings.tsv` and `<html lang>`.
    pub const fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Ar => "ar",
            Self::Az => "az",
            Self::Be => "be",
            Self::Bg => "bg",
            Self::Cs => "cs",
            Self::Da => "da",
            Self::De => "de",
            Self::El => "el",
            Self::Es => "es",
            Self::Fi => "fi",
            Self::Fr => "fr",
            Self::Id => "id",
            Self::It => "it",
            Self::Ja => "ja",
            Self::Ka => "ka",
            Self::Kk => "kk",
            Self::Ko => "ko",
            Self::Ky => "ky",
            Self::Nb => "nb",
            Self::Nl => "nl",
            Self::Pl => "pl",
            Self::Pt => "pt",
            Self::Ro => "ro",
            Self::RoMd => "ro-MD",
            Self::Ru => "ru",
            Self::Sv => "sv",
            Self::Tg => "tg",
            Self::Th => "th",
            Self::Tr => "tr",
            Self::Tt => "tt",
            Self::Uk => "uk",
            Self::Uz => "uz",
            Self::Vi => "vi",
            Self::ZhCn => "zh-CN",
            Self::ZhTw => "zh-TW",
        }
    }

    /// Region-qualified BCP-47 tag used for `navigator.language` and JS `Intl` default locale.
    pub const fn bcp47_region(self) -> &'static str {
        match self {
            Self::En => "en-US",
            Self::Ar => "ar-SA",
            Self::Az => "az-AZ",
            Self::Be => "be-BY",
            Self::Bg => "bg-BG",
            Self::Cs => "cs-CZ",
            Self::Da => "da-DK",
            Self::De => "de-DE",
            Self::El => "el-GR",
            Self::Es => "es-ES",
            Self::Fi => "fi-FI",
            Self::Fr => "fr-FR",
            Self::Id => "id-ID",
            Self::It => "it-IT",
            Self::Ja => "ja-JP",
            Self::Ka => "ka-GE",
            Self::Kk => "kk-KZ",
            Self::Ko => "ko-KR",
            Self::Ky => "ky-KG",
            Self::Nb => "nb-NO",
            Self::Nl => "nl-NL",
            Self::Pl => "pl-PL",
            Self::Pt => "pt-BR",
            Self::Ro => "ro-RO",
            Self::RoMd => "ro-MD",
            Self::Ru => "ru-RU",
            Self::Sv => "sv-SE",
            Self::Tg => "tg-TJ",
            Self::Th => "th-TH",
            Self::Tr => "tr-TR",
            Self::Tt => "tt-RU",
            Self::Uk => "uk-UA",
            Self::Uz => "uz-UZ",
            Self::Vi => "vi-VN",
            Self::ZhCn => "zh-CN",
            Self::ZhTw => "zh-TW",
        }
    }

    /// Endonym shown in the language picker and settings page.
    pub const fn native_name(self) -> &'static str {
        match self {
            Self::En => "English",
            Self::Ar => "العربية",
            Self::Az => "Azərbaycanca",
            Self::Be => "Беларуская",
            Self::Bg => "Български",
            Self::Cs => "Čeština",
            Self::Da => "Dansk",
            Self::De => "Deutsch",
            Self::El => "Ελληνικά",
            Self::Es => "Español",
            Self::Fi => "Suomi",
            Self::Fr => "Français",
            Self::Id => "Bahasa Indonesia",
            Self::It => "Italiano",
            Self::Ja => "日本語",
            Self::Ka => "ქართული",
            Self::Kk => "Қазақша",
            Self::Ko => "한국어",
            Self::Ky => "Кыргызча",
            Self::Nb => "Norsk",
            Self::Nl => "Nederlands",
            Self::Pl => "Polski",
            Self::Pt => "Português",
            Self::Ro => "Română",
            Self::RoMd => "Moldovenească",
            Self::Ru => "Русский",
            Self::Sv => "Svenska",
            Self::Tg => "Тоҷикӣ",
            Self::Th => "ไทย",
            Self::Tr => "Türkçe",
            Self::Tt => "Татарча",
            Self::Uk => "Українська",
            Self::Uz => "Oʻzbekcha",
            Self::Vi => "Tiếng Việt",
            Self::ZhCn => "简体中文",
            Self::ZhTw => "繁體中文",
        }
    }

    /// True for right-to-left scripts (Arabic).
    pub const fn is_rtl(self) -> bool {
        matches!(self, Self::Ar)
    }

    /// HTML `dir` attribute value (`"rtl"` or `"ltr"`).
    pub const fn dir(self) -> &'static str {
        if self.is_rtl() { "rtl" } else { "ltr" }
    }

    /// True if decimal numbers conventionally use a comma (`,`) rather than a dot (`.`).
    pub const fn decimal_comma(self) -> bool {
        !matches!(
            self,
            Self::En | Self::ZhCn | Self::ZhTw | Self::Ja | Self::Ko | Self::Th
        )
    }

    /// Pre-formatted RFC 9110 `Accept-Language` header value matching this language.
    pub const fn accept_language_header(self) -> &'static str {
        match self {
            Self::En => "en-US,en;q=0.9",
            Self::Ar => "ar-SA,ar;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::Az => "az-AZ,az;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::Be => "be-BY,be;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::Bg => "bg-BG,bg;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::Cs => "cs-CZ,cs;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::Da => "da-DK,da;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::De => "de-DE,de;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::El => "el-GR,el;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::Es => "es-ES,es;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::Fi => "fi-FI,fi;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::Fr => "fr-FR,fr;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::Id => "id-ID,id;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::It => "it-IT,it;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::Ja => "ja-JP,ja;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::Ka => "ka-GE,ka;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::Kk => "kk-KZ,kk;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::Ko => "ko-KR,ko;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::Ky => "ky-KG,ky;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::Nb => "nb-NO,nb;q=0.9,no;q=0.8,en-US;q=0.7,en;q=0.6",
            Self::Nl => "nl-NL,nl;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::Pl => "pl-PL,pl;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::Pt => "pt-BR,pt;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::Ro => "ro-RO,ro;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::RoMd => "ro-MD,ro;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::Ru => "ru-RU,ru;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::Sv => "sv-SE,sv;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::Tg => "tg-TJ,tg;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::Th => "th-TH,th;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::Tr => "tr-TR,tr;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::Tt => "tt-RU,tt;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::Uk => "uk-UA,uk;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::Uz => "uz-UZ,uz;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::Vi => "vi-VN,vi;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::ZhCn => "zh-CN,zh;q=0.9,en-US;q=0.8,en;q=0.7",
            Self::ZhTw => "zh-TW,zh-Hant;q=0.9,zh;q=0.8,en-US;q=0.7,en;q=0.6",
        }
    }

    /// Ordered BCP-47 list for `navigator.languages`, consistent with `accept_language_header()`.
    pub fn navigator_languages(self) -> Vec<String> {
        match self {
            Self::En => vec!["en-US".into(), "en".into()],
            Self::ZhCn => vec!["zh-CN".into(), "zh".into(), "en-US".into(), "en".into()],
            Self::ZhTw => vec![
                "zh-TW".into(),
                "zh-Hant".into(),
                "zh".into(),
                "en-US".into(),
                "en".into(),
            ],
            Self::RoMd => vec!["ro-MD".into(), "ro".into(), "en-US".into(), "en".into()],
            Self::Nb => vec![
                "nb-NO".into(),
                "nb".into(),
                "no".into(),
                "en-US".into(),
                "en".into(),
            ],
            other => vec![
                other.bcp47_region().into(),
                other.code().into(),
                "en-US".into(),
                "en".into(),
            ],
        }
    }

    /// Parses a BCP-47 or POSIX locale tag into a supported [`Language`].
    ///
    /// Handles `_` separators, `.codeset` and `@modifier` suffixes, region/script
    /// specifics (`ro-MD`/`mo` before `ro`, `zh-Hant`/`zh-TW`/`zh-HK`/`zh-MO`
    /// before `zh-CN`), Norwegian aliases (`nb`/`nn`/`no`), legacy Indonesian (`in`),
    /// and common ISO-639-2/3 codes. Rejects `"C"`, `"POSIX"`, and malformed tags.
    pub fn from_tag(tag: &str) -> Option<Self> {
        if tag.bytes().any(|b| b < 0x20 || b == 0x7F) {
            return None;
        }
        let trimmed = tag.trim();
        if trimmed.is_empty() {
            return None;
        }
        // Strip POSIX `@modifier` and `.codeset` regardless of order.
        let without_mod = trimmed.split('@').next().unwrap_or("");
        let base = without_mod.split('.').next().unwrap_or("").trim();
        if base.is_empty() {
            return None;
        }
        let normalized: String = base
            .chars()
            .map(|c| if c == '_' { '-' } else { c.to_ascii_lowercase() })
            .collect();
        if !normalized
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return None;
        }
        if matches!(normalized.as_str(), "c" | "posix" | "und" | "root") {
            return None;
        }

        let mut parts = normalized.split('-').filter(|s| !s.is_empty());
        let primary = parts.next()?;
        let rest: Vec<&str> = parts.collect();

        match primary {
            // Moldovan MUST be checked before generic Romanian.
            "mo" | "mol" => Some(Self::RoMd),
            "ro" | "ron" | "rum" => {
                if rest.contains(&"md") {
                    Some(Self::RoMd)
                } else {
                    Some(Self::Ro)
                }
            }
            // Traditional Chinese MUST be checked before Simplified Chinese.
            "zh" | "zho" | "chi" | "cmn" | "yue" => {
                if rest
                    .iter()
                    .any(|&s| matches!(s, "hant" | "tw" | "hk" | "mo"))
                {
                    Some(Self::ZhTw)
                } else {
                    Some(Self::ZhCn)
                }
            }
            // Norwegian (Bokmål, Nynorsk, macrolanguage).
            "nb" | "nn" | "no" | "nob" | "nno" | "nor" => Some(Self::Nb),
            // Indonesian (including legacy ISO-639-1 `in`).
            "id" | "in" | "ind" => Some(Self::Id),
            // Remaining supported languages (ISO-639-1 + common ISO-639-2/3 aliases).
            "en" | "eng" => Some(Self::En),
            "ru" | "rus" => Some(Self::Ru),
            "es" | "spa" => Some(Self::Es),
            "it" | "ita" => Some(Self::It),
            "pt" | "por" => Some(Self::Pt),
            "de" | "deu" | "ger" => Some(Self::De),
            "fr" | "fra" | "fre" => Some(Self::Fr),
            "ar" | "ara" => Some(Self::Ar),
            "tr" | "tur" => Some(Self::Tr),
            "th" | "tha" => Some(Self::Th),
            "ko" | "kor" => Some(Self::Ko),
            "ja" | "jpn" => Some(Self::Ja),
            "tt" | "tat" => Some(Self::Tt),
            "tg" | "tgk" => Some(Self::Tg),
            "uz" | "uzb" => Some(Self::Uz),
            "ka" | "kat" | "geo" => Some(Self::Ka),
            "kk" | "kaz" => Some(Self::Kk),
            "be" | "bel" => Some(Self::Be),
            "uk" | "ukr" => Some(Self::Uk),
            "pl" | "pol" => Some(Self::Pl),
            "bg" | "bul" => Some(Self::Bg),
            "fi" | "fin" => Some(Self::Fi),
            "sv" | "swe" => Some(Self::Sv),
            "da" | "dan" => Some(Self::Da),
            "nl" | "nld" | "dut" => Some(Self::Nl),
            "cs" | "ces" | "cze" => Some(Self::Cs),
            "el" | "ell" | "gre" => Some(Self::El),
            "vi" | "vie" => Some(Self::Vi),
            "az" | "aze" => Some(Self::Az),
            "ky" | "kir" => Some(Self::Ky),
            _ => None,
        }
    }

    /// Selects the highest-priority supported language from OS preferences,
    /// falling back to [`Language::En`] when none match.
    pub fn from_system_preferences(tags: &[String]) -> Self {
        for tag in tags {
            if let Some(lang) = Self::from_tag(tag) {
                return lang;
            }
        }
        Self::En
    }

    /// Compact wire/storage discriminant (`0..36`).
    pub const fn to_u8(self) -> u8 {
        self as u8
    }

    /// Reconstructs a [`Language`] from its wire discriminant.
    pub const fn from_u8(byte: u8) -> Option<Self> {
        let idx = byte as usize;
        if idx < Self::ALL.len() {
            Some(Self::ALL[idx])
        } else {
            None
        }
    }

    /// Returns the static UI string catalog for this language.
    pub fn strings(self) -> &'static Strings {
        catalog::strings(self)
    }
}

impl Wire for Language {
    fn write(&self, out: &mut Encoder) -> ipc::Result<()> {
        self.to_u8().write(out)
    }

    fn read(d: &mut Decoder<'_>) -> ipc::Result<Self> {
        let raw = u8::read(d)?;
        Self::from_u8(raw).ok_or_else(ipc::invalid)
    }
}

macro_rules! define_strings {
    ( $( $(#[$meta:meta])* $field:ident ),* $(,)? ) => {
        /// Compile-time-complete catalog of every user-facing UI string in Ferrum Browser.
        #[derive(Debug, Clone, Copy)]
        pub struct Strings {
            $( $(#[$meta])* pub $field: &'static str, )*
        }

        impl Strings {
            /// Total number of fields in [`Strings`].
            pub const FIELD_COUNT: usize = 0 $( + { let _ = stringify!($field); 1 } )*;

            /// Returns every `(field_name, value)` pair for completeness validation in tests.
            #[cfg(test)]
            pub(crate) fn entries(&self) -> Vec<(&'static str, &'static str)> {
                vec![ $( (stringify!($field), self.$field), )* ]
            }
        }
    };
}

define_strings! {
    // --- Startup, storage & address labels ---
    /// Template `{err}`: startup error dialog when native window creation fails.
    startup_window_error,
    default_bookmark_home,
    engine_yandex,
    engine_custom,
    engine_unset,
    address_local_file,
    address_embedded_doc,
    address_unavailable,
    address_internal_page,
    address_no_domain,
    address_long_link,

    // --- Units for byte & duration formatting ---
    unit_bytes,
    unit_kib,
    unit_mib,
    unit_kb,
    unit_mb,
    unit_ms,
    unit_s,

    // --- Shared navigation / browser concepts ---
    new_tab,
    bookmarks,
    history,
    browsing_history,
    downloads,
    site_data,
    settings,
    nav_back,
    nav_forward,
    nav_home,
    reload,
    find_in_page,
    devtools,
    theme,
    theme_dark,
    theme_light,
    bookmark_bar,
    js_in_new_tabs,
    reduced_motion,
    reduced_motion_auto,
    reduced_motion_off,
    reduced_motion_reduce,

    // --- Window, toolbar & find-in-page tooltips and placeholders ---
    tooltip_minimize,
    tooltip_restore,
    tooltip_maximize,
    tooltip_close,
    tooltip_stop,
    tooltip_site_info,
    tooltip_bookmark,
    tooltip_zoom_out,
    tooltip_zoom_reset,
    tooltip_zoom_in,
    tooltip_toggle_theme,
    tooltip_menu,
    tooltip_find_prev,
    tooltip_find_next,
    tooltip_find_close,
    tooltip_close_tab,
    omnibox_placeholder,
    find_placeholder,
    suggestion_site,
    suggestion_page,
    fullscreen_exit,

    // --- Omnibox built-in suggestions & page context menu ---
    omnibox_home,
    omnibox_cache,
    ctx_open_link_new_tab,
    ctx_copy_link,
    ctx_copy_selection,
    ctx_reload,
    ctx_view_source,
    ctx_inspect_element,

    // --- Native browser menu ---
    menu_save_failed,
    menu_state_on,
    menu_state_off,
    menu_selected,
    menu_zoom,
    menu_main,
    menu_search,
    menu_language,
    menu_language_title,
    menu_settings_page,
    menu_zoom_in,
    menu_zoom_out,
    menu_zoom_reset,
    /// Template `{pct}`: set current zoom as default for new tabs.
    menu_zoom_default,

    // --- Site info & data clearing popup ---
    site_info_local_page,
    site_info_unavailable,
    site_info_manage_in_settings,
    site_info_open_settings,
    site_info_all_sites,
    site_info_confirm_clear_all_data,
    site_info_confirm_clear_all_cache,
    site_info_confirm_clear_site_data,
    site_info_confirm_clear_site_cache,
    site_info_confirm_data_desc,
    site_info_confirm_cache_desc,
    site_info_cancel,
    site_info_delete,
    site_info_scope_all_note,
    site_info_scope_site_note,
    site_info_history_kept,
    site_info_clearing,
    site_info_can_continue,
    site_info_profile_data,
    site_info_conn_secure,
    site_info_conn_cached,
    site_info_conn_connecting,
    site_info_conn_insecure,
    site_info_transport_all,
    site_info_no_new_conn,
    site_info_no_conn_info,
    /// Template `{cookies}`, `{local}`, `{files}`: cookies, localStorage, OPFS stats.
    site_info_stats_storage,
    /// Template `{db}`, `{cache}`: IndexedDB and Cache API stats.
    site_info_stats_db,
    /// Template `{mem}`, `{disk}`: memory and disk HTTP cache stats.
    site_info_stats_http_cache,
    site_info_clear_failed,
    site_info_cache_cleared,
    site_info_data_cleared,
    site_info_applies_all,
    site_info_includes_subdomains,
    site_info_btn_clear_all_data,
    site_info_btn_clear_site_data,
    site_info_btn_clear_all_cache,
    site_info_btn_clear_site_cache,

    // --- DevTools & Network inspector ---
    devtools_elements,
    devtools_console,
    devtools_network,
    /// Template `{tag}`: computed CSS section header in Elements inspector.
    devtools_computed_css,
    devtools_repl_placeholder,
    devtools_console_copy,
    devtools_console_copy_all,
    devtools_console_select_all,
    devtools_console_clear,
    devtools_console_empty,
    net_col_status,
    net_col_resource,
    net_col_size,
    net_col_time,
    net_empty,
    net_cache_badge,
    net_err_badge,
    net_opaque_response,
    net_local_copy,
    net_revalidated,
    net_opaque_hidden,
    net_incomplete,
    /// Template `{size}`: decoded response body size in Network details.
    net_after_decoding,
    devtools_perf,
    net_col_kind,
    net_pending_badge,
    net_canceled_badge,
    net_preserve_log,
    net_filter_all,
    net_filter_pending,
    /// Template `{active}`, `{total}`: live active and total request counts in Network toolbar.
    net_active_total,
    net_state_pending,
    net_state_streaming,
    net_state_canceled,
    perf_strip_layout,
    perf_strip_paint,
    /// Template `{n}`: pending network request count in DevTools telemetry strip.
    perf_strip_net_wait,
    perf_sec_budget,
    perf_sec_stages,
    perf_sec_memory,
    perf_sec_long_tasks,
    perf_stage_style,
    perf_stage_ui_gpu,
    perf_ram_tab,
    perf_js_heap,
    perf_images_media,
    /// Template `{dom}`, `{styles}`, `{boxes}`: live tree complexity counts in Performance tab.
    perf_dom_counts,
    /// Template `{frames}`, `{workers}`: live child iframe and Web Worker counts in Performance tab.
    perf_frames_workers,
    perf_long_tasks_empty,
    /// Template `{time}`: live hung/busy main-thread duration banner.
    perf_stalled_banner,

    // --- Start page (`about:home`) ---
    /// Template `{engine}`: search field placeholder for non-Yandex providers.
    start_search_in,
    /// Search field placeholder specifically for Yandex (allows natural case inflection).
    start_search_in_yandex,
    start_search_btn,
    start_quick_actions_aria,
    start_no_search_hint,

    // --- Library & settings pages (`about:bookmarks/history/downloads/cache/settings`) ---
    lib_nav_aria,
    settings_edit_btn,
    settings_section_browser,
    settings_section_profile,
    settings_language_label,
    settings_language_hint,
    settings_search_engine,
    settings_check_search_template,
    settings_home_page,
    settings_shown,
    settings_hidden,
    settings_default_zoom,
    settings_enabled,
    settings_disabled,
    settings_link_cache,
    settings_link_downloads,
    settings_action_open,
    settings_site_data_hint,
    cache_snapshot_lead,
    cache_http_memory,
    cache_http_disk,
    /// Template `{max}`, `{count}`: cache meter limit (MiB) and entry count.
    cache_meter_sub,
    /// Short badge appended when cache limits scale dynamically to host hardware.
    cache_limit_auto,
    /// Template `{size}`, `{pct}`: logical uncompressed RAM size and LZ4 savings percent.
    cache_meter_uncompressed,
    /// Template `{count}`, `{size}`: background disk-to-RAM preloaded entries and bytes.
    cache_meter_prefetched,
    cache_section_requests,
    cache_hits,
    cache_revalidations,
    cache_misses,
    cache_requests_note,
    cache_section_storage,
    cache_cookies,
    cache_local_storage,
    cache_storage_note,
    cache_clear_note,
    cache_section_media,
    cache_mse_active,
    cache_mse_appended,
    cache_range_memory,
    cache_range_disk,
    cache_range_hits,
    cache_media_note,
    cache_section_memory,
    cache_memory_lead,
    cache_memory_empty,
    cache_entry_fresh,
    cache_entry_stale,
    bookmarks_desc,
    bookmarks_empty,
    history_desc,
    history_empty,
    downloads_folder_label,
    downloads_empty,
    list_filter_placeholder,
    list_filter_aria,
    list_no_js_find_hint,
    list_no_results,
    /// Template `{shown}`, `{total}`: truncated profile list footer.
    list_showing_of,

    // --- Error, invalid URL, view-source, download & tab status pages ---
    invalid_url_title,
    invalid_url_desc,
    view_source_label,
    error_page_title,
    error_page_heading,
    error_page_desc,
    error_page_address_label,
    error_page_retry,
    tab_loading_generic,
    /// Template `{host}`: tab title while loading a remote document.
    tab_loading_host,
    /// Template `{url}`: tab title while loading `view-source:`.
    tab_loading_view_source,
    tab_load_error_title,
    tab_crashed_heading,
    tab_crashed_desc,
    tab_crashed_title,
    tab_spawn_failed_title,
    download_done_title,
    download_done_heading,
    download_file_label,
    download_path_label,
    download_open_manager,
    download_failed_title,
    download_failed_desc,
    image_decode_failed,

    // --- Built-in showcase pages (`about:webgl`, `about:wasm`, `about:demo`) ---
    webgl_title,
    webgl_heading,
    webgl_btn_cube,
    webgl_btn_crystal,
    webgl_btn_wave,
    webgl_mode_solid,
    webgl_mode_wireframe,
    webgl_btn_pause,
    webgl_ready,
    webgl_hint,
    wasm_title,
    wasm_heading,
    wasm_btn_zoom_in,
    wasm_btn_zoom_out,
    wasm_btn_seahorse,
    wasm_btn_palette,
    wasm_btn_reset,
    wasm_btn_fib,
    wasm_loading,
    /// Template `{size}`, `{iters}`, `{dt}`, `{cx}`, `{cy}`: live Mandelbrot Wasm metrics.
    wasm_metrics_fractal,
    /// Template `{res}`, `{dt}`: live recursive `fib(20)` Wasm metrics.
    wasm_metrics_fib,
    demo_title,
    demo_heading,
    demo_card_js,
    demo_task_placeholder,
    demo_add_btn,
    demo_task_1,
    demo_task_2,
    demo_task_3,
    demo_card_svg,
    demo_svg_desc,
    demo_card_table,
    demo_col_crate,
    demo_col_purpose,
    demo_col_status,
    demo_row_platform,
    demo_row_render,
    demo_row_webgl,
    demo_row_wasm,
    demo_card_canvas,
    demo_canvas_label,

    // --- About page (`about:ferrum`) & Help page (`about:help`) ---
    about_title,
    about_tagline,
    about_version,
    about_website,
    about_source_code,
    about_license,
    help_title,
    help_lead,
    help_section_report,
    help_issue_title_label,
    help_issue_title_placeholder,
    help_issue_body_label,
    help_issue_submit,
    help_issue_account_note,
    help_section_links,
    help_link_issues,
    /// Template `{version}`, `{os}`, `{lang}`: default text of the issue description.
    help_issue_template,
}

impl Strings {
    /// Returns the localized search input placeholder for a search provider.
    pub fn search_placeholder(&self, engine_name: &str, is_yandex: bool) -> String {
        if is_yandex {
            self.start_search_in_yandex.to_owned()
        } else {
            fmt1(self.start_search_in, "{engine}", engine_name)
        }
    }

    /// Formats the fullscreen exit button caption (`"<Exit>   Esc"`).
    pub fn fullscreen_exit_label(&self) -> String {
        format!("{}   Esc", self.fullscreen_exit)
    }

    /// Formats the crashed-tab reload button caption (`"<Reload>   Ctrl+R"`).
    pub fn crashed_reload_label(&self) -> String {
        format!("{}   Ctrl+R", self.reload)
    }

    /// Formats the startup window error dialog message.
    pub fn startup_window_error_text(&self, err: &str) -> String {
        fmt1(self.startup_window_error, "{err}", err)
    }

    /// Formats the "Open new tabs at {pct}" zoom menu label.
    pub fn zoom_default_label(&self, pct: &str) -> String {
        fmt1(self.menu_zoom_default, "{pct}", pct)
    }

    /// Formats the Elements inspector `"Computed CSS: {tag}"` header.
    pub fn computed_css_label(&self, tag: &str) -> String {
        fmt1(self.devtools_computed_css, "{tag}", tag)
    }

    /// Formats the Network inspector decoded-size line.
    pub fn net_after_decoding_label(&self, size: &str) -> String {
        fmt1(self.net_after_decoding, "{size}", size)
    }

    /// Formats the cache usage meter subtitle (`"Limit {max} MiB · Entries {count}"`).
    pub fn cache_meter_sub_label(&self, max_mib: usize, count: usize) -> String {
        let max = max_mib.to_string();
        let count = count.to_string();
        fmt2(self.cache_meter_sub, "{max}", &max, "{count}", &count)
    }

    /// Formats the uncompressed logical RAM size and compression savings line.
    pub fn cache_meter_uncompressed_label(&self, size: &str, pct: usize) -> String {
        let pct = pct.to_string();
        fmt2(self.cache_meter_uncompressed, "{size}", size, "{pct}", &pct)
    }

    /// Formats the background disk-to-RAM preload summary line.
    pub fn cache_meter_prefetched_label(&self, count: u64, size: &str) -> String {
        let count = count.to_string();
        fmt2(self.cache_meter_prefetched, "{count}", &count, "{size}", size)
    }

    /// Formats the truncated list counter (`"Showing {shown} of {total}"`).
    pub fn list_showing_of_label(&self, shown: usize, total: usize) -> String {
        let shown = shown.to_string();
        let total = total.to_string();
        fmt2(self.list_showing_of, "{shown}", &shown, "{total}", &total)
    }

    /// Formats a loading remote tab title (`"Loading {host}..."`).
    pub fn tab_loading_host_title(&self, host: &str) -> String {
        fmt1(self.tab_loading_host, "{host}", host)
    }

    /// Formats a loading `view-source:` tab title (`"Loading view-source:{url}..."`).
    pub fn tab_loading_view_source_title(&self, url: &str) -> String {
        fmt1(self.tab_loading_view_source, "{url}", url)
    }

    /// Formats the cookies / localStorage / OPFS stats line in Site Info.
    pub fn site_info_stats_storage_line(&self, cookies: usize, local: &str, files: &str) -> String {
        let cookies = cookies.to_string();
        fmt3(
            self.site_info_stats_storage,
            "{cookies}",
            &cookies,
            "{local}",
            local,
            "{files}",
            files,
        )
    }

    /// Formats the IndexedDB / Cache API stats line in Site Info.
    pub fn site_info_stats_db_line(&self, db: &str, cache: &str) -> String {
        fmt2(self.site_info_stats_db, "{db}", db, "{cache}", cache)
    }

    /// Formats the memory / disk HTTP cache stats line in Site Info.
    pub fn site_info_stats_http_cache_line(&self, mem: &str, disk: &str) -> String {
        fmt2(self.site_info_stats_http_cache, "{mem}", mem, "{disk}", disk)
    }

    /// Formats the Network toolbar active/total counter (`"Act: {active} · Total: {total}"`).
    pub fn net_active_total_label(&self, active: usize, total: usize) -> String {
        let a = active.to_string();
        let t = total.to_string();
        fmt2(self.net_active_total, "{active}", &a, "{total}", &t)
    }

    /// Formats the DevTools telemetry strip pending-network counter (`"Net: {n} wait"`).
    pub fn perf_strip_net_wait_label(&self, count: usize) -> String {
        let n = count.to_string();
        fmt1(self.perf_strip_net_wait, "{n}", &n)
    }

    /// Formats the DOM / styled / layout box complexity line in the Performance panel.
    pub fn perf_dom_counts_label(&self, dom: u32, styles: u32, boxes: u32) -> String {
        let d = dom.to_string();
        let st = styles.to_string();
        let b = boxes.to_string();
        fmt3(self.perf_dom_counts, "{dom}", &d, "{styles}", &st, "{boxes}", &b)
    }

    /// Formats the child frames / Web Workers count line in the Performance panel.
    pub fn perf_frames_workers_label(&self, frames: u16, workers: u16) -> String {
        let f = frames.to_string();
        let w = workers.to_string();
        fmt2(self.perf_frames_workers, "{frames}", &f, "{workers}", &w)
    }

    /// Formats the live hung/busy thread alert banner (`"Main thread busy: {time}…"`).
    pub fn perf_stalled_banner_label(&self, time: &str) -> String {
        fmt1(self.perf_stalled_banner, "{time}", time)
    }

    /// Formats the default issue description on `about:help`.
    pub fn help_issue_body(&self, version: &str, platform: &str, lang: &str) -> String {
        fmt3(
            self.help_issue_template,
            "{version}",
            version,
            "{os}",
            platform,
            "{lang}",
            lang,
        )
    }
}

/// Single-pass placeholder substitution that never re-scans substituted values.
pub fn fmt_many(template: &str, pairs: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len() + 32);
    let mut rest = template;
    while !rest.is_empty() {
        let mut best: Option<(usize, usize, &str)> = None;
        for &(needle, replacement) in pairs {
            if needle.is_empty() {
                continue;
            }
            if let Some(pos) = rest.find(needle)
                && best.is_none_or(|(best_pos, _, _)| pos < best_pos)
            {
                best = Some((pos, needle.len(), replacement));
            }
        }
        if let Some((pos, len, replacement)) = best {
            out.push_str(&rest[..pos]);
            out.push_str(replacement);
            rest = &rest[pos + len..];
        } else {
            out.push_str(rest);
            break;
        }
    }
    out
}

/// Replaces a single named placeholder in `template`.
pub fn fmt1(template: &str, placeholder: &str, value: &str) -> String {
    fmt_many(template, &[(placeholder, value)])
}

/// Replaces two named placeholders in `template` in a single pass.
pub fn fmt2(template: &str, p1: &str, v1: &str, p2: &str, v2: &str) -> String {
    fmt_many(template, &[(p1, v1), (p2, v2)])
}

/// Replaces three named placeholders in `template` in a single pass.
pub fn fmt3(
    template: &str,
    p1: &str,
    v1: &str,
    p2: &str,
    v2: &str,
    p3: &str,
    v3: &str,
) -> String {
    fmt_many(template, &[(p1, v1), (p2, v2), (p3, v3)])
}

fn format_decimal(value: f64, precision: usize, comma: bool) -> String {
    let formatted = format!("{value:.precision$}");
    if comma {
        formatted.replace('.', ",")
    } else {
        formatted
    }
}

/// Formats a byte count using localized binary units (`B` / `KiB` / `MiB`, 1 decimal place).
/// Matches the compact format used in Site Info and the Network Inspector.
pub fn format_bytes(lang: Language, bytes: u64) -> String {
    let s = lang.strings();
    let comma = lang.decimal_comma();
    if bytes < 1024 {
        format!("{bytes} {}", s.unit_bytes)
    } else if bytes < 1024 * 1024 {
        format!("{} {}", format_decimal(bytes as f64 / 1024.0, 1, comma), s.unit_kib)
    } else {
        format!("{} {}", format_decimal(bytes as f64 / 1_048_576.0, 1, comma), s.unit_mib)
    }
}

/// Formats a byte count using localized binary units (`B` / `KiB` 1 dec / `MiB` 2 dec).
/// Matches the detailed format used on `about:cache`.
pub fn format_bytes_precise(lang: Language, bytes: u64) -> String {
    let s = lang.strings();
    let comma = lang.decimal_comma();
    if bytes < 1024 {
        format!("{bytes} {}", s.unit_bytes)
    } else if bytes < 1024 * 1024 {
        format!("{} {}", format_decimal(bytes as f64 / 1024.0, 1, comma), s.unit_kib)
    } else {
        format!("{} {}", format_decimal(bytes as f64 / 1_048_576.0, 2, comma), s.unit_mib)
    }
}

/// Formats a downloaded file size (`B` / rounded `KB` / 1-decimal `MB`).
/// Matches the design format used on `about:downloads` and the download summary page.
pub fn format_download_size(lang: Language, bytes: u64) -> String {
    let s = lang.strings();
    let comma = lang.decimal_comma();
    if bytes < 1024 {
        format!("{bytes} {}", s.unit_bytes)
    } else if bytes < 1024 * 1024 {
        format!("{} {}", (bytes as f64 / 1024.0).round() as u64, s.unit_kb)
    } else {
        format!("{} {}", format_decimal(bytes as f64 / 1_048_576.0, 1, comma), s.unit_mb)
    }
}

/// Formats a network request duration in milliseconds (`ms` below 1 s, 2-decimal `s` at ≥ 1 s).
pub fn format_duration_ms(lang: Language, ms: u64) -> String {
    let s = lang.strings();
    if ms >= 1000 {
        format!(
            "{} {}",
            format_decimal(ms as f64 / 1000.0, 2, lang.decimal_comma()),
            s.unit_s
        )
    } else {
        format!("{ms} {}", s.unit_ms)
    }
}

/// Formats a pipeline stage duration in microseconds (`0.0 ms`..`999 ms`, or `1.25 s` at ≥ 1 s).
pub fn format_stage_us(lang: Language, us: u32) -> String {
    let s = lang.strings();
    let comma = lang.decimal_comma();
    if us >= 1_000_000 {
        format!("{} {}", format_decimal(us as f64 / 1_000_000.0, 2, comma), s.unit_s)
    } else if us >= 10_000 {
        format!("{} {}", format_decimal(us as f64 / 1_000.0, 1, comma), s.unit_ms)
    } else {
        format!("{} {}", format_decimal(us as f64 / 1_000.0, 2, comma), s.unit_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// Required `{placeholder}` tokens for every parameterized field in [`Strings`].
    const REQUIRED_PLACEHOLDERS: &[(&str, &[&str])] = &[
        ("startup_window_error", &["{err}"]),
        ("menu_zoom_default", &["{pct}"]),
        ("site_info_stats_storage", &["{cookies}", "{local}", "{files}"]),
        ("site_info_stats_db", &["{db}", "{cache}"]),
        ("site_info_stats_http_cache", &["{mem}", "{disk}"]),
        ("devtools_computed_css", &["{tag}"]),
        ("net_after_decoding", &["{size}"]),
        ("net_active_total", &["{active}", "{total}"]),
        ("perf_strip_net_wait", &["{n}"]),
        ("perf_dom_counts", &["{dom}", "{styles}", "{boxes}"]),
        ("perf_frames_workers", &["{frames}", "{workers}"]),
        ("perf_stalled_banner", &["{time}"]),
        ("start_search_in", &["{engine}"]),
        ("cache_meter_sub", &["{max}", "{count}"]),
        ("cache_meter_uncompressed", &["{size}", "{pct}"]),
        ("cache_meter_prefetched", &["{count}", "{size}"]),
        ("list_showing_of", &["{shown}", "{total}"]),
        ("tab_loading_host", &["{host}"]),
        ("tab_loading_view_source", &["{url}"]),
        ("wasm_metrics_fractal", &["{size}", "{iters}", "{dt}", "{cx}", "{cy}"]),
        ("wasm_metrics_fib", &["{res}", "{dt}"]),
        ("help_issue_template", &["{version}", "{os}", "{lang}"]),
    ];

    /// The only multiline fields: line feeds are part of their text.
    const MULTILINE_FIELDS: &[&str] = &["startup_window_error", "help_issue_template"];

    /// Validates that every field in `s` is non-empty, free of stray control characters,
    /// and preserves all required `{placeholder}` tokens.
    pub(crate) fn assert_catalog_valid(lang: Language, s: &Strings) {
        let entries = s.entries();
        assert_eq!(entries.len(), Strings::FIELD_COUNT);
        for &(name, value) in &entries {
            assert!(
                !value.trim().is_empty(),
                "language {:?} ({}): empty field `{name}`",
                lang,
                lang.code()
            );
            for ch in value.chars() {
                if ch.is_control() {
                    assert!(
                        ch == '\n' && MULTILINE_FIELDS.contains(&name),
                        "language {:?} ({}): unexpected control char {ch:?} in `{name}`",
                        lang,
                        lang.code()
                    );
                }
            }
        }
        for &(field_name, placeholders) in REQUIRED_PLACEHOLDERS {
            let value = entries
                .iter()
                .find(|&&(k, _)| k == field_name)
                .map(|&(_, v)| v)
                .unwrap_or_else(|| panic!("missing template field `{field_name}`"));
            for &token in placeholders {
                assert!(
                    value.contains(token),
                    "language {:?} ({}): template `{field_name}` = {value:?} missing placeholder `{token}`",
                    lang,
                    lang.code()
                );
            }
        }
    }

    #[test]
    fn language_all_invariants_and_roundtrips() {
        assert_eq!(Language::ALL.len(), 36);
        assert_eq!(Language::ALL[0], Language::En);
        assert_eq!(Language::default(), Language::En);

        let mut codes = HashSet::new();
        let mut names = HashSet::new();
        let mut bytes = HashSet::new();

        for (idx, &lang) in Language::ALL.iter().enumerate() {
            assert_eq!(lang.to_u8() as usize, idx);
            assert_eq!(Language::from_u8(lang.to_u8()), Some(lang));
            assert!(codes.insert(lang.code()), "duplicate code {}", lang.code());
            assert!(names.insert(lang.native_name()), "duplicate native_name {}", lang.native_name());
            assert!(bytes.insert(lang.to_u8()), "duplicate discriminant {}", lang.to_u8());

            // Round-trip via code() and bcp47_region().
            assert_eq!(Language::from_tag(lang.code()), Some(lang), "code {}", lang.code());
            assert_eq!(
                Language::from_tag(lang.bcp47_region()),
                Some(lang),
                "bcp47_region {}",
                lang.bcp47_region()
            );

            // Wire IPC round-trip.
            let encoded = lang.encode().expect("encode Language");
            assert_eq!(encoded, vec![lang.to_u8()]);
            let decoded = Language::decode(&encoded).expect("decode Language");
            assert_eq!(decoded, lang);

            // Accept-Language and navigator.languages sanity.
            let al = lang.accept_language_header();
            assert!(!al.is_empty() && al.is_ascii());
            assert!(!al.contains(['\r', '\n']));
            let nav = lang.navigator_languages();
            assert!(!nav.is_empty());
            assert_eq!(nav[0], lang.bcp47_region());
            assert!(al.starts_with(lang.bcp47_region()));
        }

        // Remaining 35 languages after En are sorted alphabetically by code().
        for pair in Language::ALL[1..].windows(2) {
            assert!(
                pair[0].code() < pair[1].code(),
                "ALL not sorted by code: {} >= {}",
                pair[0].code(),
                pair[1].code()
            );
        }

        // Invalid wire bytes are rejected.
        assert_eq!(Language::from_u8(36), None);
        assert_eq!(Language::from_u8(255), None);
        assert!(Language::decode(&[36]).is_err());
    }

    #[test]
    fn rtl_and_decimal_conventions() {
        assert!(Language::Ar.is_rtl());
        assert_eq!(Language::Ar.dir(), "rtl");
        for &lang in &Language::ALL {
            if lang != Language::Ar {
                assert!(!lang.is_rtl());
                assert_eq!(lang.dir(), "ltr");
            }
        }
        assert!(!Language::En.decimal_comma());
        assert!(!Language::ZhCn.decimal_comma());
        assert!(!Language::ZhTw.decimal_comma());
        assert!(!Language::Ja.decimal_comma());
        assert!(!Language::Ko.decimal_comma());
        assert!(!Language::Th.decimal_comma());
        assert!(Language::Ru.decimal_comma());
        assert!(Language::De.decimal_comma());
        assert!(Language::Fr.decimal_comma());
        assert!(Language::RoMd.decimal_comma());
        assert!(Language::Tr.decimal_comma());
    }

    #[test]
    fn tag_matching_handles_regional_script_posix_and_fallbacks() {
        // Moldovan vs Romanian ordering.
        assert_eq!(Language::from_tag("ro-MD"), Some(Language::RoMd));
        assert_eq!(Language::from_tag("ro_MD.UTF-8"), Some(Language::RoMd));
        assert_eq!(Language::from_tag("ro-Latn-MD"), Some(Language::RoMd));
        assert_eq!(Language::from_tag("ro-Cyrl-MD"), Some(Language::RoMd));
        assert_eq!(Language::from_tag("mo"), Some(Language::RoMd));
        assert_eq!(Language::from_tag("mo-MD"), Some(Language::RoMd));
        assert_eq!(Language::from_tag("mo_MD.UTF-8"), Some(Language::RoMd));
        assert_eq!(Language::from_tag("mol"), Some(Language::RoMd));
        assert_eq!(Language::from_tag("ro"), Some(Language::Ro));
        assert_eq!(Language::from_tag("ro-RO"), Some(Language::Ro));
        assert_eq!(Language::from_tag("ron"), Some(Language::Ro));

        // Chinese Simplified vs Traditional.
        assert_eq!(Language::from_tag("zh"), Some(Language::ZhCn));
        assert_eq!(Language::from_tag("zh-CN"), Some(Language::ZhCn));
        assert_eq!(Language::from_tag("zh-SG"), Some(Language::ZhCn));
        assert_eq!(Language::from_tag("zh-Hans"), Some(Language::ZhCn));
        assert_eq!(Language::from_tag("zh-Hans-CN"), Some(Language::ZhCn));
        assert_eq!(Language::from_tag("zh-TW"), Some(Language::ZhTw));
        assert_eq!(Language::from_tag("zh-HK"), Some(Language::ZhTw));
        assert_eq!(Language::from_tag("zh-MO"), Some(Language::ZhTw));
        assert_eq!(Language::from_tag("zh-Hant"), Some(Language::ZhTw));
        assert_eq!(Language::from_tag("zh-Hant-TW"), Some(Language::ZhTw));
        assert_eq!(Language::from_tag("zh_HK.UTF-8"), Some(Language::ZhTw));

        // Norwegian aliases.
        for tag in ["nb", "nb-NO", "nn", "nn-NO", "no", "no-NO", "nob", "nno", "nor"] {
            assert_eq!(Language::from_tag(tag), Some(Language::Nb), "tag {tag}");
        }

        // Script-bearing Windows / POSIX tags.
        assert_eq!(Language::from_tag("uz-Latn-UZ"), Some(Language::Uz));
        assert_eq!(Language::from_tag("uz-Cyrl-UZ"), Some(Language::Uz));
        assert_eq!(Language::from_tag("uz_UZ.UTF-8@cyrillic"), Some(Language::Uz));
        assert_eq!(Language::from_tag("tg-Cyrl-TJ"), Some(Language::Tg));
        assert_eq!(Language::from_tag("az-Latn-AZ"), Some(Language::Az));
        assert_eq!(Language::from_tag("az-Cyrl-AZ"), Some(Language::Az));
        assert_eq!(Language::from_tag("pt-PT"), Some(Language::Pt));
        assert_eq!(Language::from_tag("pt-BR"), Some(Language::Pt));
        assert_eq!(Language::from_tag("in-ID"), Some(Language::Id));
        assert_eq!(Language::from_tag("id_ID.UTF-8"), Some(Language::Id));
        assert_eq!(Language::from_tag("kk_KZ.UTF-8"), Some(Language::Kk));
        assert_eq!(Language::from_tag("ky-KG"), Some(Language::Ky));

        // Reject POSIX/C/empty/unsupported/malformed tags.
        for bad in ["", "   ", "C", "C.UTF-8", "POSIX", "und", "xx-YY", "en\r\n", "ru/foo"] {
            assert_eq!(Language::from_tag(bad), None, "bad tag {bad:?}");
        }

        // Priority order and English fallback.
        assert_eq!(
            Language::from_system_preferences(&[
                "xx-XX".into(),
                "C".into(),
                "uk-UA".into(),
                "ru-RU".into(),
            ]),
            Language::Uk
        );
        assert_eq!(
            Language::from_system_preferences(&["xx-XX".into(), "POSIX".into()]),
            Language::En
        );
        assert_eq!(Language::from_system_preferences(&[]), Language::En);
    }

    #[test]
    fn catalogs_pass_completeness_and_placeholder_validation() {
        let en = Language::En.strings();
        let mut catalog_ptrs = HashSet::new();

        for &lang in &Language::ALL {
            let s = lang.strings();
            assert_catalog_valid(lang, s);
            assert!(
                catalog_ptrs.insert(std::ptr::from_ref(s) as usize),
                "language {:?} ({}) shares its catalog pointer with another language",
                lang,
                lang.code()
            );
            if lang != Language::En {
                assert!(
                    !std::ptr::eq(s, en),
                    "language {:?} ({}) still points to English fallback",
                    lang,
                    lang.code()
                );
                assert!(
                    s.settings != en.settings
                        || s.new_tab != en.new_tab
                        || s.error_page_heading != en.error_page_heading,
                    "language {:?} ({}) appears untranslated (matches English UI labels)",
                    lang,
                    lang.code()
                );
            }
        }
        assert_eq!(catalog_ptrs.len(), Language::ALL.len());
        assert_ne!(Language::En.strings().settings, Language::Ru.strings().settings);
        assert_ne!(Language::En.strings().new_tab, Language::Ru.strings().new_tab);
        assert_ne!(
            Language::En.strings().error_page_heading,
            Language::Ru.strings().error_page_heading
        );
        assert_ne!(
            Language::ZhCn.strings().settings,
            Language::ZhTw.strings().settings
        );
        assert_ne!(
            Language::ZhCn.strings().new_tab,
            Language::ZhTw.strings().new_tab
        );
        assert!(!std::ptr::eq(
            Language::RoMd.strings(),
            Language::Ro.strings()
        ));
    }

    #[test]
    fn formatting_helpers_and_placeholder_safety() {
        // Single-pass fmt2 does not re-substitute text injected into v1.
        assert_eq!(
            fmt2("A={a} B={b}", "{a}", "{b}", "{b}", "done"),
            "A={b} B=done"
        );
        // Reversed placeholder order works cleanly.
        assert_eq!(
            fmt2("{b} <- {a}", "{a}", "1", "{b}", "2"),
            "2 <- 1"
        );

        // Search placeholder handles Russian Yandex prepositional case.
        assert_eq!(
            Language::Ru.strings().search_placeholder("Яндекс", true),
            "Поиск в Яндексе"
        );
        assert_eq!(
            Language::Ru.strings().search_placeholder("Google", false),
            "Поиск в Google"
        );
        assert_eq!(
            Language::En.strings().search_placeholder("Yandex", true),
            "Search Yandex"
        );
        assert_eq!(
            Language::En.strings().search_placeholder("Google", false),
            "Search Google"
        );

        // Every catalog keeps the diagnostics lines of the issue template.
        for &lang in &Language::ALL {
            let body = lang.strings().help_issue_body("1.2.3", "Test OS", "xx");
            for line in [
                "Ferrum Browser 1.2.3",
                "Test OS",
                "xx",
                "\n### ",
                "\n- Ferrum Browser",
            ] {
                assert!(body.contains(line), "{}: {body:?}", lang.code());
            }
            assert!(body.ends_with('\n') && !body.contains('{'), "{}: {body:?}", lang.code());
        }
        assert_eq!(
            Language::Ru.strings().help_issue_body("0.3.0", "Windows x64", "ru"),
            "### Что произошло?\n\n\n### Диагностика\n- Ferrum Browser 0.3.0\n- Windows x64\n- Язык интерфейса: ru\n"
        );

        // Byte & duration formatters respect units and decimal separator.
        assert_eq!(format_download_size(Language::Ru, 390), "390 Б");
        assert_eq!(format_download_size(Language::Ru, 486 * 1024), "486 КБ");
        assert_eq!(format_download_size(Language::Ru, 7_760_000), "7,4 МБ");
        assert_eq!(format_download_size(Language::En, 390), "390 B");
        assert_eq!(format_download_size(Language::En, 486 * 1024), "486 KB");
        assert_eq!(format_download_size(Language::En, 7_760_000), "7.4 MB");

        assert_eq!(format_bytes(Language::Ru, 1536), "1,5 КиБ");
        assert_eq!(format_bytes(Language::En, 1536), "1.5 KiB");
        assert_eq!(format_bytes_precise(Language::Ru, 2_621_440), "2,50 МиБ");
        assert_eq!(format_bytes_precise(Language::En, 2_621_440), "2.50 MiB");

        assert_eq!(format_duration_ms(Language::Ru, 42), "42 мс");
        assert_eq!(format_duration_ms(Language::Ru, 1250), "1,25 с");
        assert_eq!(format_duration_ms(Language::En, 42), "42 ms");
        assert_eq!(format_duration_ms(Language::En, 1250), "1.25 s");
    }
}
