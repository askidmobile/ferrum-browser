//! Only the window changes preferences. Old profiles keep their exact
//! search template and can return to it after trying a built-in provider.
use super::{BrowserSettings, ReducedMotionPreference, sanitize_tsv};
use crate::i18n::Language;
use ferrum_net::Url;

pub(crate) const ENGINES: [(&str, &str); 4] = [
    ("DuckDuckGo", "https://html.duckduckgo.com/html/?q={query}"),
    ("Google", "https://www.google.com/search?q={query}"),
    ("Yandex", "https://yandex.ru/search/?text={query}"),
    ("Bing", "https://www.bing.com/search?q={query}"),
];

pub(crate) fn engine_display_name(index: usize, lang: Language) -> &'static str {
    if index == 2 {
        lang.strings().engine_yandex
    } else {
        ENGINES.get(index).map_or("", |(name, _)| *name)
    }
}

fn custom(pattern: &str) -> bool {
    !ENGINES.iter().any(|(_, template)| *template == pattern)
        && Url::parse_search_template(pattern).is_some()
}

pub(super) fn resolve_initial_settings(
    rows: Option<Vec<Vec<String>>>,
    os_tags: &[String],
) -> (BrowserSettings, bool) {
    let (mut settings, has_language) = rows
        .map(BrowserSettings::from_rows_with_presence)
        .unwrap_or_else(|| (BrowserSettings::default(), false));
    if !has_language {
        settings.language = Language::from_system_preferences(os_tags);
    }
    (settings, !has_language)
}

impl BrowserSettings {
    #[cfg(test)]
    pub(super) fn from_rows(rows: Vec<Vec<String>>) -> Self {
        Self::from_rows_with_presence(rows).0
    }

    pub(super) fn from_rows_with_presence(rows: Vec<Vec<String>>) -> (Self, bool) {
        let mut settings = Self::default();
        let mut has_language = false;
        for row in rows {
            let [key, value, ..] = row.as_slice() else {
                continue;
            };
            match key.as_str() {
                "dark_mode" => settings.dark_mode = value == "true",
                "home_url" => settings.home_url.clone_from(value),
                "search_template" => settings.search_template.clone_from(value),
                "custom_search_template" if custom(value) => {
                    settings.custom_search_template = Some(value.clone())
                }
                "js_enabled" => settings.js_enabled = value == "true",
                "allow_home_motion" => settings.allow_home_motion = value == "true",
                "vertical_tabs" => settings.vertical_tabs = value == "true",
                "show_bookmark_bar" => settings.show_bookmark_bar = value != "false",
                "default_zoom" => {
                    if let Ok(z) = value.parse::<f32>()
                        && z.is_finite()
                    {
                        settings.default_zoom = z.clamp(0.5, 3.0);
                    }
                }
                "language" => {
                    if let Some(lang) = Language::from_tag(value) {
                        settings.language = lang;
                        has_language = true;
                    }
                }
                "reduced_motion" => {
                    if let Some(pref) = ReducedMotionPreference::from_setting(value) {
                        settings.reduced_motion = pref;
                    }
                }
                _ => {}
            }
        }
        if custom(&settings.search_template) {
            settings.custom_search_template = Some(settings.search_template.clone());
        }
        (settings, has_language)
    }

    pub(super) fn serialize(&self) -> String {
        let mut rows = format!(
            "dark_mode\t{}\nhome_url\t{}\nsearch_template\t{}\njs_enabled\t{}\ndefault_zoom\t{}\nshow_bookmark_bar\t{}\nlanguage\t{}\nreduced_motion\t{}\n",
            self.dark_mode,
            sanitize_tsv(&self.home_url),
            sanitize_tsv(&self.search_template),
            self.js_enabled,
            self.default_zoom,
            self.show_bookmark_bar,
            self.language.code(),
            self.reduced_motion.as_str(),
        );
        if self.allow_home_motion {
            rows.push_str("allow_home_motion\ttrue\n");
        }
        if self.vertical_tabs {
            rows.push_str("vertical_tabs\ttrue\n");
        }
        if let Some(other) = &self.custom_search_template {
            rows.push_str(&format!(
                "custom_search_template\t{}\n",
                sanitize_tsv(other)
            ));
        }
        rows
    }

    pub(crate) fn custom_engine(&self) -> Option<&str> {
        if custom(&self.search_template) {
            Some(&self.search_template)
        } else {
            self.custom_search_template.as_deref()
        }
    }

