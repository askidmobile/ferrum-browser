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
/// text integration point". Local names are case-sensitive (an SVG element
/// created as `FOREIGNOBJECT` is not an integration point); the `encoding`
/// value is ASCII case-insensitive (Chrome 159).
pub(crate) fn integration_point(
    ns: Namespace,
    tag: &str,
    attrs: &[(String, String)],
) -> IntegrationPoint {
    match ns {
        Namespace::Svg => {
            if tag == "foreignObject" || tag == "desc" || tag == "title" {
                IntegrationPoint::Html
            } else {
                IntegrationPoint::None
            }
        }
        Namespace::MathMl => {
            if tag == "mi" || tag == "mo" || tag == "mn" || tag == "ms" || tag == "mtext" {
                IntegrationPoint::MathText
            } else if tag == "annotation-xml" {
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
    integration_point(el.namespace, el.local_name(), &el.attributes)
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

/// HTML start tags that imply `</p>` ("in body", before `address` … `ul`,
/// `hr`, `pre`, `listing`, `xmp`, `plaintext`, and after the walk of `li`,
/// `dd` and `dt`; Chrome 159).
pub(crate) const P_CLOSERS: &[&str] = &[
    "address", "article", "aside", "blockquote", "center", "dd", "details", "dialog", "dir",
    "div", "dl", "dt", "fieldset", "figcaption", "figure", "footer", "form", "h1", "h2", "h3",
    "h4", "h5", "h6", "header", "hgroup", "hr", "li", "listing", "main", "menu", "nav", "ol",
    "p", "plaintext", "pre", "search", "section", "summary", "table", "ul", "xmp",
];

/// WHATWG "special category": HTML elements that stop the searches for an
/// open `li`, `dt` or `dd` and for the target of an unlisted end tag.
pub(crate) const SPECIAL_HTML: &[&str] = &[
    "address", "area", "article", "aside", "base", "basefont", "bgsound", "blockquote", "body",
    "br", "button", "caption", "center", "col", "colgroup", "dd", "details", "dir", "div", "dl",
    "dt", "embed", "fieldset", "figcaption", "figure", "footer", "form", "frame", "frameset",
    "h1", "h2", "h3", "h4", "h5", "h6", "head", "header", "hgroup", "hr", "html", "iframe",
    "img", "input", "keygen", "li", "link", "listing", "main", "marquee", "menu", "meta", "nav",
    "noembed", "noframes", "noscript", "object", "ol", "p", "param", "plaintext", "pre",
    "script", "search", "section", "select", "source", "style", "summary", "table", "tbody",
    "td", "template", "textarea", "tfoot", "th", "thead", "title", "tr", "track", "ul", "wbr",
    "xmp",
];

/// Default scope plus `body`: HTML elements an end tag cannot look past for
/// its target (Chrome 159: `</div>` does not close a `div` through `object`;
/// `select` is a scope element too, so nothing inside one closes what lies
/// outside it).
pub(crate) const SCOPE_HTML: &[&str] = &[
    "applet", "caption", "html", "table", "td", "th", "marquee", "object", "template", "body",
    "select",
];

/// Button scope: what stops the search for a `p` to close.
const BUTTON_SCOPE_HTML: &[&str] = &[
    "applet", "caption", "html", "table", "td", "th", "marquee", "object", "template", "body",
    "select", "button",
];

/// The elements whose end tags stay implied: "generate implied end tags"
/// pops the current node while it is one of them.
pub(crate) const IMPLIED_END_TAGS: &[&str] =
    &["dd", "dt", "li", "optgroup", "option", "p", "rb", "rp", "rt", "rtc"];

/// Table scope: the only HTML boundaries of `</table>`, `</caption>`,
/// `</colgroup>`, `</tr>`, `</td>` and `</th>`.
const TABLE_SCOPE_HTML: &[&str] = &["html", "table", "template", "body"];

/// Scope elements of MathML and SVG: the text integration points and the HTML
/// integration points, whatever their attributes. Each list belongs to its own
/// namespace: an SVG element named `mi` is no scope boundary (Chrome 159).
const SCOPE_MATHML: &[&str] = &["mi", "mo", "mn", "ms", "mtext", "annotation-xml"];
const SCOPE_SVG: &[&str] = &["foreignobject", "desc", "title"];

fn is_foreign_scope(namespace: Namespace, name: &str) -> bool {
    match namespace {
        Namespace::MathMl => SCOPE_MATHML.contains(&name),
        Namespace::Svg => SCOPE_SVG.contains(&name),
        _ => false,
    }
}

/// "Special category" of WHATWG §13.2.6.2: HTML special elements and the
/// scope elements of MathML and SVG (the adoption agency stops at them).
pub(crate) fn is_special_name(namespace: Namespace, name: &str) -> bool {
    match namespace {
        Namespace::Html => SPECIAL_HTML.contains(&name),
        Namespace::MathMl => SCOPE_MATHML.contains(&name),
        Namespace::Svg => SCOPE_SVG.contains(&name),
    }
}

pub(crate) fn is_special_element(el: &ElementData) -> bool {
    is_special_name(el.namespace, &el.tag_name)
}

/// End tags that look for their target through other special elements ("has
/// an element in scope"); every other end tag stops at a special element.
/// `search` and `select` are in the same "in body" list as the blocks
/// (Chrome 159).
const SCOPED_END_TAGS: &[&str] = &[
    "address", "article", "aside", "blockquote", "button", "center", "details", "dialog", "dir",
    "div", "dl", "fieldset", "figcaption", "figure", "footer", "header", "hgroup", "listing",
    "main", "menu", "nav", "ol", "pre", "section", "summary", "ul", "form", "p", "li", "dd",
    "dt", "h1", "h2", "h3", "h4", "h5", "h6", "applet", "marquee", "object", "rb", "rp", "rt",
    "rtc", "tbody", "tfoot", "thead", "search", "select",
];

/// Table parts an HTML start tag implies. The tree builder creates them; the
/// tokenizer only tracks their place among the open elements.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct ImpliedTable {
    /// Index of the `table` that receives an implied `tbody`.
    pub(crate) section: Option<usize>,
    /// The current node also receives an implied `tr`.
    pub(crate) row: bool,
    /// Index of the `table` that receives an implied `colgroup`.
    pub(crate) columns: Option<usize>,
}

/// Index of the innermost open HTML element named `tag`, or None when a
/// boundary (a foreign element, `template`, the stack sentinel) comes first.
fn innermost<'h>(
    min_depth: usize,
    len: usize,
    html: impl Fn(usize) -> Option<&'h str>,
    tag: &str,
) -> Option<usize> {
    (min_depth..len)
        .rev()
        .take_while(|&index| html(index).is_some())
        .find(|&index| html(index) == Some(tag))
}

/// Close the elements an HTML start tag implies and report the table parts it
/// implies. `entry` yields the namespace and tag name of the open element at
/// an index, innermost last. Foreign elements and `template` end every
/// search, so HTML children of an integration point never close an ancestor
/// of the foreign subtree. A fragment `table` context supplies the parts it
/// cannot close; it sits below `min_depth`, so `section`/`columns` then name
/// that index. The caller truncates the stack to the returned length, then
/// pushes the implied `colgroup` under `stack[columns]`, the implied `tbody`
/// under `stack[section]` and the implied `tr` under the current node.
pub(crate) fn auto_close_html<'a>(
    new_tag: &str,
    min_depth: usize,
    mut len: usize,
    entry: impl Fn(usize) -> Option<(Namespace, &'a str)>,
    context: TableContext,
) -> (usize, ImpliedTable) {
    let mut implied = ImpliedTable::default();
    // The tag of an open HTML element, or None at a boundary.
    let html = |index: usize| {
        entry(index).and_then(|(ns, tag)| {
            (ns == Namespace::Html && tag != "template").then_some(tag)
        })
    };
    // "in column group": anything but `col` leaves the column group, so a
    // stray element inside one never keeps it as the insertion point. A
    // `template` is inserted where it stands and, once closed, the group
    // resumes (Chrome 159: `<colgroup><template></template><col>` is one
    // group; `<script>` closes it).
    if new_tag != "template"
        && !TABLE_PARTS.contains(&new_tag)
        && len > min_depth
        && html(len - 1) == Some("colgroup")
    {
        len -= 1;
    }
    // Nearest HTML `table` above the current table context. Foreign elements
    // are transparent for the table scope; a `template` is a boundary.
    let nearest_table = |len: usize| -> Option<usize> {
        for index in (min_depth..len).rev() {
            match entry(index) {
                Some((Namespace::Html, "table")) => return Some(index),
                Some((Namespace::Html, "template")) => return None,
                Some(_) => {}
                None => return None,
            }
        }
        None
    };
    if new_tag == "col" {
        // "in table": a `col` clears the stack back to the table and implies
        // its `colgroup`; inside a column group it is inserted as it is.
        let in_colgroup = len > min_depth && html(len - 1) == Some("colgroup");
        if in_colgroup {
            return (len, implied);
        }
        if matches!(context, TableContext::ContextTable) {
            // The context table of a fragment sits below min_depth.
            len = min_depth;
            implied.columns = min_depth.checked_sub(1);
            return (len, implied);
        }
        if matches!(context, TableContext::Table | TableContext::Inside)
            && let Some(index) = nearest_table(len)
        {
            len = index + 1;
            implied.columns = Some(index);
        }
        return (len, implied);
    }
    if TABLE_PARTS.contains(&new_tag) {
        // "in column group": any other table part closes the column group.
        if let Some(index) = innermost(min_depth, len, &html, "colgroup") {
            len = index;
        }
        // "in cell", "in row" and "in table body": a caption, a column group
        // and a table section clear the stack back to the table and go under
        // it (Chrome 159: `<table><tr><td>a<caption>c` closes the whole row).
        if matches!(new_tag, "caption" | "colgroup" | "tbody" | "thead" | "tfoot")
            && let Some(index) = nearest_table(len)
        {
            return (index + 1, implied);
        }
    }
    if P_CLOSERS.contains(&new_tag) {
        for index in (min_depth..len).rev() {
            match html(index) {
                None => break,
                Some("p") => {
                    len = index;
                    break;
                }
                Some(tag) if BUTTON_SCOPE_HTML.contains(&tag) => break,
                Some(_) => {}
            }
        }
    }
    match new_tag {
        "li" => {
            for index in (min_depth..len).rev() {
                match html(index) {
                    None => break,
                    Some("li") => {
                        len = index;
                        break;
                    }
                    Some(tag) if SPECIAL_HTML.contains(&tag) && !matches!(tag, "address" | "div" | "p") => {
                        break;
                    }
                    Some(_) => {}
                }
            }
        }
        "dt" | "dd" => {
            for index in (min_depth..len).rev() {
                match html(index) {
                    None => break,
                    Some("dt" | "dd") => {
                        len = index;
                        break;
                    }
                    Some(tag) if SPECIAL_HTML.contains(&tag) && !matches!(tag, "address" | "div" | "p") => {
                        break;
                    }
                    Some(_) => {}
                }
            }
        }
        // Without a `select` in scope, an `option` or `optgroup` only closes
        // a current `option` (Chrome 159); with one, the caller has already
        // generated the implied end tags.
        "option" | "optgroup" => {
            if len > min_depth && html(len - 1) == Some("option") {
                len -= 1;
            }
        }
        "tr" => {
            for index in (min_depth..len).rev() {
                match entry(index) {
                    Some((Namespace::Html, "tr" | "td" | "th")) => len = index,
                    Some((Namespace::Html, "tbody" | "thead" | "tfoot")) => break,
                    Some((Namespace::Html, "table")) => {
                        implied.section = Some(index);
                        break;
                    }
                    Some((Namespace::Html, "template")) => break,
                    Some(_) => {}
                    None => break,
                }
            }
        }
        "td" | "th" => {
            for index in (min_depth..len).rev() {
                match entry(index) {
                    Some((Namespace::Html, "td" | "th")) => len = index,
                    Some((Namespace::Html, "tr")) => break,
                    Some((Namespace::Html, "table")) => {
                        implied.section = Some(index);
                        implied.row = true;
                        break;
                    }
                    Some((Namespace::Html, "tbody" | "thead" | "tfoot")) => {
                        implied.row = true;
                        break;
                    }
                    Some((Namespace::Html, "template")) => break,
                    Some(_) => {}
                    None => break,
                }
            }
        }
        "thead" | "tbody" | "tfoot" => {
            for index in (min_depth..len).rev() {
                match entry(index) {
                    Some((Namespace::Html, "tr" | "td" | "th" | "thead" | "tbody" | "tfoot")) => len = index,
                    Some((Namespace::Html, "table")) => break,
                    Some((Namespace::Html, "template")) => break,
                    Some(_) => {}
                    None => break,
                }
            }
        }
        _ => {}
    }
    // No boundary on the stack: the fragment context decides what is implied.
    if matches!(context, TableContext::ContextTable | TableContext::ContextSection)
        && (min_depth..len).all(|index| html(index).is_some())
    {
        match (context, new_tag) {
            (TableContext::ContextTable, "tr") => implied.section = min_depth.checked_sub(1),
            (TableContext::ContextTable, "td" | "th") => {
                implied.section = min_depth.checked_sub(1);
                implied.row = true;
            }
            (TableContext::ContextSection, "td" | "th") => implied.row = true,
            _ => {}
        }
    }
    (len, implied)
}

/// HTML start tags that only a table may take. Chrome 159 ignores them in
/// body content (`<body><td>x` keeps the text `x` alone).
pub(crate) const TABLE_PARTS: &[&str] =
    &["caption", "col", "colgroup", "tbody", "tfoot", "thead", "td", "th", "tr"];

/// The name `table_context` sees for a template whose "in template" mode
/// turned into "in body": table parts below it are ignored there.
pub(crate) const TEMPLATE_IN_BODY: &str = "template (in body)";

/// Where a table part may be inserted. Elements found on the stack are
/// closed by the token; a fragment context cannot be closed and so takes
/// fewer parts (Chrome 159, `table_fragment_159.py`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum TableContext {
    None,
    /// Below an open `table`.
    Table,
    /// Inside a `template`.
    Template,
    /// Below an open `tbody`/`thead`/`tfoot`, `tr` or `td`/`th`.
    Inside,
    ContextTable,
    ContextSection,
    ContextRow,
    ContextColgroup,
}

impl TableContext {
    /// Whether the start tag creates an element at all.
    pub(crate) fn takes(self, tag: &str) -> bool {
        match self {
            Self::None => false,
            Self::ContextColgroup => tag == "col",
            Self::ContextRow => matches!(tag, "td" | "th"),
            Self::ContextSection => matches!(tag, "td" | "th" | "tr"),
            _ => true,
        }
    }
}

/// Resolve the table context for a table part. `context` is the tag name of
/// an HTML fragment context, consulted when the stack holds nothing that
/// decides. `caption`, `colgroup` and other HTML elements are transparent;
/// foreign elements are transparent for table scope, and an open `select`
/// refuses every part.
pub(crate) fn table_context<'a>(
    min_depth: usize,
    len: usize,
    entry: impl Fn(usize) -> Option<(Namespace, &'a str)>,
    context: Option<&str>,
) -> TableContext {
    for index in (min_depth..len).rev() {
        match entry(index) {
            None => break,
            // Foreign elements are transparent for the table context: a table
            // part parsed at an HTML integration point still closes the cell
            // around the foreign subtree (Chrome 159).
            Some((ns, _)) if ns != Namespace::Html => {}
            Some((_, "select")) => return TableContext::None,
            Some((_, "template")) => return TableContext::Template,
            Some((_, TEMPLATE_IN_BODY)) => return TableContext::None,
            Some((_, "table")) => return TableContext::Table,
            Some((_, "tbody" | "thead" | "tfoot" | "tr" | "td" | "th")) => {
                return TableContext::Inside;
            }
            Some(_) => {}
        }
    }
    match context {
        Some("table") => TableContext::ContextTable,
        Some("tbody" | "thead" | "tfoot") => TableContext::ContextSection,
        Some("tr") => TableContext::ContextRow,
        Some("template") => TableContext::Template,
        Some("colgroup") => TableContext::ContextColgroup,
        _ => TableContext::None,
    }
}

/// Insertion mode of the contents of a `template` (and of a fragment whose
/// context element is a template). The tree builders keep one slot per open
/// template, like the stack of template insertion modes of HTML.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum TemplateMode {
    InTemplate,
    InBody,
    InTable,
    InTableBody,
    InRow,
    InCell,
    InCaption,
    InColumnGroup,
}

