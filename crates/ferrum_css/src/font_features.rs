//! Independent CSS properties affecting horizontal text shaping.
use crate::values::{split_top_level_commas, split_top_level_spaces};

// Keep the common case inline and allocation-free. Values use the bit
// representation of finite CSS numbers so paint and shaping keys agree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FontVariations([([u8; 4], u32); EXPLICIT_AXES + 1]);
// Reserve one additional slot for the high-level width property even
// when every explicit axis is in use.
const EXPLICIT_AXES: usize = 4;

impl FontVariations {
    pub fn get(self, tag: &[u8]) -> Option<f32> {
        self.0
            .iter()
            .take_while(|(k, _)| k[0] != 0)
            .find(|(k, _)| k.as_slice() == tag)
            .map(|(_, n)| f32::from_bits(*n))
    }

    pub fn css(self) -> String {
        let values: Vec<_> = self
            .0
            .iter()
            .take_while(|(k, _)| k[0] != 0)
            .map(|(k, n)| {
                let tag = std::str::from_utf8(k)
                    .unwrap()
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"");
                format!("\"{tag}\" {}", f32::from_bits(*n))
            })
            .collect();
        if values.is_empty() {
            "normal".into()
        } else {
            values.join(", ")
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        let mut result = Self::default();
        if value.eq_ignore_ascii_case("normal") {
            return Some(result);
        }
        for axis in split_top_level_commas(value) {
            let parts = split_top_level_spaces(axis);
            let [tag, number] = parts.as_slice() else {
                return None;
            };
            let bytes = tag.as_bytes();
            if bytes.len() != 6
                || !matches!(bytes[0], b'\'' | b'"')
                || bytes[5] != bytes[0]
                || !bytes[1..5].iter().all(|b| (32..=126).contains(b))
            {
                return None;
            }
            let key: [u8; 4] = bytes[1..5].try_into().ok()?;
            let n = crate::validate::is_valid_number(number)? as f32;
            if !n.is_finite() {
                return None;
            }
            let slot = result.0[..EXPLICIT_AXES].iter_mut().find(|(k, _)| *k == key || k[0] == 0)?;
            *slot = (key, n.to_bits());
        }
        Some(result)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FontFeatures {
    pub variations: FontVariations,
    /// CSS font-width in tenths of one percent. None denotes normal.
    pub stretch: Option<u16>,
    pub kerning: Option<bool>,
    pub common: Option<bool>,
    // Explicit low-level settings override high-level feature switches.
    pub settings: [Option<bool>; 2],
}
impl FontFeatures {
    pub fn width_key(self) -> u16 {
        // Low-level axis settings apply to the selected face, never to
        // matching or resource selection (CSS Fonts 4).
        self.stretch.unwrap_or(1000)
    }

    pub fn axes(self) -> FontVariations {
        let mut axes = self.variations;
        if let Some(width) = self.stretch
            && axes.get(b"wdth").is_none()
            && let Some(slot) = axes.0.iter_mut().find(|(k, _)| k[0] == 0)
        {
            *slot = (*b"wdth", (f32::from(width) / 10.).to_bits());
        }
        axes
    }

    pub(crate) fn parse_width(s: &str) -> Option<u16> {
        Some(match s.to_ascii_lowercase().as_str() {
            "ultra-condensed" => 500,
            "extra-condensed" => 625,
            "condensed" => 750,
            "semi-condensed" => 875,
            "normal" => 1000,
            "semi-expanded" => 1125,
            "expanded" => 1250,
            "extra-expanded" => 1500,
            "ultra-expanded" => 2000,
            _ => {
                let n = crate::validate::is_valid_number(s.strip_suffix('%')?)?;
                if n < 0. {
                    return None;
                }
                (n * 10.).round().min(u16::MAX as f64) as u16
            }
        })
    }
    pub fn kerning_enabled(self) -> bool {
        self.settings[0].or(self.kerning).unwrap_or(true)
    }
    pub fn ligatures_enabled(self, spacing: f32) -> bool {
        self.settings[1].or(self.common).unwrap_or(spacing == 0.)
    }
    pub(crate) fn parse(&mut self, property: &str, value: &str) {
        let value = value.trim();
        match property {
            "font-stretch" | "font-width" => {
                if let Some(width) = Self::parse_width(value) {
                    self.stretch = Some(width);
                }
            }
            "font-variation-settings" => {
                if let Some(settings) = FontVariations::parse(value) {
                    self.variations = settings;
                }
            }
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
    fn low_level_width_does_not_affect_face_matching() {
        let mut f = FontFeatures::default();
        f.parse("font-variation-settings", "'wdth' 75");
        assert_eq!(f.width_key(),1000);
        assert_eq!(f.axes().get(b"wdth"),Some(75.));
        f.parse("font-stretch","normal");
        assert_eq!(f.width_key(),1000);
        assert_eq!(f.axes().get(b"wdth"),Some(75.));
    }

    #[test]
    fn four_explicit_axes_do_not_displace_the_stretch_axis() {
        let mut f = FontFeatures::default();
        f.parse("font-stretch", "75%");
        f.parse("font-variation-settings", "'wght' 700, 'opsz' 16, 'GRAD' 0, 'slnt' 0");
        assert_eq!(f.axes().get(b"wdth"), Some(75.));
        assert_eq!(f.axes().get(b"slnt"), Some(0.));
        assert_eq!(f.variations.get(b"wdth"), None);
        f.parse("font-variation-settings", "'wght' 700, 'opsz' 16, 'GRAD' 0, 'wdth' 85");
        assert_eq!(f.axes().get(b"wdth"), Some(85.));
    }

    #[test]
    fn variation_axes_and_stretch_are_independent() {
        let mut f = FontFeatures::default();
        f.parse("font-stretch", "expanded");
        assert_eq!(f.width_key(), 1250);
        assert_eq!(f.axes().get(b"wdth"), Some(125.));
        f.parse(
            "font-variation-settings",
            "'wdth' 40, 'wdth' 75, 'wght' 550",
        );
        assert_eq!(f.width_key(), 1250);
        assert_eq!(f.axes().get(b"wdth"), Some(75.));
        assert_eq!(f.axes().get(b"wght"), Some(550.));
        f.parse("font-variation-settings", "'x' 0");
        assert_eq!(f.axes().get(b"wdth"), Some(75.));
        f.parse("font-variation-settings", "normal");
        assert_eq!(f.axes().get(b"wdth"), Some(125.));
    }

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
