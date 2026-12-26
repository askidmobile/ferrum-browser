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
}

pub(super) const MAX_RELATIONAL: usize = 512;

/// Only a changed relational test can make an otherwise unchanged ancestor
/// match differently. The feature mask is solely a cheap negative test.
/// No hash collisions can authorize reuse.
pub(super) struct Relation {
    anchor: Filter,
    selectors: Arc<[RelativeSelector]>,
}
impl Relation {
    pub(super) fn anchor_filter(&self) -> Filter {
        self.anchor
    }

    pub(super) fn crosses_siblings(&self) -> bool {
        self.selectors.iter().any(|s| {
            matches!(
                s.leading,
                Combinator::NextSibling | Combinator::SubsequentSibling
            )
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
                if out.len() > MAX_RELATIONAL {
                    return;
                }
                match pseudo {
                    Has(selectors) => out.push(Self {
                        anchor: Filter {
                            subject: local,
                            ancestors: Mask::default(),
                        },
                        selectors: Arc::clone(selectors),
                    }),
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