impl TemplateMode {
    /// Whether a table part is still accepted below this template. Only
    /// "in body" ignores them (Chrome 159, `template_context_inbody_table_parts`).
    pub(crate) fn takes_table_parts(self) -> bool {
        self != Self::InBody
    }

    pub(crate) fn is_table_mode(self) -> bool {
        !matches!(self, Self::InTemplate | Self::InBody)
    }

    /// The state of the first start tag that "in head" does not handle: the
    /// spec switches "in template" to the mode its table part needs, and to
    /// "in body" for every other tag (Chrome 159). `in_head` is true for the
    /// tags that "in head" handles and that keep the initial mode.
    pub(crate) fn after_in_template_start(self, name: &str, in_head: bool) -> Self {
        if self != Self::InTemplate || in_head {
            return self;
        }
        match name {
            "caption" | "colgroup" | "tbody" | "tfoot" | "thead" => Self::InTable,
            "col" => Self::InColumnGroup,
            "tr" => Self::InTableBody,
            "td" | "th" => Self::InRow,
            _ => Self::InBody,
        }
    }
}

/// What a table part start tag does inside the contents of a template.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TemplateStartPlan {
    pub(crate) handled: bool,
    pub(crate) ignore: bool,
    pub(crate) len: usize,
    pub(crate) implied: ImpliedTable,
    pub(crate) mode: TemplateMode,
}

