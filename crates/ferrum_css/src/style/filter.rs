//! Fast rejection of selectors which require missing features. A collision
//! only costs an extra selector match. The definitive test is still scoped.
use crate::selector::{
    Combinator, ComplexSelector, CompoundSelector, InteractionState, RelativeSelector, Scope,
};
use ferrum_html::ElementData;
use ferrum_html::{Document, NodeId};
use std::sync::Arc;

/// 256-bit feature bloom for one element/subject or one selector requirement.
/// Wider than a single `u128` so the ancestor union of a deep element does not
/// saturate and let unrelated compounds through.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Mask([u64; 4]);

impl Default for Mask {
    fn default() -> Self {
        Self([0; 4])
    }
}

impl Mask {
    #[inline]
    fn insert(&mut self, index: usize) {
        self.0[index >> 6] |= 1u64 << (index & 63);
    }
    #[inline]
    fn union(self, other: Self) -> Self {
        Self([
            self.0[0] | other.0[0],
            self.0[1] | other.0[1],
            self.0[2] | other.0[2],
            self.0[3] | other.0[3],
        ])
    }
    #[inline]
    fn subset_of(self, have: Self) -> bool {
        // A requirement bit missing from `have` is a definitive no-match;
        // hash collisions only keep a candidate alive for the scoped match.
        let missing = [
            self.0[0] & !have.0[0],
            self.0[1] & !have.0[1],
            self.0[2] & !have.0[2],
            self.0[3] & !have.0[3],
        ];
        (missing[0] | missing[1] | missing[2] | missing[3]) == 0
    }
}

const MAX_MASK: Mask = Mask([u64::MAX; 4]);

#[derive(Clone, Copy, Default)]
pub(super) struct Filter {
    subject: Mask,
    ancestors: Mask,
}

fn bit(kind: u32, name: &str) -> Mask {
    let mut hash = kind;
    for b in name.bytes() {
        hash = (hash ^ u32::from(b.to_ascii_lowercase())).wrapping_mul(16777619);
    }
    // Final avalanche: the top byte of an unfinished FNV-1a step still
    // correlates with the tail bytes of the name.
    hash ^= hash >> 16;
    hash = hash.wrapping_mul(0x7feb_352d);
    hash ^= hash >> 15;
    let mut mask = Mask::default();
    mask.insert((hash >> 24) as usize & 0xff);
    mask
}

fn compound(part: &CompoundSelector) -> Mask {
    let mut result = Mask::default();
    if let Some(tag) = &part.tag {
        result = result.union(bit(1, tag));
    }
    if let Some(id) = &part.id {
        result = result.union(bit(2, id));
    }
    for class in &part.classes {
        result = result.union(bit(3, class));
    }
    for attr in &part.attrs {
        result = result.union(bit(4, &attr.name));
    }
    result
}

/// Compact dynamic bitset of `:has()` relation match outcomes per cached element.
/// Uses zero heap allocation when no `:has()` rules are active in the stylesheet.
#[derive(Default, Clone, PartialEq, Eq)]
pub(super) struct RelationBits(Vec<u64>);

impl RelationBits {
    #[inline]
    fn set(&mut self, idx: usize) {
        let word = idx >> 6;
        if word >= self.0.len() {
            self.0.resize(word + 1, 0);
        }
        self.0[word] |= 1u64 << (idx & 63);
    }

    /// True when the first `bits` outcomes of two relation sets agree. An
    /// append-only sheet keeps existing relations as a prefix of the rebuilt
    /// list, so comparing the prefix detects a DOM flip that happened before
    /// the reindex replaced cached relation bits.
    pub(super) fn same_prefix(&self, other: &Self, bits: usize) -> bool {
        let full = bits / 64;
        for i in 0..full {
            let a = self.0.get(i).copied().unwrap_or(0);
            let b = other.0.get(i).copied().unwrap_or(0);
            if a != b {
                return false;
            }
        }
        let rem = bits % 64;
        if rem != 0 {
            let mask = (1u64 << rem) - 1;
            let a = self.0.get(full).copied().unwrap_or(0) & mask;
            let b = other.0.get(full).copied().unwrap_or(0) & mask;
            if a != b {
                return false;
            }
        }
        true
    }
}

