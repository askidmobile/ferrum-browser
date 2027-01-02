//! Arena-allocated live DOM representation (`Document`, `NodeId`, `Node`, `ElementData`)
//! with form control states, `<canvas>` RGBA surfaces, and HTML serialization.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hasher, RandomState};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Source of unique [`Document::epoch`] identities.
static NEXT_DOCUMENT_EPOCH: AtomicU64 = AtomicU64::new(1);

/// Unique per live `Document` arena. Cloning a document allocates a fresh
/// identity, so cross-document caches can never merge independent arenas,
/// including the derived `Clone` of `Document`.
#[derive(Debug)]
pub struct ArenaEpoch(u64);

impl ArenaEpoch {
    #[inline]
    pub fn get(&self) -> u64 {
        self.0
    }
}

impl Clone for ArenaEpoch {
    fn clone(&self) -> Self {
        ArenaEpoch(NEXT_DOCUMENT_EPOCH.fetch_add(1, Ordering::Relaxed))
    }
}

#[cfg(test)]
mod doctype_tests;
#[cfg(test)]
mod tests;

/// Stable DOM node handle. The low half stores a slot generation and the high
/// half the arena slot, so a slot reused after collection never matches an
/// older handle. Both halves fit in a single `usize` (and in an exact IEEE-754
/// double through the existing JavaScript/wire numeric round-trips).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct NodeId(pub usize);

/// Mixes the packed slot/generation token before it reaches the hasher.
///
/// The arena packs `slot << 26 | generation`, and nearly every live node uses
/// generation 1, so the low 26 bits of `NodeId.0` are identical for all of
/// them. Multiply-only hashers such as `FxHasher` are bijective modulo 2^k on
/// the low k bits, which collapses every table keyed by `NodeId` into a single
/// probe chain. A SplitMix64-style finalizer brings the slot bits down into
/// every output bit while remaining a deterministic function of `NodeId.0`
/// (so it stays consistent with `Eq`).
#[inline]
fn mix_node_id(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

impl std::hash::Hash for NodeId {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64(mix_node_id(self.0 as u64));
    }
}

const NODE_ID_HALF_BITS: u32 = if usize::BITS > 52 { 26 } else { usize::BITS / 2 };
const NODE_ID_MASK: usize = (1usize << NODE_ID_HALF_BITS) - 1;

impl NodeId {
    /// Slot 0 generation 0: the main document root and the historical
    /// `NodeId(0)` sentinel used for "document root".
    pub const ROOT: Self = NodeId(0);

    #[inline]
    pub fn from_slot(slot: usize, generation: u32) -> Self {
        NodeId(
            ((slot & NODE_ID_MASK) << NODE_ID_HALF_BITS)
                | (generation as usize & NODE_ID_MASK),
        )
    }

    #[inline]
    pub fn slot(self) -> usize {
        self.0 >> NODE_ID_HALF_BITS
    }

    #[inline]
    pub fn generation(self) -> u32 {
        (self.0 & NODE_ID_MASK) as u32
    }
}

/// Slot storage for the DOM arena. Freed slots stay as tombstones until reused;
/// indexing by a stale [`NodeId`] yields an inert dead node instead of a newer
/// node that occupies the same slot.
#[derive(Debug, Clone)]
pub struct NodeArena {
    slots: Vec<NodeSlot>,
    /// Read-only tombstone returned by `Index` for stale tokens. It is never
    /// mutated, so a stale read can never observe links written elsewhere.
    dead: Node,
    /// Write sink for `IndexMut` on stale tokens. It is reset before every
    /// such access and never exposed through `Index`, so writes through a
    /// stale id are discarded instead of mutating shared state or linking live
    /// nodes together.
    scratch: Node,
    live: usize,
}

#[derive(Debug, Clone)]
struct NodeSlot {
    generation: u32,
    alive: bool,
    node: Node,
}

pub struct NodeArenaIter<'a> {
    slots: std::slice::Iter<'a, NodeSlot>,
}

impl<'a> Iterator for NodeArenaIter<'a> {
    type Item = &'a Node;

    fn next(&mut self) -> Option<Self::Item> {
        for slot in self.slots.by_ref() {
            if slot.alive {
                return Some(&slot.node);
            }
        }
        None
    }
}

fn dead_node() -> Node {
    Node {
        id: NodeId::ROOT,
        kind: NodeKind::DocumentFragment,
        owner_doc: NodeId::ROOT,
        parent: None,
        first_child: None,
        last_child: None,
        prev_sibling: None,
        next_sibling: None,
        subtree_mutation: 0,
        img_subtree: false,
    }
}

impl NodeArena {
    fn new(root: Node) -> Self {
        Self {
            slots: vec![NodeSlot {
                generation: 0,
                alive: true,
                node: root,
            }],
            dead: dead_node(),
            scratch: dead_node(),
            live: 1,
        }
    }

    /// Number of live nodes (the historical `Document::nodes.len()`).
    #[inline]
    pub fn len(&self) -> usize {
        self.live
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.live == 0
    }

    /// High-water slot count including tombstoned slots awaiting reuse.
    #[inline]
    pub fn slot_len(&self) -> usize {
        self.slots.len()
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.slots.capacity()
    }

    pub fn reserve_exact(&mut self, additional: usize) {
        self.slots.reserve_exact(additional);
    }

    pub fn iter(&self) -> NodeArenaIter<'_> {
        NodeArenaIter {
            slots: self.slots.iter(),
        }
    }

    #[inline]
    pub fn get(&self, token: usize) -> Option<&Node> {
        let id = NodeId(token);
        let slot = self.slots.get(id.slot())?;
        (slot.alive && slot.generation == id.generation()).then_some(&slot.node)
    }

    #[inline]
    pub fn get_mut(&mut self, token: usize) -> Option<&mut Node> {
        let id = NodeId(token);
        let slot = self.slots.get_mut(id.slot())?;
        (slot.alive && slot.generation == id.generation()).then_some(&mut slot.node)
    }

    fn push_new(&mut self, generation: u32, node: Node) -> usize {
        let index = self.slots.len();
        self.slots.push(NodeSlot {
            generation,
            alive: true,
            node,
        });
        self.live += 1;
        index
    }

    fn next_generation(&self, slot: usize) -> u32 {
        let next = (self
            .slots
            .get(slot)
            .map_or(0, |entry| entry.generation.wrapping_add(1)))
            & (NODE_ID_MASK as u32);
        if next == 0 { 1 } else { next }
    }

    fn reuse(&mut self, slot: usize, generation: u32, node: Node) {
        if let Some(entry) = self.slots.get_mut(slot)
            && !entry.alive
        {
            entry.generation = generation;
            entry.alive = true;
            entry.node = node;
            self.live += 1;
        }
    }

    fn free(&mut self, id: NodeId) -> bool {
        let Some(entry) = self.slots.get_mut(id.slot()) else {
            return false;
        };
        if !entry.alive || entry.generation != id.generation() {
            return false;
        }
        entry.alive = false;
        entry.node = dead_node();
        self.live -= 1;
        true
    }
}

impl std::ops::Index<usize> for NodeArena {
    type Output = Node;

    #[inline]
    fn index(&self, token: usize) -> &Node {
        self.get(token).unwrap_or(&self.dead)
    }
}

impl std::ops::IndexMut<usize> for NodeArena {
    #[inline]
    fn index_mut(&mut self, token: usize) -> &mut Node {
        let id = NodeId(token);
        let valid = self.slots.get(id.slot()).is_some_and(|entry| {
            entry.alive && entry.generation == id.generation()
        });
        if valid {
            &mut self.slots[id.slot()].node
        } else {
            // Stale writes are dropped: restore the canonical tombstone before
            // handing out the sink so no previous stale write can leak into
            // this access or reach live nodes through a shared `dead` node.
            self.scratch = dead_node();
            &mut self.scratch
        }
    }
}

impl<'a> IntoIterator for &'a NodeArena {
    type Item = &'a Node;
    type IntoIter = NodeArenaIter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Namespace {
    Html,
    Svg,
    MathMl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocWrapperKind {
    HtmlDocument,
    XmlDocument,
    PlainDocument,
}

/// HTML document compatibility mode (WHATWG HTML parsing §13.2.6.4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompatMode {
    Quirks,
    LimitedQuirks,
    Standards,
}

impl CompatMode {
    /// Value exposed by `document.compatMode`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Quirks => "BackCompat",
            Self::LimitedQuirks | Self::Standards => "CSS1Compat",
        }
    }

    /// True only for full quirks mode (limited quirks mode stays standards
    /// for selector/CSS quirks such as the table `text-align` reset).
    pub fn is_quirks(self) -> bool {
        matches!(self, Self::Quirks)
    }
}

#[derive(Debug, Clone)]
pub struct DocNodeMeta {
    pub content_type: String,
    pub url: String,
    pub is_html: bool,
    pub wrapper_kind: DocWrapperKind,
    /// True for an `about:srcdoc` document: its compatibility mode is fixed
    /// to no-quirks and the parser/`document.open()` cannot change it
    /// (WHATWG HTML §13.2.6.4.1).
    pub fixed_no_quirks: bool,
    /// Explicit compatibility-mode override for a document root. Used while
    /// `document.open()` resets a document to no-quirks until the parser sees
    /// a DOCTYPE, and by mirrored documents copying the resolved mode of
    /// their source document.
    pub compat_override: Option<CompatMode>,
    /// True while a root `document.write()` stream opened without
    /// `document.open()` has not been closed by `document.close()`: only the
    /// first write of such a stream may still carry a DOCTYPE (Chrome treats
    /// it as an implicit `open()`; later ones go to the running parser).
    pub write_stream_open: bool,
}

#[derive(Debug, Clone)]
pub struct CanvasSurface {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl CanvasSurface {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width: width.min(4096),
            height: height.min(4096),
            // A blank bitmap is implicit until the first draw. Parsing
            // markup alone must not allocate the entire backing surface.
            rgba: Vec::new(),
        }
    }
}

/// The node owns its identity and tree links. Attribute and control data can
/// be shared until the first write, including across document snapshots.
#[derive(Debug, Clone)]
pub struct ElementData(Arc<ElementFields>);

impl ElementData {
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl std::ops::Deref for ElementData {
    type Target = ElementFields;

    #[inline]
    fn deref(&self) -> &ElementFields {
        &self.0
    }
}

impl std::ops::DerefMut for ElementData {
    #[inline]
    fn deref_mut(&mut self) -> &mut ElementFields {
        Arc::make_mut(&mut self.0)
    }
}

#[derive(Debug, Clone)]
pub struct ElementFields {
    pub tag_name: String,
    pub qualified_name: String,
    pub attribute_generation: u64,
    pub namespace: Namespace,
    pub namespace_uri: Option<Cow<'static, str>>,
    pub attributes: Vec<(String, String)>,
    /// Parallel per-attribute namespace URIs; empty when all attributes have `None` namespace.
    pub attr_ns: Vec<Option<String>>,
    pub id: Option<String>,
    pub classes: Vec<String>,
    pub input_value: String,
    pub dirty_value: bool,
    pub user_edited: bool,
    /// True while the user's edit buffer is not a valid value for a typed input.
    pub bad_input: bool,
    /// Active keyboard segment and digit buffer for temporal inputs.
    pub input_segment: u8,
    pub input_buffer: String,
    pub segment_fields: [u32; 8],
    pub custom_validity: String,
    /// Anchor and active end in UTF-8 bytes. DOM accessors convert UTF-16 offsets.
    pub selection: Option<(usize, usize)>,
    /// Direction of a collapsed selection; non-collapsed direction comes from
    /// the anchor/caret order in `selection`.
    pub selection_backward: bool,
    /// Set once a text control's selection/editor is initialized (focus,
    /// setSelectionRange, select, value setter or editing). Chrome 159 keeps
    /// the fresh `input type=text` setRangeText quirk only while unset.
    pub selection_initialized: bool,
    pub checked: bool,
    pub default_checked: bool,
    pub dirty_checked: bool,
    /// Checkbox `indeterminate` state (not reflected to an attribute).
    pub indeterminate: bool,
    pub disabled: bool,
    pub selected: bool,
    pub default_selected: bool,
    pub has_prefix: bool,
    /// Parser mark: the input ended inside this raw text element before
    /// its end tag came. The content stays in the DOM, but such a
    /// `<script>` is never prepared or executed (Chrome 159).
    pub raw_text_unterminated: bool,
    /// Internal CSSOM inline declaration list (`(property, value, important)`) when pending
    /// `var()` shorthand substitutions were partially overridden or partially removed via `el.style`.
    pub cssom_style: Option<Vec<(String, String, bool)>>,
}

fn adjust_foreign_attr_ns(name: &str) -> Option<(&'static str, &'static str)> {
    // WHATWG HTML §13.2.6.1 "adjust foreign attributes"
    if name.eq_ignore_ascii_case("xlink:actuate") {
        Some(("xlink:actuate", "http://www.w3.org/1999/xlink"))
    } else if name.eq_ignore_ascii_case("xlink:arcrole") {
        Some(("xlink:arcrole", "http://www.w3.org/1999/xlink"))
    } else if name.eq_ignore_ascii_case("xlink:href") {
        Some(("xlink:href", "http://www.w3.org/1999/xlink"))
    } else if name.eq_ignore_ascii_case("xlink:role") {
        Some(("xlink:role", "http://www.w3.org/1999/xlink"))
    } else if name.eq_ignore_ascii_case("xlink:show") {
        Some(("xlink:show", "http://www.w3.org/1999/xlink"))
    } else if name.eq_ignore_ascii_case("xlink:title") {
        Some(("xlink:title", "http://www.w3.org/1999/xlink"))
    } else if name.eq_ignore_ascii_case("xlink:type") {
        Some(("xlink:type", "http://www.w3.org/1999/xlink"))
    } else if name.eq_ignore_ascii_case("xml:lang") {
        Some(("xml:lang", "http://www.w3.org/XML/1998/namespace"))
    } else if name.eq_ignore_ascii_case("xml:space") {
        Some(("xml:space", "http://www.w3.org/XML/1998/namespace"))
    } else if name.eq_ignore_ascii_case("xmlns") {
        Some(("xmlns", "http://www.w3.org/2000/xmlns/"))
    } else if name.eq_ignore_ascii_case("xmlns:xlink") {
        Some(("xmlns:xlink", "http://www.w3.org/2000/xmlns/"))
    } else {
        None
    }
}

const SVG_MIXED_TAGS: &[&str] = &[
    "altGlyph", "altGlyphDef", "altGlyphItem", "animateColor", "animateMotion",
    "animateTransform", "clipPath", "feBlend", "feColorMatrix", "feComponentTransfer",
    "feComposite", "feConvolveMatrix", "feDiffuseLighting", "feDisplacementMap",
    "feDistantLight", "feDropShadow", "feFlood", "feFuncA", "feFuncB", "feFuncG",
    "feFuncR", "feGaussianBlur", "feImage", "feMerge", "feMergeNode", "feMorphology",
    "feOffset", "fePointLight", "feSpecularLighting", "feSpotLight", "feTile",
    "feTurbulence", "foreignObject", "glyphRef", "linearGradient", "radialGradient",
    "textPath",
];

const SVG_MIXED_ATTRS: &[&str] = &[
    "attributeName", "attributeType", "baseFrequency", "baseProfile", "calcMode",
    "clipPathUnits", "diffuseConstant", "edgeMode", "filterUnits", "glyphRef",
    "gradientTransform", "gradientUnits", "kernelMatrix", "kernelUnitLength",
    "keyPoints", "keySplines", "keyTimes", "lengthAdjust", "limitingConeAngle",
    "markerHeight", "markerUnits", "markerWidth", "maskContentUnits", "maskUnits",
    "numOctaves", "pathLength", "patternContentUnits", "patternTransform",
    "patternUnits", "pointsAtX", "pointsAtY", "pointsAtZ", "preserveAlpha",
    "preserveAspectRatio", "primitiveUnits", "refX", "refY", "repeatCount",
    "repeatDur", "requiredExtensions", "requiredFeatures", "specularConstant",
    "specularExponent", "spreadMethod", "startOffset", "stdDeviation", "stitchTiles",
    "surfaceScale", "systemLanguage", "tableValues", "targetX", "targetY",
    "textLength", "viewBox", "viewTarget", "xChannelSelector", "yChannelSelector",
    "zoomAndPan",
];

pub(crate) fn canonical_svg_tag(tag: &str) -> std::borrow::Cow<'_, str> {
    if let Some(&mixed) = SVG_MIXED_TAGS.iter().find(|s| s.eq_ignore_ascii_case(tag)) {
        std::borrow::Cow::Borrowed(mixed)
    } else if tag.bytes().any(|b| b.is_ascii_uppercase()) {
        std::borrow::Cow::Owned(tag.to_ascii_lowercase())
    } else {
        std::borrow::Cow::Borrowed(tag)
    }
}

fn canonical_svg_attr(attr: &str) -> Option<&'static str> {
    SVG_MIXED_ATTRS.iter().copied().find(|s| s.eq_ignore_ascii_case(attr))
}

pub const HTML_NAMESPACE_URI: &str = "http://www.w3.org/1999/xhtml";
pub const SVG_NAMESPACE_URI: &str = "http://www.w3.org/2000/svg";
pub const MATHML_NAMESPACE_URI: &str = "http://www.w3.org/1998/Math/MathML";
pub const XML_NAMESPACE_URI: &str = "http://www.w3.org/XML/1998/namespace";
pub const XMLNS_NAMESPACE_URI: &str = "http://www.w3.org/2000/xmlns/";
pub const XLINK_NAMESPACE_URI: &str = "http://www.w3.org/1999/xlink";

/// Interns standard DOM/SVG/XML namespace URIs as static borrowed strings so
/// common elements do not allocate a heap `String` per element.
#[inline]
pub fn intern_namespace_uri(ns: Option<&str>) -> Option<Cow<'static, str>> {
    match ns {
        None => None,
        Some(HTML_NAMESPACE_URI) => Some(Cow::Borrowed(HTML_NAMESPACE_URI)),
        Some(SVG_NAMESPACE_URI) => Some(Cow::Borrowed(SVG_NAMESPACE_URI)),
        Some(MATHML_NAMESPACE_URI) => Some(Cow::Borrowed(MATHML_NAMESPACE_URI)),
        Some(XML_NAMESPACE_URI) => Some(Cow::Borrowed(XML_NAMESPACE_URI)),
        Some(XMLNS_NAMESPACE_URI) => Some(Cow::Borrowed(XMLNS_NAMESPACE_URI)),
        Some(XLINK_NAMESPACE_URI) => Some(Cow::Borrowed(XLINK_NAMESPACE_URI)),
        Some(other) => Some(Cow::Owned(other.to_owned())),
    }
}