/// What a table end tag does inside the contents of a template.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TemplateEndPlan {
    pub(crate) handled: bool,
    pub(crate) len: usize,
    pub(crate) mode: TemplateMode,
}

fn nearest_html_tag_above<'a>(
    entry: &dyn Fn(usize) -> Option<(Namespace, &'a str)>,
    boundary: usize,
    len: usize,
    tags: &[&str],
) -> Option<usize> {
    if len <= boundary + 1 {
        return None;
    }
    for index in (boundary + 1..len).rev() {
        match entry(index) {
            Some((Namespace::Html, tag)) => {
                if tags.contains(&tag) {
                    return Some(index);
                }
                if tag == "template" {
                    return None;
                }
            }
            Some(_) => {}
            None => break,
        }
    }
    None
}

/// The innermost template mode that applies to the next token, together with
/// the stack index of its template (0 for the sentinel of a template
/// fragment). None outside a template, in "in body", or while an HTML table
/// inside the template handles its own table modes.
pub(crate) fn active_template_table_scope<'a>(
    len: usize,
    entry: &dyn Fn(usize) -> Option<(Namespace, &'a str)>,
    modes: &[TemplateMode],
    context_template: bool,
) -> Option<(usize, TemplateMode)> {
    let mode = *modes.last()?;
    if !mode.is_table_mode() {
        return None;
    }
    let mut boundary = None;
    for index in (0..len).rev() {
        if matches!(entry(index), Some((Namespace::Html, "template"))) {
            boundary = Some(index);
            break;
        }
    }
    let boundary = boundary.or_else(|| context_template.then_some(0))?;
    if nearest_html_tag_above(entry, boundary, len, &["table"]).is_some() {
        return None;
    }
    Some((boundary, mode))
}