pub(super) const MAX_RELATIONAL: usize = 512;

/// Only a changed relational test can make an otherwise unchanged ancestor
/// match differently. The feature mask is solely a cheap negative test.
/// No hash collisions can authorize reuse.
pub(super) struct Relation {
    anchor: Filter,
    selectors: Arc<[RelativeSelector]>,
    /// Any sibling combinator in the argument, including ones nested inside
    /// `:is()`/`:where()`/`:not()` or a longer chain. A sibling test below the
    /// anchor can depend on children or following siblings that the leading
    /// combinator alone does not describe.
    sibling_inside: bool,
    /// The argument walks descendants, carries a nested selector list that
    /// does, or tests ancestor-dependent pseudo-classes (`:lang()`, `:dir()`).
    /// Such a relation can depend on anchors below a changed ancestor or on
    /// ancestor attributes outside the changed node's ancestor chain, so
    /// attribute-only deltas must fall back to `prepare`.
    descendant_anchors: bool,
}
impl Relation {
    pub(super) fn anchor_filter(&self) -> Filter {
        self.anchor
    }

    pub(super) fn crosses_siblings(&self) -> bool {
        self.sibling_inside
    }

    /// True when a change to an ancestor can alter this relation for anchors
    /// in its subtree (`:has(> :is(.theme .target))`).
    pub(super) fn has_descendant_anchors(&self) -> bool {
        self.descendant_anchors
    }

    fn complex_has_sibling(selector: &ComplexSelector) -> bool {
        selector
            .combinators
            .iter()
            .any(|c| matches!(c, Combinator::NextSibling | Combinator::SubsequentSibling))
            || selector
                .parts
                .iter()
                .any(|part| part.pseudos.iter().any(Self::pseudo_has_sibling))
    }

    fn pseudo_has_sibling(pseudo: &crate::selector::PseudoClass) -> bool {
        use crate::selector::PseudoClass::*;
        match pseudo {
            Is(list) | Where(list) | Not(list) | Host(list) | HostContext(list) | Slotted(list) => {
                list.iter().any(Self::complex_has_sibling)
            }
            Has(rel) => rel.iter().any(|r| {
                matches!(
                    r.leading,
                    Combinator::NextSibling | Combinator::SubsequentSibling
                ) || Self::complex_has_sibling(&r.selector)
            }),
            _ => false,
        }
    }

    /// Ancestor-dependent pseudo-classes resolve attributes (`lang`, `dir`,
    /// including `dir=auto` behavior) along the ancestor chain, which the
    /// changed node's own ancestor set does not cover when the test runs on a
    /// descendant inside `:has(...)`.
    fn pseudo_uses_ancestor_attrs(pseudo: &crate::selector::PseudoClass) -> bool {
        use crate::selector::PseudoClass::*;
        match pseudo {
            Dir(_) | Lang(_) => true,
            Is(list) | Where(list) | Not(list) | Host(list) | HostContext(list) | Slotted(list) => {
                list.iter().any(Self::complex_uses_ancestor_attrs)
            }
            Has(rel) => rel.iter().any(|r| Self::complex_uses_ancestor_attrs(&r.selector)),
            _ => false,
        }
    }

    fn complex_uses_ancestor_attrs(selector: &ComplexSelector) -> bool {
        selector
            .parts
            .iter()
            .any(|part| part.pseudos.iter().any(Self::pseudo_uses_ancestor_attrs))
    }

    fn complex_is_nested(selector: &ComplexSelector) -> bool {
        use crate::selector::PseudoClass::*;
        if selector.parts.len() > 1 || Self::complex_uses_ancestor_attrs(selector) {
            return true;
        }
        selector.parts.iter().any(|part| {
            part.pseudos.iter().any(|pseudo| match pseudo {
                Is(list) | Where(list) | Not(list) => {
                    list.iter().any(|sub| Self::complex_is_nested(sub))
                }
                Has(_)
                | Host(_)
                | HostContext(_)
                | Slotted(_)
                | Part(_)
                | Unknown(_) => true,
                _ => false,
            })
        })
    }