impl ElementData {
    pub fn new(
        tag_name: &str,
        namespace: Namespace,
        mut attributes: Vec<(String, String)>,
    ) -> Self {
        let ns_uri = match namespace {
            Namespace::Html => Some(Cow::Borrowed(HTML_NAMESPACE_URI)),
            Namespace::Svg => Some(Cow::Borrowed(SVG_NAMESPACE_URI)),
            Namespace::MathMl => Some(Cow::Borrowed(MATHML_NAMESPACE_URI)),
        };
        let canon_tag = if namespace == Namespace::Svg {
            canonical_svg_tag(tag_name)
        } else {
            std::borrow::Cow::Borrowed(tag_name)
        };
        let mut attr_ns = Vec::new();
        if namespace == Namespace::Html || namespace == Namespace::MathMl {
            for (k, _) in &mut attributes {
                k.make_ascii_lowercase();
                // WHATWG HTML §13.2.6.1 "adjust MathML attributes" (Chrome 159).
                if namespace == Namespace::MathMl && k == "definitionurl" {
                    *k = String::from("definitionURL");
                }
            }
        } else if namespace == Namespace::Svg && !attributes.is_empty() {
            let mut any_ns = false;
            let mut computed = Vec::with_capacity(attributes.len());
            for (k, _) in &mut attributes {
                if let Some((canon_qname, uri)) = adjust_foreign_attr_ns(k) {
                    if k != canon_qname {
                        *k = String::from(canon_qname);
                    }
                    any_ns = true;
                    computed.push(Some(String::from(uri)));
                } else {
                    if let Some(mixed) = canonical_svg_attr(k) {
                        if k != mixed {
                            *k = String::from(mixed);
                        }
                    } else {
                        k.make_ascii_lowercase();
                    }
                    computed.push(None);
                }
            }
            if any_ns {
                attr_ns = computed;
            }
        }
        let mut el = Self::new_local(&canon_tag, namespace, ns_uri, attributes);
        if !attr_ns.is_empty() {
            Arc::make_mut(&mut el.0).attr_ns = attr_ns;
        }
        el
    }

    pub fn new_local(
        local_name: &str,
        namespace: Namespace,
        namespace_uri: Option<Cow<'static, str>>,
        attributes: Vec<(String, String)>,
    ) -> Self {
        let mut elem = Self(Arc::new(ElementFields {
            tag_name: local_name.to_ascii_lowercase(),
            qualified_name: local_name.to_owned(),
            attribute_generation: 0,
            namespace,
            namespace_uri,
            attributes,
            attr_ns: Vec::new(),
            id: None,
            classes: Vec::new(),
            input_value: String::new(),
            dirty_value: false,
            user_edited: false,
            bad_input: false,
            input_segment: 0,
            input_buffer: String::new(),
            segment_fields: [u32::MAX; 8],
            custom_validity: String::new(),
            selection: None,
            selection_backward: false,
            selection_initialized: false,
            checked: false,
            default_checked: false,
            dirty_checked: false,
            indeterminate: false,
            disabled: false,
            selected: false,
            default_selected: false,
            has_prefix: false,
            cssom_style: None,
            raw_text_unterminated: false,
        }));
        elem.sync_fast_fields(true, false);
        elem
    }

    pub fn new_with_ns(
        qualified_name: &str,
        namespace: Namespace,
        namespace_uri: Option<Cow<'static, str>>,
        attributes: Vec<(String, String)>,
    ) -> Self {
        let (has_prefix, local_lower) = if let Some((_, l)) = qualified_name.split_once(':') {
            (true, l.to_ascii_lowercase())
        } else {
            (false, qualified_name.to_ascii_lowercase())
        };
        let mut elem = Self(Arc::new(ElementFields {
            tag_name: local_lower,
            qualified_name: qualified_name.to_owned(),
            attribute_generation: 0,
            namespace,
            namespace_uri,
            attributes,
            attr_ns: Vec::new(),
            id: None,
            classes: Vec::new(),
            input_value: String::new(),
            dirty_value: false,
            user_edited: false,
            bad_input: false,
            input_segment: 0,
            input_buffer: String::new(),
            segment_fields: [u32::MAX; 8],
            custom_validity: String::new(),
            selection: None,
            selection_backward: false,
            selection_initialized: false,
            checked: false,
            default_checked: false,
            dirty_checked: false,
            indeterminate: false,
            disabled: false,
            selected: false,
            default_selected: false,
            has_prefix,
            cssom_style: None,
            raw_text_unterminated: false,
        }));
        elem.sync_fast_fields(true, false);
        elem
    }

    pub fn prefix(&self) -> Option<&str> {
        if self.has_prefix {
            self.qualified_name.split_once(':').map(|(p, _)| p)
        } else {
            None
        }
    }

    pub fn local_name(&self) -> &str {
        if self.has_prefix {
            self.qualified_name
                .split_once(':')
                .map(|(_, l)| l)
                .unwrap_or(&self.qualified_name)
        } else {
            &self.qualified_name
        }
    }