/// The stack changes of a start tag in a table mode inside a template.
/// Handles the closures and implied parts of the "in table", "in table body",
/// "in row", "in cell", "in caption" and "in column group" modes (WHATWG
/// §13.2.6.4.9–.18). `handled` means the caller inserts the token element
/// itself at the resulting top of the stack without the generic auto-close;
/// `ignore` means the token is dropped after applying the returned stack
/// length and mode (Chrome 159, `codex8`, `codex13`).
pub(crate) fn template_table_start<'a>(
    new_tag: &str,
    boundary: usize,
    len: usize,
    mode: TemplateMode,
    entry: &dyn Fn(usize) -> Option<(Namespace, &'a str)>,
) -> TemplateStartPlan {
    let plain = |len: usize, mode: TemplateMode, handled: bool| TemplateStartPlan {
        handled,
        ignore: false,
        len,
        implied: ImpliedTable::default(),
        mode,
    };
    if !mode.is_table_mode()
        || nearest_html_tag_above(entry, boundary, len, &["table"]).is_some()
    {
        return plain(len, mode, false);
    }
    match mode {
        TemplateMode::InColumnGroup => {
            if new_tag == "col" {
                return plain(len, mode, true);
            }
            if new_tag == "template" {
                return plain(len, mode, false);
            }
            let top_colgroup =
                len > 0 && matches!(entry(len - 1), Some((Namespace::Html, "colgroup")));
            if !top_colgroup {
                let mut plan = plain(len, mode, true);
                plan.ignore = true;
                return plan;
            }
            let new_len = len - 1;
            // Close the column group, switch to "in table" and reprocess the
            // tag; the caller's normal insertion handles the tags that
            // remain unhandled there.
            template_table_start(new_tag, boundary, new_len, TemplateMode::InTable, entry)
        }
        TemplateMode::InTable => {
            if new_tag == "table" {
                let mut plan = plain(len, mode, true);
                plan.ignore = true;
                return plan;
            }
            if matches!(new_tag, "caption" | "colgroup" | "tbody" | "tfoot" | "thead") {
                let mode = match new_tag {
                    "caption" => TemplateMode::InCaption,
                    "colgroup" => TemplateMode::InColumnGroup,
                    _ => TemplateMode::InTableBody,
                };
                return plain(boundary + 1, mode, true);
            }
            if new_tag == "col" {
                let mut plan = plain(boundary + 1, TemplateMode::InColumnGroup, true);
                plan.implied.columns = Some(boundary);
                return plan;
            }
            if new_tag == "tr" {
                let mut plan = plain(boundary + 1, TemplateMode::InRow, true);
                plan.implied.section = Some(boundary);
                return plan;
            }
            if matches!(new_tag, "td" | "th") {
                let mut plan = plain(boundary + 1, TemplateMode::InCell, true);
                plan.implied.section = Some(boundary);
                plan.implied.row = true;
                return plan;
            }
            plain(len, mode, false)
        }
        TemplateMode::InTableBody => {
            if new_tag == "table" {
                let mut plan = plain(len, mode, true);
                plan.ignore = true;
                return plan;
            }
            if matches!(
                new_tag,
                "caption" | "col" | "colgroup" | "tbody" | "tfoot" | "thead"
            ) {
                if let Some(index) =
                    nearest_html_tag_above(entry, boundary, len, &["tbody", "thead", "tfoot"])
                {
                    return template_table_start(
                        new_tag,
                        boundary,
                        index,
                        TemplateMode::InTable,
                        entry,
                    );
                }
                let mut plan = plain(len, mode, true);
                plan.ignore = true;
                return plan;
            }
            if new_tag == "tr" {
                let new_len =
                    nearest_html_tag_above(entry, boundary, len, &["tbody", "thead", "tfoot"])
                        .map_or(boundary + 1, |index| index + 1);
                return plain(new_len, TemplateMode::InRow, true);
            }
            if matches!(new_tag, "td" | "th") {
                let new_len =
                    nearest_html_tag_above(entry, boundary, len, &["tbody", "thead", "tfoot"])
                        .map_or(boundary + 1, |index| index + 1);
                let mut plan = plain(new_len, TemplateMode::InCell, true);
                plan.implied.row = true;
                return plan;
            }
            plain(len, mode, false)
        }
        TemplateMode::InRow => {
            if new_tag == "table" {
                let mut plan = plain(len, mode, true);
                plan.ignore = true;
                return plan;
            }
            if matches!(
                new_tag,
                "caption" | "col" | "colgroup" | "tbody" | "tfoot" | "thead" | "tr"
            ) {
                if let Some(index) = nearest_html_tag_above(entry, boundary, len, &["tr"]) {
                    return template_table_start(
                        new_tag,
                        boundary,
                        index,
                        TemplateMode::InTableBody,
                        entry,
                    );
                }
                let mut plan = plain(len, mode, true);
                plan.ignore = true;
                return plan;
            }
            if matches!(new_tag, "td" | "th") {
                let new_len = nearest_html_tag_above(entry, boundary, len, &["tr"])
                    .map_or(boundary + 1, |index| index + 1);
                return plain(new_len, TemplateMode::InCell, true);
            }
            plain(len, mode, false)
        }
        TemplateMode::InCell => {
            if TABLE_PARTS.contains(&new_tag) {
                if let Some(index) = nearest_html_tag_above(entry, boundary, len, &["td", "th"]) {
                    return template_table_start(
                        new_tag,
                        boundary,
                        index,
                        TemplateMode::InRow,
                        entry,
                    );
                }
                let mut plan = plain(len, mode, true);
                plan.ignore = true;
                return plan;
            }
            plain(len, mode, false)
        }
        TemplateMode::InCaption => {
            if matches!(
                new_tag,
                "caption" | "col" | "colgroup" | "tbody" | "td" | "tfoot" | "th" | "thead" | "tr"
            ) {
                if let Some(index) = nearest_html_tag_above(entry, boundary, len, &["caption"]) {
                    return template_table_start(
                        new_tag,
                        boundary,
                        index,
                        TemplateMode::InTable,
                        entry,
                    );
                }
                let mut plan = plain(len, mode, true);
                plan.ignore = true;
                return plan;
            }
            plain(len, mode, false)
        }
        _ => plain(len, mode, false),
    }
}

