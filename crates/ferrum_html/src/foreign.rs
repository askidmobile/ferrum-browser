//! Shared HTML foreign-content rules used by the tokenizer and both tree
//! builders (document and fragment parsing).

use crate::dom::{ElementData, Namespace};

/// Maximum open-element depth shared with the tree builders. The tokenizer's
/// foreign-content stack keeps the same bound so unclosed tags cannot grow it
/// without limit.
pub(crate) const MAX_DOM_DEPTH: usize = 512;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum IntegrationPoint {
    None,
    /// SVG `foreignObject`/`title`/`desc` or MathML `annotation-xml` with an
    /// HTML encoding.
    Html,
    /// MathML `mi`/`mo`/`mn`/`ms`/`mtext`.
    MathText,
    /// A non-HTML `annotation-xml` only switches a direct `svg` child.
    SvgOnly,
}

impl IntegrationPoint {
    pub(crate) fn stops_breakout(self) -> bool {
        matches!(self, Self::Html | Self::MathText)
    }
}

/// How a start tag is dispatched relative to the adjusted current node.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum StartTagRule {
    Html,
    /// Pop foreign elements to the nearest integration point or HTML element
    /// and process the token as HTML.
    Breakout,
    /// Insert in the namespace of the adjusted current node.
    Foreign,
}

/// WHATWG HTML §13.2.6.5 "is an HTML integration point" and "is a MathML
/// text integration point". Tag and attribute names are ASCII
/// case-insensitive.
pub(crate) fn integration_point(
    ns: Namespace,
    tag: &str,
    attrs: &[(String, String)],
) -> IntegrationPoint {
    match ns {
        Namespace::Svg => {
            if tag.eq_ignore_ascii_case("foreignObject")
                || tag.eq_ignore_ascii_case("desc")
                || tag.eq_ignore_ascii_case("title")
            {
                IntegrationPoint::Html
            } else {
                IntegrationPoint::None
            }
        }
        Namespace::MathMl => {
            if tag.eq_ignore_ascii_case("mi")
                || tag.eq_ignore_ascii_case("mo")
                || tag.eq_ignore_ascii_case("mn")
                || tag.eq_ignore_ascii_case("ms")
                || tag.eq_ignore_ascii_case("mtext")
            {
                IntegrationPoint::MathText
            } else if tag.eq_ignore_ascii_case("annotation-xml") {
                let encoding = attrs.iter().find(|(key, _)| key.eq_ignore_ascii_case("encoding"));
                if encoding.is_some_and(|(_, value)| {
                    value.eq_ignore_ascii_case("text/html")
                        || value.eq_ignore_ascii_case("application/xhtml+xml")
                }) {
                    IntegrationPoint::Html
                } else {
                    IntegrationPoint::SvgOnly
                }
            } else {
                IntegrationPoint::None
            }
        }
        Namespace::Html => IntegrationPoint::None,
    }
}

pub(crate) fn element_integration(el: &ElementData) -> IntegrationPoint {
    integration_point(el.namespace, &el.tag_name, &el.attributes)
}

/// HTML start tags that leave foreign content ("in foreign content" rules).
pub(crate) fn breaks_out_of_foreign(name: &str, attrs: &[(String, String)]) -> bool {
    matches!(
        name,
        "b" | "big" | "blockquote" | "body" | "br" | "center" | "code" | "dd" | "div" | "dl"
            | "dt" | "em" | "embed" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "head" | "hr"
            | "i" | "img" | "li" | "listing" | "menu" | "meta" | "nobr" | "ol" | "p" | "pre"
            | "ruby" | "s" | "small" | "span" | "strong" | "strike" | "sub" | "sup" | "table"
            | "tt" | "u" | "ul" | "var"
    ) || (name.eq_ignore_ascii_case("font")
        && attrs.iter().any(|(key, _)| {
            ["color", "face", "size"]
                .iter()
                .any(|flag| key.eq_ignore_ascii_case(flag))
        }))
}

/// Namespace chosen by the HTML insertion mode for a start tag.
pub(crate) fn html_start_tag_namespace(name: &str) -> Namespace {
    if name.eq_ignore_ascii_case("svg") {
        Namespace::Svg
    } else if name.eq_ignore_ascii_case("math") {
        Namespace::MathMl
    } else {
        Namespace::Html
    }
}

/// Decide whether a start tag belongs to HTML content, breaks out of foreign
/// content, or is inserted into the adjusted current node's foreign namespace.
pub(crate) fn start_tag_rule(
    current_ns: Namespace,
    current_integration: IntegrationPoint,
    name: &str,
    attrs: &[(String, String)],
) -> StartTagRule {
    if current_ns == Namespace::Html {
        return StartTagRule::Html;
    }
    match current_integration {
        IntegrationPoint::Html => return StartTagRule::Html,
        IntegrationPoint::SvgOnly if name == "svg" => return StartTagRule::Html,
        IntegrationPoint::MathText if !is_mathml_text_exception(name) => {
            return StartTagRule::Html;
        }
        _ => {}
    }
    if breaks_out_of_foreign(name, attrs) {
        StartTagRule::Breakout
    } else {
        StartTagRule::Foreign
    }
}

fn is_mathml_text_exception(name: &str) -> bool {
    name.eq_ignore_ascii_case("mglyph") || name.eq_ignore_ascii_case("malignmark")
}

/// HTML void elements never take children; foreign elements are leaves only
/// when their start tag carries the self-closing flag.
pub(crate) fn is_leaf_element(namespace: Namespace, name: &str, self_closing: bool) -> bool {
    if namespace == Namespace::Html {
        crate::dom::is_void_element(name)
    } else {
        self_closing
    }
}