    pub fn get_attr(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    #[inline]
    pub fn attr_namespace(&self, index: usize) -> Option<&str> {
        self.attr_ns.get(index).and_then(|ns| ns.as_deref())
    }

    #[inline]
    pub fn attr_prefix(&self, index: usize) -> Option<&str> {
        if self.attr_namespace(index).is_some() {
            self.attributes
                .get(index)?
                .0
                .split_once(':')
                .map(|(p, _)| p)
        } else {
            None
        }
    }

    #[inline]
    pub fn attr_local_name(&self, index: usize) -> Option<&str> {
        let qname = self.attributes.get(index)?.0.as_str();
        if self.attr_namespace(index).is_some() {
            Some(qname.split_once(':').map_or(qname, |(_, l)| l))
        } else {
            Some(qname)
        }
    }

    pub fn find_attr_no_ns(&self, qname: &str) -> Option<usize> {
        self.attributes
            .iter()
            .enumerate()
            .find(|(i, (k, _))| self.attr_namespace(*i).is_none() && k == qname)
            .map(|(i, _)| i)
    }

    pub fn find_attr_by_qname(&self, qname: &str, ascii_ci: bool) -> Option<usize> {
        self.attributes
            .iter()
            .enumerate()
            .find(|(_, (k, _))| {
                if ascii_ci {
                    k.eq_ignore_ascii_case(qname)
                } else {
                    k == qname
                }
            })
            .map(|(i, _)| i)
    }

    pub fn find_attr_ns(&self, ns: Option<&str>, local_name: &str) -> Option<usize> {
        self.attributes
            .iter()
            .enumerate()
            .find(|(i, _)| {
                self.attr_namespace(*i) == ns && self.attr_local_name(*i) == Some(local_name)
            })
            .map(|(i, _)| i)
    }

    pub fn has_class(&self, class_name: &str) -> bool {
        self.classes.iter().any(|c| c == class_name)
    }

    pub fn sync_fast_fields(&mut self, update_form_defaults: bool, type_changed: bool) {
        let previous_selection = (update_form_defaults
            && matches!(self.tag_name.as_str(), "input" | "button")
            && !self.dirty_value
            && self.selection.is_some())
        .then(|| {
            let (start, end) = self.selection_utf16();
            let (anchor, caret) = self.selection_ends();
            let backward = anchor > caret || (anchor == caret && self.selection_backward);
            (start, end, backward)
        });
        let fields = Arc::make_mut(&mut self.0);
        let attr = |name: &str| {
            fields
                .attributes
                .iter()
                .enumerate()
                .find(|(i, (key, _))| {
                    fields.attr_ns.get(*i).and_then(|ns| ns.as_deref()).is_none() && key == name
                })
                .map(|(_, (_, value))| value.as_str())
        };
        fields.id = attr("id").filter(|s| !s.is_empty()).map(str::to_owned);
        fields.classes = attr("class")
            .map(|c| {
                if !c.is_empty() && !c.bytes().any(|b| b.is_ascii_whitespace()) {
                    return vec![c.to_owned()];
                }
                let mut seen = std::collections::HashSet::new();
                c.split(|ch| matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0C'))
                    .filter(|s| !s.is_empty() && seen.insert(*s))
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();

        fields.disabled = attr("disabled").is_some();
        fields.default_checked = attr("checked").is_some();
        fields.default_selected = attr("selected").is_some();
        let mut value_replaced = false;
        if update_form_defaults {
            if matches!(fields.tag_name.as_str(), "input" | "button")
                && !fields.dirty_value
                && let Some(val) = attr("value")
            {
                fields.input_value = val.to_owned();
                if let Some((start, end, backward)) = previous_selection {
                    let end_byte = utf16_offset_to_byte(&fields.input_value, end);
                    let start_byte =
                        utf16_offset_to_byte(&fields.input_value, start).min(end_byte);
                    fields.selection = Some(if backward {
                        (end_byte, start_byte)
                    } else {
                        (start_byte, end_byte)
                    });
                    fields.selection_backward = backward;
                }
                value_replaced = true;
            }
            if !fields.dirty_checked {
                fields.checked = fields.default_checked;
            }
            fields.selected = fields.default_selected;
        }
        self.sanitize_range_value();
        // Sanitize only when the live value was replaced from the default or
        // the input type changed. Synchronizing `value`/`defaultValue` on a
        // dirty control must keep the user's unfinished edit buffer and
        // `badInput` intact (Chrome 159).
        if type_changed || (update_form_defaults && value_replaced) {
            self.sanitize_typed_value();
        }
    }

    fn for_clone(&self) -> Self {
        let mut copy = self.clone();
        // Preserve the form's value/checked state but not editing history,
        // custom validity or the source document's mutation counter.
        if matches!(copy.input_kind(), crate::InputKind::Number) {
            // Chrome 159 cloneNode copies the exposed value of a number input,
            // not an unfinished/unsanitized editing buffer such as `1e` or `5.`.
            let exposed = copy.number_idl_value();
            Arc::make_mut(&mut copy.0).input_value = exposed;
        }
        if self.attribute_generation != 0 || self.user_edited
            || self.selection.is_some() || self.selection_backward
            || self.selection_initialized || !self.custom_validity.is_empty()
            || self.bad_input || self.input_segment != 0 || !self.input_buffer.is_empty()
            || self.segment_fields != [u32::MAX; 8]
        {
            let fields = Arc::make_mut(&mut copy.0);
            fields.attribute_generation = 0;
            fields.user_edited = false;
            fields.selection = None;
            fields.selection_backward = false;
            fields.selection_initialized = false;
            fields.custom_validity.clear();
            fields.bad_input = false;
            fields.input_segment = 0;
            fields.input_buffer.clear();
            fields.segment_fields = [u32::MAX; 8];
        }
        if self.tag_name == "output" {
            // Chrome 159: an `<output>` default-value override is not part of
            // cloning state (no cloning steps). A deep clone derives its
            // defaultValue from its cloned text; a shallow clone has no text.
            let fields = Arc::make_mut(&mut copy.0);
            fields.input_value.clear();
            fields.dirty_value = false;
        }
        copy
    }
}

/// Maps a UTF-16 code-unit offset into a UTF-8 byte offset at a character
/// boundary, clamping beyond the end to the string length.
fn utf16_offset_to_byte(value: &str, offset: usize) -> usize {
    let mut units = 0;
    for (i, c) in value.char_indices() {
        units += c.len_utf16();
        if units > offset {
            return i;
        }
    }
    value.len()
}

/// Bounded per-document cache of *initial* parser state. A collision can
/// only cause a miss. Holding a pristine reference means user input, ID
/// changes and any future mutable field always detach before a write.
#[derive(Debug, Default)]
struct ParsedElements {
    hash: RandomState,
    slots: Vec<Option<ElementData>>,
}

impl Clone for ParsedElements {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl ParsedElements {
    const SLOTS: usize = 1024;

    fn element(&mut self, tag: &str, ns: Namespace, attrs: Vec<(String, String)>) -> ElementData {
        if tag.len() > 64 || attrs.capacity() > 8
            || attrs.iter().any(|(key, _)| key.eq_ignore_ascii_case("id"))
            || attrs.iter().map(|(k, v)| k.capacity() + v.capacity()).sum::<usize>() > 512
        {
            return ElementData::new(tag, ns, attrs);
        }
        if self.slots.is_empty() {
            self.slots.resize_with(Self::SLOTS, || None);
        }
        let canon = if ns == Namespace::Svg {
            canonical_svg_tag(tag)
        } else {
            std::borrow::Cow::Borrowed(tag)
        };
        let index = self.hash.hash_one((canon.as_ref(), attrs.as_slice())) as usize % Self::SLOTS;
        let slot = &mut self.slots[index];
        if let Some(el) = slot
            && el.namespace == ns
            && el.qualified_name == canon.as_ref()
            && el.attributes == attrs
        {
            return el.clone();
        }
        let el = ElementData::new(&canon, ns, attrs);
        *slot = Some(el.clone());
        el
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DoctypeData {
    pub name: String,
    pub public_id: String,
    pub system_id: String,
    /// HTML tokenizer state, not part of the exposed DocumentType fields.
    pub force_quirks: bool,
}

#[derive(Debug, Clone)]
pub enum NodeKind {
    Document,
    DocumentFragment,
    Doctype(Box<DoctypeData>),
    Element(ElementData),
    Text(String),
    Comment(String),
}

impl DoctypeData {
    /// Parse the text between `<!DOCTYPE` and the first `>` or EOF. Keep
    /// partially read identifiers even when the declaration forces quirks.
    pub fn from_html(raw: &str, terminated: bool) -> Self {
        fn identifier<'a>(input: &'a str, value: &mut String) -> Option<&'a str> {
            let quote @ ('\'' | '"') = input.chars().next()? else {
                return None;
            };
            let body = &input[1..];
            let (id, rest) = match body.split_once(quote) {
                Some((id, rest)) => (id, Some(rest.trim_ascii_start())),
                None => (body, None),
            };
            *value = id.replace('\0', "\u{fffd}");
            if value.contains('\r') {
                *value = value.replace("\r\n", "\n").replace('\r', "\n");
            }
            rest
        }

        let raw = raw.trim_ascii_start();
        let (name, rest) = raw
            .split_once(|c: char| c.is_ascii_whitespace())
            .unwrap_or((raw, ""));
        let rest = rest.trim_ascii_start();
        let mut dt = Self {
            name: name.replace('\0', "\u{fffd}").to_ascii_lowercase(),
            force_quirks: true,
            ..Self::default()
        };
        if rest.is_empty() {
            dt.force_quirks = !terminated || name.is_empty();
            return dt;
        }
        let Some(keyword) = rest.get(..6) else { return dt };
        let mut next = rest[6..].trim_ascii_start();
        if keyword.eq_ignore_ascii_case("public") {
            let Some(tail) = identifier(next, &mut dt.public_id) else { return dt };
            if tail.is_empty() {
                dt.force_quirks = !terminated;
                return dt;
            }
            // A second quoted identifier follows directly, not via SYSTEM.
            next = tail;
        } else if !keyword.eq_ignore_ascii_case("system") {
            return dt;
        }
        if let Some(tail) = identifier(next, &mut dt.system_id) {
            // Junk after a complete system identifier switches to the bogus
            // DOCTYPE state, where EOF does not itself force quirks.
            dt.force_quirks = tail.is_empty() && !terminated;
        }
        dt
    }
}

pub fn parse_doctype_raw(raw: &str) -> (String, String, String) {
    let dt = DoctypeData::from_html(raw, true);
    (dt.name, dt.public_id, dt.system_id)
}

#[derive(Debug, Clone)]
pub struct Node {
    pub id: NodeId,
    pub kind: NodeKind,
    pub owner_doc: NodeId,
    pub parent: Option<NodeId>,
    pub first_child: Option<NodeId>,
    pub last_child: Option<NodeId>,
    pub prev_sibling: Option<NodeId>,
    pub next_sibling: Option<NodeId>,
    /// Value of `Document::mutation_counter` when this node or any of its
    /// descendants was last mutated. Incremental layout compares it against
    /// the stamp recorded on the laid-out box to skip unchanged subtrees.
    pub subtree_mutation: u64,
    /// Sticky bottom-up mirror of "contains an `<img>` in the shadow-including
    /// subtree". Set when an `<img>` is allocated or linked below a node and
    /// never cleared on detach, so `true` may be stale but `false` is exact:
    /// `note_attached_images` uses it as an O(1) DFS reject.
    pub img_subtree: bool,
}

/// Read-only snapshot used by layout and hit-testing. Clones share the
/// immutable video pixels. The clock and decoder stay out of the DOM.
#[derive(Debug, Clone, Default)]
pub struct MediaSurface {
    pub width:u32,
    pub height:u32,
    pub rgba:Option<std::sync::Arc<[u8]>>,
    pub gpu_overlay:bool,
    pub duration:f64,
    pub time:f64,
    pub buffered:f64,
    pub playing:bool,
    pub muted:bool,
    pub failed:bool,
    pub tainted:bool,
}

/// Keep CORS modes separate even for identical URLs. The decoded image
/// map is also used by CSS backgrounds, which normally have no CORS mode.
#[derive(Debug,Clone)]
pub struct SelectedImage {
    pub source:String,
    pub density:f32,
    mode:Option<bool>,
    cors_key:Option<String>,
}
impl SelectedImage {
    pub fn new(url:&str,density:f32,mode:Option<bool>)->Self{
        let cors_key=mode.map(|credentials|Self::encoded_key(url,credentials));
        Self{source:url.into(),density,mode,cors_key}
    }
    pub fn matches(&self,url:&str,mode:Option<bool>)->bool{self.source==url && self.mode==mode}
    fn encoded_key(url:&str,credentials:bool)->String{
        format!("\0cors:{}:{}",u8::from(credentials),url)
    }
    pub fn with_source(&self, url: &str) -> Self {
        Self::new(url, self.density, self.mode)
    }
    pub fn key(&self)->&str{self.cors_key.as_deref().unwrap_or(&self.source)}
    pub fn absolute_key(&self,absolute:String)->String{
        if let Some(credentials)=self.mode {Self::encoded_key(&absolute,credentials)}else{absolute}
    }
}

/// Persistent per-document element-id index entry: the first element in tree
/// order carrying the id and the total number of connected elements with it.
#[derive(Debug, Clone, Copy)]
struct IdEntry {
    first: NodeId,
    count: u32,
}

/// Caps for the persistent id index; oversized documents disable it and
/// `get_element_by_id` falls back to the ordinary subtree walk.
const MAX_ID_INDEX_ENTRIES: usize = 16_384;
const MAX_ID_INDEX_BYTES: usize = 256 * 1024;

/// Registered custom property (`CSS.registerProperty` or a valid `@property` rule).
/// The CSS engine reads this table during cascade and computed-value validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredProperty {
    pub name: String,
    pub syntax: String,
    pub inherits: bool,
    pub initial_value: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Document {
    pub nodes: NodeArena,
    /// Tombstoned slots ready for reuse. A slot's generation is bumped when it
    /// is allocated again so stale `NodeId`s never resolve to the new node.
    free_slots: Vec<usize>,
    parsed_elements: ParsedElements,
    pub(crate) components:crate::component::Components,
    pub canvas_surfaces: HashMap<NodeId, CanvasSurface>,
    pub canvas_generation: u64,
    pub canvas_versions: HashMap<NodeId, u64>,
    pub fullscreen: Vec<NodeId>,
    pub modal_dialogs: Vec<NodeId>,
    pub canvas_resets: std::collections::HashSet<NodeId>,
    pub canvas_tainted: std::collections::HashSet<NodeId>,
    pub media_elements: Vec<NodeId>,
    pub media_surfaces: HashMap<NodeId, MediaSurface>,
    /// Current selected resource and its density, independent of the src attribute.
    pub image_sources: HashMap<NodeId, SelectedImage>,
    /// Unique per live `Document` arena; see [`ArenaEpoch`].
    pub epoch: ArenaEpoch,
    pub dirty_generation: u64,
    /// Generation counter incremented only on mutations that can affect a
    /// rendered document tree (excludes detached `alloc_node` and mutations on
    /// disconnected subtrees/fragments). Used by scroll-blit retention and
    /// event-attribute caches so scratch `createElement()` calls during scroll
    /// do not invalidate the retained framebuffer.
    pub visual_generation: u64,
    /// Per-tree-root mutation counters (excludes detached `alloc_node` calls and
    /// unrelated documents sharing this arena; used by DOM XPath iterators).
    tree_mutations: HashMap<NodeId, u64>,
    /// Bumped on any mutation that can change layout independently of computed
    /// styles (text/tree/other attributes). Pure class/style attribute updates
    /// only bump the visual/dirty generations; their layout impact is observed
    /// by diffing computed styles.
    pub layout_generation: u64,
    /// Bumped whenever a media surface appears, changes its intrinsic
    /// geometry, or disappears: none of that touches DOM mutation stamps,
    /// so incremental layout fingerprints this counter separately.
    pub media_generation: u64,
    /// Monotonic counter bumped by every [`Document::mark_node_mutated`]. Its
    /// value is written into the `subtree_mutation` stamps of the mutated node
    /// and all its ancestors, giving incremental layout an O(1) "did anything
    /// in this subtree change" test per node.
    mutation_counter: u64,
    /// Last change to tree order or an ID. Styling and unrelated attributes
    /// need not invalidate the script engine's document ID index.
    pub id_generation: u64,
    /// Persistent index of connected element ids: value -> the first element
    /// in tree order plus how many elements carry that id. `None` once the
    /// document outgrows the caps below; lookups then fall back to a walk.
    id_index: Option<HashMap<String, IdEntry>>,
    id_index_bytes: usize,
    /// Keys whose indexed first element left the tree during a bulk removal
    /// (`clear_children`); retargeted by one document walk when it ends.
    id_index_retarget_pending: Vec<String>,
    /// Nesting depth of the bulk-removal section. While it is positive the
    /// table holds stale winners and lookups use the walk fallback.
    id_index_bulk_depth: usize,
    pub mutations: crate::mutation::Observers,
    pub doc_meta: HashMap<NodeId, DocNodeMeta>,
    pub cdata_nodes: std::collections::HashSet<NodeId>,
    pub pi_targets: HashMap<NodeId, String>,
    /// One-based line and UTF-16 column immediately after a script start tag.
    pub script_positions: HashMap<NodeId, (u32, u32)>,
    /// Whether the last root document parse opened the body (false when the
    /// parser only synthesized it at EOF). Used by streaming document.write.
    pub parsed_body_opened: bool,
    /// Whether the last root document parse opened `html` (false when only
    /// doctype, comments, instructions or whitespace preceded the EOF and the
    /// parser synthesized the skeleton). Used by streaming document.write.
    pub parsed_html_opened: bool,
    /// True while `import_mirror_subtree` copies children one by one: copied
    /// textarea values and selections must not be clamped against intermediate
    /// child prefixes.
    suspend_textarea_sync: bool,
    /// `<img>` elements whose source selection may have changed (connected,
    /// src/picture-related attributes updated, picture source list changed)
    /// since the host last drained this queue. Entries are full `NodeId`s, so
    /// a reused slot arrives with its new generation and is never confused
    /// with the node that previously owned the slot.
    pending_images: Vec<NodeId>,
    /// Membership mirror of `pending_images` so a node updated several times
    /// in one tick is queued once and cannot consume the cap with duplicates.
    pending_images_seen: HashSet<NodeId>,
    /// Set when `pending_images` reached its cap; the host then does one
    /// whole-arena pass to pick up images the bounded queue could not hold.
    pending_images_overflow: bool,
    /// Custom properties registered through `CSS.registerProperty`, scoped by
    /// owning document root (`NodeId::ROOT` for top-level, iframe doc id for `srcdoc`).
    /// `@property` rules stay on their parsed stylesheets; the cascade merges both.
    pub css_property_registry: HashMap<NodeId, HashMap<String, RegisteredProperty>>,
}

/// Cap for `Document::pending_images`; keeps detached-probe churn bounded.
const PENDING_IMAGE_CAP: usize = 4096;

#[inline]
fn attr_named_any(name: &str, names: &[&str]) -> bool {
    names.iter().any(|candidate| name.eq_ignore_ascii_case(candidate))
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

impl Document {
    pub fn new() -> Self {
        let root = Node {
            id: NodeId::ROOT,
            kind: NodeKind::Document,
            owner_doc: NodeId::ROOT,
            parent: None,
            first_child: None,
            last_child: None,
            prev_sibling: None,
            next_sibling: None,
            subtree_mutation: 0,
            img_subtree: false,
        };
        Self {
            nodes: NodeArena::new(root),
            free_slots: Vec::new(),
            parsed_elements: ParsedElements::default(),
            components:Default::default(),
            canvas_surfaces: HashMap::new(),
            canvas_generation: 0,
            canvas_versions: HashMap::new(),
            fullscreen: Vec::new(),
            modal_dialogs: Vec::new(),
            canvas_resets: Default::default(),
            canvas_tainted: Default::default(),
            media_elements: Vec::new(),
            media_surfaces: HashMap::new(),
            image_sources: HashMap::new(),
            epoch: ArenaEpoch(NEXT_DOCUMENT_EPOCH.fetch_add(1, Ordering::Relaxed)),
            dirty_generation: 1,
            visual_generation: 1,
            tree_mutations: HashMap::new(),
            layout_generation: 1,
            mutation_counter: 0,
            media_generation: 0,
            id_generation: 1,
            id_index: Some(HashMap::new()),
            id_index_bytes: 0,
            id_index_retarget_pending: Vec::new(),
            id_index_bulk_depth: 0,
            mutations: Default::default(),
            doc_meta: HashMap::new(),
            cdata_nodes: Default::default(),
            pi_targets: HashMap::new(),
            script_positions: HashMap::new(),
            parsed_body_opened: false,
            parsed_html_opened: false,
            suspend_textarea_sync: false,
            pending_images: Vec::new(),
            pending_images_seen: HashSet::new(),
            pending_images_overflow: false,
            css_property_registry: HashMap::new(),
        }
    }

    #[inline]
    /// Assigns a fresh arena identity.
    pub fn reepoch(&mut self) {
        self.epoch = ArenaEpoch(NEXT_DOCUMENT_EPOCH.fetch_add(1, Ordering::Relaxed));
    }

    #[inline]
    pub fn contains(&self, id: NodeId) -> bool {
        self.nodes.get(id.0).is_some()
    }

    #[inline]
    pub fn is_alive(&self, id: NodeId) -> bool {
        self.contains(id)
    }

    #[inline]
    pub fn free_slot_count(&self) -> usize {
        self.free_slots.len()
    }

    pub fn root(&self) -> NodeId {
        NodeId::ROOT
    }

    pub fn set_doc_meta(
        &mut self,
        doc_id: NodeId,
        content_type: impl Into<String>,
        url: impl Into<String>,
        is_html: bool,
        wrapper_kind: DocWrapperKind,
    ) {
        self.doc_meta.insert(
            doc_id,
            DocNodeMeta {
                content_type: content_type.into(),
                url: url.into(),
                is_html,
                wrapper_kind,
                fixed_no_quirks: false,
                compat_override: None,
                write_stream_open: false,
            },
        );
    }

    /// Marks or unmarks an `about:srcdoc` document root. Its mode is fixed to
    /// no-quirks regardless of its DOM or `document.open()` state.
    pub fn set_fixed_no_quirks(&mut self, doc_id: NodeId, fixed: bool) {
        if let Some(meta) = self.doc_meta.get_mut(&doc_id) {
            meta.fixed_no_quirks = fixed;
        } else if fixed {
            self.doc_meta.insert(
                doc_id,
                DocNodeMeta {
                    content_type: "text/html".into(),
                    url: "about:blank".into(),
                    is_html: true,
                    wrapper_kind: DocWrapperKind::HtmlDocument,
                    fixed_no_quirks: true,
                    compat_override: None,
                    write_stream_open: false,
                },
            );
        }
    }

    /// Returns true when the document root is an `about:srcdoc` document whose
    /// compatibility mode is fixed to no-quirks.
    pub fn is_fixed_no_quirks(&self, doc_id: NodeId) -> bool {
        self.doc_meta
            .get(&doc_id)
            .is_some_and(|meta| meta.fixed_no_quirks)
    }

    /// Opens or closes the implicit `document.write()` stream of a document
    /// root. Only a root that already carries document metadata is updated.
    pub fn set_write_stream_open(&mut self, doc_id: NodeId, open: bool) {
        if let Some(meta) = self.doc_meta.get_mut(&doc_id) {
            meta.write_stream_open = open;
        }
    }

    /// Returns true while a `document.write()` stream opened without
    /// `document.open()` has not been closed yet.
    pub fn is_write_stream_open(&self, doc_id: NodeId) -> bool {
        self.doc_meta
            .get(&doc_id)
            .is_some_and(|meta| meta.write_stream_open)
    }

    /// Sets or clears an explicit compatibility-mode override for a document
    /// root (`document.open()` no-quirks state and mirrored source modes).
    pub fn set_compat_override(&mut self, doc_id: NodeId, mode: Option<CompatMode>) {
        if let Some(meta) = self.doc_meta.get_mut(&doc_id) {
            meta.compat_override = mode;
        } else if mode.is_some() {
            self.doc_meta.insert(
                doc_id,
                DocNodeMeta {
                    content_type: "text/html".into(),
                    url: "about:blank".into(),
                    is_html: true,
                    wrapper_kind: DocWrapperKind::HtmlDocument,
                    fixed_no_quirks: false,
                    compat_override: mode,
                    write_stream_open: false,
                },
            );
        }
    }

    /// Returns the explicit compatibility-mode override for a document root.
    pub fn compat_override(&self, doc_id: NodeId) -> Option<CompatMode> {
        self.doc_meta.get(&doc_id).and_then(|meta| meta.compat_override)
    }

    /// Computes HTML compatibility mode for a document root according to the
    /// `about:srcdoc` fixed mode, explicit mode override and WHATWG DOCTYPE
    /// quirks rules. Never inherits from an embedding document.
    pub fn compat_mode(&self, doc_root: NodeId, content_type: &str) -> CompatMode {
        if content_type.to_ascii_lowercase().contains("xml") {
            return CompatMode::Standards;
        }
        if self.is_fixed_no_quirks(doc_root) {
            return CompatMode::Standards;
        }
        if let Some(mode) = self.compat_override(doc_root) {
            return mode;
        }
        let children = self.children(doc_root);
        // Standalone SVG documents render in standards mode even without a DOCTYPE.
        if children.iter().any(|&c| {
            self.as_element(c)
                .is_some_and(|el| el.namespace == Namespace::Svg)
        }) {
            return CompatMode::Standards;
        }
        let Some(doctype) = children.iter().find_map(|&c| {
            if let NodeKind::Doctype(dt) = &self.nodes[c.0].kind {
                Some(dt)
            } else {
                None
            }
        }) else {
            return CompatMode::Quirks;
        };
        if doctype.force_quirks || !doctype.name.eq_ignore_ascii_case("html") {
            return CompatMode::Quirks;
        }
        let public = doctype.public_id.to_ascii_lowercase();
        let system = doctype.system_id.to_ascii_lowercase();
        if public == "-//w3o//dtd w3 html strict 3.0//en//"
            || public == "-/w3c/dtd html 4.0 transitional/en"
            || public == "html"
        {
            return CompatMode::Quirks;
        }
        const QUIRKS_PUBLIC_PREFIXES: &[&str] = &[
            "+//silmaril//dtd html pro v0r11 19970101//",
            "-//as//dtd html 3.0 aswedit + extensions//",
            "-//advasoft ltd//dtd html 3.0 aswedit + extensions//",
            "-//ietf//dtd html 2.0 level 1//",
            "-//ietf//dtd html 2.0 level 2//",
            "-//ietf//dtd html 2.0 strict level 1//",
            "-//ietf//dtd html 2.0 strict level 2//",
            "-//ietf//dtd html 2.0 strict//",
            "-//ietf//dtd html 2.0//",
            "-//ietf//dtd html 2.1e//",
            "-//ietf//dtd html 3.0//",
            "-//ietf//dtd html 3.2 final//",
            "-//ietf//dtd html 3.2//",
            "-//ietf//dtd html 3//",
            "-//ietf//dtd html level 0//",
            "-//ietf//dtd html level 1//",
            "-//ietf//dtd html level 2//",
            "-//ietf//dtd html level 3//",
            "-//ietf//dtd html strict level 0//",
            "-//ietf//dtd html strict level 1//",
            "-//ietf//dtd html strict level 2//",
            "-//ietf//dtd html strict level 3//",
            "-//ietf//dtd html strict//",
            "-//ietf//dtd html//",
            "-//metrius//dtd metrius presentational//",
            "-//microsoft//dtd internet explorer 2.0 html strict//",
            "-//microsoft//dtd internet explorer 2.0 html//",
            "-//microsoft//dtd internet explorer 2.0 tables//",
            "-//microsoft//dtd internet explorer 3.0 html strict//",
            "-//microsoft//dtd internet explorer 3.0 html//",
            "-//microsoft//dtd internet explorer 3.0 tables//",
            "-//netscape comm. corp.//dtd html//",
            "-//netscape comm. corp.//dtd strict html//",
            "-//o'reilly and associates//dtd html 2.0//",
            "-//o'reilly and associates//dtd html extended 1.0//",
            "-//o'reilly and associates//dtd html extended relaxed 1.0//",
            "-//softquad software//dtd hotmetal pro 6.0::19990601::extensions to html 4.0//",
            "-//softquad//dtd hotmetal pro 4.0::19971010::extensions to html 4.0//",
            "-//spyglass//dtd html 2.0 extended//",
            "-//sq//dtd html 2.0 hotmetal + extensions//",
            "-//sun microsystems corp.//dtd hotjava html//",
            "-//sun microsystems corp.//dtd hotjava strict html//",
            "-//w3c//dtd html 3 1995-03-24//",
            "-//w3c//dtd html 3.2 draft//",
            "-//w3c//dtd html 3.2 final//",
            "-//w3c//dtd html 3.2//",
            "-//w3c//dtd html 3.2s draft//",
            "-//w3c//dtd html 4.0 frameset//",
            "-//w3c//dtd html 4.0 transitional//",
            "-//w3c//dtd html experimental 19960712//",
            "-//w3c//dtd html experimental 970421//",
            "-//w3c//dtd w3 html//",
            "-//w3o//dtd w3 html 3.0//",
            "-//webtechs//dtd mozilla html 2.0//",
            "-//webtechs//dtd mozilla html//",
        ];
        if QUIRKS_PUBLIC_PREFIXES
            .iter()
            .any(|prefix| public.starts_with(*prefix))
        {
            return CompatMode::Quirks;
        }
        let system_empty = system.is_empty();
        if system_empty
            && (public.starts_with("-//w3c//dtd html 4.01 frameset//")
                || public.starts_with("-//w3c//dtd html 4.01 transitional//"))
        {
            return CompatMode::Quirks;
        }
        if !system_empty
            && system == "http://www.ibm.com/data/dtd/v11/ibmxhtml1-transitional.dtd"
        {
            return CompatMode::Quirks;
        }
        if public.starts_with("-//w3c//dtd xhtml 1.0 frameset//")
            || public.starts_with("-//w3c//dtd xhtml 1.0 transitional//")
        {
            return CompatMode::LimitedQuirks;
        }
        if !system_empty
            && (public.starts_with("-//w3c//dtd html 4.01 frameset//")
                || public.starts_with("-//w3c//dtd html 4.01 transitional//"))
        {
            return CompatMode::LimitedQuirks;
        }
        CompatMode::Standards
    }

    #[inline]
    pub fn is_html_doc(&self, doc_id: NodeId) -> bool {
        self.doc_meta.get(&doc_id).map_or(true, |m| m.is_html)
    }

    #[inline]
    pub fn doc_content_type(&self, doc_id: NodeId) -> &str {
        self.doc_meta
            .get(&doc_id)
            .map_or("text/html", |m| m.content_type.as_str())
    }

    #[inline]
    pub fn doc_url(&self, doc_id: NodeId) -> Option<&str> {
        self.doc_meta.get(&doc_id).map(|m| m.url.as_str())
    }

    #[inline]
    pub fn doc_wrapper_kind(&self, doc_id: NodeId) -> DocWrapperKind {
        self.doc_meta
            .get(&doc_id)
            .map_or(DocWrapperKind::HtmlDocument, |m| m.wrapper_kind)
    }

    pub fn create_cdata_section(&mut self, data: &str) -> NodeId {
        let id = self.alloc_node(NodeKind::Text(data.to_owned()));
        self.cdata_nodes.insert(id);
        id
    }

    #[inline]
    pub fn is_cdata(&self, id: NodeId) -> bool {
        self.cdata_nodes.contains(&id)
    }

    pub fn set_cdata(&mut self, id: NodeId, cdata: bool) {
        if cdata {
            self.cdata_nodes.insert(id);
        } else {
            self.cdata_nodes.remove(&id);
        }
    }

    pub fn create_processing_instruction(&mut self, target: &str, data: &str) -> NodeId {
        let id = self.alloc_node(NodeKind::Comment(data.to_owned()));
        self.pi_targets.insert(id, target.to_owned());
        id
    }

    #[inline]
    pub fn pi_target(&self, id: NodeId) -> Option<&str> {
        self.pi_targets.get(&id).map(String::as_str)
    }

    pub fn set_pi_target(&mut self, id: NodeId, target: Option<String>) {
        match target {
            Some(t) => {
                self.pi_targets.insert(id, t);
            }
            None => {
                self.pi_targets.remove(&id);
            }
        }
    }

    /// WHATWG DOM §4.2.5 `child text content` (concatenation of direct `Text`/`CDATASection` children).
    pub fn child_text_content(&self, node: NodeId) -> String {
        let mut out = String::new();
        for cid in self.child_ids(node) {
            if let NodeKind::Text(t) = &self.nodes[cid.0].kind {
                out.push_str(t);
            }
        }
        out
    }

    pub fn mark_dirty(&mut self) {
        self.dirty_generation = self.dirty_generation.wrapping_add(1);
        self.visual_generation = self.visual_generation.wrapping_add(1);
        self.layout_generation = self.layout_generation.wrapping_add(1);
    }

    /// Marks the arena dirty without invalidating rendered document visual state
    /// (used for detached node allocation and mutations on disconnected subtrees).
    fn mark_arena_dirty_only(&mut self) {
        self.dirty_generation = self.dirty_generation.wrapping_add(1);
    }

    pub fn mark_tree_mutated(&mut self, node: NodeId) {
        self.layout_generation = self.layout_generation.wrapping_add(1);
        let visual = self.mark_node_mutated(node);
        self.dirty_generation = self.dirty_generation.wrapping_add(1);
        if visual {
            self.visual_generation = self.visual_generation.wrapping_add(1);
        }
    }

    /// Marks a `class`/`style` attribute update: affects rendering through the
    /// cascade only, so layout geometry is diffed from computed styles.
    pub fn mark_style_mutated(&mut self, node: NodeId) {
        let visual = self.mark_node_mutated(node);
        self.dirty_generation = self.dirty_generation.wrapping_add(1);
        if visual {
            self.visual_generation = self.visual_generation.wrapping_add(1);
        }
    }

    pub fn bump_canvas_version(&mut self, node: NodeId) {
        self.canvas_generation = self.canvas_generation.wrapping_add(1).max(1);
        self.canvas_versions.insert(node, self.canvas_generation);
    }

    fn mark_tree_dirty_for(&mut self, node: NodeId) {
        self.layout_generation = self.layout_generation.wrapping_add(1);
        let visual = self.mark_node_mutated(node);
        self.dirty_generation = self.dirty_generation.wrapping_add(1);
        if visual {
            self.visual_generation = self.visual_generation.wrapping_add(1);
        }
        self.id_generation = self.dirty_generation;
    }

    /// Walks `parent` pointers to the root of `node`'s tree (`Document`,
    /// `DocumentFragment`, or detached root element).
    pub fn tree_root_id(&self, mut node: NodeId) -> NodeId {
        while let Some(parent) = self.nodes.get(node.0).and_then(|n| n.parent) {
            node = parent;
        }
        node
    }

    pub(crate) fn mark_node_mutated(&mut self, node: NodeId) -> bool {
        self.mutation_counter = self.mutation_counter.wrapping_add(1);
        let stamp = self.mutation_counter;
        let mut cur = node;
        let mut touches_doc = false;
        loop {
            let root = self.tree_root_id(cur);
            if matches!(self.nodes.get(root.0).map(|n| &n.kind), Some(NodeKind::Document)) {
                touches_doc = true;
            }
            let entry = self.tree_mutations.entry(root).or_insert(0);
            *entry = entry.wrapping_add(1);
            if let Some(host) = self.shadow(root).map(|s| s.host) {
                cur = host;
            } else {
                break;
            }
        }
        // Stamp the mutated node and every ancestor so incremental layout can
        // test "did anything in this subtree change" in O(1) per node. The
        // flat parent chain stops at a shadow-root fragment; continue through
        // the shadow host so light-tree wrappers above the host see the
        // mutation too (mirrors the tree-mutation counter walk above).
        let mut cur = Some(node);
        let mut steps = 0usize;
        let limit = self.nodes.len().saturating_add(8);
        loop {
            let mut chain_root = cur;
            while let Some(id) = cur {
                if let Some(n) = self.nodes.get_mut(id.0) {
                    n.subtree_mutation = stamp;
                } else {
                    break;
                }
                steps += 1;
                if steps > limit {
                    // A malformed parent cycle: still stamp the tree root so
                    // callers cannot observe a stale document counter.
                    let root = self.tree_root_id(node);
                    if let Some(n) = self.nodes.get_mut(root.0) {
                        n.subtree_mutation = stamp;
                    }
                    return touches_doc;
                }
                cur = self.nodes[id.0].parent;
                if cur.is_some() {
                    chain_root = cur;
                }
            }
            match chain_root.and_then(|root| self.shadow(root).map(|s| s.host)) {
                Some(host) => cur = Some(host),
                None => break,
            }
        }
        touches_doc
    }

    /// Per-tree mutation generation for `node`'s root tree (unaffected by
    /// arena-wide detached node allocations or mutations in other documents).
    pub fn tree_mutation_generation(&self, node: NodeId) -> u64 {
        let root = self.tree_root_id(node);
        self.tree_mutations.get(&root).copied().unwrap_or(0)
    }

    /// Stamp written when `node` or one of its descendants was last mutated.
    /// A laid-out subtree is reusable only while its recorded stamp matches.
    pub fn subtree_mutation(&self, node: NodeId) -> u64 {
        self.nodes.get(node.0).map_or(0, |n| n.subtree_mutation)
    }

    pub fn show_modal_dialog(&mut self, id: NodeId) {
        if self.as_element(id).is_some_and(|e| e.tag_name == "dialog") {
            self.set_attribute(id, "open", "");
            self.modal_dialogs.retain(|&n| n != id);
            self.modal_dialogs.push(id);
            self.mark_tree_mutated(id);
            self.mark_dirty();
        }
    }

    pub fn close_modal_dialog(&mut self, id: NodeId) {
        let before = self.modal_dialogs.len();
        self.modal_dialogs.retain(|&n| n != id);
        if self.modal_dialogs.len() != before {
            self.mark_tree_mutated(id);
            self.mark_dirty();
        }
    }

    pub fn is_modal_dialog(&self, id: NodeId) -> bool {
        self.modal_dialogs.contains(&id)
    }

    #[inline]
    pub fn get(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(id.0)
    }

    #[inline]
    pub fn get_mut(&mut self, id: NodeId) -> Option<&mut Node> {
        self.nodes.get_mut(id.0)
    }

    #[inline]
    pub fn as_element(&self, id: NodeId) -> Option<&ElementData> {
        match &self.nodes.get(id.0)?.kind {
            NodeKind::Element(el) => Some(el),
            _ => None,
        }
    }

    #[inline]
    pub fn as_element_mut(&mut self, id: NodeId) -> Option<&mut ElementData> {
        match &mut self.nodes.get_mut(id.0)?.kind {
            NodeKind::Element(el) => Some(el),
            _ => None,
        }
    }

    pub fn alloc_node(&mut self, kind: NodeKind) -> NodeId {
        let template = matches!(&kind, NodeKind::Element(el) if el.tag_name=="template" && el.namespace==Namespace::Html);
        let is_media = matches!(&kind, NodeKind::Element(el) if el.namespace == Namespace::Html && matches!(el.tag_name.as_str(),"audio"|"video"));
        let (slot, generation, fresh) = if let Some(index) = self.free_slots.pop() {
            (index, self.nodes.next_generation(index), false)
        } else {
            let index = self.nodes.slot_len();
            (index, if index == 0 { 0 } else { 1 }, true)
        };
        debug_assert!(slot <= NODE_ID_MASK, "DOM arena slot limit exceeded");
        let id = NodeId::from_slot(slot, generation);
        if is_media {
            self.media_elements.push(id);
        }
        let owner_doc = if matches!(kind, NodeKind::Document) {
            id
        } else {
            NodeId::ROOT
        };
        let img_subtree = matches!(&kind, NodeKind::Element(el) if el.tag_name == "img");
        let node = Node {
            id,
            kind,
            owner_doc,
            parent: None,
            first_child: None,
            last_child: None,
            prev_sibling: None,
            next_sibling: None,
            subtree_mutation: 0,
            img_subtree,
        };
        if fresh {
            // NodeIds are stable indexes, not pointers. Avoid doubling a large
            // backing allocation when one more fragment crosses a power of two.
            if slot >= 8192 && slot == self.nodes.capacity() {
                self.nodes.reserve_exact(slot / 4);
            }
            self.nodes.push_new(generation, node);
        } else {
            self.nodes.reuse(slot, generation, node);
        }
        if template {self.create_template_contents(id);}
        if self.is_slot(id){self.add_slot(id);}
        self.mark_arena_dirty_only();
        id
    }

    /// Drains the queued `<img>` elements since the previous call.
    /// Returns `(ids, overflow)`: `overflow` asks the host to fall back to one
    /// whole-arena pass because the bounded queue could not hold every new
    /// image. Reused slots appear as new ids with their fresh generation.
    pub fn take_pending_images(&mut self) -> (Vec<NodeId>, bool) {
        let ids = std::mem::take(&mut self.pending_images);
        self.pending_images_seen.clear();
        let overflow = std::mem::take(&mut self.pending_images_overflow);
        (ids, overflow)
    }

    fn note_image_candidate(&mut self, id: NodeId) {
        if self.pending_images_seen.contains(&id) {
            return;
        }
        if self.pending_images.len() >= PENDING_IMAGE_CAP {
            self.pending_images_overflow = true;
            return;
        }
        self.pending_images_seen.insert(id);
        self.pending_images.push(id);
    }

    /// Propagates the sticky `img_subtree` mirror up the flat parent chain and
    /// through shadow-root host links. Template contents are inert: the
    /// template element itself never gets flagged so its images never render
    /// or enter the queue until adopted. Stops at an already-flagged ancestor.
    /// The walk is bounded by the arena size (plus one for a host link) so a
    /// malformed parent cycle cannot spin, while valid ancestor chains deeper
    /// than any fixed cutoff are still fully marked.
    fn mark_img_subtree(&mut self, mut node: NodeId) {
        let mut steps = 0usize;
        let limit = self.nodes.slot_len().saturating_add(1);
        loop {
            if matches!(
                self.nodes.get(node.0).map(|n| &n.kind),
                Some(NodeKind::Element(el)) if el.tag_name == "template"
            ) {
                return;
            }
            let Some(n) = self.nodes.get_mut(node.0) else {
                return;
            };
            if n.img_subtree {
                return;
            }
            n.img_subtree = true;
            steps += 1;
            if steps >= limit {
                return;
            }
            let next = self
                .nodes
                .get(node.0)
                .and_then(|n| n.parent)
                .or_else(|| self.shadow(node).map(|s| s.host));
            match next {
                Some(parent) => node = parent,
                None => return,
            }
        }
    }

    /// Queues every `<img>` in the shadow-including subtree rooted at `root`
    /// once that subtree is attached to this document. Detached build-ups are
    /// re-examined here when they later connect; deleted slots are ignored by
    /// generation when the host drains the queue.
    fn note_attached_images(&mut self, root: NodeId) {
        let Some(node) = self.nodes.get(root.0) else {
            return;
        };
        // O(1) reject for the overwhelming majority of appends: text, divs,
        // parser leaves, and whole subtrees that never held an `<img>`.
        if !node.img_subtree {
            return;
        }
        let root_is_img = matches!(&node.kind, NodeKind::Element(el) if el.tag_name == "img");
        let has_children = node.first_child.is_some() || self.shadow_root(root).is_some();
        // Reject detached build-up (parser fragments, template contents, DOM
        // assembled before insertion) before walking anything.
        if self.composed_root(root) != self.root() {
            return;
        }
        if !has_children {
            if root_is_img {
                self.note_image_candidate(root);
            }
            return;
        }
        for id in self.subtree_images(root) {
            self.note_image_candidate(id);
        }
    }

    fn subtree_images(&self, root: NodeId) -> Vec<NodeId> {
        let Some(node) = self.nodes.get(root.0) else {
            return Vec::new();
        };
        let root_is_img = matches!(&node.kind, NodeKind::Element(el) if el.tag_name == "img");
        // `img_subtree` is also true for template elements whose inert content
        // holds images; those never render, so skip them here.
        if !root_is_img
            && (!node.img_subtree
                || matches!(&node.kind, NodeKind::Element(el) if el.tag_name == "template"))
        {
            return Vec::new();
        }
        let shadow = self.shadow_root(root);
        if !root_is_img && node.first_child.is_none() && shadow.is_none() {
            return Vec::new();
        }
        let mut found = Vec::new();
        if root_is_img {
            found.push(root);
        }
        // Children are pushed last-to-first so popping walks document order;
        // branches whose sticky flag is clear cannot contain an image.
        let mut stack = Vec::new();
        if let Some(shadow) = shadow
            && self.nodes.get(shadow.0).is_some_and(|n| n.img_subtree)
        {
            stack.push(shadow);
        }
        let mut child = node.last_child;
        while let Some(cid) = child {
            if self.nodes.get(cid.0).is_some_and(|n| n.img_subtree) {
                stack.push(cid);
            }
            child = self.nodes.get(cid.0).and_then(|n| n.prev_sibling);
        }
        while let Some(id) = stack.pop() {
            let Some(n) = self.nodes.get(id.0) else {
                continue;
            };
            if matches!(&n.kind, NodeKind::Element(el) if el.tag_name == "img") {
                found.push(id);
            }
            // Template content is inert: its descendants must never register in
            // the main document's image queue.
            if matches!(&n.kind, NodeKind::Element(el) if el.tag_name == "template") {
                continue;
            }
            if let Some(shadow) = self.shadow_root(id)
                && self.nodes.get(shadow.0).is_some_and(|n| n.img_subtree)
            {
                stack.push(shadow);
            }
            let mut c = n.last_child;
            while let Some(cid) = c {
                if self.nodes.get(cid.0).is_some_and(|n| n.img_subtree) {
                    stack.push(cid);
                }
                c = self.nodes.get(cid.0).and_then(|x| x.prev_sibling);
            }
        }
        found
    }

    /// Re-queues direct `<img>` children of a connected `<picture>` that are
    /// at or after `from` in sibling order. Only a `<source>` (or a preceding
    /// sibling change) can alter their source selection: appending a source
    /// after existing images or appending an image itself never needs a scan.
    fn note_picture_images_after(&mut self, parent: NodeId, from: NodeId) {
        if !self
            .as_element(parent)
            .is_some_and(|el| el.tag_name == "picture")
        {
            return;
        }
        if self.composed_root(parent) != self.root() {
            return;
        }
        let mut cur = Some(from);
        let mut steps = 0usize;
        let limit = self.nodes.len().saturating_add(1);
        while let Some(id) = cur {
            steps += 1;
            if steps > limit {
                break;
            }
            cur = self.nodes.get(id.0).and_then(|n| n.next_sibling);
            if self.as_element(id).is_some_and(|el| el.tag_name == "img") {
                self.note_image_candidate(id);
            }
        }
    }

    /// Queues image work for attribute updates that affect source selection:
    /// `<img>` src/srcset/sizes/loading/crossorigin and `<source>` entries of
    /// a `<picture>` (srcset/sizes/media/type). A `<base href>` change alters
    /// relative URL resolution for every connected image. Detached and
    /// child-document nodes are ignored; they are queued when they connect to
    /// this document.
    fn note_image_attr_change(&mut self, node: NodeId, name: &str) {
        if self
            .as_element(node)
            .is_some_and(|el| el.tag_name == "base")
        {
            if name.eq_ignore_ascii_case("href") && self.composed_root(node) == self.root() {
                let root = self.root();
                let imgs: Vec<NodeId> = self
                    .nodes
                    .iter()
                    .filter(|n| {
                        matches!(&n.kind, NodeKind::Element(el) if el.tag_name == "img")
                            && self.composed_root(n.id) == root
                    })
                    .map(|n| n.id)
                    .collect();
                for id in imgs {
                    self.note_image_candidate(id);
                }
            }
            return;
        }
        let (is_img, is_source) = match self.as_element(node) {
            Some(el) if el.tag_name == "img" => (true, false),
            Some(el) if el.tag_name == "source" => (false, true),
            _ => return,
        };
        if self.composed_root(node) != self.root() {
            return;
        }
        if is_img {
            if attr_named_any(name, &["src", "srcset", "sizes", "loading", "crossorigin"]) {
                self.note_image_candidate(node);
            }
        } else if is_source
            && attr_named_any(name, &["srcset", "sizes", "media", "type"])
            && let Some(parent) = self.nodes.get(node.0).and_then(|n| n.parent)
            && let Some(next) = self.nodes.get(node.0).and_then(|n| n.next_sibling)
        {
            self.note_picture_images_after(parent, next);
        }
    }

    /// Per-node table cleanup and slot release for a batch of collected
    /// nodes. `reclaim_unreachable` funnels every reclaimed root through one
    /// call so bounded tables (notably `pending_images`) are scanned once.
    fn free_nodes(&mut self, ids: Vec<NodeId>) -> Vec<NodeId> {
        if ids.is_empty() {
            return ids;
        }
        let freed: HashSet<NodeId> = ids.iter().copied().collect();
        self.canvas_surfaces.retain(|id, _| !freed.contains(id));
        self.canvas_versions.retain(|id, _| !freed.contains(id));
        self.canvas_resets.retain(|id| !freed.contains(id));
        self.canvas_tainted.retain(|id| !freed.contains(id));
        self.fullscreen.retain(|id| !freed.contains(id));
        self.modal_dialogs.retain(|id| !freed.contains(id));
        self.media_elements.retain(|id| !freed.contains(id));
        self.media_surfaces.retain(|id, _| !freed.contains(id));
        self.image_sources.retain(|id, _| !freed.contains(id));
        self.doc_meta.retain(|id, _| !freed.contains(id));
        self.cdata_nodes.retain(|id| !freed.contains(id));
        self.pi_targets.retain(|id, _| !freed.contains(id));
        self.script_positions.retain(|id, _| !freed.contains(id));
        self.tree_mutations.retain(|id, _| !freed.contains(id));
        if !self.pending_images.is_empty() {
            self.pending_images.retain(|id| !freed.contains(id));
            self.pending_images_seen.retain(|id| !freed.contains(id));
        }
        if let Some(table) = &mut self.id_index {
            table.retain(|_, entry| !freed.contains(&entry.first));
        }
        self.components.forget_nodes(&freed);
        self.mutations.forget_nodes(&freed);
        let mut returned = Vec::with_capacity(ids.len());
        for id in ids {
            if self.nodes.free(id) {
                self.free_slots.push(id.slot());
                returned.push(id);
            }
        }
        if !returned.is_empty() {
            self.mark_arena_dirty_only();
        }
        returned
    }

    fn collect_subtree_ids(&self, root: NodeId, ids: &mut Vec<NodeId>, seen: &mut HashSet<NodeId>) {
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if !seen.insert(id) {
                continue;
            }
            let Some(node) = self.nodes.get(id.0) else {
                continue;
            };
            ids.push(id);
            let mut child = node.first_child;
            while let Some(child_id) = child {
                if self.contains(child_id) {
                    stack.push(child_id);
                }
                child = self.nodes.get(child_id.0).and_then(|n| n.next_sibling);
            }
            if let Some(shadow) = self.shadow_root(id) {
                stack.push(shadow);
            }
            if let Some(content) = self.template_contents(id) {
                stack.push(content);
            }
        }
    }

    /// Frees a detached subtree whose nodes are no longer reachable from
    /// script or runtime tables. The main root and attached nodes are
    /// rejected; detached child documents may be reclaimed with their tree.
    /// Per-node tables are cleaned and slots returned to the reuse list;
    /// stale IDs stay inert because their generation no longer matches.
    pub fn free_subtree(&mut self, root: NodeId) -> Vec<NodeId> {
        let Some(node) = self.nodes.get(root.0) else {
            return Vec::new();
        };
        if root == self.root() || node.parent.is_some() {
            return Vec::new();
        }
        let mut ids = Vec::new();
        let mut seen = HashSet::new();
        self.collect_subtree_ids(root, &mut ids, &mut seen);
        self.free_nodes(ids)
    }

    /// Returns slots of detached subtrees that contain none of `live` and are
    /// not reachable through the main document, a live owner document, shadow
    /// roots, template contents or adopted stylesheets.
    pub fn reclaim_unreachable(&mut self, live: &HashSet<NodeId>) -> Vec<NodeId> {
        let mut keep = HashSet::new();
        let mut stack: Vec<NodeId> = Vec::new();
        stack.push(self.root());
        stack.extend(self.fullscreen.iter().copied());
        stack.extend(self.modal_dialogs.iter().copied());
        for &id in live {
            if self.contains(id) {
                stack.push(self.host_including_root(id));
            }
        }
        while let Some(id) = stack.pop() {
            if !self.contains(id) || !keep.insert(id) {
                continue;
            }
            let node = &self.nodes[id.0];
            let owner = node.owner_doc;
            if owner != id && self.contains(owner) {
                stack.push(owner);
            }
            let mut child = node.first_child;
            while let Some(child_id) = child {
                if self.contains(child_id) {
                    stack.push(child_id);
                }
                child = self.nodes.get(child_id.0).and_then(|n| n.next_sibling);
            }
            if let Some(shadow) = self.shadow_root(id) {
                stack.push(shadow);
            }
            if let Some(content) = self.template_contents(id) {
                stack.push(content);
            }
            for &sheet in self.adopted_stylesheets(id) {
                if self.contains(sheet) {
                    stack.push(self.host_including_root(sheet));
                }
            }
        }
        let candidates: Vec<NodeId> = self
            .nodes
            .iter()
            .filter(|node| !keep.contains(&node.id) && node.parent.is_none())
            .map(|node| node.id)
            .collect();
        let mut ids = Vec::new();
        let mut seen = HashSet::new();
        for root in candidates {
            if self.contains(root) && !keep.contains(&root) {
                self.collect_subtree_ids(root, &mut ids, &mut seen);
            }
        }
        self.free_nodes(ids)
    }

    pub fn set_subtree_owner_doc(&mut self, root: NodeId, owner: NodeId) {
        self.component_adopted(root,owner);
        if !matches!(self.nodes[root.0].kind, NodeKind::Document) {
            self.nodes[root.0].owner_doc = owner;
        }
        for d in self.including_shadow(root).into_iter().skip(1) {
            if !matches!(self.nodes[d.0].kind, NodeKind::Document) {
                self.nodes[d.0].owner_doc = owner;
            }
        }
    }

    pub fn create_element_ns(
        &mut self,
        ns_uri: Option<&str>,
        qualified_name: &str,
        attrs: Vec<(String, String)>,
    ) -> NodeId {
        let ns = if ns_uri.is_some_and(|u| u == MATHML_NAMESPACE_URI) {
            Namespace::MathMl
        } else if ns_uri.is_some_and(|u| u.contains("svg")) {
            Namespace::Svg
        } else {
            Namespace::Html
        };
        let el = ElementData::new_with_ns(qualified_name, ns, intern_namespace_uri(ns_uri), attrs);
        self.alloc_element(el)
    }

    pub fn create_element_local(
        &mut self,
        ns_uri: Option<&str>,
        local_name: &str,
        attrs: Vec<(String, String)>,
    ) -> NodeId {
        let ns = if ns_uri.is_some_and(|u| u == MATHML_NAMESPACE_URI) {
            Namespace::MathMl
        } else if ns_uri.is_some_and(|u| u.contains("svg")) {
            Namespace::Svg
        } else {
            Namespace::Html
        };
        let el = ElementData::new_local(local_name, ns, intern_namespace_uri(ns_uri), attrs);
        self.alloc_element(el)
    }

    pub fn create_element(
        &mut self,
        tag: &str,
        ns: Namespace,
        attrs: Vec<(String, String)>,
    ) -> NodeId {
        self.alloc_element(ElementData::new(tag, ns, attrs))
    }

    pub(crate) fn parsed_element(
        &mut self,
        tag: &str,
        ns: Namespace,
        attrs: Vec<(String, String)>,
    ) -> NodeId {
        if self.nodes.len() < 32 {
            return self.create_element(tag, ns, attrs);
        }
        let el = self.parsed_elements.element(tag, ns, attrs);
        self.alloc_element(el)
    }

    fn alloc_element(&mut self, el: ElementData) -> NodeId {
        let canvas = (el.tag_name == "canvas").then(|| {
            let size = |name, default| el.get_attr(name)
                .and_then(|s| s.trim().parse::<u32>().ok()).unwrap_or(default);
            CanvasSurface::new(size("width", 300), size("height", 150))
        });
        let id = self.alloc_node(NodeKind::Element(el));
        if let Some(surface) = canvas {
            self.canvas_surfaces.insert(id, surface);
        }
        id
    }

    pub fn create_text(&mut self, text: &str) -> NodeId {
        self.alloc_node(NodeKind::Text(text.to_owned()))
    }

    pub fn create_comment(&mut self, text: &str) -> NodeId {
        self.alloc_node(NodeKind::Comment(text.to_owned()))
    }

    pub fn create_fragment(&mut self) -> NodeId {
        self.alloc_node(NodeKind::DocumentFragment)
    }

    pub fn detach(&mut self, child: NodeId) {
        let Some(node) = self.nodes.get(child.0) else { return; };
        let Some(parent_id) = node.parent else { return; };
        let (prev, next) = (
            node.prev_sibling.filter(|&id| self.contains(id)),
            node.next_sibling.filter(|&id| self.contains(id)),
        );
        let picture_source = self
            .as_element(child)
            .is_some_and(|el| el.tag_name == "source");
        let was_connected = self.in_document_tree(child);
        if !self.contains(parent_id) {
            // A live node pointing at a reclaimed parent cannot be unlinked
            // from it; sever the child's own back-pointer so it is reusable.
            self.nodes[child.0].parent = None;
            self.nodes[child.0].prev_sibling = None;
            self.nodes[child.0].next_sibling = None;
            if was_connected {
                self.id_index_detached(child);
            }
            return;
        }
        self.child_record(parent_id, child, false);
        if let Some(prev) = prev {
            self.nodes[prev.0].next_sibling = next;
        } else {
            self.nodes[parent_id.0].first_child = next;
        }
        if let Some(next) = next {
            self.nodes[next.0].prev_sibling = prev;
        } else {
            self.nodes[parent_id.0].last_child = prev;
        }
        self.nodes[child.0].parent = None;
        self.nodes[child.0].prev_sibling = None;
        self.nodes[child.0].next_sibling = None;
        if was_connected {
            self.id_index_detached(child);
        }
        if !self.modal_dialogs.is_empty() {
            let subtree = self.including_shadow(child);
            self.modal_dialogs.retain(|id| !subtree.contains(id));
        }
        if picture_source
            && let Some(next) = next
        {
            self.note_picture_images_after(parent_id, next);
        }
        self.mark_tree_dirty_for(parent_id);
        self.sync_textarea_value(parent_id);
    }

    pub fn append_child(&mut self, parent: NodeId, child: NodeId) {
        if !self.contains(parent) || !self.contains(child) {
            return;
        }
        if parent == child || self.would_cycle(parent, child) {
            return;
        }
        // Handle DocumentFragment by moving all fragment children
        if matches!(
            self.nodes.get(child.0).map(|n| &n.kind),
            Some(NodeKind::DocumentFragment)
        ) {
            self.mutations.begin_children(parent);
            self.mutations.begin_children(child);
            let frag_children = self.children(child);
            for fc in frag_children {
                self.append_child(parent, fc);
            }
            self.end_children(child);
            self.end_children(parent);
            return;
        }

        self.detach(child);
        if self.nodes[child.0].owner_doc != self.nodes[parent.0].owner_doc {
            self.set_subtree_owner_doc(child, self.nodes[parent.0].owner_doc);
        }
        let last = self
            .nodes
            .get(parent.0)
            .and_then(|n| n.last_child)
            .filter(|&id| self.contains(id));
        self.nodes[child.0].parent = Some(parent);
        self.nodes[child.0].prev_sibling = last;
        self.nodes[child.0].next_sibling = None;

        if let Some(last_id) = last {
            self.nodes[last_id.0].next_sibling = Some(child);
        } else {
            self.nodes[parent.0].first_child = Some(child);
        }
        self.nodes[parent.0].last_child = Some(child);
        self.child_record(parent, child, true);
        self.id_index_attached(child, true);
        self.mark_tree_dirty_for(parent);
        if self.nodes.get(child.0).is_some_and(|n| n.img_subtree) {
            self.mark_img_subtree(parent);
        }
        self.note_attached_images(child);
        self.sync_textarea_value(parent);
    }

    pub fn insert_before(&mut self, parent: NodeId, new_child: NodeId, ref_child: Option<NodeId>) {
        if !self.contains(parent) || !self.contains(new_child) {
            return;
        }
        if let Some(ref_id) = ref_child
            && !self.contains(ref_id)
        {
            return;
        }
        if parent == new_child || self.would_cycle(parent, new_child) {
            return;
        }
        let Some(ref_id) = ref_child else {
            self.append_child(parent, new_child);
            return;
        };
        if new_child == ref_id {
            return;
        }
        if self.nodes.get(ref_id.0).and_then(|n| n.parent) != Some(parent) {
            self.append_child(parent, new_child);
            return;
        }
        if matches!(
            self.nodes.get(new_child.0).map(|n| &n.kind),
            Some(NodeKind::DocumentFragment)
        ) {
            self.mutations.begin_children(parent);
            self.mutations.begin_children(new_child);
            for fc in self.children(new_child) {
                self.insert_before(parent, fc, Some(ref_id));
            }
            self.end_children(new_child);
            self.end_children(parent);
            return;
        }

        self.detach(new_child);
        if self.nodes[new_child.0].owner_doc != self.nodes[parent.0].owner_doc {
            self.set_subtree_owner_doc(new_child, self.nodes[parent.0].owner_doc);
        }
        let prev = self
            .nodes
            .get(ref_id.0)
            .and_then(|n| n.prev_sibling)
            .filter(|&id| self.contains(id));
        self.nodes[new_child.0].parent = Some(parent);
        self.nodes[new_child.0].prev_sibling = prev;
        self.nodes[new_child.0].next_sibling = Some(ref_id);
        self.nodes[ref_id.0].prev_sibling = Some(new_child);

        if let Some(prev_id) = prev {
            self.nodes[prev_id.0].next_sibling = Some(new_child);
        } else {
            self.nodes[parent.0].first_child = Some(new_child);
        }
        self.child_record(parent, new_child, true);
        self.id_index_attached(new_child, false);
        self.mark_tree_dirty_for(parent);
        if self.nodes.get(new_child.0).is_some_and(|n| n.img_subtree) {
            self.mark_img_subtree(parent);
        }
        self.note_attached_images(new_child);
        if self
            .as_element(new_child)
            .is_some_and(|el| el.tag_name == "source")
        {
            self.note_picture_images_after(parent, ref_id);
        }
        self.sync_textarea_value(parent);
    }

    pub fn clear_children(&mut self, parent: NodeId) {
        if !self.contains(parent) {
            return;
        }
        self.mutations.begin_children(parent);
        self.id_index_bulk_begin();
        while let Some(child) = self.nodes.get(parent.0).and_then(|n| n.first_child) {
            // Never spin on a stale or self-inconsistent child link: drop the
            // bad link so the parent is usable again.
            if !self.contains(child) {
                // Walk whatever is still reachable from the parent and
                // detach the live children so no node is left with a stale
                // `parent` pointer outside the child list.
                let mut cur = Some(child);
                let mut steps = 0usize;
                let limit = self.nodes.slot_len().saturating_add(1);
                while let Some(id) = cur {
                    steps += 1;
                    if steps > limit {
                        break;
                    }
                    let next = self.nodes.get(id.0).and_then(|n| n.next_sibling);
                    if self.contains(id) {
                        self.detach(id);
                    }
                    cur = next;
                }
                if let Some(n) = self.nodes.get_mut(parent.0) {
                    n.first_child = None;
                    n.last_child = None;
                }
                break;
            }
            let before = self.nodes.get(parent.0).and_then(|n| n.first_child);
            self.detach(child);
            if self.nodes.get(parent.0).and_then(|n| n.first_child) == before {
                if let Some(n) = self.nodes.get_mut(parent.0) {
                    n.first_child = None;
                    n.last_child = None;
                }
                break;
            }
        }
        self.id_index_bulk_end();
        self.end_children(parent);
    }

    pub fn children(&self, parent: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut cur = self.nodes.get(parent.0).and_then(|n| n.first_child);
        let mut remaining = self.nodes.slot_len().saturating_add(1);
        while let Some(id) = cur {
            if remaining == 0 || !self.contains(id) {
                break;
            }
            remaining -= 1;
            out.push(id);
            cur = self.nodes.get(id.0).and_then(|n| n.next_sibling);
        }
        out
    }

    pub fn element_children(&self, parent: NodeId) -> Vec<NodeId> {
        self.child_ids(parent)
            .filter(|&id| self.as_element(id).is_some())
            .collect()
    }

    /// Walk in tree order without materializing the entire subtree when
    /// callers only need its first match.
    pub fn descendant_ids(&self, root: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let first = self.nodes.get(root.0).and_then(|n| n.first_child);
        std::iter::successors(first, move |&id| {
            if let Some(child) = self.nodes[id.0].first_child {
                return Some(child);
            }
            let mut cursor = id;
            while cursor != root {
                if let Some(sibling) = self.nodes[cursor.0].next_sibling {
                    return Some(sibling);
                }
                cursor = self.nodes[cursor.0].parent?;
            }
            None
        })
    }

    pub fn child_ids(&self, parent: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let mut cur = self.nodes.get(parent.0).and_then(|n| n.first_child);
        let mut remaining = self.nodes.slot_len().saturating_add(1);
        std::iter::from_fn(move || {
            let id = cur?;
            if remaining == 0 || !self.contains(id) {
                cur = None;
                return None;
            }
            remaining -= 1;
            cur = self.nodes.get(id.0).and_then(|n| n.next_sibling);
            Some(id)
        })
    }

    pub fn descendants(&self, root: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack = Vec::new();
        if let Some(first) = self.nodes.get(root.0).and_then(|n| n.first_child) {
            stack.push(first);
        }
        while let Some(id) = stack.pop() {
            out.push(id);
            if let Some(next) = self.nodes[id.0].next_sibling {
                stack.push(next);
            }
            if let Some(child) = self.nodes[id.0].first_child {
                stack.push(child);
            }
        }
        out
    }

    pub fn base_href(&self) -> Option<String> {
        let head = self.head()?;
        for cid in self.element_children(head) {
            if let Some(el) = self.as_element(cid)
                && el.tag_name == "base"
                && let Some(h) = el.get_attr("href").map(str::trim).filter(|s| !s.is_empty())
            {
                return Some(h.to_owned());
            }
        }
        None
    }

    pub fn ancestors(&self, node: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut cur = self.nodes.get(node.0).and_then(|n| n.parent);
        while let Some(p) = cur {
            out.push(p);
            cur = self.nodes[p.0].parent;
        }
        out
    }

    pub fn document_element(&self) -> Option<NodeId> {
        self.child_ids(self.root()).find(|&id| self.as_element(id).is_some())
    }

    pub fn head(&self) -> Option<NodeId> {
        let html = self.document_element()?;
        self.child_ids(html).find(|&id| self.as_element(id).is_some_and(|e| e.tag_name == "head"))
    }

    /// The body element: the first `body` in the document, or else its
    /// `frameset` (the two `document.body` returns).
    pub fn body(&self) -> Option<NodeId> {
        let html = self.document_element()?;
        let is = |tag: &str| {
            self.child_ids(html)
                .find(|&id| self.as_element(id).is_some_and(|e| e.namespace == Namespace::Html && e.tag_name == tag))
        };
        is("body").or_else(|| is("frameset"))
    }

    fn title_node(&self, root: NodeId, doc_element: NodeId) -> Option<NodeId> {
        let element = self.as_element(doc_element)?;
        if element.namespace == Namespace::Svg && element.tag_name == "svg" {
            self.child_ids(doc_element).find(|&id| self.as_element(id)
                .is_some_and(|e| e.namespace == Namespace::Svg && e.tag_name == "title"))
        } else {
            self.descendant_ids(root).find(|&id| self.as_element(id)
                .is_some_and(|e| e.namespace == Namespace::Html && e.tag_name == "title"))
        }
    }

    pub fn document_title(&self, root: NodeId) -> Option<String> {
        let element = self.child_ids(root).find(|&id| self.as_element(id).is_some())?;
        let title = self.title_node(root, element)?;
        let mut value = String::new();
        let mut space = false;
        for child in self.child_ids(title) {
            if let NodeKind::Text(t) = &self.nodes[child.0].kind {
                for ch in t.chars() {
                    if ch.is_ascii_whitespace() {
                        space = !value.is_empty();
                    } else {
                        if space { value.push(' '); space = false; }
                        value.push(ch);
                    }
                }
            }
        }
        Some(value)
    }

    pub fn title(&self) -> Option<String> {
        self.document_title(self.root()).filter(|s| !s.is_empty())
    }

    pub fn set_title(&mut self, new_title: &str) {
        let Some(root) = self.document_element() else {return};
        let id = if let Some(id) = self.title_node(self.root(),root) {
            id
        } else if self.as_element(root).is_some_and(|e|e.namespace == Namespace::Svg && e.tag_name == "svg") {
            let title = self.create_element("title",Namespace::Svg, Vec::new());
            self.insert_before(root, title, self.nodes[root.0].first_child);
            title
        } else if let Some(head) = self.head() {
            let title = self.create_element("title",Namespace::Html,Vec::new());
            self.append_child(head, title);
            title
        } else {
            return;
        };
        self.set_text_content(id,new_title);
    }

    pub fn get_element_by_id(&self, target_id: &str) -> Option<NodeId> {
        if target_id.is_empty() {
            return None;
        }
        // The persistent index maps an id to its first element in tree order;
        // entries only ever reference elements connected under the document
        // root, so a hit never needs revalidation. During a bulk removal the
        // winners are stale and the ordinary walk stays authoritative.
        if self.id_index_bulk_depth == 0
            && self.id_index_retarget_pending.is_empty()
            && let Some(table) = &self.id_index
        {
            return table.get(target_id).map(|entry| entry.first);
        }
        for id in self.descendant_ids(self.root()) {
            if let Some(el) = self.as_element(id) {
                if el.id.as_deref() == Some(target_id) {
                    return Some(id);
                }
            }
        }
        None
    }

    /// True while `node` hangs off the main document root — the subtree that
    /// `get_element_by_id` scans. Shadow trees and nested documents stay out.
    fn in_document_tree(&self, node: NodeId) -> bool {
        self.tree_root_id(node) == self.root()
    }

    /// Decides whether the newly indexed element `candidate` must replace
    /// `first` as the tree-order-minimum for one id. Cheap structural cases
    /// go first: an indexed element that is an ancestor of the candidate, or
    /// any earlier sibling of an element appended last, always wins. Only
    /// divergent subtrees order the two children of their common ancestor by
    /// stepping both previous-sibling chains alternately, so nearby elements
    /// resolve without scanning the whole sibling list.
    fn candidate_wins(&self, first: NodeId, candidate: NodeId, appended_last: bool) -> bool {
        if first == candidate {
            return false;
        }
        // An indexed element inside the candidate's ancestor chain precedes it.
        let mut cur = candidate;
        while let Some(parent) = self.nodes.get(cur.0).and_then(|node| node.parent) {
            if parent == first {
                return false;
            }
            cur = parent;
        }
        // The candidate being an ancestor of the indexed element precedes it.
        let mut cur = first;
        while let Some(parent) = self.nodes.get(cur.0).and_then(|node| node.parent) {
            if parent == candidate {
                return true;
            }
            cur = parent;
        }
        let cand_parent = self.nodes.get(candidate.0).and_then(|node| node.parent);
        if self.nodes.get(first.0).and_then(|node| node.parent) == cand_parent {
            // Siblings: `append_child` places the candidate after all of them.
            if appended_last {
                return false;
            }
            return self.sibling_precedes(candidate, first);
        }
        // Divergent subtrees: align depths, then order the two children of
        // the common ancestor.
        let depth = |mut n: NodeId| -> usize {
            let mut d = 0;
            while let Some(parent) = self.nodes.get(n.0).and_then(|node| node.parent) {
                d += 1;
                n = parent;
            }
            d
        };
        let (mut da, mut dc) = (depth(first), depth(candidate));
        let (mut a, mut c) = (first, candidate);
        while da > dc {
            a = self.nodes[a.0].parent.expect("depth>0 implies parent");
            da -= 1;
        }
        while dc > da {
            c = self.nodes[c.0].parent.expect("depth>0 implies parent");
            dc -= 1;
        }
        while self.nodes[a.0].parent != self.nodes[c.0].parent {
            a = self.nodes[a.0].parent.expect("aligned depths imply parent");
            c = self.nodes[c.0].parent.expect("aligned depths imply parent");
        }
        self.sibling_precedes(c, a)
    }

    /// True when `left` precedes `right` among children of the same parent.
    /// Both previous-sibling chains step alternately, so the walk stops as
    /// soon as either side reaches the other.
    fn sibling_precedes(&self, left: NodeId, right: NodeId) -> bool {
        let mut pl = Some(left);
        let mut pr = Some(right);
        loop {
            pr = pr.and_then(|p| self.nodes.get(p.0)).and_then(|node| node.prev_sibling);
            if pr == Some(left) {
                return true;
            }
            pl = pl.and_then(|p| self.nodes.get(p.0)).and_then(|node| node.prev_sibling);
            if pl == Some(right) {
                return false;
            }
            if pl.is_none() && pr.is_none() {
                return false;
            }
        }
    }

    /// Adds `id` (element `holder`) to the persistent index, keeping the
    /// first element in tree order. Disables the index past the caps.
    /// `appended_last` marks elements that `append_child` just linked as the
    /// final child of their parent.
    fn id_index_track(&mut self, key: String, holder: NodeId, appended_last: bool) {
        let existing = self
            .id_index
            .as_ref()
            .and_then(|table| table.get(&key))
            .map(|entry| (entry.first, entry.count));
        match existing {
            Some((first, count)) => {
                let wins = self.candidate_wins(first, holder, appended_last);
                let first = if wins { holder } else { first };
                if let Some(entry) = self
                    .id_index
                    .as_mut()
                    .and_then(|table| table.get_mut(&key))
                {
                    entry.first = first;
                    entry.count = count.saturating_add(1);
                }
            }
            None => {
                let table_len = self.id_index.as_ref().map_or(0, HashMap::len);
                let bytes = self.id_index_bytes + key.len();
                if table_len >= MAX_ID_INDEX_ENTRIES || bytes > MAX_ID_INDEX_BYTES {
                    self.id_index = None;
                    self.id_index_bytes = 0;
                    return;
                }
                self.id_index_bytes = bytes;
                if let Some(table) = self.id_index.as_mut() {
                    table.insert(key, IdEntry { first: holder, count: 1 });
                }
            }
        }
    }

    fn id_index_drop_entry(&mut self, key: &str) {
        if let Some(table) = self.id_index.as_mut()
            && table.remove(key).is_some()
        {
            self.id_index_bytes -= key.len();
        }
    }

    /// Rebuilds entries for `keys` whose indexed first element is gone or was
    /// replaced: one document-order pass keeps the first remaining element.
    fn id_index_recompute(&mut self, keys: Vec<String>) {
        let Some(mut table) = self.id_index.take() else { return };
        let mut pending: std::collections::HashSet<String> = keys.into_iter().collect();
        for id in self.descendant_ids(self.root()) {
            if pending.is_empty() {
                break;
            }
            let Some(el) = self.as_element(id) else { continue };
            let Some(key) = el.id.as_ref() else { continue };
            if pending.remove(key)
                && let Some(entry) = table.get_mut(key)
            {
                entry.first = id;
            }
        }
        for key in pending {
            if table.remove(&key).is_some() {
                self.id_index_bytes -= key.len();
            }
        }
        self.id_index = Some(table);
    }

    /// Index maintenance when `subtree` left the document tree. The caller
    /// checked connectivity before unlinking; the subtree is already detached.
    fn id_index_detached(&mut self, subtree: NodeId) {
        if self.id_index.is_none() {
            return;
        }
        let mut counts: HashMap<String, u32> = HashMap::new();
        let mut retarget: Vec<String> = Vec::new();
        for id in std::iter::once(subtree).chain(self.descendant_ids(subtree)) {
            let Some(el) = self.as_element(id) else { continue };
            let Some(key) = el.id.as_ref() else { continue };
            *counts.entry(key.clone()).or_insert(0) += 1;
            if self
                .id_index
                .as_ref()
                .and_then(|table| table.get(key))
                .is_some_and(|entry| entry.first == id)
            {
                retarget.push(key.clone());
            }
        }
        for (key, removed) in counts {
            let Some(entry) = self
                .id_index
                .as_ref()
                .and_then(|table| table.get(&key))
                .map(|entry| (entry.first, entry.count))
            else {
                continue;
            };
            let count = entry.1.saturating_sub(removed);
            if count == 0 {
                self.id_index_drop_entry(&key);
            } else if let Some(table) = self.id_index.as_mut()
                && let Some(entry) = table.get_mut(&key)
            {
                entry.count = count;
            }
        }
        // Inside a bulk removal the winners are recomputed once at the end;
        // until then lookups use the walk fallback.
        if self.id_index_bulk_depth > 0 {
            for key in retarget {
                if self.id_index.as_ref().is_some_and(|table| table.contains_key(&key)) {
                    self.id_index_retarget_pending.push(key);
                }
            }
            return;
        }
        let retarget: Vec<String> = retarget
            .into_iter()
            .filter(|key| self.id_index.as_ref().is_some_and(|table| table.contains_key(key)))
            .collect();
        if !retarget.is_empty() {
            self.id_index_recompute(retarget);
        }
    }

    /// Opens a bulk-removal section: duplicate-id winners are retargeted by
    /// one document walk at the end instead of a rescan per removed element.
    fn id_index_bulk_begin(&mut self) {
        self.id_index_bulk_depth += 1;
    }

    fn id_index_bulk_end(&mut self) {
        self.id_index_bulk_depth = self.id_index_bulk_depth.saturating_sub(1);
        if self.id_index_bulk_depth == 0 && !self.id_index_retarget_pending.is_empty() {
            let pending = std::mem::take(&mut self.id_index_retarget_pending);
            self.id_index_recompute(pending);
        }
    }

    /// Index maintenance when `subtree` entered the document tree. Must be
    /// called after the subtree has been linked under its parent.
    /// `appended_last` marks an `append_child` link (the subtree is the
    /// parent's final child).
    fn id_index_attached(&mut self, subtree: NodeId, appended_last: bool) {
        if self.id_index.is_none() || self.tree_root_id(subtree) != self.root() {
            return;
        }
        let mut found: Vec<(String, NodeId)> = Vec::new();
        for id in std::iter::once(subtree).chain(self.descendant_ids(subtree)) {
            if let Some(el) = self.as_element(id)
                && let Some(key) = el.id.as_ref()
            {
                found.push((key.clone(), id));
            }
        }
        for (key, holder) in found {
            self.id_index_track(key, holder, appended_last);
        }
    }

    /// Index maintenance when the `id` fast field of a connected element
    /// changed from `old` to `new`. `ElementData::id` mirrors exactly the
    /// namespace-less `id` attribute, so callers only pass that mirror.
    fn id_index_attr_changed(&mut self, holder: NodeId, old: Option<&str>, new: Option<&str>) {
        if old == new || self.id_index.is_none() || !self.in_document_tree(holder) {
            return;
        }
        if let Some(old_key) = old {
            let entry = self
                .id_index
                .as_ref()
                .and_then(|table| table.get(old_key))
                .map(|entry| (entry.first, entry.count));
            match entry {
                Some((first, count)) if first == holder => {
                    if count <= 1 {
                        self.id_index_drop_entry(old_key);
                    } else {
                        if let Some(table) = self.id_index.as_mut()
                            && let Some(entry) = table.get_mut(old_key)
                        {
                            entry.count = count - 1;
                        }
                        self.id_index_recompute(vec![old_key.to_owned()]);
                    }
                }
                Some((_, count)) => {
                    if let Some(table) = self.id_index.as_mut()
                        && let Some(entry) = table.get_mut(old_key)
                    {
                        entry.count = count.saturating_sub(1);
                    }
                }
                None => {}
            }
        }
        if let Some(new_key) = new {
            self.id_index_track(new_key.to_owned(), holder, false);
        }
    }


    pub fn get_elements_by_tag_name(&self, root: NodeId, tag: &str) -> Vec<NodeId> {
        if tag == "*" {
            return self
                .descendant_ids(root)
                .filter(|&id| self.as_element(id).is_some())
                .collect();
        }
        let doc_id = self
            .nodes
            .get(root.0)
            .map_or(self.root(), |n| n.owner_doc);
        let is_html = self.is_html_doc(doc_id);
        let lower = is_html.then(|| tag.to_ascii_lowercase());
        self.descendant_ids(root)
            .filter(|&id| {
                self.as_element(id).is_some_and(|el| {
                    if let Some(ref low) = lower
                        && el.namespace_uri.as_deref() == Some("http://www.w3.org/1999/xhtml")
                    {
                        el.qualified_name == *low
                    } else {
                        el.qualified_name == tag
                    }
                })
            })
            .collect()
    }

    pub fn get_elements_by_tag_name_ns(
        &self,
        root: NodeId,
        ns: Option<&str>,
        local_name: &str,
    ) -> Vec<NodeId> {
        let ns = ns.filter(|s| !s.is_empty());
        let any_ns = ns == Some("*");
        let any_local = local_name == "*";
        self.descendant_ids(root)
            .filter(|&id| {
                self.as_element(id).is_some_and(|el| {
                    let ns_ok = any_ns || el.namespace_uri.as_deref() == ns;
                    let local_ok = any_local || el.local_name() == local_name;
                    ns_ok && local_ok
                })
            })
            .collect()
    }

    pub fn get_elements_by_class_name(&self, root: NodeId, classes_str: &str) -> Vec<NodeId> {
        let wanted: Vec<&str> = classes_str.split_whitespace().collect();
        if wanted.is_empty() {
            return Vec::new();
        }
        self.descendant_ids(root)
            .filter(|&id| {
                self.as_element(id)
                    .map(|el| wanted.iter().all(|w| el.has_class(w)))
                    .unwrap_or(false)
            })
            .collect()
    }

    pub fn get_attribute(&self, node: NodeId, name: &str) -> Option<String> {
        self.as_element(node)?.get_attr(name).map(str::to_owned)
    }

    pub fn set_attribute(&mut self, node: NodeId, name: &str, value: &str) {
        let html_lower = self.is_html_doc(self.nodes[node.0].owner_doc)
            && self
                .as_element(node)
                .is_some_and(|el| el.namespace_uri.as_deref() == Some("http://www.w3.org/1999/xhtml"));
        let canonical = if html_lower {
            std::borrow::Cow::Owned(name.to_ascii_lowercase())
        } else {
            std::borrow::Cow::Borrowed(name)
        };
        self.component_attribute(node, &canonical, Some(value));
        self.attribute_record(node, &canonical, false);
        // Check unchanged writes read-only before `as_element_mut` (`Arc::make_mut`)
        // so repeated identical `setAttribute` / `classList` writes do not clone `ElementFields`.
        if let Some(el) = self.as_element(node) {
            let has_cssom = canonical.eq_ignore_ascii_case("style") && el.cssom_style.is_some();
            if !has_cssom
                && let Some(index) = el.find_attr_by_qname(&canonical, false)
                && el.attributes[index].1 == value
                && !(el.tag_name == "canvas"
                    && (canonical.eq_ignore_ascii_case("width")
                        || canonical.eq_ignore_ascii_case("height")))
            {
                return;
            }
        }
        let id_before = (canonical.eq_ignore_ascii_case("id"))
            .then(|| self.as_element(node).and_then(|el| el.id.clone()))
            .flatten();
        let old_kind = if canonical.eq_ignore_ascii_case("type") {
            self.as_element(node).map(|el| el.input_kind())
        } else {
            None
        };
        let change = self.dirty_generation.wrapping_add(1);
        if let Some(el) = self.as_element_mut(node) {
            let had_cssom =
                canonical.eq_ignore_ascii_case("style") && el.cssom_style.take().is_some();
            if let Some(index) = el.find_attr_by_qname(&canonical, false) {
                // Identical writes still enqueue mutation records and custom
                // element reactions. Canvas dimensions reset even if unchanged.
                if !had_cssom
                    && el.attributes[index].1 == value
                    && !(el.tag_name == "canvas"
                        && (canonical.eq_ignore_ascii_case("width")
                            || canonical.eq_ignore_ascii_case("height")))
                {
                    return;
                }
                el.attributes[index].1 = value.to_owned();
            } else {
                if !el.attr_ns.is_empty() {
                    el.attr_ns.push(None);
                }
                el.attributes.push((canonical.as_ref().to_owned(), value.to_owned()));
            }
            el.attribute_generation = change;
            let update_val = canonical.eq_ignore_ascii_case("value")
                || canonical.eq_ignore_ascii_case("checked")
                || canonical.eq_ignore_ascii_case("type");
            let type_changed = old_kind.is_some_and(|old| old != el.input_kind());
            if type_changed {
                if let Some(old) = old_kind {
                    el.normalize_type_change(old);
                }
            }
            el.sync_fast_fields(update_val, type_changed);
        }
        self.reset_canvas_attribute(node, &canonical);
        if canonical.eq_ignore_ascii_case("class") || canonical.eq_ignore_ascii_case("style") {
            self.mark_style_mutated(node);
        } else {
            self.mark_tree_mutated(node);
        }
        if canonical.eq_ignore_ascii_case("id") {
            self.id_generation = self.dirty_generation;
            let id_after = self.as_element(node).and_then(|el| el.id.clone());
            self.id_index_attr_changed(node, id_before.as_deref(), id_after.as_deref());
        }
        self.note_image_attr_change(node, &canonical);
    }

    pub fn remove_attribute(&mut self, node: NodeId, name: &str) {
        let html_lower = self.is_html_doc(self.nodes[node.0].owner_doc)
            && self
                .as_element(node)
                .is_some_and(|el| el.namespace_uri.as_deref() == Some("http://www.w3.org/1999/xhtml"));
        let canonical = if html_lower {
            std::borrow::Cow::Owned(name.to_ascii_lowercase())
        } else {
            std::borrow::Cow::Borrowed(name)
        };
        self.component_attribute(node, &canonical, None);
        self.attribute_record(node, &canonical, true);
        let id_before = (canonical.eq_ignore_ascii_case("id"))
            .then(|| self.as_element(node).and_then(|el| el.id.clone()))
            .flatten();
        let old_kind = if canonical.eq_ignore_ascii_case("type") {
            self.as_element(node).map(|el| el.input_kind())
        } else {
            None
        };
        let change = self.dirty_generation.wrapping_add(1);
        if let Some(el) = self.as_element_mut(node) {
            let had_cssom =
                canonical.eq_ignore_ascii_case("style") && el.cssom_style.take().is_some();
            let Some(idx) = el.find_attr_by_qname(&canonical, false) else {
                if had_cssom {
                    el.attribute_generation = change;
                    self.mark_style_mutated(node);
                }
                return;
            };
            el.attribute_generation = change;
            el.attributes.remove(idx);
            if idx < el.attr_ns.len() {
                el.attr_ns.remove(idx);
                if el.attr_ns.iter().all(Option::is_none) {
                    el.attr_ns.clear();
                }
            }
            if matches!(el.tag_name.as_str(), "input" | "button")
                && canonical.eq_ignore_ascii_case("value")
                && !el.dirty_value
            {
                el.input_value.clear();
            }
            let type_changed = old_kind.is_some_and(|old| old != el.input_kind());
            if type_changed {
                if let Some(old) = old_kind {
                    el.normalize_type_change(old);
                }
            }
            el.sync_fast_fields(false, type_changed);
        }
        if canonical.eq_ignore_ascii_case("open") && !self.modal_dialogs.is_empty() {
            self.modal_dialogs.retain(|&n| n != node);
        }
        self.reset_canvas_attribute(node, &canonical);
        if canonical.eq_ignore_ascii_case("class") || canonical.eq_ignore_ascii_case("style") {
            self.mark_style_mutated(node);
        } else {
            self.mark_tree_mutated(node);
        }
        if canonical.eq_ignore_ascii_case("id") {
            self.id_generation = self.dirty_generation;
            let id_after = self.as_element(node).and_then(|el| el.id.clone());
            self.id_index_attr_changed(node, id_before.as_deref(), id_after.as_deref());
        }
        self.note_image_attr_change(node, &canonical);
    }

    pub fn set_cssom_style(
        &mut self,
        node: NodeId,
        attr_text: &str,
        override_decls: Option<Vec<(String, String, bool)>>,
    ) {
        self.set_attribute(node, "style", attr_text);
        if let Some(decls) = override_decls {
            let change = self.dirty_generation.wrapping_add(1);
            if let Some(el) = self.as_element_mut(node) {
                el.cssom_style = Some(decls);
                el.attribute_generation = change;
            }
            self.mark_style_mutated(node);
        }
    }

    pub fn get_attribute_dom(&self, node: NodeId, name: &str) -> Option<String> {
        let el = self.as_element(node)?;
        let html_lower = self.is_html_doc(self.nodes[node.0].owner_doc)
            && el.namespace_uri.as_deref() == Some("http://www.w3.org/1999/xhtml");
        let idx = if html_lower {
            let low = name.to_ascii_lowercase();
            el.find_attr_by_qname(&low, false)?
        } else {
            el.find_attr_by_qname(name, false)?
        };
        Some(el.attributes[idx].1.clone())
    }

    pub fn get_attribute_ns(&self, node: NodeId, ns: Option<&str>, local_name: &str) -> Option<String> {
        let ns = ns.filter(|s| !s.is_empty());
        let el = self.as_element(node)?;
        let idx = el.find_attr_ns(ns, local_name)?;
        Some(el.attributes[idx].1.clone())
    }

    pub fn has_attribute_ns(&self, node: NodeId, ns: Option<&str>, local_name: &str) -> bool {
        let ns = ns.filter(|s| !s.is_empty());
        self.as_element(node)
            .and_then(|el| el.find_attr_ns(ns, local_name))
            .is_some()
    }

    /// Sets or updates an attribute by `(namespace, localName)`, returning the final
    /// stored `qualified_name` (preserving existing prefix when updating in place per DOM §4.9).
    pub fn set_attribute_ns(
        &mut self,
        node: NodeId,
        ns: Option<&str>,
        qualified_name: &str,
        value: &str,
    ) -> Option<String> {
        let ns = ns.filter(|s| !s.is_empty());
        let local = if ns.is_some() {
            qualified_name
                .split_once(':')
                .map_or(qualified_name, |(_, l)| l)
        } else {
            qualified_name
        };
        let old_value = self
            .as_element(node)
            .and_then(|el| el.find_attr_ns(ns, local).map(|i| el.attributes[i].1.clone()));
        let id_before = (ns.is_none() && local.eq_ignore_ascii_case("id"))
            .then(|| self.as_element(node).and_then(|el| el.id.clone()))
            .flatten();
        self.component_attribute_ns(node, ns, local, old_value.as_deref(), Some(value));
        self.attribute_ns_record(node, ns, local, old_value.as_deref());
        let old_kind = if ns.is_none() && local.eq_ignore_ascii_case("type") {
            self.as_element(node).map(|el| el.input_kind())
        } else {
            None
        };
        let change = self.dirty_generation.wrapping_add(1);
        let mut stored_qname = None;
        if let Some(el) = self.as_element_mut(node) {
            let had_cssom = ns.is_none()
                && local.eq_ignore_ascii_case("style")
                && el.cssom_style.take().is_some();
            if let Some(idx) = el.find_attr_ns(ns, local) {
                stored_qname = Some(el.attributes[idx].0.clone());
                if !had_cssom
                    && el.attributes[idx].1 == value
                    && !(ns.is_none()
                        && el.tag_name == "canvas"
                        && (local.eq_ignore_ascii_case("width")
                            || local.eq_ignore_ascii_case("height")))
                {
                    return stored_qname;
                }
                el.attributes[idx].1 = value.to_owned();
            } else {
                let attr_len = el.attributes.len();
                if let Some(ns_uri) = ns {
                    if el.attr_ns.len() < attr_len {
                        el.attr_ns.resize(attr_len, None);
                    }
                    el.attr_ns.push(Some(ns_uri.to_owned()));
                } else if !el.attr_ns.is_empty() {
                    if el.attr_ns.len() < attr_len {
                        el.attr_ns.resize(attr_len, None);
                    }
                    el.attr_ns.push(None);
                }
                el.attributes
                    .push((qualified_name.to_owned(), value.to_owned()));
                stored_qname = Some(qualified_name.to_owned());
            }
            el.attribute_generation = change;
            let update_val = ns.is_none()
                && (local.eq_ignore_ascii_case("value")
                    || local.eq_ignore_ascii_case("checked")
                    || local.eq_ignore_ascii_case("type"));
            let type_changed = old_kind.is_some_and(|old| old != el.input_kind());
            if type_changed {
                if let Some(old) = old_kind {
                    el.normalize_type_change(old);
                }
            }
            el.sync_fast_fields(update_val, type_changed);
        }
        if ns.is_none() {
            self.reset_canvas_attribute(node, local);
        }
        if ns.is_none()
            && (local.eq_ignore_ascii_case("class") || local.eq_ignore_ascii_case("style"))
        {
            self.mark_style_mutated(node);
        } else {
            self.mark_tree_mutated(node);
        }
        if ns.is_none() && local.eq_ignore_ascii_case("id") {
            self.id_generation = self.dirty_generation;
            let id_after = self.as_element(node).and_then(|el| el.id.clone());
            self.id_index_attr_changed(node, id_before.as_deref(), id_after.as_deref());
        }
        // `get_attr` used for image source selection is namespace-agnostic;
        // a namespaced src/srcset override can still change the chosen
        // source, so the hook runs for both forms.
        self.note_image_attr_change(node, local);
        stored_qname
    }

    pub fn remove_attribute_ns(
        &mut self,
        node: NodeId,
        ns: Option<&str>,
        local_name: &str,
    ) -> Option<(String, String)> {
        let ns = ns.filter(|s| !s.is_empty());
        let (idx, old_qname, old_val) = {
            let el = self.as_element(node)?;
            let idx = el.find_attr_ns(ns, local_name)?;
            (idx, el.attributes[idx].0.clone(), el.attributes[idx].1.clone())
        };
        self.component_attribute_ns(node, ns, local_name, Some(&old_val), None);
        self.attribute_ns_record(node, ns, local_name, Some(&old_val));
        let id_before = (ns.is_none() && local_name.eq_ignore_ascii_case("id"))
            .then(|| self.as_element(node).and_then(|el| el.id.clone()))
            .flatten();
        let old_kind = if ns.is_none() && local_name.eq_ignore_ascii_case("type") {
            self.as_element(node).map(|el| el.input_kind())
        } else {
            None
        };
        let change = self.dirty_generation.wrapping_add(1);
        if let Some(el) = self.as_element_mut(node) {
            if ns.is_none() && local_name.eq_ignore_ascii_case("style") {
                el.cssom_style = None;
            }
            el.attribute_generation = change;
            el.attributes.remove(idx);
            if idx < el.attr_ns.len() {
                el.attr_ns.remove(idx);
                if el.attr_ns.iter().all(Option::is_none) {
                    el.attr_ns.clear();
                }
            }
            if ns.is_none()
                && matches!(el.tag_name.as_str(), "input" | "button")
                && local_name.eq_ignore_ascii_case("value")
                && !el.dirty_value
            {
                el.input_value.clear();
            }
            let type_changed = old_kind.is_some_and(|old| old != el.input_kind());
            if type_changed {
                if let Some(old) = old_kind {
                    el.normalize_type_change(old);
                }
            }
            el.sync_fast_fields(false, type_changed);
        }
        if ns.is_none() {
            if local_name.eq_ignore_ascii_case("open") && !self.modal_dialogs.is_empty() {
                self.modal_dialogs.retain(|&n| n != node);
            }
            self.reset_canvas_attribute(node, local_name);
        }
        if ns.is_none()
            && (local_name.eq_ignore_ascii_case("class") || local_name.eq_ignore_ascii_case("style"))
        {
            self.mark_style_mutated(node);
        } else {
            self.mark_tree_mutated(node);
        }
        if ns.is_none() && local_name.eq_ignore_ascii_case("id") {
            self.id_generation = self.dirty_generation;
            let id_after = self.as_element(node).and_then(|el| el.id.clone());
            self.id_index_attr_changed(node, id_before.as_deref(), id_after.as_deref());
        }
        // Same as set_attribute_ns: removeAttributeNS("urn:x", "src") can
        // expose an un-namespaced fallback source through namespace-agnostic
        // get_attr, so queue the selection change regardless of namespace.
        self.note_image_attr_change(node, local_name);
        Some((old_qname, old_val))
    }

    fn reset_canvas_attribute(&mut self, node: NodeId, name: &str) {
        if !(name.eq_ignore_ascii_case("width") || name.eq_ignore_ascii_case("height"))
            || !self.canvas_surfaces.contains_key(&node) {
            return;
        }
        let Some(el) = self.as_element(node) else { return };
        let size = |key: &str, default| {
            el.get_attr(key).and_then(|s| s.trim().parse::<u32>().ok()).unwrap_or(default)
        };
        let surface = CanvasSurface::new(size("width", 300), size("height", 150));
        self.canvas_surfaces.insert(node, surface);
        self.canvas_tainted.remove(&node);
        self.canvas_resets.insert(node);
    }

    pub fn text_content(&self, node: NodeId) -> String {
        if let Some(NodeKind::Comment(c)) = self.nodes.get(node.0).map(|n| &n.kind) {
            return c.clone();
        }
        let mut out = String::new();
        let mut stack = vec![node];
        while let Some(id) = stack.pop() {
            let Some(n) = self.nodes.get(id.0) else {
                continue;
            };
            match &n.kind {
                NodeKind::Text(t) => out.push_str(t),
                NodeKind::Element(_) | NodeKind::Document | NodeKind::DocumentFragment => {
                    // Push children in reverse so pop order is document order
                    let mut kids = Vec::new();
                    let mut cur = n.first_child;
                    while let Some(c) = cur {
                        kids.push(c);
                        cur = self.nodes[c.0].next_sibling;
                    }
                    for k in kids.into_iter().rev() {
                        stack.push(k);
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// The raw value of a `textarea`: the data of its text node children
    /// (Chrome 159, `textarea_value_159.py`). The value is read through
    /// `input_value`, so every change of a textarea's children or of their
    /// data refreshes it while the API value is not dirty.
    pub fn sync_textarea_value(&mut self, textarea: NodeId) {
        if self.suspend_textarea_sync {
            return;
        }
        let Some(el) = self.as_element(textarea) else { return };
        if el.tag_name != "textarea" || el.namespace != Namespace::Html || el.dirty_value {
            return;
        }
        let raw = self.textarea_raw_value(textarea);
        let Some(el) = self.as_element_mut(textarea) else {
            return;
        };
        if el.dirty_value || el.input_value == raw {
            return;
        }
        // Selection offsets are stored as byte offsets; DOM selection positions
        // are UTF-16 code units. Keep the positions (clamped to the new value)
        // when the text changes, like Chrome 159.
        let previous = el.selection.map(|(anchor, caret)| {
            let to_utf16 = |byte: usize| {
                let byte = el.input_value.floor_char_boundary(byte.min(el.input_value.len()));
                el.input_value[..byte].encode_utf16().count()
            };
            (to_utf16(anchor), to_utf16(caret))
        });
        el.input_value = raw;
        if let Some((anchor, caret)) = previous {
            let len = el.input_value.encode_utf16().count();
            let anchor = el.utf16_to_byte(anchor.min(len));
            let caret = el.utf16_to_byte(caret.min(len));
            el.selection = Some((anchor, caret));
        }
    }

    /// The data of a `textarea`'s text node children: its raw value and its
    /// `defaultValue` (element and comment children do not count).
    pub fn textarea_raw_value(&self, textarea: NodeId) -> String {
        let mut raw = String::new();
        let mut cur = self.nodes[textarea.0].first_child;
        while let Some(id) = cur {
            if let Some(NodeKind::Text(data)) = self.nodes.get(id.0).map(|n| &n.kind) {
                raw.push_str(data);
            }
            cur = self.nodes[id.0].next_sibling;
        }
        raw
    }

    pub fn set_text_content(&mut self, node: NodeId, text: &str) {
        if matches!(self.nodes[node.0].kind, NodeKind::Text(_) | NodeKind::Comment(_)) {
            self.set_character_data(node, text.to_owned());
            return;
        }
        self.mutations.begin_children(node);
        self.clear_children(node);
        if !text.is_empty() {
            let tid = self.create_text(text);
            self.append_child(node, tid);
        }
        self.end_children(node);
        self.sync_textarea_value(node);
        if let Some(el) = self.as_element_mut(node)
            && el.namespace == Namespace::Html
            && el.tag_name == "textarea"
            && !el.dirty_value
        {
            el.selection = None;
            el.selection_backward = false;
        }
        self.mark_tree_mutated(node);
    }

    pub fn inner_html(&self, node: NodeId) -> String {
        self.get_html(node,false,&[])
    }

    pub fn get_html(&self,node:NodeId,serializable:bool,roots:&[NodeId])->String{
        let node=self.content_target(node);
        let xml = self.serialize_as_xml(node);
        if !xml && self.as_element(node).is_some_and(|e| {
            e.namespace == Namespace::Html && crate::tokenizer::raw_text_element(&e.tag_name)
        }) {
            return self.text_content(node);
        }
        let mut out = String::new();
        if xml {
            let mut scope = XmlNsScope::default();
            self.serialize_xml_children(node, &mut out, 0, &mut scope);
        } else {
            self.serialize_children(node,&mut out,0,serializable,roots,false);
        }
        out
    }

    pub fn outer_html(&self, node: NodeId) -> String {
        if self.serialize_as_xml(node) {
            return self.xml_outer_html(node);
        }
        let mut out = String::new();
        self.serialize_node(node, &mut out);
        out
    }

    /// XML serialization of a node, whatever its document: literal U+00A0,
    /// quotes escaped in attributes only, no HTML void or raw-text shortcuts
    /// (Chrome 159).
    pub fn xml_outer_html(&self, node: NodeId) -> String {
        let mut out = String::new();
        let mut scope = XmlNsScope::default();
        self.serialize_xml_node(node, &mut out, 0, &mut scope);
        out
    }

    /// A node of an XML document (not an HTML document) is serialized with
    /// the XML rules.
    fn serialize_as_xml(&self, node: NodeId) -> bool {
        let mut cur = node;
        for _ in 0..10000 {
            let Some(n) = self.nodes.get(cur.0) else { return false; };
            if matches!(n.kind, NodeKind::Document) {
                return !self.is_html_doc(cur);
            }
            match n.parent {
                Some(parent) => cur = parent,
                None => return !self.is_html_doc(n.owner_doc),
            }
        }
        false
    }

    pub fn set_inner_html(&mut self, node: NodeId, html: &str) {
        // The children of a template go into its content, but the fragment
        // context is the template itself (Chrome 159). Raw-text elements are
        // handled by the fragment parser: their context starts the tokenizer
        // in RCDATA/RAWTEXT/PLAINTEXT.
        let host = node;
        let node = self.content_target(node);
        let scripting = self.scripting_enabled(host);
        let context_el = self.as_element(host).cloned();
        let context = match &context_el {
            Some(el) => crate::parser::FragmentContext::element(el),
            None => crate::parser::FragmentContext::new(Namespace::Html),
        };
        self.mutations.begin_children(node);
        self.clear_children(node);
        for child in crate::parser::fragment_roots(self, html, context, scripting) {
            self.append_child(node, child);
        }
        self.end_children(node);
        // A textarea whose value is not dirty takes its new text as the value
        // and drops its selection, like `textContent` (Chrome 159).
        if self.as_element(host).is_some_and(|el| {
            el.namespace == Namespace::Html && el.tag_name == "textarea"
        }) {
            let text = self.text_content(host);
            if let Some(el) = self.as_element_mut(host)
                && !el.dirty_value
            {
                el.input_value = text;
                el.selection = None;
            }
        }
        self.mark_tree_mutated(node);
    }

    fn alloc_imported_shallow(&mut self, other: &Document, other_id: NodeId, mirror: bool) -> NodeId {
        let node = &other.nodes[other_id.0];
        match &node.kind {
            NodeKind::Element(el) => {
                self.alloc_element(if mirror { el.clone() } else { el.for_clone() })
            }
            NodeKind::Text(t) => {
                if other.is_cdata(other_id) {
                    self.create_cdata_section(t)
                } else {
                    self.create_text(t)
                }
            }
            NodeKind::Comment(c) => {
                if let Some(target) = other.pi_target(other_id) {
                    self.create_processing_instruction(target, c)
                } else {
                    self.create_comment(c)
                }
            }
            NodeKind::Doctype(dt) => self.alloc_node(NodeKind::Doctype(dt.clone())),
            NodeKind::Document | NodeKind::DocumentFragment => self.create_fragment(),
        }
    }

    pub fn import_subtree(&mut self, other: &Document, other_id: NodeId) -> NodeId {
        let root_new = self.alloc_imported_shallow(other, other_id, false);
        let mut stack: Vec<(NodeId, NodeId, bool)> = vec![(other_id, root_new, false)];
        while let Some((src_id, dst_id, is_shadow)) = stack.pop() {
            let content_src = if is_shadow {
                src_id
            } else {
                other.content_target(src_id)
            };
            let children = other.children(content_src);
            let mut child_pairs = Vec::with_capacity(children.len());
            for c in children {
                let ic = self.alloc_imported_shallow(other, c, false);
                if is_shadow {
                    self.append_child(dst_id, ic);
                } else {
                    self.append_from_parser(dst_id, ic);
                }
                child_pairs.push((c, ic, false));
            }
            for pair in child_pairs.into_iter().rev() {
                stack.push(pair);
            }
            if !is_shadow
                && let Some(root) = other.shadow_root(src_id)
                && let Some(config) = other.shadow(root)
                && let Some(target) = self.attach_shadow(crate::ShadowRoot {
                    host: dst_id,
                    ..*config
                })
            {
                stack.push((root, target, true));
            }
        }
        root_new
    }

    /// Copies adopted constructable stylesheets from `src_root` in `other` onto
    /// `dst_root` in `self`, cloning each detached `<style>` node so the mirror
    /// document's `StyleSources::collect_at` sees the exact same rules.
    pub fn import_adopted_stylesheets(
        &mut self,
        other: &Document,
        src_root: NodeId,
        dst_root: NodeId,
    ) {
        let src_sheets = other.adopted_stylesheets(src_root);
        if src_sheets.is_empty() {
            return;
        }
        let mut dst_sheets = Vec::with_capacity(src_sheets.len());
        let mut ignored = HashMap::new();
        for &snid in src_sheets {
            let cloned = self.import_mirror_subtree(other, snid, &mut ignored);
            dst_sheets.push(cloned);
        }
        self.set_adopted_stylesheets(dst_root, dst_sheets);
    }

    fn alloc_mirror_shallow(
        &mut self,
        other: &Document,
        other_id: NodeId,
        map: &mut HashMap<NodeId, NodeId>,
    ) -> NodeId {
        let new_id = self.alloc_imported_shallow(other, other_id, true);
        map.insert(new_id, other_id);
        let node = &other.nodes[other_id.0];
        if let NodeKind::Element(el) = &node.kind
            && el.namespace == Namespace::Html
            && crate::valid_custom_element_name(&el.tag_name)
            && other.is_defined_element(other_id)
        {
            self.mark_defined_element_silent(new_id);
        }
        if let Some(surface) = other.canvas_surfaces.get(&other_id) {
            self.canvas_surfaces.insert(new_id, surface.clone());
        }
        if let Some(surface) = other.media_surfaces.get(&other_id) {
            let mut copy = surface.clone();
            copy.gpu_overlay = false;
            self.media_surfaces.insert(new_id, copy);
        }
        new_id
    }

    /// Deep-copies `other_id` into `self` for live visual mirroring, preserving
    /// live form-control state (`input_value`, `checked`, `selected`, `selection`),
    /// copying `canvas_surfaces` and `adopted_sheets`, and recording
    /// `mirror_node -> live_node` in `map`.
    pub fn import_mirror_subtree(
        &mut self,
        other: &Document,
        other_id: NodeId,
        map: &mut HashMap<NodeId, NodeId>,
    ) -> NodeId {
        let previous_suspend = self.suspend_textarea_sync;
        self.suspend_textarea_sync = true;
        let root_new = self.alloc_mirror_shallow(other, other_id, map);
        let mut stack: Vec<(NodeId, NodeId, bool)> = vec![(other_id, root_new, false)];
        let mut manual_shadows: Vec<NodeId> = Vec::new();
        while let Some((src_id, dst_id, is_shadow)) = stack.pop() {
            let content_src = if is_shadow {
                src_id
            } else {
                other.content_target(src_id)
            };
            let children = other.children(content_src);
            let mut child_pairs = Vec::with_capacity(children.len());
            for c in children {
                let ic = self.alloc_mirror_shallow(other, c, map);
                if is_shadow {
                    self.append_child(dst_id, ic);
                } else {
                    self.append_from_parser(dst_id, ic);
                }
                child_pairs.push((c, ic, false));
            }
            for pair in child_pairs.into_iter().rev() {
                stack.push(pair);
            }
            if !is_shadow
                && let Some(root) = other.shadow_root(src_id)
                && let Some(config) = other.shadow(root)
                && let Some(target) = self.attach_shadow(crate::ShadowRoot {
                    host: dst_id,
                    ..*config
                })
            {
                if config.manual {
                    manual_shadows.push(root);
                }
                map.insert(target, root);
                self.import_adopted_stylesheets(other, root, target);
                stack.push((root, target, true));
            }
        }
        if !manual_shadows.is_empty() && !other.components.manual.is_empty() {
            let mut live_to_mirror: HashMap<NodeId, NodeId> = HashMap::with_capacity(map.len());
            for (&m, &l) in map.iter() {
                live_to_mirror.insert(l, m);
            }
            for src_root in manual_shadows {
                for src_slot in other.descendants(src_root) {
                    if let Some(src_items) = other.components.manual.get(&src_slot)
                        && let Some(&dst_slot) = live_to_mirror.get(&src_slot)
                    {
                        let dst_items: Vec<NodeId> = src_items
                            .iter()
                            .filter_map(|l| live_to_mirror.get(l).copied())
                            .collect();
                        if !dst_items.is_empty() {
                            self.components.manual.insert(dst_slot, dst_items);
                        }
                    }
                }
            }
        }
        self.suspend_textarea_sync = previous_suspend;
        root_new
    }

    pub fn clone_node(&mut self, id: NodeId, deep: bool) -> NodeId {
        let mut ignored = Vec::new();
        self.clone_node_with_pairs(id, deep, &mut ignored)
    }

    pub fn clone_node_with_pairs(
        &mut self,
        id: NodeId,
        deep: bool,
        pairs: &mut Vec<(NodeId, NodeId)>,
    ) -> NodeId {
        let copy = self.clone_shallow(id);
        pairs.push((id, copy));
        if deep {
            let mut stack = vec![(id, copy)];
            while let Some((source, target)) = stack.pop() {
                if let Some(shadow) = self.shadow_root(source)
                    && let Some(config) = self.shadow(shadow).copied().filter(|s| s.clonable)
                    && let Some(cloned) = self.attach_shadow(crate::ShadowRoot {
                        host: target,
                        ..config
                    })
                {
                    pairs.push((shadow, cloned));
                    stack.push((shadow, cloned));
                }
                for child in self.children(self.content_target(source)) {
                    let cloned = self.clone_shallow(child);
                    pairs.push((child, cloned));
                    self.append_from_parser(target, cloned);
                    stack.push((child, cloned));
                }
            }
            if matches!(self.nodes[copy.0].kind, NodeKind::Document) {
                self.set_subtree_owner_doc(copy, copy);
            }
        }
        copy
    }

    /// WHATWG DOM §4.4 `Node.prototype.isEqualNode(otherNode)`.
    pub fn is_equal_node(&self, a: NodeId, b: NodeId) -> bool {
        if a == b {
            return true;
        }
        let mut stack = vec![(a, b)];
        while let Some((na, nb)) = stack.pop() {
            if na == nb {
                continue;
            }
            let same_kind = match (&self.nodes[na.0].kind, &self.nodes[nb.0].kind) {
                (NodeKind::Document, NodeKind::Document) => true,
                (NodeKind::DocumentFragment, NodeKind::DocumentFragment) => {
                    self.shadow(na).is_some() == self.shadow(nb).is_some()
                }
                (NodeKind::Doctype(d1), NodeKind::Doctype(d2)) => {
                    d1.name == d2.name && d1.public_id == d2.public_id && d1.system_id == d2.system_id
                }
                (NodeKind::Text(t1), NodeKind::Text(t2)) => {
                    self.is_cdata(na) == self.is_cdata(nb) && t1 == t2
                }
                (NodeKind::Comment(c1), NodeKind::Comment(c2)) => {
                    self.pi_target(na) == self.pi_target(nb) && c1 == c2
                }
                (NodeKind::Element(e1), NodeKind::Element(e2)) => {
                    e1.namespace == e2.namespace
                        && e1.namespace_uri == e2.namespace_uri
                        && e1.prefix() == e2.prefix()
                        && e1.local_name() == e2.local_name()
                        && e1.attributes.len() == e2.attributes.len()
                        && (0..e1.attributes.len()).all(|i1| {
                            (0..e2.attributes.len()).any(|i2| {
                                e1.attr_namespace(i1) == e2.attr_namespace(i2)
                                    && e1.attr_local_name(i1) == e2.attr_local_name(i2)
                                    && e1.attributes[i1].1 == e2.attributes[i2].1
                            })
                        })
                }
                _ => false,
            };
            if !same_kind {
                return false;
            }
            let ca = self.children(na);
            let cb = self.children(nb);
            if ca.len() != cb.len() {
                return false;
            }
            for (c1, c2) in ca.into_iter().zip(cb) {
                stack.push((c1, c2));
            }
        }
        true
    }

    fn clone_shallow(&mut self, id: NodeId) -> NodeId {
        let owner = self.nodes[id.0].owner_doc;
        let is_cdata = self.is_cdata(id);
        let pi_target = self.pi_target(id).map(str::to_owned);
        let doc_meta = self.doc_meta.get(&id).cloned();
        let kind = self.nodes[id.0].kind.clone();
        let new_id = match kind {
            NodeKind::Element(el) => self.alloc_element(el.for_clone()),
            NodeKind::Text(t) => {
                if is_cdata {
                    self.create_cdata_section(&t)
                } else {
                    self.create_text(&t)
                }
            }
            NodeKind::Comment(c) => {
                if let Some(target) = pi_target {
                    self.create_processing_instruction(&target, &c)
                } else {
                    self.create_comment(&c)
                }
            }
            NodeKind::Doctype(dt) => self.alloc_node(NodeKind::Doctype(dt)),
            NodeKind::Document => {
                let d = self.alloc_node(NodeKind::Document);
                if let Some(meta) = doc_meta {
                    self.doc_meta.insert(d, meta);
                }
                // Every cloned document is detached from a browsing context, so
                // scripting is off in it (Chrome 159).
                self.set_scripting_off(d);
                return d;
            }
            NodeKind::DocumentFragment => self.create_fragment(),
        };
        self.nodes[new_id.0].owner_doc = owner;
        new_id
    }

    fn serialize_node(&self, node: NodeId, out: &mut String) {
        self.serialize_node_depth(node, out, 0, false, &[], false);
    }
    fn serialize_children(
        &self,
        node: NodeId,
        out: &mut String,
        depth: usize,
        serializable: bool,
        roots: &[NodeId],
        xml: bool,
    ) {
        if depth > 512 {
            return;
        }
        if xml {
            let mut scope = XmlNsScope::default();
            self.serialize_xml_children(node, out, depth, &mut scope);
            return;
        }
        if !xml
            && (serializable || !roots.is_empty())
            && let Some(root) = self.shadow_root(node)
            && let Some(info) = self.shadow(root)
            && (info.serializable && serializable || roots.contains(&root))
        {
            out.push_str("<template shadowrootmode=\"");
            out.push_str(if info.closed { "closed" } else { "open" });
            out.push('"');
            for (flag, name) in [
                (info.delegates_focus, "shadowrootdelegatesfocus"),
                (info.serializable, "shadowrootserializable"),
                (info.clonable, "shadowrootclonable"),
            ] {
                if flag {
                    out.push(' ');
                    out.push_str(name);
                    out.push_str("=\"\"");
                }
            }
            if info.manual {
                out.push_str(" shadowrootslotassignment=\"manual\"");
            }
            out.push('>');
            self.serialize_children(root, out, depth + 1, serializable, roots, xml);
            out.push_str("</template>");
        }
        for child in self.children(self.content_target(node)) {
            self.serialize_node_depth(child, out, depth + 1, serializable, roots, xml)
        }
    }
    fn serialize_node_depth(
        &self,
        node: NodeId,
        out: &mut String,
        depth: usize,
        serializable: bool,
        roots: &[NodeId],
        xml: bool,
    ) {
        if depth > 512 {
            return;
        }
        if xml {
            let mut scope = XmlNsScope::default();
            self.serialize_xml_node(node, out, depth, &mut scope);
            return;
        }
        let Some(n) = self.nodes.get(node.0) else {
            return;
        };
        match &n.kind {
            NodeKind::Document | NodeKind::DocumentFragment => {
                self.serialize_children(node, out, depth, serializable, roots, xml);
            }
            NodeKind::Doctype(dt) => {
                out.push_str("<!DOCTYPE ");
                out.push_str(&dt.name);
                out.push('>');
            }
            NodeKind::Comment(c) => {
                if let Some(target) = self.pi_target(node) {
                    out.push_str("<?");
                    out.push_str(target);
                    // Chrome 159 serializes even an empty instruction with a
                    // space before the data (`<?a ?>`).
                    out.push(' ');
                    out.push_str(c);
                    out.push_str("?>");
                } else {
                    out.push_str("<!--");
                    out.push_str(c);
                    out.push_str("-->");
                }
            }
            NodeKind::Text(t) => {
                if self.is_cdata(node) {
                    out.push_str("<![CDATA[");
                    out.push_str(t);
                    out.push_str("]]>");
                } else if !xml && self.literal_text_parent(node) {
                    out.push_str(t);
                } else if xml {
                    escape_text_xml(t, out);
                } else {
                    escape_text(t, out);
                }
            }
            NodeKind::Element(el) => {
                // The lookup key is lowercase, but SVG names such as
                // `foreignObject` retain their canonical spelling in HTML.
                let name = if el.namespace == Namespace::Svg {
                    el.local_name()
                } else {
                    &el.tag_name
                };
                out.push('<');
                out.push_str(name);
                for (k, v) in &el.attributes {
                    out.push(' ');
                    out.push_str(k);
                    out.push_str("=\"");
                    if xml {
                        escape_attribute_xml(v, out);
                    } else {
                        escape_attribute(v, out);
                    }
                    out.push('"');
                }
                if !xml
                    && el.namespace == Namespace::Html
                    && is_void_element(&el.tag_name)
                {
                    out.push('>');
                    return;
                }
                if xml {
                    let has_children = n.first_child.is_some();
                    if el.namespace_uri.as_deref() == Some(HTML_NAMESPACE_URI) {
                        if !has_children && is_void_element(&el.tag_name) {
                            out.push_str(" />");
                            return;
                        }
                    } else if !has_children {
                        out.push_str("/>");
                        return;
                    }
                }
                out.push('>');
                if !xml
                    && el.namespace == Namespace::Html
                    && crate::tokenizer::raw_text_element(&el.tag_name)
                {
                    out.push_str(&self.text_content(node));
                } else {
                    self.serialize_children(node, out, depth, serializable, roots, xml);
                }
                out.push_str("</");
                out.push_str(name);
                out.push('>');
            }
        }
    }

    fn serialize_xml_children(
        &self,
        node: NodeId,
        out: &mut String,
        depth: usize,
        scope: &mut XmlNsScope,
    ) {
        if depth > 512 {
            return;
        }
        for child in self.children(self.content_target(node)) {
            self.serialize_xml_node(child, out, depth + 1, scope);
        }
    }

    fn serialize_xml_node(
        &self,
        node: NodeId,
        out: &mut String,
        depth: usize,
        scope: &mut XmlNsScope,
    ) {
        if depth > 512 {
            return;
        }
        let Some(n) = self.nodes.get(node.0) else {
            return;
        };
        match &n.kind {
            NodeKind::Document | NodeKind::DocumentFragment => {
                self.serialize_xml_children(node, out, depth, scope);
            }
            NodeKind::Doctype(dt) => {
                out.push_str("<!DOCTYPE ");
                out.push_str(&dt.name);
                out.push('>');
            }
            NodeKind::Comment(c) => {
                if let Some(target) = self.pi_target(node) {
                    out.push_str("<?");
                    out.push_str(target);
                    out.push(' ');
                    out.push_str(c);
                    out.push_str("?>");
                } else {
                    out.push_str("<!--");
                    out.push_str(c);
                    out.push_str("-->");
                }
            }
            NodeKind::Text(t) => {
                if self.is_cdata(node) {
                    out.push_str("<![CDATA[");
                    out.push_str(t);
                    out.push_str("]]>");
                } else {
                    escape_text_xml(t, out);
                }
            }
            NodeKind::Element(el) => {
                let mut child_scope = scope.clone();
                let ns_uri = el.namespace_uri.as_deref().filter(|uri| !uri.is_empty());
                let mut explicit_default: Option<Option<String>> = None;
                let mut explicit_prefixes: Vec<String> = Vec::new();
                let mut literal_prefixes: Vec<String> = Vec::new();
                for (index, (k, v)) in el.attributes.iter().enumerate() {
                    let is_xmlns_attr = el
                        .attr_ns
                        .get(index)
                        .and_then(|ns| ns.as_deref())
                        == Some(XMLNS_NAMESPACE_URI);
                    if k == "xmlns" {
                        if is_xmlns_attr || ns_uri == Some(v.as_str()) {
                            // An XMLNS declaration or a null-namespace attribute
                            // equal to the element's namespace already declares
                            // the default: do not emit a duplicate (Chrome 159).
                            explicit_default = Some(if v.is_empty() { None } else { Some(v.clone()) });
                        } else {
                            literal_prefixes.push(String::from("xmlns"));
                        }
                    } else if let Some(prefix) = k.strip_prefix("xmlns:") {
                        if is_xmlns_attr {
                            explicit_prefixes.push(prefix.to_owned());
                            child_scope.bind(prefix, v);
                        } else {
                            literal_prefixes.push(prefix.to_owned());
                        }
                    }
                }
                let (own_prefix, local_name) = if el.has_prefix {
                    el.qualified_name
                        .split_once(':')
                        .map(|(prefix, local)| (Some(prefix), local))
                        .unwrap_or((None, el.local_name()))
                } else {
                    (None, el.local_name())
                };
                let effective_default = if explicit_default.is_some() {
                    explicit_default.clone().unwrap_or(None)
                } else {
                    child_scope.default.clone()
                };
                let mut declarations: Vec<String> = Vec::new();
                let name = match ns_uri {
                    None => {
                        if explicit_default.is_none() && child_scope.default.is_some() {
                            declarations.push(String::from("xmlns=\"\""));
                            child_scope.default = None;
                        }
                        local_name.to_owned()
                    }
                    Some(uri) => {
                        if effective_default.as_deref() == Some(uri) {
                            local_name.to_owned()
                        } else if let Some(prefix) =
                            child_scope.prefix_for(uri).map(str::to_owned)
                        {
                            format!("{prefix}:{local_name}")
                        } else if let Some(prefix) = own_prefix {
                            let emitted = if literal_prefixes.iter().any(|seen| seen == prefix) {
                                let mut candidate = String::new();
                                for number in 1usize.. {
                                    let name = format!("ns{number}");
                                    if !literal_prefixes.iter().any(|seen| seen == &name)
                                        && child_scope
                                            .prefixes
                                            .iter()
                                            .all(|(bound, _)| bound != &name)
                                    {
                                        candidate = name;
                                        break;
                                    }
                                }
                                candidate
                            } else {
                                prefix.to_owned()
                            };
                            if !explicit_prefixes.iter().any(|seen| seen == &emitted) {
                                declarations.push(format!(
                                    "xmlns:{emitted}=\"{}\"",
                                    xml_escape_attribute(uri)
                                ));
                            }
                            child_scope.bind(&emitted, uri);
                            format!("{emitted}:{local_name}")
                        } else {
                            if explicit_default.is_none() {
                                declarations.push(format!(
                                    "xmlns=\"{}\"",
                                    xml_escape_attribute(uri)
                                ));
                            }
                            child_scope.default = Some(uri.to_owned());
                            local_name.to_owned()
                        }
                    }
                };
                if let Some(default) = explicit_default {
                    child_scope.default = default;
                }
                out.push('<');
                out.push_str(&name);
                for declaration in &declarations {
                    out.push(' ');
                    out.push_str(declaration);
                }
                for (k, v) in &el.attributes {
                    out.push(' ');
                    out.push_str(k);
                    out.push_str("=\"");
                    escape_attribute_xml(v, out);
                    out.push('"');
                }
                let has_children = self
                    .nodes
                    .get(self.content_target(node).0)
                    .is_some_and(|target| target.first_child.is_some());
                if el.namespace_uri.as_deref() == Some(HTML_NAMESPACE_URI) {
                    if !has_children && is_void_element(&el.tag_name) {
                        out.push_str(" />");
                        return;
                    }
                } else if !has_children {
                    out.push_str("/>");
                    return;
                }
                out.push('>');
                self.serialize_xml_children(node, out, depth, &mut child_scope);
                out.push_str("</");
                out.push_str(&name);
                out.push('>');
            }
        }
    }
}

#[derive(Default, Clone)]
struct XmlNsScope {
    default: Option<String>,
    prefixes: Vec<(String, String)>,
}

impl XmlNsScope {
    fn prefix_for(&self, uri: &str) -> Option<&str> {
        self.prefixes
            .iter()
            .rev()
            .find(|(_, bound)| bound == uri)
            .map(|(prefix, _)| prefix.as_str())
    }

    fn bind(&mut self, prefix: &str, uri: &str) {
        self.prefixes.retain(|(bound, _)| bound != prefix);
        self.prefixes.push((prefix.to_owned(), uri.to_owned()));
    }
}

/// Text of an HTML serialization: `&`, `<`, `>` and the no-break space,
/// which Chrome 159 writes as `&nbsp;`.
fn escape_text(text: &str, out: &mut String) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            _ => out.push(ch),
        }
    }
}

/// An attribute value escapes the quote as well; `<` and `>` too (Chrome 159).
fn escape_attribute(text: &str, out: &mut String) {
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("&quot;"),
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            _ => out.push(ch),
        }
    }
}

/// XML serialization keeps U+00A0 literal and escapes `"` only in attribute
/// values (Chrome 159).
fn escape_text_xml(text: &str, out: &mut String) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
}

fn escape_attribute_xml(text: &str, out: &mut String) {
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("&quot;"),
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\t' => out.push_str("&#9;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            _ => out.push(ch),
        }
    }
}

/// Escapes an XML attribute value (used for namespace declarations too).
pub fn xml_escape_attribute(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    escape_attribute_xml(text, &mut out);
    out
}

/// HTML void elements, the obsolete `basefont`, `bgsound`, `frame` and
/// `keygen` included: they never hold content.
pub fn is_void_element(tag: &str) -> bool {
    matches!(
        tag,
        "area"
            | "base"
            | "basefont"
            | "bgsound"
            | "br"
            | "col"
            | "embed"
            | "frame"
            | "hr"
            | "img"
            | "input"
            | "keygen"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}