/// The stack changes and mode of an end tag in a table mode inside a
/// template. `handled` means the token is consumed; `len` is the new stack
/// length to truncate to. Table end tags close open cells, rows, sections
/// and captions even when no `table` element is open inside the template
/// (Chrome 159, `<template><tr></table>x`).
pub(crate) fn template_table_end<'a>(
    name: &str,
    boundary: usize,
    len: usize,
    mode: TemplateMode,
    entry: &dyn Fn(usize) -> Option<(Namespace, &'a str)>,
) -> TemplateEndPlan {
    let plan = |len: usize, mode: TemplateMode| TemplateEndPlan {
        handled: true,
        len,
        mode,
    };
    if !mode.is_table_mode()
        || nearest_html_tag_above(entry, boundary, len, &["table"]).is_some()
    {
        return TemplateEndPlan {
            handled: false,
            len,
            mode,
        };
    }
    match mode {
        TemplateMode::InColumnGroup => {
            if name == "template" {
                return TemplateEndPlan {
                    handled: false,
                    len,
                    mode,
                };
            }
            let top_colgroup =
                len > 0 && matches!(entry(len - 1), Some((Namespace::Html, "colgroup")));
            if name == "colgroup" {
                return if top_colgroup {
                    plan(len - 1, TemplateMode::InTable)
                } else {
                    plan(len, mode)
                };
            }
            // An unrelated end tag leaves an open column group (Chrome 159).
            if top_colgroup {
                plan(len - 1, TemplateMode::InTable)
            } else {
                plan(len, mode)
            }
        }
        TemplateMode::InCaption => {
            if name == "caption" || name == "table" {
                return if let Some(index) =
                    nearest_html_tag_above(entry, boundary, len, &["caption"])
                {
                    plan(index, TemplateMode::InTable)
                } else {
                    plan(len, mode)
                };
            }
            if matches!(
                name,
                "body"
                    | "col"
                    | "colgroup"
                    | "html"
                    | "tbody"
                    | "td"
                    | "tfoot"
                    | "th"
                    | "thead"
                    | "tr"
            ) {
                return plan(len, mode);
            }
            TemplateEndPlan {
                handled: false,
                len,
                mode,
            }
        }
        TemplateMode::InCell => {
            match name {
                "td" | "th" => {
                    return if let Some(index) =
                        nearest_html_tag_above(entry, boundary, len, &[name])
                    {
                        plan(index, TemplateMode::InRow)
                    } else {
                        plan(len, mode)
                    };
                }
                "tbody" | "tfoot" | "thead" => {
                    // An unmatched section end tag leaves the cell open.
                    if nearest_html_tag_above(entry, boundary, len, &[name]).is_none() {
                        return plan(len, mode);
                    }
                    let Some(index) = nearest_html_tag_above(entry, boundary, len, &["td", "th"])
                    else {
                        return plan(len, mode);
                    };
                    return template_table_end(name, boundary, index, TemplateMode::InRow, entry);
                }
                "table" | "tr" => {
                    let Some(index) = nearest_html_tag_above(entry, boundary, len, &["td", "th"])
                    else {
                        return plan(len, mode);
                    };
                    return template_table_end(name, boundary, index, TemplateMode::InRow, entry);
                }
                "body" | "caption" | "col" | "colgroup" | "html" => return plan(len, mode),
                _ => {}
            }
            TemplateEndPlan {
                handled: false,
                len,
                mode,
            }
        }
        TemplateMode::InRow => {
            match name {
                "tr" => {
                    return if let Some(index) =
                        nearest_html_tag_above(entry, boundary, len, &["tr"])
                    {
                        plan(index, TemplateMode::InTableBody)
                    } else {
                        plan(len, mode)
                    };
                }
                "table" => {
                    let Some(index) = nearest_html_tag_above(entry, boundary, len, &["tr"])
                    else {
                        return plan(len, mode);
                    };
                    return template_table_end(
                        name,
                        boundary,
                        index,
                        TemplateMode::InTableBody,
                        entry,
                    );
                }
                "tbody" | "tfoot" | "thead" => {
                    if nearest_html_tag_above(entry, boundary, len, &[name]).is_none() {
                        return plan(len, mode);
                    }
                    let Some(index) = nearest_html_tag_above(entry, boundary, len, &["tr"])
                    else {
                        return plan(len, mode);
                    };
                    return template_table_end(
                        name,
                        boundary,
                        index,
                        TemplateMode::InTableBody,
                        entry,
                    );
                }
                "body" | "caption" | "col" | "colgroup" | "html" | "td" | "th" => {
                    return plan(len, mode);
                }
                "template" => {}
                _ => {}
            }
            TemplateEndPlan {
                handled: false,
                len,
                mode,
            }
        }
        TemplateMode::InTableBody => {
            match name {
                "tbody" | "tfoot" | "thead" => {
                    return if let Some(index) =
                        nearest_html_tag_above(entry, boundary, len, &[name])
                    {
                        plan(index, TemplateMode::InTable)
                    } else {
                        plan(len, mode)
                    };
                }
                "table" => {
                    return if let Some(index) =
                        nearest_html_tag_above(entry, boundary, len, &["tbody", "tfoot", "thead"])
                    {
                        plan(index, TemplateMode::InTable)
                    } else {
                        plan(len, mode)
                    };
                }
                "body" | "caption" | "col" | "colgroup" | "html" | "td" | "th" | "tr" => {
                    return plan(len, mode);
                }
                "template" => {}
                _ => {}
            }
            TemplateEndPlan {
                handled: false,
                len,
                mode,
            }
        }
        TemplateMode::InTable => {
            match name {
                "table"
                | "body"
                | "caption"
                | "col"
                | "colgroup"
                | "html"
                | "tbody"
                | "td"
                | "tfoot"
                | "th"
                | "thead"
                | "tr" => return plan(len, mode),
                _ => {}
            }
            TemplateEndPlan {
                handled: false,
                len,
                mode,
            }
        }
        _ => TemplateEndPlan {
            handled: false,
            len,
            mode,
        },
    }
}

