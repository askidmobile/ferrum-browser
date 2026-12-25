//! Fast rejection of selectors which require missing features. A collision
//! only costs an extra selector match. The definitive test is still scoped.
use crate::selector::{
    Combinator, ComplexSelector, CompoundSelector, InteractionState, RelativeSelector, Scope,
};
use ferrum_html::ElementData;
use ferrum_html::{Document, NodeId};
use std::sync::Arc;

type Mask = u128;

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
    1 << (hash >> 25)
}

fn compound(part: &CompoundSelector) -> Mask {
    let mut result = 0;
    if let Some(tag) = &part.tag {
        result |= bit(1, tag);
    }
    if let Some(id) = &part.id {
        result |= bit(2, id);
    }
    for class in &part.classes {
        result |= bit(3, class);
    }
    for attr in &part.attrs {
        result |= bit(4, &attr.name);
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
    pub(super) fn crosses_siblings(&self) -> bool {
        self.selectors.iter().any(|s| {
            matches!(
                s.leading,
                Combinator::NextSibling | Combinator::SubsequentSibling
            )
        })
    }

    pub(super) fn collect(selector: &ComplexSelector, out: &mut Vec<Self>) {
        Self::visit(selector, 0, out);
    }

    fn visit(selector: &ComplexSelector, outer: Mask, out: &mut Vec<Self>) {
        use crate::selector::PseudoClass::*;
        for (i, part) in selector.parts.iter().enumerate() {
            let local = compound(part)
                | if i + 1 == selector.parts.len() {
                    outer
                } else {
                    0
                };
            for pseudo in &part.pseudos {
                if out.len() > MAX_RELATIONAL {
                    return;
                }
                match pseudo {
                    Has(selectors) => out.push(Self {
                        anchor: Filter {
                            subject: local,
                            ancestors: 0,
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
            ancestors: 0,
        }
    }

    pub(super) fn selector(selector: &ComplexSelector) -> Self {
        let Some((last, left)) = selector.parts.split_last() else {
            return Self::default();
        };
        let subject = compound(last);
        let mut ancestors = 0;
        for (part, combinator) in left.iter().zip(&selector.combinators) {
            // A sibling is not necessarily an ancestor. Pseudo-class
            // arguments may be negative or alternatives. Ignore them.
            if matches!(combinator, Combinator::Child | Combinator::Descendant) {
                ancestors |= compound(part);
            }
        }
        Self { subject, ancestors }
    }
    pub(super) fn element(parent: Self, el: &ElementData) -> Self {
        let mut subject = bit(1, &el.tag_name);
        if let Some(id) = &el.id {
            subject |= bit(2, id);
        }
        for class in &el.classes {
            subject |= bit(3, class);
        }
        for (key, _) in &el.attributes {
            subject |= bit(4, key);
        }
        Self {
            subject,
            ancestors: parent.ancestors | parent.subject,
        }
    }
    pub(super) fn unrestricted() -> Self {
        Self {
            subject: Mask::MAX,
            ancestors: Mask::MAX,
        }
    }
    #[inline]
    pub(super) fn permits(self, required: Self) -> bool {
        (required.subject & !self.subject) | (required.ancestors & !self.ancestors) == 0
    }
}
