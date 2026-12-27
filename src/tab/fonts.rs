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

/// Decodes a web font response or reuses a decoded `Arc<TrueTypeFont>` from
/// the shared processed-resource cache (validated by URL + SHA-256 body digest).
pub(super) fn decode_cached(
    resp: &HttpResponse,
    cache_scope: u64,
    cache_generation: u64,
    cacheable: bool,
) -> Option<Arc<TrueTypeFont>> {
    if !(200..300).contains(&resp.status) || resp.body.len() > 12 * 1024 * 1024 {
        return None;
    }
    let digest = crate::resource_cache::content_digest(&resp.body);
    let variant = crate::resource_cache::variant_tag(&digest, resp.body.len());
    let url = resp.final_url.to_string();
    if cacheable
        && let Some(font) =
            crate::resource_cache::lookup_font(cache_scope, &url, variant, &digest, resp.body.len())
    {
        return Some(font);
    }
    let font = Arc::new(decode(resp)?);
    if cacheable {
        crate::resource_cache::store_font(
            cache_scope,
            cache_generation,
            &url,
            variant,
            digest,
            resp.body.len(),
            &font,
        );
    }
    Some(font)
}

impl FontSet {
    /// Approximate byte footprint of loaded web fonts (accounted at decode time).
    pub(super) fn storage_bytes(&self) -> usize {
        self.bytes
    }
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
        font: Option<Arc<TrueTypeFont>>,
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
            js.fonts.add_shared_font(font)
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
        let mut desired: HashMap<String, Vec<WebFace>> = HashMap::new();
        let mut faces: HashMap<String, Vec<_>> = HashMap::new();
        for face in sheets.iter().flat_map(|s| &s.font_faces).take(2048) {
            if face
                .media
                .as_ref()
                .is_none_or(|v| matches_media_query(v, viewport))
            {
                let key = face
                    .family
                    .trim()
                    .trim_matches(['"', '\''])
                    .to_ascii_lowercase();
                faces.entry(key).or_default().push(face);
            }
        }
        if faces.is_empty() {
            js.fonts.set_web_faces(desired);
            return Vec::new();
        }
        let mut needed = HashMap::<String, BTreeSet<(u16, bool, u16)>>::new();
        let mut seen = HashSet::new();
        for style in styles.values() {
            if style.display == ferrum_css::Display::None {
                continue;
            }
            let family = style.font_family.as_str();
            let width = style.font_features.width_key();
            if seen.insert((family, style.font_weight, style.italic, width)) {
                for name in family.split(',').take(16) {
                    let key = name.trim().trim_matches(['"', '\'']).to_ascii_lowercase();
                    if faces.contains_key(&key) {
                        needed
                            .entry(key)
                            .or_default()
                            .insert((style.font_weight, style.italic, width));
                    }
                }
            }
        }

        // First pick active weight/italic faces per family, and collect only those
        // that actually carry `unicode-range` constraints so we skip the full DOM
        // text scan when no active `@font-face` uses `unicode-range`.
        let mut selected: Vec<(String, Vec<_>)> = Vec::new();
        let mut range_checks: Vec<&[(u32, u32)]> = Vec::new();
        for (name, group) in faces {
            let Some(wants) = needed.get(&name) else {
                continue;
            };
            let mut active = vec![false; group.len()];
            for &(weight, italic, width) in wants.iter().take(64) {
                let best = group
                    .iter()
                    .map(|f| {
                        (
                            WebFace::width_score(width, f.widths),
                            WebFace::score(weight, italic, f.weight, f.italic),
                        )
                    })
                    .min();
                for (face, used) in group.iter().zip(&mut active) {
                    *used |= best
                        == Some((
                            WebFace::width_score(width, face.widths),
                            WebFace::score(weight, italic, face.weight, face.italic),
                        ));
                }
            }
            let mut active_faces = Vec::new();
            for (face, used) in group.into_iter().zip(active) {
                if !used {
                    continue;
                }
                let range_idx = if face.ranges.is_empty() {
                    None
                } else {
                    let idx = range_checks.len();
                    range_checks.push(face.ranges.as_slice());
                    Some(idx)
                };
                active_faces.push((face, range_idx));
            }
            if !active_faces.is_empty() {
                selected.push((name, active_faces));
            }
        }

        let mut range_matched = vec![false; range_checks.len()];
        if !range_checks.is_empty() {
            let mut unmatched = range_checks.len();
            let mut seen_ascii = 0u128;
            let mut seen_cyrillic = 0u128;
            let mut feed_char = |ch: char| -> bool {
                let cp = u32::from(ch);
                if cp < 128 {
                    let bit = 1u128 << cp;
                    if seen_ascii & bit != 0 {
                        return false;
                    }
                    seen_ascii |= bit;
                } else if (0x0400..0x0480).contains(&cp) {
                    let bit = 1u128 << (cp - 0x0400);
                    if seen_cyrillic & bit != 0 {
                        return false;
                    }
                    seen_cyrillic |= bit;
                }
                for (ranges, matched) in range_checks.iter().zip(&mut range_matched) {
                    if !*matched && ranges.iter().any(|&(a, b)| cp >= a && cp <= b) {
                        *matched = true;
                        unmatched -= 1;
                        if unmatched == 0 {
                            return true;
                        }
                    }
                }
                false
            };

            let mut all_matched = false;
            'scan_inputs: for (&id, style) in styles {
                if style.display == ferrum_css::Display::None {
                    continue;
                }
                if let Some(el) = js.doc.as_element(id) {
                    for ch in el.input_value.chars().take(4096) {
                        if feed_char(ch) {
                            all_matched = true;
                            break 'scan_inputs;
                        }
                    }
                    if let Some(hint) = el.get_attr("placeholder") {
                        for ch in hint.chars().take(512) {
                            if feed_char(ch) {
                                all_matched = true;
                                break 'scan_inputs;
                            }
                        }
                    }
                }
            }
            if !all_matched {
                'scan_text: for node in &js.doc.nodes {
                    if let ferrum_html::NodeKind::Text(s) = &node.kind
                        && let Some(style) = node.parent.and_then(|id| styles.get(&id))
                        && style.display != ferrum_css::Display::None
                    {
                        for ch in s.chars().take(16384) {
                            if feed_char(ch) {
                                break 'scan_text;
                            }
                        }
                    }
                }
            }
        }

        let mut pending = Vec::new();
        for (name, group) in selected {
            for (face, range_idx) in group {
                if range_idx.is_some_and(|idx| !range_matched[idx]) {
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
                        Some(State::Ready(slot)) => {
                            if js.fonts.has_font_slot(*slot) {
                                desired.entry(name.clone()).or_default().push(WebFace {
                                    slot: *slot,
                                    widths: face.widths,
                                    weights: face.weight,
                                    italic: face.italic,
                                    ranges: face.ranges.clone(),
                                });
                            }
                        }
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
        js.fonts.set_web_faces(desired);
        pending
    }
}