/// Find the matching open element, innermost first. Each class of end tag
/// walks the stack with its own boundaries (Chrome 159):
///
/// * `</template>` pops everything up to the nearest template.
/// * `</table>`, `</caption>`, `</colgroup>`, `</tr>`, `</td>` and `</th>` use
///   the table scope: a scope element of MathML or SVG does not stop them.
/// * `</p>` uses the button scope, `</li>` the list item scope and the other
///   listed block tags the default scope. `</form>` is handled by the builders:
///   "in body" removes the form element pointer's element from the stack
///   instead of popping up to it.
/// * any other end tag stops at every special HTML element; `</optgroup>`
///   walks through the `option`s.
///
/// A foreign end tag closes its element through foreign scope elements
/// (`<svg><desc><g></svg>` closes the `svg`); an HTML end tag does not look
/// past them. A foreign element can only be the target while no HTML child is
/// open above it, and an unrelated end tag leaves an open column group ("in
/// column group": anything else).
///
/// The tokenizer must stop at exactly the same boundaries as the tree builder
/// or it may parse subsequent HTML script data as CDATA.
/// Formatting elements. Chrome 159 runs the adoption agency for their end
/// tags, which closes the element through open blocks but is stopped by a
/// table; an ordinary tag is ignored at a special element instead.
pub(crate) const FORMATTING_TAGS: &[&str] = &[
    "a", "b", "big", "code", "em", "font", "i", "nobr", "s", "small", "strike", "strong", "tt", "u",
];

