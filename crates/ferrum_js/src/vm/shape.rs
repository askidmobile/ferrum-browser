//! Explicit shapes (hidden classes) with a shared key -> slot layout.
//!
//! Every ordinary object carries a shape id in its `Slots` store. A shape
//! describes one exact key insertion sequence: the layout table maps each
//! own key to the slot index it occupies in every object of that shape, so
//! property lookup is a hash probe instead of a linear scan over key strings.
//! Shapes are immutable once published; appending a key resolves through the
//! per-shape transition cache, so equivalent key chains collapse into one
//! shared shape (slot positions included).
use crate::value::fxhash::{fx_hash_map, FxHashMap};
use crate::value::JsString;

/// Shape id of the empty layout every fresh ordinary object starts at.
/// Referenced by the chain/layout invariant tests; consumed outside tests
/// once prototype shapes land.
#[allow(dead_code)]
pub(crate) const ROOT_SHAPE: u32 = 1;
/// Upper bound on created transitions (kept from the previous shared map).
pub(crate) const MAX_SHAPES: u32 = 65_536;

pub(crate) struct Shape {
    // `parent`/`key` anchor the transition chain itself. The layout table is
    // what lookups use, but chain entries keep the structure inspectable
    // (asserted by tests; consumed by prototype shapes in a later step).
    #[allow(dead_code)]
    /// Parent shape id; `0` only for the root placeholder and [`ROOT_SHAPE`].
    pub(super) parent: u32,
    #[allow(dead_code)]
    /// Key added by this shape relative to `parent` (empty for the root).
    /// Occupies `slot` in the property vector of every object of this shape.
    pub(super) key: JsString,
    /// Number of own keys (== `layout.len()`).
    pub(super) size: u32,
    /// Full own key -> slot index layout. Never mutated after publication.
    pub(super) layout: FxHashMap<JsString, u32>,
    /// Transition cache: appended key -> child shape id.
    pub(super) transitions: FxHashMap<JsString, u32>,
}

impl Shape {
    pub(super) fn root() -> Self {
        Self {
            parent: 0,
            key: JsString::from(""),
            size: 0,
            layout: fx_hash_map(),
            transitions: fx_hash_map(),
        }
    }
}