    pub(crate) fn engine_name(&self, lang: Language) -> &'static str {
        ENGINES
            .iter()
            .position(|(_, t)| *t == self.search_template)
            .map(|idx| engine_display_name(idx, lang))
            .unwrap_or_else(|| {
                if custom(&self.search_template) {
                    lang.strings().engine_custom
                } else {
                    lang.strings().engine_unset
                }
            })
    }

    pub(crate) fn select_engine(&mut self, index: usize) -> bool {
        let choice = if index == ENGINES.len() {
            self.custom_engine()
        } else {
            ENGINES.get(index).map(|(_, t)| *t)
        };
        let Some(pattern) = choice.filter(|t| *t != self.search_template) else {
            return false;
        };
        let new = pattern.to_owned();
        if custom(&self.search_template) {
            self.custom_search_template = Some(self.search_template.clone());
        }
        self.search_template = new;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(raw: &str) -> BrowserSettings {
        BrowserSettings::from_rows(
            raw.lines()
                .map(|line| line.split('\t').map(str::to_owned).collect())
                .collect(),
        )
    }

    #[test]
    fn legacy_profiles_keep_provider_and_reject_invalid_zoom() {
        let before = "https://search.example/?mode=web&q={query}&mode=docs";
        let mut old = parse(&format!(
            "search_template\t{before}\ndefault_zoom\tNaN\njs_enabled\tfalse\n"
        ));
        assert_eq!(old.default_zoom, 1.);
        assert!(old.show_bookmark_bar && !old.js_enabled);
        assert_eq!(old.language, Language::En);
        old.show_bookmark_bar = false;
        assert!(old.select_engine(1));
        let mut saved = parse(&old.serialize());
        assert!(!saved.show_bookmark_bar);
        assert_eq!(saved.engine_name(Language::En), "Google");
        assert!(saved.select_engine(ENGINES.len()));
        assert_eq!(saved.search_template, before);
        assert!(!saved.select_engine(usize::MAX));
    }

    #[test]
    fn start_page_motion_is_an_opt_in_for_auto_only() {
        let mut s = parse("reduced_motion\tauto\n");
        assert!(!s.home_motion_override());
        s.allow_home_motion = true;
        assert!(parse(&s.serialize()).home_motion_override());
        assert!(s.reduced_motion.resolve(Some(true)));
        s.reduced_motion = ReducedMotionPreference::Reduce;
        assert!(!parse(&s.serialize()).home_motion_override());
    }

    #[test]
    fn theme_language_and_toolbar_preferences_round_trip() {
        let mut s = BrowserSettings::default();
        s.dark_mode = false;
        s.show_bookmark_bar = false;
        s.default_zoom = 1.25;
        s.language = Language::RoMd;
        s.reduced_motion = ReducedMotionPreference::Reduce;
        let saved = parse(&s.serialize());
        assert!(!saved.dark_mode);
        assert!(!saved.show_bookmark_bar);
        assert!((saved.default_zoom - 1.25).abs() < f32::EPSILON);
        assert!(saved.js_enabled);
        assert_eq!(saved.language, Language::RoMd);
        assert_eq!(saved.reduced_motion, ReducedMotionPreference::Reduce);

        // Invalid reduced_motion values fall back to default Auto, and resolution works cleanly.
        let invalid = parse("reduced_motion\tgarbage\n");
        assert_eq!(invalid.reduced_motion, ReducedMotionPreference::Auto);
        assert!(!ReducedMotionPreference::Auto.resolve(None));
        assert!(!ReducedMotionPreference::Auto.resolve(Some(false)));
        assert!(ReducedMotionPreference::Auto.resolve(Some(true)));
        assert!(!ReducedMotionPreference::Off.resolve(Some(true)));
        assert!(!ReducedMotionPreference::Off.resolve(Some(false)));
        assert!(ReducedMotionPreference::Reduce.resolve(Some(false)));
        assert!(ReducedMotionPreference::Reduce.resolve(None));
    }

    #[test]
    fn first_run_os_language_detection_and_explicit_preference() {
        // Fresh profile with supported OS language detects and requests persistence.
        let (fresh, needs_save) = resolve_initial_settings(None, &["ru-RU".into(), "en-US".into()]);
        assert_eq!(fresh.language, Language::Ru);
        assert!(needs_save);

        // Fresh profile with unsupported OS language falls back to English and requests persistence.
        let (fallback, needs_save) = resolve_initial_settings(None, &["xx-YY".into()]);
        assert_eq!(fallback.language, Language::En);
        assert!(needs_save);

        // Existing legacy profile without `language` row detects OS language once.
        let legacy_rows: Vec<Vec<String>> = "dark_mode\tfalse\n"
            .lines()
            .map(|l| l.split('\t').map(str::to_owned).collect())
            .collect();
        let (upgraded, needs_save) =
            resolve_initial_settings(Some(legacy_rows), &["uk-UA".into()]);
        assert!(!upgraded.dark_mode);
        assert_eq!(upgraded.language, Language::Uk);
        assert!(needs_save);

        // Saved explicit language is respected even if OS language differs.
        let saved_rows: Vec<Vec<String>> = upgraded
            .serialize()
            .lines()
            .map(|l| l.split('\t').map(str::to_owned).collect())
            .collect();
        let (reloaded, needs_save) =
            resolve_initial_settings(Some(saved_rows), &["de-DE".into()]);
        assert_eq!(reloaded.language, Language::Uk);
        assert!(!needs_save);
    }

    #[test]
    fn no_implicit_provider_switch() {
        let mut s =
            parse("search_template\tinvalid\ncustom_search_template\tdata:text/html,{query}\n");
        assert_eq!(s.engine_name(Language::En), "Not set");
        assert_eq!(s.engine_name(Language::Ru), "Не задан");
        assert!(s.custom_engine().is_none());
        assert_eq!(s.search_template, "invalid");
        for (index, (_, template)) in ENGINES.iter().enumerate() {
            assert!(s.select_engine(index));
            assert!(Url::parse_search_template(template).is_some());
        }
        assert_eq!(engine_display_name(2, Language::En), "Yandex");
        assert_eq!(engine_display_name(2, Language::Ru), "Яндекс");
    }
}