pub(crate) fn matching_end_tag<'a>(
    open: impl Iterator<Item = (usize, Namespace, &'a str)>,
    tag: &str,
) -> Option<usize> {
    let (html_scope, foreign_scope) = match tag {
        "template" => (&[][..], false),
        _ if FORMATTING_TAGS.contains(&tag) => (TABLE_SCOPE_HTML, true),
        "table" | "caption" | "colgroup" | "col" | "tr" | "td" | "th" => {
            (TABLE_SCOPE_HTML, false)
        }
        "p" => (BUTTON_SCOPE_HTML, true),
        // "In table": a section closes its open rows and cells too, and needs a
        // section of its own in table scope (Chrome 159).
        "tbody" | "thead" | "tfoot" => (TABLE_SCOPE_HTML, false),
        _ if SCOPED_END_TAGS.contains(&tag) => (SCOPE_HTML, true),
        _ => (SPECIAL_HTML, true),
    };
    walk_end_tag(open, tag, html_scope, foreign_scope, tag == "optgroup")
}

fn walk_end_tag<'a>(
    open: impl Iterator<Item = (usize, Namespace, &'a str)>,
    tag: &str,
    html_scope: &[&str],
    foreign_scope: bool,
    skip_option: bool,
) -> Option<usize> {
    let list_item = tag == "li";
    let mut in_html = false;
    // A scope element of MathML or SVG met in foreign content: the walk goes
    // on looking for a foreign element with that name, but the HTML rules
    // that start at the first HTML element stop at it.
    let mut foreign_scope_above = false;
    let mut innermost = None;
    for (index, namespace, name) in open {
        if innermost.is_none() {
            innermost = Some((index, namespace, name));
        }
        if name == tag && (namespace == Namespace::Html || !in_html) {
            if namespace == Namespace::Html && foreign_scope_above {
                break;
            }
            return Some(index);
        }
        if namespace == Namespace::Html {
            in_html = true;
            let boundary = !(skip_option && name == "option")
                && (html_scope.contains(&name) || (list_item && matches!(name, "ol" | "ul")));
            if boundary {
                break;
            }
        } else if in_html {
            if foreign_scope && is_foreign_scope(namespace, name) {
                break;
            }
        } else if foreign_scope && is_foreign_scope(namespace, name) {
            foreign_scope_above = true;
        }
    }
    match innermost {
        Some((index, Namespace::Html, "colgroup"))
            if !matches!(tag, "colgroup" | "col" | "template") =>
        {
            Some(index)
        }
        _ => None,
    }
}

