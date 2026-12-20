//! Document-local @font-face loading. A URL is decoded at most once, even
//! when several rules expose it under different names or weight ranges.

use super::*;
use ferrum_css::parser::matches_media_query;
use ferrum_render::{TrueTypeFont, text::WebFace};
use std::collections::BTreeSet;

const MAX_RESOURCES: usize = 64;
const MAX_BYTES: usize = 48 * 1024 * 1024;
/// Short coalescing window for sibling `@font-face` downloads so multi-weight font
/// bursts trigger a single style/layout/repaint pass instead of N full relayouts.
const FONT_COALESCE_WINDOW: std::time::Duration = std::time::Duration::from_millis(32);

enum State {
    Loading,
    Ready(u16),
    Failed,
}

#[derive(Default)]
pub(super) struct FontSet {
    resources: HashMap<String, State>,
    bytes: usize,
    coalesced_since: Option<std::time::Instant>,
}

pub(super) fn decode(resp: &HttpResponse) -> Option<TrueTypeFont> {
    if !(200..300).contains(&resp.status) || resp.body.len() > 12 * 1024 * 1024 {
        return None;
    }
    TrueTypeFont::from_bytes(resp.body.clone()).ok()
}

impl FontSet {
    /// Drops in-flight `Loading` entries while preserving already-decoded
    /// `Ready` web fonts across visual mirror re-snapshots.
    pub(super) fn retain_ready(&mut self) {
        self.resources
            .retain(|_, state| matches!(state, State::Ready(_)));
        self.coalesced_since = None;
    }

    #[inline]
    pub(super) fn loading_count(&self) -> usize {
        self.resources
            .values()
            .filter(|s| matches!(s, State::Loading))
            .count()
    }

    #[inline]
    pub(super) fn has_coalesced_ready(&self) -> bool {
        self.coalesced_since.is_some()
    }

    #[inline]
    pub(super) fn clear_coalesced(&mut self) {
        self.coalesced_since = None;
    }

    #[inline]
    pub(super) fn take_coalesced_flush(&mut self, now: std::time::Instant) -> bool {
        let Some(since) = self.coalesced_since else {
            return false;
        };
        if self.loading_count() == 0 || now.saturating_duration_since(since) >= FONT_COALESCE_WINDOW
        {
            self.coalesced_since = None;
            true
        } else {
            false
        }
    }

    /// Registers a completed `@font-face` download. Returns `true` when layout should
    /// invalidate immediately (all in-flight web fonts done or batch window elapsed),
    /// or `false` when another sibling `@font-face` is still arriving within the 32 ms window.
    pub(super) fn finish(
        &mut self,
        key: &str,
        font: Option<TrueTypeFont>,
        js: &mut JsRuntime,
        allow_coalesce: bool,
    ) -> bool {
        let Some(state) = self.resources.get_mut(key) else {
            return false;
        };
        let slot = font.and_then(|font| {
            let used = self.bytes + font.storage_bytes();
            if used > MAX_BYTES {
                return None;
            }
            self.bytes = used;
            js.fonts.add_font(font)
        });
        let loaded = slot.is_some();
        *state = slot.map_or(State::Failed, State::Ready);
        js.view.invalidate();
        if !loaded {
            // Immediately trigger `FontSet::resolve()` on failure so fallback
            // `src: url(bad), url(valid)` candidates start downloading right away.
            self.coalesced_since = None;
            return true;
        }
        let now = std::time::Instant::now();
        self.coalesced_since.get_or_insert(now);
        if !allow_coalesce {
            self.coalesced_since = None;
            return true;
        }
        self.take_coalesced_flush(now)
    }

    pub(super) fn resolve(
        &mut self,
        js: &mut JsRuntime,
        styles: &HashMap<NodeId, ComputedStyle>,
        sheets: &[Rc<Stylesheet>],
        viewport: MediaViewport,
        base: &Url,
    ) -> Vec<Url> {
        js.fonts.clear_web_faces();
        let mut faces: HashMap<String, Vec<_>> = HashMap::new();
        for face in sheets.iter().flat_map(|s| &s.font_faces).take(2048) {
            if face
                .media
                .as_ref()
                .is_none_or(|v| matches_media_query(v, viewport))
            {
                faces
                    .entry(face.family.to_ascii_lowercase())
                    .or_default()
                    .push(face);
            }
        }
        if faces.is_empty() {
            return Vec::new();
        }
        let mut needed = HashMap::<String, BTreeSet<(u16, bool)>>::new();
        let mut chars = BTreeSet::new();
        let mut seen = HashSet::new();
        for (&id, style) in styles {
            if style.display == ferrum_css::Display::None {
                continue;
            }
            let family = style.font_family.as_str();
            if seen.insert((family, style.font_weight, style.italic)) {
                for name in family.split(',').take(16) {
                    let key = name.trim().trim_matches(['"', '\'']).to_ascii_lowercase();
                    if faces.contains_key(&key) {
                        needed
                            .entry(key)
                            .or_default()
                            .insert((style.font_weight, style.italic));
                    }
                }
            }
            if let Some(el) = js.doc.as_element(id) {
                chars.extend(el.input_value.chars().take(4096).map(u32::from));
                if let Some(hint) = el.get_attr("placeholder") {
                    chars.extend(hint.chars().take(512).map(u32::from));
                }
            }
        }
        for node in &js.doc.nodes {
            if let ferrum_html::NodeKind::Text(s) = &node.kind
                && let Some(style) = node.parent.and_then(|id| styles.get(&id))
                && style.display != ferrum_css::Display::None
            {
                chars.extend(s.chars().take(16384).map(u32::from));
            }
        }

        let mut pending = Vec::new();
        for (name, group) in faces {
            let Some(wants) = needed.get(&name) else {
                continue;
            };
            let mut active = vec![false; group.len()];
            for &(weight, italic) in wants.iter().take(64) {
                let best = group
                    .iter()
                    .map(|f| WebFace::score(weight, italic, f.weight, f.italic))
                    .min();
                for (face, used) in group.iter().zip(&mut active) {
                    *used |= best == Some(WebFace::score(weight, italic, face.weight, face.italic));
                }
            }
            for (face, used) in group.iter().zip(active) {
                if !used
                    || (!face.ranges.is_empty()
                        && !face
                            .ranges
                            .iter()
                            .any(|&(a, b)| chars.range(a..=b).next().is_some()))
                {
                    continue;
                }
                for src in &face.sources {
                    if src.len() > 12 * 1024 * 1024 {
                        continue;
                    }
                    let Ok(url) = base.join(src) else {
                        continue;
                    };
                    if !matches!(url.scheme.as_str(), "http" | "https" | "data" | "file") {
                        continue;
                    }
                    let key = url.to_string();
                    match self.resources.get(&key) {
                        Some(State::Failed) => continue,
                        Some(State::Ready(slot)) => js.fonts.expose_face(
                            &name,
                            WebFace {
                                slot: *slot,
                                weights: face.weight,
                                italic: face.italic,
                                ranges: face.ranges.clone(),
                            },
                        ),
                        Some(State::Loading) => {}
                        None if self.resources.len() < MAX_RESOURCES && self.bytes < MAX_BYTES => {
                            self.resources.insert(key, State::Loading);
                            pending.push(url);
                        }
                        None => {}
                    }
                    break;
                }
            }
        }
        pending
    }
}
