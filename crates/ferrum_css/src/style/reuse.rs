//! Retain the unanimated cascade, separately from the sampled styles seen
//! by script and layout. No global keys or pointers into a previous document.
use super::{
    Buckets, IndexedRule, RuleIndex, adjust_box, compute_element_style_with_index,
    compute_element_style_with_lookup, compute_node, flat_parent, parallel,
    filter::{Filter, MAX_RELATIONAL, Relation, RelationBits},
    ua_stylesheet,
};
use crate::variables::{CustomProperties, name_hash};
use crate::selector::{
    Combinator, ComplexSelector, CompoundSelector, PseudoClass, matches_scoped,
};
use crate::{
    ComputedStyle, Display, FloatMode, InteractionState, LengthVal, MediaViewport, Stylesheet,
};
use ferrum_html::{Document, ElementData, Namespace, NodeId, NodeKind};
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::Arc,
};

/// Case-insensitive ASCII substring check without allocating a lowercased copy.
fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    !n.is_empty() && n.len() <= h.len() && h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

impl Stylesheet {
    /// Limited scopes bind :scope at match time. Their roots and limits live
    /// outside the rule body, but both affect every descendant it can match.
    pub(super) fn scope_selectors(&self) -> impl Iterator<Item = &ComplexSelector> {
        self.scope_limits.iter().flat_map(|scope| scope.roots.iter().chain(&scope.stops))
    }

    /// The tab must schedule hover processing even if the only :hover occurs
    /// in a scope selector or a nested selector function.
    pub fn uses_hover(&self) -> bool {
        self.scope_selectors()
            .chain(self.rules.iter().flat_map(|rule| &rule.selectors))
            .any(HoverIndex::complex_has_hover)
    }
}

#[derive(Default)]
struct HoverIndex {
    any_hover: bool,
    has_hover: bool,
    /// `:host(:hover) ...` or `:host(:hover) { --var: ... }` affecting shadow descendants.
    host_descendant_hover: bool,
    /// `:host-context(...:hover...)` affecting shadow hosts (and possibly their shadow trees).
    host_context_hover: bool,
    /// `slot:hover::slotted(...)` affecting slotted light-DOM children.
    slot_hover: bool,
    /// `host:hover::part(...)` filters affecting exported shadow parts.
    part_hover: Vec<Filter>,
    /// Subject filters for compounds with `:hover` followed by `+` (next sibling).
    sibling_next: Vec<Filter>,
    /// Subject filters for compounds with `:hover` followed by `~` (or chained `+`).
    sibling_subsequent: Vec<Filter>,
    /// Sibling selectors that can change which descendants belong to a scope
    /// even when the sibling's own computed style does not change.
    sibling_subtree: Vec<Filter>,
    /// Subject filters for compounds with `:hover` that can affect descendants
    /// (via ` ` / `>` combinators or `--*` custom property declarations).
    ancestor_or_vars: Vec<Filter>,
}

impl HoverIndex {
    fn build(sheets: &[&Stylesheet], viewport: MediaViewport) -> Self {
        let mut idx = Self::default();
        let mut media = HashMap::new();
        for sheet in sheets {
            for sel in sheet.scope_selectors() {
                idx.visit_complex(sel, true, false);
            }
            for rule in &sheet.rules {
                if let Some(cond) = &rule.media_condition
                    && !*media
                        .entry(cond)
                        .or_insert_with(|| crate::parser::matches_media_query(cond, viewport))
                {
                    continue;
                }
                let declares_var = rule
                    .declarations
                    .iter()
                    .any(|d| d.property.starts_with("--"));
                for sel in &rule.selectors {
                    idx.visit_complex(sel, declares_var, false);
                }
            }
        }
        idx
    }

    fn compound_filter(part: &CompoundSelector) -> Filter {
        Filter::from_compound(part)
    }

    fn compound_has_hover(part: &CompoundSelector) -> bool {
        part.pseudos.iter().any(Self::pseudo_has_hover)
    }

    fn pseudo_has_hover(ps: &PseudoClass) -> bool {
        match ps {
            PseudoClass::Hover => true,
            PseudoClass::Not(list)
            | PseudoClass::Is(list)
            | PseudoClass::Where(list)
            | PseudoClass::Host(list)
            | PseudoClass::HostContext(list)
            | PseudoClass::Slotted(list) => list.iter().any(Self::complex_has_hover),
            PseudoClass::Has(rel) => rel.iter().any(|r| Self::complex_has_hover(&r.selector)),
            _ => false,
        }
    }

    fn complex_has_hover(sel: &ComplexSelector) -> bool {
        sel.parts.iter().any(Self::compound_has_hover)
    }

    fn push_unique(list: &mut Vec<Filter>, f: Filter) {
        if !list.iter().any(|e| {
            // Check exact subject match via mutual permits.
            e.permits(f) && f.permits(*e)
        }) {
            list.push(f);
        }
    }

    fn visit_complex(&mut self, sel: &ComplexSelector, affects_descendants: bool, in_host: bool) {
        for (i, part) in sel.parts.iter().enumerate() {
            let is_host = in_host || part.selects_host();
            for ps in &part.pseudos {
                match ps {
                    PseudoClass::Has(rel) => {
                        if rel.iter().any(|r| Self::complex_has_hover(&r.selector)) {
                            self.any_hover = true;
                            self.has_hover = true;
                        }
                    }
                    PseudoClass::HostContext(list) => {
                        if list.iter().any(Self::complex_has_hover) {
                            self.any_hover = true;
                            self.host_context_hover = true;
                        }
                        for sub in list {
                            self.visit_complex(sub, false, false);
                        }
                    }
                    PseudoClass::Host(list) => {
                        for sub in list {
                            self.visit_complex(sub, affects_descendants, true);
                        }
                    }
                    PseudoClass::Not(list)
                    | PseudoClass::Is(list)
                    | PseudoClass::Where(list)
                    | PseudoClass::Slotted(list) => {
                        for sub in list {
                            self.visit_complex(sub, affects_descendants, is_host);
                        }
                    }
                    _ => {}
                }
            }
            if !Self::compound_has_hover(part) {
                continue;
            }
            self.any_hover = true;
            let filter = Self::compound_filter(part);
            if part.projects_slot() {
                self.slot_hover = true;
            }
            if part.projects_part() {
                Self::push_unique(&mut self.part_hover, filter);
            }
            if i + 1 < sel.parts.len() {
                if affects_descendants && matches!(sel.combinators[i],
                    Combinator::NextSibling | Combinator::SubsequentSibling)
                {
                    Self::push_unique(&mut self.sibling_subtree, filter);
                }
                match sel.combinators[i] {
                    Combinator::NextSibling => {
                        let tail = &sel.combinators[i + 1..];
                        let spans_multiple = tail.iter().any(|c| {
                            matches!(c, Combinator::NextSibling | Combinator::SubsequentSibling)
                        });
                        if spans_multiple {
                            Self::push_unique(&mut self.sibling_subsequent, filter);
                        } else {
                            Self::push_unique(&mut self.sibling_next, filter);
                        }
                    }
                    Combinator::SubsequentSibling => {
                        Self::push_unique(&mut self.sibling_subsequent, filter);
                    }
                    Combinator::Child | Combinator::Descendant => {
                        if is_host {
                            self.host_descendant_hover = true;
                        } else {
                            Self::push_unique(&mut self.ancestor_or_vars, filter);
                        }
                    }
                }
            } else if affects_descendants {
                if is_host {
                    self.host_descendant_hover = true;
                } else {
                    Self::push_unique(&mut self.ancestor_or_vars, filter);
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShiftKind {
    None,
    Tail,
    Any,
}

const SIBLING_NEXT: u8 = 1 << 0;
const SIBLING_SUBSEQUENT: u8 = 1 << 1;

#[derive(Default)]
struct SiblingIndex {
    all_next: bool,
    all_subsequent: bool,
    next_lhs: Vec<Filter>,
    subsequent_lhs: Vec<Filter>,
    /// A `:has()` argument contains a sibling combinator somewhere in its
    /// nested chain: the anchor's match can then depend on its own previous
    /// siblings, which the leading-combinator `crosses_siblings` check misses.
    has_sibling_inside: bool,
    /// Subject filters for compounds matching by head-relative position
    /// (`:first-child`, `:nth-child`, `:first-of-type`, `:nth-of-type`).
    /// Inserting or removing an earlier sibling can flip them only for
    /// siblings that satisfy the compound's basic features.
    head_filters: Vec<Filter>,
    head_universal: bool,
    /// Subject filters for compounds matching by tail-relative position
    /// (`:last-of-type`, `:only-of-type`, `:nth-last-child`,
    /// `:nth-last-of-type`) and for rules whose declarations resolve
    /// `sibling-index()`/`sibling-count()`. Appending, truncating or reordering
    /// siblings can flip them for any surviving sibling of the affected list,
    /// but only those that can match the compound.
    tail_filters: Vec<Filter>,
    tail_universal: bool,
    /// Subject filters for compounds carrying `:last-child` / `:only-child`:
    /// only the previous and the new final child can flip those matches.
    boundary_filters: Vec<Filter>,
    boundary_universal: bool,
    /// Some `:has()` argument contains a positional test: no single subject
    /// filter describes the affected anchors, so keep the sibling list
    /// conservative.
    positional_universal: bool,
}

impl SiblingIndex {
    fn build(sheets: &[&Stylesheet], viewport: MediaViewport) -> Self {
        let mut idx = Self::default();
        let mut media = HashMap::new();
        for sheet in sheets {
            for sel in sheet.scope_selectors() {
                idx.visit_complex(sel, false);
            }
            for rule in &sheet.rules {
                if let Some(cond) = &rule.media_condition
                    && !*media
                        .entry(cond)
                        .or_insert_with(|| crate::parser::matches_media_query(cond, viewport))
                {
                    continue;
                }
                for sel in &rule.selectors {
                    idx.visit_complex(sel, false);
                }
                let mut declares_positional = false;
                let mut declares_positional_custom = false;
                for decl in &rule.declarations {
                    if idx.note_positional_declaration(&decl.property, &decl.value) {
                        declares_positional = true;
                        if decl.property.starts_with("--") {
                            declares_positional_custom = true;
                        }
                    }
                }
                if declares_positional_custom {
                    // Inherited custom properties propagate `sibling-index()` /
                    // `sibling-count()` to descendants whose own declarations
                    // only reference `var(--...)`. The declaring rule's
                    // subject filter cannot describe those consumers, so keep
                    // positional invalidation conservative.
                    idx.positional_universal = true;
                }
                if declares_positional {
                    for sel in &rule.selectors {
                        if let Some(last) = sel.parts.last() {
                            idx.push_position_filter(Filter::from_compound(last), true, true, true);
                        }
                    }
                }
            }
        }
        idx
    }

    /// Records a subject filter for a positional compound. A compound without
    /// basic features (`tag`/`id`/`class`/`attr`) matches any element, so the
    /// whole sibling list must stay conservative.
    fn push_position_filter(&mut self, filter: Filter, head: bool, tail: bool, boundary: bool) {
        let universal = Filter::default().permits(filter);
        if head {
            if universal {
                self.head_universal = true;
            } else {
                HoverIndex::push_unique(&mut self.head_filters, filter);
            }
        }
        if tail {
            if universal {
                self.tail_universal = true;
            } else {
                HoverIndex::push_unique(&mut self.tail_filters, filter);
            }
        }
        if boundary {
            if universal {
                self.boundary_universal = true;
            } else {
                HoverIndex::push_unique(&mut self.boundary_filters, filter);
            }
        }
    }

    /// Head/tail sides of positional tests in a pseudo-class tree. `:last-child`
    /// / `:only-child` are deliberately excluded: they can only flip on the
    /// old/new final sibling, which the neighbour fast path handles exactly.
    fn positional_sides(ps: &PseudoClass) -> (bool, bool) {
        match ps {
            PseudoClass::FirstChild
            | PseudoClass::NthChild(..)
            | PseudoClass::FirstOfType
            | PseudoClass::NthOfType(..) => (true, false),
            PseudoClass::LastOfType
            | PseudoClass::OnlyOfType
            | PseudoClass::NthLastChild(..)
            | PseudoClass::NthLastOfType(..) => (false, true),
            PseudoClass::Not(list)
            | PseudoClass::Is(list)
            | PseudoClass::Where(list)
            | PseudoClass::Host(list)
            | PseudoClass::HostContext(list)
            | PseudoClass::Slotted(list) => {
                let mut sides = (false, false);
                for sub in list {
                    for part in &sub.parts {
                        for inner in &part.pseudos {
                            let (h, t) = Self::positional_sides(inner);
                            sides.0 |= h;
                            sides.1 |= t;
                        }
                    }
                }
                sides
            }
            _ => (false, false),
        }
    }

    fn pseudo_has_boundary(ps: &PseudoClass) -> bool {
        match ps {
            PseudoClass::LastChild | PseudoClass::OnlyChild => true,
            PseudoClass::Not(list)
            | PseudoClass::Is(list)
            | PseudoClass::Where(list)
            | PseudoClass::Host(list)
            | PseudoClass::HostContext(list)
            | PseudoClass::Slotted(list) => list.iter().any(|sub| {
                sub.parts.iter().any(|part| {
                    part.pseudos.iter().any(Self::pseudo_has_boundary)
                })
            }),
            _ => false,
        }
    }

    /// True when the pseudo-class or any nested selector list contains any
    /// positional test, including `:last-child`/`:only-child` and `:has()`.
    fn pseudo_has_positional(ps: &PseudoClass) -> bool {
        match ps {
            PseudoClass::FirstChild
            | PseudoClass::LastChild
            | PseudoClass::OnlyChild
            | PseudoClass::FirstOfType
            | PseudoClass::LastOfType
            | PseudoClass::OnlyOfType
            | PseudoClass::NthChild(..)
            | PseudoClass::NthLastChild(..)
            | PseudoClass::NthOfType(..)
            | PseudoClass::NthLastOfType(..) => true,
            PseudoClass::Not(list)
            | PseudoClass::Is(list)
            | PseudoClass::Where(list)
            | PseudoClass::Host(list)
            | PseudoClass::HostContext(list)
            | PseudoClass::Slotted(list) => list.iter().any(|sub| {
                sub.parts
                    .iter()
                    .any(|part| part.pseudos.iter().any(Self::pseudo_has_positional))
            }),
            PseudoClass::Has(rel) => rel.iter().any(|r| {
                r.selector
                    .parts
                    .iter()
                    .any(|part| part.pseudos.iter().any(Self::pseudo_has_positional))
            }),
            _ => false,
        }
    }

    fn note_has_sibling_inside(&mut self, sel: &ComplexSelector) {
        if sel
            .combinators
            .iter()
            .any(|c| matches!(c, Combinator::NextSibling | Combinator::SubsequentSibling))
        {
            self.has_sibling_inside = true;
        }
        for part in &sel.parts {
            for ps in &part.pseudos {
                match ps {
                    PseudoClass::Not(list)
                    | PseudoClass::Is(list)
                    | PseudoClass::Where(list)
                    | PseudoClass::Host(list)
                    | PseudoClass::HostContext(list)
                    | PseudoClass::Slotted(list) => {
                        for sub in list {
                            self.note_has_sibling_inside(sub);
                        }
                    }
                    PseudoClass::Has(rel) => {
                        for r in rel.iter() {
                            self.note_has_sibling_inside(&r.selector);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// Records the filters for a compound carrying a positional test. The
    /// element whose own match can flip is a sibling satisfying the compound's
    /// basic features. When the outer compound is universal, nested `:is()` /
    /// `:not()` alternatives contribute their own inner compounds instead.
    fn note_position_filter(&mut self, part: &CompoundSelector) {
        let mut direct_head = false;
        let mut direct_tail = false;
        let mut direct_boundary = false;
        let mut nested_head = false;
        let mut nested_tail = false;
        let mut nested_boundary = false;
        for ps in &part.pseudos {
            match ps {
                PseudoClass::FirstChild
                | PseudoClass::NthChild(..)
                | PseudoClass::FirstOfType
                | PseudoClass::NthOfType(..) => direct_head = true,
                PseudoClass::LastOfType
                | PseudoClass::OnlyOfType
                | PseudoClass::NthLastChild(..)
                | PseudoClass::NthLastOfType(..) => direct_tail = true,
                PseudoClass::LastChild | PseudoClass::OnlyChild => direct_boundary = true,
                PseudoClass::Has(rel) => {
                    for r in rel.iter() {
                        if matches!(
                            r.leading,
                            Combinator::NextSibling | Combinator::SubsequentSibling
                        ) {
                            self.has_sibling_inside = true;
                        }
                        if Self::complex_has_positional(&r.selector) {
                            // The positional test runs inside `:has()`; no
                            // subject filter describes every affected anchor.
                            self.positional_universal = true;
                        }
                        self.note_has_sibling_inside(&r.selector);
                    }
                }
                PseudoClass::Not(list)
                | PseudoClass::Is(list)
                | PseudoClass::Where(list)
                | PseudoClass::Host(list)
                | PseudoClass::HostContext(list)
                | PseudoClass::Slotted(list) => {
                    for sub in list {
                        for inner in &sub.parts {
                            for inner_ps in &inner.pseudos {
                                let (h, t) = Self::positional_sides(inner_ps);
                                nested_head |= h;
                                nested_tail |= t;
                                if Self::pseudo_has_boundary(inner_ps) {
                                    nested_boundary = true;
                                }
                                if matches!(inner_ps, PseudoClass::Has(_))
                                    && Self::pseudo_has_positional(inner_ps)
                                {
                                    self.positional_universal = true;
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if !(direct_head
            || direct_tail
            || direct_boundary
            || nested_head
            || nested_tail
            || nested_boundary)
        {
            return;
        }
        let filter = Filter::from_compound(part);
        if !Filter::default().permits(filter) {
            self.push_position_filter(
                filter,
                direct_head || nested_head,
                direct_tail || nested_tail,
                direct_boundary || nested_boundary,
            );
            return;
        }
        // The outer compound has no basic features. Direct positional tests are
        // universal; nested selector lists may narrow by their inner compounds.
        if direct_head {
            self.head_universal = true;
            nested_head = false;
        }
        if direct_tail {
            self.tail_universal = true;
            nested_tail = false;
        }
        if direct_boundary {
            self.boundary_universal = true;
            nested_boundary = false;
        }
        let mut covered = (false, false, false);
        self.push_nested_position_filters(&part.pseudos, &mut covered);
        if nested_head && !covered.0 {
            self.head_universal = true;
        }
        if nested_tail && !covered.1 {
            self.tail_universal = true;
        }
        if nested_boundary && !covered.2 {
            self.boundary_universal = true;
        }
    }

    fn complex_has_positional(sel: &ComplexSelector) -> bool {
        sel.parts
            .iter()
            .any(|part| part.pseudos.iter().any(Self::pseudo_has_positional))
    }

    fn push_nested_position_filters(
        &mut self,
        pseudos: &[PseudoClass],
        covered: &mut (bool, bool, bool),
    ) {
        for ps in pseudos {
            match ps {
                PseudoClass::Not(list)
                | PseudoClass::Is(list)
                | PseudoClass::Where(list)
                | PseudoClass::Host(list)
                | PseudoClass::HostContext(list)
                | PseudoClass::Slotted(list) => {
                    for sub in list {
                        for part in &sub.parts {
                            let mut head = false;
                            let mut tail = false;
                            let mut boundary = false;
                            for inner in &part.pseudos {
                                let (h, t) = Self::positional_sides(inner);
                                head |= h;
                                tail |= t;
                                if Self::pseudo_has_boundary(inner) {
                                    boundary = true;
                                }
                                if matches!(inner, PseudoClass::Has(_))
                                    && Self::pseudo_has_positional(inner)
                                {
                                    self.positional_universal = true;
                                    covered.0 = true;
                                    covered.1 = true;
                                    covered.2 = true;
                                }
                            }
                            if !(head || tail || boundary) {
                                continue;
                            }
                            let filter = Filter::from_compound(part);
                            if Filter::default().permits(filter) {
                                if head {
                                    self.head_universal = true;
                                    covered.0 = true;
                                }
                                if tail {
                                    self.tail_universal = true;
                                    covered.1 = true;
                                }
                                if boundary {
                                    self.boundary_universal = true;
                                    covered.2 = true;
                                }
                            } else {
                                self.push_position_filter(filter, head, tail, boundary);
                                covered.0 |= head;
                                covered.1 |= tail;
                                covered.2 |= boundary;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn head_permits(&self, el: &ElementData) -> bool {
        if self.head_universal || self.positional_universal {
            return true;
        }
        if self.head_filters.is_empty() {
            return false;
        }
        let f = Filter::element(Filter::default(), el);
        self.head_filters.iter().any(|&req| f.permits(req))
    }

    fn tail_permits(&self, el: &ElementData) -> bool {
        if self.tail_universal || self.positional_universal {
            return true;
        }
        if self.tail_filters.is_empty() {
            return false;
        }
        let f = Filter::element(Filter::default(), el);
        self.tail_filters.iter().any(|&req| f.permits(req))
    }

    fn boundary_permits(&self, el: &ElementData) -> bool {
        if self.boundary_universal || self.positional_universal {
            return true;
        }
        if self.boundary_filters.is_empty() {
            return false;
        }
        let f = Filter::element(Filter::default(), el);
        self.boundary_filters.iter().any(|&req| f.permits(req))
    }

    fn has_boundary(&self) -> bool {
        self.boundary_universal || !self.boundary_filters.is_empty()
    }

    fn record(&mut self, part: &CompoundSelector, subsequent: bool) {
        let filter = HoverIndex::compound_filter(part);
        let universal = Filter::default().permits(filter);
        if subsequent {
            if universal {
                self.all_subsequent = true;
                self.subsequent_lhs.clear();
                self.next_lhs.clear();
            } else if !self.all_subsequent {
                HoverIndex::push_unique(&mut self.subsequent_lhs, filter);
            }
        } else if universal {
            self.all_next = true;
            self.next_lhs.clear();
        } else if !self.all_next && !self.all_subsequent {
            HoverIndex::push_unique(&mut self.next_lhs, filter);
        }
    }

    /// True when a declaration value resolves a live sibling index or count:
    /// only custom properties and grid placement accept `sibling-index()` /
    /// `sibling-count()`.
    fn note_positional_declaration(&mut self, property: &str, value: &str) -> bool {
        if !property.starts_with("--")
            && !matches!(
                property,
                "grid-area"
                    | "grid-row"
                    | "grid-column"
                    | "grid-row-start"
                    | "grid-row-end"
                    | "grid-column-start"
                    | "grid-column-end"
            )
        {
            return false;
        }
        // Case-insensitive substring test without allocating a lowercased copy
        // of every declaration value in the stylesheet.
        contains_ascii_ci(value, "sibling-index") || contains_ascii_ci(value, "sibling-count")
    }

    fn visit_complex(&mut self, sel: &ComplexSelector, outer_sibling_after: bool) {
        self.visit_complex_inner(sel, outer_sibling_after, false);
    }

    /// `inside_has` suppresses registering matches inside a `:has()` argument
    /// as global sibling triggers: their sibling relationships are evaluated
    /// by the relation itself (`has_sibling_inside`), not by `classify`.
    fn visit_complex_inner(
        &mut self,
        sel: &ComplexSelector,
        outer_sibling_after: bool,
        inside_has: bool,
    ) {
        for (i, part) in sel.parts.iter().enumerate() {
            let tail = if i < sel.combinators.len() {
                &sel.combinators[i..]
            } else {
                &[]
            };
            let direct_sibling = matches!(
                tail.first(),
                Some(Combinator::NextSibling | Combinator::SubsequentSibling)
            );
            let nested_outer_sibling = outer_sibling_after || direct_sibling;
            if part.pseudos.iter().any(Self::pseudo_has_positional) {
                self.note_position_filter(part);
            }
            for ps in &part.pseudos {
                if let PseudoClass::Has(rel) = ps {
                    for r in rel.iter() {
                        if matches!(
                            r.leading,
                            Combinator::NextSibling | Combinator::SubsequentSibling
                        ) {
                            self.has_sibling_inside = true;
                        }
                        self.note_has_sibling_inside(&r.selector);
                    }
                }
                match ps {
                    PseudoClass::Not(list)
                    | PseudoClass::Is(list)
                    | PseudoClass::Where(list)
                    | PseudoClass::Host(list)
                    | PseudoClass::HostContext(list)
                    | PseudoClass::Slotted(list) => {
                        for sub in list {
                            self.visit_complex_inner(sub, nested_outer_sibling, inside_has);
                        }
                    }
                    PseudoClass::Has(rel) => {
                        for r in rel.iter() {
                            self.visit_complex_inner(&r.selector, false, true);
                        }
                    }
                    _ => {}
                }
            }
            if inside_has {
                continue;
            }
            if let Some(&comb) = tail.first() {
                match comb {
                    Combinator::NextSibling => {
                        let chained = outer_sibling_after
                            || tail[1..].iter().any(|c| {
                                matches!(
                                    c,
                                    Combinator::NextSibling | Combinator::SubsequentSibling
                                )
                            });
                        self.record(part, chained);
                    }
                    Combinator::SubsequentSibling => {
                        self.record(part, true);
                    }
                    Combinator::Child | Combinator::Descendant => {}
                }
            }
        }
    }

    /// True when active selectors observe sibling identity (`+` / `~`), so a
    /// change on one sibling can restyle its following siblings.
    fn tracks_sibling_changes(&self) -> bool {
        self.all_next
            || self.all_subsequent
            || !self.next_lhs.is_empty()
            || !self.subsequent_lhs.is_empty()
    }

    #[inline]
    fn classify(&self, el: &ElementData) -> u8 {
        if self.all_subsequent {
            return SIBLING_SUBSEQUENT;
        }
        let mut mask = if self.all_next { SIBLING_NEXT } else { 0 };
        if self.subsequent_lhs.is_empty() && (mask != 0 || self.next_lhs.is_empty()) {
            return mask;
        }
        let f = Filter::element(Filter::default(), el);
        if self.subsequent_lhs.iter().any(|&req| f.permits(req)) {
            return SIBLING_SUBSEQUENT;
        }
        if mask == 0 && self.next_lhs.iter().any(|&req| f.permits(req)) {
            mask |= SIBLING_NEXT;
        }
        mask
    }
}

/// Cheap aggregate flags over the last pure cascade map. They replace
/// repeated O(N) scans of `HashMap<NodeId, ComputedStyle>` on every layout
/// pass and let callers skip no-op animation/line-height passes.
#[derive(Default, Clone, Copy)]
struct StyleSummary {
    count: usize,
    motion: usize,
    container: usize,
    ch: usize,
    inline_relative_ruby: usize,
    floats: usize,
    normal_line_height: usize,
    /// Styles (or their generated pseudo blocks) carrying CSS image assets:
    /// background/mask URLs or generated `content: url(...)`.
    image_assets: usize,
    /// Top-level styles with `background-attachment: fixed`.
    fixed_background: usize,
}

fn style_has_motion(s: &ComputedStyle) -> bool {
    s.has_active_motion()
}

fn style_has_ch(s: &ComputedStyle) -> bool {
    [
        &s.width,
        &s.min_width,
        &s.max_width,
        &s.height,
        &s.min_height,
        &s.max_height,
        &s.flex_basis,
    ]
    .into_iter()
    .any(|l| matches!(l, LengthVal::Ch { .. }))
}

fn style_has_inline_relative_or_ruby(s: &ComputedStyle) -> bool {
    s.position == crate::Position::Relative
        && (s.display == Display::Inline || s.display.is_ruby_container())
}

fn style_has_float(s: &ComputedStyle) -> bool {
    s.float != FloatMode::None
        || s.before_block.as_deref().is_some_and(|b| b.float != FloatMode::None)
        || s.after_block.as_deref().is_some_and(|b| b.float != FloatMode::None)
}

fn style_has_normal_line_height(s: &ComputedStyle) -> bool {
    s.has_normal_line_height()
        || [&s.before_block, &s.after_block, &s.first_letter, &s.first_line]
            .into_iter()
            .any(|p| p.as_deref().is_some_and(|p| p.has_normal_line_height()))
}

fn style_has_image_assets(s: &ComputedStyle) -> bool {
    let own = s.background_image_url.is_some()
        || s.mask_image_url.is_some()
        || s.content_url.is_some()
        || s.background_layers.iter().any(|layer| {
            matches!(layer.image, crate::BackgroundLayerImage::Url(_))
        });
    own || [&s.before_block, &s.after_block]
        .into_iter()
        .any(|p| {
            p.as_deref().is_some_and(|p| {
                p.background_image_url.is_some()
                    || p.mask_image_url.is_some()
                    || p.content_url.is_some()
                    || p.background_layers.iter().any(|layer| {
                        matches!(layer.image, crate::BackgroundLayerImage::Url(_))
                    })
            })
        })
}

fn style_has_fixed_background(s: &ComputedStyle) -> bool {
    s.background_fixed || s.background_layers.iter().any(|layer| layer.fixed)
}

impl StyleSummary {
    fn add(&mut self, s: &ComputedStyle) {
        self.count += 1;
        self.motion += usize::from(style_has_motion(s));
        self.container += usize::from(s.container_type != crate::ContainerType::Normal);
        self.ch += usize::from(style_has_ch(s));
        self.inline_relative_ruby += usize::from(style_has_inline_relative_or_ruby(s));
        self.floats += usize::from(style_has_float(s));
        self.normal_line_height += usize::from(style_has_normal_line_height(s));
        self.image_assets += usize::from(style_has_image_assets(s));
        self.fixed_background += usize::from(style_has_fixed_background(s));
    }
    fn remove(&mut self, s: &ComputedStyle) {
        self.count = self.count.saturating_sub(1);
        self.motion = self.motion.saturating_sub(usize::from(style_has_motion(s)));
        self.container = self
            .container
            .saturating_sub(usize::from(s.container_type != crate::ContainerType::Normal));
        self.ch = self.ch.saturating_sub(usize::from(style_has_ch(s)));
        self.inline_relative_ruby = self
            .inline_relative_ruby
            .saturating_sub(usize::from(style_has_inline_relative_or_ruby(s)));
        self.floats = self.floats.saturating_sub(usize::from(style_has_float(s)));
        self.normal_line_height = self
            .normal_line_height
            .saturating_sub(usize::from(style_has_normal_line_height(s)));
        self.image_assets = self
            .image_assets
            .saturating_sub(usize::from(style_has_image_assets(s)));
        self.fixed_background = self
            .fixed_background
            .saturating_sub(usize::from(style_has_fixed_background(s)));
    }
    fn recompute(styles: &HashMap<NodeId, ComputedStyle>) -> Self {
        let mut out = Self::default();
        for st in styles.values() {
            out.add(st);
        }
        out
    }
}

#[derive(Default)]
pub struct StyleCache {
    sheets: Vec<Rc<Stylesheet>>,
    viewport: Option<(f32, f32, bool, bool)>,
    index: RuleIndex,
    hover: HoverIndex,
    siblings: SiblingIndex,
    nodes: Elements,
    /// `Document::epoch` of the arena `nodes` was built against. Cached
    /// entries must never cross into another arena.
    doc_epoch: u64,
    sizes: crate::container::Sizes,
    dirty_containers: HashSet<NodeId>,
    cpu_busy: Option<fn() -> bool>,
    summary: StyleSummary,
    summary_valid: bool,
    last_recomputed: usize,
    /// Font metrics epoch for which `last_styles`/entries carry resolved
    /// `line-height: normal` values.
    line_height_epoch: Option<u64>,
    /// Nodes recomputed by the last cascade pass (fresh or invalidated).
    last_fresh: Vec<NodeId>,
    /// Interaction snapshot from the last full cascade pass; lets the
    /// attribute-only fast path prove that no pseudo-class state changed.
    last_interaction: Option<InteractionState>,
    /// Document-level style state snapshots from the last pass.
    last_fullscreen: Option<Vec<NodeId>>,
    last_modal_dialogs: Option<Vec<NodeId>>,
    /// `Document::subtree_mutation` stamp of the document node at the last pass.
    /// Any mutation inside the document tree bumps it.
    root_stamp: u64,
}

impl StyleCache {
    /// Rebuilds the rule index for a changed stylesheet set or viewport.
    /// Cached cascade results can no longer match anything, but entries that
    /// were built against this same arena keep their state, child lists,
    /// sibling masks and relation bits: they are invalidated wholesale
    /// instead of dropped, so the next pass skips the cold repopulation walk.
    ///
    /// Appending a plain author sheet while the document, viewport and earlier
    /// sheets are unchanged only adds source-order-later declarations. The
    /// rebuild walks entries once (`mark_added_sheet_matches`) and flags only
    /// those whose element is matched by an added selector for recomputation.
    /// Replaced/reordered sheets, shadow scopes, `@layer`/`@scope`, and any
    /// structural risk keep the wholesale invalidation.
    fn reindex(
        &mut self,
        doc: &Document,
        author: &[Rc<Stylesheet>],
        sheets: &[&Stylesheet],
        viewport: MediaViewport,
        interaction: &InteractionState,
    ) -> bool {
        let viewport_key = Some((
            viewport.width,
            viewport.height,
            viewport.dark_mode,
            viewport.reduced_motion,
        ));
        let old_sheets = self.sheets.len();
        let incremental = self.doc_epoch == doc.epoch.get()
            && !self.nodes.entries.is_empty()
            && self.summary_valid
            && self.viewport == viewport_key
            && !doc.has_shadow_trees()
            && author.len() > old_sheets
            && self
                .sheets
                .iter()
                .zip(author)
                .all(|(old, new)| Rc::ptr_eq(old, new))
            && sheets
                .iter()
                .all(|sheet| sheet.scope.is_none() && sheet.scope_limits.is_empty() && sheet.layers.is_empty());
        let old_relational_len = self.index.relational.len();
        self.index = RuleIndex::build(sheets, viewport);
        self.hover = HoverIndex::build(sheets, viewport);
        self.siblings = SiblingIndex::build(sheets, viewport);
        self.sheets = author.to_vec();
        self.viewport = viewport_key;
        self.summary = StyleSummary::default();
        self.summary_valid = false;
        self.line_height_epoch = None;
        self.last_fresh.clear();
        let mut full_invalidation = true;
        if self.doc_epoch != doc.epoch.get() {
            // A different arena must never reuse cached entries.
            self.nodes = Elements::default();
            self.doc_epoch = doc.epoch.get();
        } else if !self.nodes.entries.is_empty() {
            if incremental {
                full_invalidation = false;
                self.nodes.reclassify_siblings(&self.siblings);
                let first_new_sheet = old_sheets + 1; // sheets[0] is the UA sheet
                let mut added = Buckets::default();
                for (si, sheet) in sheets.iter().enumerate().skip(first_new_sheet) {
                    for (ri, rule) in sheet.rules.iter().enumerate() {
                        if rule.declarations.is_empty() {
                            continue;
                        }
                        if let Some(cond) = &rule.media_condition
                            && !crate::parser::matches_media_query(cond, viewport)
                        {
                            continue;
                        }
                        for (sel_i, sel) in rule.selectors.iter().enumerate() {
                            let Some(last) = sel.parts.last() else { continue };
                            added.insert(
                                IndexedRule {
                                    filter: Filter::selector(sel),
                                    sheet: si as u32,
                                    rule: ri as u32,
                                    selector: sel_i as u32,
                                    source_order: 0,
                                    layer: u32::MAX,
                                },
                                last,
                            );
                        }
                    }
                }
                self.mark_added_sheet_matches(doc, sheets, &added, interaction);
                if !self.index.relational.is_empty()
                    && self.index.relational.len() != old_relational_len
                    && self.index.relational.len() <= MAX_RELATIONAL
                {
                    let mut flipped: Vec<NodeId> = Vec::new();
                    for (&id, entry) in self.nodes.entries.iter_mut() {
                        if doc.as_element(id).is_none() {
                            continue;
                        }
                        let next =
                            Relation::evaluate(&self.index.relational, doc, id, interaction);
                        // A DOM mutation may have flipped an existing `:has()`
                        // relation between the last pass and this append.
                        // `prepare` compares live bits against these cached
                        // bits, so mark the entry before overwriting them:
                        // the flip is then resolved by recomputation even when
                        // the element does not match an added selector.
                        if !entry.relations.same_prefix(&next, old_relational_len) {
                            flipped.push(id);
                        }
                        entry.relations = next;
                    }
                    for id in flipped {
                        if let Some(entry) = self.nodes.entries.get_mut(&id) {
                            entry.sheet_changed = true;
                        }
                    }
                }
            } else {
                self.nodes.invalidate_all(&self.siblings);
            }
        }
        full_invalidation
    }

    /// Marks cached entries matched by any selector of the appended sheets so
    /// the next `prepare` recomputes them (and their descendants). Elements
    /// outside every added rule keep their previous cascade result: appended
    /// sheets only add source-order-later declarations, and the guards in
    /// `reindex` exclude `@layer`/`@scope`/shadow retargeting that could
    /// reorder existing rules.
    fn mark_added_sheet_matches(
        &mut self,
        doc: &Document,
        sheets: &[&Stylesheet],
        added: &Buckets,
        interaction: &InteractionState,
    ) {
        let Some(root) = doc.document_element() else { return };
        let mut stack = vec![(root, Filter::default())];
        let mut candidates: Vec<&IndexedRule> = Vec::new();
        let mut hits: Vec<NodeId> = Vec::new();
        while let Some((id, ancestor_filter)) = stack.pop() {
            let Some(entry) = self.nodes.entries.get(&id) else { continue };
            let filter = Filter::element(ancestor_filter, &entry.element);
            candidates.clear();
            added.collect_candidates(&entry.element, &mut candidates);
            for ir in &candidates {
                if !filter.permits(ir.filter) {
                    continue;
                }
                let rule = &sheets[ir.sheet as usize].rules[ir.rule as usize];
                let selector = &rule.selectors[ir.selector as usize];
                if matches_scoped(doc, id, selector, interaction, None, None) {
                    hits.push(id);
                    break;
                }
            }
            for &child in entry.children.iter().rev() {
                stack.push((child, filter));
            }
        }
        for id in hits {
            if let Some(entry) = self.nodes.entries.get_mut(&id) {
                entry.sheet_changed = true;
            }
        }
    }

    /// The embedder can opt out of starting extra threads for a pass.
    /// The probe only runs on the owner of the cache.
    pub fn set_cpu_pressure_probe(&mut self, probe: fn() -> bool) {
        self.cpu_busy = Some(probe);
    }

    /// Store container content sizes and record ONLY containers whose `(w, h)`
    /// actually changed (added, removed, or resized) so the next cascade
    /// invalidates only their descendant subtrees instead of wiping the whole cache.
    pub fn update_sizes(&mut self, sizes: crate::container::Sizes) -> bool {
        if self.sizes == sizes {
            return false;
        }
        for (&id, &sz) in &self.sizes {
            if sizes.get(&id) != Some(&sz) {
                self.dirty_containers.insert(id);
            }
        }
        for (&id, &sz) in &sizes {
            if self.sizes.get(&id) != Some(&sz) {
                self.dirty_containers.insert(id);
            }
        }
        self.sizes = sizes;
        true
    }
    pub fn sizes(&self) -> &crate::container::Sizes { &self.sizes }
    pub fn has_sizes(&self) -> bool { !self.sizes.is_empty() }
    pub fn has_viewport(&self) -> bool { self.viewport.is_some() }

    /// Whether cached aggregate flags describe the last cascade result.
    pub fn summary_valid(&self) -> bool { self.summary_valid }
    pub fn style_count(&self) -> usize { self.summary.count }
    pub fn has_motion(&self) -> bool { self.summary_valid && self.summary.motion > 0 }
    pub fn has_container_type(&self) -> bool {
        self.summary_valid && self.summary.container > 0
    }
    pub fn has_ch_dimensions(&self) -> bool {
        self.summary_valid && self.summary.ch > 0
    }
    pub fn has_inline_relative_or_ruby(&self) -> bool {
        self.summary_valid && self.summary.inline_relative_ruby > 0
    }
    pub fn has_float(&self) -> bool { self.summary_valid && self.summary.floats > 0 }
    pub fn has_normal_line_height(&self) -> bool {
        self.summary_valid && self.summary.normal_line_height > 0
    }
    /// Whether pending DOM mutations since the last cascade pass may change
    /// the computed style of `id`: its own or inherited attributes/form state,
    /// sibling combinator or positional invalidation, or relational `:has()`
    /// dependencies. Mirrors the cache's invalidation rules by inspecting
    /// cached entries and mutation stamps without running a cascade pass.
    ///
    /// Cost is O(depth) plus the node's child list in the common case, without
    /// early `root_stamp` exits (so unmarked in-place state writes and very
    /// deep mutations are still observed). `InteractionLookup` state probes can
    /// walk ancestor chains per ancestor (worst-case O(depth²)); relational
    /// evaluation (`STALE_RELATION_EVAL_LIMIT`, each call may scan a subtree)
    /// and preceding-sibling scans (`STALE_SIBLING_SCAN_LIMIT`, counting every
    /// visited node including text/comments) conservatively report stale once
    /// their cap is exhausted.
    pub fn node_style_stale(
        &self,
        doc: &Document,
        id: NodeId,
        interaction: &InteractionState,
    ) -> bool {
        if self.doc_epoch != doc.epoch.get()
            || !self.summary_valid
            || self.nodes.entries.is_empty()
        {
            return true;
        }
        if !self.interaction_matches(interaction)
            || self.last_fullscreen.as_deref() != Some(doc.fullscreen.as_slice())
            || self.last_modal_dialogs.as_deref() != Some(doc.modal_dialogs.as_slice())
            || !self.dirty_containers.is_empty()
        {
            // Interaction (`:focus`, `:hover`, `:active`), top-layer state or
            // pending container measurements changed after the cached pass.
            return true;
        }
        let lookup = InteractionLookup::new(doc, interaction);
        let mut relation_budget = STALE_RELATION_EVAL_LIMIT;
        let mut node = id;
        loop {
            let Some(entry) = self.nodes.entries.get(&node) else {
                return true;
            };
            if entry.invalid || entry.style.is_none() || entry.never_reuse {
                return true;
            }
            let Some(el) = doc.as_element(node) else {
                return true;
            };
            if self.index.relational.len() > MAX_RELATIONAL {
                // Overflowing relation lists are handled by a full pass and
                // must not be evaluated here; report stale conservatively.
                return true;
            }
            let subtree_unchanged =
                doc.subtree_mutation(node) == entry.stamp && entry.element.ptr_eq(el);
            if !self.index.relational.is_empty()
                && (!subtree_unchanged || self.relational_crosses_siblings())
                && self.relation_eval_changed(doc, node, entry, &lookup, &mut relation_budget)
            {
                // A `:has()` match on this node or an ancestor can flip after a
                // descendant or following-sibling mutation.
                return true;
            }
            if self.entry_changed(doc, node, el, entry, &lookup) {
                return true;
            }
            if self.relational_crosses_siblings() && !subtree_unchanged {
                // Sibling-crossing `:has()` can depend on a following sibling
                // that mutated without touching this subtree.
                return true;
            }
            if self.preceding_siblings_restyle(doc, node, &lookup, &mut relation_budget) {
                return true;
            }
            match flat_parent(doc, node) {
                Some(parent) if doc.as_element(parent).is_some() => node = parent,
                _ => return false,
            }
        }
    }

    /// Evaluates `:has()` relation bits for `node`, consuming one unit of the
    /// per-probe budget. Returns true when the bits changed or the budget is
    /// exhausted (conservatively stale).
    fn relation_eval_changed(
        &self,
        doc: &Document,
        node: NodeId,
        entry: &Entry,
        lookup: &InteractionLookup<'_>,
        budget: &mut usize,
    ) -> bool {
        let Some(remaining) = budget.checked_sub(1) else {
            return true;
        };
        *budget = remaining;
        Relation::evaluate(&self.index.relational, doc, node, lookup.interaction)
            != entry.relations
    }

    /// Compares a cached entry with the live element: own attributes/style,
    /// form and interaction state (`:checked`, `:disabled`, `:empty`, ...) and
    /// element child order. Returns true when the cached cascade result can no
    /// longer describe this element.
    fn entry_changed(
        &self,
        doc: &Document,
        node: NodeId,
        el: &ElementData,
        entry: &Entry,
        lookup: &InteractionLookup<'_>,
    ) -> bool {
        if positional_inline_style(el) {
            // Inline `sibling-index()` / `sibling-count()` only changes when
            // the sibling list changes, which stamps the parent's subtree.
            let parent_changed = flat_parent(doc, node).is_none_or(|parent| {
                self.nodes.entries.get(&parent).is_none_or(|pe| {
                    doc.as_element(parent).is_none_or(|pel| {
                        doc.subtree_mutation(parent) != pe.stamp || !pe.element.ptr_eq(pel)
                    })
                })
            });
            if parent_changed {
                return true;
            }
        }
        if doc.subtree_mutation(node) == entry.stamp && entry.element.ptr_eq(el) {
            // No mutation reached this subtree and the element data still
            // shares the cached allocation.
            return false;
        }
        let state = element_state(doc, node, el, lookup);
        if entry.state != state {
            return true;
        }
        let element_same = entry.element.ptr_eq(el)
            || (entry.element.tag_name == el.tag_name
                && entry.element.attributes == el.attributes
                && entry.element.attr_ns == el.attr_ns
                && entry.element.cssom_style == el.cssom_style);
        if !element_same {
            return true;
        }
        if !entry.children_populated {
            return true;
        }
        let tracked = entry.tracked_children();
        let mut index = 0usize;
        for child in doc.child_ids(node) {
            if doc.as_element(child).is_none() {
                continue;
            }
            if tracked.get(index) != Some(&child) {
                return true;
            }
            index += 1;
        }
        index != tracked.len()
    }

    fn relational_crosses_siblings(&self) -> bool {
        self.index.relational.iter().any(Relation::crosses_siblings)
    }

    /// Checks preceding siblings of `node` for mutations that can affect it
    /// through `+` / `~` combinators or relational selectors. Positional list
    /// changes are caught by comparing the parent's cached child list.
    /// When only unchained `+` rules exist the nearest preceding element
    /// sibling is the only possible source; longer `~`/chained scans are
    /// capped and conservatively report stale.
    fn preceding_siblings_restyle(
        &self,
        doc: &Document,
        node: NodeId,
        lookup: &InteractionLookup<'_>,
        relation_budget: &mut usize,
    ) -> bool {
        if self.index.relational.len() > MAX_RELATIONAL {
            return true;
        }
        if !self.siblings.tracks_sibling_changes() && self.index.relational.is_empty() {
            return false;
        }
        let Some(parent) = flat_parent(doc, node) else {
            return false;
        };
        // Shadow DOM siblings are not the light-DOM `prev_sibling` chain.
        if doc.has_shadow_trees()
            && (doc.shadow_scope(node).is_some()
                || doc.assigned_slot(node).is_some()
                || doc.is_slot(parent)
                || doc.shadow_root(parent).is_some())
        {
            return true;
        }
        let sibling_relations = self.relational_crosses_siblings();
        // Chained `+` and `~` rules can be affected by any earlier sibling;
        // plain `+` rules only inspect the nearest preceding element sibling.
        let scan_all = sibling_relations
            || self.siblings.all_subsequent
            || !self.siblings.subsequent_lhs.is_empty();
        let mut inspected = 0usize;
        let mut sibling = doc.nodes[node.0].prev_sibling;
        while let Some(id) = sibling {
            sibling = doc.nodes[id.0].prev_sibling;
            // Count every visited sibling node (including text/comment nodes)
            // so long non-element runs cannot evade the scan cap.
            inspected += 1;
            if inspected > STALE_SIBLING_SCAN_LIMIT {
                return true;
            }
            let Some(el) = doc.as_element(id) else {
                continue;
            };
            let Some(entry) = self.nodes.entries.get(&id) else {
                return true;
            };
            let unchanged = doc.subtree_mutation(id) == entry.stamp
                && entry.element.ptr_eq(el);
            if unchanged {
                if sibling_relations
                    && self.relation_eval_changed(doc, id, entry, lookup, relation_budget)
                {
                    return true;
                }
                if !scan_all {
                    break;
                }
                continue;
            }
            if !self.index.relational.is_empty()
                && self.relation_eval_changed(doc, id, entry, lookup, relation_budget)
            {
                return true;
            }
            if sibling_relations {
                return true;
            }
            let mask = entry.sibling_trigger
                | entry.sibling_mask
                | self.siblings.classify(el);
            if mask == 0 {
                if !scan_all {
                    break;
                }
                continue;
            }
            if self.entry_changed(doc, id, el, entry, lookup) {
                return true;
            }
            if !scan_all {
                break;
            }
        }
        false
    }

    /// Whether any styled element (or its generated content) references a CSS
    /// image asset after the last cascade. Lets the tab skip per-style URL
    /// scans on every frame when the page has no CSS images.
    pub fn has_image_assets(&self) -> bool {
        self.summary_valid && self.summary.image_assets > 0
    }
    pub fn has_fixed_background(&self) -> bool {
        self.summary_valid && self.summary.fixed_background > 0
    }
    /// Number of nodes whose styles were freshly computed in the last pass.
    pub fn last_recomputed(&self) -> usize { self.last_recomputed }
    pub fn line_height_epoch(&self) -> Option<u64> { self.line_height_epoch }
    pub fn fresh_nodes(&self) -> &[NodeId] { &self.last_fresh }

    /// True when the last cascade was computed for this interaction state.
    /// Hovered nodes are ignored when the stylesheet set has no `:hover` rules
    /// (the pointer still tracks them for future state, without invalidating
    /// style reads on every mouse move).
    pub fn interaction_matches(&self, interaction: &InteractionState) -> bool {
        let Some(last) = self.last_interaction.as_ref() else {
            return false;
        };
        last.focused == interaction.focused
            && last.active == interaction.active
            && last.visited_hrefs == interaction.visited_hrefs
            && (last.hovered == interaction.hovered || !self.hover.any_hover)
    }

    /// Records that a localized hover update was successfully applied to the
    /// published snapshots (paint/layer-only). Keeps `last_interaction` and
    /// `root_stamp` aligned with the entries without marking `summary_valid`
    /// (the localized pass does not rebuild aggregate summary counters).
    pub fn note_hover_committed(&mut self, doc: &Document, interaction: &InteractionState) {
        self.last_interaction = Some(interaction.clone());
        self.last_fullscreen = Some(doc.fullscreen.clone());
        self.last_modal_dialogs = Some(doc.modal_dialogs.clone());
        self.root_stamp = doc.subtree_mutation(doc.root());
    }

    /// O(1) probe for an unmarked in-place `ElementData` change or a stamped
    /// mutation on `id`: the cache entry no longer shares the live element Arc
    /// or its subtree stamp. Callers must not take a bare generation-equality
    /// shortcut when this is true.
    pub fn node_entry_detached(&self, doc: &Document, id: NodeId) -> bool {
        let Some(entry) = self.nodes.entries.get(&id) else {
            return false;
        };
        let Some(el) = doc.as_element(id) else {
            return false;
        };
        doc.subtree_mutation(id) != entry.stamp || !entry.element.ptr_eq(el)
    }

    /// Records line heights resolved from `fonts` (epoch) back into the
    /// persistent pure-cascade snapshot and cached entries.
    pub fn adopt_resolved_line_heights(
        &mut self,
        styles: &HashMap<NodeId, ComputedStyle>,
        epoch: u64,
        all: bool,
    ) {
        if all {
            for (&id, st) in styles.iter() {
                self.nodes.set_style(id, st);
            }
        } else {
            // No per-pass Vec clone: move `last_fresh` out while writing the
            // adopted styles back into `self.nodes`, then restore it so
            // callers still see the same fresh-node list.
            let fresh = std::mem::take(&mut self.last_fresh);
            for &id in &fresh {
                if let Some(st) = styles.get(&id) {
                    self.nodes.set_style(id, st);
                }
            }
            self.last_fresh = fresh;
        }
        self.line_height_epoch = Some(epoch);
    }

    pub fn covers(&self, sheets: &[Rc<Stylesheet>], viewport: MediaViewport) -> bool {
        self.viewport == Some((viewport.width, viewport.height, viewport.dark_mode, viewport.reduced_motion))
            && self.sheets.len() == sheets.len()
            && self
                .sheets
                .iter()
                .zip(sheets)
                .all(|(a, b)| Rc::ptr_eq(a, b))
    }

    /// Computes a single connected element's style on demand (e.g. inside a
    /// `display: none` subtree for `getComputedStyle`), reusing the cached
    /// `RuleIndex` and already-computed ancestor styles when available.
    pub fn compute_one(
        &mut self,
        doc: &Document,
        target: NodeId,
        author: &[Rc<Stylesheet>],
        viewport: MediaViewport,
        interaction: &InteractionState,
        known_styles: &HashMap<NodeId, ComputedStyle>,
    ) -> Option<ComputedStyle> {
        let sheets: Vec<_> = std::iter::once(ua_stylesheet())
            .chain(author.iter().map(Rc::as_ref))
            .collect();
        if self.doc_epoch != doc.epoch.get() {
            // A different arena must never reuse cached entries, even when the
            // stylesheet set happens to be identical.
            self.nodes = Elements::default();
            self.doc_epoch = doc.epoch.get();
        }
        if !self.covers(author, viewport) {
            let full_invalidation = self.reindex(doc, author, &sheets, viewport, interaction);
            if full_invalidation {
                self.dirty_containers.clear();
            }
        }
        compute_element_style_with_index(
            doc,
            doc.root(),
            target,
            &sheets,
            &self.index,
            viewport,
            interaction,
            &self.sizes,
            known_styles,
        )
    }

    /// Computes a single element's style using the already-indexed stylesheets
    /// and viewport from the most recent cascade without re-collecting sheets.
    pub fn compute_one_with_current(
        &self,
        doc: &Document,
        target: NodeId,
        interaction: &InteractionState,
        known_styles: &HashMap<NodeId, ComputedStyle>,
    ) -> Option<ComputedStyle> {
        let (width, height, dark_mode, reduced_motion) = self.viewport?;
        let viewport = MediaViewport {
            width,
            height,
            dark_mode,
            reduced_motion,
        };
        let sheets: Vec<_> = std::iter::once(ua_stylesheet())
            .chain(self.sheets.iter().map(Rc::as_ref))
            .collect();
        compute_element_style_with_index(
            doc,
            doc.root(),
            target,
            &sheets,
            &self.index,
            viewport,
            interaction,
            &self.sizes,
            known_styles,
        )
    }

    /// Keep rule numbers valid by retaining the exact ordered immutable sheets.
    /// A changed sheet identity or media environment invalidates the table.
    pub fn compute(
        &mut self,
        doc: &Document,
        author: &[Rc<Stylesheet>],
        viewport: MediaViewport,
        interaction: &InteractionState,
    ) -> HashMap<NodeId, ComputedStyle> {
        let styles = self.compute_inner(doc, author, viewport, interaction);
        if self.last_interaction.as_ref() != Some(interaction) {
            self.last_interaction = Some(interaction.clone());
        }
        if self.last_fullscreen.as_deref() != Some(doc.fullscreen.as_slice()) {
            self.last_fullscreen = Some(doc.fullscreen.clone());
        }
        if self.last_modal_dialogs.as_deref() != Some(doc.modal_dialogs.as_slice()) {
            self.last_modal_dialogs = Some(doc.modal_dialogs.clone());
        }
        self.root_stamp = doc.subtree_mutation(doc.root());
        styles
    }

    fn compute_inner(
        &mut self,
        doc: &Document,
        author: &[Rc<Stylesheet>],
        viewport: MediaViewport,
        interaction: &InteractionState,
    ) -> HashMap<NodeId, ComputedStyle> {
        let sheets: Vec<_> = std::iter::once(ua_stylesheet())
            .chain(author.iter().map(Rc::as_ref))
            .collect();
        let dbg = super::perf_debug::enabled();
        let dbg_start = dbg.then(std::time::Instant::now);
        if dbg {
            super::perf_debug::reset();
        }
        if self.doc_epoch != doc.epoch.get() {
            // A different arena must never reuse cached entries.
            self.nodes = Elements::default();
            self.doc_epoch = doc.epoch.get();
            self.summary = StyleSummary::default();
            self.summary_valid = false;
            self.line_height_epoch = None;
            self.last_fresh.clear();
        }
        if !self.covers(author, viewport) {
            let full_invalidation = self.reindex(doc, author, &sheets, viewport, interaction);
            if full_invalidation {
                self.dirty_containers.clear();
            }
        }
        if self.index.relational.len() > MAX_RELATIONAL {
            let pass = parallel::Pass {
                doc, sheets: &sheets, index: &self.index, viewport, interaction, sizes: &self.sizes,
            };
            let lanes = parallel::available_lanes(doc, self.cpu_busy);
            self.nodes = Elements::default();
            self.doc_epoch = doc.epoch.get();
            self.dirty_containers.clear();
            self.line_height_epoch = None;
            let styles = pass.run(doc.root(), None, lanes);
            let fresh: Vec<NodeId> = styles.keys().copied().collect();
            return self.finish_styles(styles, fresh);
        }
        // On cold start, cascade first so `display: none` subtrees (such as a
        // 130K-option `<datalist>`) are never materialized into `Elements`.
        if self.nodes.entries.is_empty() {
            let pass = parallel::Pass {
                doc, sheets: &sheets, index: &self.index, viewport, interaction, sizes: &self.sizes,
            };
            let lanes = parallel::available_lanes(doc, self.cpu_busy);
            self.dirty_containers.clear();
            self.line_height_epoch = None;
            let styles = pass.run(doc.root(), None, lanes);
            if self.nodes.populate(
                doc,
                interaction,
                &self.index.relational,
                &self.siblings,
                &styles,
            ) {
                self.doc_epoch = doc.epoch.get();
            } else {
                self.nodes = Elements::default();
                self.doc_epoch = doc.epoch.get();
            }
            let fresh: Vec<NodeId> = styles.keys().copied().collect();
            return self.finish_styles(styles, fresh);
        }
        // Attribute-only fast path: find changed roots via subtree mutation
        // stamps and run the custom-property delta without the O(N)
        // `Elements::prepare` walk. Any unprovable case falls through below.
        if let Some(styles) = self.try_incremental_attribute_delta(
            doc,
            &sheets,
            viewport,
            interaction,
            dbg,
            dbg_start,
        ) {
            return styles;
        }
        let pass = parallel::Pass {
            doc, sheets: &sheets, index: &self.index, viewport, interaction, sizes: &self.sizes,
        };
        let lanes = parallel::available_lanes(doc, self.cpu_busy);
        // Shadow hosts, shadow-scoped nodes, and slotted light-DOM children
        // always recompute fresh (never_reuse), while pure light-DOM subtrees
        // safely reuse cached styles even when the document has shadow roots.
        let dirty_containers = std::mem::take(&mut self.dirty_containers);
        let interaction_changed = !self.interaction_matches(interaction);
        let t_prepare = dbg.then(std::time::Instant::now);
        let prepared_ok = self.nodes.prepare(
            doc,
            interaction,
            &self.index.relational,
            &self.siblings,
            &dirty_containers,
            interaction_changed,
        );
        if let Some(t) = t_prepare {
            eprintln!(
                "[style-debug] prepare: {:.2}ms invalid={} roots={} structural={}",
                t.elapsed().as_secs_f64() * 1000.0,
                self.nodes.invalid_count,
                self.nodes.changed_roots.len(),
                self.nodes.structural_changed
            );
        }
        if !prepared_ok {
            self.nodes = Elements::default();
            self.doc_epoch = doc.epoch.get();
            self.summary = StyleSummary::default();
            self.summary_valid = false;
            self.line_height_epoch = None;
            let styles = pass.run(doc.root(), None, lanes);
            let fresh: Vec<NodeId> = styles.keys().copied().collect();
            return self.finish_styles(styles, fresh);
        }
        // Localized delta path: when `prepare` invalidated only a small set of
        // elements (a class toggle on one leaf, an inline style edit, an added
        // child), recompute just those nodes against the already-cached entry
        // map instead of walking and filter-matching the whole document. Any
        // ambiguity (shadow trees, container reflow, large batches, SVG) falls
        // back to the full pass below.
        const FAST_DELTA_MAX: usize = 512;
        let invalid = self.nodes.invalid_nodes.clone();
        let delta_eligible = self.summary_valid
            && dirty_containers.is_empty()
            && !doc.has_shadow_trees()
            && self.nodes.invalid_count <= FAST_DELTA_MAX
            && invalid.len() == self.nodes.invalid_count
            && self.nodes.entries.iter().all(|(id, e)| {
                if e.invalid {
                    doc.as_element(*id).is_some_and(|el| {
                        el.namespace != Namespace::Svg && el.tag_name != "svg"
                    })
                } else {
                    e.style.is_some()
                }
            });
        if delta_eligible {
            let t_delta = dbg.then(std::time::Instant::now);
            let mut overlay: HashMap<NodeId, ComputedStyle> =
                HashMap::with_capacity(invalid.len());
            let mut ok = true;
            for &id in &invalid {
                // Descendants of a `display: none` ancestor are not part of
                // the cascade output; fall back to the pruning full walk.
                let mut anc = flat_parent(doc, id);
                while let Some(parent) = anc {
                    let hidden = overlay
                        .get(&parent)
                        .cloned()
                        .or_else(|| {
                            self.nodes.entries.get(&parent).and_then(|e| e.style.clone())
                        })
                        .is_some_and(|st| st.display == Display::None);
                    if hidden {
                        ok = false;
                        break;
                    }
                    anc = flat_parent(doc, parent);
                }
                if !ok {
                    break;
                }
                let style = compute_element_style_with_lookup(
                    doc,
                    doc.root(),
                    id,
                    &sheets,
                    &self.index,
                    viewport,
                    interaction,
                    &self.sizes,
                    |nid| {
                        if nid == id {
                            None
                        } else {
                            overlay
                                .get(&nid)
                                .cloned()
                                .or_else(|| self.nodes.entries.get(&nid).and_then(|e| e.style.clone()))
                        }
                    },
                );
                let old_hidden = self
                    .nodes
                    .entries
                    .get(&id)
                    .and_then(|e| e.style.as_ref())
                    .is_some_and(|s| s.display == Display::None);
                match style {
                    Some(style)
                        if style.display == Display::None
                            || (old_hidden && style.display != Display::None) =>
                    {
                        // Revealing or hiding a subtree changes which
                        // descendants belong to the cascade; let the full
                        // walk materialize/prune their Entries.
                        ok = false;
                        break;
                    }
                    Some(style) => {
                        overlay.insert(id, style);
                    }
                    None => {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                for (&id, style) in &overlay {
                    self.nodes.set_style_valid(id, style);
                }
                let mut styles = HashMap::with_capacity(self.nodes.entries.len());
                let mut summary = StyleSummary::default();
                for (&id, entry) in &self.nodes.entries {
                    let Some(style) = entry.style.as_ref() else {
                        ok = false;
                        break;
                    };
                    if entry.invalid && !overlay.contains_key(&id) {
                        ok = false;
                        break;
                    }
                    summary.add(style);
                    styles.insert(id, style.clone());
                }
                if ok {
                    self.summary = summary;
                    self.summary_valid = true;
                    self.last_recomputed = invalid.len();
                    self.last_fresh = invalid;
                    if let (Some(t), Some(start)) = (t_delta, dbg_start) {
                        eprintln!(
                            "[style-debug] fast-delta: {:.2}ms recomputed={} total={:.2}ms",
                            t.elapsed().as_secs_f64() * 1000.0,
                            self.last_recomputed,
                            start.elapsed().as_secs_f64() * 1000.0
                        );
                    }
                    return styles;
                }
                // Should be unreachable after the eligibility check; keep the
                // cache consistent and fall through to the full pass.
            }
        }
        if invalid.len() > FAST_DELTA_MAX && dirty_containers.is_empty() {
            let t_var = dbg.then(std::time::Instant::now);
            if let Some(styles) = Self::try_variable_delta(
                doc,
                &sheets,
                viewport,
                interaction,
                &invalid,
                &self.index,
                &self.sizes,
                lanes,
                &self.siblings,
                &mut self.nodes,
                &mut self.summary,
                self.summary_valid,
                &mut self.last_recomputed,
                &mut self.last_fresh,
            ) {
                if let (Some(t), Some(start)) = (t_var, dbg_start) {
                    eprintln!(
                        "[style-debug] variable-delta: {:.2}ms recomputed={} total={:.2}ms",
                        t.elapsed().as_secs_f64() * 1000.0,
                        self.last_recomputed,
                        start.elapsed().as_secs_f64() * 1000.0
                    );
                    super::perf_debug::report("variable-delta");
                }
                return styles;
            }
            if let Some(t) = t_var {
                eprintln!(
                    "[style-debug] variable-delta REFUSED: {:.2}ms invalid={}",
                    t.elapsed().as_secs_f64() * 1000.0,
                    invalid.len()
                );
            }
        }
        let t_pass = dbg.then(std::time::Instant::now);
        let styles = pass.run(doc.root(), Some(&mut self.nodes), lanes);
        let fresh = self.nodes.take_fresh_nodes();
        // A sheet change can reveal a previously pruned `display: none`
        // subtree (or hide a visible one) after `prepare` already ran. The
        // full pass styled the exact live set; rebuild entries when their set
        // diverged so `entries.len() == summary.count` holds on the next pass.
        if !doc.has_shadow_trees()
            && (styles.len() != self.nodes.entries.len()
                || styles.keys().any(|id| !self.nodes.entries.contains_key(id)))
        {
            let mut rebuilt = Elements::default();
            if rebuilt.populate(
                doc,
                interaction,
                &self.index.relational,
                &self.siblings,
                &styles,
            ) {
                self.nodes = rebuilt;
            } else {
                self.nodes = Elements::default();
            }
            self.doc_epoch = doc.epoch.get();
        }
        if let (Some(t), Some(start)) = (t_pass, dbg_start) {
            eprintln!(
                "[style-debug] full-pass: {:.2}ms fresh={} total={:.2}ms",
                t.elapsed().as_secs_f64() * 1000.0,
                fresh.len(),
                start.elapsed().as_secs_f64() * 1000.0
            );
            super::perf_debug::report("full-pass");
        }
        self.finish_styles(styles, fresh)
    }

    /// Incremental cascade for a large set of invalid nodes whose root cause
    /// is a small number of attribute-only changes (typically a class toggle
    /// on `body`/`:root` that rewrites CSS custom properties). Only elements
    /// whose own declarations depend on a changed variable, that inherit a
    /// changed non-custom property, that match an affected selector, or that
    /// declare local custom properties are recomputed; everything else keeps
    /// its computed values with the inherited custom-property scope patched.
    /// Returns `None` whenever anything cannot be proven exactly.
    #[allow(clippy::too_many_arguments)]
    fn try_variable_delta(
        doc: &Document,
        sheets: &[&Stylesheet],
        viewport: MediaViewport,
        interaction: &InteractionState,
        invalid: &[NodeId],
        index: &RuleIndex,
        sizes: &crate::container::Sizes,
        lanes: usize,
        siblings: &SiblingIndex,
        nodes: &mut Elements,
        summary: &mut StyleSummary,
        summary_valid: bool,
        last_recomputed: &mut usize,
        last_fresh: &mut Vec<NodeId>,
    ) -> Option<HashMap<NodeId, ComputedStyle>> {
        if !summary_valid
            || invalid.len() < 2
            || invalid.len() != nodes.invalid_count
            || nodes.changed_roots.is_empty()
            || nodes.changed_roots.len() > 8192
            || nodes.structural_changed
            || nodes.other_own_changes
            || nodes.relations_changed
            || doc.has_shadow_trees()
        {
            return None;
        }
        let changed = std::mem::take(&mut nodes.changed_roots);
        if changed.is_empty()
            || changed
                .iter()
                .any(|(_, old)| old.namespace == Namespace::Svg || old.tag_name == "svg")
        {
            return None;
        }
        // Every invalid node must be a plain light-DOM element with a cached
        // style whose entry is still present.
        for &id in invalid {
            let e = nodes.entries.get(&id)?;
            e.style.as_ref()?;
            let el = doc.as_element(id)?;
            if el.namespace == Namespace::Svg || el.tag_name == "svg" {
                return None;
            }
        }
        let changed_ids: Vec<NodeId> = changed.iter().map(|(id, _)| *id).collect();
        // `prepare` already refreshed cached relation bits, so the live-vs-
        // cached comparison cannot detect a flip here. Only when no relation
        // state can change at all (no relational selectors) or the delta can
        // prove that no relation-relevant structure is affected (simple
        // relations, non-sibling argument; see below) may it continue.
        if !index.relational.is_empty()
            && !relational_matches_unchanged(doc, interaction, &index.relational, nodes, &changed_ids)
        {
            return None;
        }
        // Following siblings invalidated by `+` / `~` triggers of a changed
        // root must become explicit roots: the changed root's subtree walk
        // does not reach them.
        let mut forced: HashSet<NodeId> = HashSet::new();
        for (id, old) in &changed {
            let Some(new_el) = doc.as_element(*id) else {
                return None;
            };
            let trigger = siblings.classify(old) | siblings.classify(new_el);
            if trigger == 0 {
                continue;
            }
            let mut all = trigger & SIBLING_SUBSEQUENT != 0;
            let mut next = trigger & SIBLING_NEXT != 0;
            let mut cur = doc.nodes[id.0].next_sibling;
            while let Some(sib) = cur {
                if doc.as_element(sib).is_some() {
                    if !all && !next {
                        break;
                    }
                    if forced.len() >= 512 {
                        return None;
                    }
                    forced.insert(sib);
                    if !all {
                        let sib_entry = nodes.entries.get(&sib)?;
                        let sib_trigger = sib_entry.sibling_trigger | sib_entry.sibling_mask;
                        if sib_trigger & SIBLING_SUBSEQUENT != 0 {
                            all = true;
                        } else if sib_trigger & SIBLING_NEXT == 0 {
                            next = false;
                        }
                    }
                }
                cur = doc.nodes[sib.0].next_sibling;
            }
        }
        let must_resolve = std::mem::take(&mut nodes.must_resolve);
        Self::run_attribute_delta(
            doc,
            sheets,
            viewport,
            interaction,
            index,
            sizes,
            lanes,
            nodes,
            changed,
            &forced,
            Some(invalid),
            Some(&must_resolve),
            summary,
            last_recomputed,
            last_fresh,
        )
    }

    /// Shared custom-property/attribute delta cascade. `changed` holds the
    /// pre-change element data of attribute-only roots; `forced` holds extra
    /// roots invalidated by sibling combinators (`+` / `~`). Returns `None`
    /// whenever any dependency cannot be proven exactly.
    #[allow(clippy::too_many_arguments)]
    fn run_attribute_delta(
        doc: &Document,
        sheets: &[&Stylesheet],
        viewport: MediaViewport,
        interaction: &InteractionState,
        index: &RuleIndex,
        sizes: &crate::container::Sizes,
        lanes: usize,
        nodes: &mut Elements,
        changed: Vec<(NodeId, ElementData)>,
        forced: &HashSet<NodeId>,
        expected_invalid: Option<&[NodeId]>,
        must_resolve: Option<&[NodeId]>,
        summary: &mut StyleSummary,
        last_recomputed: &mut usize,
        last_fresh: &mut Vec<NodeId>,
    ) -> Option<HashMap<NodeId, ComputedStyle>> {
        if (changed.is_empty() && forced.is_empty())
            || changed.len() > 8192
            || forced.len() > 8192
            || doc.has_shadow_trees()
            || sheets
                .iter()
                .any(|sheet| sheet.scope.is_some() || !sheet.scope_limits.is_empty())
            || changed
                .iter()
                .any(|(_, old)| old.namespace == Namespace::Svg || old.tag_name == "svg")
        {
            return None;
        }
        let html = doc.document_element()?;
        let changed_index: HashMap<NodeId, usize> = changed
            .iter()
            .enumerate()
            .map(|(i, (id, _))| (*id, i))
            .collect();
        // Index the attribute differences of the changed roots so descendant
        // selectors are invalidated only when an ancestor compound can actually
        // change its match, not for every class carried by a changed element.
        let changes = ChangedParts::build(doc, &changed)?;
        let subjects = build_subjects(doc, sheets, viewport, &changed, &changed_index, &changes)?;
        // Topmost roots among changed and sibling-forced nodes.
        let mut candidates: Vec<NodeId> = changed.iter().map(|(id, _)| *id).collect();
        let mut forced_sorted: Vec<NodeId> = forced.iter().copied().collect();
        forced_sorted.sort_unstable_by_key(|id| id.0);
        for id in forced_sorted {
            if !candidates.contains(&id) {
                candidates.push(id);
            }
        }
        let candidate_set: HashSet<NodeId> = candidates.iter().copied().collect();
        let mut roots: Vec<NodeId> = Vec::new();
        for id in candidates {
            let mut nested = false;
            let mut cur = flat_parent(doc, id);
            while let Some(anc) = cur {
                if candidate_set.contains(&anc) {
                    nested = true;
                    break;
                }
                cur = flat_parent(doc, anc);
            }
            if !nested {
                roots.push(id);
            }
        }
        if roots.is_empty() {
            return None;
        }
        let filter_tree = !doc.has_shadow_trees();
        let overlay_cap = changed
            .len()
            .saturating_mul(8)
            .max(16)
            .min(nodes.entries.len().max(16));
        let mut overlay: HashMap<NodeId, ComputedStyle> = HashMap::with_capacity(overlay_cap);
        let mut recomputed: Vec<NodeId> = Vec::new();
        let mut patched: Vec<NodeId> = Vec::new();
        // Allow the delta while it still skips a meaningful share of the
        // document; recomputing nearly everything is cheaper as a full pass.
        let mut budget = DeltaBudget::new(summary.count.max(1));
        let dbg = super::perf_debug::enabled();
        let t_traverse = dbg.then(std::time::Instant::now);
        for root in roots {
            // Reconstruct the ancestor chain's effective styles and cascade state.
            let mut chain = Vec::new();
            if root != html {
                let mut cur = flat_parent(doc, root);
                while let Some(id) = cur {
                    if doc.as_element(id).is_some() {
                        chain.push(id);
                    }
                    if id == html {
                        break;
                    }
                    cur = flat_parent(doc, id);
                    if chain.len() > 512 {
                        return None;
                    }
                }
                if chain.last().copied() != Some(html) {
                    return None;
                }
                chain.reverse();
            }
            let mut parent_style = ComputedStyle::default();
            let mut root_font_size = 16.0f32;
            let mut item = false;
            let mut inlinify = false;
            let mut anc_filter = Filter::default();
            let mut containers = crate::container::Context::new(&sizes, viewport);
            if root != html {
                for anc in chain {
                    let st = nodes.entries.get(&anc)?.style.clone()?;
                    let filter = if filter_tree {
                        Filter::element(anc_filter, doc.as_element(anc)?)
                    } else {
                        Filter::unrestricted()
                    };
                    containers.enter(anc, &st);
                    item = matches!(
                        st.display,
                        Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
                    ) || (item && st.display == Display::Contents);
                    inlinify = st.display.is_ruby_container()
                        || (inlinify && matches!(st.display, Display::Contents | Display::Inline));
                    anc_filter = filter;
                    if anc == html {
                        root_font_size = st.font_size.max(1.0);
                    }
                    parent_style = st;
                }
                if parent_style.display == Display::None {
                    return None;
                }
            }
            let parent_old_custom = parent_style.custom_props.clone();
            let parent_new_custom = parent_style.custom_props.clone();
            let depth = if root == html { 0 } else { chain_len(doc, root)? };
            let incoming = VarDeltaNames::default();
            let mut cand_buf: Vec<&IndexedRule> = Vec::with_capacity(64);
            let split_depth = if lanes >= 2 { 2 } else { 0 };
            variable_delta_visit(
                doc,
                root,
                &parent_style,
                &parent_old_custom,
                &parent_new_custom,
                depth,
                item,
                item,
                inlinify,
                inlinify,
                anc_filter,
                &incoming,
                false,
                false,
                false,
                false,
                &mut root_font_size,
                &index,
                viewport,
                interaction,
                sheets,
                &nodes,
                &changed_index,
                forced,
                &subjects,
                &mut overlay,
                &mut containers,
                &mut cand_buf,
                &mut recomputed,
                &mut patched,
                &mut budget,
                split_depth,
                lanes,
            )?;
        }
        if changed.iter().any(|(id, _)| !overlay.contains_key(id))
            || forced.iter().any(|id| !overlay.contains_key(id))
        {
            return None;
        }
        if let Some(expected) = expected_invalid
            && expected.iter().any(|id| !overlay.contains_key(id))
        {
            return None;
        }
        // Directly invalidated nodes (changed roots, sibling/order targets,
        // relation flips) must have been actually recomputed or explicitly
        // patched. A cloned old style in `overlay` is not proof of freshness.
        let resolved_set: HashSet<NodeId> = recomputed
            .iter()
            .chain(patched.iter())
            .copied()
            .collect();
        if let Some(required) = must_resolve {
            for &id in required {
                if !overlay.contains_key(&id) || !resolved_set.contains(&id) {
                    return None;
                }
            }
        }
        let traverse_ms = t_traverse.map(|t| t.elapsed().as_secs_f64() * 1000.0);
        let t_map = dbg.then(std::time::Instant::now);
        let mut styles = HashMap::with_capacity(nodes.entries.len());
        for (&id, entry) in &nodes.entries {
            let style = overlay
                .get(&id)
                .or(entry.style.as_ref())?
                .clone();
            styles.insert(id, style);
        }
        let map_ms = t_map.map(|t| t.elapsed().as_secs_f64() * 1000.0);
        let t_commit = dbg.then(std::time::Instant::now);
        let mut changed_nodes = Vec::with_capacity(overlay.len());
        // Only nodes that ran the full cascade can change the aggregate
        // summary flags; inherited color/custom-property patches keep motion,
        // container, ch, float, line-height and image-asset fields intact.
        let recomputed_set: HashSet<NodeId> = recomputed.iter().copied().collect();
        for (&id, style) in &overlay {
            let Some(entry) = nodes.entries.get_mut(&id) else {
                continue;
            };
            let changed = match entry.style.as_ref() {
                Some(old) if old.same_data(style) => false,
                Some(old) => {
                    if recomputed_set.contains(&id) {
                        summary.remove(old);
                        summary.add(style);
                    }
                    true
                }
                None => {
                    summary.add(style);
                    true
                }
            };
            if changed {
                changed_nodes.push(id);
            }
            entry.style = Some(style.clone());
            entry.invalid = false;
        }
        if !index.relational.is_empty() {
            for &id in &recomputed {
                if doc.as_element(id).is_none() {
                    continue;
                }
                if let Some(entry) = nodes.entries.get_mut(&id) {
                    entry.relations = Relation::evaluate(&index.relational, doc, id, interaction);
                }
            }
        }
        if let (Some(traverse_ms), Some(map_ms), Some(tc)) = (traverse_ms, map_ms, t_commit) {
            eprintln!(
                "[style-debug] delta-split: traverse={traverse_ms:.2}ms map={map_ms:.2}ms commit={:.2}ms overlay={} recomputed={}",
                tc.elapsed().as_secs_f64() * 1000.0,
                overlay.len(),
                recomputed.len()
            );
        }
        *last_recomputed = recomputed.len();
        *last_fresh = changed_nodes;
        Some(styles)
    }

    /// Attribute-only fast path: detects changed nodes through
    /// `Document::subtree_mutation` stamps (O(changed path), not O(document))
    /// and runs the custom-property delta without the full `Elements::prepare`
    /// walk. Returns `None` to fall back to the regular prepare/full-pass path.
    fn try_incremental_attribute_delta(
        &mut self,
        doc: &Document,
        sheets: &[&Stylesheet],
        viewport: MediaViewport,
        interaction: &InteractionState,
        dbg: bool,
        dbg_start: Option<std::time::Instant>,
    ) -> Option<HashMap<NodeId, ComputedStyle>> {
        if !self.summary_valid
            || self.nodes.entries.is_empty()
            || self.nodes.entries.len() != self.summary.count
            || !self.dirty_containers.is_empty()
            || doc.has_shadow_trees()
            || sheets
                .iter()
                .any(|sheet| sheet.scope.is_some() || !sheet.scope_limits.is_empty())
            || self.last_interaction.as_ref() != Some(interaction)
            || self.last_fullscreen.as_deref() != Some(doc.fullscreen.as_slice())
            || self.last_modal_dialogs.as_deref() != Some(doc.modal_dialogs.as_slice())
        {
            return None;
        }
        let t_detect = dbg.then(std::time::Instant::now);
        let detection = detect_attribute_changes(
            &self.nodes,
            doc,
            interaction,
            &self.siblings,
            self.root_stamp,
        );
        let detect_ms = t_detect.map(|t| t.elapsed().as_secs_f64() * 1000.0);
        match detection {
            Detection::Unsupported => {
                if let Some(ms) = detect_ms {
                    eprintln!("[style-debug] incremental-delta REFUSED: detect={ms:.2}ms");
                }
                None
            }
            Detection::Unchanged { visited } => {
                let mut styles = HashMap::with_capacity(self.nodes.entries.len());
                for (&id, entry) in &self.nodes.entries {
                    if entry.invalid {
                        return None;
                    }
                    let style = entry.style.as_ref()?;
                    styles.insert(id, style.clone());
                }
                for id in visited {
                    if let Some(entry) = self.nodes.entries.get_mut(&id) {
                        entry.stamp = doc.subtree_mutation(id);
                        if let Some(el) = doc.as_element(id) {
                            entry.element = el.clone();
                        }
                    }
                }
                self.nodes.dom_generation = doc.dirty_generation;
                self.nodes.invalid_count = 0;
                self.last_recomputed = 0;
                self.last_fresh.clear();
                if let (Some(ms), Some(start)) = (detect_ms, dbg_start) {
                    eprintln!(
                        "[style-debug] incremental-delta noop: detect={ms:.2}ms total={:.2}ms",
                        start.elapsed().as_secs_f64() * 1000.0
                    );
                }
                Some(styles)
            }
            Detection::Changed {
                changes,
                visited,
                forced,
            } => {
                let changed_ids: Vec<NodeId> = changes.iter().map(|change| change.node).collect();
                if !relational_matches_unchanged(
                    doc,
                    interaction,
                    &self.index.relational,
                    &self.nodes,
                    &changed_ids,
                ) {
                    if let Some(ms) = detect_ms {
                        eprintln!(
                            "[style-debug] incremental-delta REFUSED: relation changed detect={ms:.2}ms changed={}",
                            changes.len()
                        );
                    }
                    return None;
                }
                let changed: Vec<(NodeId, ElementData)> = changes
                    .iter()
                    .map(|change| (change.node, change.old.clone()))
                    .collect();
                let mut last_recomputed = 0usize;
                let mut last_fresh = Vec::new();
                let mut summary = std::mem::take(&mut self.summary);
                let lanes = parallel::available_lanes(doc, self.cpu_busy);
                let result = Self::run_attribute_delta(
                    doc,
                    sheets,
                    viewport,
                    interaction,
                    &self.index,
                    &self.sizes,
                    lanes,
                    &mut self.nodes,
                    changed,
                    &forced,
                    None,
                    None,
                    &mut summary,
                    &mut last_recomputed,
                    &mut last_fresh,
                );
                let Some(styles) = result else {
                    self.summary = summary;
                    if let Some(ms) = detect_ms {
                        eprintln!(
                            "[style-debug] incremental-delta REFUSED: detect={ms:.2}ms changed={} forced={}",
                            changes.len(),
                            forced.len()
                        );
                    }
                    return None;
                };
                self.summary = summary;
                self.summary_valid = true;
                self.last_recomputed = last_recomputed;
                self.last_fresh = last_fresh;
                for change in &changes {
                    if let Some(entry) = self.nodes.entries.get_mut(&change.node) {
                        entry.element = change.new.clone();
                        entry.sibling_mask = change.new_mask;
                        entry.sibling_trigger = change.old_mask | change.new_mask;
                        entry.own_changed = true;
                    }
                }
                for id in visited {
                    if let Some(entry) = self.nodes.entries.get_mut(&id) {
                        entry.stamp = doc.subtree_mutation(id);
                        // Sync non-style ElementData fields refreshed in place.
                        if let Some(el) = doc.as_element(id) {
                            entry.element = el.clone();
                        }
                    }
                }
                self.nodes.dom_generation = doc.dirty_generation;
                self.nodes.invalid_count = 0;
                self.nodes.invalid_nodes.clear();
                self.nodes.changed_roots.clear();
                self.nodes.structural_changed = false;
                self.nodes.other_own_changes = false;
                if let (Some(ms), Some(start)) = (detect_ms, dbg_start) {
                    eprintln!(
                        "[style-debug] incremental-delta: detect={ms:.2}ms recomputed={} changed={} forced={} total={:.2}ms",
                        self.last_recomputed,
                        changes.len(),
                        forced.len(),
                        start.elapsed().as_secs_f64() * 1000.0
                    );
                    super::perf_debug::report("incremental-delta");
                }
                Some(styles)
            }
        }
    }

    fn finish_styles(
        &mut self,
        styles: HashMap<NodeId, ComputedStyle>,
        fresh: Vec<NodeId>,
    ) -> HashMap<NodeId, ComputedStyle> {
        self.summary = StyleSummary::recompute(&styles);
        self.summary_valid = true;
        self.last_recomputed = styles.len();
        self.last_fresh = fresh;
        styles
    }

    /// Fast O(|changed_path|) localized style recomputation when ONLY
    /// `interaction.hovered` changed (unchanged DOM, stylesheets, viewport,
    /// container sizes, focus/active/visited).
    ///
    /// Returns `Some(updated_nodes)` containing only the recomputed nodes (typically
    /// 2-20 nodes instead of 15,000+), or `None` when a full `compute()` fallback
    /// is required (e.g. `:has(:hover)`, container sizes, `display: none` toggle,
    /// or huge hovered subtrees).
    pub fn compute_hover_delta(
        &mut self,
        doc: &Document,
        author: &[Rc<Stylesheet>],
        viewport: MediaViewport,
        interaction: &InteractionState,
        changed_nodes: &[NodeId],
        current_styles: &HashMap<NodeId, ComputedStyle>,
    ) -> Option<HashMap<NodeId, ComputedStyle>> {
        if !self.covers(author, viewport)
            || self.has_sizes()
            || self.hover.has_hover
        {
            return None;
        }
        if changed_nodes.is_empty() {
            return Some(HashMap::new());
        }
        let root_html = doc.document_element()?;
        let mut root_font_size = current_styles.get(&root_html)?.font_size.max(1.0);
        // Validate every changed node is a styled element in the current snapshot.
        for &id in changed_nodes {
            if !current_styles.contains_key(&id) || doc.as_element(id).is_none() {
                return None;
            }
        }
        if !self.hover.any_hover {
            for &id in changed_nodes {
                if let Some(entry) = self.nodes.entries.get_mut(&id) {
                    entry.state.flags[8] = interaction.hovered.contains(&id);
                }
            }
            return Some(HashMap::new());
        }

        let has_shadows = doc.has_shadow_trees();
        let filter_tree = !has_shadows;
        let dom_unchanged = self.nodes.dom_generation == doc.dirty_generation;
        let changed_set: HashSet<NodeId> = changed_nodes.iter().copied().collect();
        let mut work_roots: Vec<NodeId> = Vec::with_capacity(changed_nodes.len() * 2);
        let mut work_seen: HashSet<NodeId> = HashSet::with_capacity(changed_nodes.len() * 2);
        let mut sibling_subtrees = HashSet::new();
        let mut push_root = |id: NodeId| {
            if work_seen.insert(id) {
                work_roots.push(id);
            }
        };

        for &id in changed_nodes {
            push_root(id);
            if self.hover.sibling_next.is_empty() && self.hover.sibling_subsequent.is_empty() {
                continue;
            }
            let el = doc.as_element(id)?;
            let ef = Filter::element(Filter::default(), el);
            let subtree = self.hover.sibling_subtree.iter().any(|f| ef.permits(*f));
            let match_subseq = self
                .hover
                .sibling_subsequent
                .iter()
                .any(|f| ef.permits(*f));
            if match_subseq {
                let mut cur = doc.nodes[id.0].next_sibling;
                let mut added = 0usize;
                while let Some(sib) = cur {
                    if doc.as_element(sib).is_some() && current_styles.contains_key(&sib) {
                        if added >= 256 {
                            return None;
                        }
                        push_root(sib);
                        if subtree { sibling_subtrees.insert(sib); }
                        added += 1;
                    }
                    cur = doc.nodes[sib.0].next_sibling;
                }
            } else if self.hover.sibling_next.iter().any(|f| ef.permits(*f)) {
                let mut cur = doc.nodes[id.0].next_sibling;
                while let Some(sib) = cur {
                    if doc.as_element(sib).is_some() {
                        if current_styles.contains_key(&sib) {
                            push_root(sib);
                            if subtree { sibling_subtrees.insert(sib); }
                        }
                        break;
                    }
                    cur = doc.nodes[sib.0].next_sibling;
                }
            }
        }

        // Order roots shallowest-first in the flat tree so ancestor recomputation precedes descendants.
        let depth_of = |mut n: NodeId| -> usize {
            let mut d = 0usize;
            while let Some(p) = flat_parent(doc, n) {
                d += 1;
                n = p;
                if d > 512 {
                    break;
                }
            }
            d
        };
        work_roots.sort_by_key(|&id| depth_of(id));

        let sheets: Vec<_> = std::iter::once(ua_stylesheet())
            .chain(author.iter().map(Rc::as_ref))
            .collect();
        let root_default = ComputedStyle::default();
        let containers = crate::container::Context::new(&self.sizes, viewport);
        let mut cand_buf = Vec::with_capacity(64);
        let mut updated: HashMap<NodeId, ComputedStyle> = HashMap::with_capacity(work_roots.len() * 2);
        let mut visited: HashSet<NodeId> = HashSet::with_capacity(work_roots.len() * 2);

        for root_id in work_roots {
            if visited.contains(&root_id) {
                continue;
            }
            // Build flat-tree ancestor chain from <html> down to flat_parent(root_id).
            let mut chain: Vec<NodeId> = Vec::with_capacity(16);
            let mut cur = if root_id == root_html {
                None
            } else {
                flat_parent(doc, root_id)
            };
            while let Some(p) = cur {
                if doc.as_element(p).is_some() {
                    chain.push(p);
                }
                if p == root_html {
                    break;
                }
                if chain.len() > 512 {
                    return None;
                }
                cur = flat_parent(doc, p);
            }
            if root_id != root_html && chain.last().copied() != Some(root_html) {
                return None;
            }
            chain.reverse();

            let mut anc_filter = Filter::default();
            let mut parent_items = false;
            let mut parent_inlinify = false;
            for &anc in &chain {
                if filter_tree
                    && let Some(el) = doc.as_element(anc)
                {
                    anc_filter = Filter::element(anc_filter, el);
                }
                let st = updated
                    .get(&anc)
                    .or_else(|| current_styles.get(&anc))?;
                parent_items = matches!(
                    st.display,
                    Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
                ) || (parent_items && st.display == Display::Contents);
                parent_inlinify = st.display.is_ruby_container()
                    || (parent_inlinify
                        && matches!(st.display, Display::Contents | Display::Inline));
            }
            let parent_id = chain.last().copied();
            let start_depth = chain.len();

            let mut stack = vec![(root_id, parent_id, start_depth, parent_items, parent_inlinify, anc_filter, false)];
            while let Some((node, parent, depth, item, inlinify, ancestor_filter, force_descend)) = stack.pop() {
                if !visited.insert(node) {
                    continue;
                }
                let Some(el) = doc.as_element(node) else {
                    continue;
                };
                let filter = if filter_tree {
                    Filter::element(ancestor_filter, el)
                } else {
                    Filter::unrestricted()
                };
                let inherited = parent
                    .and_then(|id| updated.get(&id).or_else(|| current_styles.get(&id)))
                    .unwrap_or(&root_default);
                let mut style = compute_node(
                    doc,
                    node,
                    inherited,
                    &mut root_font_size,
                    node == root_html,
                    &self.index,
                    viewport,
                    interaction,
                    filter,
                    &mut cand_buf,
                    &sheets,
                    &containers,
                );
                adjust_box(doc, node, node == root_html, item, inlinify, viewport, &mut style);
                let old_opt = current_styles.get(&node);
                if node == root_html
                    && old_opt.is_some_and(|o| (o.font_size - style.font_size).abs() > 1e-4)
                {
                    // Root `rem` unit changed; fall back to full document cascade.
                    return None;
                }
                let was_hidden = old_opt.is_some_and(|o| o.display == Display::None);
                let is_hidden = style.display == Display::None;
                if was_hidden != is_hidden {
                    // Toggling `display: none` reveals or hides descendants; run full cascade.
                    return None;
                }
                let own_differs = old_opt.is_none_or(|o| hover_style_differs(o, &style));
                let node_matches_anc_hover = changed_set.contains(&node) && {
                    let is_host = has_shadows && doc.shadow_root(node).is_some();
                    let ef = Filter::element(Filter::default(), el);
                    self.hover.ancestor_or_vars.iter().any(|f| ef.permits(*f))
                        || (has_shadows && self.hover.host_context_hover)
                        || (is_host && self.hover.host_descendant_hover)
                        || (is_host && self.hover.part_hover.iter().any(|f| ef.permits(*f)))
                        || (has_shadows && self.hover.slot_hover && doc.is_slot(node))
                };
                let next_force = force_descend || node_matches_anc_hover || sibling_subtrees.contains(&node);
                let items = matches!(
                    style.display,
                    Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
                ) || (item && style.display == Display::Contents);
                let next_inlinify = style.display.is_ruby_container()
                    || (inlinify && matches!(style.display, Display::Contents | Display::Inline));
                let descend = next_force || own_differs;
                updated.insert(node, style);
                if descend && depth < 512 {
                    if is_hidden {
                        // Hidden subtrees only contain styled SVG paths; skip non-SVG hidden children.
                        if dom_unchanged
                            && self
                                .nodes
                                .entries
                                .get(&node)
                                .is_some_and(|e| e.svg_descendants == Some(false))
                        {
                            continue;
                        }
                        let mut children: Vec<NodeId> = doc
                            .flat_elements(node)
                            .into_iter()
                            .filter(|c| current_styles.contains_key(c))
                            .collect();
                        children.reverse();
                        for child in children {
                            stack.push((child, Some(node), depth + 1, items, next_inlinify, filter, next_force));
                        }
                        continue;
                    }
                    if updated.len() > 2048 {
                        // Huge subtree hover (e.g. body:hover changing color); fall back cleanly.
                        return None;
                    }
                    let mut children = doc.flat_elements(node);
                    children.reverse();
                    for child in children {
                        stack.push((child, Some(node), depth + 1, items, next_inlinify, filter, next_force));
                    }
                }
            }
        }

        // Atomic commit into `self.nodes.entries` now that localized recompute succeeded.
        for (&id, st) in &updated {
            if let Some(entry) = self.nodes.entries.get_mut(&id) {
                entry.state.flags[8] = interaction.hovered.contains(&id);
                if !entry.never_reuse {
                    entry.style = Some(st.clone());
                    entry.invalid = false;
                }
            }
        }
        // Hover recomputed nodes bypassed `compute`; drop the persistent pure
        // map so the next full pass rebuilds consistent summary counters.
        // `last_interaction`/`root_stamp` are updated only by
        // `note_hover_committed` once the caller confirms the delta is
        // paint/layer-only and the published snapshot was patched; a
        // layout-affecting hover keeps them stale so geometry reads cannot
        // early-return a stale layout.
        self.summary_valid = false;
        self.line_height_epoch = None;
        self.last_fresh.clear();
        for &id in changed_nodes {
            if let Some(entry) = self.nodes.entries.get_mut(&id) {
                entry.state.flags[8] = interaction.hovered.contains(&id);
            }
        }

        Some(updated)
    }
}

/// Conservative equality check between an old and freshly computed `ComputedStyle`
/// during localized `:hover` recomputation. Returns `true` if ANY inherited, layout,
/// stacking, animation, or visual property differs.
fn hover_style_differs(old: &ComputedStyle, new: &ComputedStyle) -> bool {
    if std::sync::Arc::ptr_eq(&old.0, &new.0) {
        return false;
    }
    old.display != new.display
        || old.box_sizing != new.box_sizing
        || old.position != new.position
        || old.top != new.top
        || old.right != new.right
        || old.bottom != new.bottom
        || old.left != new.left
        || old.z_index != new.z_index
        || old.has_z_index != new.has_z_index
        || old.transforms != new.transforms
        || old.motion != new.motion
        || old.stacking_context_flags() != new.stacking_context_flags()
        || old.float != new.float
        || old.clear != new.clear
        || old.width != new.width
        || old.min_width != new.min_width
        || old.max_width != new.max_width
        || old.height != new.height
        || old.min_height != new.min_height
        || old.max_height != new.max_height
        || old.margin_top != new.margin_top
        || old.margin_right != new.margin_right
        || old.margin_bottom != new.margin_bottom
        || old.margin_left != new.margin_left
        || old.padding_top != new.padding_top
        || old.padding_right != new.padding_right
        || old.padding_bottom != new.padding_bottom
        || old.padding_left != new.padding_left
        || old.border_top_width != new.border_top_width
        || old.border_right_width != new.border_right_width
        || old.border_bottom_width != new.border_bottom_width
        || old.border_left_width != new.border_left_width
        || old.border_top_color != new.border_top_color
        || old.border_right_color != new.border_right_color
        || old.border_bottom_color != new.border_bottom_color
        || old.border_left_color != new.border_left_color
        || old.border_radius != new.border_radius
        || old.border_radius_len != new.border_radius_len
        || old.color != new.color
        || old.background_color != new.background_color
        || old.background_image_url != new.background_image_url
        || old.background_pattern != new.background_pattern
        || old.background_pos_x != new.background_pos_x
        || old.background_pos_y != new.background_pos_y
        || old.background_layers != new.background_layers
        || old.background_gradient != new.background_gradient
        || old.fill != new.fill
        || old.stroke != new.stroke
        || old.vector != new.vector
        || old.opacity != new.opacity
        || old.filters != new.filters
        || old.visibility_hidden != new.visibility_hidden
        || old.overflow_x != new.overflow_x
        || old.overflow_y != new.overflow_y
        || old.font_family != new.font_family
        || old.font_size != new.font_size
        || old.font_weight != new.font_weight
        || old.font_features != new.font_features
        || old.italic != new.italic
        || (!(old.has_normal_line_height() && new.has_normal_line_height())
            && old.line_height != new.line_height)
        || old.letter_spacing != new.letter_spacing
        || old.text_align != new.text_align
        || old.direction_rtl != new.direction_rtl
        || old.underline != new.underline
        || old.explicit_decoration_inherit != new.explicit_decoration_inherit
        || old.line_through != new.line_through
        || old.text_transform != new.text_transform
        || old.white_space != new.white_space
        || old.text_wrap_balance != new.text_wrap_balance
        || old.list_style_type != new.list_style_type
        || old.border_collapse != new.border_collapse
        || old.border_spacing != new.border_spacing
        || old.border_spacing_y != new.border_spacing_y
        || old.caption_bottom != new.caption_bottom
        || old.cursor_pointer != new.cursor_pointer
        || old.cursor != new.cursor
        || old.outline_none != new.outline_none
        || old.outline_visible != new.outline_visible
        || old.outline_width != new.outline_width
        || old.outline_color != new.outline_color
        || old.outline_offset != new.outline_offset
        || old.pointer_events_none != new.pointer_events_none
        || old.pointer_events != new.pointer_events
        || old.dark_color_scheme != new.dark_color_scheme
        || old.text_shadow != new.text_shadow
        || old.box_shadows != new.box_shadows
        || old.before_content != new.before_content
        || old.after_content != new.after_content
        || match (&old.before_block, &new.before_block) {
            (Some(a), Some(b)) => hover_style_differs(a, b),
            (None, None) => false,
            _ => true,
        }
        || match (&old.after_block, &new.after_block) {
            (Some(a), Some(b)) => hover_style_differs(a, b),
            (None, None) => false,
            _ => true,
        }
        || old.after_positioned != new.after_positioned
        || old.mask_image_url != new.mask_image_url
        || old.mask_gradients != new.mask_gradients
        || old.content_url != new.content_url
        || old.appearance_none != new.appearance_none
        || old.accent_color != new.accent_color
        || old.width_intrinsic != new.width_intrinsic
        || old.min_width_intrinsic != new.min_width_intrinsic
        || old.max_width_intrinsic != new.max_width_intrinsic
        || old.height_intrinsic != new.height_intrinsic
        || old.clip_rect != new.clip_rect
        || old.clip_inset != new.clip_inset
        || old.clip_path != new.clip_path
        || old.object_fit != new.object_fit
        || old.object_position != new.object_position
}

// Compare exact feature values instead of using a lossy hash to authorize reuse.
#[derive(PartialEq, Eq, Clone, Copy)]
struct State {
    namespace: Namespace,
    parent: Option<NodeId>,
    flags: [bool; 14],
}

/// How a parent's element-children list changed since the previous pass.
/// Append/truncate shapes let the cascade skip surviving siblings whose
/// index, preceding set, and neighbours are provably unchanged.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OrderShape {
    /// List identical to the previous pass.
    Same,
    /// Previous list is a strict prefix: children only appended at the end.
    Append { from: usize },
    /// New list is a strict prefix of the old: children removed from the end.
    Truncate { last_kept: usize },
    /// Insert, removal, reorder, or first fill. `diverged` is the length of
    /// the common child prefix: siblings before it keep their index and
    /// preceding set; later siblings may shift.
    Other { diverged: usize },
}

struct Entry {
    state: State,
    element: ElementData,
    children: Vec<NodeId>,
    children_populated: bool,
    /// Complete element-child list of a hidden container whose `children`
    /// keeps only styled SVG-resource paths. Ordinary hidden siblings still
    /// shift the retained paths' positions and relationships, so order
    /// detection must compare the complete list.
    hidden_children: Vec<NodeId>,
    /// Attribute/state snapshots for the ordinary (non-SVG) element children
    /// in `hidden_children`. These children are pruned from the traversal, so
    /// their own attribute and interaction changes never reach an `Entry`;
    /// comparing the snapshots in `prepare` detects a `+` / `~` / `:has()`
    /// style dependency on a retained SVG path.
    hidden_attr_stamps: Vec<HiddenAttrStamp>,
    sibling_mask: u8,
    sibling_trigger: u8,
    own_changed: bool,
    subtree_changed: bool,
    later_changed: bool,
    earlier_changed: bool,
    relations: RelationBits,
    order_changed: bool,
    order_shape: OrderShape,
    /// A measured container `(w, h)` changed: children may match `@container`
    /// rules or resolve container units differently even with an unchanged
    /// child list.
    container_changed: bool,
    /// The stylesheet set changed since this entry was last visited: its
    /// cached result must recompute even when its own state is unchanged.
    /// Reset by the next `prepare` visit.
    sheet_changed: bool,
    never_reuse: bool,
    svg_descendants: Option<bool>,
    /// `Document::subtree_mutation` stamp observed at the last pass. An
    /// unchanged stamp proves that neither this node nor any descendant was
    /// mutated, so `prepare` may skip the whole subtree.
    stamp: u64,
    invalid: bool,
    seen: bool,
    style: Option<ComputedStyle>,
}

impl Entry {
    fn new(el: &ElementData, state: State, sibling_mask: u8) -> Self {
        Self {
            state,
            element: el.clone(),
            children: Vec::new(),
            children_populated: false,
            hidden_children: Vec::new(),
            hidden_attr_stamps: Vec::new(),
            sibling_mask,
            sibling_trigger: sibling_mask,
            own_changed: true,
            subtree_changed: true,
            later_changed: false,
            earlier_changed: false,
            relations: RelationBits::default(),
            order_changed: true,
            order_shape: OrderShape::Other { diverged: 0 },
            container_changed: false,
            sheet_changed: false,
            never_reuse: false,
            svg_descendants: None,
            stamp: 0,
            invalid: true,
            seen: false,
            style: None,
        }
    }

    /// Complete element-child list for order comparisons. A hidden container
    /// keeps only styled SVG-resource paths in `children`; its ordinary
    /// siblings live in `hidden_children`, and any change to that complete
    /// list (including removals) still shifts the retained paths' positions.
    fn tracked_children(&self) -> &[NodeId] {
        if self.hidden_children.is_empty() {
            &self.children
        } else {
            &self.hidden_children
        }
    }

    /// True when an ordinary (non-SVG) child of this hidden container changed
    /// its attributes, class, style, subtree or interaction state since the
    /// cached pass while a retained SVG path or a sibling-sensitive selector
    /// can observe it. The pruned sibling is not visited by
    /// `detect_attribute_changes` and has no `Entry`, so its snapshot is the
    /// only place the delta is observed.
    fn hidden_sibling_attributes_changed(
        &self,
        doc: &Document,
        siblings: &SiblingIndex,
        has_relational: bool,
        lookup: &InteractionLookup<'_>,
        interaction_changed: bool,
    ) -> bool {
        if self.hidden_attr_stamps.is_empty() {
            return false;
        }
        // A `:has()` argument can test interaction state on any descendant of
        // a pruned sibling (not just the snapshot's direct node), which no
        // per-node state comparison would see. Conservatively treat every
        // interaction change as significant while relational selectors exist.
        if interaction_changed && has_relational {
            return true;
        }
        for stamp in &self.hidden_attr_stamps {
            let Some(el) = doc.as_element(stamp.node) else {
                return true;
            };
            if stamp.matches(doc, el, lookup, interaction_changed) {
                continue;
            }
            // Only a selector that can observe this sibling (`+`/`~` LHS
            // compounds on either side of the change, or any active `:has()`)
            // makes the retained SVG paths depend on the pruned sibling.
            // Positional pseudos count elements and do not change match when
            // an attribute changes.
            if has_relational
                || siblings.classify(&stamp.element) != 0
                || siblings.classify(el) != 0
            {
                return true;
            }
        }
        false
    }
}

/// Attribute/class/style/state snapshot of a pruned hidden sibling. Mirrors
/// the `element_same` + `state` comparison used for styled entries and also
/// records the subtree mutation stamp so text/`:empty` changes inside the
/// pruned sibling are observed as well. The interaction part of `state`
/// (`:visited`, `:hover`, `:focus`, `:active`, `:focus-within`) is compared
/// whenever the cache's interaction snapshot changed.
struct HiddenAttrStamp {
    node: NodeId,
    element: ElementData,
    state: State,
    subtree_stamp: u64,
}

impl HiddenAttrStamp {
    fn new(
        node: NodeId,
        element: &ElementData,
        doc: &Document,
        lookup: &InteractionLookup<'_>,
    ) -> Self {
        Self {
            node,
            element: element.clone(),
            state: element_state(doc, node, element, lookup),
            subtree_stamp: doc.subtree_mutation(node),
        }
    }

    fn matches(
        &self,
        doc: &Document,
        el: &ElementData,
        lookup: &InteractionLookup<'_>,
        interaction_changed: bool,
    ) -> bool {
        if self.subtree_stamp != doc.subtree_mutation(self.node) {
            // Any stamped mutation below the pruned sibling (attributes,
            // text, descendants) can flip a sibling or `:has()` dependency;
            // the caller decides whether a selector observes it.
            return false;
        }
        if !interaction_changed && self.element.ptr_eq(el) {
            // An unchanged subtree stamp with the shared Arc and a stable
            // interaction state proves nothing changed. An unmarked in-place
            // write detaches the Arc first, so it falls through below.
            return true;
        }
        let element_same = self.element.ptr_eq(el)
            || (self.element.tag_name == el.tag_name
                && self.element.attributes == el.attributes
                && self.element.attr_ns == el.attr_ns
                && self.element.cssom_style == el.cssom_style);
        element_same && self.state == element_state(doc, self.node, el, lookup)
    }
}

/// Snapshots every pruned ordinary element child of a hidden container.
/// Children that remain in the styled subset (direct SVG elements and their
/// ancestors) have their own `Entry`; only the siblings filtered out of the
/// traversal need a snapshot. Both lists are in document order.
fn hidden_sibling_stamps(
    doc: &Document,
    full_children: &[NodeId],
    styled_children: &[NodeId],
    lookup: &InteractionLookup<'_>,
) -> Vec<HiddenAttrStamp> {
    let mut out = Vec::new();
    let mut styled_index = 0usize;
    for &id in full_children {
        if styled_children.get(styled_index) == Some(&id) {
            styled_index += 1;
            continue;
        }
        let Some(el) = doc.as_element(id) else {
            continue;
        };
        if el.namespace == Namespace::Svg || el.tag_name == "svg" {
            continue;
        }
        out.push(HiddenAttrStamp::new(id, el, doc, lookup));
    }
    out
}
#[derive(Default)]
pub(super) struct Elements {
    entries: HashMap<NodeId, Entry>,
    dom_generation: u64,
    dom_unchanged: bool,
    pub(super) invalid_count: usize,
    /// Preorder list of entries marked invalid by the latest `prepare`.
    pub(super) invalid_nodes: Vec<NodeId>,
    /// Nodes whose cached entry was written fresh by the latest pass.
    fresh_nodes: Vec<NodeId>,
    /// Attribute-only changed nodes from the latest `prepare` (old element
    /// data), eligible for the custom-property delta path.
    changed_roots: Vec<(NodeId, ElementData)>,
    /// A node was added/removed or its child list changed this pass.
    structural_changed: bool,
    /// Some own change was not a plain attribute swap (state, sheet, text
    /// pseudo-positional), so the variable delta path must not run.
    other_own_changes: bool,
    /// A cached relation bit changed during the latest `prepare`; the
    /// variable delta cannot trust its cloned styles and must fall back.
    relations_changed: bool,
    /// Invalidated nodes whose invalidation is not merely inherited from an
    /// invalid parent (own change, sibling trigger, relation flip, order or
    /// container). The variable delta must actually recompute or patch them.
    must_resolve: Vec<NodeId>,
}

fn is_empty_element(doc: &Document, node: NodeId) -> bool {
    let mut cur = doc.nodes.get(node.0).and_then(|n| n.first_child);
    while let Some(id) = cur {
        match &doc.nodes[id.0].kind {
            NodeKind::Comment(_) => {}
            NodeKind::Text(t) if t.is_empty() => {}
            _ => return false,
        }
        cur = doc.nodes[id.0].next_sibling;
    }
    true
}

fn has_styled_child(doc: &Document, node: NodeId, styles: &HashMap<NodeId, ComputedStyle>) -> bool {
    let mut cur = doc.nodes.get(node.0).and_then(|n| n.first_child);
    while let Some(id) = cur {
        if doc.as_element(id).is_some() && styles.contains_key(&id) {
            return true;
        }
        cur = doc.nodes[id.0].next_sibling;
    }
    false
}

/// Maximum number of `Relation::evaluate` calls per `node_style_stale` probe.
/// Each call may scan a subtree for `:root:has(...)` relations whose anchor
/// bloom mask is empty; exhausting the budget conservatively reports stale.
const STALE_RELATION_EVAL_LIMIT: usize = 16;
/// Maximum preceding siblings visited per ancestor by a staleness probe.
/// Every visited sibling node (including text/comment nodes) counts. Longer
/// scans conservatively report stale instead of walking an unbounded list.
const STALE_SIBLING_SCAN_LIMIT: usize = 256;

/// Inline `sibling-index()` / `sibling-count()` values resolve from the live
/// sibling index even when the element's own attributes are unchanged, so such
/// elements must recompute on every reuse pass.
fn positional_inline_style(el: &ElementData) -> bool {
    const INDEX: &str = "sibling-index";
    const COUNT: &str = "sibling-count";
    let positional = |s: &str| contains_ascii_ci(s, INDEX) || contains_ascii_ci(s, COUNT);
    if el
        .cssom_style
        .as_ref()
        .is_some_and(|style| style.iter().any(|(p, v, _)| positional(p) || positional(v)))
    {
        return true;
    }
    el.get_attr("style").is_some_and(positional)
}

impl Elements {
    /// The stylesheet set (or viewport) changed: cached cascade results can
    /// no longer be trusted anywhere, but the entries still describe this
    /// same arena. Keep the cached styles so `prepare` can keep pruning
    /// `display: none` subtrees (`skip_children` reads them) and hidden
    /// descendants stay unmaterialized; the `sheet_changed` marker forces a
    /// fresh computation of every kept entry on the next visit. Sibling
    /// masks are reclassified against the rebuilt index so later mutations
    /// invalidate the right neighbours.
    fn invalidate_all(&mut self, siblings: &SiblingIndex) {
        for e in self.entries.values_mut() {
            e.invalid = true;
            e.own_changed = true;
            e.subtree_changed = true;
            e.sheet_changed = true;
            e.sibling_mask = siblings.classify(&e.element);
            e.sibling_trigger = e.sibling_mask;
        }
        self.invalid_count = self.entries.len();
    }

    /// Newly indexed sibling selectors (`+` / `~`) can make previously
    /// unclassified cached entries sensitive to following-sibling changes.
    fn reclassify_siblings(&mut self, siblings: &SiblingIndex) {
        for e in self.entries.values_mut() {
            e.sibling_mask = siblings.classify(&e.element);
            e.sibling_trigger = e.sibling_mask;
        }
    }

    pub(super) fn get(&self, id: NodeId) -> Option<&ComputedStyle> {
        let e = self.entries.get(&id)?;
        if e.invalid { None } else { e.style.as_ref() }
    }
    pub(super) fn store(&mut self, id: NodeId, style: &ComputedStyle) {
        self.fresh_nodes.push(id);
        if let Some(e) = self.entries.get_mut(&id)
            && !e.never_reuse
        {
            e.style = Some(style.clone());
            e.invalid = false;
        }
    }
    fn set_style(&mut self, id: NodeId, style: &ComputedStyle) {
        if let Some(e) = self.entries.get_mut(&id) {
            e.style = Some(style.clone());
        }
    }
    fn set_style_valid(&mut self, id: NodeId, style: &ComputedStyle) {
        if let Some(e) = self.entries.get_mut(&id) {
            e.style = Some(style.clone());
            e.invalid = false;
        }
    }
    fn take_fresh_nodes(&mut self) -> Vec<NodeId> {
        std::mem::take(&mut self.fresh_nodes)
    }
    pub(super) fn known_no_svg(&self, id: NodeId, doc: &Document) -> bool {
        if !self.dom_unchanged {
            return false;
        }
        let Some(entry) = self.entries.get(&id) else {
            return false;
        };
        // A hidden subtree whose mutation stamp changed may have gained an
        // SVG resource: never trust the cached no-SVG marker then.
        entry.svg_descendants == Some(false) && entry.stamp == doc.subtree_mutation(id)
    }
    pub(super) fn set_has_svg(&mut self, id: NodeId, has_svg: bool) {
        if let Some(e) = self.entries.get_mut(&id) {
            e.svg_descendants = Some(has_svg);
        }
    }
    fn populate(
        &mut self,
        doc: &Document,
        interaction: &InteractionState,
        relational: &[Relation],
        siblings: &SiblingIndex,
        styles: &HashMap<NodeId, ComputedStyle>,
    ) -> bool {
        self.invalid_nodes.clear();
        self.invalid_count = 0;
        self.fresh_nodes.clear();
        self.changed_roots.clear();
        self.structural_changed = false;
        self.other_own_changes = false;
        self.relations_changed = false;
        self.must_resolve.clear();
        let Some(root) = doc.document_element() else {
            return false;
        };
        let within: HashSet<_> = interaction
            .focused
            .into_iter()
            .flat_map(|id| std::iter::once(id).chain(doc.ancestors(id)))
            .collect();
        let active_chain: HashSet<_> = interaction
            .active
            .into_iter()
            .flat_map(|id| std::iter::once(id).chain(doc.event_path(id, true)))
            .collect();
        let mut count = 0usize;
        // Light-DOM traversal visits exactly the nodes the cascade styled;
        // journaling only styled children keeps `entries.len()` aligned with
        // the style map count (hidden subtrees and unused SVG siblings stay
        // unmaterialized).
        let filter_by_styles = !doc.has_shadow_trees();
        let mut visit = vec![root];
        let mut scratch: Vec<NodeId> = Vec::new();
        while let Some(node) = visit.pop() {
            let Some(el) = doc.as_element(node) else {
                continue;
            };
            count += 1;
            if count > 65536 {
                return false;
            }
            let empty = is_empty_element(doc, node);
            let has_shadow = doc.shadow_root(node).is_some();
            let parent_id = doc.nodes[node.0].parent;
            let parent_has_shadow = parent_id.is_some_and(|p| doc.shadow_root(p).is_some());
            let shadow_affected = has_shadow
                || parent_has_shadow
                || doc.shadow_scope(node).is_some()
                || doc.assigned_slot(node).is_some();
            let state = State {
                namespace: el.namespace,
                parent: parent_id,
                flags: [
                    el.input_value.is_empty(),
                    el.checked,
                    el.selected,
                    el.disabled,
                    empty,
                    doc.fullscreen.contains(&node),
                    interaction.focused == Some(node),
                    active_chain.contains(&node),
                    interaction.hovered.contains(&node),
                    within.contains(&node),
                    el.tag_name == "a"
                        && el
                            .get_attr("href")
                            .is_some_and(|h| interaction.visited_hrefs.contains(h)),
                    has_shadow,
                    doc.is_modal_dialog(node),
                    doc.is_defined_element(node),
                ],
            };
            let style = styles.get(&node).cloned();
            let is_hidden = style.as_ref().is_some_and(|s| s.display == Display::None);
            let svg_descendants = if is_hidden {
                Some(has_styled_child(doc, node, styles))
            } else {
                None
            };
            // `svg_descendants` is `Some(true)` when a hidden subtree has a
            // styled immediate child (an SVG resource); otherwise its
            // descendants have no styles and stay out of the entry map. With
            // `:has()` active the relations are still evaluated from the live
            // DOM, and mutations below a pruned node bump its mutation stamp.
            let skip_children = svg_descendants == Some(false);
            if !skip_children {
                scratch.clear();
                scratch.extend(doc.child_ids(node).filter(|&id| {
                    doc.as_element(id).is_some()
                        && (!filter_by_styles || styles.contains_key(&id))
                }));
            }
            let relations = if relational.is_empty() {
                RelationBits::default()
            } else {
                Relation::evaluate(relational, doc, node, interaction)
            };
            let sibling_mask = siblings.classify(el);
            let mut entry = Entry::new(el, state, sibling_mask);
            entry.own_changed = false;
            entry.subtree_changed = false;
            entry.order_changed = false;
            entry.order_shape = OrderShape::Same;
            entry.relations = relations;
            entry.never_reuse = shadow_affected;
            entry.svg_descendants = svg_descendants;
            entry.stamp = doc.subtree_mutation(node);
            entry.invalid = shadow_affected || style.is_none();
            entry.style = if shadow_affected { None } else { style };
            if skip_children {
                entry.children_populated = false;
            } else {
                visit.extend(scratch.iter().rev().copied());
                std::mem::swap(&mut entry.children, &mut scratch);
                entry.children_populated = true;
                if is_hidden {
                    let full: Vec<NodeId> = doc
                        .child_ids(node)
                        .filter(|&id| doc.as_element(id).is_some())
                        .collect();
                    let lookup = InteractionLookup::new(doc, interaction);
                    let stamps = hidden_sibling_stamps(doc, &full, &entry.children, &lookup);
                    entry.hidden_attr_stamps = stamps;
                    entry.hidden_children = full;
                }
            }
            self.entries.insert(node, entry);
        }
        self.dom_generation = doc.dirty_generation;
        self.dom_unchanged = false;
        true
    }
    fn prepare(
        &mut self,
        doc: &Document,
        interaction: &InteractionState,
        relational: &[Relation],
        siblings: &SiblingIndex,
        dirty_containers: &HashSet<NodeId>,
        interaction_changed: bool,
    ) -> bool {
        let Some(root) = doc.document_element() else {
            return false;
        };
        self.invalid_nodes.clear();
        self.fresh_nodes.clear();
        self.changed_roots.clear();
        self.structural_changed = false;
        self.other_own_changes = false;
        self.relations_changed = false;
        self.must_resolve.clear();
        let mut changed_roots: Vec<(NodeId, ElementData)> = Vec::new();
        let mut structural_changed = false;
        let mut other_own_changes = false;
        let entries_before = self.entries.len();
        self.dom_unchanged = self.dom_generation == doc.dirty_generation;
        self.dom_generation = doc.dirty_generation;
        let within: HashSet<_> = interaction
            .focused
            .into_iter()
            .flat_map(|id| std::iter::once(id).chain(doc.ancestors(id)))
            .collect();
        let active_chain: HashSet<_> = interaction
            .active
            .into_iter()
            .flat_map(|id| std::iter::once(id).chain(doc.event_path(id, true)))
            .collect();
        let mut count = 0;
        let mut visit = vec![root];
        let mut order = Vec::new();
        let mut scratch: Vec<NodeId> = Vec::new();
        let lookup = InteractionLookup::new(doc, interaction);
        while let Some(node) = visit.pop() {
            let Some(el) = doc.as_element(node) else {
                continue;
            };
            count += 1;
            if count > 65536 {
                return false;
            }
            let empty = is_empty_element(doc, node);
            let has_shadow = doc.shadow_root(node).is_some();
            let parent_id = doc.nodes[node.0].parent;
            let parent_has_shadow = parent_id.is_some_and(|p| doc.shadow_root(p).is_some());
            let shadow_affected = has_shadow
                || parent_has_shadow
                || doc.shadow_scope(node).is_some()
                || doc.assigned_slot(node).is_some();
            let state = State {
                namespace: el.namespace,
                parent: parent_id,
                flags: [
                    el.input_value.is_empty(),
                    el.checked,
                    el.selected,
                    el.disabled,
                    empty,
                    doc.fullscreen.contains(&node),
                    interaction.focused == Some(node),
                    active_chain.contains(&node),
                    interaction.hovered.contains(&node),
                    within.contains(&node),
                    el.tag_name == "a"
                        && el
                            .get_attr("href")
                            .is_some_and(|h| interaction.visited_hrefs.contains(h)),
                    has_shadow,
                    doc.is_modal_dialog(node),
                    doc.is_defined_element(node),
                ],
            };
            let existed = self.entries.contains_key(&node);
            if !existed {
                structural_changed = true;
            }
            let e = self
                .entries
                .entry(node)
                .or_insert_with(|| Entry::new(el, state, siblings.classify(el)));
            let stamp_now = doc.subtree_mutation(node);
            let subtree_mutated = stamp_now != e.stamp;
            e.stamp = stamp_now;
            let element_same = e.element.ptr_eq(el)
                || (e.element.tag_name == el.tag_name
                    && e.element.attributes == el.attributes
                    && e.element.attr_ns == el.attr_ns
                    && e.element.cssom_style == el.cssom_style);
            let positional = positional_inline_style(el);
            let state_changed = e.state != state;
            let changed = state_changed || !element_same || positional;
            if changed {
                if !state_changed && !positional && e.style.is_some() {
                    changed_roots.push((node, e.element.clone()));
                } else {
                    other_own_changes = true;
                }
            }
            if e.sheet_changed {
                other_own_changes = true;
            }
            let prev_sibling_mask = e.sibling_mask;
            if !e.element.ptr_eq(el) {
                e.element = el.clone();
                e.sibling_mask = siblings.classify(el);
            }
            e.sibling_trigger = prev_sibling_mask | e.sibling_mask;
            if changed {
                e.state = state;
            }
            let hidden_before = e
                .style
                .as_ref()
                .is_some_and(|s| s.display == Display::None);
            // Retained SVG paths inside a hidden container depend on their
            // pruned siblings through sibling combinators, positional
            // pseudos, `:has()` and inherited custom properties. Those
            // siblings never receive an `Entry`, so compare their cached
            // attribute/state snapshots here and invalidate the container's
            // retained paths conservatively when any snapshot differs.
            let hidden_sibling_changed = hidden_before
                && (subtree_mutated || interaction_changed)
                && e.hidden_sibling_attributes_changed(
                    doc,
                    siblings,
                    !relational.is_empty(),
                    &lookup,
                    interaction_changed,
                );
            if !hidden_before && e.svg_descendants == Some(false) {
                e.svg_descendants = None;
            }
            let mut rescan_hidden_svg =
                hidden_before && subtree_mutated && e.svg_descendants == Some(false);
            if rescan_hidden_svg {
                // A hidden subtree that had no SVG descendants may have gained
                // one while `display: none` stayed in place. Probe the subtree
                // first: when no SVG resource was added, keep the cached
                // no-SVG marker so `skip_children` still prunes it (and the
                // large variable-delta path stays available). Only a real SVG
                // insertion re-opens child traversal.
                let mut svg_paths = HashSet::new();
                let found = super::mark_svg_paths(doc, node, &mut svg_paths);
                e.svg_descendants = Some(found);
                rescan_hidden_svg = found;
            }
            let skip_children = !changed
                && !dirty_containers.contains(&node)
                && hidden_before
                && e.svg_descendants == Some(false);
            if skip_children {
                e.children.clear();
                e.hidden_children.clear();
                e.hidden_attr_stamps.clear();
                e.children_populated = false;
                e.order_changed = false;
                e.order_shape = OrderShape::Same;
            } else if self.dom_unchanged && e.children_populated {
                e.order_changed = false;
                e.order_shape = OrderShape::Same;
                if hidden_before && hidden_sibling_changed {
                    let stamps =
                        hidden_sibling_stamps(doc, &e.hidden_children, &e.children, &lookup);
                    e.hidden_attr_stamps = stamps;
                }
            } else {
                scratch.clear();
                // A hidden container keeps the complete element-child list
                // separately from the styled-SVG-path subset in `children`:
                // inserting, removing, or moving an ordinary sibling shifts
                // the retained paths' positions and sibling relationships
                // without changing the styled subset. Compare the complete
                // list so those paths are invalidated exactly.
                let hidden_list = hidden_before && e.svg_descendants != Some(false);
                let mut full_now: Vec<NodeId> = Vec::new();
                if hidden_list {
                    // A hidden subtree keeps only SVG-resource paths styled;
                    // mirror the full pass so ordinary siblings never create
                    // style-less Entries that miss `summary.count`. `None`
                    // above means the cached no-SVG result was invalidated by
                    // a subtree mutation and must be rescanned.
                    full_now.extend(
                        doc.child_ids(node).filter(|&id| doc.as_element(id).is_some()),
                    );
                    let mut svg_paths = HashSet::new();
                    let found = super::mark_svg_paths(doc, node, &mut svg_paths);
                    e.svg_descendants = Some(found);
                    if found {
                        scratch.extend(
                            full_now.iter().copied().filter(|id| svg_paths.contains(id)),
                        );
                    }
                } else {
                    scratch.extend(
                        doc.child_ids(node)
                            .filter(|&id| doc.as_element(id).is_some()),
                    );
                }
                // Compare against the cached list positionally: a pure append
                // or truncate keeps every surviving sibling's index, preceding
                // set, and neighbours unchanged. Hidden containers compare the
                // complete element-child list, not just the styled subset, so
                // an insertion of an ordinary sibling before a retained SVG
                // path still invalidates that path's positional match.
                let (common, old_len, new_len) = {
                    let old_list: &[NodeId] = if hidden_list {
                        &e.hidden_children
                    } else {
                        &e.children
                    };
                    let new_list: &[NodeId] = if hidden_list { &full_now } else { &scratch };
                    let common = old_list
                        .iter()
                        .zip(new_list.iter())
                        .take_while(|(a, b)| a == b)
                        .count();
                    (common, old_list.len(), new_list.len())
                };
                e.order_changed = !e.children_populated
                    || common != old_len
                    || new_len != old_len;
                if e.order_changed {
                    structural_changed = true;
                }
                // When the complete hidden child list changes, the retained
                // SVG subset indices no longer describe the full sibling list;
                // conservatively treat every retained path as potentially
                // shifted (`diverged: 0`) rather than mapping append/truncate
                // offsets from the full list onto the styled subset.
                let full_hidden_changed = hidden_list && e.children_populated && e.order_changed;
                e.order_shape = if !e.children_populated || full_hidden_changed {
                    OrderShape::Other { diverged: 0 }
                } else if new_len > old_len && common == old_len {
                    OrderShape::Append { from: old_len }
                } else if new_len < old_len && common == new_len && new_len != 0 {
                    OrderShape::Truncate {
                        last_kept: new_len - 1,
                    }
                } else if e.order_changed {
                    OrderShape::Other { diverged: common }
                } else {
                    OrderShape::Same
                };
                std::mem::swap(&mut e.children, &mut scratch);
                e.children_populated = true;
                if hidden_list {
                    // Rebuilding the snapshots is only needed when the hidden
                    // subtree mutated, its child list changed, or interaction
                    // state changed; an unrelated mutation leaves them valid.
                    if e.order_changed
                        || subtree_mutated
                        || (interaction_changed && hidden_sibling_changed)
                    {
                        let stamps =
                            hidden_sibling_stamps(doc, &full_now, &e.children, &lookup);
                        e.hidden_attr_stamps = stamps;
                    }
                    e.hidden_children = full_now;
                } else {
                    e.hidden_children.clear();
                    e.hidden_attr_stamps.clear();
                }
            }
            e.seen = true;
            e.own_changed = changed
                || e.sheet_changed
                || rescan_hidden_svg
                || hidden_sibling_changed
                || (!shadow_affected && e.style.is_none());
            // Interaction-only changes (visited hrefs, hover/focus/active)
            // bypass DOM mutation stamps: a pruned hidden subtree can still
            // flip a relational (`:has()`) match on a visible ancestor, so
            // conservatively mark it changed and re-evaluate relations.
            e.subtree_changed = e.own_changed
                || e.order_changed
                || (subtree_mutated && !relational.is_empty() && (skip_children || hidden_before))
                || (interaction_changed
                    && !relational.is_empty()
                    && (skip_children || hidden_before));
            e.later_changed = false;
            e.earlier_changed = false;
            e.container_changed = false;
            e.sheet_changed = false;
            e.never_reuse = shadow_affected;
            e.invalid = false;
            order.push(node);
            visit.extend(e.children.iter().rev().copied());
        }
        self.entries.retain(|_, e| std::mem::take(&mut e.seen));
        if self.entries.len() != entries_before {
            structural_changed = true;
        }
        self.changed_roots = changed_roots;
        self.structural_changed = structural_changed;
        self.other_own_changes = other_own_changes;
        // Mark descendants of containers whose measured `(w, h)` changed without
        // invalidating unrelated sibling subtrees or wiping the entire StyleCache.
        for &cid in dirty_containers {
            if let Some(entry) = self.entries.get_mut(&cid) {
                entry.order_changed = true;
                entry.order_shape = OrderShape::Other { diverged: 0 };
                entry.container_changed = true;
                entry.subtree_changed = true;
            } else if cid == doc.root()
                && let Some(entry) = self.entries.get_mut(&root)
            {
                entry.own_changed = true;
                entry.subtree_changed = true;
            } else {
                // If a changed container isn't directly in light-DOM entries
                // (e.g. shadow host / detached), walk up to its nearest cached ancestor
                // so any descendant querying it recomputes cleanly.
                let mut cur = flat_parent(doc, cid);
                while let Some(anc) = cur {
                    if let Some(entry) = self.entries.get_mut(&anc) {
                        entry.order_changed = true;
                        entry.order_shape = OrderShape::Other { diverged: 0 };
                        entry.container_changed = true;
                        entry.subtree_changed = true;
                        break;
                    }
                    cur = flat_parent(doc, anc);
                }
            }
        }
        let relational_siblings =
            siblings.has_sibling_inside || relational.iter().any(Relation::crosses_siblings);
        if !relational.is_empty() {
            let check_siblings = relational_siblings;
            for &id in order.iter().rev() {
                if !self.entries[&id].subtree_changed {
                    continue;
                }
                if check_siblings {
                    let mut later = self.entries[&id].order_changed;
                    for i in (0..self.entries[&id].children.len()).rev() {
                        let child = self.entries[&id].children[i];
                        let entry = self.entries.get_mut(&child).unwrap();
                        entry.later_changed = later;
                        later |= entry.subtree_changed;
                    }
                }
                if let Some(p) = doc.nodes[id.0]
                    .parent
                    .and_then(|p| self.entries.get_mut(&p))
                {
                    p.subtree_changed = true;
                }
            }
        }

        // Top-down propagation handles inheritance, ancestor selectors and
        // subsequent siblings. Evaluate :has() again only at possible anchors
        // affected by a descendant, a following sibling (`later_changed`), or
        // an earlier sibling (`earlier_changed` for sibling combinators nested
        // in `:has()`).
        let mut invalid_count = 0;
        let mut must_resolve: Vec<NodeId> = Vec::new();
        let mut relations_changed = false;
        let mut update = |item: &mut Entry, id: NodeId, inherited: bool| -> (bool, bool) {
            let mut propagated = inherited || item.own_changed;
            let mut direct = item.own_changed || item.container_changed;
            if !relational.is_empty()
                && (propagated
                    || item.subtree_changed
                    || item.later_changed
                    || item.earlier_changed)
            {
                let next = Relation::evaluate(relational, doc, id, interaction);
                if item.relations != next {
                    relations_changed = true;
                    direct = true;
                }
                propagated |= item.relations != next;
                item.relations = next;
            }
            // Shadow hosts and slotted children always recompute fresh without
            // unnecessarily invalidating following light-DOM siblings.
            item.invalid = propagated || item.never_reuse;
            invalid_count += usize::from(item.invalid);
            (propagated, direct && item.invalid)
        };
        let (_, root_direct) = update(self.entries.get_mut(&root).unwrap(), root, false);
        if root_direct {
            must_resolve.push(root);
        }
        // A child-list change only reaches surviving siblings when some active
        // selector or declaration observes sibling identity (`+` / `~`), index
        // among preceding siblings (`:nth-child`...), the sibling total
        // (`:last-child`...), a type-relative tail (`:last-of-type`...), an
        // end-relative index (`:nth-last-child`), `sibling-index()`, or a
        // `:has()` argument with positional pseudos or sibling combinators in
        // its nested chain. Remaining relational anchors re-evaluate from
        // `subtree_changed` / `later_changed` above.
        for id in order {
            let e = &self.entries[&id];
            if e.invalid {
                self.invalid_nodes.push(id);
            }
            let parent_invalid = e.invalid;
            // Children at or after `from` are invalidated; `usize::MAX` keeps
            // every surviving sibling cached. Positional observers narrow it:
            // a head-relative rule only affects siblings past the divergence
            // that satisfy the rule's subject compound, a tail-relative rule
            // only affects siblings matching its subject compound, and the
            // neighbour rule (`:last-child`) only the old/new final sibling.
            let mut from = usize::MAX;
            let mut extra_kind = ShiftKind::None;
            let mut head_floor = usize::MAX;
            if e.container_changed {
                from = 0;
            } else if e.order_changed {
                match e.order_shape {
                    OrderShape::Append { from: start } => {
                        if siblings.has_boundary() {
                            // Only the previous final child loses its honour.
                            from = start.saturating_sub(1);
                        } else {
                            from = start;
                        }
                        extra_kind = ShiftKind::Tail;
                    }
                    OrderShape::Truncate { last_kept } => {
                        if siblings.has_boundary() {
                            from = last_kept;
                        }
                        extra_kind = ShiftKind::Tail;
                    }
                    OrderShape::Other { diverged } => {
                        // Siblings before the divergence keep index, preceding
                        // set and neighbours; later ones can match head-,
                        // tail- or boundary-relative rules. Sibling-combinator
                        // selectors (including combinators nested in `:has()`)
                        // can also change for those later siblings.
                        let sibling_sensitive = siblings.all_next
                            || siblings.all_subsequent
                            || !siblings.next_lhs.is_empty()
                            || !siblings.subsequent_lhs.is_empty()
                            || siblings.has_sibling_inside;
                        from = if sibling_sensitive {
                            diverged
                        } else {
                            usize::MAX
                        };
                        head_floor = diverged;
                        extra_kind = ShiftKind::Any;
                    }
                    OrderShape::Same => {}
                }
            }
            let n = e.children.len();
            let mut next_invalid = false;
            let mut subsequent_invalid = false;
            let mut earlier_changed = false;
            for i in 0..n {
                let child = self.entries[&id].children[i];
                let Some(k) = self.entries.get_mut(&child) else {
                    return false;
                };
                if relational_siblings && earlier_changed {
                    k.earlier_changed = true;
                }
                let prior_changed = k.subtree_changed || k.own_changed;
                let mut incoming = parent_invalid || next_invalid || subsequent_invalid || i >= from;
                let mut direct = next_invalid || subsequent_invalid || i >= from;
                if !incoming && extra_kind != ShiftKind::None {
                    if let Some(el) = doc.as_element(child) {
                        let hit = match extra_kind {
                            ShiftKind::None => false,
                            ShiftKind::Tail => siblings.tail_permits(el),
                            ShiftKind::Any => {
                                let tail_hit = siblings.tail_permits(el);
                                let head_hit =
                                    i >= head_floor && siblings.head_permits(el);
                                let boundary_hit = siblings.boundary_permits(el);
                                tail_hit || head_hit || boundary_hit
                            }
                        };
                        incoming = hit;
                        direct |= hit;
                    }
                }
                let (propagated, direct_self) = update(k, child, incoming);
                if direct_self || (direct && k.invalid) {
                    must_resolve.push(child);
                }
                if relational_siblings {
                    earlier_changed |= prior_changed || propagated;
                }
                next_invalid = false;
                if propagated && !subsequent_invalid {
                    let trigger = k.sibling_trigger;
                    if trigger & SIBLING_SUBSEQUENT != 0 {
                        subsequent_invalid = true;
                    } else if trigger & SIBLING_NEXT != 0 {
                        next_invalid = true;
                    }
                }
            }
        }
        drop(update);
        // Also recompute each resized container itself so `@container` rules or
        // container-query units on `cid::before` / `cid::after` refresh without
        // invalidating `cid`'s following siblings.
        for &cid in dirty_containers {
            if let Some(entry) = self.entries.get_mut(&cid) {
                invalid_count += usize::from(!entry.invalid);
                entry.invalid = true;
                must_resolve.push(cid);
            }
        }
        if !dirty_containers.is_empty() {
            for &cid in dirty_containers {
                if self.entries.get(&cid).is_some_and(|e| e.invalid)
                    && !self.invalid_nodes.contains(&cid)
                {
                    self.invalid_nodes.push(cid);
                }
            }
        }
        self.invalid_count = invalid_count;
        self.relations_changed = relations_changed;
        self.must_resolve = must_resolve;
        true
    }
}

/// Work budget for the custom-property delta. Besides a hard cap it aborts
/// when a large share of the document is being recomputed anyway, because a
/// full pass is then cheaper and parallelizable.
struct DeltaBudget {
    remaining: usize,
    visited: usize,
    total: usize,
}

impl DeltaBudget {
    fn new(total: usize) -> Self {
        let total = total.max(1);
        Self {
            remaining: total.max(512),
            visited: 0,
            total,
        }
    }
    fn visit(&mut self) {
        self.visited = self.visited.saturating_add(1);
    }
    fn spend(&mut self, recomputed: usize) -> bool {
        self.remaining = self.remaining.saturating_sub(1);
        if self.remaining == 0 {
            return false;
        }
        if recomputed >= 512
            && recomputed.saturating_mul(4) >= self.total
            && recomputed.saturating_mul(10) >= self.visited.saturating_mul(9)
        {
            return false;
        }
        true
    }
}

struct DetectedChange {
    node: NodeId,
    old: ElementData,
    new: ElementData,
    old_mask: u8,
    new_mask: u8,
}

enum Detection {
    Unsupported,
    Unchanged {
        visited: Vec<NodeId>,
    },
    Changed {
        changes: Vec<DetectedChange>,
        visited: Vec<NodeId>,
        forced: HashSet<NodeId>,
    },
}

/// Allocation-free membership probes for the derived interaction sets used by
/// [`element_state`] (`:focus-within` ancestors and the composed `:active`
/// chain). Mirrors selector matching semantics without building HashSets on
/// every staleness probe or attribute-change detection.
struct InteractionLookup<'a> {
    doc: &'a Document,
    interaction: &'a InteractionState,
}

impl<'a> InteractionLookup<'a> {
    fn new(doc: &'a Document, interaction: &'a InteractionState) -> Self {
        Self { doc, interaction }
    }

    fn within(&self, node: NodeId) -> bool {
        let Some(focused) = self.interaction.focused else {
            return false;
        };
        if focused == node {
            return true;
        }
        // Match `PseudoClass::FocusWithin`: walk the raw parent chain without
        // an arbitrary 512-hop cutoff (bounded by the arena like the selector).
        let mut cur = self.doc.nodes.get(focused.0).and_then(|n| n.parent);
        let mut steps = 0usize;
        let limit = self.doc.nodes.len();
        while let Some(id) = cur {
            if id == node {
                return true;
            }
            steps += 1;
            if steps > limit {
                return false;
            }
            cur = self.doc.nodes.get(id.0).and_then(|n| n.parent);
        }
        false
    }

    fn active(&self, node: NodeId) -> bool {
        let Some(active) = self.interaction.active else {
            return false;
        };
        if active == node {
            return true;
        }
        // Match selector `:active` (`is_active_or_ancestor`): same
        // slot/parent/shadow chain and arena-sized hop guard.
        let mut cur = active;
        let mut steps = 0usize;
        let limit = self.doc.nodes.len();
        loop {
            let next = self
                .doc
                .assigned_slot(cur)
                .or_else(|| self.doc.nodes.get(cur.0).and_then(|n| n.parent))
                .or_else(|| self.doc.shadow(cur).map(|root| root.host));
            let Some(next) = next else {
                return false;
            };
            if next == node {
                return true;
            }
            steps += 1;
            if steps > limit {
                return false;
            }
            cur = next;
        }
    }
}

fn element_state(
    doc: &Document,
    node: NodeId,
    el: &ElementData,
    lookup: &InteractionLookup<'_>,
) -> State {
    State {
        namespace: el.namespace,
        parent: doc.nodes[node.0].parent,
        flags: [
            el.input_value.is_empty(),
            el.checked,
            el.selected,
            el.disabled,
            is_empty_element(doc, node),
            doc.fullscreen.contains(&node),
            lookup.interaction.focused == Some(node),
            lookup.active(node),
            lookup.interaction.hovered.contains(&node),
            lookup.within(node),
            el.tag_name == "a"
                && el
                    .get_attr("href")
                    .is_some_and(|h| lookup.interaction.visited_hrefs.contains(h)),
            doc.shadow_root(node).is_some(),
            doc.is_modal_dialog(node),
            doc.is_defined_element(node),
        ],
    }
}

/// Detects attribute-only changes through `Document::subtree_mutation` stamps.
/// Only subtrees whose stamp changed are visited; an unchanged stamp proves
/// that neither the node nor any descendant was mutated. Any structural,
/// state, shadow, SVG or unprovable change returns [`Detection::Unsupported`]
/// so the caller falls back to the regular `prepare` walk.
fn detect_attribute_changes(
    nodes: &Elements,
    doc: &Document,
    interaction: &InteractionState,
    siblings: &SiblingIndex,
    last_root_stamp: u64,
) -> Detection {
    if doc.has_shadow_trees() {
        return Detection::Unsupported;
    }
    let Some(html) = doc.document_element() else {
        return Detection::Unsupported;
    };
    let root_stamp = doc.subtree_mutation(doc.root());
    let html_stamp = doc.subtree_mutation(html);
    let Some(html_entry) = nodes.entries.get(&html) else {
        return Detection::Unsupported;
    };
    if root_stamp == last_root_stamp {
        if html_stamp != html_entry.stamp {
            return Detection::Unsupported;
        }
        // A few form-control setters mutate ElementData in place without
        // marking the node (`option.selected`, callers' bookkeeping fields).
        // The cached entry shares the last ElementData Arc, so any in-place
        // mutation detaches it and is caught here before trusting a no-op.
        for (&id, entry) in &nodes.entries {
            let Some(el) = doc.as_element(id) else {
                return Detection::Unsupported;
            };
            if !entry.element.ptr_eq(el) {
                return Detection::Unsupported;
            }
        }
        return Detection::Unchanged {
            visited: Vec::new(),
        };
    }
    if html_stamp == html_entry.stamp {
        // The document node changed without any change inside <html>
        // (custom element registration, adopted sheets, ...): not provable.
        return Detection::Unsupported;
    }
    let lookup = InteractionLookup::new(doc, interaction);
    let mut stack = vec![html];
    let mut visited: Vec<NodeId> = Vec::new();
    let mut changes: Vec<DetectedChange> = Vec::new();
    while let Some(node) = stack.pop() {
        if visited.len() >= 16384 {
            return Detection::Unsupported;
        }
        let Some(entry) = nodes.entries.get(&node) else {
            return Detection::Unsupported;
        };
        if doc.subtree_mutation(node) == entry.stamp {
            continue;
        }
        if entry.never_reuse || !entry.children_populated {
            return Detection::Unsupported;
        }
        // A hidden container keeps ordinary (non-SVG) children only in
        // `hidden_children`; this detector does not visit them and cannot
        // attribute mutations there, so any such container stays on the
        // conservative `prepare` path (which compares `hidden_children`).
        if entry.tracked_children() != entry.children.as_slice() {
            return Detection::Unsupported;
        }
        let Some(el) = doc.as_element(node) else {
            return Detection::Unsupported;
        };
        if el.namespace == Namespace::Svg || el.tag_name == "svg" {
            return Detection::Unsupported;
        }
        visited.push(node);
        // Any element child list change is structural and goes to the full
        // prepare path (which handles order shapes, sibling masks and pruning).
        let mut child_index = 0usize;
        for child in doc.child_ids(node) {
            if doc.as_element(child).is_none() {
                continue;
            }
            if entry.children.get(child_index) != Some(&child) {
                return Detection::Unsupported;
            }
            child_index += 1;
        }
        if child_index != entry.children.len() {
            return Detection::Unsupported;
        }
        let state = element_state(doc, node, el, &lookup);
        if entry.state != state || positional_inline_style(el) {
            return Detection::Unsupported;
        }
        let element_same = entry.element.ptr_eq(el)
            || (entry.element.tag_name == el.tag_name
                && entry.element.attributes == el.attributes
                && entry.element.attr_ns == el.attr_ns
                && entry.element.cssom_style == el.cssom_style);
        if !element_same {
            let Some(old_style) = entry.style.as_ref() else {
                return Detection::Unsupported;
            };
            if old_style.display == Display::None {
                return Detection::Unsupported;
            }
            changes.push(DetectedChange {
                node,
                old: entry.element.clone(),
                new: el.clone(),
                old_mask: entry.sibling_mask,
                new_mask: siblings.classify(el),
            });
        }
        for &child in &entry.children {
            let Some(child_entry) = nodes.entries.get(&child) else {
                return Detection::Unsupported;
            };
            if doc.subtree_mutation(child) != child_entry.stamp {
                stack.push(child);
            }
        }
    }
    // Any ElementData replaced outside the stamped paths (unmarked
    // `as_element_mut` state writes) must also go through the full prepare.
    if visited.len() < nodes.entries.len() {
        let visited_set: HashSet<NodeId> = visited.iter().copied().collect();
        for (&id, entry) in &nodes.entries {
            let Some(el) = doc.as_element(id) else {
                return Detection::Unsupported;
            };
            if !entry.element.ptr_eq(el) && !visited_set.contains(&id) {
                return Detection::Unsupported;
            }
        }
    }
    if changes.is_empty() {
        // A stamped mutation that changed no element attributes or state
        // (e.g. text data that keeps `:empty` unchanged) cannot alter styles.
        return Detection::Unchanged { visited };
    }
    if changes.len() > 8192 {
        return Detection::Unsupported;
    }
    // Sibling combinators (`+` / `~`): a changed element that matches the
    // left-hand compound invalidates following siblings exactly like
    // `prepare` propagates `sibling_trigger`.
    let mut forced: HashSet<NodeId> = HashSet::new();
    for change in &changes {
        let trigger = change.old_mask | change.new_mask;
        if trigger == 0 {
            continue;
        }
        let mut all = trigger & SIBLING_SUBSEQUENT != 0;
        let mut next = trigger & SIBLING_NEXT != 0;
        let mut cur = doc.nodes[change.node.0].next_sibling;
        while let Some(sib) = cur {
            if doc.as_element(sib).is_some() {
                if !all && !next {
                    break;
                }
                if forced.len() >= 512 {
                    return Detection::Unsupported;
                }
                forced.insert(sib);
                if !all {
                    let Some(sib_entry) = nodes.entries.get(&sib) else {
                        return Detection::Unsupported;
                    };
                    let sib_trigger = sib_entry.sibling_trigger | sib_entry.sibling_mask;
                    if sib_trigger & SIBLING_SUBSEQUENT != 0 {
                        all = true;
                    } else if sib_trigger & SIBLING_NEXT == 0 {
                        next = false;
                    }
                }
            }
            cur = doc.nodes[sib.0].next_sibling;
        }
    }
    Detection::Changed {
        changes,
        visited,
        forced,
    }
}

/// Proves that an attribute-only edit leaves every cached `:has()` relation
/// bit unchanged. The only nodes whose relational outcome can depend on the
/// edited attributes are the changed roots, their ancestors (descendant
/// arguments), and preceding element siblings (leading `+` / `~` arguments).
/// Nested sibling combinators or descendant chains inside the argument can
/// depend on anchors that this chain does not enumerate (a sibling's child
/// via `:is(.marker + .card > .child)`, or a descendant of an ancestor via
/// `:is(.theme .target)`), so those relations conservatively fall back to the
/// full prepare path. If any enumerated anchor flips its relation bits — or
/// the candidate set is too large to verify cheaply — the caller also falls
/// back so nested `:has()` selectors refresh exactly.
fn relational_matches_unchanged(
    doc: &Document,
    interaction: &InteractionState,
    relational: &[Relation],
    nodes: &Elements,
    changed: &[NodeId],
) -> bool {
    if relational.is_empty() {
        return true;
    }
    if relational
        .iter()
        .any(|r| r.has_descendant_anchors() || r.crosses_siblings())
    {
        return false;
    }
    let mut anchors: Vec<NodeId> = Vec::new();
    let mut seen: HashSet<NodeId> = HashSet::new();
    for &id in changed {
        let mut cur = Some(id);
        let mut depth = 0usize;
        while let Some(node) = cur {
            depth += 1;
            if depth > 512 || doc.as_element(node).is_none() {
                break;
            }
            if seen.insert(node) {
                anchors.push(node);
                if anchors.len() > 2048 {
                    return false;
                }
            }
            cur = flat_parent(doc, node);
        }
    }
    for anchor in anchors {
        let Some(entry) = nodes.entries.get(&anchor) else {
            continue;
        };
        if entry.never_reuse || entry.style.is_none() {
            continue;
        }
        let Some(el) = doc.as_element(anchor) else {
            continue;
        };
        let f = Filter::element(Filter::default(), el);
        if !relational.iter().any(|r| f.permits(r.anchor_filter())) {
            continue;
        }
        if Relation::evaluate(relational, doc, anchor, interaction) != entry.relations {
            return false;
        }
    }
    true
}

/// Selector subjects whose ancestor compound can match a changed root
/// differently before and after its attribute change. Sibling combinators are
/// included: the changed root can affect a following sibling's subtree, which
/// the delta reaches through the forced sibling roots.
fn build_subjects(
    doc: &Document,
    sheets: &[&Stylesheet],
    viewport: MediaViewport,
    changed: &[(NodeId, ElementData)],
    changed_index: &HashMap<NodeId, usize>,
    changes: &ChangedParts,
) -> Option<Vec<(CompoundSelector, usize, bool)>> {
    let mut subjects: Vec<(CompoundSelector, usize, bool)> = Vec::new();
    let mut media = HashMap::new();
    let mut lang_dir_depth: Option<Option<usize>> = None;
    for sheet in sheets {
        for rule in &sheet.rules {
            if let Some(cond) = &rule.media_condition
                && !*media
                    .entry(cond)
                    .or_insert_with(|| crate::parser::matches_media_query(cond, viewport))
            {
                continue;
            }
            for sel in &rule.selectors {
                // The subject compound (the last one) is included: single
                // compound selectors and pseudo arguments inside it can carry
                // ancestor dependencies (`:where(.dark *)`) or inherited
                // attribute dependencies (`:lang()`, `:dir()`) without an
                // explicit ancestor compound.
                let Some(last) = sel.parts.last() else {
                    continue;
                };
                let last_comb = sel.combinators.get(sel.parts.len().saturating_sub(2));
                let sibling_chain = last_comb.is_some_and(|c| {
                    matches!(c, Combinator::NextSibling | Combinator::SubsequentSibling)
                });
                let mut changed_depth: Option<(usize, bool)> = None;
                for (i, part) in sel.parts[..sel.parts.len().saturating_sub(1)]
                    .iter()
                    .enumerate()
                {
                    if let Some(part_depth) =
                        part_match_can_change(part, doc, changed, changed_index, changes)
                    {
                        let sibling = sibling_chain
                            || sel.combinators[i..sel.parts.len() - 1].iter().any(|c| {
                                matches!(
                                    c,
                                    Combinator::NextSibling | Combinator::SubsequentSibling
                                )
                            });
                        changed_depth = Some(match changed_depth {
                            Some((d, s)) => (d.min(part_depth), s || sibling),
                            None => (part_depth, sibling),
                        });
                    }
                }
                let mut needs_lang_dir = false;
                for (i, part) in sel.parts.iter().enumerate() {
                    let sibling = sibling_chain
                        || sel
                            .combinators
                            .get(i..sel.parts.len().saturating_sub(1))
                            .is_some_and(|tail| {
                                tail.iter().any(|c| {
                                    matches!(
                                        c,
                                        Combinator::NextSibling
                                            | Combinator::SubsequentSibling
                                    )
                                })
                            });
                    match nested_pseudo_dependency(
                        part,
                        doc,
                        changed,
                        changed_index,
                        changes,
                        &mut needs_lang_dir,
                    ) {
                        Ok(Some(part_depth)) => {
                            changed_depth = Some(match changed_depth {
                                Some((d, s)) => (d.min(part_depth), s || sibling),
                                None => (part_depth, sibling),
                            });
                        }
                        Ok(None) => {}
                        // Relational selectors are refused by the delta caller;
                        // bail out conservatively if one is still reachable.
                        Err(()) => return None,
                    }
                }
                if needs_lang_dir {
                    // Inherited attribute dependencies (`:lang()`, `:dir()`)
                    // can flip any descendant; treat them conservatively as
                    // sibling-affecting so the same depth rule applies.
                    let depth =
                        *lang_dir_depth.get_or_insert_with(|| lang_dir_change_depth(doc, changed));
                    if let Some(part_depth) = depth {
                        changed_depth = Some(match changed_depth {
                            Some((d, _)) => (d.min(part_depth), true),
                            None => (part_depth, true),
                        });
                    }
                }
                if let Some((part_depth, sibling)) = changed_depth {
                    if let Some((_, depth, existing_sibling)) =
                        subjects.iter_mut().find(|(s, _, _)| same_compound(s, last))
                    {
                        *depth = (*depth).min(part_depth);
                        *existing_sibling |= sibling;
                    } else {
                        subjects.push((last.clone(), part_depth, sibling));
                        if subjects.len() > 128 {
                            return None;
                        }
                    }
                }
            }
        }
    }
    Some(subjects)
}

/// Depth of the closest changed root whose `lang`/`xml:lang`/`dir` attribute
/// changed. `:lang()` and `:dir()` walk ancestors, so changing one of these
/// attributes can flip a descendant's selector match without mutating it.
fn lang_dir_change_depth(
    doc: &Document,
    changed: &[(NodeId, ElementData)],
) -> Option<usize> {
    let mut best: Option<usize> = None;
    for (id, old) in changed {
        let Some(new) = doc.as_element(*id) else {
            continue;
        };
        let attr_changed = |name: &str| old.get_attr(name) != new.get_attr(name);
        if attr_changed("lang") || attr_changed("xml:lang") || attr_changed("dir") {
            let depth = chain_len(doc, *id).unwrap_or(0);
            best = Some(best.map_or(depth, |d| d.min(depth)));
        }
    }
    best
}

/// Finds ancestor dependencies hidden inside functional pseudo-classes of
/// `part`. Inner complex selectors (`:is`, `:where`, `:not`, ...) contribute
/// their non-subject compounds as ordinary ancestor dependencies
/// (`:where(.dark *)`), then recurse into nested pseudo-classes. `:lang()` /
/// `:dir()` anywhere mark `needs_lang_dir`. `:has()` returns `Err` so the
/// caller falls back to the full cascade.
///
/// Sibling combinators inside nested selectors (`.card:is(.hot + .card)`,
/// `.card:where(.hot ~ .card) .leaf`, `:not(.a + .b)`) are intentionally not
/// encoded here: `SiblingIndex::visit_complex` recurses into the same pseudo
/// lists and records their left-hand compounds, so `detect_attribute_changes`
/// marks the following siblings as forced roots (`is_changed_root` in
/// `variable_delta_visit`). For descendant subjects the depth comparison still
/// fires because the subject is deeper than the changed sibling.
fn nested_pseudo_dependency(
    part: &CompoundSelector,
    doc: &Document,
    changed: &[(NodeId, ElementData)],
    changed_index: &HashMap<NodeId, usize>,
    changes: &ChangedParts,
    needs_lang_dir: &mut bool,
) -> Result<Option<usize>, ()> {
    let mut best: Option<usize> = None;
    for pseudo in &part.pseudos {
        match pseudo {
            PseudoClass::Lang(_) | PseudoClass::Dir(_) => *needs_lang_dir = true,
            PseudoClass::Is(list)
            | PseudoClass::Where(list)
            | PseudoClass::Not(list)
            | PseudoClass::Host(list)
            | PseudoClass::HostContext(list)
            | PseudoClass::Slotted(list) => {
                for inner in list {
                    let subject_at = inner.parts.len().saturating_sub(1);
                    for (index, inner_part) in inner.parts.iter().enumerate() {
                        if index < subject_at
                            && let Some(depth) = part_match_can_change(
                                inner_part,
                                doc,
                                changed,
                                changed_index,
                                changes,
                            )
                        {
                            best = Some(best.map_or(depth, |d| d.min(depth)));
                        }
                        if let Some(depth) = nested_pseudo_dependency(
                            inner_part,
                            doc,
                            changed,
                            changed_index,
                            changes,
                            needs_lang_dir,
                        )? {
                            best = Some(best.map_or(depth, |d| d.min(depth)));
                        }
                    }
                }
            }
            PseudoClass::Has(_) => return Err(()),
            _ => {}
        }
    }
    Ok(best)
}

#[derive(Default, Clone)]
struct VarDeltaNames {
    names: Arc<[String]>,
    hashes: Arc<[u64]>,
}

impl VarDeltaNames {
    fn from_names(mut names: Vec<String>) -> Self {
        names.sort_unstable();
        names.dedup();
        let mut hashes: Vec<u64> = names.iter().map(|n| name_hash(n)).collect();
        hashes.sort_unstable();
        hashes.dedup();
        Self {
            names: Arc::from(names),
            hashes: Arc::from(hashes),
        }
    }
    fn hits(&self, deps: Option<&[u64]>) -> bool {
        let Some(deps) = deps else { return false };
        deps.iter()
            .any(|h| self.hashes.binary_search(h).is_ok())
    }
}

fn diff_custom_props(old: &CustomProperties, new: &CustomProperties) -> VarDeltaNames {
    let mut names: Vec<String> = old
        .keys()
        .into_iter()
        .chain(new.keys())
        .map(str::to_owned)
        .collect();
    names.sort_unstable();
    names.dedup();
    names.retain(|name| old.get(name) != new.get(name));
    VarDeltaNames::from_names(names)
}

fn same_compound(a: &CompoundSelector, b: &CompoundSelector) -> bool {
    a.tag == b.tag
        && a.id == b.id
        && a.classes == b.classes
        && a.attrs.len() == b.attrs.len()
        && a.attrs.iter().zip(&b.attrs).all(|(x, y)| {
            x.name == y.name
                && x.op == y.op
                && x.value == y.value
                && x.case_insensitive == y.case_insensitive
        })
        && a.pseudos.len() == b.pseudos.len()
}

fn inherited_props_differ(a: &ComputedStyle, b: &ComputedStyle) -> bool {
    a.color != b.color
        || a.fill != b.fill
        || a.stroke != b.stroke
        || a.vector != b.vector
        || a.visibility_hidden != b.visibility_hidden
        || a.font_family != b.font_family
        || a.font_size != b.font_size
        || a.font_weight != b.font_weight
        || a.font_features != b.font_features
        || a.italic != b.italic
        || a.leading != b.leading
        || (!a.has_normal_line_height()
            && !b.has_normal_line_height()
            && a.line_height != b.line_height)
        || a.letter_spacing != b.letter_spacing
        || a.text_align != b.text_align
        || a.direction_rtl != b.direction_rtl
        || a.underline != b.underline
        || a.line_through != b.line_through
        || a.text_transform != b.text_transform
        || a.white_space != b.white_space
        || a.text_wrap_balance != b.text_wrap_balance
        || a.list_style_type != b.list_style_type
        || a.border_collapse != b.border_collapse
        || a.border_spacing != b.border_spacing
        || a.border_spacing_y != b.border_spacing_y
        || a.caption_bottom != b.caption_bottom
        || a.cursor_pointer != b.cursor_pointer
        || a.cursor != b.cursor
        || a.pointer_events_none != b.pointer_events_none
        || a.pointer_events != b.pointer_events
        || a.accent_color != b.accent_color
        || a.dark_color_scheme != b.dark_color_scheme
}

fn basic_compound_may_match(part: &CompoundSelector, el: &ElementData) -> bool {
    if let Some(tag) = &part.tag
        && !tag.eq_ignore_ascii_case(&el.tag_name)
    {
        return false;
    }
    if let Some(id) = &part.id
        && el.id.as_deref() != Some(id.as_str())
    {
        return false;
    }
    for class in &part.classes {
        if !el.classes.iter().any(|c| c == class) {
            return false;
        }
    }
    true
}

fn compound_may_match(part: &CompoundSelector, el: &ElementData) -> bool {
    if !basic_compound_may_match(part, el) {
        return false;
    }
    for attr in &part.attrs {
        if !el
            .attributes
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case(&attr.name))
        {
            return false;
        }
    }
    // Pseudo-classes/arguments are treated conservatively as possible matches.
    true
}

#[derive(Default)]
struct ChangedParts {
    gained_by_class: HashMap<String, Vec<NodeId>>,
    lost_by_class: HashMap<String, Vec<NodeId>>,
    changed_ids: HashMap<String, Vec<NodeId>>,
    changed_attrs: HashMap<String, Vec<NodeId>>,
}

impl ChangedParts {
    fn build(doc: &Document, changed: &[(NodeId, ElementData)]) -> Option<Self> {
        let mut out = Self::default();
        for (id, old) in changed {
            let new = doc.as_element(*id)?;
            for class in &new.classes {
                if !old.classes.iter().any(|c| c == class) {
                    out.gained_by_class
                        .entry(class.clone())
                        .or_default()
                        .push(*id);
                }
            }
            for class in &old.classes {
                if !new.classes.iter().any(|c| c == class) {
                    out.lost_by_class
                        .entry(class.clone())
                        .or_default()
                        .push(*id);
                }
            }
            if old.id != new.id {
                if let Some(id_value) = &old.id {
                    out.changed_ids
                        .entry(id_value.clone())
                        .or_default()
                        .push(*id);
                }
                if let Some(id_value) = &new.id {
                    out.changed_ids
                        .entry(id_value.clone())
                        .or_default()
                        .push(*id);
                }
            }
            if old.attributes != new.attributes || old.attr_ns != new.attr_ns {
                let mut keys: Vec<String> = Vec::new();
                for (key, old_value) in &old.attributes {
                    let now = new
                        .attributes
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case(key))
                        .map(|(_, v)| v);
                    if now != Some(old_value) {
                        keys.push(key.to_ascii_lowercase());
                    }
                }
                for (key, _) in &new.attributes {
                    if !old
                        .attributes
                        .iter()
                        .any(|(k, _)| k.eq_ignore_ascii_case(key))
                    {
                        keys.push(key.to_ascii_lowercase());
                    }
                }
                if old.attr_ns != new.attr_ns {
                    keys.extend(
                        old.attributes
                            .iter()
                            .chain(new.attributes.iter())
                            .map(|(k, _)| k.to_ascii_lowercase()),
                    );
                }
                keys.sort_unstable();
                keys.dedup();
                for key in keys {
                    out.changed_attrs.entry(key).or_default().push(*id);
                }
            }
        }
        Some(out)
    }
}

/// True when `part` can match a changed root differently after the attribute
/// update. Pure tag/universal ancestors never change; class/id parts only
/// consult roots whose classes/id actually changed; attributes and pseudo
/// classes stay conservative because their match can depend on values.
fn part_match_can_change(
    part: &CompoundSelector,
    doc: &Document,
    changed: &[(NodeId, ElementData)],
    changed_index: &HashMap<NodeId, usize>,
    changes: &ChangedParts,
) -> Option<usize> {
    if part.id.is_none()
        && part.classes.is_empty()
        && part.attrs.is_empty()
        && part.pseudos.is_empty()
    {
        return None;
    }
    if !part.pseudos.is_empty() {
        let mut best: Option<usize> = None;
        for (id, old) in changed {
            let matches = compound_may_match(part, old)
                || doc
                    .as_element(*id)
                    .is_some_and(|el| compound_may_match(part, el));
            if matches {
                let depth = chain_len(doc, *id).unwrap_or(0);
                best = Some(best.map_or(depth, |d| d.min(depth)));
            }
        }
        return best;
    }
    let mut candidates: Vec<NodeId> = Vec::new();
    let mut any_source = false;
    if let Some(id) = &part.id
        && let Some(list) = changes.changed_ids.get(id)
    {
        candidates.extend_from_slice(list);
        any_source = true;
    }
    for class in &part.classes {
        if let Some(list) = changes.gained_by_class.get(class) {
            candidates.extend_from_slice(list);
            any_source = true;
        }
        if let Some(list) = changes.lost_by_class.get(class) {
            candidates.extend_from_slice(list);
            any_source = true;
        }
    }
    let mut attrs_changed = false;
    for attr in &part.attrs {
        let key = attr.name.to_ascii_lowercase();
        if let Some(list) = changes.changed_attrs.get(&key) {
            candidates.extend_from_slice(list);
            any_source = true;
            attrs_changed = true;
        }
    }
    if !any_source {
        return None;
    }
    candidates.sort_unstable_by_key(|id| id.0);
    candidates.dedup();
    let mut best: Option<usize> = None;
    for id in candidates {
        let Some(&at) = changed_index.get(&id) else {
            continue;
        };
        let old = &changed[at].1;
        let new = doc.as_element(id);
        let changed_here = if attrs_changed
            && !part.attrs.is_empty()
            && (basic_compound_may_match(part, old)
                || new.is_some_and(|el| basic_compound_may_match(part, el)))
        {
            // Attribute values (not only existence) participate in matching;
            // any change under a matching ancestor is authoritative here.
            true
        } else {
            let old_matches = compound_may_match(part, old);
            let new_matches = new.is_some_and(|el| compound_may_match(part, el));
            old_matches != new_matches
        };
        if changed_here {
            let depth = chain_len(doc, id).unwrap_or(0);
            best = Some(best.map_or(depth, |d| d.min(depth)));
        }
    }
    best
}

fn chain_len(doc: &Document, node: NodeId) -> Option<usize> {
    let mut count = 0;
    let mut cur = flat_parent(doc, node);
    while let Some(id) = cur {
        if doc.as_element(id).is_some() {
            count += 1;
        }
        cur = flat_parent(doc, id);
        if count > 512 {
            return None;
        }
    }
    Some(count)
}

#[allow(clippy::too_many_arguments)]
fn variable_delta_visit<'b>(
    doc: &Document,
    node: NodeId,
    parent_style: &ComputedStyle,
    parent_old_custom: &CustomProperties,
    parent_new_custom: &CustomProperties,
    depth: usize,
    old_item: bool,
    item: bool,
    old_inlinify: bool,
    inlinify: bool,
    filter_parent: Filter,
    incoming: &VarDeltaNames,
    parent_inherited_changed: bool,
    parent_only_color: bool,
    parent_style_changed: bool,
    root_font_changed: bool,
    root_font_size: &mut f32,
    index: &'b RuleIndex,
    viewport: MediaViewport,
    interaction: &InteractionState,
    sheets: &[&Stylesheet],
    entries: &Elements,
    changed_index: &HashMap<NodeId, usize>,
    forced: &HashSet<NodeId>,
    subjects: &[(CompoundSelector, usize, bool)],
    overlay: &mut HashMap<NodeId, ComputedStyle>,
    containers: &mut crate::container::Context<'_>,
    cand_buf: &mut Vec<&'b IndexedRule>,
    recomputed: &mut Vec<NodeId>,
    patched: &mut Vec<NodeId>,
    budget: &mut DeltaBudget,
    split_depth: u8,
    lanes: usize,
) -> Option<()> {
    budget.visit();
    let entry = entries.entries.get(&node)?;
    let old_style = entry.style.clone()?;
    let el = doc.as_element(node)?;
    if el.namespace == Namespace::Svg || el.tag_name == "svg" {
        return None;
    }
    let is_changed_root = changed_index.contains_key(&node) || forced.contains(&node);
    let is_root_html = node == doc.document_element().unwrap_or(node);
    // The element's parent gained/lost flex/grid/contents/ruby blockification
    // context since the cached pass: `adjust_box` can change `display` even
    // though the element's own declarations are identical.
    let box_context_changed = old_item != item || old_inlinify != inlinify;
    let parent_dependent_changed = parent_style_changed && old_style.parent_dependent;
    let local_custom = old_style.custom_props != *parent_old_custom;
    let deps_hit = incoming.hits(old_style.var_deps.as_deref());
    let subject_hit = subjects.iter().any(|(part, ancestor_depth, sibling)| {
        let depth_ok = if *sibling {
            depth >= *ancestor_depth
        } else {
            depth > *ancestor_depth
        };
        depth_ok && compound_may_match(part, el)
    });
    if old_style.display == Display::None {
        // Hidden leaf (`<script>`, `<style>`, ...): keep its hidden status and
        // only patch inherited paint/custom properties. Any selector, variable
        // or structural change could reveal it, so fall back to the full pass.
        if is_changed_root
            || deps_hit
            || subject_hit
            || (local_custom && !incoming.names.is_empty())
            || root_font_changed
            || parent_dependent_changed
            || !entry.children.is_empty()
            || (parent_inherited_changed
                && !(parent_only_color
                    && !old_style.own_color
                    && !old_style.color_ambiguous
                    && super::can_patch_inherited_color(&old_style)))
        {
            return None;
        }
        let mut s = old_style.clone();
        let mut changed_patch = false;
        if parent_inherited_changed {
            s.color = parent_style.color;
            super::finalize_box_paint(&mut s);
            changed_patch = true;
        }
        if !incoming.names.is_empty() && !local_custom {
            s.custom_props = parent_style.custom_props.clone();
            changed_patch = true;
        }
        overlay.insert(node, s);
        if changed_patch {
            patched.push(node);
        }
        return Some(());
    }
    if !entry.children_populated {
        return None;
    }
    let forced_recompute = is_changed_root
        || deps_hit
        || subject_hit
        || (local_custom && !incoming.names.is_empty())
        || box_context_changed
        || root_font_changed
        || parent_dependent_changed;
    // Descendants that only inherit a changed `color` and have no own color
    // declaration (or variable dependency / selector change) can patch the
    // inherited color in place instead of running the full cascade for the node.
    let fast_color_inherit = !forced_recompute
        && parent_inherited_changed
        && parent_only_color
        && !old_style.own_color
        && !old_style.color_ambiguous
        && super::can_patch_inherited_color(&old_style);
    // An element with its own independent `color` and no currentColor-dependent
    // fields is unaffected by the inherited color change entirely.
    let fast_own_color = !forced_recompute
        && parent_inherited_changed
        && parent_only_color
        && old_style.own_color
        && !old_style.color_ambiguous
        && super::can_patch_inherited_color(&old_style);
    let recompute =
        forced_recompute || (parent_inherited_changed && !fast_color_inherit && !fast_own_color);
    let filter_tree = !doc.has_shadow_trees();
    let filter = if filter_tree {
        Filter::element(filter_parent, el)
    } else {
        Filter::unrestricted()
    };
    let new_style = if recompute {
        containers.truncate(depth);
        let mut s = compute_node(
            doc,
            node,
            parent_style,
            root_font_size,
            is_root_html,
            index,
            viewport,
            interaction,
            filter,
            cand_buf,
            sheets,
            containers,
        );
        adjust_box(
            doc,
            node,
            is_root_html,
            item,
            inlinify,
            viewport,
            &mut s,
        );
        if s.display == Display::None {
            return None;
        }
        recomputed.push(node);
        if !budget.spend(recomputed.len()) {
            return None;
        }
        s
    } else if fast_color_inherit
        || fast_own_color
        || (!incoming.names.is_empty() && !local_custom)
    {
        let mut s = old_style.clone();
        let mut changed_patch = false;
        if fast_color_inherit {
            s.color = parent_style.color;
            super::finalize_box_paint(&mut s);
            changed_patch = true;
        }
        if !incoming.names.is_empty() && !local_custom {
            s.custom_props = parent_style.custom_props.clone();
            changed_patch = true;
        }
        if changed_patch {
            patched.push(node);
        }
        s
    } else {
        old_style.clone()
    };
    // Changed custom properties visible to children. When this node simply
    // inherits the parent's new scope, the changed names are exactly the
    // parent's outgoing set (shared Arc slices, no per-node allocation).
    let inherits_parent_new = new_style.custom_props == *parent_new_custom;
    let outgoing = if !local_custom && inherits_parent_new {
        incoming.clone()
    } else {
        diff_custom_props(&old_style.custom_props, &new_style.custom_props)
    };
    let inherited_changed = inherited_props_differ(&old_style, &new_style);
    let style_changed = !old_style.same_data(&new_style);
    let next_root_font_changed = root_font_changed
        || (is_root_html && old_style.font_size != new_style.font_size);
    let outgoing_only_color = inherited_changed
        && super::inherited_only_color_diff(&old_style, &new_style);
    // Outgoing box/inlinification context for children, old and new. A
    // parent turning into flex/grid/contents (or ruby) blockifies or inlinifies
    // otherwise unchanged children.
    let old_next_item = matches!(
        old_style.display,
        Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
    ) || (old_item && old_style.display == Display::Contents);
    let old_next_inlinify = old_style.display.is_ruby_container()
        || (old_inlinify && matches!(old_style.display, Display::Contents | Display::Inline));
    let next_item = matches!(
        new_style.display,
        Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
    ) || (item && new_style.display == Display::Contents);
    let next_inlinify = new_style.display.is_ruby_container()
        || (inlinify && matches!(new_style.display, Display::Contents | Display::Inline));
    overlay.insert(node, new_style.clone());
    let old_custom_for_children = old_style.custom_props.clone();
    let new_custom_for_children = new_style.custom_props.clone();
    containers.enter(node, &new_style);
    if split_depth > 0 && lanes >= 2 && entry.children.len() >= 2 {
        let weights: Vec<(NodeId, usize)> = entry
            .children
            .iter()
            .map(|&child| (child, subtree_entry_count(entries, child)))
            .collect();
        let total_weight: usize = weights.iter().map(|(_, weight)| *weight).sum();
        if total_weight >= 1024 {
            let bin_count = lanes.min(entry.children.len());
            let mut bins: Vec<(Vec<NodeId>, usize)> =
                (0..bin_count).map(|_| (Vec::new(), 0usize)).collect();
            for (child, weight) in weights {
                let idx = bins
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, (_, weight))| *weight)
                    .map(|(i, _)| i)
                    .unwrap_or(0);
                bins[idx].0.push(child);
                bins[idx].1 += weight;
            }
            let bins: Vec<(Vec<NodeId>, usize)> = bins
                .into_iter()
                .filter(|(nodes, _)| !nodes.is_empty())
                .collect();
            if bins.len() >= 2 {
                let base_containers = containers.clone();
                let branch_root_font = *root_font_size;
                let child_split_depth = split_depth.saturating_sub(1);
                let child_lanes = if child_split_depth > 0 { 2 } else { 1 };
                overlay.reserve(total_weight);
                recomputed.reserve(total_weight);
                let run_bin = |bin: &[NodeId],
                               bin_weight: usize|
                 -> Option<(HashMap<NodeId, ComputedStyle>, Vec<NodeId>, Vec<NodeId>)> {
                        let mut b_overlay =
                            HashMap::with_capacity(bin.len().saturating_mul(8).max(16));
                        let mut b_recomputed = Vec::new();
                        let mut b_patched = Vec::new();
                        let mut b_containers = base_containers.clone();
                        let mut b_cand_buf: Vec<&IndexedRule> = Vec::with_capacity(64);
                        let mut b_budget = DeltaBudget::new(bin_weight);
                        let mut b_root_font = branch_root_font;
                        let b_root_font_changed = next_root_font_changed;
                        for &child in bin {
                            let child_entry = entries.entries.get(&child)?;
                            if child_entry.never_reuse || child_entry.style.is_none() {
                                return None;
                            }
                            variable_delta_visit(
                                doc,
                                child,
                                &new_style,
                                &old_custom_for_children,
                                &new_custom_for_children,
                                depth + 1,
                                old_next_item,
                                next_item,
                                old_next_inlinify,
                                next_inlinify,
                                filter,
                                &outgoing,
                                inherited_changed,
                                outgoing_only_color,
                                style_changed,
                                b_root_font_changed,
                                &mut b_root_font,
                                index,
                                viewport,
                                interaction,
                                sheets,
                                entries,
                                changed_index,
                                forced,
                                subjects,
                                &mut b_overlay,
                                &mut b_containers,
                                &mut b_cand_buf,
                                &mut b_recomputed,
                                &mut b_patched,
                                &mut b_budget,
                                child_split_depth,
                                child_lanes,
                            )?;
                        }
                        Some((b_overlay, b_recomputed, b_patched))
                    };
                let results: Vec<Option<(HashMap<NodeId, ComputedStyle>, Vec<NodeId>, Vec<NodeId>)>> =
                    std::thread::scope(|scope| {
                        let mut handles = Vec::new();
                        let mut iter = bins.iter();
                        let first = iter.next().expect("bins non-empty");
                        for (bin, weight) in iter {
                            let run_bin = &run_bin;
                            let weight = *weight;
                            let spawned = std::thread::Builder::new()
                                .name("ferrum-style-delta".into())
                                .stack_size(8 * 1024 * 1024)
                                .spawn_scoped(scope, move || run_bin(bin, weight));
                            match spawned {
                                Ok(handle) => handles.push(handle),
                                Err(_) => return Vec::new(),
                            }
                        }
                        let mut out = Vec::with_capacity(handles.len() + 1);
                        out.push(run_bin(&first.0, first.1));
                        for handle in handles {
                            out.push(handle.join().unwrap());
                        }
                        out
                    });
                let mut failed = false;
                if results.is_empty() {
                    for (bin, weight) in &bins {
                        match run_bin(bin, *weight) {
                            Some((b_overlay, b_recomputed, b_patched)) => {
                                budget.remaining =
                                    budget.remaining.saturating_sub(b_recomputed.len());
                                recomputed.extend(b_recomputed);
                                patched.extend(b_patched);
                                overlay.extend(b_overlay);
                            }
                            None => {
                                failed = true;
                                break;
                            }
                        }
                    }
                } else {
                    for result in results {
                        match result {
                            Some((b_overlay, b_recomputed, b_patched)) => {
                                budget.remaining =
                                    budget.remaining.saturating_sub(b_recomputed.len());
                                recomputed.extend(b_recomputed);
                                patched.extend(b_patched);
                                overlay.extend(b_overlay);
                            }
                            None => failed = true,
                        }
                    }
                }
                budget.visited = budget.visited.saturating_add(total_weight);
                containers.truncate(depth);
                if failed {
                    return None;
                }
                return Some(());
            }
        }
    }
    for &child in &entry.children {
        let child_entry = entries.entries.get(&child)?;
        if child_entry.never_reuse || child_entry.style.is_none() {
            containers.truncate(depth);
            return None;
        }
        variable_delta_visit(
            doc,
            child,
            &new_style,
            &old_custom_for_children,
            &new_custom_for_children,
            depth + 1,
            old_next_item,
            next_item,
            old_next_inlinify,
            next_inlinify,
            filter,
            &outgoing,
            inherited_changed,
            outgoing_only_color,
            style_changed,
            next_root_font_changed,
            root_font_size,
            index,
            viewport,
            interaction,
            sheets,
            entries,
            changed_index,
            forced,
            subjects,
            overlay,
            containers,
            cand_buf,
            recomputed,
            patched,
            budget,
            split_depth,
            lanes,
        )?;
    }
    containers.truncate(depth);
    Some(())
}

fn subtree_entry_count(entries: &Elements, root: NodeId) -> usize {
    let mut stack = vec![root];
    let mut count = 0usize;
    while let Some(id) = stack.pop() {
        let Some(entry) = entries.entries.get(&id) else {
            continue;
        };
        count += 1;
        if count > 65536 {
            return count;
        }
        stack.extend(entry.children.iter().copied());
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{parse_stylesheet, style::compute_styles_from_root};
    use ferrum_html::parse_html;

    fn check(
        cache: &mut StyleCache,
        doc: &Document,
        sheets: &[Rc<Stylesheet>],
        interaction: &InteractionState,
        vp: MediaViewport,
    ) {
        let cached = cache.compute(doc, sheets, vp, interaction);
        let expected = compute_styles_from_root(
            doc,
            doc.root(),
            sheets.iter().map(Rc::as_ref),
            vp,
            interaction,
        );
        assert_eq!(cached.len(), expected.len());
        for (id, style) in &cached {
            let pair = |st: &ComputedStyle| {
                format!(
                    "{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
                    st.display,
                    st.color,
                    st.background_color,
                    st.width,
                    st.font_size,
                    st.before_content,
                    st.height,
                    st.font_weight
                )
            };
            assert_eq!(pair(style), pair(&expected[id]), "stale node {id:?}");
        }
    }
    #[test]
    fn cache_invalidates_selectors_in_both_directions_and_preserves_siblings() {
        let mut doc = parse_html(
            "<body><article><header></header><section><i id=m></i></section><aside></aside><output></output></article><p></p>",
        );
        let sheet = Rc::new(parse_stylesheet(
            r#"
        article:has(.active) aside {width:101px}
        section:has([checked]) ~ output {width:10rem}
        :where(article:has(:focus)) header {font-size:22px}
        i:empty{font-size:20px}
        section.hot + aside{height:37px}
        section.hot ~ output{color:green}
        header:nth-last-child(4){background:#bdf}
        section + aside:hover{font-weight:700}
        p:hover{height:14px}
        i::before{content:attr(id)}
        [DATA-K]{width:35px}
        @media(max-width:500px){i{height:14px}}
        "#,
        ));
        let mut sheets = vec![sheet];
        let mut cache = StyleCache::default();
        let mut interaction = InteractionState::default();
        let mut view = MediaViewport::default();
        let m = doc.get_element_by_id("m").unwrap();
        let section = doc.nodes[m.0].parent.unwrap();
        let article = doc.nodes[section.0].parent.unwrap();
        let aside = doc.element_children(article)[2];
        macro_rules! verify {
            () => {
                check(&mut cache, &doc, &sheets, &interaction, view)
            };
        }
        verify!();
        verify!();
        assert!(!cache.nodes.entries[&aside].invalid);
        doc.set_attribute(m, "class", "active");
        verify!();
        doc.set_attribute(m, "checked", "");
        verify!();
        doc.set_attribute(m, "DATA-K", "a");
        verify!();
        doc.set_attribute(section, "class", "hot");
        verify!();
        doc.set_text_content(m, "yes");
        verify!();
        doc.remove_attribute(m, "class");
        verify!();
        doc.remove_attribute(section, "class");
        verify!();
        doc.set_attribute(m, "id", "updated");
        verify!();
        interaction.hovered.insert(aside);
        verify!();
        interaction.focused = Some(m);
        verify!();
        interaction.focused = None;
        verify!();
        let late = doc.create_element("label", Namespace::Html, vec![]);
        doc.append_child(article, late);
        verify!();
        doc.insert_before(article, late, Some(section));
        verify!();
        doc.detach(late);
        verify!();
        doc.detach(section);
        verify!();
        doc.insert_before(article, section, Some(aside));
        verify!();
        view.width = 490.;
        verify!();
        sheets.push(Rc::new(parse_stylesheet(
            "section {color:red} aside{height:67px}",
        )));
        verify!();
        sheets.swap(0, 1);
        verify!();
        sheets.remove(0);
        verify!();
    }

    #[test]
    fn filter_allows_sibling_ancestors_and_case_insensitive_attribute_names() {
        let mut doc = parse_html(
            "<body><div class=before></div><article><header></header><section><i id=m></i></section></article>",
        );
        let m = doc.get_element_by_id("m").unwrap();
        doc.set_attribute(m, "DATA-K", "1");
        let sheet = parse_stylesheet(
            ".before+article header~section > i[DATA-k]{height:81px}[data-k]{width:12px}",
        );
        let styles = crate::compute_styles(
            &doc,
            &[sheet],
            MediaViewport::default(),
            &InteractionState::default(),
        );
        assert_eq!(styles[&m].height.resolve(0.), Some(81.));
        assert_eq!(styles[&m].width.resolve(0.), Some(12.));
    }

    #[test]
    fn relative_anchors_update_across_siblings_and_reuse_unrelated_styles() {
        let mut doc = parse_html(
            "<main id=root><p id=f></p>text <div id=d><em id=e></em></div><b id=b></b><article></article></main>",
        );
        let root = doc.get_element_by_id("root").unwrap();
        let f = doc.get_element_by_id("f").unwrap();
        let d = doc.get_element_by_id("d").unwrap();
        let e = doc.get_element_by_id("e").unwrap();
        let b = doc.get_element_by_id("b").unwrap();
        let sheets = [Rc::new(parse_stylesheet(
            r#"
            main:not(:has(> div .on)) {color:green}
            p:has(+ div > em.on) {height:75px}
            p:has(~ b.alert) {width:81px}
            p:has(+ div > em.on) ~ article {width:90px}
            div:has(> em:focus, + .alert) {height:27px}
            :has(> .warn) {font-weight:700}
            div:has(main em){width:999px}
        "#,
        ))];
        let mut cache = StyleCache::default();
        let mut state = InteractionState::default();
        let vp = MediaViewport::default();
        macro_rules! refresh {
            () => {
                check(&mut cache, &doc, &sheets, &state, vp)
            };
        }
        refresh!();
        let before = cache.nodes.get(root).unwrap().clone();
        doc.set_attribute(e, "title", "update");
        refresh!();
        assert!(std::sync::Arc::ptr_eq(&before.0, &cache.nodes.get(root).unwrap().0));
        state.focused = Some(e);
        refresh!();
        assert_eq!(cache.nodes.get(d).unwrap().height.resolve(0.), Some(27.));
        assert_ne!(cache.nodes.get(d).unwrap().width.resolve(0.), Some(999.));
        state.focused = None;
        doc.set_attribute(e, "class", "on");
        refresh!();
        assert_eq!(cache.nodes.get(f).unwrap().height.resolve(0.), Some(75.));
        doc.set_attribute(b, "class", "alert");
        refresh!();
        assert_eq!(cache.nodes.get(f).unwrap().width.resolve(0.), Some(81.));
        doc.detach(d);
        refresh!();
        assert_ne!(cache.nodes.get(f).unwrap().height.resolve(0.), Some(75.));
        doc.insert_before(root, d, Some(b));
        refresh!();
        doc.set_attribute(e, "class", "warn");
        refresh!();
        doc.detach(b);
        refresh!();
        doc.remove_attribute(e, "class");
        refresh!();
    }

    #[test]
    fn shadow_trees_preserve_correctness_while_reusing_light_dom_siblings() {
        let mut doc = parse_html(
            "<body><div id='host'><span id='slotted'>hi</span></div><section id='sib'><p id='leaf'>ok</p></section></body>",
        );
        let host = doc.get_element_by_id("host").unwrap();
        let sib = doc.get_element_by_id("sib").unwrap();
        let leaf = doc.get_element_by_id("leaf").unwrap();
        let shadow = doc
            .attach_shadow(ferrum_html::ShadowRoot {
                host,
                closed: false,
                declarative: false,
                delegates_focus: false,
                manual: false,
                clonable: false,
                serializable: false,
            })
            .unwrap();
        let slot = doc.create_element("slot", Namespace::Html, vec![]);
        doc.append_child(shadow, slot);

        let doc_sheet = Rc::new(parse_stylesheet(
            "#sib { width: 200px; } #leaf { color: green; }",
        ));
        let mut shadow_sheet = parse_stylesheet(
            ":host { height: 60px; } ::slotted(span) { font-weight: 700; }",
        );
        shadow_sheet.scope = Some(shadow);
        let sheets = [doc_sheet, Rc::new(shadow_sheet)];
        let mut cache = StyleCache::default();
        let state = InteractionState::default();
        let vp = MediaViewport::default();

        check(&mut cache, &doc, &sheets, &state, vp);
        let sib_before = cache.nodes.get(sib).unwrap().clone();
        let leaf_before = cache.nodes.get(leaf).unwrap().clone();
        check(&mut cache, &doc, &sheets, &state, vp);
        assert!(std::sync::Arc::ptr_eq(&sib_before.0, &cache.nodes.get(sib).unwrap().0));
        assert!(std::sync::Arc::ptr_eq(&leaf_before.0, &cache.nodes.get(leaf).unwrap().0));
        assert!(cache.nodes.get(host).is_none());
    }

    #[test]
    fn limited_scope_hover_delta_matches_full_cascade_on_entry_and_exit() {
        let doc = parse_html(r#"<body>
            <main id=outer><button id=trigger></button>
              <section id=area class=area>
                <div><div id=item></div></div>
                <div id=boundary class=limit><div id=blocked></div></div>
              </section>
            </main><aside id=other></aside>
        </body>"#);
        let id = |name| doc.get_element_by_id(name).unwrap();
        let vp = MediaViewport::default();
        let rule = "{ #item, #boundary, #blocked { width:51px } }";
        for (target, prelude) in [
            ("area", "@scope (.area:hover) to (.limit)"),
            ("area", "@scope (section.area:is(:hover, .pinned)) to (.limit)"),
            ("trigger", "@scope (#trigger:hover + .area) to (.limit)"),
            ("trigger", "@scope (#trigger:hover ~ .area) to (.limit)"),
            ("outer", "@scope (main:hover) to (.stop) { @scope (.area) to (.limit)"),
            ("area", "@scope (main) to (.stop) { @scope (.area:hover) to (.limit)"),
        ] {
            let end = if prelude.contains('{') { "}" } else { "" };
            let sheet = format!("div {{ width:11px }} {prelude} {rule} {end}");
            let sheets = [Rc::new(parse_stylesheet(&sheet))];
            let mut cache = StyleCache::default();
            let mut state = InteractionState::default();
            let mut styles = cache.compute(&doc, &sheets, vp, &state);
            assert_eq!(styles[&id("item")].width.resolve(0.), Some(11.));
            for hover in [true, false] {
                state.hovered.clear();
                if hover {
                    state.hovered.insert(id(target));
                }
                let delta = cache.compute_hover_delta(&doc, &sheets, vp, &state, &[id(target)], &styles)
                    .expect("scope permits a localized hover update");
                assert!(!delta.contains_key(&id("other")));
                styles.extend(delta);
                let full = compute_styles_from_root(&doc, doc.root(), sheets.iter().map(Rc::as_ref), vp, &state);
                let cached = cache.compute(&doc, &sheets, vp, &state);
                for name in ["item", "boundary", "blocked"] {
                    let expected = if hover && name == "item" { 51. } else { 11. };
                    let node = id(name);
                    assert_eq!(full[&node].width.resolve(0.), Some(expected), "{prelude} at {name}, hover={hover}");
                    assert_eq!(styles[&node].width, full[&node].width, "{prelude} at {name}, hover={hover}");
                    assert_eq!(cached[&node].width, full[&node].width, "{prelude} cached {name}");
                }
            }
        }
    }

    #[test]
    fn limited_scope_roots_invalidate_on_sibling_and_relational_changes() {
        let mut doc = parse_html("<body><div id=before></div><section class=area><i id=flag></i><div id=item></div></section></body>");
        let before = doc.get_element_by_id("before").unwrap();
        let flag = doc.get_element_by_id("flag").unwrap();
        let item = doc.get_element_by_id("item").unwrap();
        let vp = MediaViewport::default();
        let sheets = [Rc::new(parse_stylesheet("
            #item { width:11px; height:12px }
            @scope (.on + .area) to (.limit) { #item { width:51px } }
            @scope (.area:has(> .on)) to (.limit) { #item { height:52px } }
        "))];
        let mut cache = StyleCache::default();
        let state = InteractionState::default();
        check(&mut cache, &doc, &sheets, &state, vp);
        for (node, class, width, height) in [
            (before, "on", 51., 12.), (flag, "on", 51., 52.),
            (before, "off", 11., 52.), (flag, "off", 11., 12.),
        ] {
            doc.set_attribute(node, "class", class);
            check(&mut cache, &doc, &sheets, &state, vp);
            let style = cache.nodes.get(item).unwrap();
            assert_eq!(style.width.resolve(0.), Some(width));
            assert_eq!(style.height.resolve(0.), Some(height));
        }
    }

    #[test]
    fn limited_scope_relational_hover_requests_full_recalculation() {
        let doc = parse_html("<body><main><button id=flag></button><div id=item></div></main></body>");
        let flag = doc.get_element_by_id("flag").unwrap();
        let item = doc.get_element_by_id("item").unwrap();
        let vp = MediaViewport::default();
        let sheets = [Rc::new(parse_stylesheet("div{width:11px}
            @scope (main:has(button:hover)) to (.limit) { #item {width:51px} }"))];
        let mut cache = StyleCache::default();
        let mut state = InteractionState::default();
        let mut styles = cache.compute(&doc, &sheets, vp, &state);
        for hover in [true, false] {
            state.hovered.clear();
            if hover { state.hovered.insert(flag); }
            assert!(cache.compute_hover_delta(&doc, &sheets, vp, &state, &[flag], &styles).is_none());
            styles = cache.compute(&doc, &sheets, vp, &state);
            let full = compute_styles_from_root(&doc, doc.root(), sheets.iter().map(Rc::as_ref), vp, &state);
            assert_eq!(styles[&item].width, full[&item].width);
            assert_eq!(styles[&item].width.resolve(0.), Some(if hover { 51. } else { 11. }));
        }
    }

    #[test]
    fn localized_hover_propagates_direction_to_unhovered_descendants() {
        let doc = parse_html("<body><div id='p'><div><span id='leaf'>text</span></div></div></body>");
        let sheets = [Rc::new(parse_stylesheet(
            "#p:hover { direction: rtl } #leaf { padding-inline-start: 11px }",
        ))];
        let p = doc.get_element_by_id("p").unwrap();
        let leaf = doc.get_element_by_id("leaf").unwrap();
        let vp = MediaViewport::default();
        let mut cache = StyleCache::default();
        let mut interaction = InteractionState::default();
        let mut styles = cache.compute(&doc, &sheets, vp, &interaction);
        for hover in [true, false] {
            interaction.hovered.clear();
            if hover {
                interaction.hovered.insert(p);
            }
            let delta = cache.compute_hover_delta(&doc, &sheets, vp, &interaction, &[p], &styles)
                .expect("localized direction change");
            styles.extend(delta);
            let full = compute_styles_from_root(
                &doc, doc.root(), sheets.iter().map(Rc::as_ref), vp, &interaction,
            );
            let cached = cache.compute(&doc, &sheets, vp, &interaction);
            for cascade in [&styles, &cached] {
                assert_eq!(cascade[&leaf].direction_rtl, hover);
                assert_eq!(cascade[&leaf].padding_left, full[&leaf].padding_left);
                assert_eq!(cascade[&leaf].padding_right, full[&leaf].padding_right);
            }
        }
    }

    #[test]
    fn localized_hover_delta_updates_only_affected_nodes_and_matches_full_cascade() {
        let mut html = String::from("<body><main id='m'>");
        for i in 0..80 {
            html.push_str(&format!(
                "<p id='p{i}'><a id='a{i}' href='#{i}'>Link {i}</a></p>"
            ));
        }
        html.push_str(
            "<div id='card' class='card'><span id='title' class='title'>T</span></div>\
             <button id='btn' class='btn'>B</button><div id='tip' class='tip'>Tip</div>\
             <div id='varbox' class='varbox'><em id='varleaf'>V</em></div></main></body>",
        );
        let doc = parse_html(&html);
        let sheets = [Rc::new(parse_stylesheet(
            r#"
            a { text-decoration: none; }
            a:hover { color: rgb(220, 38, 38); text-decoration: underline; }
            .card:hover .title { color: rgb(16, 185, 129); }
            .btn:hover + .tip { color: rgb(37, 99, 235); }
            .varbox:hover { --ink: rgb(234, 88, 12); }
            .varbox em { color: var(--ink, rgb(10, 10, 10)); }
            "#,
        ))];
        let vp = MediaViewport::default();
        let mut cache = StyleCache::default();
        let mut interaction = InteractionState::default();
        let mut styles = cache.compute(&doc, &sheets, vp, &interaction);

        let verify_hover = |cache: &mut StyleCache,
                            styles: &mut HashMap<NodeId, ComputedStyle>,
                            interaction: &InteractionState,
                            changed: &[NodeId],
                            max_recomputed: usize| {
            let delta = cache
                .compute_hover_delta(&doc, &sheets, vp, interaction, changed, styles)
                .expect("expected localized hover delta");
            assert!(
                delta.len() <= max_recomputed,
                "expected <= {max_recomputed} recomputed nodes, got {}",
                delta.len()
            );
            styles.extend(delta);
            let expected = compute_styles_from_root(
                &doc,
                doc.root(),
                sheets.iter().map(Rc::as_ref),
                vp,
                interaction,
            );
            assert_eq!(styles.len(), expected.len());
            for (id, st) in styles.iter() {
                let exp = &expected[id];
                assert_eq!(st.color, exp.color, "color mismatch on {id:?}");
                assert_eq!(st.underline, exp.underline, "underline mismatch on {id:?}");
            }
        };

        // 1. Hovering link a5 in an 80-paragraph article recomputes ONLY p5/a5 (not p6..p79!).
        let p5 = doc.get_element_by_id("p5").unwrap();
        let a5 = doc.get_element_by_id("a5").unwrap();
        interaction.hovered.insert(p5);
        interaction.hovered.insert(a5);
        verify_hover(&mut cache, &mut styles, &interaction, &[p5, a5], 4);
        assert_eq!(styles[&a5].color, crate::CssColor::rgb(220, 38, 38));
        assert!(styles[&a5].underline);

        // 2. Moving hover to .card updates descendant .title.
        let card = doc.get_element_by_id("card").unwrap();
        let title = doc.get_element_by_id("title").unwrap();
        interaction.hovered.clear();
        interaction.hovered.insert(card);
        verify_hover(&mut cache, &mut styles, &interaction, &[p5, a5, card], 8);
        assert_eq!(styles[&title].color, crate::CssColor::rgb(16, 185, 129));
        assert!(!styles[&a5].underline);

        // 3. Hovering .btn updates immediate next sibling .tip via `.btn:hover + .tip`.
        let btn = doc.get_element_by_id("btn").unwrap();
        let tip = doc.get_element_by_id("tip").unwrap();
        interaction.hovered.clear();
        interaction.hovered.insert(btn);
        verify_hover(&mut cache, &mut styles, &interaction, &[card, btn], 8);
        assert_eq!(styles[&tip].color, crate::CssColor::rgb(37, 99, 235));

        // 4. Hovering .varbox propagates custom property `--ink` into descendant `em`.
        let varbox = doc.get_element_by_id("varbox").unwrap();
        let varleaf = doc.get_element_by_id("varleaf").unwrap();
        interaction.hovered.clear();
        interaction.hovered.insert(varbox);
        verify_hover(&mut cache, &mut styles, &interaction, &[btn, varbox], 8);
        assert_eq!(styles[&varleaf].color, crate::CssColor::rgb(234, 88, 12));

        // 5. Subsequent full cache.compute() remains 100% consistent with cached hover flags.
        check(&mut cache, &doc, &sheets, &interaction, vp);
    }

    #[test]
    fn ua_hidden_elements_skip_eager_descendant_styles_and_support_on_demand_lookup() {
        let mut html = String::from(
            "<html><head><base id='b' href='/'><basefont id='bf'></head><body>\
             <area id='ar'><param id='pr'><noembed id='ne'>x</noembed><ruby>漢<rp id='rp'>(</rp><rt>h</rt></ruby>\
             <datalist id='dl' style='color: rgb(17, 136, 51); font-size: 22px; --accent: rgb(180, 40, 200);'>",
        );
        for i in 0..500 {
            html.push_str(&format!("<option id='o{i}' class='opt'>Item {i}</option>"));
        }
        html.push_str(
            "</datalist>\
             <div id='hidden_svg' style='display:none'><svg id='sp'><defs><path id='p1' d='M0 0'/></defs></svg></div>\
             <div id='vis'>hello</div></body></html>",
        );
        let mut doc = parse_html(&html);
        let sheets = [Rc::new(parse_stylesheet(
            ".opt { background-color: var(--accent); font-weight: 700; } #p1 { fill: rgb(1, 2, 3); }",
        ))];
        let vp = MediaViewport::default();
        let interaction = InteractionState::default();
        let mut cache = StyleCache::default();
        let styles = cache.compute(&doc, &sheets, vp, &interaction);

        let b = doc.get_element_by_id("b").unwrap();
        assert!(!styles.contains_key(&b), "<base> inside <head> must not be eagerly styled");
        for id in ["b", "bf", "ar", "pr", "ne", "rp", "dl"] {
            let nid = doc.get_element_by_id(id).unwrap();
            let st = styles.get(&nid).cloned().unwrap_or_else(|| {
                cache
                    .compute_one_with_current(&doc, nid, &interaction, &styles)
                    .expect("on-demand style for hidden element")
            });
            assert_eq!(st.display, Display::None, "{id} must be display:none");
        }
        // None of the 500 `<option>` descendants should be eagerly materialized in `styles`.
        assert!(
            styles.len() < 40,
            "expected display:none descendants to be skipped, got styles.len()={}",
            styles.len()
        );
        let opt = doc.get_element_by_id("o42").unwrap();
        assert!(!styles.contains_key(&opt));

        // On-demand computation still resolves inherited color/font-size, custom properties, and author rules.
        let opt_style = cache
            .compute_one_with_current(&doc, opt, &interaction, &styles)
            .expect("on-demand style for <option> inside <datalist>");
        assert_eq!(opt_style.color, crate::CssColor::rgb(17, 136, 51));
        assert_eq!(opt_style.font_size, 22.0);
        assert_eq!(opt_style.background_color, crate::CssColor::rgb(180, 40, 200));
        assert_eq!(opt_style.font_weight, 700);

        // Hidden SVG sprite sheets stay eagerly styled for `<use>` / paint-server references.
        let p1 = doc.get_element_by_id("p1").unwrap();
        assert_eq!(
            styles[&p1].fill.rgba(styles[&p1].color),
            Some([1, 2, 3, 255])
        );

        // Toggling `<datalist>` to `display: block` reveals and styles all descendants accurately.
        let dl = doc.get_element_by_id("dl").unwrap();
        doc.set_attribute(dl, "style", "display: block; color: rgb(17, 136, 51);");
        let revealed = cache.compute(&doc, &sheets, vp, &interaction);
        assert!(revealed.contains_key(&opt));
        assert_eq!(revealed[&opt].color, crate::CssColor::rgb(17, 136, 51));
        // Re-hiding drops descendant styles again.
        doc.set_attribute(dl, "style", "display: none;");
        let rehidden = cache.compute(&doc, &sheets, vp, &interaction);
        assert!(!rehidden.contains_key(&opt));
    }

    #[test]
    fn localized_hover_delta_supports_shadow_trees_host_slotted_and_part() {
        let mut doc = parse_html(
            "<body><div id='outer' class='outer'>\
             <div id='host' class='card'><span id='slotted'>S</span></div>\
             <p id='other'>Other</p></div></body>",
        );
        let outer = doc.get_element_by_id("outer").unwrap();
        let host = doc.get_element_by_id("host").unwrap();
        let slotted = doc.get_element_by_id("slotted").unwrap();
        let shadow = doc
            .attach_shadow(ferrum_html::ShadowRoot {
                host,
                closed: false,
                declarative: false,
                delegates_focus: false,
                manual: false,
                clonable: false,
                serializable: false,
            })
            .unwrap();
        let btn = doc.create_element(
            "button",
            Namespace::Html,
            vec![("id".into(), "sbtn".into()), ("part".into(), "action".into())],
        );
        let slot = doc.create_element("slot", Namespace::Html, vec![]);
        doc.append_child(shadow, btn);
        doc.append_child(shadow, slot);

        let doc_sheet = Rc::new(parse_stylesheet(
            "#host:hover::part(action) { background-color: rgb(10, 20, 30); }",
        ));
        let mut shadow_sheet = parse_stylesheet(
            r#"
            :host(:hover) { color: rgb(200, 10, 10); }
            :host(:hover) button { font-weight: 700; }
            :host-context(.outer:hover) { opacity: 0.5; }
            button:hover { color: rgb(10, 180, 90); }
            ::slotted(span:hover) { text-decoration: underline; }
            "#,
        );
        shadow_sheet.scope = Some(shadow);
        let sheets = [doc_sheet, Rc::new(shadow_sheet)];
        let vp = MediaViewport::default();
        let mut cache = StyleCache::default();
        let mut interaction = InteractionState::default();
        let mut styles = cache.compute(&doc, &sheets, vp, &interaction);

        let check_delta = |cache: &mut StyleCache,
                           styles: &mut HashMap<NodeId, ComputedStyle>,
                           interaction: &InteractionState,
                           changed: &[NodeId]| {
            let delta = cache
                .compute_hover_delta(&doc, &sheets, vp, interaction, changed, styles)
                .expect("shadow-tree hover must use localized delta");
            styles.extend(delta);
            let expected = compute_styles_from_root(
                &doc,
                doc.root(),
                sheets.iter().map(Rc::as_ref),
                vp,
                interaction,
            );
            assert_eq!(styles.len(), expected.len());
            for (id, st) in styles.iter() {
                let exp = &expected[id];
                assert_eq!(st.color, exp.color, "color mismatch on {id:?}");
                assert_eq!(st.background_color, exp.background_color, "bg mismatch on {id:?}");
                assert_eq!(st.font_weight, exp.font_weight, "weight mismatch on {id:?}");
                assert_eq!(st.opacity, exp.opacity, "opacity mismatch on {id:?}");
                assert_eq!(st.underline, exp.underline, "underline mismatch on {id:?}");
            }
        };

        // 1. Hover button inside shadow root (hover chain includes outer -> host -> btn).
        interaction.hovered.extend([outer, host, btn]);
        check_delta(&mut cache, &mut styles, &interaction, &[outer, host, btn]);
        assert_eq!(styles[&btn].color, crate::CssColor::rgb(10, 180, 90));
        assert_eq!(styles[&btn].background_color, crate::CssColor::rgb(10, 20, 30));
        assert_eq!(styles[&btn].font_weight, 700);
        assert_eq!(styles[&host].opacity, 0.5);

        // 2. Move hover to slotted light-DOM span inside slot (host still hovered -> :host(:hover) color stays on host).
        interaction.hovered.remove(&btn);
        interaction.hovered.extend([slot, slotted]);
        check_delta(&mut cache, &mut styles, &interaction, &[btn, slot, slotted]);
        assert!(styles[&slotted].underline);
        assert_eq!(styles[&host].color, crate::CssColor::rgb(200, 10, 10));
        assert_eq!(styles[&btn].font_weight, 700);

        // 3. Clear hover completely.
        let prev: Vec<NodeId> = interaction.hovered.iter().copied().collect();
        interaction.hovered.clear();
        check_delta(&mut cache, &mut styles, &interaction, &prev);
        assert!(!styles[&slotted].underline);
        assert_eq!(styles[&host].opacity, 1.0);
    }

    #[test]
    fn visible_svg_wrapper_hidden_by_interaction_retains_svg_styles_in_cache() {
        let doc = parse_html(
            "<body><div id='wrap'><svg><defs><path id='p' d='M0 0'/></defs></svg></div></body>",
        );
        let wrap = doc.get_element_by_id("wrap").unwrap();
        let p = doc.get_element_by_id("p").unwrap();
        let sheets = [Rc::new(parse_stylesheet(
            "#wrap:hover { display: none; } #p { fill: rgb(12, 34, 56); }",
        ))];
        let vp = MediaViewport::default();
        let mut cache = StyleCache::default();
        let mut interaction = InteractionState::default();

        // Initial cascade: `#wrap` is visible, so its SVG absence has NOT been scanned.
        let initial = cache.compute(&doc, &sheets, vp, &interaction);
        assert_eq!(initial[&wrap].display, Display::Block);
        assert_eq!(initial[&p].fill.rgba(initial[&p].color), Some([12, 34, 56, 255]));

        // Interaction-only hide (unchanged DOM): `#p` MUST remain styled just like a fresh cascade.
        interaction.hovered.insert(wrap);
        let cached = cache.compute(&doc, &sheets, vp, &interaction);
        let fresh = compute_styles_from_root(&doc, doc.root(), sheets.iter().map(Rc::as_ref), vp, &interaction);
        assert_eq!(cached[&wrap].display, Display::None);
        assert_eq!(cached.len(), fresh.len());
        assert_eq!(cached[&p].fill.rgba(cached[&p].color), Some([12, 34, 56, 255]));
    }

    #[test]
    fn update_sizes_invalidates_only_changed_container_descendants() {
        let mut html = String::from(
            "<body><div id='c1'><span id='k1' class='inner'>A</span></div>\
             <div id='c2'><span id='k2' class='inner'>B</span></div><section id='outside'>",
        );
        for i in 0..64 {
            html.push_str(&format!("<p id='p{i}'>Row {i}</p>"));
        }
        html.push_str("</section></body>");
        let doc = parse_html(&html);
        let c1 = doc.get_element_by_id("c1").unwrap();
        let c2 = doc.get_element_by_id("c2").unwrap();
        let k1 = doc.get_element_by_id("k1").unwrap();
        let k2 = doc.get_element_by_id("k2").unwrap();
        let outside = doc.get_element_by_id("outside").unwrap();
        let p0 = doc.get_element_by_id("p0").unwrap();
        let sheets = [Rc::new(parse_stylesheet(
            "#c1, #c2 { container-type: inline-size; }\
             .inner { color: rgb(10, 20, 30); }\
             @container (min-width: 300px) { .inner { color: rgb(220, 30, 40); } }",
        ))];
        let vp = MediaViewport::default();
        let interaction = InteractionState::default();
        let mut cache = StyleCache::default();

        let mut sizes = crate::container::Sizes::new();
        sizes.insert(c1, (200.0, 100.0));
        sizes.insert(c2, (200.0, 100.0));
        assert!(cache.update_sizes(sizes.clone()));
        let s0 = cache.compute(&doc, &sheets, vp, &interaction);
        assert_eq!(s0[&k1].color, crate::CssColor::rgb(10, 20, 30));
        assert_eq!(s0[&k2].color, crate::CssColor::rgb(10, 20, 30));
        assert!(!cache.nodes.entries.is_empty());

        // Resize ONLY `#c1` past 300px; `#c2` and `#outside` remain unchanged!
        sizes.insert(c1, (420.0, 100.0));
        assert!(cache.update_sizes(sizes.clone()));
        // Cache must NOT have been globally wiped.
        assert!(!cache.nodes.entries.is_empty());
        // Seed a sentinel color on cached `#c1` and `#c2` to verify `#c1` itself
        // recomputes (for `cid::before`/`cid::after`) while `#c2` is reused!
        let sentinel = crate::CssColor::rgb(77, 88, 99);
        cache.nodes.entries.get_mut(&c1).unwrap().style.as_mut().unwrap().color = sentinel;
        cache.nodes.entries.get_mut(&c2).unwrap().style.as_mut().unwrap().color = sentinel;
        let s1 = cache.compute(&doc, &sheets, vp, &interaction);
        assert_eq!(s1[&k1].color, crate::CssColor::rgb(220, 30, 40));
        assert_eq!(s1[&k2].color, crate::CssColor::rgb(10, 20, 30));
        assert_ne!(
            s1[&c1].color, sentinel,
            "resized container #c1 itself (for ::before/::after) must recompute"
        );
        assert_eq!(
            s1[&c2].color, sentinel,
            "unrelated sibling container #c2 must be reused directly from cache"
        );
        assert!(
            !cache.nodes.entries[&c2].invalid
                && !cache.nodes.entries[&k2].invalid
                && !cache.nodes.entries[&outside].invalid
                && !cache.nodes.entries[&p0].invalid,
            "unrelated container #c2 and #outside must stay cached without invalidation"
        );
        // Updating with identical sizes is a no-op.
        assert!(!cache.update_sizes(sizes));
    }

    #[test]
    fn relational_has_above_128_preserves_style_cache() {
        let mut css = String::new();
        for i in 0..160 {
            css.push_str(&format!(".box{i}:has(.flag{i}) {{ color: rgb(1, 2, 3); }}\n"));
        }
        let doc = parse_html(
            "<body><div id='a' class='box150'><span class='flag150'>X</span></div>\
             <div id='b' class='box10'><span>Y</span></div></body>",
        );
        let a = doc.get_element_by_id("a").unwrap();
        let b = doc.get_element_by_id("b").unwrap();
        let sheets = [Rc::new(parse_stylesheet(&css))];
        let vp = MediaViewport::default();
        let interaction = InteractionState::default();
        let mut cache = StyleCache::default();

        let s0 = cache.compute(&doc, &sheets, vp, &interaction);
        assert_eq!(s0[&a].color, crate::CssColor::rgb(1, 2, 3));
        assert!(
            !cache.nodes.entries.is_empty(),
            "StyleCache must stay active above 128 :has() selectors"
        );
        let s1 = cache.compute(&doc, &sheets, vp, &interaction);
        assert_eq!(s1[&a].color, crate::CssColor::rgb(1, 2, 3));
        assert!(!cache.nodes.entries[&b].invalid);
    }

    #[test]
    fn style_cache_shares_element_data_and_invalidates_on_cssom_style_mutation() {
        let mut doc = parse_html(
            "<body><div id='a' data-blob='payload'>A</div><div id='b'>B</div></body>",
        );
        let a = doc.get_element_by_id("a").unwrap();
        let b = doc.get_element_by_id("b").unwrap();
        let sheets = [Rc::new(parse_stylesheet("div { color: rgb(10, 20, 30); }"))];
        let vp = MediaViewport::default();
        let interaction = InteractionState::default();
        let mut cache = StyleCache::default();

        let s0 = cache.compute(&doc, &sheets, vp, &interaction);
        assert_eq!(s0[&a].color, crate::CssColor::rgb(10, 20, 30));
        assert!(
            cache.nodes.entries[&a]
                .element
                .ptr_eq(doc.as_element(a).unwrap()),
            "StyleCache entry must share ElementData Arc without duplicating attributes"
        );

        // Mutating cssom_style (even with identical raw `style` attr) must invalidate `#a`
        // while keeping `#b` cached.
        doc.set_cssom_style(
            a,
            "color: rgb(200, 10, 20);",
            Some(vec![(String::from("color"), String::from("rgb(200, 10, 20)"), false)]),
        );
        let s1 = cache.compute(&doc, &sheets, vp, &interaction);
        assert_eq!(s1[&a].color, crate::CssColor::rgb(200, 10, 20));
        assert!(cache.nodes.entries[&a].own_changed);
        assert!(!cache.nodes.entries[&b].invalid);
        assert!(
            cache.nodes.entries[&a]
                .element
                .ptr_eq(doc.as_element(a).unwrap()),
            "StyleCache entry must refresh to the latest ElementData Arc after mutation"
        );
    }

    #[test]
    fn style_cache_does_not_invalidate_unrelated_siblings_and_honors_plus_tilde_removal() {
        let mut doc = parse_html(
            "<body>\
             <div id='c0' class='card'>0</div>\
             <div id='c1' class='card'>1</div>\
             <div id='c2' class='card'>2</div>\
             <div id='c3' class='card'>3</div>\
             </body>",
        );
        let c0 = doc.get_element_by_id("c0").unwrap();
        let c1 = doc.get_element_by_id("c1").unwrap();
        let c2 = doc.get_element_by_id("c2").unwrap();
        let c3 = doc.get_element_by_id("c3").unwrap();
        let sheets = [Rc::new(parse_stylesheet(
            ".card { color: rgb(10, 10, 10); } \
             .active { color: rgb(20, 20, 20); } \
             .plus-src + .card { color: rgb(200, 10, 10); } \
             .tilde-src ~ .card { color: rgb(10, 180, 10); }",
        ))];
        let vp = MediaViewport::default();
        let interaction = InteractionState::default();
        let mut cache = StyleCache::default();

        let _ = cache.compute(&doc, &sheets, vp, &interaction);

        // 1. Mutating an unrelated class on `#c0` must NOT invalidate `#c1`, `#c2`, `#c3`.
        let sentinel = crate::CssColor::rgb(77, 88, 99);
        cache.nodes.entries.get_mut(&c1).unwrap().style.as_mut().unwrap().color = sentinel;
        cache.nodes.entries.get_mut(&c2).unwrap().style.as_mut().unwrap().color = sentinel;
        cache.nodes.entries.get_mut(&c3).unwrap().style.as_mut().unwrap().color = sentinel;
        doc.set_attribute(c0, "class", "card active");
        let s1 = cache.compute(&doc, &sheets, vp, &interaction);
        assert_eq!(s1[&c0].color, crate::CssColor::rgb(20, 20, 20));
        assert_eq!(s1[&c1].color, sentinel, "unrelated sibling #c1 must stay cached");
        assert_eq!(s1[&c2].color, sentinel, "unrelated sibling #c2 must stay cached");
        assert_eq!(s1[&c3].color, sentinel, "unrelated sibling #c3 must stay cached");

        // 2. Adding `.plus-src` on `#c0` invalidates ONLY `#c1`, leaving `#c2` & `#c3` cached.
        doc.set_attribute(c0, "class", "card plus-src");
        let s2 = cache.compute(&doc, &sheets, vp, &interaction);
        assert_eq!(s2[&c1].color, crate::CssColor::rgb(200, 10, 10));
        assert_eq!(s2[&c2].color, sentinel, "+ combinator must not invalidate #c2");
        assert_eq!(s2[&c3].color, sentinel, "+ combinator must not invalidate #c3");

        // 3. Removing `.plus-src` from `#c0` MUST invalidate `#c1` back to base color!
        doc.set_attribute(c0, "class", "card");
        let s3 = cache.compute(&doc, &sheets, vp, &interaction);
        assert_eq!(s3[&c1].color, crate::CssColor::rgb(10, 10, 10));
        assert_eq!(s3[&c2].color, sentinel);

        // 4. Adding and then removing `.tilde-src` on `#c0` invalidates all later siblings.
        doc.set_attribute(c0, "class", "card tilde-src");
        let s4 = cache.compute(&doc, &sheets, vp, &interaction);
        assert_eq!(s4[&c1].color, crate::CssColor::rgb(10, 180, 10));
        assert_eq!(s4[&c2].color, crate::CssColor::rgb(10, 180, 10));
        assert_eq!(s4[&c3].color, crate::CssColor::rgb(10, 180, 10));

        doc.set_attribute(c0, "class", "card");
        let s5 = cache.compute(&doc, &sheets, vp, &interaction);
        assert_eq!(s5[&c1].color, crate::CssColor::rgb(10, 10, 10));
        assert_eq!(s5[&c2].color, crate::CssColor::rgb(10, 10, 10));
        assert_eq!(s5[&c3].color, crate::CssColor::rgb(10, 10, 10));
    }

    /// Feed-style dose benchmark: a list of `base` cards, then `DOSES` doses of
    /// `DOSE` cards appended to the list, one cascade per dose. Mirrors the
    /// `feed.html` scenario (`:nth-child(even)`, `:hover`, plus a sibling rule).
    /// Every dose is verified against a cold full cascade so reuse stays exact.
    #[test]
    #[ignore = "manual performance comparison, run in release mode"]
    fn bench_dose_append_cards() {
        const DOSE: usize = 20;
        const DOSES: usize = 24;
        const CSS: &str = r#"
            .card { display: flex; gap: 12px; }
            .card .thumb { width: 96px; height: 64px; background: rgb(142, 197, 255); flex: none; }
            .card:nth-child(even) .thumb { background: rgb(221, 238, 238); }
            .card + .card { border-top: 1px solid rgb(238, 238, 238); }
            .card h3 { margin: 0 0 6px; font-size: 16px; }
            .card p { margin: 0; color: rgb(102, 102, 102); }
            .card .meta { margin-top: 6px; font-size: 12px; color: rgb(153, 153, 153); }
            .card:hover h3 { color: rgb(0, 102, 204); }
        "#;
        fn push_card(html: &mut String, k: usize) {
            html.push_str(&format!(
                "<article class=card><div class=thumb></div><div class=body>\
                 <h3>Item {k} title</h3><p>Description number {k} with some ordinary words.</p>\
                 <div class=meta>author{k} \u{b7} {} views</div></div></article>",
                k * 37
            ));
        }
        fn append_card(doc: &mut Document, list: NodeId, k: usize) {
            let card = doc.create_element("article", Namespace::Html, vec![]);
            doc.set_attribute(card, "class", "card");
            let thumb = doc.create_element("div", Namespace::Html, vec![]);
            doc.set_attribute(thumb, "class", "thumb");
            doc.append_child(card, thumb);
            let body = doc.create_element("div", Namespace::Html, vec![]);
            doc.set_attribute(body, "class", "body");
            let h3 = doc.create_element("h3", Namespace::Html, vec![]);
            doc.set_text_content(h3, &format!("Item {k} title"));
            doc.append_child(body, h3);
            let p = doc.create_element("p", Namespace::Html, vec![]);
            doc.set_text_content(
                p,
                &format!("Description number {k} with some ordinary words."),
            );
            doc.append_child(body, p);
            let meta = doc.create_element("div", Namespace::Html, vec![]);
            doc.set_attribute(meta, "class", "meta");
            doc.set_text_content(meta, &format!("author{k} \u{b7} {} views", k * 37));
            doc.append_child(body, meta);
            doc.append_child(card, body);
            doc.append_child(list, card);
        }
        let vp = MediaViewport::default();
        let sheet = Rc::new(parse_stylesheet(CSS));
        let sheets = [Rc::clone(&sheet)];
        let state = InteractionState::default();
        for &base in &[200usize, 1000, 3000] {
            let mut html = String::from("<!doctype html><body><main id=feed><div id=list>");
            for k in 0..base {
                push_card(&mut html, k);
            }
            html.push_str("</div></main></body>");
            let mut doc = parse_html(&html);
            let list = doc.get_element_by_id("list").unwrap();
            let mut cache = StyleCache::default();
            // Cold pass fills the cache; after that each dose appends DOSE cards.
            let cold = std::time::Instant::now();
            let styles = cache.compute(&doc, &sheets, vp, &state);
            let cold_ms = cold.elapsed().as_micros() as usize;
            let expected_cold = compute_styles_from_root(
                &doc,
                doc.root(),
                sheets.iter().map(Rc::as_ref),
                vp,
                &state,
            );
            assert_eq!(styles.len(), expected_cold.len());
            let mut next = base;
            let mut timings = Vec::new();
            let mut invalids = Vec::new();
            for _ in 0..DOSES {
                for k in next..next + DOSE {
                    append_card(&mut doc, list, k);
                }
                next += DOSE;
                let start = std::time::Instant::now();
                let styles = cache.compute(&doc, &sheets, vp, &state);
                timings.push(start.elapsed().as_micros() as usize);
                invalids.push(cache.nodes.invalid_count);
                // Reuse must match a sequential full recomputation exactly.
                let expected = compute_styles_from_root(
                    &doc,
                    doc.root(),
                    sheets.iter().map(Rc::as_ref),
                    vp,
                    &state,
                );
                assert_eq!(styles.len(), expected.len(), "base={base}");
                for (id, st) in &styles {
                    assert_eq!(st, &expected[&id], "dose mismatch on {id:?} at base={base}");
                }
            }
            timings.sort_unstable();
            let total: usize = timings.iter().sum();
            eprintln!(
                "dose-append base={base} nodes={} cold={}us doses={} total={}us \
                 med={}us p90={}us max={}us invalid[min={} max={}]",
                styles.len(),
                cold_ms,
                DOSES,
                total,
                timings[DOSES / 2],
                timings[DOSES * 9 / 10],
                timings[DOSES - 1],
                invalids.iter().min().unwrap(),
                invalids.iter().max().unwrap(),
            );
        }
    }

    fn feed_card_html(k: usize) -> String {
        format!(
            "<article class=card id=c{k}><div class=thumb></div><div class=body>\
             <h3>Item {k} title</h3><p>Description number {k}.</p>\
             <div class=meta>author{k}</div></div></article>"
        )
    }

    fn append_card(doc: &mut Document, list: NodeId, k: usize) {
        let card = doc.create_element("article", Namespace::Html, vec![]);
        doc.set_attribute(card, "class", "card");
        let thumb = doc.create_element("div", Namespace::Html, vec![]);
        doc.append_child(card, thumb);
        let body = doc.create_element("div", Namespace::Html, vec![]);
        doc.append_child(card, body);
        let h3 = doc.create_element("h3", Namespace::Html, vec![]);
        doc.set_text_content(h3, &format!("Item {k} title"));
        doc.append_child(body, h3);
        let p = doc.create_element("p", Namespace::Html, vec![]);
        doc.set_text_content(p, &format!("Description number {k}."));
        doc.append_child(body, p);
        let meta = doc.create_element("div", Namespace::Html, vec![]);
        doc.append_child(body, meta);
        doc.append_child(list, card);
    }

    /// Full-map equality between the cached cascade and a cold full recompute.
    fn check_exact(
        cache: &mut StyleCache,
        doc: &Document,
        sheets: &[Rc<Stylesheet>],
        interaction: &InteractionState,
        vp: MediaViewport,
    ) {
        let cached = cache.compute(doc, sheets, vp, interaction);
        let expected = compute_styles_from_root(
            doc,
            doc.root(),
            sheets.iter().map(Rc::as_ref),
            vp,
            interaction,
        );
        assert_eq!(cached.len(), expected.len(), "style count diverged");
        for (id, style) in &cached {
            assert_eq!(style, &expected[id], "stale style for {id:?}");
        }
    }

    fn seed_sentinel(cache: &mut StyleCache, nodes: &[NodeId], color: crate::CssColor) {
        for &id in nodes {
            let entry = cache.nodes.entries.get_mut(&id).unwrap();
            let style = entry.style.as_mut().unwrap();
            assert_ne!(style.color, color, "sentinel must differ from real color");
            style.color = color;
        }
    }

    /// Every shift from the task matrix — append at the end, insert into the
    /// middle, removal, move, truncate, clear — must match a cold full cascade
    /// under `.card:nth-child(2n)`, `.card + .card`, `.card:has(.flag)`,
    /// `.list:empty::after`, and `:last-child`.
    #[test]
    fn dose_shifts_match_full_recompute_across_positional_selectors() {
        let sheet = Rc::new(parse_stylesheet(
            r#"
            .card { display: flex; color: rgb(10, 10, 10); }
            .card:nth-child(2n) .thumb { background: rgb(221, 238, 238); }
            .card + .card { border-top: 1px solid rgb(1, 2, 3); }
            .card:has(.flag) { color: rgb(200, 10, 10); }
            .list:empty::after { content: "empty"; }
            .card:last-child { color: rgb(90, 5, 5); }
            "#,
        ));
        let sheets = [Rc::clone(&sheet)];
        let mut html = String::from("<!doctype html><body><main><div id=list class=list>");
        for k in 0..4 {
            html.push_str(&feed_card_html(k));
        }
        html.push_str("</div></main></body>");
        let mut doc = parse_html(&html);
        let list = doc.get_element_by_id("list").unwrap();
        let mut cache = StyleCache::default();
        let mut state = InteractionState::default();
        let vp = MediaViewport::default();
        macro_rules! verify {
            () => {
                check_exact(&mut cache, &doc, &sheets, &state, vp)
            };
        }
        verify!();
        // Append at the end.
        append_card(&mut doc, list, 100);
        verify!();
        // Insert a :has() card into the middle.
        let cards = doc.element_children(list);
        append_card(&mut doc, list, 101);
        let tail = doc.element_children(list).pop().unwrap();
        doc.detach(tail);
        doc.insert_before(list, tail, Some(cards[2]));
        let flag = doc.create_element("span", Namespace::Html, vec![]);
        doc.set_attribute(flag, "class", "flag");
        doc.append_child(tail, flag);
        verify!();
        // Remove from the middle.
        let cards = doc.element_children(list);
        doc.detach(cards[1]);
        verify!();
        // Move within the list.
        let cards = doc.element_children(list);
        doc.insert_before(list, cards[cards.len() - 1], Some(cards[0]));
        verify!();
        // Truncate the last card.
        let last = doc.element_children(list).pop().unwrap();
        doc.detach(last);
        verify!();
        // Empty the list entirely (:empty), then refill it.
        doc.clear_children(list);
        verify!();
        for k in 200..203 {
            append_card(&mut doc, list, k);
        }
        verify!();
        // Surviving neighbourhood edits next to a hover state change.
        state.hovered.insert(list);
        append_card(&mut doc, list, 203);
        verify!();
    }

    /// An append dose cannot change any survivor's index, preceding set, or
    /// neighbours, so `+` and `:nth-child` rules must not restyle old cards:
    /// sentinel-styled survivors are served straight from the cache.
    #[test]
    fn append_only_dose_reuses_survivors_with_sibling_and_nth_rules() {
        let sheet = Rc::new(parse_stylesheet(
            r#"
            .card { display: flex; color: rgb(10, 10, 10); }
            .card + .card { color: rgb(20, 10, 10); }
            .card:nth-child(2n) .thumb { background: rgb(221, 238, 238); }
            .card:hover h3 { color: rgb(0, 102, 204); }
            "#,
        ));
        let sheets = [Rc::clone(&sheet)];
        let mut html = String::from("<!doctype html><body><main><div id=list class=list>");
        for k in 0..4 {
            html.push_str(&feed_card_html(k));
        }
        html.push_str("</div></main></body>");
        let mut doc = parse_html(&html);
        let list = doc.get_element_by_id("list").unwrap();
        let mut cache = StyleCache::default();
        let mut state = InteractionState::default();
        let vp = MediaViewport::default();
        check_exact(&mut cache, &doc, &sheets, &state, vp);
        let cards = doc.element_children(list);
        let sentinel = crate::CssColor::rgb(77, 88, 99);
        seed_sentinel(&mut cache, &cards, sentinel);
        append_card(&mut doc, list, 10);
        append_card(&mut doc, list, 11);
        let styles = cache.compute(&doc, &sheets, vp, &state);
        for &c in &cards {
            assert_eq!(
                styles[&c].color, sentinel,
                "survivor {c:?} must stay cached across an append dose"
            );
        }
        // Restore real colors, then verify the full map against a cold cascade.
        let expected = compute_styles_from_root(
            &doc,
            doc.root(),
            sheets.iter().map(Rc::as_ref),
            vp,
            &state,
        );
        for &c in &cards {
            cache.nodes.entries.get_mut(&c).unwrap().style = Some(expected[&c].clone());
        }
        check_exact(&mut cache, &doc, &sheets, &state, vp);
        // A hover flag change still restyles exactly the hovered card.
        state.hovered.insert(cards[1]);
        check_exact(&mut cache, &doc, &sheets, &state, vp);
        assert!(!cache.nodes.entries[&cards[0]].invalid);
        assert!(!cache.nodes.entries[&cards[3]].invalid);
    }

    /// With only `:last-child` observing the sibling total, a truncate
    /// restyles exactly the new last sibling; earlier survivors stay cached.
    #[test]
    fn truncating_last_child_restyles_only_the_new_last_sibling() {
        let sheet = Rc::new(parse_stylesheet(
            r#"
            .card { color: rgb(10, 10, 10); }
            .card:last-child { color: rgb(90, 5, 5); }
            "#,
        ));
        let sheets = [Rc::clone(&sheet)];
        let mut html = String::from("<!doctype html><body><main><div id=list class=list>");
        for k in 0..4 {
            html.push_str(&feed_card_html(k));
        }
        html.push_str("</div></main></body>");
        let mut doc = parse_html(&html);
        let list = doc.get_element_by_id("list").unwrap();
        let mut cache = StyleCache::default();
        let state = InteractionState::default();
        let vp = MediaViewport::default();
        check_exact(&mut cache, &doc, &sheets, &state, vp);
        let cards = doc.element_children(list);
        let sentinel = crate::CssColor::rgb(77, 88, 99);
        seed_sentinel(&mut cache, &cards[..2], sentinel);
        doc.detach(cards[3]);
        let styles = cache.compute(&doc, &sheets, vp, &state);
        assert_eq!(styles[&cards[0]].color, sentinel);
        assert_eq!(styles[&cards[1]].color, sentinel);
        assert_eq!(
            styles[&cards[2]].color,
            crate::CssColor::rgb(90, 5, 5),
            "new last sibling must recompute to the :last-child color"
        );
        let expected = compute_styles_from_root(
            &doc,
            doc.root(),
            sheets.iter().map(Rc::as_ref),
            vp,
            &state,
        );
        for &c in &cards[..2] {
            cache.nodes.entries.get_mut(&c).unwrap().style = Some(expected[&c].clone());
        }
        check_exact(&mut cache, &doc, &sheets, &state, vp);
    }

    /// Removing the last sibling shifts the end-relative index of every
    /// survivor, so `:nth-last-child` must restyle the whole prefix.
    #[test]
    fn nth_last_truncate_restyles_all_surviving_siblings() {
        let sheet = Rc::new(parse_stylesheet("i:nth-last-child(2) { color: rgb(200, 5, 5); }"));
        let sheets = [Rc::clone(&sheet)];
        let mut doc = parse_html("<ul id=list><i id=a></i><i id=b></i><i id=c></i></ul>");
        let mut cache = StyleCache::default();
        let state = InteractionState::default();
        let vp = MediaViewport::default();
        check_exact(&mut cache, &doc, &sheets, &state, vp);
        let c = doc.get_element_by_id("c").unwrap();
        doc.detach(c);
        check_exact(&mut cache, &doc, &sheets, &state, vp);
        let a = doc.get_element_by_id("a").unwrap();
        assert_eq!(
            cache.nodes.get(a).unwrap().color,
            crate::CssColor::rgb(200, 5, 5),
            "first sibling must pick up :nth-last-child(2) after truncation"
        );
    }

    /// With mixed element types, the sibling honoured by `:last-of-type` is
    /// not necessarily the final child, on append or on truncate.
    #[test]
    fn last_of_type_shifts_among_same_type_siblings_on_append_and_truncate() {
        let sheet = Rc::new(parse_stylesheet("i:last-of-type { color: rgb(200, 5, 5); }"));
        let sheets = [Rc::clone(&sheet)];
        let state = InteractionState::default();
        let vp = MediaViewport::default();
        // Append after a later non-<i> sibling.
        let mut doc = parse_html("<ul id=list><i id=a></i><span id=s></span></ul>");
        let list = doc.get_element_by_id("list").unwrap();
        let mut cache = StyleCache::default();
        check_exact(&mut cache, &doc, &sheets, &state, vp);
        let b = doc.create_element("i", Namespace::Html, vec![]);
        doc.append_child(list, b);
        check_exact(&mut cache, &doc, &sheets, &state, vp);
        // Truncate a later <i>: the earlier <i> gains the honour.
        let mut doc = parse_html("<ul id=list><i id=x></i><span></span><i id=y></i></ul>");
        let mut cache = StyleCache::default();
        check_exact(&mut cache, &doc, &sheets, &state, vp);
        let y = doc.get_element_by_id("y").unwrap();
        doc.detach(y);
        check_exact(&mut cache, &doc, &sheets, &state, vp);
        let x = doc.get_element_by_id("x").unwrap();
        assert_eq!(
            cache.nodes.get(x).unwrap().color,
            crate::CssColor::rgb(200, 5, 5),
            "previous same-type sibling must become :last-of-type"
        );
    }

    /// `sibling-index()` in declarations (direct, via custom property, and
    /// inline) depends on the live index with no positional selector present.
    #[test]
    fn sibling_index_declarations_track_the_live_sibling_index() {
        let state = InteractionState::default();
        let vp = MediaViewport::default();
        let build = |extra: &str, inline: bool| {
            let sheet_src = if inline {
                String::from("i { color: rgb(10, 5, 5); }")
            } else {
                format!("i {{ color: rgb(10, 5, 5); {extra} }}")
            };
            let mut html = String::from("<ul id=list><i id=a></i><i id=b></i></ul>");
            if inline {
                html = String::from(
                    "<ul id=list>\
                     <i id=a style=\"grid-row-start: sibling-index(); --row: sibling-index();\">\
                     </i><i id=b style=\"grid-row-start: sibling-index(); --row: sibling-index();\">\
                     </i></ul>",
                );
            }
            let mut doc = parse_html(&html);
            let list = doc.get_element_by_id("list").unwrap();
            let mut cache = StyleCache::default();
            let sheets = [Rc::new(parse_stylesheet(&sheet_src))];
            check_exact(&mut cache, &doc, &sheets, &state, vp);
            let mid = doc.create_element("i", Namespace::Html, vec![]);
            let a = doc.get_element_by_id("a").unwrap();
            doc.insert_before(list, mid, Some(a));
            check_exact(&mut cache, &doc, &sheets, &state, vp);
        };
        build("grid-row-start: sibling-index();", false);
        build("--row: sibling-index(); grid-row-start: var(--row);", false);
        build(String::new().as_str(), true);
    }

    /// A `:has()` anchor can constrain its own sibling position through a
    /// nested `:is()`; appending a sibling must retire the stale match.
    #[test]
    fn has_anchor_with_inner_positional_pseudo_revalidates_on_append() {
        let sheet = Rc::new(parse_stylesheet(
            ".card:has(> :is(.card:last-child > .child)) { color: rgb(200, 5, 5); }",
        ));
        let sheets = [Rc::clone(&sheet)];
        let mut doc = parse_html(
            "<div id=list>\
             <div class=card id=c1><span class=child></span></div>\
             <div class=card id=c2><span class=child></span></div></div>",
        );
        let list = doc.get_element_by_id("list").unwrap();
        let mut cache = StyleCache::default();
        let state = InteractionState::default();
        let vp = MediaViewport::default();
        check_exact(&mut cache, &doc, &sheets, &state, vp);
        let card = doc.create_element("div", Namespace::Html, vec![]);
        doc.set_attribute(card, "class", "card");
        let child = doc.create_element("span", Namespace::Html, vec![]);
        doc.set_attribute(child, "class", "child");
        doc.append_child(card, child);
        doc.append_child(list, card);
        check_exact(&mut cache, &doc, &sheets, &state, vp);
        let c2 = doc.get_element_by_id("c2").unwrap();
        assert_ne!(
            cache.nodes.get(c2).unwrap().color,
            crate::CssColor::rgb(200, 5, 5),
            "previous last card must lose the :has() match after the append"
        );
    }

    /// A sibling combinator nested inside `:has()` can constrain the anchor
    /// through its own previous siblings; inserting a marker before a cached
    /// anchor must refresh its match even though the leading combinator of the
    /// relative selector is `>`.
    #[test]
    fn has_argument_with_nested_sibling_combinator_revalidates_on_insert() {
        let sheet = Rc::new(parse_stylesheet(
            ".card:has(> :is(.marker + .card > .child)) { color: rgb(200, 5, 5); }",
        ));
        let sheets = [Rc::clone(&sheet)];
        let mut doc = parse_html(
            "<div id=list>\
             <div class=card id=c1><span class=child></span></div>\
             <div class=card id=c2><span class=child></span></div></div>",
        );
        let list = doc.get_element_by_id("list").unwrap();
        let mut cache = StyleCache::default();
        let state = InteractionState::default();
        let vp = MediaViewport::default();
        check_exact(&mut cache, &doc, &sheets, &state, vp);
        let marker = doc.create_element("div", Namespace::Html, vec![]);
        doc.set_attribute(marker, "class", "marker");
        let c2 = doc.get_element_by_id("c2").unwrap();
        doc.insert_before(list, marker, Some(c2));
        check_exact(&mut cache, &doc, &sheets, &state, vp);
        assert_eq!(
            cache.nodes.get(c2).unwrap().color,
            crate::CssColor::rgb(200, 5, 5),
            "card behind the inserted marker must gain the :has() match"
        );
    }

    /// Same dose loop, but every dose also appends a stylesheet, so the
    /// rule index rebuilds and the whole cascade recomputes each pass. The
    /// per-dose delta shows the cost of the cold entry repopulation that
    /// `StyleCache` avoids by keeping invalidated entries.
    #[test]
    #[ignore = "manual performance comparison, run in release mode"]
    fn bench_dose_append_with_sheet_churn() {
        const DOSE: usize = 20;
        const DOSES: usize = 16;
        const BASE_CSS: &str = r#"
            .card { display: flex; gap: 12px; }
            .card .meta { font-size: 12px; }
            .card h3 { font-size: 16px; }
        "#;
        fn push_card(html: &mut String, k: usize) {
            html.push_str(&format!(
                "<article class=card><div class=body><h3>Item {k}</h3>\
                 <div class=meta>author{k}</div></div></article>"
            ));
        }
        fn append_card(doc: &mut Document, list: NodeId, _k: usize) {
            let card = doc.create_element("article", Namespace::Html, vec![]);
            doc.set_attribute(card, "class", "card");
            let body = doc.create_element("div", Namespace::Html, vec![]);
            doc.append_child(card, body);
            let h3 = doc.create_element("h3", Namespace::Html, vec![]);
            doc.append_child(body, h3);
            let meta = doc.create_element("div", Namespace::Html, vec![]);
            doc.append_child(body, meta);
            doc.append_child(list, card);
        }
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        for &base in &[200usize, 1000] {
            let mut html = String::from("<!doctype html><body><main><div id=list>");
            for k in 0..base {
                push_card(&mut html, k);
            }
            html.push_str("</div></main></body>");
            let mut doc = parse_html(&html);
            let list = doc.get_element_by_id("list").unwrap();
            let mut cache = StyleCache::default();
            let mut sheets: Vec<Rc<Stylesheet>> = vec![Rc::new(parse_stylesheet(BASE_CSS))];
            cache.compute(&doc, &sheets, vp, &state);
            let mut next = base;
            let mut timings = Vec::new();
            for dose in 0..DOSES {
                for k in next..next + DOSE {
                    append_card(&mut doc, list, k);
                }
                next += DOSE;
                sheets.push(Rc::new(parse_stylesheet(&format!(
                    ".dose{dose} .meta {{ color: rgb({dose}, 8, 8); }}"
                ))));
                let start = std::time::Instant::now();
                let styles = cache.compute(&doc, &sheets, vp, &state);
                timings.push(start.elapsed().as_micros() as usize);
                let expected = compute_styles_from_root(
                    &doc,
                    doc.root(),
                    sheets.iter().map(Rc::as_ref),
                    vp,
                    &state,
                );
                assert_eq!(styles.len(), expected.len());
                for (id, st) in &styles {
                    assert_eq!(st, &expected[id], "churn mismatch on {id:?}");
                }
            }
            timings.sort_unstable();
            eprintln!(
                "sheet-churn base={base} doses={DOSES} med={}us p90={}us max={}us",
                timings[DOSES / 2],
                timings[DOSES * 9 / 10],
                timings[DOSES - 1],
            );
        }
    }

    /// A changed stylesheet set invalidates every cached result but keeps the
    /// per-element bookkeeping: the next pass skips the cold repopulation,
    /// the results match a cold cascade, and a following no-op pass reuses.
    #[test]
    fn sheet_change_invalidates_results_but_keeps_entries() {
        let s1 = Rc::new(parse_stylesheet(
            ".card { color: rgb(10, 10, 10); } .meta { font-size: 12px; }",
        ));
        let sheets = [Rc::clone(&s1)];
        let mut html = String::from("<!doctype html><body><main><div id=list class=list>");
        for k in 0..4 {
            html.push_str(&feed_card_html(k));
        }
        html.push_str("</div></main></body>");
        let doc = parse_html(&html);
        let mut cache = StyleCache::default();
        let state = InteractionState::default();
        let vp = MediaViewport::default();
        check_exact(&mut cache, &doc, &sheets, &state, vp);
        assert!(cache.nodes.entries.len() > 5);
        let cards = doc.element_children(doc.get_element_by_id("list").unwrap());
        // `svg_descendants` is not rewritten by `prepare`: a surviving marker
        // proves the entry was kept instead of repopulated.
        cache.nodes.entries.get_mut(&cards[1]).unwrap().svg_descendants = Some(true);
        // A stale sentinel in the cached style must not survive the change.
        cache.nodes.entries.get_mut(&cards[0]).unwrap().style.as_mut().unwrap().color =
            crate::CssColor::rgb(77, 88, 99);

        let s2 = Rc::new(parse_stylesheet(
            ".card { color: rgb(40, 8, 8); } .meta { letter-spacing: 2px; }",
        ));
        let sheets = [Rc::clone(&s2)];
        check_exact(&mut cache, &doc, &sheets, &state, vp);
        assert_eq!(
            cache.nodes.entries[&cards[1]].svg_descendants,
            Some(true),
            "sheet change must keep the entry instead of repopulating"
        );
        let expected = compute_styles_from_root(
            &doc,
            doc.root(),
            sheets.iter().map(Rc::as_ref),
            vp,
            &state,
        );
        assert_eq!(
            cache.nodes.entries[&cards[0]].style.as_ref().unwrap().color,
            expected[&cards[0]].color,
            "sheet change must drop the stale cached color"
        );
        // A no-op pass on the new sheet set reuses the fresh results.
        check_exact(&mut cache, &doc, &sheets, &state, vp);
        assert!(!cache.nodes.entries[&cards[2]].invalid);
    }

    /// Cached entries are keyed by arena-local `NodeId`s: a second document
    /// must never serve styles computed for the first, even under an
    /// identical stylesheet set.
    #[test]
    fn style_cache_never_reuses_entries_across_documents() {
        let sheet = Rc::new(parse_stylesheet(".card { color: rgb(10, 10, 10); }"));
        let sheets = [Rc::clone(&sheet)];
        let mut cache = StyleCache::default();
        let state = InteractionState::default();
        let vp = MediaViewport::default();
        let doc1 = parse_html("<body><div class=card id=c>one</div></body>");
        let first = cache.compute(&doc1, &sheets, vp, &state);
        let c1 = doc1.get_element_by_id("c").unwrap();
        assert_eq!(first[&c1].color, crate::CssColor::rgb(10, 10, 10));

        let doc2 = parse_html("<body><div class=card id=c>two</div></body>");
        let second = cache.compute(&doc2, &sheets, vp, &state);
        let c2 = doc2.get_element_by_id("c").unwrap();
        assert_eq!(second[&c2].color, first[&c1].color);
        let expected =
            compute_styles_from_root(&doc2, doc2.root(), sheets.iter().map(Rc::as_ref), vp, &state);
        assert_eq!(second.len(), expected.len());
        for (id, st) in &second {
            assert_eq!(st, &expected[id], "cross-document staleness on {id:?}");
        }
        let s2 = Rc::new(parse_stylesheet(".card { color: rgb(90, 3, 3); }"));
        let sheets2 = [Rc::clone(&s2)];
        let third = cache.compute(&doc2, &sheets2, vp, &state);
        let expected = compute_styles_from_root(
            &doc2,
            doc2.root(),
            sheets2.iter().map(Rc::as_ref),
            vp,
            &state,
        );
        assert_eq!(third[&c2].color, expected[&c2].color);
        assert_eq!(third[&c2].color, crate::CssColor::rgb(90, 3, 3));
    }

    /// A stylesheet change can introduce sibling selectors: retained entries
    /// must be reclassified against the rebuilt index, or later mutations of
    /// the left-hand sibling stop invalidating the right-hand one.
    #[test]
    fn sheet_change_reclassifies_sibling_masks() {
        let mut doc = parse_html(
            "<body><div id=a class=triggerlongclassname></div><div id=b></div></body>",
        );
        let mut cache = StyleCache::default();
        let state = InteractionState::default();
        let vp = MediaViewport::default();
        let empty: [Rc<Stylesheet>; 0] = [];
        check_exact(&mut cache, &doc, &empty, &state, vp);
        let s1 = Rc::new(parse_stylesheet(
            ".triggerlongclassname + #b { color: rgb(200, 1, 1); }",
        ));
        let sheets = [Rc::clone(&s1)];
        check_exact(&mut cache, &doc, &sheets, &state, vp);
        let a = doc.get_element_by_id("a").unwrap();
        doc.remove_attribute(a, "class");
        check_exact(&mut cache, &doc, &sheets, &state, vp);
        let b = doc.get_element_by_id("b").unwrap();
        assert_ne!(
            cache.nodes.get(b).unwrap().color,
            crate::CssColor::rgb(200, 1, 1),
            "#b must lose the sibling match after the trigger class is removed"
        );
    }

    /// Keeping cached styles through a stylesheet change preserves the
    /// `display: none` pruning: a huge hidden subtree must stay
    /// unmaterialized instead of pushing `prepare` past its element budget.
    #[test]
    fn sheet_change_keeps_hidden_subtree_pruning() {
        let mut html = String::from("<!doctype html><body><datalist id=dl>");
        for i in 0..70000 {
            html.push_str(&format!("<option>o{i}</option>"));
        }
        html.push_str("</datalist><div id=vis class=card>visible</div></body>");
        let doc = parse_html(&html);
        let vis = doc.get_element_by_id("vis").unwrap();
        let mut cache = StyleCache::default();
        let state = InteractionState::default();
        let vp = MediaViewport::default();
        let s1 = Rc::new(parse_stylesheet(".card { color: rgb(10, 10, 10); }"));
        let sheets = [Rc::clone(&s1)];
        cache.compute(&doc, &sheets, vp, &state);
        cache.nodes.entries.get_mut(&vis).unwrap().svg_descendants = Some(true);

        let s2 = Rc::new(parse_stylesheet(".card { color: rgb(40, 8, 8); }"));
        let sheets = [Rc::clone(&s2)];
        let styles = cache.compute(&doc, &sheets, vp, &state);
        // Cold reference via a fresh cache: same engine path, hidden subtree
        // skipped instead of eagerly styling 70,000 options.
        let mut fresh = StyleCache::default();
        let expected = fresh.compute(&doc, &sheets, vp, &state);
        assert_eq!(styles.len(), expected.len());
        for (id, st) in &styles {
            assert_eq!(st, &expected[id], "hidden-prune staleness on {id:?}");
        }
        assert!(
            cache.nodes.entries.len() < 100,
            "hidden subtree must stay pruned, got {} entries",
            cache.nodes.entries.len()
        );
        assert_eq!(
            cache.nodes.entries[&vis].svg_descendants,
            Some(true),
            "visible entry must survive the stylesheet change"
        );
        assert_eq!(
            styles[&vis].color,
            crate::CssColor::rgb(40, 8, 8),
            "visible card must recompute to the new color"
        );
    }

    /// A cloned document is an independent arena even with an identical
    /// stylesheet set and an equal mutation generation: its cached entries
    /// must come from its own tree, not the original's.
    #[test]
    fn cloned_document_keeps_entries_out_of_the_original_arena() {
        let sheet = Rc::new(parse_stylesheet(
            "section { color: rgb(10, 10, 10); } #a { color: rgb(200, 1, 1); }",
        ));
        let sheets = [Rc::clone(&sheet)];
        let mut cache = StyleCache::default();
        let state = InteractionState::default();
        let vp = MediaViewport::default();
        let doc1 = parse_html(
            "<body><section id=a><span class=card>in a</span></section>\
             <section id=b></section></body>",
        );
        let styles1 = cache.compute(&doc1, &sheets, vp, &state);
        let a1 = doc1.get_element_by_id("a").unwrap();
        let span = doc1.element_children(a1)[0];
        assert_eq!(
            styles1[&span].color,
            crate::CssColor::rgb(200, 1, 1),
            "span inherits #a's color in the original"
        );

        let mut doc2 = doc1.clone();
        assert_ne!(
            doc1.epoch.get(),
            doc2.epoch.get(),
            "clone must receive a fresh arena epoch"
        );
        // Diverge the clone: the span moves under #b, then rewind the mutation
        // generation so only the arena epoch can tell the documents apart.
        let b2 = doc2.get_element_by_id("b").unwrap();
        doc2.detach(span);
        doc2.append_child(b2, span);
        doc2.dirty_generation = cache.nodes.dom_generation;
        let styles2 = cache.compute(&doc2, &sheets, vp, &state);
        let expected = {
            let mut fresh = StyleCache::default();
            fresh.compute(&doc2, &sheets, vp, &state)
        };
        assert_eq!(styles2.len(), expected.len());
        for (id, st) in &styles2 {
            assert_eq!(st, &expected[id], "clone staleness on {id:?}");
        }
        assert_eq!(
            styles2[&span].color,
            expected[&span].color,
            "span must follow the clone's own tree, not the original's"
        );
    }
    #[test]
    fn localized_delta_recomputes_only_changed_leaf_and_matches_full_cascade() {
        let mut doc = parse_html(
            "<body><div id=a class=box><span id=s class=marker>hi</span></div>\
             <div id=b class=box>two</div></body>",
        );
        let sheet = Rc::new(parse_stylesheet(
            ":root { --ink: rgb(1, 2, 3); } \
             body.theme { --ink: rgb(9, 8, 7); } \
             .box { color: rgb(10, 10, 10); outline-color: var(--ink); } \
             .box.hot { color: rgb(200, 10, 10); width: 30px; } \
             #a:has(.hot) span { font-weight: 700; }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let s0 = cache.compute(&doc, &sheets, vp, &state);
        assert!(cache.summary_valid());
        assert_eq!(cache.style_count(), s0.len());
        assert!(!cache.has_motion());
        assert!(!cache.has_ch_dimensions());
        assert!(!cache.has_container_type());

        let a = doc.get_element_by_id("a").unwrap();
        let b = doc.get_element_by_id("b").unwrap();
        let span = doc.get_element_by_id("s").unwrap();
        doc.set_attribute(span, "class", "marker hot");
        let s1 = cache.compute(&doc, &sheets, vp, &state);
        assert!(
            cache.last_recomputed() <= 8,
            "leaf class toggle must only recompute the localized delta, got {}",
            cache.last_recomputed()
        );
        assert_eq!(s1[&span].font_weight, 700);
        assert_eq!(s1[&b].color, crate::CssColor::rgb(10, 10, 10));
        doc.set_attribute(a, "class", "box hot");
        let s1 = cache.compute(&doc, &sheets, vp, &state);
        assert_eq!(s1[&a].color, crate::CssColor::rgb(200, 10, 10));
        assert_eq!(s1[&a].width, crate::LengthVal::Px(30.0));
        // The delta result must match a cold cascade value-for-value.
        let expected =
            compute_styles_from_root(&doc, doc.root(), sheets.iter().map(Rc::as_ref), vp, &state);
        assert_eq!(s1.len(), expected.len());
        for (id, st) in &s1 {
            assert_eq!(st, &expected[id], "delta mismatch on {id:?}");
        }

        // Body-level custom property change invalidates the subtree; correctness
        // matters even when it falls back to the full pass.
        doc.set_attribute(doc.body().unwrap(), "class", "theme");
        let s2 = cache.compute(&doc, &sheets, vp, &state);
        assert_eq!(s2[&a].outline_color, Some(crate::CssColor::rgb(9, 8, 7)));
        assert_eq!(s2[&b].outline_color, Some(crate::CssColor::rgb(9, 8, 7)));
        let expected =
            compute_styles_from_root(&doc, doc.root(), sheets.iter().map(Rc::as_ref), vp, &state);
        for (id, st) in &s2 {
            assert_eq!(st, &expected[id], "theme delta mismatch on {id:?}");
        }
    }

    #[test]
    fn variable_delta_inherited_color_patch_matches_full_cascade() {
        let mut html = String::from("<body>");
        for i in 0..130 {
            html.push_str(&format!(
                "<div class=item id=i{i}><span class=plain>p{i}</span><span class=own>o{i}</span><span class=w>w{i}</span><span class=tag>t{i}</span></div>"
            ));
        }
        html.push_str("</body>");
        let mut doc = parse_html(&html);
        let sheet = Rc::new(parse_stylesheet(
            ":root { --ink: #111; --bg: #fff; --w: 10px; }\
             body.flip { --ink: #eee; --bg: #111; --w: 20px; }\
             body { color: var(--ink); background: var(--bg); }\
             .item { padding: 1px 0; color: var(--ink); background: var(--bg); }\
             .item .own { color: var(--ink); }\
             .item .plain { font-weight: 600; }\
             .item .w { width: var(--w); }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        // Force the single-lane variable-delta path regardless of host parallelism.
        cache.set_cpu_pressure_probe(|| true);
        let s0 = cache.compute(&doc, &sheets, vp, &state);
        assert!(cache.last_recomputed() > 512, "test must exercise the large delta path");
        let body = doc.body().unwrap();
        doc.set_attribute(body, "class", "flip");
        let s1 = cache.compute(&doc, &sheets, vp, &state);
        assert!(cache.last_recomputed() < s0.len(), "inherited color patch must skip full recomputes");
        let expected =
            compute_styles_from_root(&doc, doc.root(), sheets.iter().map(Rc::as_ref), vp, &state);
        assert_eq!(s1.len(), expected.len());
        for (id, st) in &s1 {
            assert_eq!(st, &expected[id], "variable delta mismatch on {id:?}");
        }
        let plain = doc.get_element_by_id("i0").unwrap();
        let plain = doc
            .element_children(plain)
            .into_iter()
            .find(|&id| doc.as_element(id).is_some_and(|el| el.classes.iter().any(|c| c == "plain")))
            .unwrap();
        assert_ne!(s0[&plain].color, s1[&plain].color);
        assert_eq!(s1[&plain].color, crate::CssColor::rgb(0xee, 0xee, 0xee));
        let w = doc
            .element_children(doc.get_element_by_id("i0").unwrap())
            .into_iter()
            .find(|&id| doc.as_element(id).is_some_and(|el| el.classes.iter().any(|c| c == "w")))
            .unwrap();
        assert_eq!(s1[&w].width, LengthVal::Px(20.0));
    }

    #[test]
    fn style_summary_flags_track_motion_ch_container_and_normal_line_height() {
        let doc = parse_html(
            "<div id=c style='container-type:inline-size; width:10ch; transition:color 1s; color:red'>x</div>",
        );
        let sheet = Rc::new(parse_stylesheet(
            "#c { line-height: normal; transition: color 1s linear; }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let styles = cache.compute(&doc, &sheets, vp, &state);
        assert!(cache.summary_valid());
        assert_eq!(cache.style_count(), styles.len());
        assert!(cache.has_motion());
        assert!(cache.has_ch_dimensions());
        assert!(cache.has_container_type());
        assert!(cache.has_normal_line_height());
        assert!(!cache.has_float());
        assert!(!cache.has_inline_relative_or_ruby());
    }

    #[test]
    fn universal_reduced_motion_stays_inert_and_shares_one_declaration_arc() {
        let mut html = String::from("<!doctype html><body>");
        for i in 0..5000 {
            html.push_str("<div class=item>");
            html.push_str(if i % 2 == 0 { "x" } else { "y" });
            html.push_str("</div>");
        }
        html.push_str("</body>");
        let doc = parse_html(&html);
        let sheet = Rc::new(parse_stylesheet(
            "@media (prefers-reduced-motion: reduce) { \
             *, ::before, ::after { \
                 animation-delay: -0.01ms !important; \
                 animation-duration: 0.01ms !important; \
                 animation-iteration-count: 1 !important; \
                 transition-duration: 0ms !important; \
             } }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport {
            width: 800.0,
            height: 600.0,
            dark_mode: false,
            reduced_motion: true,
        };
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let styles = cache.compute(&doc, &sheets, vp, &state);
        assert!(styles.len() >= 5000);
        assert!(cache.summary_valid());
        assert!(
            !cache.has_motion(),
            "inert universal reduced-motion overrides must not request animation sync"
        );
        let first = styles
            .values()
            .find_map(|st| st.motion.as_ref())
            .expect("universal rule must attach motion declarations");
        for st in styles.values() {
            let motion = st.motion.as_deref().expect("every element gets the rule");
            assert!(motion.is_inert());
            assert!(!st.has_active_motion());
            let other = st.motion.as_ref().unwrap();
            assert!(
                std::sync::Arc::ptr_eq(first, other),
                "identical universal declarations must share one Arc across all elements and lanes"
            );
        }
        assert_eq!(
            crate::motion::Declarations::computed_property(
                Some(first.as_ref()),
                "animation-duration"
            )
            .as_deref(),
            Some("0.00001s")
        );
        assert_eq!(
            crate::motion::Declarations::computed_property(
                Some(first.as_ref()),
                "transition-duration"
            )
            .as_deref(),
            Some("0s")
        );
    }


    fn assert_matches_full(
        doc: &Document,
        sheets: &[Rc<Stylesheet>],
        vp: MediaViewport,
        state: &InteractionState,
        got: &HashMap<NodeId, ComputedStyle>,
        what: &str,
    ) {
        let expected = compute_styles_from_root(
            doc,
            doc.root(),
            sheets.iter().map(Rc::as_ref),
            vp,
            state,
        );
        assert_eq!(got.len(), expected.len(), "{what}: style count");
        for (id, style) in &expected {
            let actual = got.get(id).unwrap_or_else(|| panic!("{what}: missing {id:?}"));
            let fmt = |st: &ComputedStyle| {
                format!(
                    "{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
                    st.display,
                    st.color,
                    st.background_color,
                    st.outline_color,
                    st.font_size,
                    st.width,
                    st.padding_left,
                    st.custom_props.get("--ink"),
                    st.custom_props.get("--accent"),
                )
            };
            assert_eq!(fmt(actual), fmt(style), "{what}: stale node {id:?}");
        }
    }

    #[test]
    fn variable_delta_recomputes_only_variable_dependent_nodes() {
        let mut html = String::from(
            "<html><body class='page'>\
             <div class='nested'><span id='nested-ink'>x</span></div>\
             <span class='used' id='u0'>u</span>\
             <div class='themed' id='themed'>t</div>",
        );
        for i in 0..620 {
            html.push_str(&format!(
                "<div class='item' id='i{i}'><span class='plain'>p{i}</span></div>"
            ));
        }
        html.push_str("</body></html>");
        let mut doc = parse_html(&html);
        let sheet = Rc::new(parse_stylesheet(
            r#"
            :root { --ink: rgb(1, 2, 3); --accent: rgb(4, 5, 6); }
            body { color: rgb(10, 10, 10); }
            body.theme { --ink: rgb(200, 100, 50); --accent: rgb(9, 8, 7); }
            .used { color: var(--ink, rgb(1, 1, 1)); outline-color: var(--missing, var(--accent)); }
            .item { color: rgb(20, 20, 20); }
            body.theme .themed { background-color: var(--accent); }
            .nested { --ink: rgb(0, 0, 0); }
            .nested > span { color: var(--ink); }
            "#,
        ));
        let sheets = [sheet.clone()];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let before = cache.compute(&doc, &sheets, vp, &state);
        let body = doc.body().unwrap();
        let plain = doc.get_element_by_id("i300").unwrap();
        let plain_color_before = &before[&doc.get_element_by_id("i300").unwrap()];
        assert_eq!(plain_color_before.color, crate::CssColor::rgb(20, 20, 20));

        doc.set_attribute(body, "class", "page theme");
        let after = cache.compute(&doc, &sheets, vp, &state);

        assert_matches_full(&doc, &sheets, vp, &state, &after, "body variable toggle");
        assert!(
            cache.last_recomputed() < 40,
            "only variable-dependent/selector nodes should recompute, got {}",
            cache.last_recomputed()
        );
        let plain_after = &after[&plain];
        assert_eq!(plain_after.color, crate::CssColor::rgb(20, 20, 20));
        assert_eq!(
            plain_after.custom_props.get("--ink"),
            Some("rgb(200, 100, 50)"),
            "skipped nodes must inherit the new custom property scope"
        );
        let used = &after[&doc.get_element_by_id("u0").unwrap()];
        assert_eq!(used.color, crate::CssColor::rgb(200, 100, 50));
        assert_eq!(used.custom_props.get("--accent"), Some("rgb(9, 8, 7)"));
        let nested_span = &after[&doc.get_element_by_id("nested-ink").unwrap()];
        assert_eq!(
            nested_span.color,
            crate::CssColor::rgb(0, 0, 0),
            "a locally redeclared variable must shield descendants"
        );
        let themed = &after[&doc.get_element_by_id("themed").unwrap()];
        assert_eq!(themed.background_color, crate::CssColor::rgb(9, 8, 7));

        // Toggling the class back must restore the original values exactly.
        doc.set_attribute(body, "class", "page");
        let restored = cache.compute(&doc, &sheets, vp, &state);
        assert_matches_full(&doc, &sheets, vp, &state, &restored, "body variable restore");
        assert_eq!(
            restored[&plain].custom_props.get("--ink"),
            Some("rgb(1, 2, 3)")
        );
    }

    #[test]
    fn many_changed_roots_recompute_only_changed_cards_not_unrelated_descendants() {
        let mut html = String::from("<html><body><div class='wrap'>");
        for i in 0..700 {
            html.push_str(&format!(
                "<div class='card k0' id='c{i}'><span class='name'>n{i}</span><span class='price'>p{i}</span></div>"
            ));
        }
        html.push_str("</div></body></html>");
        let mut doc = parse_html(&html);
        let sheet = Rc::new(parse_stylesheet(
            r#"
            .wrap .k0 .name { line-height: 1.3; }
            .card .name { color: rgb(10, 20, 30); }
            .card .price { color: rgb(40, 50, 60); }
            .card.tall { background: rgb(1, 2, 3); }
            "#,
        ));
        let sheets = vec![sheet];
        let mut cache = StyleCache::default();
        let interaction = InteractionState::default();
        let vp = MediaViewport::default();
        let first = cache.compute(&doc, &sheets, vp, &interaction);
        let cards: Vec<NodeId> = (0..700)
            .map(|i| doc.get_element_by_id(&format!("c{i}")).unwrap())
            .collect();
        let names_before: Vec<ComputedStyle> = cards
            .iter()
            .map(|id| {
                let child = doc.element_children(*id)[0];
                first[&child].clone()
            })
            .collect();
        // All 700 cards gain an unrelated class in one batch: the cache must
        // take the multi-root delta path instead of a full document cascade.
        for id in &cards {
            doc.set_attribute(*id, "class", "card k0 tall");
        }
        let after = cache.compute(&doc, &sheets, vp, &interaction);
        assert!(
            cache.last_recomputed() <= 701,
            "expected only the 700 changed cards, got {}",
            cache.last_recomputed()
        );
        assert!(cache.last_recomputed() < after.len() / 2);
        for (i, id) in cards.iter().enumerate() {
            let child = doc.element_children(*id)[0];
            assert!(
                names_before[i].same_data(&after[&child]),
                "name under an unchanged card selector must keep its cached style"
            );
        }
        check(&mut cache, &doc, &sheets, &interaction, vp);
    }

    #[test]
    fn many_changed_roots_recompute_descendants_when_selector_match_changes() {
        let mut html = String::from("<html><body><div class='wrap'>");
        for i in 0..550 {
            html.push_str(&format!(
                "<div class='card k0' id='c{i}'><span class='name'>n{i}</span><span class='price'>p{i}</span></div>"
            ));
        }
        html.push_str("</div></body></html>");
        let mut doc = parse_html(&html);
        let sheet = Rc::new(parse_stylesheet(
            r#"
            .card .name { color: rgb(10, 20, 30); }
            .card .price { color: rgb(40, 50, 60); }
            .card.tall .name { color: rgb(200, 10, 10); }
            .card.tall { background: rgb(1, 2, 3); }
            "#,
        ));
        let sheets = vec![sheet];
        let mut cache = StyleCache::default();
        let interaction = InteractionState::default();
        let vp = MediaViewport::default();
        cache.compute(&doc, &sheets, vp, &interaction);
        let cards: Vec<NodeId> = (0..550)
            .map(|i| doc.get_element_by_id(&format!("c{i}")).unwrap())
            .collect();
        for id in &cards {
            doc.set_attribute(*id, "class", "card k0 tall");
        }
        let after = cache.compute(&doc, &sheets, vp, &interaction);
        assert!(
            cache.last_recomputed() <= 1101,
            "changed cards and their matching names only, got {}",
            cache.last_recomputed()
        );
        assert!(cache.last_recomputed() < after.len());
        check(&mut cache, &doc, &sheets, &interaction, vp);
    }

    #[test]
    fn variable_delta_handles_root_media_dark_mode_and_falls_back_safely() {
        let mut html = String::from(
            "<html><body><div class='box' id='box'>             <span class='flag' id='flag'>f</span><span class='used' id='u'>u</span></div>",
        );
        for i in 0..620 {
            html.push_str(&format!("<div class='item' id='i{i}'><i>p{i}</i></div>"));
        }
        html.push_str("</body></html>");
        let mut doc = parse_html(&html);
        let sheet = Rc::new(parse_stylesheet(
            r#"
            :root { --ink: rgb(1, 2, 3); }
            html.theme { --ink: rgb(7, 8, 9); }
            @media (prefers-color-scheme: dark) {
                html.theme { --ink: rgb(70, 80, 90); }
                .used { color: var(--ink); }
            }
            .used { color: var(--ink); }
            .box:has(.flag) .used { font-weight: 700; }
            "#,
        ));
        let sheets = [sheet.clone()];
        let state = InteractionState::default();
        let mut vp = MediaViewport::default();
        let mut cache = StyleCache::default();
        cache.compute(&doc, &sheets, vp, &state);
        let html_id = doc.document_element().unwrap();
        let u = doc.get_element_by_id("u").unwrap();
        doc.set_attribute(html_id, "class", "theme");
        let after = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &after, "html class toggle");
        assert_eq!(after[&u].color, crate::CssColor::rgb(7, 8, 9));
        assert_eq!(
            after[&u].font_weight, 700,
            ":has(.flag) must style .used from the real DOM"
        );

        // Changing the media environment must rebuild and respect dark mode.
        vp.dark_mode = true;
        let dark = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &dark, "dark mode media flip");
        assert_eq!(dark[&u].color, crate::CssColor::rgb(70, 80, 90));
        assert_eq!(dark[&u].font_weight, 700);
    }

    fn assert_exact(
        doc: &Document,
        sheets: &[Rc<Stylesheet>],
        vp: MediaViewport,
        state: &InteractionState,
        got: &HashMap<NodeId, ComputedStyle>,
        what: &str,
    ) {
        let expected = compute_styles_from_root(
            doc,
            doc.root(),
            sheets.iter().map(Rc::as_ref),
            vp,
            state,
        );
        assert_eq!(got.len(), expected.len(), "{what}: style count");
        for (id, style) in &expected {
            let actual = got.get(id).unwrap_or_else(|| panic!("{what}: missing {id:?}"));
            assert_eq!(actual, style, "{what}: stale node {id:?}");
        }
    }

    fn assert_exact_with_sizes(
        doc: &Document,
        sheets: &[Rc<Stylesheet>],
        vp: MediaViewport,
        state: &InteractionState,
        sizes: &crate::container::Sizes,
        got: &HashMap<NodeId, ComputedStyle>,
        what: &str,
    ) {
        let all: Vec<&Stylesheet> = std::iter::once(ua_stylesheet())
            .chain(sheets.iter().map(Rc::as_ref))
            .collect();
        let index = RuleIndex::build(&all, vp);
        let expected = parallel::Pass {
            doc,
            sheets: &all,
            index: &index,
            viewport: vp,
            interaction: state,
            sizes,
        }
        .run(doc.root(), None, 1);
        assert_eq!(got.len(), expected.len(), "{what}: style count");
        for (id, style) in &expected {
            let actual = got.get(id).unwrap_or_else(|| panic!("{what}: missing {id:?}"));
            assert_eq!(actual, style, "{what}: stale node {id:?}");
        }
    }

    fn transition_color_doc(items: usize) -> (Document, Rc<Stylesheet>) {
        let mut css = String::from(
            ":root { --ink: #111; --bg: #fff; --accent: #0055aa; }\n\
             body { font-family: sans-serif; font-size: 14px; color: var(--ink); background: var(--bg); }\n\
             body.flip { --ink: #eee; --bg: #111; --accent: #ffcc00; }\n\
             .item { padding: 1px 0; border-bottom: 1px solid #ddd; color: var(--ink); background: var(--bg); }\n\
             .item .link { color: var(--accent); }\n\
             .item .name { font-weight: 600; }\n\
             .item .price { margin-left: 6px; }\n\
             .item .meta { color: var(--ink); }\n",
        );
        for i in 0..items {
            css.push_str(&format!(
                ".c{i} > .item span.name {{ color: var(--ink, #111); }}\n"
            ));
            css.push_str(&format!(
                "#i{i} .item__row .link, .item .meta .c{} {{ padding: {}px 2px; }}\n",
                300 + i,
                i % 5
            ));
        }
        let mut html = String::from("<!doctype html><html><head><style>");
        html.push_str(&css);
        html.push_str("</style></head><body><div id='list'>");
        for i in 0..items {
            html.push_str(&format!(
                "<div class='item' id='i{i}'>a{i}<span class='name'>n{i}</span>b<span class='price'>p{i}</span>c<span class='meta'>m{i}</span>d<a class='link' href='#l{i}'>l{i}</a>e<span class='tag'>t{i}</span>f<span class='num'>q{i}</span>g</div>"
            ));
        }
        html.push_str("</div></body></html>");
        (parse_html(&html), Rc::new(parse_stylesheet(&css)))
    }

    #[test]
    fn incremental_delta_transition_color_toggle_matches_full_cascade() {
        let (mut doc, sheet) = transition_color_doc(900);
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let before = cache.compute(&doc, &sheets, vp, &state);
        assert_eq!(cache.style_count(), before.len());
        let body = doc.body().unwrap();
        doc.set_attribute(body, "class", "flip");
        let after = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &after, "transition_color flip");
        assert_eq!(cache.style_count(), after.len());
        assert!(cache.last_recomputed() > 0);
        assert!(
            cache.last_recomputed() * 3 < after.len() * 2,
            "delta must skip non-dependent nodes: recomputed={} total={}",
            cache.last_recomputed(),
            after.len()
        );
        let item = doc.get_element_by_id("i0").unwrap();
        assert_eq!(after[&item].color, crate::CssColor::rgb(0xee, 0xee, 0xee));
        assert_eq!(after[&item].background_color, crate::CssColor::rgb(0x11, 0x11, 0x11));

        // Toggling the class back restores the original values exactly.
        doc.set_attribute(body, "class", "");
        let restored = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &restored, "transition_color restore");
        assert_eq!(restored[&item].color, before[&item].color);
        assert_eq!(restored[&item].background_color, before[&item].background_color);
        assert!(cache.last_recomputed() * 3 < restored.len() * 2);
    }

    #[test]
    fn incremental_delta_tracks_root_and_body_custom_properties() {
        let mut html = String::from(
            "<!doctype html><html><head><style>\
             :root { --ink: rgb(1, 2, 3); --accent: rgb(4, 5, 6); }\
             html.theme { --ink: rgb(7, 8, 9); }\
             body.flip { --ink: rgb(200, 100, 50); --accent: rgb(9, 8, 7); }\
             body { color: var(--ink); }\
             .used { color: var(--ink); outline-color: var(--accent); }\
             .item { color: rgb(20, 20, 20); }\
             </style></head><body><span class='used' id='u'>u</span>",
        );
        for i in 0..700 {
            html.push_str(&format!(
                "<div class='item' id='i{i}'><span class='plain'>p{i}</span></div>"
            ));
        }
        html.push_str("</body></html>");
        let mut doc = parse_html(&html);
        let sheet = Rc::new(parse_stylesheet(
            r#"
            :root { --ink: rgb(1, 2, 3); --accent: rgb(4, 5, 6); }
            html.theme { --ink: rgb(7, 8, 9); }
            body.flip { --ink: rgb(200, 100, 50); --accent: rgb(9, 8, 7); }
            body { color: var(--ink); }
            .used { color: var(--ink); outline-color: var(--accent); }
            .item { color: rgb(20, 20, 20); }
            "#,
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        cache.compute(&doc, &sheets, vp, &state);
        let html_id = doc.document_element().unwrap();
        let body = doc.body().unwrap();
        let used = doc.get_element_by_id("u").unwrap();
        let plain = doc.get_element_by_id("i300").unwrap();

        // `:root`/html class toggle changes inherited custom properties.
        doc.set_attribute(html_id, "class", "theme");
        let themed = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &themed, "html theme toggle");
        assert_eq!(themed[&used].color, crate::CssColor::rgb(7, 8, 9));
        assert_eq!(
            themed[&plain].custom_props.get("--ink"),
            Some("rgb(7, 8, 9)")
        );
        assert!(
            cache.last_recomputed() < themed.len() / 2,
            "root variable delta must skip unrelated nodes, got {}",
            cache.last_recomputed()
        );

        // Body class toggle overrides the root variables for its subtree.
        doc.set_attribute(body, "class", "flip");
        let flipped = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &flipped, "body flip toggle");
        assert_eq!(flipped[&used].color, crate::CssColor::rgb(200, 100, 50));
        assert_eq!(
            flipped[&used].outline_color,
            Some(crate::CssColor::rgb(9, 8, 7))
        );
        assert_eq!(
            flipped[&plain].custom_props.get("--ink"),
            Some("rgb(200, 100, 50)")
        );
        assert!(cache.last_recomputed() < flipped.len() / 2);

        // Inline `style` custom property on <body> overrides both root and
        // class-driven values for its subtree.
        doc.set_attribute(body, "class", "");
        doc.set_attribute(body, "style", "--ink: rgb(11, 22, 33);");
        let inline = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &inline, "body inline var");
        assert_eq!(inline[&used].color, crate::CssColor::rgb(11, 22, 33));
        assert_eq!(
            inline[&plain].custom_props.get("--ink"),
            Some("rgb(11, 22, 33)")
        );
        assert!(cache.last_recomputed() < inline.len() / 2);

        // Removing the inline override restores the inherited value.
        doc.remove_attribute(body, "style");
        let restored = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &restored, "body inline var removal");
        assert_eq!(restored[&used].color, crate::CssColor::rgb(7, 8, 9));
    }

    #[test]
    fn incremental_delta_propagates_root_and_body_font_size_changes() {
        let mut html = String::from(
            "<!doctype html><html><head><style>             :root { --size: 10px; }             html.big { font-size: 20px; }             body.flip { --size: 24px; }             .em { font-size: var(--size); }             .rem { font-size: 2rem; width: 3em; }             .item { color: rgb(20, 20, 20); }             </style></head><body>             <span class='em' id='em1'>e</span><span class='rem' id='rem1'>r</span>",
        );
        for i in 0..700 {
            html.push_str(&format!("<div class='item' id='i{i}'>p{i}</div>"));
        }
        html.push_str("</body></html>");
        let mut doc = parse_html(&html);
        let sheet = Rc::new(parse_stylesheet(
            ":root { --size: 10px; }              html.big { font-size: 20px; }              body.flip { --size: 24px; }              .em { font-size: var(--size); }              .rem { font-size: 2rem; width: 3em; }              .item { color: rgb(20, 20, 20); }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        cache.compute(&doc, &sheets, vp, &state);
        let html_id = doc.document_element().unwrap();
        let body = doc.body().unwrap();
        let em1 = doc.get_element_by_id("em1").unwrap();
        let rem1 = doc.get_element_by_id("rem1").unwrap();

        // Root font-size change alters `rem` descendants deeply.
        doc.set_attribute(html_id, "class", "big");
        let big = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &big, "root font-size change");
        assert_eq!(big[&rem1].font_size, 40.0);
        assert_eq!(big[&rem1].width, LengthVal::Px(120.0));

        // Body custom property change alters em-based descendants only.
        doc.set_attribute(body, "class", "flip");
        let flip = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &flip, "body em var change");
        assert_eq!(flip[&em1].font_size, 24.0);
        assert_eq!(flip[&rem1].font_size, 40.0);

        // Color-only body toggle on a selector overriding every descendant.
        doc.set_attribute(body, "class", "wrap");
        let wrap = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &wrap, "body class change");
    }

    #[test]
    fn incremental_delta_updates_inherited_custom_properties_for_skipped_nodes() {
        let mut html = String::from(
            "<!doctype html><html><head><style>             :root { --ink: rgb(1, 2, 3); }             body.dark { --ink: rgb(240, 240, 240); --pad: 4px; }             .leaf { color: var(--ink); }             .box { padding: var(--pad, 0px); }             .plain { color: rgb(20, 20, 20); }             </style></head><body>",
        );
        for i in 0..700 {
            html.push_str(&format!(
                "<div class='plain' id='p{i}'><span class='leaf'>l{i}</span></div>"
            ));
        }
        html.push_str("</body></html>");
        let mut doc = parse_html(&html);
        let sheet = Rc::new(parse_stylesheet(
            ":root { --ink: rgb(1, 2, 3); }              body.dark { --ink: rgb(240, 240, 240); --pad: 4px; }              .leaf { color: var(--ink); }              .box { padding: var(--pad, 0px); }              .plain { color: rgb(20, 20, 20); }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        cache.compute(&doc, &sheets, vp, &state);
        let body = doc.body().unwrap();
        doc.set_attribute(body, "class", "dark");
        let dark = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &dark, "body dark vars");
        for i in [0usize, 350, 699] {
            let card = doc.get_element_by_id(&format!("p{i}")).unwrap();
            let leaf = doc.element_children(card)[0];
            assert_eq!(
                dark[&card].color,
                crate::CssColor::rgb(20, 20, 20),
                "unrelated card must keep its own color"
            );
            assert_eq!(
                dark[&card].custom_props.get("--pad"),
                Some("4px"),
                "skipped card must inherit the new custom property scope"
            );
            assert_eq!(
                dark[&leaf].color,
                crate::CssColor::rgb(240, 240, 240),
                "variable-dependent leaf must recompute"
            );
        }
    }

    #[test]
    fn incremental_delta_handles_class_id_and_attribute_selector_changes() {
        let mut html = String::from(
            "<!doctype html><html><head><style>\
             .box { color: rgb(10, 10, 10); }\
             .box.hot { color: rgb(200, 10, 10); }\
             #renamed .child { font-weight: 700; }\
             [data-state='on'] .child { width: 42px; }\
             [data-flag] { height: 17px; }\
             </style></head><body>",
        );
        for i in 0..600 {
            html.push_str(&format!(
                "<div class='box' id='b{i}'><span class='child'>c{i}</span></div>"
            ));
        }
        html.push_str("</body></html>");
        let mut doc = parse_html(&html);
        let sheet = Rc::new(parse_stylesheet(
            ".box { color: rgb(10, 10, 10); } \
             .box.hot { color: rgb(200, 10, 10); } \
             #renamed .child { font-weight: 700; } \
             [data-state='on'] .child { width: 42px; } \
             [data-flag] { height: 17px; }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        cache.compute(&doc, &sheets, vp, &state);
        let b0 = doc.get_element_by_id("b0").unwrap();
        let child = doc.element_children(b0)[0];

        // Leaf class toggle.
        doc.set_attribute(b0, "class", "box hot");
        let s1 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s1, "leaf class toggle");
        assert_eq!(s1[&b0].color, crate::CssColor::rgb(200, 10, 10));
        assert!(cache.last_recomputed() <= 2);

        // ID change affects a descendant selector.
        doc.set_attribute(b0, "id", "renamed");
        let s2 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s2, "id change");
        assert_eq!(s2[&child].font_weight, 700);
        assert!(cache.last_recomputed() <= 2);

        // Attribute value change affects a descendant selector.
        doc.set_attribute(b0, "data-state", "on");
        let s3 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s3, "attribute value change");
        assert_eq!(s3[&child].width, LengthVal::Px(42.0));
        assert!(cache.last_recomputed() <= 2);

        // Attribute presence change affects the element itself.
        doc.set_attribute(b0, "data-flag", "");
        let s4 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s4, "attribute presence change");
        assert_eq!(s4[&b0].height, LengthVal::Px(17.0));
        assert!(cache.last_recomputed() <= 1);

        // Removing the attribute reverts the match.
        doc.remove_attribute(b0, "data-flag");
        let s5 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s5, "attribute removal");
        assert_ne!(s5[&b0].height, LengthVal::Px(17.0));
    }

    #[test]
    fn incremental_delta_handles_sibling_combinators_and_attribute_pseudos() {
        let mut html = String::from(
            "<!doctype html><html><head><style>\
             .x + .y { color: rgb(1, 2, 3); }\
             .x + .y .leaf { font-weight: 700; }\
             .hit ~ .item { width: 22px; }\
             .hit ~ .item .leaf { height: 9px; }\
             :dir(rtl) .dir-target { color: rgb(4, 5, 6); }\
             </style></head><body><div id='p'>\
             <span id='a' class='z'>a</span>\
             <span id='b' class='y'>b<span id='leaf' class='leaf'>l</span></span>\
             <span id='c' class='item'>c<span class='leaf'>l</span></span>\
             <span id='d' class='item'>d<span class='leaf'>l</span></span>\
             </div><div id='dir'><span id='dt' class='dir-target'>t</span></div>",
        );
        for i in 0..600 {
            html.push_str(&format!("<div class='item' id='filler{i}'><span class='leaf'>f{i}</span></div>"));
        }
        html.push_str("</body></html>");
        let mut doc = parse_html(&html);
        let sheet = Rc::new(parse_stylesheet(
            ".x + .y { color: rgb(1, 2, 3); } \
             .x + .y .leaf { font-weight: 700; } \
             .hit ~ .item { width: 22px; } \
             .hit ~ .item .leaf { height: 9px; } \
             :dir(rtl) .dir-target { color: rgb(4, 5, 6); }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        cache.compute(&doc, &sheets, vp, &state);
        let a = doc.get_element_by_id("a").unwrap();
        let b = doc.get_element_by_id("b").unwrap();
        let leaf = doc.get_element_by_id("leaf").unwrap();
        let c = doc.get_element_by_id("c").unwrap();
        let d = doc.get_element_by_id("d").unwrap();
        let dir = doc.get_element_by_id("dir").unwrap();
        let dt = doc.get_element_by_id("dt").unwrap();

        // `+` selector: changing the left-hand sibling restyles the next
        // sibling and its descendant subject.
        doc.set_attribute(a, "class", "x");
        let s1 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s1, "next sibling class");
        assert_eq!(s1[&b].color, crate::CssColor::rgb(1, 2, 3));
        assert_eq!(s1[&leaf].font_weight, 700);
        // The sibling filter is a conservative bloom mask, so a following
        // sibling may be recomputed too; the delta must still stay local.
        assert!(cache.last_recomputed() <= 6);

        // `~` selector: all following siblings and their subjects update.
        doc.set_attribute(a, "class", "x hit");
        let s2 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s2, "subsequent sibling class");
        assert_eq!(s2[&c].width, LengthVal::Px(22.0));
        assert_eq!(s2[&d].width, LengthVal::Px(22.0));
        let c_leaf = doc.element_children(c)[0];
        assert_eq!(s2[&c_leaf].height, LengthVal::Px(9.0));

        // Attribute-driven ancestor pseudo-class (`:dir`).
        doc.set_attribute(dir, "dir", "rtl");
        let s3 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s3, "dir attribute pseudo");
        assert_eq!(s3[&dt].color, crate::CssColor::rgb(4, 5, 6));
        assert!(cache.last_recomputed() <= 2);
    }

    #[test]
    fn incremental_delta_falls_back_for_state_relational_shadow_container_and_structural_changes() {
        // State pseudo-class (`:checked`/`:disabled`) changes are not
        // attribute-only: the full prepare path must stay exact.
        let mut doc = parse_html(
            "<body><input id='cb' type='checkbox'><label id='lb' for='cb'>L</label>\
             <div id='anchor'><span id='flag' class='flag'></span></div>\
             <div id='target' class='t'>T</div>\
             <div id='box' class='box'><span id='child' class='child'>c</span></div></body>",
        );
        let sheet = Rc::new(parse_stylesheet(
            "input:checked + label { color: rgb(1, 2, 3); } \
             input:disabled { width: 31px; } \
             #anchor:has(.flag) + #target { height: 44px; } \
             .box { container-type: inline-size; } \
             .box .child { color: rgb(10, 10, 10); } \
             @container (min-width: 100px) { .box .child { color: rgb(9, 8, 7); } }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        cache.compute(&doc, &sheets, vp, &state);
        let cb = doc.get_element_by_id("cb").unwrap();
        let lb = doc.get_element_by_id("lb").unwrap();
        let target = doc.get_element_by_id("target").unwrap();
        let box_id = doc.get_element_by_id("box").unwrap();
        let child = doc.get_element_by_id("child").unwrap();

        // `:checked` via attribute change.
        doc.set_attribute(cb, "checked", "");
        let s1 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s1, "checked pseudo");
        assert_eq!(s1[&lb].color, crate::CssColor::rgb(1, 2, 3));

        // `:disabled` via attribute change.
        doc.set_attribute(cb, "disabled", "");
        let s2 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s2, "disabled pseudo");
        assert_eq!(s2[&cb].width, LengthVal::Px(31.0));

        // `:has()` relational selector: delta must refuse and stay exact.
        doc.set_attribute(doc.get_element_by_id("flag").unwrap(), "class", "flag on");
        let s3 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s3, "relational has");
        assert_eq!(s3[&target].height, LengthVal::Px(44.0));

        // Container size change combined with a class change.
        let sizes: crate::container::Sizes = [(box_id, (120.0, 40.0))].into_iter().collect();
        cache.update_sizes(sizes.clone());
        doc.set_attribute(box_id, "class", "box alt");
        let s4 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact_with_sizes(
            &doc,
            &sheets,
            vp,
            &state,
            &sizes,
            &s4,
            "container size change",
        );
        assert_eq!(s4[&child].color, crate::CssColor::rgb(9, 8, 7));

        // Structural change (append) must fall back and stay exact.
        let extra = doc.create_element("div", Namespace::Html, vec![("class".into(), "box".into())]);
        doc.append_child(doc.body().unwrap(), extra);
        let s5 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact_with_sizes(
            &doc,
            &sheets,
            vp,
            &state,
            &sizes,
            &s5,
            "structural append",
        );

        // Shadow trees disable the incremental path but stay exact.
        let host = doc.get_element_by_id("anchor").unwrap();
        let shadow = doc
            .attach_shadow(ferrum_html::ShadowRoot {
                host,
                closed: false,
                declarative: false,
                delegates_focus: false,
                manual: false,
                clonable: false,
                serializable: false,
            })
            .unwrap();
        let slot = doc.create_element("slot", Namespace::Html, vec![]);
        doc.append_child(shadow, slot);
        doc.set_attribute(host, "class", "shadowed");
        let s6 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact_with_sizes(
            &doc,
            &sheets,
            vp,
            &state,
            &sizes,
            &s6,
            "shadow tree change",
        );
    }

    #[test]
    fn incremental_delta_updates_motion_summary_and_transition_values() {
        let mut html = String::from(
            "<!doctype html><html><head><style>\
             :root { --dur: 0s; --ink: rgb(1, 2, 3); }\
             body.anim { --dur: 1s; --ink: rgb(9, 8, 7); }\
             .item { color: var(--ink); transition: color var(--dur) linear; }\
             </style></head><body>",
        );
        for i in 0..100 {
            html.push_str(&format!("<div class='item' id='i{i}'>x</div>"));
        }
        for i in 0..600 {
            html.push_str(&format!("<div class='plain' id='p{i}'>p</div>"));
        }
        html.push_str("</body></html>");
        let mut doc = parse_html(&html);
        let sheet = Rc::new(parse_stylesheet(
            ":root { --dur: 0s; --ink: rgb(1, 2, 3); } \
             body.anim { --dur: 1s; --ink: rgb(9, 8, 7); } \
             .item { color: var(--ink); transition: color var(--dur) linear; } \
             .plain { color: rgb(20, 20, 20); }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let before = cache.compute(&doc, &sheets, vp, &state);
        assert!(!cache.has_motion(), "0s transition must stay inert");
        assert!(!before[&doc.get_element_by_id("i0").unwrap()].has_active_motion());

        let body = doc.body().unwrap();
        doc.set_attribute(body, "class", "anim");
        let after = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &after, "transition var toggle");
        assert!(cache.has_motion(), "active transition must be reported");
        assert!(after[&doc.get_element_by_id("i0").unwrap()].has_active_motion());
        assert!(cache.last_recomputed() < after.len() / 2);

        doc.set_attribute(body, "class", "");
        let restored = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &restored, "transition var restore");
        assert!(!cache.has_motion(), "inert transition must clear motion summary");
        assert!(!restored[&doc.get_element_by_id("i0").unwrap()].has_active_motion());
    }

    #[test]
    fn incremental_delta_keeps_inherited_and_currentcolor_styles_exact() {
        let doc_html = "<!doctype html><html><head><style>             :root { --ink: rgb(1, 2, 3); }             body { color: var(--ink); }             body.flip { --ink: rgb(9, 8, 7); }             .follow { color: inherit; }             .cur { color: currentcolor; }             .own { color: rgb(0, 0, 0); }             .revert { color: revert; }             </style></head><body>             <div id='follow' class='follow'>f</div>             <div id='cur' class='cur'>c</div>             <div id='own' class='own'>o</div>             <button id='btn' class='revert'>b</button>             </body></html>";
        let mut doc = parse_html(doc_html);
        let sheet = Rc::new(parse_stylesheet(
            ":root { --ink: rgb(1, 2, 3); }              body { color: var(--ink); }              body.flip { --ink: rgb(9, 8, 7); }              .follow { color: inherit; }              .cur { color: currentcolor; }              .own { color: rgb(0, 0, 0); }              .revert { color: revert; }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        cache.compute(&doc, &sheets, vp, &state);
        let body = doc.body().unwrap();
        let follow = doc.get_element_by_id("follow").unwrap();
        let cur = doc.get_element_by_id("cur").unwrap();
        let own = doc.get_element_by_id("own").unwrap();
        let revert = doc.get_element_by_id("btn").unwrap();
        doc.set_attribute(body, "class", "flip");
        let after = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &after, "inherit/currentcolor");
        assert_eq!(after[&follow].color, crate::CssColor::rgb(9, 8, 7));
        assert_eq!(after[&cur].color, crate::CssColor::rgb(9, 8, 7));
        assert_eq!(after[&own].color, crate::CssColor::rgb(0, 0, 0));
        // `revert` falls back to the UA button color, not the parent color.
        assert_eq!(after[&revert].color, crate::CssColor::rgb(0, 0, 0));
    }

    #[test]
    fn incremental_delta_detects_unmarked_form_state_mutations() {
        let mut html = String::from(
            "<!doctype html><html><head><style>             option:checked { color: rgb(3, 4, 5); }             </style></head><body><select id='sel'>             <option id='o1' selected>one</option>             <option id='o2'>two</option>             </select>",
        );
        for i in 0..500 {
            html.push_str(&format!("<div class='filler' id='f{i}'>x</div>"));
        }
        html.push_str("</body></html>");
        let mut doc = parse_html(&html);
        let sheet = Rc::new(parse_stylesheet("option:checked { color: rgb(3, 4, 5); }"));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        cache.compute(&doc, &sheets, vp, &state);
        let o1 = doc.get_element_by_id("o1").unwrap();
        let o2 = doc.get_element_by_id("o2").unwrap();
        assert_eq!(cache.compute(&doc, &sheets, vp, &state)[&o1].color, crate::CssColor::rgb(3, 4, 5));
        // Simulate `select_option`: it writes `option.selected` in place and
        // only stamps the parent <select>.
        doc.as_element_mut(o1).unwrap().selected = false;
        doc.as_element_mut(o2).unwrap().selected = true;
        let after = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &after, "unmarked option selection");
        assert_ne!(after[&o1].color, crate::CssColor::rgb(3, 4, 5));
        assert_eq!(after[&o2].color, crate::CssColor::rgb(3, 4, 5));
    }

    #[test]
    fn incremental_delta_falls_back_when_interaction_state_changes() {
        let mut doc = parse_html(
            "<body><div id='host'><span id='a' class='a'>a</span><span id='b' class='b'>b</span></div></body>",
        );
        let sheet = Rc::new(parse_stylesheet(
            ".a:hover { color: rgb(1, 2, 3); }              .b:hover { width: 17px; }              .host:hover .a { font-weight: 700; }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let mut state = InteractionState::default();
        let mut cache = StyleCache::default();
        cache.compute(&doc, &sheets, vp, &state);
        let a = doc.get_element_by_id("host").unwrap();
        let b = doc.get_element_by_id("b").unwrap();
        state.hovered.insert(b);
        doc.set_attribute(a, "class", "host");
        let after = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &after, "hover + attribute change");
        assert_eq!(after[&b].width, LengthVal::Px(17.0));
        // The next pass with unchanged interaction still works incrementally.
        doc.set_attribute(b, "class", "b hot");
        let next = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &next, "pass after hover change");
    }

    #[test]
    fn incremental_delta_falls_back_for_display_none_and_svg_subtrees() {
        let mut html = String::from(
            "<!doctype html><html><head><style>             .box { color: rgb(1, 2, 3); }             .box.hide .hidden-child { display: none; }             .box.hide { width: 44px; }             .box svg { color: rgb(4, 5, 6); }             </style></head><body><div id='box' class='box'>             <span id='hidden' class='hidden-child'>h</span>             <svg id='icon' width='10' height='10'><rect id='rect' width='2' height='2'/></svg>             </div>",
        );
        for i in 0..500 {
            html.push_str(&format!("<div class='filler' id='f{i}'>x</div>"));
        }
        html.push_str("</body></html>");
        let mut doc = parse_html(&html);
        let sheet = Rc::new(parse_stylesheet(
            ".box { color: rgb(1, 2, 3); }              .box.hide .hidden-child { display: none; }              .box.hide { width: 44px; }              .box svg { color: rgb(4, 5, 6); }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        cache.compute(&doc, &sheets, vp, &state);
        let box_id = doc.get_element_by_id("box").unwrap();
        let hidden = doc.get_element_by_id("hidden").unwrap();

        // Hiding a descendant makes the delta refuse and fall back cleanly.
        doc.set_attribute(box_id, "class", "box hide");
        let hidden_styles = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &hidden_styles, "hide descendant");
        assert_eq!(hidden_styles[&hidden].display, Display::None);
        assert_eq!(hidden_styles[&box_id].width, LengthVal::Px(44.0));

        // Showing it again must materialize the descendant style again.
        doc.set_attribute(box_id, "class", "box");
        let shown = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &shown, "show descendant");
        assert_ne!(shown[&hidden].display, Display::None);

        // A changed subtree containing an <svg> element falls back.
        doc.set_attribute(box_id, "class", "box svg-on");
        let svg_styles = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &svg_styles, "svg subtree toggle");
    }

    #[test]
    fn incremental_delta_falls_back_for_scoped_stylesheets() {
        let mut html = String::from(
            "<!doctype html><html><head><style>             @scope (.theme) { .item { color: rgb(7, 8, 9); } }             .item { color: rgb(1, 1, 1); }             </style></head><body><div id='wrap' class='wrap'>",
        );
        for i in 0..600 {
            html.push_str(&format!("<div class='item' id='i{i}'>x</div>"));
        }
        html.push_str("</div></body></html>");
        let mut doc = parse_html(&html);
        let sheet = Rc::new(parse_stylesheet(
            "@scope (.theme) { .item { color: rgb(7, 8, 9); } }              .item { color: rgb(1, 1, 1); }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        cache.compute(&doc, &sheets, vp, &state);
        let wrap = doc.get_element_by_id("wrap").unwrap();
        let item = doc.get_element_by_id("i0").unwrap();
        assert_eq!(
            cache.compute(&doc, &sheets, vp, &state)[&item].color,
            crate::CssColor::rgb(1, 1, 1)
        );
        doc.set_attribute(wrap, "class", "wrap theme");
        let themed = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &themed, "scope root class");
        assert_eq!(themed[&item].color, crate::CssColor::rgb(7, 8, 9));
    }

    #[test]
    fn incremental_delta_handles_container_style_queries_and_noop_passes() {
        let mut html = String::from(
            "<!doctype html><html><head><style>\
             :root { --mode: off; }\
             body.on { --mode: on; }\
             .box { container-type: inline-size; }\
             @container style(--mode: on) { .box .child { color: rgb(7, 8, 9); } }\
             .box .child { color: rgb(1, 1, 1); }\
             </style></head><body><div class='box' id='box'><span class='child' id='child'>c</span></div>",
        );
        for i in 0..600 {
            html.push_str(&format!("<div class='box' id='b{i}'><span class='child'>c{i}</span></div>"));
        }
        html.push_str("</body></html>");
        let mut doc = parse_html(&html);
        let sheet = Rc::new(parse_stylesheet(
            ":root { --mode: off; } \
             body.on { --mode: on; } \
             .box { container-type: inline-size; } \
             .box .child { color: rgb(1, 1, 1); } \
             @container style(--mode: on) { .box .child { color: rgb(7, 8, 9); } }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        cache.compute(&doc, &sheets, vp, &state);
        let child = doc.get_element_by_id("child").unwrap();
        let body = doc.body().unwrap();
        doc.set_attribute(body, "class", "on");
        let after = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &after, "container style query");
        assert_eq!(after[&child].color, crate::CssColor::rgb(7, 8, 9));

        // A pass with no DOM mutation returns the cached styles without
        // recomputing anything.
        let noop = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &noop, "noop pass");
        assert_eq!(cache.last_recomputed(), 0);
    }

    /// Property test: a long deterministic sequence of class, attribute,
    /// inline-style, structural and hover mutations must keep every cached
    /// style equal to a cold full cascade, whether each step uses the
    /// attribute delta, the prepare path or the full pass.
    #[test]
    fn random_mutations_keep_cached_styles_equal_to_full_cascade() {
        let mut html = String::from("<!doctype html><html><body><main id='root'>");
        for i in 0..36 {
            let flag = if i % 2 == 0 {
                format!("<span class='flag' id='f{i}'>f{i}</span>")
            } else {
                String::new()
            };
            html.push_str(&format!(
                "<div class='card c{}' id='c{i}' data-k='{i}'>\
                 <span class='name'>n{i}</span><span class='price'>p{i}</span>{flag}</div>",
                i % 3
            ));
        }
        html.push_str("</main></body></html>");
        let mut doc = parse_html(&html);
        let sheet = Rc::new(parse_stylesheet(
            ".card { color: rgb(10, 10, 10); }\
             .card.hot { color: rgb(200, 10, 10); }\
             .card[data-k='1'] .name { font-weight: 700; }\
             #c5 .price { width: 21px; }\
             .card:nth-child(2n) { background-color: rgb(240, 240, 240); }\
             .card:has(.flag) .name { outline-color: rgb(1, 2, 3); }\
             .card:has(.flag.on) .name { letter-spacing: 2px; }\
             .card:has(+ .card.hot) { margin-top: 1px; }\
             .card + .card { border-top: 1px solid rgb(1, 2, 3); }\
             .card:last-of-type { padding-left: 4px; }\
             .card:last-child .price { color: rgb(0, 0, 200); }\
             .card:hover .price { color: rgb(0, 120, 0); }",
        ));
        let sheets = [Rc::clone(&sheet)];
        let vp = MediaViewport::default();
        let mut state = InteractionState::default();
        let mut cache = StyleCache::default();
        let first = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &first, "initial cascade");
        let cards: Vec<NodeId> = (0..36)
            .map(|i| doc.get_element_by_id(&format!("c{i}")).unwrap())
            .collect();
        let flags: Vec<NodeId> = (0..36)
            .filter(|i| i % 2 == 0)
            .map(|i| doc.get_element_by_id(&format!("f{i}")).unwrap())
            .collect();
        let root = doc.get_element_by_id("root").unwrap();
        let mut extras: Vec<NodeId> = Vec::new();
        let classes = [
            "card",
            "card hot",
            "card c1 flag",
            "card c2 hot",
            "card c0",
        ];
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        for step in 0..70 {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let roll = (seed >> 33) as usize;
            let target = cards[roll % cards.len()];
            match roll % 12 {
                0..=2 => {
                    doc.set_attribute(target, "class", classes[(roll >> 8) % classes.len()]);
                }
                3 => {
                    if roll & 0x100 != 0 {
                        doc.set_attribute(target, "data-k", if roll & 0x200 != 0 { "1" } else { "2" });
                    } else {
                        doc.remove_attribute(target, "data-k");
                    }
                }
                4 => {
                    if roll & 0x100 != 0 {
                        doc.set_attribute(target, "style", "font-size: 13px; --ink: rgb(9, 8, 7);");
                    } else {
                        doc.remove_attribute(target, "style");
                    }
                }
                5 => {
                    let child = doc.create_element("span", Namespace::Html, vec![]);
                    doc.set_attribute(child, "class", "extra");
                    doc.append_child(target, child);
                    extras.push(child);
                }
                6 => {
                    if let Some(child) = extras.pop() {
                        doc.detach(child);
                    }
                }
                7 => {
                    let marker = doc.create_element("div", Namespace::Html, vec![]);
                    doc.set_attribute(marker, "class", "card marker");
                    let anchor = cards[(roll >> 8) % cards.len()];
                    doc.insert_before(root, marker, Some(anchor));
                    extras.push(marker);
                }
                8 => {
                    state.hovered.clear();
                    if roll & 0x100 != 0 {
                        state.hovered.insert(target);
                    }
                }
                9 | 10 => {
                    let flag = flags[(roll >> 8) % flags.len()];
                    doc.set_attribute(
                        flag,
                        "class",
                        if roll & 0x100 != 0 { "flag on" } else { "flag" },
                    );
                }
                _ => {
                    doc.set_attribute(target, "id", &format!("x{step}"));
                }
            }
            let styles = cache.compute(&doc, &sheets, vp, &state);
            assert_exact(&doc, &sheets, vp, &state, &styles, &format!("random step {step}"));
        }
    }

    /// Appending a stylesheet only invalidates entries matched by the added
    /// rules; a non-matching sheet keeps the whole cascade cached and a
    /// matching one approaches a cold cascade exactly.
    #[test]
    fn appended_sheets_invalidate_only_matched_entries_and_match_full_cascade() {
        let mut html = String::from("<!doctype html><html><body><main id='r'>");
        for i in 0..48 {
            html.push_str(&format!(
                "<div class='card' id='c{i}'><span class='name'>n{i}</span></div>"
            ));
        }
        html.push_str("</main></body></html>");
        let doc = parse_html(&html);
        let s1 = Rc::new(parse_stylesheet(
            ".card { color: rgb(10, 10, 10); } .name { font-weight: 700; }",
        ));
        let mut sheets = vec![Rc::clone(&s1)];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let initial = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &initial, "initial");

        // An appended sheet whose selectors match nothing keeps all cached styles.
        let s2 = Rc::new(parse_stylesheet(".absent-rule-xyz { color: rgb(1, 2, 3); }"));
        sheets.push(Rc::clone(&s2));
        let same = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &same, "non-matching sheet append");
        assert_eq!(
            cache.fresh_nodes().len(),
            0,
            "an unmatched appended sheet must not recompute any entry"
        );

        // A matching appended sheet refreshes only its matched subtree.
        let s3 = Rc::new(parse_stylesheet(
            "#c7 { color: rgb(200, 20, 20); } #c7 .name { letter-spacing: 1px; }",
        ));
        sheets.push(Rc::clone(&s3));
        let after = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &after, "matching sheet append");
        assert!(
            cache.fresh_nodes().len() <= 4,
            "only the matched card and its name should recompute, got {}",
            cache.fresh_nodes().len()
        );

        // Replacing an earlier sheet (not an append) still matches a cold cascade.
        sheets[0] = Rc::new(parse_stylesheet(".card { color: rgb(30, 40, 50); }"));
        let replaced = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &replaced, "replaced sheet");
    }

    /// Hidden subtrees stay pruned even when `:has()` is active, while a
    /// mutation inside the hidden subtree still flips the visible anchor's
    /// relation bit and recomputes exactly.
    #[test]
    fn hidden_subtree_pruning_keeps_relational_anchors_exact() {
        let mut doc = parse_html(
            "<!doctype html><html><body>\
             <div id='box' class='box'>\
               <div id='hide' style='display:none'><span id='flag' class='flag'>x</span></div>\
               <p id='other'>o</p>\
             </div></body></html>",
        );
        let flag = doc.get_element_by_id("flag").unwrap();
        let box_id = doc.get_element_by_id("box").unwrap();
        let sheet = Rc::new(parse_stylesheet(
            ".box:has(.flag) { width: 10px; }\
             .box:has(.flag.on) { color: rgb(200, 5, 5); }\
             .box:has(.flag.on) > p { font-weight: 700; }",
        ));
        let sheets = [Rc::clone(&sheet)];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let first = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &first, "hidden init");
        assert_eq!(cache.nodes.entries.len(), first.len(), "hidden descendants must stay pruned");
        assert_eq!(first[&box_id].width, LengthVal::Px(10.0));
        assert!(!first.contains_key(&flag));

        doc.set_attribute(flag, "class", "flag on");
        let second = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &second, "hidden relation flip");
        assert_eq!(second[&box_id].color, crate::CssColor::rgb(200, 5, 5));
        assert_eq!(
            second[&doc.get_element_by_id("other").unwrap()].font_weight,
            700
        );
        assert_eq!(cache.nodes.entries.len(), second.len());
        assert!(!second.contains_key(&flag));

        doc.set_attribute(flag, "class", "flag");
        let third = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &third, "hidden relation restore");
        assert_eq!(third[&box_id].width, LengthVal::Px(10.0));
        assert_eq!(cache.nodes.entries.len(), third.len());
    }

    /// `:has()` with sibling-leading arguments invalidates previous siblings
    /// for structural edits; ordinary attribute edits stay on the delta path
    /// when no relation flips and fall back exactly when one does.
    #[test]
    fn relational_delta_and_sibling_has_match_full_cascade() {
        let mut doc = parse_html(
            "<!doctype html><html><body><div id='list'>\
             <div class='row' id='r0'><span class='dot'></span></div>\
             <div class='row' id='r1'><span class='dot'></span></div>\
             <div class='row last' id='r2'><span class='dot'></span></div>\
             </div></body></html>",
        );
        let sheet = Rc::new(parse_stylesheet(
            ".row { color: rgb(10, 10, 10); }\
             .row:has(+ .row.hi) { color: rgb(20, 120, 20); }\
             .row.hi:has(~ .row.last) { width: 33px; }\
             .row + .row .dot { background: rgb(5, 6, 7); }\
             .row:nth-child(2n) { height: 14px; }",
        ));
        let sheets = [Rc::clone(&sheet)];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let r0 = doc.get_element_by_id("r0").unwrap();
        let r1 = doc.get_element_by_id("r1").unwrap();
        let r2 = doc.get_element_by_id("r2").unwrap();
        let list = doc.get_element_by_id("list").unwrap();
        assert_exact(&doc, &sheets, vp, &state, &cache.compute(&doc, &sheets, vp, &state), "rel init");
        // Stable attribute edit: sibling-leading `:has()` relations don't flip.
        doc.set_attribute(r1, "title", "t");
        let s1 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s1, "rel stable attr");
        // Flipping a relation must still be exact (fallback allowed).
        doc.set_attribute(r1, "class", "row hi");
        let s2 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s2, "rel sibling flip");
        assert_eq!(s2[&r0].color, crate::CssColor::rgb(20, 120, 20));
        assert_eq!(s2[&r1].width, LengthVal::Px(33.0));
        // Structural insertion shifts siblings and preceding `:has(+ ...)`.
        let extra = doc.create_element("div", Namespace::Html, vec![]);
        doc.set_attribute(extra, "class", "row last");
        doc.insert_before(list, extra, Some(r2));
        let s3 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s3, "rel insert sibling");
        // Remove the middle row; surviving sibling state must match cold cascade.
        doc.detach(r1);
        let s4 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s4, "rel remove sibling");
    }

    /// Nested sibling combinators and nested complex selectors inside `:has()`
    /// depend on anchors outside the changed node's ancestor chain; attribute
    /// edits must still recompute the anchor exactly.
    #[test]
    fn nested_relational_arguments_match_full_cascade() {
        let mut doc = parse_html(
            "<!doctype html><html><body>\
             <div id='wrap'><span id='marker' class='x'></span>\
               <div id='card' class='card'><i id='child' class='child'></i></div></div>\
             <div id='theme_wrap' class='theme'>\
               <div id='theme_box' class='box'><span id='theme_target' class='target'></span></div>\
             </div></body></html>",
        );
        let sheet = Rc::new(parse_stylesheet(
            ".card:has(> :is(.marker + .card > .child)) { color: rgb(200, 5, 5); }\
             .box:has(> :is(.theme .target)) { width: 41px; }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let marker = doc.get_element_by_id("marker").unwrap();
        let card = doc.get_element_by_id("card").unwrap();
        let theme_wrap = doc.get_element_by_id("theme_wrap").unwrap();
        let theme_box = doc.get_element_by_id("theme_box").unwrap();

        let s0 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s0, "nested relation init");
        assert_ne!(s0[&card].color, crate::CssColor::rgb(200, 5, 5));
        assert_eq!(s0[&theme_box].width, LengthVal::Px(41.0));

        doc.set_attribute(marker, "class", "marker");
        let s1 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s1, "nested sibling marker toggle");
        assert_eq!(s1[&card].color, crate::CssColor::rgb(200, 5, 5));

        doc.set_attribute(theme_wrap, "class", "plain");
        let s2 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s2, "nested ancestor theme toggle");
        assert_ne!(s2[&theme_box].width, LengthVal::Px(41.0));

        doc.set_attribute(marker, "class", "x");
        let s3 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s3, "nested sibling marker restore");
        assert_ne!(s3[&card].color, crate::CssColor::rgb(200, 5, 5));
    }

    /// A relation flip during a large variable-delta candidate must not be
    /// hidden by the already-refreshed cached relation bits in `prepare`.
    #[test]
    fn variable_delta_refuses_when_relation_flips_with_many_items() {
        let mut html = String::from(
            "<!doctype html><html><body class='page'>\
             <div id='box' class='box'><span id='flag' class='flag'></span>\
             <span id='used' class='used'>u</span></div>",
        );
        for i in 0..620 {
            html.push_str(&format!("<div class='item' id='i{i}'><i>p{i}</i></div>"));
        }
        html.push_str("</body></html>");
        let mut doc = parse_html(&html);
        let sheet = Rc::new(parse_stylesheet(
            ":root { --ink: rgb(1, 2, 3); }\
             body.theme { --ink: rgb(7, 8, 9); }\
             .item { color: var(--ink); }\
             .box:has(.flag.on) { color: rgb(200, 5, 5); }\
             .box:has(.flag.on) .used { font-weight: 700; }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let body = doc.body().unwrap();
        let box_id = doc.get_element_by_id("box").unwrap();
        let used = doc.get_element_by_id("used").unwrap();
        assert_exact(
            &doc,
            &sheets,
            vp,
            &state,
            &cache.compute(&doc, &sheets, vp, &state),
            "relation flip init",
        );
        assert_ne!(
            cache.nodes.get(box_id).unwrap().color,
            crate::CssColor::rgb(200, 5, 5)
        );

        doc.set_attribute(body, "class", "page theme");
        let flag = doc.get_element_by_id("flag").unwrap();
        doc.set_attribute(flag, "class", "flag on");
        let after = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &after, "relation flip with many items");
        assert_eq!(after[&box_id].color, crate::CssColor::rgb(200, 5, 5));
        assert_eq!(after[&used].font_weight, 700);
    }

    /// `.a + .b` (and descendant subjects of a following sibling) must
    /// recompute on the large variable-delta path instead of cloning stale
    /// sibling styles.
    #[test]
    fn variable_delta_recomputes_sibling_subjects_with_many_items() {
        let mut html = String::from(
            "<!doctype html><html><body class='page'>\
             <div id='pair'><span id='a' class='x'>a</span>\
             <span id='b' class='b'><i id='c' class='child'></i>b</span></div>\
             <div id='trap' style='display:none'><span id='trap_leaf'>x</span></div>",
        );
        for i in 0..620 {
            html.push_str(&format!("<div class='item' id='i{i}'><i>p{i}</i></div>"));
        }
        html.push_str("</body></html>");
        let mut doc = parse_html(&html);
        let sheet = Rc::new(parse_stylesheet(
            ":root { --ink: rgb(1, 2, 3); }\
             body.theme { --ink: rgb(7, 8, 9); }\
             .item { color: rgb(20, 20, 20); }\
             .a + .b { color: rgb(200, 5, 5); }\
             .a + .b .child { background-color: rgb(9, 120, 9); }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let body = doc.body().unwrap();
        let a = doc.get_element_by_id("a").unwrap();
        let b = doc.get_element_by_id("b").unwrap();
        let c = doc.get_element_by_id("c").unwrap();
        let initial = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &initial, "sibling delta init");
        assert_ne!(initial[&b].color, crate::CssColor::rgb(200, 5, 5));

        doc.set_attribute(body, "class", "page theme");
        doc.set_attribute(a, "class", "a");
        // The mutation inside the pruned hidden subtree makes the
        // attribute-only fast path refuse; the large variable-delta path must
        // still resolve the sibling subjects exactly.
        let trap_leaf = doc.get_element_by_id("trap_leaf").unwrap();
        doc.set_attribute(trap_leaf, "title", "t");
        let after = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &after, "sibling delta with many items");
        assert_eq!(after[&b].color, crate::CssColor::rgb(200, 5, 5));
        assert_eq!(after[&c].background_color, crate::CssColor::rgb(9, 120, 9));
        assert!(
            cache.last_recomputed() < after.len() / 2,
            "sibling subjects must stay on the variable-delta path, got {}",
            cache.last_recomputed()
        );
    }

    /// A hidden SVG subtree styles only its SVG resource paths; a regular
    /// sibling must not create a style-less Entry and break `entries.len()`.
    #[test]
    fn hidden_svg_sibling_stays_out_of_entries() {
        let mut doc = parse_html(
            "<!doctype html><html><body>\
             <div id='hide' style='display:none'>\
               <svg id='sp'><defs><path id='p' d='M0 0'/></defs></svg>\
               <span id='ordinary'>o</span>\
             </div>\
             <div id='vis' class='card'>v</div></body></html>",
        );
        let sheet = Rc::new(parse_stylesheet(
            "#p { fill: rgb(1, 2, 3); }\
             .card { color: rgb(10, 20, 30); }\
             .card.hot { color: rgb(80, 90, 100); }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let hide = doc.get_element_by_id("hide").unwrap();
        let vis = doc.get_element_by_id("vis").unwrap();
        let ordinary = doc.get_element_by_id("ordinary").unwrap();
        let first = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &first, "hidden svg init");
        assert_eq!(cache.nodes.entries.len(), first.len());
        assert!(!first.contains_key(&ordinary));
        assert_eq!(cache.nodes.entries[&hide].svg_descendants, Some(true));

        doc.set_attribute(vis, "class", "card hot");
        let second = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &second, "hidden svg after mutation");
        assert_eq!(cache.nodes.entries.len(), second.len());
        assert!(!cache.nodes.entries.contains_key(&ordinary));
        assert_eq!(second[&vis].color, crate::CssColor::rgb(80, 90, 100));
    }

    /// Appending a stylesheet while container sizes changed in the same
    /// compute must keep the container invalidation instead of clearing it.
    #[test]
    fn appended_sheet_keeps_pending_container_size_invalidation() {
        let doc = parse_html(
            "<!doctype html><html><body>\
             <div id='c1'><span id='k1' class='inner'>A</span></div></body></html>",
        );
        let c1 = doc.get_element_by_id("c1").unwrap();
        let k1 = doc.get_element_by_id("k1").unwrap();
        let s1 = Rc::new(parse_stylesheet(
            "#c1 { container-type: inline-size; }\
             .inner { color: rgb(10, 20, 30); }\
             @container (min-width: 300px) { .inner { color: rgb(220, 30, 40); } }",
        ));
        let mut sheets = vec![Rc::clone(&s1)];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let mut sizes = crate::container::Sizes::new();
        sizes.insert(c1, (200.0, 100.0));
        assert!(cache.update_sizes(sizes.clone()));
        let initial = cache.compute(&doc, &sheets, vp, &state);
        assert_exact_with_sizes(
            &doc,
            &sheets,
            vp,
            &state,
            &sizes,
            &initial,
            "container init",
        );
        assert_eq!(initial[&k1].color, crate::CssColor::rgb(10, 20, 30));

        sizes.insert(c1, (420.0, 100.0));
        assert!(cache.update_sizes(sizes.clone()));
        sheets.push(Rc::new(parse_stylesheet(
            ".absent-rule-xyz { color: rgb(1, 2, 3); }",
        )));
        let after = cache.compute(&doc, &sheets, vp, &state);
        assert_exact_with_sizes(
            &doc,
            &sheets,
            vp,
            &state,
            &sizes,
            &after,
            "container resize + appended sheet",
        );
        assert_eq!(after[&k1].color, crate::CssColor::rgb(220, 30, 40));
    }

    /// A sheet that reveals a previously pruned `display: none` subtree must
    /// materialize descendant entries; hiding it again must drop them.
    #[test]
    fn appended_sheet_reveals_display_none_subtree_materializing_entries() {
        let doc = parse_html(
            "<!doctype html><html><body>\
             <div id='panel' class='panel'><span id='inside' class='inside'>i</span></div>\
             <div id='vis' class='card'>v</div></body></html>",
        );
        let inside = doc.get_element_by_id("inside").unwrap();
        let s1 = Rc::new(parse_stylesheet(
            ".panel { display: none; }\
             .panel .inside { color: rgb(1, 2, 3); }\
             .card { color: rgb(10, 10, 10); }",
        ));
        let mut sheets = vec![Rc::clone(&s1)];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let before = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &before, "reveal init");
        assert!(!before.contains_key(&inside));
        assert_eq!(cache.nodes.entries.len(), before.len());

        sheets.push(Rc::new(parse_stylesheet(".panel { display: block; }")));
        let revealed = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &revealed, "reveal by appended sheet");
        assert_eq!(revealed[&inside].color, crate::CssColor::rgb(1, 2, 3));
        assert_eq!(cache.nodes.entries.len(), revealed.len());
        let again = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &again, "reveal stable second pass");
        assert_eq!(cache.nodes.entries.len(), again.len());

        sheets.push(Rc::new(parse_stylesheet(".panel { display: none; }")));
        let hidden = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &hidden, "re-hide by appended sheet");
        assert!(!hidden.contains_key(&inside));
        assert_eq!(cache.nodes.entries.len(), hidden.len());
    }

    /// Appended sheets with universal/html/body/pseudo-element/media/import
    /// rules, followed by reorder and removal, stay exact.
    #[test]
    fn appended_sheet_edge_selectors_and_sheet_reordering_match_full_cascade() {
        let doc = parse_html(
            "<!doctype html><html><body class='page'><main id='r'>\
             <div class='card' id='c0'>a</div><div class='card' id='c1'>b</div>\
             </main></body></html>",
        );
        let s1 = Rc::new(parse_stylesheet(".card { color: rgb(10, 10, 10); }"));
        let mut sheets = vec![Rc::clone(&s1)];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        assert_exact(
            &doc,
            &sheets,
            vp,
            &state,
            &cache.compute(&doc, &sheets, vp, &state),
            "edge init",
        );

        let s2 = Rc::new(parse_stylesheet(
            r#"@import url("theme.css");
            * { letter-spacing: 1px; }
            html { font-size: 17px; }
            body { color: rgb(20, 30, 40); }
            .card::before { content: "x"; color: rgb(1, 2, 3); }
            @media (min-width: 1px) { .card { font-weight: 600; } }
            @container (min-width: 1px) { .card { height: 44px; } }"#,
        ));
        sheets.push(Rc::clone(&s2));
        let after = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &after, "edge append");

        let s3 = Rc::new(parse_stylesheet(".card { width: 31px; }"));
        sheets.push(Rc::clone(&s3));
        let multi = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &multi, "multiple appended sheets");

        sheets.swap(0, 1);
        let reordered = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &reordered, "reordered sheets");

        sheets.remove(1);
        let removed = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &removed, "removed sheet");
    }

    /// A single-compound `:has()` argument testing `:lang()` / `:dir()` looks
    /// at ancestor attributes outside the changed node's path; the
    /// attribute-only fast path must not clone a stale anchor style.
    #[test]
    fn relational_lang_and_dir_arguments_fall_back_for_attribute_only_edits() {
        let mut doc = parse_html(
            "<!doctype html><html><body>\
             <div id='wrap'><div id='box' class='box'>\
               <span id='label' class='label'>x</span></div></div>\
             <div id='dir_wrap'><div id='dir_box' class='dirbox'>\
               <span id='dir_label' class='dirlabel'>x</span></div></div>\
             </body></html>",
        );
        let sheet = Rc::new(parse_stylesheet(
            ".box:has(.label:lang(fr)) { color: rgb(200, 5, 5); }\
             .dirbox:has(.dirlabel:dir(rtl)) { width: 43px; }\
             .dirbox:has(.dirlabel:dir(ltr)) { height: 29px; }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let wrap = doc.get_element_by_id("wrap").unwrap();
        let box_id = doc.get_element_by_id("box").unwrap();
        let dir_wrap = doc.get_element_by_id("dir_wrap").unwrap();
        let dir_box = doc.get_element_by_id("dir_box").unwrap();

        let s0 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s0, "lang/dir init");
        assert_ne!(s0[&box_id].color, crate::CssColor::rgb(200, 5, 5));
        assert_eq!(s0[&dir_box].height, LengthVal::Px(29.0));

        // Attribute-only edit on an ancestor: `:has(.label:lang(fr))`.
        doc.set_attribute(wrap, "lang", "fr");
        let s1 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s1, "lang ancestor attribute");
        assert_eq!(s1[&box_id].color, crate::CssColor::rgb(200, 5, 5));

        // Remove the attribute again.
        doc.remove_attribute(wrap, "lang");
        let s2 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s2, "lang ancestor restore");
        assert_ne!(s2[&box_id].color, crate::CssColor::rgb(200, 5, 5));

        // `:dir()` via ancestor `dir` attribute (including `dir=auto`).
        doc.set_attribute(dir_wrap, "dir", "rtl");
        let s3 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s3, "dir ancestor rtl");
        assert_eq!(s3[&dir_box].width, LengthVal::Px(43.0));
        assert_ne!(s3[&dir_box].height, LengthVal::Px(29.0));

        doc.set_attribute(dir_wrap, "dir", "auto");
        let s4 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s4, "dir ancestor auto");
        let s5 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s5, "dir ancestor auto stable");
    }

    /// Appending a sheet that introduces `:has()` refreshes cached relation
    /// bits of existing anchors, so a later DOM mutation invalidates them.
    #[test]
    fn appended_has_sheet_refreshes_cached_relation_bits() {
        let mut doc = parse_html(
            "<!doctype html><html><body>\
             <div id='box' class='box'><span id='flag' class='flag'></span></div>\
             <div id='other'>o</div></body></html>",
        );
        let s1 = Rc::new(parse_stylesheet(".box { color: rgb(10, 10, 10); }"));
        let mut sheets = vec![Rc::clone(&s1)];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let box_id = doc.get_element_by_id("box").unwrap();
        let initial = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &initial, "append-has init");

        let s2 = Rc::new(parse_stylesheet(
            ".box:has(.flag.on) { color: rgb(200, 5, 5); }",
        ));
        sheets.push(Rc::clone(&s2));
        let appended = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &appended, "append-has sheet");
        assert_eq!(appended[&box_id].color, crate::CssColor::rgb(10, 10, 10));

        doc.set_attribute(doc.get_element_by_id("flag").unwrap(), "class", "flag on");
        let flipped = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &flipped, "append-has flip mutation");
        assert_eq!(flipped[&box_id].color, crate::CssColor::rgb(200, 5, 5));

        doc.set_attribute(doc.get_element_by_id("flag").unwrap(), "class", "flag");
        let restored = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &restored, "append-has restore mutation");
        assert_eq!(restored[&box_id].color, crate::CssColor::rgb(10, 10, 10));
    }

    /// `sibling-index()` declared in an inherited custom property must
    /// invalidate its consumers even when they do not match the declaring
    /// rule's selector.
    #[test]
    fn inherited_positional_custom_property_invalidates_consumers() {
        let mut doc = parse_html(
            "<!doctype html><html><body><ul id=list><i id=a></i></ul></body></html>",
        );
        let sheet = Rc::new(parse_stylesheet(
            "#list { --row: sibling-index(); }\
             i { grid-row-start: var(--row); }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let list = doc.get_element_by_id("list").unwrap();
        let a = doc.get_element_by_id("a").unwrap();
        let initial = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &initial, "inherited positional init");
        assert_eq!(initial[&a].grid_row.start, crate::GridLine::Line(1, None));

        let mid = doc.create_element("i", Namespace::Html, vec![]);
        doc.insert_before(list, mid, Some(a));
        let after = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &after, "inherited positional insert");
        assert_eq!(
            after[&a].grid_row.start,
            crate::GridLine::Line(2, None),
            "consumer of the inherited custom property must track its new sibling index"
        );
        assert_eq!(after[&mid].grid_row.start, crate::GridLine::Line(1, None));
    }

    /// A DOM mutation that flips an existing `:has()` relation and an appended
    /// sheet in the same compute must not lose the flip when reindex refreshes
    /// cached relation bits.
    #[test]
    fn appended_sheet_keeps_pending_relation_flip() {
        let mut doc = parse_html(
            "<!doctype html><html><body>\
             <div id='card' class='card'><span id='flag' class='flag'></span></div>\
             <div id='never' class='never'>n</div></body></html>",
        );
        let s1 = Rc::new(parse_stylesheet(".card:has(.active) { color: rgb(200, 5, 5); }"));
        let mut sheets = vec![Rc::clone(&s1)];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let card = doc.get_element_by_id("card").unwrap();
        let flag = doc.get_element_by_id("flag").unwrap();
        let initial = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &initial, "pending relation init");
        assert_ne!(initial[&card].color, crate::CssColor::rgb(200, 5, 5));

        doc.set_attribute(flag, "class", "flag active");
        sheets.push(Rc::new(parse_stylesheet(
            ".never:has(.nothing) { width: 20px; }",
        )));
        let after = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &after, "relation flip + appended sheet");
        assert_eq!(
            after[&card].color,
            crate::CssColor::rgb(200, 5, 5),
            "relation flip from the DOM must survive the append reindex"
        );
    }

    /// A pruned `display: none` container that gains an SVG resource through a
    /// subtree mutation must drop its cached no-SVG marker and be rescanned.
    #[test]
    fn hidden_no_svg_container_rescans_after_svg_insertion() {
        let mut doc = parse_html(
            "<!doctype html><html><body>\
             <div id='hide' style='display:none'><span id='text'>hello</span></div>\
             </body></html>",
        );
        let sheet = Rc::new(parse_stylesheet(
            "body:has(.never) { color: rgb(200, 5, 5); }\
             path { fill: rgb(9, 8, 7); }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let hide = doc.get_element_by_id("hide").unwrap();
        let initial = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &initial, "hidden no-svg init");
        assert_eq!(cache.nodes.entries[&hide].svg_descendants, Some(false));

        let svg = doc.create_element("svg", Namespace::Svg, vec![]);
        let path = doc.create_element("path", Namespace::Svg, vec![]);
        doc.append_child(svg, path);
        doc.append_child(hide, svg);
        let after = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &after, "hidden svg insertion");
        assert!(
            after.contains_key(&path),
            "inserted SVG resource path must be styled by the full cascade"
        );
        assert_eq!(cache.nodes.entries[&hide].svg_descendants, Some(true));
        assert_eq!(cache.nodes.entries.len(), after.len());
    }

    /// A hidden container whose styled children are only SVG resources must
    /// still observe insertions of ordinary siblings: `svg:nth-child(2)` flips
    /// when an unrelated `<span>` is inserted before the retained SVG path.
    #[test]
    fn hidden_svg_container_tracks_ordinary_sibling_insertions() {
        let mut doc = parse_html(
            "<!doctype html><html><body>\
             <div id='hide' style='display:none'><svg id='s'><path id='p' d='M0 0'/></svg></div>\
             </body></html>",
        );
        let sheet = Rc::new(parse_stylesheet("svg:nth-child(2) { color: rgb(200, 5, 5); }"));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let hide = doc.get_element_by_id("hide").unwrap();
        let svg = doc.get_element_by_id("s").unwrap();
        let initial = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &initial, "hidden sibling init");
        assert_eq!(cache.nodes.entries[&hide].svg_descendants, Some(true));
        assert_ne!(
            initial[&svg].color,
            crate::CssColor::rgb(200, 5, 5),
            "first child SVG must not match :nth-child(2)"
        );

        let span = doc.create_element("span", Namespace::Html, vec![]);
        doc.insert_before(hide, span, Some(svg));
        let after = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &after, "hidden sibling insert");
        assert_eq!(
            after[&svg].color,
            crate::CssColor::rgb(200, 5, 5),
            "retained SVG path must pick up :nth-child(2) after an ordinary sibling insertion"
        );
        assert_eq!(cache.nodes.entries.len(), after.len());

        doc.detach(span);
        let removed = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &removed, "hidden sibling removal");
        assert_ne!(
            removed[&svg].color,
            crate::CssColor::rgb(200, 5, 5),
            "retained SVG path must drop :nth-child(2) after the ordinary sibling is removed"
        );
        assert_eq!(cache.nodes.entries.len(), removed.len());
    }

    /// Removing the last ordinary child (or the SVG child itself) of a hidden
    /// container equalizes `hidden_children` with its styled subset again;
    /// the next attribute-only delta must not mistake the stale complete list
    /// for unchanged children.
    #[test]
    fn hidden_svg_container_tracks_child_removals() {
        let mut doc = parse_html(
            "<!doctype html><html><body>\
             <div id='hide' style='display:none'>\
               <span id='lead'>l</span><span id='second'>s</span>\
               <svg id='s'><path id='p' d='M0 0'/></svg>\
             </div>\
             <div id='vis' class='card'>v</div></body></html>",
        );
        let sheet = Rc::new(parse_stylesheet(
            "svg:nth-child(3) { color: rgb(200, 5, 5); }\
             .card { color: rgb(10, 20, 30); }\
             .card.hot { color: rgb(80, 90, 100); }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let hide = doc.get_element_by_id("hide").unwrap();
        let lead = doc.get_element_by_id("lead").unwrap();
        let second = doc.get_element_by_id("second").unwrap();
        let svg = doc.get_element_by_id("s").unwrap();
        let vis = doc.get_element_by_id("vis").unwrap();
        let initial = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &initial, "child removals init");
        assert_eq!(initial[&svg].color, crate::CssColor::rgb(200, 5, 5));
        assert_eq!(cache.nodes.entries.len(), initial.len());

        // Removing the last ordinary child brings the SVG to position 2 and
        // must flip `svg:nth-child(3)` even through the attribute delta gate.
        doc.detach(second);
        let after_remove = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(
            &doc,
            &sheets,
            vp,
            &state,
            &after_remove,
            "child removals second removed",
        );
        assert_ne!(
            after_remove[&svg].color,
            crate::CssColor::rgb(200, 5, 5),
            "SVG must drop :nth-child(3) after the last ordinary sibling is removed"
        );
        assert_eq!(cache.nodes.entries.len(), after_remove.len());

        // Removing the remaining ordinary sibling makes `hidden_children`
        // equal to the styled subset; a later unrelated attribute change
        // must keep the complete-list tracking exact.
        doc.detach(lead);
        let single_child = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(
            &doc,
            &sheets,
            vp,
            &state,
            &single_child,
            "child removals lead removed",
        );
        assert_eq!(cache.nodes.entries.len(), single_child.len());
        assert_eq!(cache.nodes.entries[&hide].hidden_children.len(), 1);

        doc.set_attribute(vis, "class", "card hot");
        let after_mutation = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(
            &doc,
            &sheets,
            vp,
            &state,
            &after_mutation,
            "child removals visible mutation",
        );
        assert_eq!(after_mutation[&vis].color, crate::CssColor::rgb(80, 90, 100));

        // Removing the SVG child itself leaves the hidden container without
        // styled descendants; entries must stay aligned with the cascade.
        doc.detach(svg);
        let removed = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &removed, "child removals svg removed");
        assert!(!removed.contains_key(&svg));
        assert_eq!(cache.nodes.entries.len(), removed.len());
        assert_eq!(cache.nodes.entries[&hide].svg_descendants, Some(false));
    }

    /// Assigning a class to an ordinary (non-SVG) sibling inside a hidden
    /// container must restyle a retained SVG path matched through `+`: the
    /// pruned sibling has no `Entry`, so its attribute snapshot on the
    /// container is the only place the change is observed.
    #[test]
    fn hidden_svg_container_tracks_pruned_sibling_class_changes() {
        let mut doc = parse_html(
            "<!doctype html><html><body>\
             <div id='hide' style='display:none'>\
               <span id='lead'></span><svg id='s'><path id='p' d='M0 0'/></svg>\
             </div>\
             <div id='vis' class='card'>v</div></body></html>",
        );
        let sheet = Rc::new(parse_stylesheet(
            ".active + svg { color: rgb(200, 5, 5); }\
             .card { color: rgb(10, 20, 30); }\
             .card.hot { color: rgb(80, 90, 100); }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let lead = doc.get_element_by_id("lead").unwrap();
        let svg = doc.get_element_by_id("s").unwrap();
        let initial = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &initial, "pruned sibling class init");
        assert_ne!(
            initial[&svg].color,
            crate::CssColor::rgb(200, 5, 5),
            "first-child SVG must not match `.active + svg` before the class is set"
        );
        assert_eq!(cache.nodes.entries.len(), initial.len());

        doc.set_attribute(lead, "class", "active");
        assert!(
            cache.node_style_stale(&doc, svg, &state),
            "pruned sibling mutation must make the retained SVG path stale"
        );
        let after = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(
            &doc,
            &sheets,
            vp,
            &state,
            &after,
            "pruned sibling class mutation",
        );
        assert_eq!(
            after[&svg].color,
            crate::CssColor::rgb(200, 5, 5),
            "retained SVG path must pick up `.active + svg` after the pruned span gains the class"
        );
        assert_eq!(cache.nodes.entries.len(), after.len());
        assert!(
            cache.fresh_nodes().contains(&svg),
            "the retained SVG must be recomputed after the pruned sibling mutation"
        );

        doc.remove_attribute(lead, "class");
        let restored = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(
            &doc,
            &sheets,
            vp,
            &state,
            &restored,
            "pruned sibling class removal",
        );
        assert_ne!(
            restored[&svg].color,
            crate::CssColor::rgb(200, 5, 5),
            "retained SVG path must drop `.active + svg` when the pruned span loses the class"
        );
    }

    /// A `style` attribute change (layout-marked, not class) on a pruned
    /// sibling must also invalidate the retained SVG path through `+`.
    #[test]
    fn hidden_svg_container_tracks_pruned_sibling_style_attribute_changes() {
        let mut doc = parse_html(
            "<!doctype html><html><body>\
             <div id='hide' style='display:none'>\
               <span id='lead'></span><svg id='s'><path id='p' d='M0 0'/></svg>\
             </div></body></html>",
        );
        let sheet = Rc::new(parse_stylesheet(
            "span[style] + svg { color: rgb(200, 5, 5); }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let lead = doc.get_element_by_id("lead").unwrap();
        let svg = doc.get_element_by_id("s").unwrap();
        let initial = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(
            &doc,
            &sheets,
            vp,
            &state,
            &initial,
            "pruned sibling style attr init",
        );
        assert_ne!(initial[&svg].color, crate::CssColor::rgb(200, 5, 5));

        doc.set_attribute(lead, "style", "color: rgb(1, 2, 3)");
        let after = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(
            &doc,
            &sheets,
            vp,
            &state,
            &after,
            "pruned sibling style attr mutation",
        );
        assert_eq!(
            after[&svg].color,
            crate::CssColor::rgb(200, 5, 5),
            "style attribute on the pruned sibling must restyle `.active`-like `[style] + svg`"
        );
        assert_eq!(cache.nodes.entries.len(), after.len());

        doc.remove_attribute(lead, "style");
        let restored = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(
            &doc,
            &sheets,
            vp,
            &state,
            &restored,
            "pruned sibling style attr removal",
        );
        assert_ne!(restored[&svg].color, crate::CssColor::rgb(200, 5, 5));
    }

    /// Subsequent-sibling (`~`) and relational (`:has(~ ...)`) selectors on a
    /// pruned sibling must restyle the retained SVG as well, and a text-node
    /// sibling change must still trigger `:empty`-based sibling invalidation.
    #[test]
    fn hidden_svg_container_tracks_pruned_sibling_subsequent_and_has() {
        let mut doc = parse_html(
            "<!doctype html><html><body>\
             <div id='hide_a' style='display:none'>\
               <span id='lead_a'>keep</span><svg id='s_a'><path id='p_a' d='M0 0'/></svg>\
             </div>\
             <div id='hide_b' style='display:none'>\
               <svg id='s_b'><path id='p_b' d='M0 0'/></svg><span id='after_b'></span>\
             </div>\
             <div id='hide_c' style='display:none'>\
               <span id='lead_c'>text</span><svg id='s_c'><path id='p_c' d='M0 0'/></svg>\
             </div></body></html>",
        );
        let sheet = Rc::new(parse_stylesheet(
            ".marked ~ svg { color: rgb(200, 5, 5); }\
             svg:has(~ .late) { color: rgb(10, 20, 30); }\
             span:empty + svg { color: rgb(30, 40, 50); }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let lead_a = doc.get_element_by_id("lead_a").unwrap();
        let s_a = doc.get_element_by_id("s_a").unwrap();
        let s_b = doc.get_element_by_id("s_b").unwrap();
        let after_b = doc.get_element_by_id("after_b").unwrap();
        let lead_c = doc.get_element_by_id("lead_c").unwrap();
        let s_c = doc.get_element_by_id("s_c").unwrap();
        let initial = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &initial, "subsequent/has init");
        assert_ne!(initial[&s_a].color, crate::CssColor::rgb(200, 5, 5));
        assert_ne!(initial[&s_b].color, crate::CssColor::rgb(10, 20, 30));
        assert_ne!(initial[&s_c].color, crate::CssColor::rgb(30, 40, 50));

        doc.set_attribute(lead_a, "class", "marked");
        doc.set_attribute(after_b, "class", "late");
        assert!(
            cache.node_style_stale(&doc, s_a, &state),
            "`+`/`~` LHS mutation on the pruned sibling must mark the SVG stale"
        );
        assert!(
            cache.node_style_stale(&doc, s_b, &state),
            "`:has(~ ...)` mutation on the following pruned sibling must mark the SVG stale"
        );
        let after_classes = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(
            &doc,
            &sheets,
            vp,
            &state,
            &after_classes,
            "subsequent/has class mutation",
        );
        assert_eq!(after_classes[&s_a].color, crate::CssColor::rgb(200, 5, 5));
        assert_eq!(after_classes[&s_b].color, crate::CssColor::rgb(10, 20, 30));
        assert_eq!(cache.nodes.entries.len(), after_classes.len());

        // Emptying the pruned span's text changes `:empty`, which is part of
        // the `+` left-hand compound; the subtree stamp catches it.
        doc.set_text_content(lead_c, "");
        let after_text = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(
            &doc,
            &sheets,
            vp,
            &state,
            &after_text,
            "pruned sibling text emptying",
        );
        assert_eq!(
            after_text[&s_c].color,
            crate::CssColor::rgb(30, 40, 50),
            "emptying the pruned span must activate span:empty + svg"
        );
        assert_eq!(cache.nodes.entries.len(), after_text.len());
    }

    /// Interaction-only changes (visited hrefs) can flip a visible ancestor's
    /// `:has()` relation through a pruned hidden subtree without any DOM
    /// mutation. The hidden container must propagate the interaction change
    /// so the visible card recomputes exactly like the full cascade.
    #[test]
    fn hidden_subtree_pruning_tracks_visited_interaction_changes() {
        let mut doc = parse_html(
            "<!doctype html><html><body>\
             <div id='card' class='card'>\
               <div id='hide' style='display:none'>\
                 <a id='link' href='visited'>x</a><span id='ord'>o</span>\
               </div>\
               <svg id='s'><path id='p' d='M0 0'/></svg>\
             </div>\
             <div id='other' class='other'>o</div></body></html>",
        );
        let sheet = Rc::new(parse_stylesheet(
            ".card { color: rgb(10, 20, 30); }\
             .card:has(a:visited) { color: rgb(200, 5, 5); }\
             .other { color: rgb(1, 2, 3); }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let mut state = InteractionState::default();
        let mut cache = StyleCache::default();
        let card = doc.get_element_by_id("card").unwrap();
        let link = doc.get_element_by_id("link").unwrap();
        let other = doc.get_element_by_id("other").unwrap();
        let initial = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &initial, "visited hidden init");
        assert_eq!(initial[&card].color, crate::CssColor::rgb(10, 20, 30));
        assert!(!initial.contains_key(&link));
        assert_eq!(cache.nodes.entries.len(), initial.len());

        // Adding the URL to visited_hrefs flips `.card:has(a:visited)` without
        // any DOM mutation; the card must recompute and stay exact.
        state.visited_hrefs.insert("visited".to_owned());
        assert!(
            cache.node_style_stale(&doc, card, &state),
            "visited_hrefs change must make the visible :has() anchor stale"
        );
        let visited = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &visited, "visited hidden add");
        assert_eq!(
            visited[&card].color,
            crate::CssColor::rgb(200, 5, 5),
            "visible ancestor :has(a:visited) must flip when visited_hrefs gains the href"
        );
        assert_eq!(visited[&other].color, crate::CssColor::rgb(1, 2, 3));
        assert_eq!(cache.nodes.entries.len(), visited.len());
        assert!(!visited.contains_key(&link));
        assert!(
            cache.fresh_nodes().contains(&card)
                && !cache.fresh_nodes().contains(&other)
                && cache.fresh_nodes().len() < visited.len(),
            "visited-only change must recompute the flipped ancestor, not unrelated nodes: fresh={:?} total={}",
            cache.fresh_nodes(),
            visited.len()
        );

        // Removing the href restores the unvisited match equally exactly.
        state.visited_hrefs.remove("visited");
        let restored = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &restored, "visited hidden remove");
        assert_eq!(restored[&card].color, crate::CssColor::rgb(10, 20, 30));
        assert_eq!(cache.nodes.entries.len(), restored.len());
    }

    /// A pruned sibling's own `:visited` state must also invalidate a
    /// retained sibling SVG path when `visited_hrefs` changes without a DOM
    /// mutation, and restore cleanly when the href is removed.
    #[test]
    fn hidden_subtree_pruning_tracks_pruned_visited_sibling_state() {
        let mut doc = parse_html(
            "<!doctype html><html><body>\
             <div id='hide' style='display:none'>\
               <a id='link' href='v2'></a><svg id='s'><path id='p' d='M0 0'/></svg>\
             </div></body></html>",
        );
        let sheet = Rc::new(parse_stylesheet(
            "a:visited + svg { color: rgb(7, 8, 9); }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let mut state = InteractionState::default();
        let mut cache = StyleCache::default();
        let link = doc.get_element_by_id("link").unwrap();
        let svg = doc.get_element_by_id("s").unwrap();
        let initial = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(
            &doc,
            &sheets,
            vp,
            &state,
            &initial,
            "pruned visited sibling init",
        );
        assert_ne!(initial[&svg].color, crate::CssColor::rgb(7, 8, 9));
        assert_eq!(cache.nodes.entries.len(), initial.len());
        assert!(!initial.contains_key(&link));

        state.visited_hrefs.insert("v2".to_owned());
        let visited = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(
            &doc,
            &sheets,
            vp,
            &state,
            &visited,
            "pruned visited sibling visited",
        );
        assert_eq!(
            visited[&svg].color,
            crate::CssColor::rgb(7, 8, 9),
            "pruned sibling becoming :visited must invalidate `a:visited + svg`"
        );
        assert_eq!(cache.nodes.entries.len(), visited.len());
        assert!(
            cache.fresh_nodes().contains(&svg),
            "retained SVG path must recompute after the pruned sibling flips :visited"
        );

        state.visited_hrefs.remove("v2");
        let restored = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(
            &doc,
            &sheets,
            vp,
            &state,
            &restored,
            "pruned visited sibling restored",
        );
        assert_ne!(
            restored[&svg].color,
            crate::CssColor::rgb(7, 8, 9),
            "pruned sibling losing :visited must restore the unvisited SVG style"
        );
        assert_eq!(cache.nodes.entries.len(), restored.len());
    }

    /// Hover/focus interaction changes on a pruned hidden element must flip
    /// both a visible ancestor's `:has(:hover/:focus)` relation and the
    /// retained sibling SVG paths (`span:hover + svg`).
    #[test]
    fn hidden_subtree_pruning_tracks_hover_and_focus_interactions() {
        let mut doc = parse_html(
            "<!doctype html><html><body>\
             <div id='card' class='card'>\
               <div id='hide' style='display:none'>\
                 <span id='flag' class='flag'></span>\
                 <svg id='s'><path id='p' d='M0 0'/></svg>\
               </div>\
             </div></body></html>",
        );
        let sheet = Rc::new(parse_stylesheet(
            ".card { color: rgb(10, 20, 30); }\
             .card:has(.flag:hover) { color: rgb(200, 5, 5); }\
             .card:has(.flag:focus) { width: 42px; }\
             .flag:hover + svg { color: rgb(30, 40, 50); }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let mut state = InteractionState::default();
        let mut cache = StyleCache::default();
        let card = doc.get_element_by_id("card").unwrap();
        let flag = doc.get_element_by_id("flag").unwrap();
        let svg = doc.get_element_by_id("s").unwrap();
        let initial = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &initial, "hover hidden init");
        assert_ne!(initial[&card].color, crate::CssColor::rgb(200, 5, 5));
        assert_eq!(initial[&card].width, LengthVal::Auto);
        assert_ne!(initial[&svg].color, crate::CssColor::rgb(30, 40, 50));
        assert_eq!(cache.nodes.entries.len(), initial.len());

        state.hovered.insert(flag);
        let hovered = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &hovered, "hover hidden hovered");
        assert_eq!(hovered[&card].color, crate::CssColor::rgb(200, 5, 5));
        assert_eq!(
            hovered[&svg].color,
            crate::CssColor::rgb(30, 40, 50),
            "hover on the pruned sibling must invalidate `.flag:hover + svg`"
        );
        assert_eq!(cache.nodes.entries.len(), hovered.len());
        assert!(!hovered.contains_key(&flag));
        assert!(
            cache.fresh_nodes().contains(&card)
                && cache.fresh_nodes().contains(&svg)
                && cache.fresh_nodes().len() < hovered.len(),
            "hover interaction must recompute the affected ancestor and SVG, not the document: fresh={:?} total={}",
            cache.fresh_nodes(),
            hovered.len()
        );

        state.hovered.remove(&flag);
        state.focused = Some(flag);
        let focused = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &focused, "hover hidden focused");
        assert_ne!(focused[&card].color, crate::CssColor::rgb(200, 5, 5));
        assert_eq!(focused[&card].width, LengthVal::Px(42.0));
        assert_ne!(
            focused[&svg].color,
            crate::CssColor::rgb(30, 40, 50),
            "unhovering the pruned sibling must clear `.flag:hover + svg`"
        );
        assert_eq!(cache.nodes.entries.len(), focused.len());

        state.focused = None;
        let cleared = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &cleared, "hover hidden cleared");
        assert_eq!(cleared[&card].width, LengthVal::Auto);
        assert_ne!(cleared[&card].color, crate::CssColor::rgb(200, 5, 5));
        assert_eq!(cache.nodes.entries.len(), cleared.len());
    }

    /// An appended sheet re-evaluates existing `:has()` bits: a DOM flip
    /// inside a pruned hidden subtree before the append must mark the visible
    /// anchor stale via `RelationBits::same_prefix`, even when the added
    /// sheet does not match that anchor.
    #[test]
    fn hidden_subtree_pruning_tracks_appended_sheet_relation_flip() {
        let mut doc = parse_html(
            "<!doctype html><html><body>\
             <div id='card' class='card'>\
               <div id='hide' style='display:none'>\
                 <a id='link' class='active' href='#x'>x</a>\
                 <span id='ord'>o</span>\
               </div>\
             </div>\
             <div id='other' class='other'>o</div></body></html>",
        );
        let s1 = Rc::new(parse_stylesheet(
            ".card { color: rgb(10, 20, 30); }\
             .card:has(.active) { color: rgb(200, 5, 5); }\
             .other { color: rgb(1, 2, 3); }",
        ));
        let mut sheets = vec![Rc::clone(&s1)];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let card = doc.get_element_by_id("card").unwrap();
        let link = doc.get_element_by_id("link").unwrap();
        let initial = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &initial, "append hidden relation init");
        assert_eq!(initial[&card].color, crate::CssColor::rgb(200, 5, 5));
        assert!(!cache.nodes.entries.contains_key(&link));

        // Drop the class inside the pruned subtree, then append a sheet whose
        // rule matches nothing. Reindex must notice the existing relation bit
        // flipped before it refreshes the cache, and recompute the card.
        doc.remove_attribute(link, "class");
        sheets.push(Rc::new(parse_stylesheet(
            ".never:has(.absent) { color: rgb(1, 2, 3); }",
        )));
        let after = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &after, "append hidden relation flip");
        assert_eq!(
            after[&card].color,
            crate::CssColor::rgb(10, 20, 30),
            "pruned-subtree :has flip before the append must survive reindex"
        );
        assert_eq!(cache.nodes.entries.len(), after.len());
        assert!(
            cache.fresh_nodes().contains(&card) && cache.fresh_nodes().len() < after.len(),
            "the flipped visible anchor must recompute after append: fresh={:?} total={}",
            cache.fresh_nodes(),
            after.len()
        );
        assert!(!cache.nodes.entries.contains_key(&link));
        assert!(!cache.nodes.entries.contains_key(&doc.get_element_by_id("ord").unwrap()));
    }

    #[test]
    fn incremental_delta_tracks_subject_pseudo_and_lang_dir_dependencies() {
        let mut html = String::from(
            "<!doctype html><html><body>\
             <div class='card' id='c0'><p id='p0'>x</p></div>",
        );
        for i in 1..120 {
            html.push_str(&format!("<div class='card' id='c{i}'><p id='p{i}'>x</p></div>"));
        }
        html.push_str("</body></html>");
        let mut doc = parse_html(&html);
        let sheet = Rc::new(parse_stylesheet(
            ".card:where(.dark, .dark *) { background-color: rgb(10, 20, 30); } \
             .card { color: rgb(1, 2, 3); } \
             p:lang(ru) { color: rgb(200, 10, 20); } \
             p:dir(rtl) { font-weight: 800; }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        cache.compute(&doc, &sheets, vp, &state);
        let html_id = doc.document_element().unwrap();
        let c0 = doc.get_element_by_id("c0").unwrap();
        let p0 = doc.get_element_by_id("p0").unwrap();

        // The ancestor dependency lives inside the subject's `:where()`;
        // toggling `html.dark` must recolor every `.card`.
        doc.set_attribute(html_id, "class", "dark");
        let dark = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &dark, "nested :where ancestor dependency");
        assert_eq!(dark[&c0].background_color, crate::CssColor::rgb(10, 20, 30));
        assert!(
            cache.last_recomputed() * 3 < dark.len() * 2,
            "nested :where subject update must stay localized ({} of {})",
            cache.last_recomputed(),
            dark.len()
        );

        doc.remove_attribute(html_id, "class");
        let light = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &light, "nested :where removal");
        assert_ne!(light[&c0].background_color, crate::CssColor::rgb(10, 20, 30));

        // `:lang()` / `:dir()` read inherited attributes from ancestors.
        doc.set_attribute(html_id, "lang", "ru");
        let ru = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &ru, "lang ancestor selector");
        assert_eq!(ru[&p0].color, crate::CssColor::rgb(200, 10, 20));

        doc.set_attribute(html_id, "dir", "rtl");
        let rtl = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &rtl, "dir ancestor selector");
        assert_eq!(rtl[&p0].font_weight, 800);

        doc.remove_attribute(html_id, "lang");
        doc.remove_attribute(html_id, "dir");
        let cleared = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &cleared, "lang/dir removal");
        assert_ne!(cleared[&p0].font_weight, 800);
    }

    #[test]
    fn incremental_delta_propagates_parent_box_context_inherit_and_rem() {
        let mut html = String::from(
            "<!doctype html><html><body>\
             <div id='row' class='box'><span id='item' class='item'>a</span></div>\
             <div id='paint' class='fill'><span id='ci' class='child-inherit'>b</span></div>\
             <div id='fixed' class='fixed'><span id='rem' class='rem'>c</span></div>",
        );
        for i in 0..300 {
            html.push_str(&format!("<div id='f{i}'>f{i}</div>"));
        }
        html.push_str("</body></html>");
        let mut doc = parse_html(&html);
        let sheet = Rc::new(parse_stylesheet(
            "head { display: block; } \
             .box { display: block; } \
             .row { display: flex; } \
             .item { display: inline; } \
             .fill { background-color: rgb(1, 2, 3); } \
             .hot { background-color: rgb(9, 8, 7); } \
             .child-inherit { background-color: inherit; } \
             .fixed { font-size: 12px; } \
             .rem { width: 2rem; height: 1rem; } \
             html.big { font-size: 20px; }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let initial = cache.compute(&doc, &sheets, vp, &state);
        let html_id = doc.document_element().unwrap();
        let row = doc.get_element_by_id("row").unwrap();
        let item = doc.get_element_by_id("item").unwrap();
        let paint = doc.get_element_by_id("paint").unwrap();
        let ci = doc.get_element_by_id("ci").unwrap();
        let rem = doc.get_element_by_id("rem").unwrap();
        assert_eq!(initial[&item].display, Display::Inline);
        assert_eq!(
            initial[&ci].background_color,
            crate::CssColor::rgb(1, 2, 3)
        );
        assert_eq!(initial[&rem].width, LengthVal::Px(32.0));

        // Blockification: the parent becoming a flex container turns the
        // otherwise unchanged `display: inline` span into a block box.
        doc.set_attribute(row, "class", "box row");
        let flexed = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &flexed, "flex blockification");
        assert_eq!(flexed[&row].display, Display::Flex);
        assert_eq!(flexed[&item].display, Display::Block);
        assert!(
            cache.last_recomputed() < flexed.len() / 2,
            "blockification delta must not recompute unrelated fillers ({} of {})",
            cache.last_recomputed(),
            flexed.len()
        );

        // Explicit `inherit` of a non-inherited property follows parent value
        // changes even when every inherited property stays equal.
        doc.set_attribute(paint, "class", "fill hot");
        let inherited = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &inherited, "explicit background-color inherit");
        assert_eq!(
            inherited[&ci].background_color,
            crate::CssColor::rgb(9, 8, 7)
        );
        assert!(
            cache.last_recomputed() < inherited.len() / 2,
            "explicit inherit delta must stay localized ({} of {})",
            cache.last_recomputed(),
            inherited.len()
        );

        // Root font-size changes alter `rem` values even below an element
        // with a fixed font-size (no inherited property changes there).
        doc.set_attribute(html_id, "class", "big");
        let remmed = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &remmed, "rem after root font-size change");
        assert_eq!(remmed[&rem].width, LengthVal::Px(40.0));
        assert_eq!(remmed[&rem].height, LengthVal::Px(20.0));
    }

    #[test]
    fn incremental_delta_matches_full_cascade_for_random_attribute_toggles() {
        let html = r#"<!doctype html><html><body>
            <div id='root' class='card a'>
              <span id='s0' class='item target'>t0</span>
              <p id='p0' class='note'>p0</p>
              <div id='wrap' class='card b'><span id='leaf' class='leaf'>l</span></div>
              <div id='row' class='box'><span id='s1' class='item'>s1</span><span id='s2' class='item'>s2</span></div>
              <div id='contentsbox' class='box'><span id='contentschild' class='item'>cc</span></div>
              <div id='tbl' class='tbl'><div class='tr'><span class='item'>t</span></div></div>
              <div id='rubybox' class='box'><span id='rubychild' class='item'>ru</span></div>
              <div id='paint' class='fill'><span id='inh' class='child-inherit'>i</span><span id='allinh' class='all-inherit'>a</span></div>
              <div id='fixed' class='fixed'><span id='rem' class='rem'>r</span></div>
              <div id='x' class='x'>x</div>
              <div id='y' class='y'>y<span id='z' class='z'>z</span></div>
              <div id='badge' class='badge' data-on>badge</div>
              <div id='special' class='special'>s</div>
            </div></body></html>"#;
        let sheet = Rc::new(parse_stylesheet(
            "head { display: block; } \
             :root { --ink: rgb(1, 2, 3); --pad: 4px; } \
             html.dark { --ink: rgb(240, 240, 240); --pad: 8px; } \
             html.big { font-size: 20px; } \
             body { color: var(--ink); } \
             .card:where(.dark, .dark *) { background-color: rgb(10, 20, 30); } \
             .card { color: var(--ink); padding: var(--pad); } \
             .card::before { content: 'x'; background-color: inherit; } \
             p:lang(ru) { color: rgb(200, 10, 20); } \
             p:dir(rtl) { font-weight: 800; } \
             .box { display: block; } \
             .row { display: flex; } \
             .contents { display: contents; } \
             .tbl { display: table; } \
             .tr { display: table-row; } \
             .ruby { display: ruby; } \
             .item { display: inline; } \
             .fill { background-color: rgb(1, 2, 3); } \
             .hot { background-color: rgb(9, 8, 7); } \
             .child-inherit { background-color: inherit; } \
             .all-inherit { all: inherit; } \
             .fixed { font-size: 12px; } \
             .rem { width: 2rem; height: 1rem; } \
             .follow { color: inherit; } \
             .x + .y { border-top: 3px solid rgb(4, 5, 6); } \
             .x ~ .y .z { width: 33px; } \
             [data-on] .badge { font-weight: 700; } \
             [data-flag='yes'] { color: rgb(7, 8, 9); } \
             #special { color: rgb(11, 12, 13); } \
             :is(.a, .b .c) .leaf { padding-left: 7px; } \
             .note { height: 3px; width: 5px; } \
             .note:not(.off) { height: 17px; } \
             .note:not(.dark *) { width: 21px; }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let classes = [
            "dark", "big", "a", "b", "c", "off", "row", "flex", "fill", "hot", "x", "y",
            "item", "target", "box", "card", "note", "special", "leaf", "badge", "follow",
            "child-inherit", "all-inherit", "contents", "tbl", "ruby",
        ];
        let seeds = [0x2545_f491_4f6c_dd1d_u64, 0x9e37_79b9_7f4a_7c15, 0x1234_5678_9abc_def0];
        let mut delta_steps = 0usize;
        let mut total_steps = 0usize;
        for (seed_index, mut seed) in seeds.into_iter().enumerate() {
            let mut doc = parse_html(html);
            let state = InteractionState::default();
            let mut cache = StyleCache::default();
            cache.compute(&doc, &sheets, vp, &state);
            let html_id = doc.document_element().unwrap();
            let body = doc.body().unwrap();
            let ids = [
                html_id,
                body,
                doc.get_element_by_id("root").unwrap(),
                doc.get_element_by_id("s0").unwrap(),
                doc.get_element_by_id("p0").unwrap(),
                doc.get_element_by_id("wrap").unwrap(),
                doc.get_element_by_id("leaf").unwrap(),
                doc.get_element_by_id("row").unwrap(),
                doc.get_element_by_id("s1").unwrap(),
                doc.get_element_by_id("s2").unwrap(),
                doc.get_element_by_id("contentsbox").unwrap(),
                doc.get_element_by_id("contentschild").unwrap(),
                doc.get_element_by_id("tbl").unwrap(),
                doc.get_element_by_id("rubybox").unwrap(),
                doc.get_element_by_id("rubychild").unwrap(),
                doc.get_element_by_id("paint").unwrap(),
                doc.get_element_by_id("inh").unwrap(),
                doc.get_element_by_id("allinh").unwrap(),
                doc.get_element_by_id("fixed").unwrap(),
                doc.get_element_by_id("rem").unwrap(),
                doc.get_element_by_id("x").unwrap(),
                doc.get_element_by_id("y").unwrap(),
                doc.get_element_by_id("z").unwrap(),
                doc.get_element_by_id("badge").unwrap(),
                doc.get_element_by_id("special").unwrap(),
            ];
            let p0 = doc.get_element_by_id("p0").unwrap();
            let badge = doc.get_element_by_id("badge").unwrap();
            let special = doc.get_element_by_id("special").unwrap();
            let mut next = || {
                seed = seed
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (seed >> 33) as usize
            };
            for step in 0..70usize {
                let node = ids[next() % ids.len()];
                match next() % 10 {
                    0..=4 => {
                        let cls = classes[next() % classes.len()].to_owned();
                        let mut list: Vec<String> = doc.as_element(node).unwrap().classes.clone();
                        if let Some(pos) = list.iter().position(|c| c == &cls) {
                            list.remove(pos);
                        } else {
                            list.push(cls);
                        }
                        doc.set_attribute(node, "class", &list.join(" "));
                    }
                    5 => {
                        let target = [html_id, body, p0][next() % 3];
                        let attr = if next() % 2 == 0 { "lang" } else { "xml:lang" };
                        match next() % 3 {
                            0 => doc.remove_attribute(target, attr),
                            n => {
                                let lang = if n == 1 { "ru" } else { "en" };
                                doc.set_attribute(target, attr, lang);
                            }
                        }
                    }
                    6 => {
                        let target = [html_id, body][next() % 2];
                        match next() % 3 {
                            0 => doc.remove_attribute(target, "dir"),
                            1 => doc.set_attribute(target, "dir", "rtl"),
                            _ => doc.set_attribute(target, "dir", "ltr"),
                        }
                    }
                    7 => match next() % 4 {
                        0 => doc.set_attribute(node, "data-on", ""),
                        1 => doc.remove_attribute(node, "data-on"),
                        2 => {
                            let v = if next() % 2 == 0 { "yes" } else { "no" };
                            doc.set_attribute(node, "data-flag", v);
                        }
                        _ => doc.remove_attribute(node, "data-flag"),
                    },
                    8 => {
                        let target = if next() % 2 == 0 { special } else { badge };
                        match next() % 3 {
                            0 => doc.remove_attribute(target, "id"),
                            1 => doc.set_attribute(target, "id", "special"),
                            _ => doc.set_attribute(target, "id", "badge-id"),
                        }
                    }
                    _ => {
                        if next() % 2 == 0 {
                            doc.remove_attribute(node, "style");
                        } else {
                            let style = match next() % 6 {
                                0 => format!(
                                    "color: rgb({}, {}, {})",
                                    next() % 256,
                                    next() % 256,
                                    next() % 256
                                ),
                                1 => String::from("background-color: inherit"),
                                2 => String::from("background: inherit"),
                                3 => String::from("color: inherit !important"),
                                4 => String::from("background-color: var(--missing, inherit)"),
                                _ => String::from("all: inherit"),
                            };
                            doc.set_attribute(node, "style", &style);
                        }
                    }
                }
                let got = cache.compute(&doc, &sheets, vp, &state);
                assert_exact(
                    &doc,
                    &sheets,
                    vp,
                    &state,
                    &got,
                    &format!("random attribute toggle seed {seed_index} step {step}"),
                );
                if cache.last_recomputed() < got.len() {
                    delta_steps += 1;
                }
                total_steps += 1;
            }
        }
        assert!(
            delta_steps > 0,
            "property test must exercise the localized delta at least once ({delta_steps}/{total_steps})"
        );
    }

    #[test]
    fn incremental_delta_lifts_pseudo_parent_dependent_flag() {
        let mut doc = parse_html(
            "<!doctype html><html><body>\
             <div id='parent' class='parent'>\
               <span id='child' class='child'></span>\
               <span id='child2' class='child2'></span>\
             </div></body></html>",
        );
        let sheet = Rc::new(parse_stylesheet(
            ".parent { background-color: rgb(1, 2, 3); } \
             .parent.hot { background-color: rgb(9, 8, 7); } \
             .child::before { content: 'x'; background-color: inherit; } \
             .child2::before { content: 'y'; all: inherit; }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let initial = cache.compute(&doc, &sheets, vp, &state);
        let parent = doc.get_element_by_id("parent").unwrap();
        let child = doc.get_element_by_id("child").unwrap();
        let child2 = doc.get_element_by_id("child2").unwrap();
        assert!(initial[&child].parent_dependent, "::before inherit must lift parent_dependent");
        assert!(initial[&child2].parent_dependent, "::before all:inherit must lift parent_dependent");

        doc.set_attribute(parent, "class", "parent hot");
        let after = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &after, "pseudo inherit parent change");
        assert!(
            cache.last_recomputed() >= 3,
            "parent and both pseudo hosts must recompute when parent changes, got {}",
            cache.last_recomputed()
        );
    }

    #[test]
    fn incremental_delta_handles_nested_sibling_combinators_and_xml_lang() {
        let mut doc = parse_html(
            "<!doctype html><html><body>\
             <div id='wrap'>\
               <span id='lead'></span>\
               <div id='card' class='card'><span id='leaf' class='leaf'>l</span></div>\
             </div>\
             <div id='pair'><span id='a'></span><span id='b' class='b'>b</span></div>\
             <div id='pair2'><span id='attrlead'></span><span id='x' class='x'>x</span></div>\
             <p id='p1'>one</p><p id='p2'>two</p>\
             </body></html>",
        );
        let sheet = Rc::new(parse_stylesheet(
            ".card:is(.hot + .card) { color: rgb(1, 2, 3); } \
             .card:where(.hot ~ .card) .leaf { background-color: rgb(4, 5, 6); } \
             .b:not(.a + .b) { font-weight: 700; } \
             .x:not([data-hot] + .x) { color: rgb(7, 8, 9); } \
             p:is(:lang(ru)) { color: rgb(10, 20, 30); } \
             p:not(:lang(en)) { font-weight: 800; } \
             p:is(:dir(rtl)) { width: 33px; }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let initial = cache.compute(&doc, &sheets, vp, &state);
        let html_id = doc.document_element().unwrap();
        let lead = doc.get_element_by_id("lead").unwrap();
        let card = doc.get_element_by_id("card").unwrap();
        let leaf = doc.get_element_by_id("leaf").unwrap();
        let a = doc.get_element_by_id("a").unwrap();
        let b = doc.get_element_by_id("b").unwrap();
        let attrlead = doc.get_element_by_id("attrlead").unwrap();
        let x = doc.get_element_by_id("x").unwrap();
        let p1 = doc.get_element_by_id("p1").unwrap();

        // Nested `:is(.hot + .card)` / `:where(.hot ~ .card) .leaf`.
        assert_ne!(initial[&card].color, crate::CssColor::rgb(1, 2, 3));
        doc.set_attribute(lead, "class", "hot");
        let s1 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s1, "nested next-sibling :is");
        assert_eq!(s1[&card].color, crate::CssColor::rgb(1, 2, 3));
        assert_eq!(s1[&leaf].background_color, crate::CssColor::rgb(4, 5, 6));
        doc.remove_attribute(lead, "class");
        let s2 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s2, "nested sibling removal");
        assert_ne!(s2[&leaf].background_color, crate::CssColor::rgb(4, 5, 6));

        // `:not(.a + .b)` class and attribute variants.
        assert_eq!(initial[&b].font_weight, 700);
        doc.set_attribute(a, "class", "a");
        let s3 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s3, ":not next-sibling class");
        assert_ne!(s3[&b].font_weight, 700);
        doc.remove_attribute(a, "class");
        let s4 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s4, ":not next-sibling class removal");
        assert_eq!(s4[&b].font_weight, 700);

        assert_eq!(initial[&x].color, crate::CssColor::rgb(7, 8, 9));
        doc.set_attribute(attrlead, "data-hot", "");
        let s5 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s5, ":not next-sibling attribute");
        assert_ne!(s5[&x].color, crate::CssColor::rgb(7, 8, 9));
        doc.remove_attribute(attrlead, "data-hot");
        let s6 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s6, ":not next-sibling attribute removal");
        assert_eq!(s6[&x].color, crate::CssColor::rgb(7, 8, 9));

        // `xml:lang` flowing through nested `:is()` / `:not()`.
        assert_eq!(initial[&p1].font_weight, 800);
        doc.set_attribute(html_id, "xml:lang", "en");
        let s7 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s7, "nested :not(:lang(en)) with xml:lang");
        assert_ne!(s7[&p1].font_weight, 800);
        assert_ne!(s7[&p1].color, crate::CssColor::rgb(10, 20, 30));
        doc.set_attribute(html_id, "xml:lang", "ru");
        let s8 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s8, "nested :is(:lang(ru)) with xml:lang");
        assert_eq!(s8[&p1].color, crate::CssColor::rgb(10, 20, 30));
        assert_eq!(s8[&p1].font_weight, 800);
        doc.set_attribute(html_id, "dir", "rtl");
        let s9 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s9, "nested :is(:dir(rtl))");
        assert_eq!(s9[&p1].width, LengthVal::Px(33.0));
        doc.remove_attribute(html_id, "xml:lang");
        doc.remove_attribute(html_id, "dir");
        let s10 = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &s10, "nested lang/dir removal");
        assert_eq!(s10[&p1].font_weight, 800);
        assert_ne!(s10[&p1].width, LengthVal::Px(33.0));
    }

    #[test]
    fn incremental_delta_keeps_working_for_focused_element() {
        let mut doc = parse_html(
            "<!doctype html><html><body>\
             <div id='f' class='f'>f<span id='c' class='c'>c</span></div><div id='o'>o</div>\
             </body></html>",
        );
        let sheet = Rc::new(parse_stylesheet(
            ".f { color: rgb(1, 2, 3); } .f.hot { color: rgb(9, 8, 7); } \
             .f:focus-within { font-weight: 700; } \
             .c { background-color: rgb(4, 5, 6); } .c.hot { background-color: rgb(44, 55, 66); }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let f = doc.get_element_by_id("f").unwrap();
        let child = doc.get_element_by_id("c").unwrap();
        let state = InteractionState {
            focused: Some(f),
            ..Default::default()
        };
        let mut cache = StyleCache::default();
        let initial = cache.compute(&doc, &sheets, vp, &state);
        assert_eq!(initial[&f].font_weight, 700, "focused element is focus-within");
        doc.set_attribute(f, "class", "f hot");
        let after = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &after, "focused element attribute delta");
        assert_eq!(after[&f].color, crate::CssColor::rgb(9, 8, 7));
        assert_eq!(after[&f].font_weight, 700);
        assert!(
            cache.last_recomputed() <= 2,
            "focused element attribute change must use the delta, got {}",
            cache.last_recomputed()
        );
        doc.set_attribute(child, "class", "c hot");
        let descendant = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(
            &doc,
            &sheets,
            vp,
            &state,
            &descendant,
            "focused element descendant attribute delta",
        );
        assert_eq!(descendant[&child].background_color, crate::CssColor::rgb(44, 55, 66));
        assert_eq!(descendant[&f].font_weight, 700);
        assert!(
            cache.last_recomputed() <= 2,
            "mutating a descendant of a focused element must use the delta, got {}",
            cache.last_recomputed()
        );
    }

    #[test]
    fn node_style_stale_detects_unmarked_in_place_option_state() {
        let mut doc = parse_html(
            "<!doctype html><html><body><select id='s'><option id='o' selected>o</option></select></body></html>",
        );
        let sheet = Rc::new(parse_stylesheet(
            "option { color: rgb(1, 2, 3); } option:checked { color: rgb(200, 10, 10); }",
        ));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let initial = cache.compute(&doc, &sheets, vp, &state);
        let option = doc.get_element_by_id("o").unwrap();
        assert_eq!(initial[&option].color, crate::CssColor::rgb(200, 10, 10));
        assert!(!cache.node_style_stale(&doc, option, &state));
        doc.as_element_mut(option).unwrap().selected = false;
        assert!(
            cache.node_style_stale(&doc, option, &state),
            "in-place selected write must make the option stale"
        );
        let after = cache.compute(&doc, &sheets, vp, &state);
        assert_exact(&doc, &sheets, vp, &state, &after, "unmarked option selected");
        assert_eq!(after[&option].color, crate::CssColor::rgb(1, 2, 3));
    }

    #[test]
    fn node_style_stale_caps_comment_run_and_relation_evaluation() {
        // 300 non-element preceding siblings with a `+` rule must hit the cap.
        let mut html = String::from("<!doctype html><html><body><div id='p'>");
        for _ in 0..300 {
            html.push_str("<!--c-->");
        }
        html.push_str("<span id='t' class='target'>t</span></div></body></html>");
        let mut doc = parse_html(&html);
        let sheet = Rc::new(parse_stylesheet(".x + .target { color: rgb(1, 2, 3); }"));
        let sheets = [sheet];
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        cache.compute(&doc, &sheets, vp, &state);
        let target = doc.get_element_by_id("t").unwrap();
        assert!(
            cache.node_style_stale(&doc, target, &state),
            "long non-element sibling runs must stop at the scan cap conservatively"
        );

        // Deep node under a sibling-crossing `:has()` hits the 16-call budget.
        let mut html = String::from("<!doctype html><html><body>");
        for i in 0..20 {
            html.push_str(&format!("<div class='chain' id='c{i}'>"));
        }
        html.push_str("<span id='deep'>d</span>");
        for _ in 0..20 {
            html.push_str("</div>");
        }
        html.push_str("</body></html>");
        let mut doc = parse_html(&html);
        let sheet = Rc::new(parse_stylesheet(":has(+ .tail) { color: rgb(1, 2, 3); }"));
        let sheets = [sheet];
        let mut cache = StyleCache::default();
        cache.compute(&doc, &sheets, vp, &state);
        let deep = doc.get_element_by_id("deep").unwrap();
        assert!(
            cache.node_style_stale(&doc, deep, &state),
            "relation evaluation budget must conservatively report stale beyond 16 ancestors"
        );
    }
}