/// "Has an element in scope" with the default scope: true when the walk from
/// the current node reaches `target` without a scope boundary.
pub(crate) fn scope_contains<'a>(
    open: impl Iterator<Item = (usize, Namespace, &'a str)>,
    target: usize,
) -> bool {
    let mut in_html = false;
    for (index, namespace, name) in open {
        if index == target {
            return true;
        }
        if namespace == Namespace::Html {
            in_html = true;
            if SCOPE_HTML.contains(&name) {
                break;
            }
        } else if in_html || is_foreign_scope(namespace, name) {
            break;
        }
    }
    false
}

/// The open `select` that the start tags `select`, `input`, `hr`, `option`
/// and `optgroup` look for ("in body", Chrome 159): the innermost one when no
/// scope boundary lies above it. Its index, or None.
pub(crate) fn open_select<'a>(
    open: impl Iterator<Item = (usize, Namespace, &'a str)> + Clone,
) -> Option<usize> {
    let target = open
        .clone()
        .find(|&(_, namespace, name)| namespace == Namespace::Html && name == "select")?
        .0;
    scope_contains(open, target).then_some(target)
}

/// Whether a start tag handled by the HTML rules sets the frameset-ok flag of
/// a document to "not ok" (Chrome 159): the other start tags keep a later
/// `frameset` possible. A hidden `input` is the one `input` that keeps it.
pub(crate) fn clears_frameset_ok(name: &str, attrs: &[(String, String)]) -> bool {
    match name {
        "body" | "button" | "dd" | "dt" | "hr" | "iframe" | "img" | "li" | "pre" | "listing"
        | "plaintext" | "select" | "table" | "textarea" | "object" | "applet" | "marquee"
        | "embed" | "keygen" | "wbr" | "area" | "br" | "xmp" => true,
        "input" => !attrs
            .iter()
            .find(|(key, _)| key == "type")
            .is_some_and(|(_, value)| value.eq_ignore_ascii_case("hidden")),
        _ => false,
    }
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
