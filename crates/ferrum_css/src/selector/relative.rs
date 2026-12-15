//! A relative selector starts at its anchor. Matching forward keeps the
//! first compound from accidentally using an ancestor outside the anchor.
//! Each subsequent combinator operates on the matches of the previous one.
use super::*;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct RelativeSelector {
    pub leading: Combinator,
    pub selector: ComplexSelector,
}

fn forbidden(sel: &ComplexSelector) -> bool {
    sel.pseudo_element.is_some()
        || sel.parts.iter().any(|part| {
            part.pseudos.iter().any(|ps| match ps {
                PseudoClass::Has(_)
                | PseudoClass::Slotted(_)
                | PseudoClass::Part(_)
                | PseudoClass::Unknown(_) => true,
                PseudoClass::Not(list)
                | PseudoClass::Where(list)
                | PseudoClass::Is(list)
                | PseudoClass::Host(list)
                | PseudoClass::HostContext(list) => list.iter().any(forbidden),
                _ => false,
            })
        })
}

pub(super) fn parse(s: &str, depth: u8) -> Result<Arc<[RelativeSelector]>, String> {
    if depth > 32 {
        return Err("Too many nested selector functions".into());
    }
    if s.trim().is_empty() || s.trim_end().ends_with(',') {
        return Err("Empty relative selector".into());
    }
    let mut out = Vec::new();
    for value in split_top_level_commas(s) {
        let (leading, rest) = match value.as_bytes().first() {
            Some(b'>') => (Combinator::Child, &value[1..]),
            Some(b'+') => (Combinator::NextSibling, &value[1..]),
            Some(b'~') => (Combinator::SubsequentSibling, &value[1..]),
            _ => (Combinator::Descendant, value),
        };
        let selector = parse_complex_selector(rest, depth)?;
        if forbidden(&selector) {
            return Err("Invalid selector inside :has()".into());
        }
        out.push(RelativeSelector { leading, selector });
    }
    Ok(out.into())
}

fn following(doc: &Document, root: NodeId, axis: Combinator) -> impl Iterator<Item = NodeId> + '_ {
    let mut next = match axis {
        Combinator::Child | Combinator::Descendant => doc.nodes[root.0].first_child,
        _ => next_element_sibling(doc, root),
    };
    std::iter::from_fn(move || {
        let id = next?;
        let n = &doc.nodes[id.0];
        next = match axis {
            Combinator::Child => n.next_sibling,
            Combinator::NextSibling => None,
            Combinator::SubsequentSibling => next_element_sibling(doc, id),
            Combinator::Descendant => n.first_child.or_else(|| {
                let mut p = id;
                while p != root {
                    if let Some(s) = doc.nodes[p.0].next_sibling {
                        return Some(s);
                    }
                    p = doc.nodes[p.0].parent?;
                }
                None
            }),
        };
        Some(id)
    })
}

impl RelativeSelector {
    pub(crate) fn matches(
        &self,
        doc: &Document,
        anchor: NodeId,
        state: &InteractionState,
        scope: Scope,
    ) -> bool {
        let mut input = Vec::new();
        let mut output = Vec::new();
        let mut seen = HashSet::new();
        for (i, part) in self.selector.parts.iter().enumerate() {
            let axis = if i == 0 {
                self.leading
            } else {
                self.selector.combinators[i - 1]
            };
            let last = i + 1 == self.selector.parts.len();
            let from = if i == 0 {
                std::slice::from_ref(&anchor)
            } else {
                input.as_slice()
            };
            // Candidates produced by several previous matches are tested
            // only once at this depth, including nested descendant chains.
            let unique = from.len() > 1
                && matches!(axis, Combinator::Descendant | Combinator::SubsequentSibling);
            seen.clear();
            output.clear();
            for &base in from {
                if unique && seen.contains(&base) {
                    continue;
                }
                for id in following(doc, base, axis) {
                    if unique && !seen.insert(id) {
                        continue;
                    }
                    if let Some(el) = doc.as_element(id)
                        && matches_compound(doc, id, el, part, state, scope)
                    {
                        if last {
                            return true;
                        }
                        output.push(id);
                    }
                }
            }
            if output.is_empty() {
                return false;
            }
            std::mem::swap(&mut input, &mut output);
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_html::parse_html;
    #[test]
    fn relative_lists_axes_shadow_boundaries_and_scope() {
        let doc = parse_html(
            "<main id=app><div id=a><p><i></i></p></div> ok <!--space--> <section><em id=e></em></section><span></span></main>",
        );
        let root = doc.get_element_by_id("app").unwrap();
        let a = doc.get_element_by_id("a").unwrap();
        for text in [
            ":scope > div:has(> p i)",
            "div:has(+section > em)",
            "div:has(~ span)",
            "div:has(> em, + section)",
            "div:has(p > i):not(:has(> i))",
            ":is(:scope) div:has(p)",
        ] {
            assert_eq!(query_selector(&doc, root, text).unwrap(), Some(a), "{text}");
        }
        assert_eq!(query_selector(&doc, root, "div:has(main p)").unwrap(), None);
        assert_eq!(query_selector(&doc, root, "div:has(+span)").unwrap(), None);
        assert!(element_matches_selector(&doc, a, ":scope:has(i)").unwrap());
        assert_eq!(closest(&doc, a, ":scope").unwrap(), Some(a));
        assert_eq!(closest(&doc, a, ":scope#app").unwrap(), None);
        for invalid in [
            ":has()",
            ":has(:has(p))",
            ":has(.ok,::before)",
            ":has(> div,)",
            ":has(~)",
        ] {
            assert!(parse_selector_list(invalid).is_err(), "{invalid}");
        }
        assert_eq!(
            parse_selector_list("div:has(.small,#strong)").unwrap()[0].specificity,
            Specificity(1, 0, 1)
        );
    }
}