    pub(super) fn collect(selector: &ComplexSelector, out: &mut Vec<Self>) {
        Self::visit(selector, Mask::default(), out);
    }

    fn visit(selector: &ComplexSelector, outer: Mask, out: &mut Vec<Self>) {
        use crate::selector::PseudoClass::*;
        for (i, part) in selector.parts.iter().enumerate() {
            let local = compound(part).union(if i + 1 == selector.parts.len() {
                outer
            } else {
                Mask::default()
            });
            for pseudo in &part.pseudos {
                // One entry past the limit is kept as an overflow sentinel:
                // `compute_inner` checks `relational.len() > MAX_RELATIONAL`
                // and falls back to a full pass. Callers must not evaluate
                // relation bits on such an overflowing list.
                if out.len() > MAX_RELATIONAL {
                    return;
                }
                match pseudo {
                    Has(selectors) => {
                        let sibling_inside = selectors.iter().any(|s| {
                            matches!(
                                s.leading,
                                Combinator::NextSibling | Combinator::SubsequentSibling
                            ) || Self::complex_has_sibling(&s.selector)
                        });
                        let descendant_anchors = selectors
                            .iter()
                            .any(|s| Self::complex_is_nested(&s.selector));
                        out.push(Self {
                            anchor: Filter {
                                subject: local,
                                ancestors: Mask::default(),
                            },
                            selectors: Arc::clone(selectors),
                            sibling_inside,
                            descendant_anchors,
                        });
                    }
                    Where(list) | Is(list) | Not(list) => {
                        for sub in list {
                            Self::visit(sub, local, out);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    pub(super) fn evaluate(
        all: &[Self],
        doc: &Document,
        id: NodeId,
        interaction: &InteractionState,
    ) -> RelationBits {
        // Overflowing lists (`> MAX_RELATIONAL`) are handled by a full pass
        // and must not be evaluated here.
        debug_assert!(all.len() <= MAX_RELATIONAL);
        let anchor = Filter::element(Filter::default(), doc.as_element(id).unwrap());
        let mut matches = RelationBits::default();
        for (i, r) in all.iter().enumerate() {
            if anchor.permits(r.anchor)
                && r.selectors
                    .iter()
                    .any(|s| s.matches(doc, id, interaction, Scope::default()))
            {
                matches.set(i);
            }
        }
        matches
    }
}

impl Filter {
    /// Filter for a single compound selector (no ancestor requirements),
    /// without cloning the compound into a temporary `ComplexSelector`.
    pub(super) fn from_compound(part: &CompoundSelector) -> Self {
        Self {
            subject: compound(part),
            ancestors: Mask::default(),
        }
    }

    pub(super) fn selector(selector: &ComplexSelector) -> Self {
        let Some((last, left)) = selector.parts.split_last() else {
            return Self::default();
        };
        let subject = compound(last);
        let mut ancestors = Mask::default();
        for (part, combinator) in left.iter().zip(&selector.combinators) {
            // A sibling is not necessarily an ancestor. Pseudo-class
            // arguments may be negative or alternatives. Ignore them.
            if matches!(combinator, Combinator::Child | Combinator::Descendant) {
                ancestors = ancestors.union(compound(part));
            }
        }
        Self { subject, ancestors }
    }
    pub(super) fn element(parent: Self, el: &ElementData) -> Self {
        let mut subject = bit(1, &el.tag_name);
        if let Some(id) = &el.id {
            subject = subject.union(bit(2, id));
        }
        for class in &el.classes {
            subject = subject.union(bit(3, class));
        }
        for (key, _) in &el.attributes {
            subject = subject.union(bit(4, key));
        }
        Self {
            subject,
            ancestors: parent.ancestors.union(parent.subject),
        }
    }
    pub(super) fn unrestricted() -> Self {
        Self {
            subject: MAX_MASK,
            ancestors: MAX_MASK,
        }
    }
    #[inline]
    pub(super) fn permits(self, required: Self) -> bool {
        required.subject.subset_of(self.subject) && required.ancestors.subset_of(self.ancestors)
    }
}
