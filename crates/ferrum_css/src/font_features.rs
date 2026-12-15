//! Independent CSS properties affecting horizontal text shaping.
use crate::values::{split_top_level_commas, split_top_level_spaces};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FontFeatures {
    pub kerning: Option<bool>,
    pub common: Option<bool>,
    // Explicit low-level settings override high-level feature switches.
    pub settings: [Option<bool>; 2],
}
impl FontFeatures {
    pub fn kerning_enabled(self) -> bool {
        self.settings[0].or(self.kerning).unwrap_or(true)
    }
    pub fn ligatures_enabled(self, spacing: f32) -> bool {
        self.settings[1].or(self.common).unwrap_or(spacing == 0.)
    }
    pub(crate) fn parse(&mut self, property: &str, value: &str) {
        let value = value.trim();
        match property {
            "font-kerning" => {
                self.kerning = match value.to_ascii_lowercase().as_str() {
                    "none" => Some(false),
                    "normal" => Some(true),
                    "auto" => None,
                    _ => return,
                }
            }
            "font-variant-ligatures" => {
                let mut common = None;
                for word in value.to_ascii_lowercase().split_ascii_whitespace() {
                    match word {
                        "normal" => common = None,
                        "common-ligatures" => common = Some(true),
                        "no-common-ligatures" | "none" => common = Some(false),
                        "contextual"
                        | "no-contextual"
                        | "discretionary-ligatures"
                        | "no-discretionary-ligatures"
                        | "historical-ligatures"
                        | "no-historical-ligatures" => (),
                        _ => return,
                    }
                }
                self.common = common;
            }
            "font-feature-settings" => {
                if value.eq_ignore_ascii_case("normal") {
                    self.settings = [None; 2];
                    return;
                }
                let mut settings = [None; 2];
                for item in split_top_level_commas(value) {
                    let parts = split_top_level_spaces(item);
                    let (tag, enabled) = match &parts[..] {
                        [tag] | [tag, "on"] => (*tag, true),
                        [tag, "off"] => (*tag, false),
                        [tag, n] => {
                            if let Ok(n) = n.parse::<u32>() {
                                (*tag, n > 0)
                            } else {
                                return;
                            }
                        }
                        _ => return,
                    };
                    if tag.len() != 6
                        || !tag.is_ascii()
                        || !matches!(tag.as_bytes()[0], b'\'' | b'"')
                        || tag.as_bytes()[0] != tag.as_bytes()[5]
                    {
                        return;
                    }
                    match &tag[1..5] {
                        "kern" => settings[0] = Some(enabled),
                        "liga" => settings[1] = Some(enabled),
                        _ => {}
                    }
                }
                self.settings = settings;
            }
            _ => {}
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn low_level_overrides_and_nonzero_spacing() {
        let mut f = FontFeatures::default();
        assert!(f.kerning_enabled());
        assert!(f.ligatures_enabled(0.));
        assert!(!f.ligatures_enabled(1.));
        f.parse("font-kerning", "none");
        f.parse("font-variant-ligatures", "none");
        assert!(!f.kerning_enabled());
        assert!(!f.ligatures_enabled(0.));
        f.parse("font-feature-settings", "'kern' on, \"liga\" 1");
        assert!(f.kerning_enabled());
        assert!(f.ligatures_enabled(1.));
        f.parse("font-feature-settings", "normal");
        assert!(!f.kerning_enabled());
    }
}
