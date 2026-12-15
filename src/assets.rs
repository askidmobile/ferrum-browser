//! Встроенные ресурсы фирменного стиля Ferrum Browser.
//!
//! Файлы из `assets/` компилируются в исполняемый файл через `include_bytes!` /
//! `include_str!`, поэтому собранный exe работает без внешних файлов рядом.

use ferrum_image::RgbaImage;
use ferrum_net::base64;
use std::sync::OnceLock;

/// Пиктограммы панели навигации из фирменного набора (24×24, штрих 1,8,
/// `currentColor`). Порядок повторяет `docs/design/icons/toolbar/`.
const TOOLBAR_ICONS: [(&str, &str); 23] = [
    ("archive", include_str!("../assets/icons/toolbar/archive.svg")),
    ("back", include_str!("../assets/icons/toolbar/back.svg")),
    ("bookmark", include_str!("../assets/icons/toolbar/bookmark.svg")),
    ("check", include_str!("../assets/icons/toolbar/check.svg")),
    ("clear", include_str!("../assets/icons/toolbar/clear.svg")),
    ("close", include_str!("../assets/icons/toolbar/close.svg")),
    ("down", include_str!("../assets/icons/toolbar/down.svg")),
    ("downloads", include_str!("../assets/icons/toolbar/downloads.svg")),
    ("file", include_str!("../assets/icons/toolbar/file.svg")),
    ("folder", include_str!("../assets/icons/toolbar/folder.svg")),
    ("forward", include_str!("../assets/icons/toolbar/forward.svg")),
    ("globe", include_str!("../assets/icons/toolbar/globe.svg")),
    ("history", include_str!("../assets/icons/toolbar/history.svg")),
    ("home", include_str!("../assets/icons/toolbar/home.svg")),
    ("menu", include_str!("../assets/icons/toolbar/menu.svg")),
    ("photo", include_str!("../assets/icons/toolbar/photo.svg")),
    ("reload", include_str!("../assets/icons/toolbar/reload.svg")),
    ("search", include_str!("../assets/icons/toolbar/search.svg")),
    ("settings", include_str!("../assets/icons/toolbar/settings.svg")),
    ("star", include_str!("../assets/icons/toolbar/star.svg")),
    ("tab", include_str!("../assets/icons/toolbar/tab.svg")),
    ("up", include_str!("../assets/icons/toolbar/up.svg")),
    ("warning", include_str!("../assets/icons/toolbar/warning.svg")),
];

/// Возвращает `d`-атрибут пути SVG-пиктограммы из набора.
///
/// Исходники SVG имеют один `<path d="...">`; строка остаётся `'static`,
/// потому что исходник вшит в бинарник.
pub(crate) fn icon_path(name: &str) -> &'static str {
    let source = TOOLBAR_ICONS
        .iter()
        .find_map(|(id, source)| (*id == name).then_some(*source))
        .unwrap_or_else(|| panic!("неизвестная иконка набора: {name}"));
    let start = source
        .find("d=\"")
        .and_then(|i| source.get(i + 3..))
        .unwrap_or_else(|| panic!("в SVG {name} нет атрибута d"));
    let end = start.find('"').unwrap_or(start.len());
    &start[..end]
}

/// Инлайновый SVG-значок с `currentColor` для внутренних страниц.
pub(crate) fn icon_svg(name: &str, size: u32) -> String {
    let d = icon_path(name);
    format!(
        r#"<svg width="{size}" height="{size}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="{d}"/></svg>"#
    )
}

/// Все 23 пиктограммы набора (для проверок целостности ресурсов).
#[allow(dead_code)]
pub(crate) fn toolbar_icon_names() -> impl Iterator<Item = &'static str> {
    TOOLBAR_ICONS.iter().map(|(name, _)| *name)
}

fn png_data_url(bytes: &[u8]) -> String {
    format!("data:image/png;base64,{}", base64::encode(bytes))
}

/// Короткий логотип «F + Ferrum» на светлом или тёмном фоне (PNG 1600×369).
pub(crate) fn short_logo_data_url(dark: bool) -> &'static str {
    static LIGHT: OnceLock<String> = OnceLock::new();
    static DARK: OnceLock<String> = OnceLock::new();
    if dark {
        DARK.get_or_init(|| {
            png_data_url(include_bytes!("../assets/brand/short-on-dark.png"))
        })
    } else {
        LIGHT.get_or_init(|| {
            png_data_url(include_bytes!("../assets/brand/short-on-light.png"))
        })
    }
}

/// Фон новой вкладки «Горы» день/ночь (PNG 1672×941) как data URL.
pub(crate) fn summits_data_url(dark: bool) -> &'static str {
    static LIGHT: OnceLock<String> = OnceLock::new();
    static DARK: OnceLock<String> = OnceLock::new();
    if dark {
        DARK.get_or_init(|| png_data_url(include_bytes!("../assets/art/summits-dark.png")))
    } else {
        LIGHT.get_or_init(|| png_data_url(include_bytes!("../assets/art/summits-light.png")))
    }
}

/// Растеризованный знак F для вкладки внутренних страниц.
/// Кэшируется один раз на тему.
pub(crate) fn mark_image(dark: bool) -> &'static RgbaImage {
    static LIGHT: OnceLock<RgbaImage> = OnceLock::new();
    static DARK: OnceLock<RgbaImage> = OnceLock::new();
    let decode = |bytes: &[u8]| {
        ferrum_image::svg::decode_svg_sized(bytes, Some(64), Some(64), [16, 17, 20, 255])
            .unwrap_or_else(|_| RgbaImage::new(1, 1))
    };
    if dark {
        DARK.get_or_init(|| decode(include_bytes!("../assets/brand/mark-on-dark.svg")))
    } else {
        LIGHT.get_or_init(|| decode(include_bytes!("../assets/brand/mark-on-light.svg")))
    }
}

/// Семейства шрифтов для растрового UI-хрома (с системными fallback).
pub(crate) const FONT_UI: &str = "Roboto, Segoe UI, Arial, sans-serif";
pub(crate) const FONT_HEADING: &str = "Montserrat, Roboto, Segoe UI, Arial, sans-serif";
pub(crate) const FONT_MONO: &str = "JetBrains Mono, Consolas, Courier New, monospace";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_design_icons_are_embedded_with_stroke_paths() {
        let names: Vec<_> = toolbar_icon_names().collect();
        assert_eq!(names.len(), 23);
        for name in names {
            let d = icon_path(name);
            assert!(d.len() > 10, "пустой путь у {name}");
            assert!(d.starts_with('M') || d.starts_with('m'), "{name}: {d}");
        }
        assert!(icon_svg("search", 20).contains("stroke=\"currentColor\""));
    }

    #[test]
    fn brand_and_landscape_assets_are_data_urls() {
        for dark in [false, true] {
            assert!(short_logo_data_url(dark).starts_with("data:image/png;base64,"));
            assert!(summits_data_url(dark).starts_with("data:image/png;base64,"));
        }
        let dark_mark = mark_image(true);
        let light_mark = mark_image(false);
        assert!(dark_mark.width > 10 && dark_mark.height > 10);
        assert!(light_mark.width > 10 && light_mark.height > 10);
    }
}
