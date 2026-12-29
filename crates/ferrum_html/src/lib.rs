//! Scratch-built HTML5 parser, entity decoder, and arena DOM for Ferrum Browser.

mod component;
pub use component::{Reaction, ShadowRoot, valid_custom_element_name};
mod control;
pub use control::RangeSpec;
pub mod dom;
mod foreign;
pub mod mutation;
pub mod entities;
pub mod parser;
pub mod tokenizer;
pub mod xml;

pub use dom::{
    is_void_element, CanvasSurface, DocNodeMeta, DocWrapperKind, DoctypeData, Document,
    ElementData, Namespace, Node, NodeId, NodeKind,
};
pub use parser::{
    parse_fragment, parse_fragment_with_context, parse_fragment_with_scripting, parse_html,
    FragmentContext,
};
pub use xml::parse_xml_strict;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_html5_auto_closing_raw_script_and_svg() {
        let html = r#"<!DOCTYPE html>
        <title>Тест &mdash; Ferrum</title>
        <p>First paragraph
        <p>Second &amp; <b>bold</b>
        <ul><li>One<li>Two</ul>
        <table><tr><td>A<td>B</table>
        <svg viewBox="0 0 10 10"><path d="M0 0 L10 10" /><circle r="4" /></svg>
        <canvas id="gl" width="640" height="480"></canvas>
        <script>for (let i = 0; i < 5; i++) { console.log("a < b"); }</script>"#;

        let doc = parse_html(html);
        assert_eq!(doc.title().as_deref(), Some("Тест — Ferrum"));

        let body = doc.body().expect("Should have implicit body");
        let ps = doc.get_elements_by_tag_name(body, "p");
        assert_eq!(ps.len(), 2);
        assert_eq!(doc.text_content(ps[0]).trim(), "First paragraph");
        assert_eq!(doc.text_content(ps[1]).trim(), "Second & bold");

        let lis = doc.get_elements_by_tag_name(body, "li");
        assert_eq!(lis.len(), 2);

        let tbodies = doc.get_elements_by_tag_name(body, "tbody");
        assert_eq!(tbodies.len(), 1);
        let tds = doc.get_elements_by_tag_name(body, "td");
        assert_eq!(tds.len(), 2);

        let canvas = doc.get_element_by_id("gl").expect("Should find #gl canvas");
        let surf = doc.canvas_surfaces.get(&canvas).expect("Canvas surface allocated");
        assert_eq!((surf.width, surf.height), (640, 480));

        let scripts = doc.get_elements_by_tag_name(doc.root(), "script");
        assert_eq!(scripts.len(), 1);
        assert!(doc.text_content(scripts[0]).contains("i < 5"));
    }

    #[test]
    fn node_kind_is_compact_and_standard_namespaces_do_not_allocate() {
        use std::borrow::Cow;

        assert!(
            std::mem::size_of::<NodeKind>() <= 32,
            "NodeKind should stay <= 32 bytes (boxed DoctypeData), got {}",
            std::mem::size_of::<NodeKind>()
        );

        let mut doc = parse_html("<!DOCTYPE html><html><body><div id='a'></div><svg></svg></body></html>");
        let a = doc.get_element_by_id("a").unwrap();
        let el = doc.as_element(a).unwrap();
        assert!(matches!(el.namespace_uri, Some(Cow::Borrowed(dom::HTML_NAMESPACE_URI))));

        let svg_id = doc.create_element_ns(Some(dom::SVG_NAMESPACE_URI), "path", Vec::new());
        let svg_el = doc.as_element(svg_id).unwrap();
        assert!(matches!(svg_el.namespace_uri, Some(Cow::Borrowed(dom::SVG_NAMESPACE_URI))));

        let custom_id = doc.create_element_ns(Some("https://example.test/ns"), "x", Vec::new());
        let custom_el = doc.as_element(custom_id).unwrap();
        assert!(matches!(custom_el.namespace_uri, Some(Cow::Owned(_))));

        let shared = doc.as_element(a).unwrap().clone();
        assert!(shared.ptr_eq(doc.as_element(a).unwrap()));
        doc.set_attribute(a, "data-k", "1");
        assert!(!shared.ptr_eq(doc.as_element(a).unwrap()));

        let dt = doc
            .children(doc.root())
            .into_iter()
            .find(|&c| matches!(doc.nodes[c.0].kind, NodeKind::Doctype(_)))
            .expect("document should have doctype");
        let dt_clone = doc.clone_node(dt, false);
        assert!(doc.is_equal_node(dt, dt_clone));
        assert_eq!(doc.outer_html(dt), "<!DOCTYPE html>");
    }

    #[test]
    fn documents_truncated_in_a_tag_or_comment_match_chrome_159() {
        // Chrome 159 (truncated_probe.py): a document that ends inside a tag
        // has no trace of that tag; text, comments and raw text are flushed.
        const HEAD: &str = "<!doctype html><html><head><meta charset=utf-8></head><body>";
        let body = |html: &str| {
            let doc = parse_html(html);
            let body = doc.body().expect("implicit body");
            doc.inner_html(body)
        };
        for tail in [
            "<div class=\"x",
            "<div class=\"x\"",
            "<div class=x",
            "<div class",
            "<div ",
            "<div",
            "<div class=",
            "<div class=\"x\"/",
            "<div class=\"x\" x",
            "<div a=b=c",
            "<div a=\"b\"c=\"d\"",
            "<img src=\"x",
            "<input value=\"a",
            "<a href=\"x",
            "<div a=\"&#x",
            "<div a=\"x\" b=",
            "<div a=\"",
        ] {
            assert_eq!(body(&format!("{HEAD}{tail}")), "", "{tail:?}");
        }
        // The elements opened before the cut stay, without the cut tag.
        assert_eq!(body(&format!("{HEAD}<svg><a href=\"x")), "<svg></svg>");
        assert_eq!(body(&format!("{HEAD}<select><option")), "<select></select>");
        assert_eq!(body(&format!("{HEAD}a<div class=\"x")), "a");
        assert_eq!(body(&format!("{HEAD}<")), "&lt;");
        assert_eq!(body(&format!("{HEAD}</")), "&lt;/");
        assert_eq!(body(&format!("{HEAD}<!-- c")), "<!-- c-->");
        assert_eq!(body(&format!("{HEAD}<!-")), "<!----->");
        assert_eq!(body(&format!("{HEAD}<!")), "<!---->");
        assert_eq!(body(&format!("{HEAD}<![CDATA[x")), "<!--[CDATA[x-->");
        assert_eq!(body(&format!("{HEAD}<style>a")), "<style>a</style>");
        assert_eq!(
            body(&format!("{HEAD}<div class=\"x\">text")),
            "<div class=\"x\">text</div>"
        );
        assert_eq!(body(&format!("{HEAD}<p>a</p")), "<p>a</p>");
    }

    #[test]
    fn raw_text_without_end_tag_is_marked() {
        // The content stays in the DOM and the element is marked, so such a
        // script is never executed; in `<head>` the rule is the same.
        let doc = parse_html(
            "<!doctype html><body><p>1<script>window.__s=2</script><p>2<script>window.__t=3",
        );
        let flags: Vec<(String, bool)> = doc
            .get_elements_by_tag_name(doc.root(), "script")
            .into_iter()
            .map(|id| {
                (
                    doc.text_content(id),
                    doc.as_element(id)
                        .is_some_and(|el| el.raw_text_unterminated),
                )
            })
            .collect();
        assert_eq!(
            flags,
            [
                ("window.__s=2".to_owned(), false),
                ("window.__t=3".to_owned(), true),
            ]
        );
        let doc = parse_html(
            "<!doctype html><head><title>a</title><style>a</style></head><body><textarea>a",
        );
        for (tag, expected) in [("title", false), ("style", false), ("textarea", true)] {
            let id = doc.get_elements_by_tag_name(doc.root(), tag)[0];
            assert_eq!(
                doc.as_element(id)
                    .is_some_and(|el| el.raw_text_unterminated),
                expected,
                "{tag}"
            );
        }
        let doc = parse_html("<!doctype html><head><title>a");
        let id = doc.get_elements_by_tag_name(doc.root(), "title")[0];
        assert!(
            doc.as_element(id)
                .is_some_and(|el| el.raw_text_unterminated)
        );
    }

    #[test]
    fn svg_cdata_round_trips_as_escaped_text_even_in_script_and_style() {
        let mut doc = parse_html("<!doctype html><body><svg></svg>");
        for tag in ["svg", "g", "title", "script", "style", "foreignObject", "desc"] {
            let id = doc.create_element(tag, Namespace::Svg, vec![]);
            doc.set_inner_html(id, "<![CDATA[a < b & c]]>");
            assert_eq!(doc.text_content(id), "a < b & c", "{tag}");
            assert_eq!(doc.inner_html(id), "a &lt; b &amp; c", "{tag}");
            assert!(doc.outer_html(id).contains(">a &lt; b &amp; c</"), "{tag}");
        }
    }

    #[test]
    fn foreign_fragment_resumes_its_context_after_html_breakout() {
        for ns in [Namespace::Svg, Namespace::MathMl] {
            for (html, expected) in [
                ("<div></div><![CDATA[x]]>", "<div></div>x"),
                ("<br><![CDATA[x]]>", "<br>x"),
                ("<g><div></div><![CDATA[x]]>", "<g></g><div></div>x"),
                ("<div><![CDATA[x]]></div><![CDATA[y]]>", "<div><!--[CDATA[x]]--></div>y"),
                ("<b></b><script><![CDATA[x]]></script>", "<b></b><script>x</script>"),
            ] {
                let doc = parse_fragment(html, ns);
                assert_eq!(doc.inner_html(doc.root()), expected, "{ns:?} {html}");
            }
        }
        let doc = parse_fragment("<div></div><![CDATA[x]]>", Namespace::Html);
        assert_eq!(doc.inner_html(doc.root()), "<div></div><!--[CDATA[x]]-->");
    }

    #[test]
    fn malformed_end_tags_do_not_escape_an_integration_point_from_html() {
        for child in ["table", "template", "div", "span", "p", "table><tbody><tr><td"] {
            for end in ["</foreignObject>", "</svg>", "</template>", "</table>"] {
                let html = format!("<svg><foreignObject><{child}>{end}<script><![CDATA[x]]></script>");
                let doc = parse_html(&format!("<!doctype html><body>{html}"));
                let fragment = parse_fragment(&html, Namespace::Html);
                for serialized in [doc.inner_html(doc.body().unwrap()), fragment.inner_html(fragment.root())] {
                    assert!(serialized.contains("<script><![CDATA[x]]></script>"), "{html} => {serialized}");
                }
            }
        }
        let closed = parse_fragment(
            "<svg><foreignObject><div></div></foreignObject><script><![CDATA[x]]></script></svg>",
            Namespace::Html,
        );
        assert!(closed.inner_html(closed.root()).contains("<script>x</script>"));
    }

    #[test]
    fn html_auto_closing_stays_inside_foreign_integration_points() {
        let check = |markup: &str, expected: &str| {
            let doc = parse_html(&format!("<!doctype html><body>{markup}"));
            let fragment = parse_fragment(markup, Namespace::Html);
            let actual = [doc.inner_html(doc.body().unwrap()), fragment.inner_html(fragment.root())];
            assert_eq!(actual, [expected, expected], "{markup}");
        };
        for (outer, inner) in [("p", "div"), ("p", "p"), ("li", "li"), ("dt", "dd"), ("dd", "dt")] {
            for (root, point) in [("svg", "foreignObject"), ("svg", "desc"), ("svg", "title"), ("math", "mtext")] {
                let markup = format!("<{outer}><{root}><{point}><{inner}>x</{inner}></{point}></{root}>y");
                check(&markup, &format!("{markup}</{outer}>"));
            }
        }
        check(
            "<p><svg><foreignObject><p>a<div>x</div></foreignObject></svg>y",
            "<p><svg><foreignObject><p>a</p><div>x</div></foreignObject></svg>y</p>",
        );
    }

    #[test]
    fn svg_under_annotation_xml_does_not_depend_on_encoding() {
        for encoding in ["", " encoding='application/xml'", " encoding='text/html'"] {
            let markup = format!("<math><annotation-xml id=a{encoding}><svg><circle/></svg></annotation-xml></math>");
            let mut doc = parse_html(&markup);
            let fragment = parse_fragment(&markup, Namespace::Html);
            let a = doc.get_element_by_id("a").unwrap();
            let namespaces = |tree: &Document| {
                ["svg", "circle"].map(|tag| {
                    let id = tree.get_elements_by_tag_name(tree.root(), tag)[0];
                    tree.as_element(id).unwrap().namespace
                })
            };
            let parsed = namespaces(&doc);
            let parsed_fragment = namespaces(&fragment);
            doc.set_inner_html(a, "<svg><circle/></svg><x></x>");
            let x = doc.get_elements_by_tag_name(a, "x")[0];
            let other = if encoding.contains("text/html") { Namespace::Html } else { Namespace::MathMl };
            assert_eq!(doc.as_element(x).unwrap().namespace, other);
            assert_eq!([parsed, parsed_fragment, namespaces(&doc)], [[Namespace::Svg; 2]; 3], "{markup}");
        }
        let doc = parse_html("<math><annotation-xml><x><svg><circle/></svg></x></annotation-xml></math>");
        let circle = doc.get_elements_by_tag_name(doc.root(), "circle")[0];
        assert_eq!(doc.as_element(circle).unwrap().namespace, Namespace::MathMl);
    }

    #[test]
    fn table_parts_need_a_table_context() {
        // Chrome 159 (root_tags_159.py): a table part outside a table is an
        // ignored parse error; its content stays where it was.
        for (markup, expected) in [
            ("<td>x", "x"),
            ("<tr>x", "x"),
            ("<th>x", "x"),
            ("<tbody>x", "x"),
            ("<thead>x", "x"),
            ("<tfoot>x", "x"),
            ("<caption>x", "x"),
            ("<col>", ""),
            ("<colgroup>x", "x"),
            ("<div><td>x</div>", "<div>x</div>"),
            ("<table></table><tr>a", "<table></table>a"),
            ("<table><td>a</table><td>b", "<table><tbody><tr><td>a</td></tr></tbody></table>b"),
            (
                "<table><tr><td>a</td></tr></table><td>b",
                "<table><tbody><tr><td>a</td></tr></tbody></table>b",
            ),
            (
                "<td>a<table><tr><td>b</td></tr></table><td>c",
                "a<table><tbody><tr><td>b</td></tr></tbody></table>c",
            ),
            ("<table><col><tr><td>a</td></tr></table>", "<table><colgroup><col></colgroup><tbody><tr><td>a</td></tr></tbody></table>"),
            (
                "<table><colgroup><col></colgroup><tr><td>a</td></tr></table>",
                "<table><colgroup><col></colgroup><tbody><tr><td>a</td></tr></tbody></table>",
            ),
            (
                "<table><colgroup></colgroup><col><tr><td>a</td></tr></table>",
                "<table><colgroup></colgroup><colgroup><col></colgroup><tbody><tr><td>a</td></tr></tbody></table>",
            ),
            // Chrome 159 (colclose_body_159.py): the next table part closes
            // the column group; captions and sections clear back to the table.
            (
                "<table><col><tbody><tr><td>x</td></tr></tbody></table>",
                "<table><colgroup><col></colgroup><tbody><tr><td>x</td></tr></tbody></table>",
            ),
            ("<table><col><caption>c", "<table><colgroup><col></colgroup><caption>c</caption></table>"),
            ("<table><col><thead><tr><td>x", "<table><colgroup><col></colgroup><thead><tr><td>x</td></tr></thead></table>"),
            ("<table><col><tfoot><tr><td>f", "<table><colgroup><col></colgroup><tfoot><tr><td>f</td></tr></tfoot></table>"),
            (
                "<table><colgroup><col><tbody><tr><td>x</td></tr></tbody></table>",
                "<table><colgroup><col></colgroup><tbody><tr><td>x</td></tr></tbody></table>",
            ),
            ("<table><colgroup><td>x", "<table><colgroup></colgroup><tbody><tr><td>x</td></tr></tbody></table>"),
            ("<table><colgroup><tr><td>x", "<table><colgroup></colgroup><tbody><tr><td>x</td></tr></tbody></table>"),
            (
                "<table><col><colgroup><col></colgroup><tr><td>x",
                "<table><colgroup><col></colgroup><colgroup><col></colgroup><tbody><tr><td>x</td></tr></tbody></table>",
            ),
            ("<table><caption>a<caption>b", "<table><caption>a</caption><caption>b</caption></table>"),
            (
                "<table><tr><td>a<caption>c</caption><td>b",
                "<table><tbody><tr><td>a</td></tr></tbody><caption>c</caption><tbody><tr><td>b</td></tr></tbody></table>",
            ),
            (
                "<table><tbody><tr><td>a</td></tr><tbody><tr><td>b",
                "<table><tbody><tr><td>a</td></tr></tbody><tbody><tr><td>b</td></tr></tbody></table>",
            ),
            // Chrome 159 (colgroup_span_159.py): a stray element leaves the
            // column group; each later `col` clears back to the table and
            // gets a column group of its own. Chrome fosters the `span`
            // before the table; Ferrum keeps it inside the table.
            (
                "<table><colgroup><span style=\"display:contents\"><col style=\"width:50px\"></span><col></colgroup><tr><td id=\"a\">1</td><td id=\"b\">2</td></tr></table>",
                "<table><colgroup></colgroup><span style=\"display:contents\"></span><colgroup><col style=\"width:50px\"></colgroup><colgroup><col></colgroup><tbody><tr><td id=\"a\">1</td><td id=\"b\">2</td></tr></tbody></table>",
            ),
            (
                "<table><colgroup><div>d</div><col style=\"width:50px\"><col></colgroup><tr><td>1</td></tr></table>",
                "<table><colgroup></colgroup><div>d</div><colgroup><col style=\"width:50px\"><col></colgroup><tbody><tr><td>1</td></tr></tbody></table>",
            ),
            (
                "<table><colgroup><span></span><col style=\"width:50px\"><col></colgroup><tr><td>1</td></tr></table>",
                "<table><colgroup></colgroup><span></span><colgroup><col style=\"width:50px\"><col></colgroup><tbody><tr><td>1</td></tr></tbody></table>",
            ),
            // Text and an unrelated end tag leave the column group as well;
            // whitespace does not.
            ("<table><colgroup>x<col></colgroup>", "<table><colgroup></colgroup>x<colgroup><col></colgroup></table>"),
            ("<table><colgroup></span><col></colgroup>", "<table><colgroup></colgroup><colgroup><col></colgroup></table>"),
            ("<table><colgroup> <col></colgroup>", "<table><colgroup> <col></colgroup></table>"),
            // Chrome 159 (colgroup_template_159.py): a `template` stays in the
            // group and the group resumes after it; a comment stays too.
            // `script`, `style` and `<input type=hidden>` close the group and
            // go under the table; the next `col` opens a new group.
            (
                "<table><colgroup><template id=t></template><col></colgroup></table>",
                "<table><colgroup><template id=\"t\"></template><col></colgroup></table>",
            ),
            (
                "<table><colgroup><template><col></template></colgroup></table>",
                "<table><colgroup><template><col></template></colgroup></table>",
            ),
            (
                "<table><colgroup><template></template><tr><td>1</td></tr></table>",
                "<table><colgroup><template></template></colgroup><tbody><tr><td>1</td></tr></tbody></table>",
            ),
            (
                "<table><colgroup><col><template></template><col></colgroup><tr><td>1</td></tr></table>",
                "<table><colgroup><col><template></template><col></colgroup><tbody><tr><td>1</td></tr></tbody></table>",
            ),
            (
                "<table><colgroup><script>1</script><col></colgroup></table>",
                "<table><colgroup></colgroup><script>1</script><colgroup><col></colgroup></table>",
            ),
            (
                "<table><colgroup><style>1</style><col></colgroup></table>",
                "<table><colgroup></colgroup><style>1</style><colgroup><col></colgroup></table>",
            ),
            (
                "<table><colgroup><input type=hidden><col></colgroup></table>",
                "<table><colgroup></colgroup><input type=\"hidden\"><colgroup><col></colgroup></table>",
            ),
            (
                "<table><colgroup><!--c--><col></colgroup></table>",
                "<table><colgroup><!--c--><col></colgroup></table>",
            ),
        ] {
            let doc = parse_html(&format!("<!doctype html><body>{markup}"));
            let fragment = parse_fragment(markup, Namespace::Html);
            assert_eq!(
                [doc.inner_html(doc.body().unwrap()), fragment.inner_html(fragment.root())],
                [expected.to_owned(), expected.to_owned()],
                "{markup}"
            );
        }
        // Chrome 159 (table_fragment_159.py): a table-ish context element
        // supplies the parts it implies and drops the ones it cannot take.
        let mut doc = parse_html("<!doctype html><body>");
        for (tag, source, expected) in [
            ("table", "<tr><td>a</td></tr>", "<tbody><tr><td>a</td></tr></tbody>"),
            ("table", "<td>x", "<tbody><tr><td>x</td></tr></tbody>"),
            ("table", "<tbody><tr><td>a</td></tr></tbody>", "<tbody><tr><td>a</td></tr></tbody>"),
            ("table", "<caption>c", "<caption>c</caption>"),
            ("table", "<col>", "<colgroup><col></colgroup>"),
            ("table", "<colgroup><col></colgroup>", "<colgroup><col></colgroup>"),
            ("table", "<col><tbody><tr><td>x</td></tr></tbody>", "<colgroup><col></colgroup><tbody><tr><td>x</td></tr></tbody>"),
            ("table", "<col><caption>c", "<colgroup><col></colgroup><caption>c</caption>"),
            ("table", "<colgroup><col><tbody><tr><td>x</td></tr></tbody>", "<colgroup><col></colgroup><tbody><tr><td>x</td></tr></tbody>"),
            ("table", "<col><tr><td>x", "<colgroup><col></colgroup><tbody><tr><td>x</td></tr></tbody>"),
            ("table", "<colgroup><template id=t></template><col></colgroup>", "<colgroup><template id=\"t\"></template><col></colgroup>"),
            ("table", "<colgroup><template><col></template></colgroup>", "<colgroup><template><col></template></colgroup>"),
            ("table", "<colgroup><script>1</script><col></colgroup>", "<colgroup></colgroup><script>1</script><colgroup><col></colgroup>"),
            ("table", "<div>d</div>", "<div>d</div>"),
            ("tbody", "<tr><td>a</td></tr>", "<tr><td>a</td></tr>"),
            ("tbody", "<td>x", "<tr><td>x</td></tr>"),
            ("tbody", "<caption>c", "c"),
            ("tbody", "<col>", ""),
            ("tr", "<tr><td>a</td></tr>", "<td>a</td>"),
            ("tr", "<td>x", "<td>x</td>"),
            ("tr", "<tbody><tr><td>a</td></tr></tbody>", "<td>a</td>"),
            ("td", "<tr><td>a</td></tr>", "a"),
            ("td", "<td>x", "x"),
            ("caption", "<tr><td>a</td></tr>", "a"),
            ("colgroup", "<col>", "<col>"),
            ("select", "<tr><td>a</td></tr>", "a"),
            ("select", "<td>x", "x"),
        ] {
            let el = doc.create_element(tag, Namespace::Html, vec![]);
            doc.set_inner_html(el, source);
            assert_eq!(doc.inner_html(el), expected, "{tag} <- {source}");
        }
    }

    #[test]
    fn root_tags_never_open_an_element() {
        // Chrome 159 (root_tags_159.py): a second `<body>` only adds its
        // missing attributes, `<head>` is dropped once content exists, a
        // later `<html>` adds its attributes, and the current node stays.
        let body = |doc: &Document| doc.body().unwrap();
        let doc = parse_html("<!doctype html><body class=orig><div><p>x<body class=added id=b2>y");
        assert_eq!(doc.get_attribute(body(&doc), "class").as_deref(), Some("orig"));
        assert_eq!(doc.get_attribute(body(&doc), "id").as_deref(), Some("b2"));
        assert_eq!(doc.inner_html(body(&doc)), "<div><p>xy</p></div>");
        let doc = parse_html("<!doctype html><body class=orig><p>x<body class=added>y");
        assert_eq!(doc.get_attribute(body(&doc), "class").as_deref(), Some("orig"));
        assert_eq!(doc.inner_html(body(&doc)), "<p>xy</p>");

        let doc = parse_html("<!doctype html><!--c-->  <head x=1><title>t</title>");
        assert_eq!(doc.get_attribute(doc.head().unwrap(), "x").as_deref(), Some("1"));
        let doc = parse_html("<!doctype html><body><div>d</div><head x=1><title>t</title>");
        assert_eq!(doc.get_attribute(doc.head().unwrap(), "x"), None);
        assert_eq!(doc.inner_html(body(&doc)), "<div>d</div><title>t</title>");
        // A `<body>` before any head content leaves "before head" as well.
        let doc = parse_html("<!doctype html><body class=b><head id=h><title>t</title></head><p>x");
        assert_eq!(doc.get_attribute(doc.head().unwrap(), "id"), None);
        assert_eq!(doc.inner_html(doc.head().unwrap()), "");
        assert_eq!(doc.get_attribute(body(&doc), "class").as_deref(), Some("b"));
        assert_eq!(doc.inner_html(body(&doc)), "<title>t</title><p>x</p>");

        let html = |doc: &Document| doc.document_element().unwrap();
        let doc = parse_html("<!doctype html><html lang=en><body class=orig><p>x<html x=1>y");
        assert_eq!(doc.get_attribute(html(&doc), "lang").as_deref(), Some("en"));
        assert_eq!(doc.get_attribute(html(&doc), "x").as_deref(), Some("1"));
        assert_eq!(doc.inner_html(body(&doc)), "<p>xy</p>");

        // Inside an integration point they keep the foreign subtree; `head`
        // and `body` also break out of plain foreign content first.
        let doc = parse_html(
            "<!doctype html><body><svg><foreignObject><body class=b>x</body></foreignObject><script>1</script></svg>",
        );
        assert_eq!(doc.get_attribute(body(&doc), "class").as_deref(), Some("b"));
        assert_eq!(doc.inner_html(body(&doc)), "<svg><foreignObject>x</foreignObject><script>1</script></svg>");
        let doc = parse_html("<!doctype html><body><svg><foreignObject><head x=1>y</head></foreignObject></svg>");
        assert_eq!(doc.get_attribute(doc.head().unwrap(), "x"), None);
        let doc = parse_html("<!doctype html><body><svg><g><head></head><body class=b>x");
        assert_eq!(doc.get_attribute(body(&doc), "class").as_deref(), Some("b"));
        assert_eq!(doc.inner_html(body(&doc)), "<svg><g></g></svg>x");

        // Chrome 159 ignores `html`/`head`/`body`/`frame` in a fragment and
        // keeps their content.
        let mut doc = parse_html("<!doctype html><body>");
        for context in ["div", "body", "li", "p", "span", "td", "template"] {
            for (source, expected) in [
                ("<body class=b>x", "x"),
                ("<head x=1>y", "y"),
                ("<html x=1>y", "y"),
                ("<frame>x", "x"),
                ("<body>x</body>y", "xy"),
            ] {
                let el = doc.create_element(context, Namespace::Html, vec![]);
                doc.set_inner_html(el, source);
                assert_eq!(doc.inner_html(el), expected, "{context} <- {source}");
                assert_eq!(doc.get_attribute(el, "class"), None, "{context} <- {source}");
                assert_eq!(doc.get_attribute(el, "x"), None, "{context} <- {source}");
            }
        }
        for context in ["foreignObject", "desc", "title"] {
            for (source, expected) in [
                ("<body class=b>x", "x"),
                ("<head>x", "x"),
                ("<html x=1>y", "y"),
                ("<td>x<![CDATA[y]]>", "xy"),
                ("<p>a<br><![CDATA[y]]>", "<p>a<br><!--[CDATA[y]]--></p>"),
                ("<p>a<div>b</div><![CDATA[y]]>", "<p>a</p><div>b</div>y"),
            ] {
                let el = doc.create_element(context, Namespace::Svg, vec![]);
                doc.set_inner_html(el, source);
                assert_eq!(doc.inner_html(el), expected, "{context} <- {source}");
            }
        }
    }

    #[test]
    fn html_ancestors_close_foreign_subtrees_like_chrome_159() {
        // Chrome 159 (ancestor_close_159.py: an end tag that closes an HTML ancestor also closes the unclosed foreign subtree inside it, so the next raw text element is HTML again; a scope boundary keeps the ancestor and the subtree open): the same in a document and in a fragment.
        let check = |markup: &str, expected: &str| {
            let doc = parse_html(&format!("<!doctype html><body>{markup}"));
            let fragment = parse_fragment(markup, Namespace::Html);
            assert_eq!(
                [doc.inner_html(doc.body().unwrap()), fragment.inner_html(fragment.root())],
                [expected.to_owned(), expected.to_owned()],
                "{markup}"
            );
        };
        check("<div><svg></div><textarea>a<b>c</textarea>", "<div><svg></svg></div><textarea>a&lt;b&gt;c</textarea>");
        check("<div><svg></div><title>a<b>c</title>", "<div><svg></svg></div><title>a&lt;b&gt;c</title>");
        check("<p><svg></p><textarea>a<b>c</textarea>", "<p><svg></svg></p><textarea>a&lt;b&gt;c</textarea>");
        check("<ul><li><svg></li><li><textarea>a<b>c</textarea>", "<ul><li><svg></svg></li><li><textarea>a&lt;b&gt;c</textarea></li></ul>");
        check("<table><tr><td><svg></td></tr></table><textarea>a<b>c</textarea>", "<table><tbody><tr><td><svg></svg></td></tr></tbody></table><textarea>a&lt;b&gt;c</textarea>");
        check("<div><math></div><textarea>a<b>c</textarea>", "<div><math></math></div><textarea>a&lt;b&gt;c</textarea>");
        check("<div><svg><desc></div><textarea>a<b>c</textarea>", "<div><svg><desc><textarea>a&lt;b&gt;c</textarea></desc></svg></div>");
        check("<template><svg></template><textarea>a<b>c</textarea>", "<template><svg></svg></template><textarea>a&lt;b&gt;c</textarea>");
        check("<div><svg></span><textarea>a<b>c</textarea>", "<div><svg><textarea>a</textarea></svg><b>c</b></div>");
        check("<div><svg></div><script>a<b>c</script>", "<div><svg></svg></div><script>a<b>c</script>");
        check("<div><svg></div><style>a<b>c</style>", "<div><svg></svg></div><style>a<b>c</style>");
        check("<div><svg></div><![CDATA[x]]><textarea>t</textarea>", "<div><svg></svg></div><!--[CDATA[x]]--><textarea>t</textarea>");
        check("<div><svg><g></div><textarea>a<b>c</textarea>", "<div><svg><g></g></svg></div><textarea>a&lt;b&gt;c</textarea>");
        check("<span><svg></span><textarea>a<b>c</textarea>", "<span><svg></svg></span><textarea>a&lt;b&gt;c</textarea>");
        check("<div><svg></div><xmp>a<b>c</xmp>", "<div><svg></svg></div><xmp>a<b>c</xmp>");
        check("<option><svg></option><textarea>a<b>c</textarea>", "<option><svg></svg></option><textarea>a&lt;b&gt;c</textarea>");
        check("<div><object></div><textarea>a<b>c</textarea>", "<div><object><textarea>a&lt;b&gt;c</textarea></object></div>");
        check("<div><marquee></div><textarea>a<b>c</textarea>", "<div><marquee><textarea>a&lt;b&gt;c</textarea></marquee></div>");
        check("<div><math><mtext></div><textarea>a<b>c</textarea>", "<div><math><mtext><textarea>a&lt;b&gt;c</textarea></mtext></math></div>");
        check("<div><svg><title></div><textarea>a<b>c</textarea>", "<div><svg><title><textarea>a&lt;b&gt;c</textarea></title></svg></div>");
        check("<div><math><mi></div><textarea>a<b>c</textarea>", "<div><math><mi><textarea>a&lt;b&gt;c</textarea></mi></math></div>");
        check("<div><math><annotation-xml encoding=text/html></div><textarea>a<b>c</textarea>", "<div><math><annotation-xml encoding=\"text/html\"><textarea>a&lt;b&gt;c</textarea></annotation-xml></math></div>");
        check("<div><math><annotation-xml encoding=application/xml></div><textarea>a<b>c</textarea>", "<div><math><annotation-xml encoding=\"application/xml\"><textarea>a</textarea></annotation-xml></math><b>c</b></div>");
        check("<div><object><p></div><textarea>a<b>c</textarea>", "<div><object><p><textarea>a&lt;b&gt;c</textarea></p></object></div>");
        check("<div><svg><foreignObject><p></div><textarea>a<b>c</textarea>", "<div><svg><foreignObject><p><textarea>a&lt;b&gt;c</textarea></p></foreignObject></svg></div>");
        check("<div><math><ms></div><textarea>a<b>c</textarea>", "<div><math><ms><textarea>a&lt;b&gt;c</textarea></ms></math></div>");
}

    #[test]
    fn implied_end_tags_stop_at_scope_boundaries_like_chrome_159() {
        // Chrome 159 (scope_close_159.py: a `p`, `li`, `dt` or `dd` is not closed through an element of its scope such as `object`, `button` or `marquee`; the new element goes inside): the same in a document and in a fragment.
        let check = |markup: &str, expected: &str| {
            let doc = parse_html(&format!("<!doctype html><body>{markup}"));
            let fragment = parse_fragment(markup, Namespace::Html);
            assert_eq!(
                [doc.inner_html(doc.body().unwrap()), fragment.inner_html(fragment.root())],
                [expected.to_owned(), expected.to_owned()],
                "{markup}"
            );
        };
        check("<p>x<div>y</div>", "<p>x</p><div>y</div>");
        check("<p>x<object><div>y</div>", "<p>x<object><div>y</div></object></p>");
        check("<p>x<button><div>y</div>", "<p>x<button><div>y</div></button></p>");
        check("<p>x<marquee><div>y</div>", "<p>x<marquee><div>y</div></marquee></p>");
        check("<p>x<applet><div>y</div>", "<p>x<applet><div>y</div></applet></p>");
        check("<p>x<object></object><div>y</div>", "<p>x<object></object></p><div>y</div>");
        check("<ul><li>a<object><li>b", "<ul><li>a<object><li>b</li></object></li></ul>");
        check("<ul><li>a<button><li>b", "<ul><li>a<button><li>b</li></button></li></ul>");
        check("<dl><dt>a<object><dd>b", "<dl><dt>a<object><dd>b</dd></object></dt></dl>");
        check("<dl><dt>a<marquee><dd>b", "<dl><dt>a<marquee><dd>b</dd></marquee></dt></dl>");
        check("<p>x<button><p>y", "<p>x<button><p>y</p></button></p>");
        check("<p>x<object><p>y", "<p>x<object><p>y</p></object></p>");
        check("<ul><li>a<button><li>b<li>c", "<ul><li>a<button><li>b</li><li>c</li></button></li></ul>");
        check("<div><object><p>a</div><p>b", "<div><object><p>a</p><p>b</p></object></div>");
        check("<div><button><p>a</div>", "<div><button><p>a</p></button></div>");
        check("<select><option>a<object><option>b", "<select><option>a<object><option>b</option></object></option></select>");
        check("<div><object><h1>t</h1>", "<div><object><h1>t</h1></object></div>");
        check("<div><object><li>x", "<div><object><li>x</li></object></div>");
        check("<div><marquee><blockquote>x", "<div><marquee><blockquote>x</blockquote></marquee></div>");
}

    // END-TAG-TESTS-START
    #[test]
    fn template_and_void_end_tags_follow_chrome_159() {
        // Chrome 159 (template_close_159.py: "in template" ignores every end tag but `</template>`, which pops up to the nearest template; void end tags are dropped and `</br>` is a `<br>`).
        // Left out: 1 case that need foster parenting (not modeled yet).
        // Left out: 1 case that need table insertion modes: `</table>` without a table closes the open row and section (not modeled yet).
        let mut failures = Vec::new();
        macro_rules! check {
            ($markup:expr, $doc:expr, $frag:expr) => {
                let doc = parse_html(&format!("<!doctype html><body>{}", $markup));
                let fragment = parse_fragment($markup, Namespace::Html);
                let actual = [
                    doc.inner_html(doc.body().unwrap()),
                    fragment.inner_html(fragment.root()),
                ];
                let expected = [$doc.to_owned(), $frag.to_owned()];
                if actual != expected {
                    failures.push(format!(
                        "{}\n  doc: {}\n   vs: {}\n frag: {}\n   vs: {}",
                        $markup, actual[0], expected[0], actual[1], expected[1]
                    ));
                }
            };
        }
        macro_rules! in_template {
            ($markup:expr, $expected:expr) => {{
                let context = FragmentContext {
                    namespace: Namespace::Html,
                    tag_name: "template",
                    attrs: &[],
                };
                let fragment = parse_fragment_with_context($markup, context);
                let actual = fragment.inner_html(fragment.root());
                if actual != $expected {
                    failures.push(format!("{} (template)
  got: {}
   vs: {}", $markup, actual, $expected));
                }
            }};
        }
        check!("<div><template></div><textarea>a<b>c</textarea>", "<div><template><textarea>a&lt;b&gt;c</textarea></template></div>", "<div><template><textarea>a&lt;b&gt;c</textarea></template></div>");
        check!("<div><template></div>x", "<div><template>x</template></div>", "<div><template>x</template></div>");
        check!("<div><template><template></div>x", "<div><template><template>x</template></template></div>", "<div><template><template>x</template></template></div>");
        check!("<div><template>x<div>y</div>z</div><p>q", "<div><template>x<div>y</div>z<p>q</p></template></div>", "<div><template>x<div>y</div>z<p>q</p></template></div>");
        check!("<object><template></object>x", "<object><template>x</template></object>", "<object><template>x</template></object>");
        check!("<object><template></object><textarea>a<b>c</textarea>", "<object><template><textarea>a&lt;b&gt;c</textarea></template></object>", "<object><template><textarea>a&lt;b&gt;c</textarea></template></object>");
        check!("<table><template></table>x", "<table><template>x</template></table>", "<table><template>x</template></table>");
        check!("<table><tr><td><template></table>x", "<table><tbody><tr><td><template>x</template></td></tr></tbody></table>", "<table><tbody><tr><td><template>x</template></td></tr></tbody></table>");
        check!("<table><template><div>x</div>y</table>z", "<table><template><div>x</div>yz</template></table>", "<table><template><div>x</div>yz</template></table>");
        check!("<div><template></span>x", "<div><template>x</template></div>", "<div><template>x</template></div>");
        check!("<div><template></template></div>x", "<div><template></template></div>x", "<div><template></template></div>x");
        check!("<div><template></body>", "<div><template></template></div>", "<div><template></template></div>");
        check!("<ul><li><template></li><li>x", "<ul><li><template><li>x</li></template></li></ul>", "<ul><li><template><li>x</li></template></li></ul>");
        check!("<p><template><hr>", "<p><template><hr></template></p>", "<p><template><hr></template></p>");
        check!("<select><option><template></option><option>x", "<select><option><template><option>x</option></template></option></select>", "<select><option><template><option>x</option></template></option></select>");
        check!("<table><colgroup><template></colgroup><col>", "<table><colgroup><template><col></template></colgroup></table>", "<table><colgroup><template><col></template></colgroup></table>");
        check!("<table><colgroup><template></span>", "<table><colgroup><template></template></colgroup></table>", "<table><colgroup><template></template></colgroup></table>");
        check!("<table><colgroup><col></col><col>", "<table><colgroup><col><col></colgroup></table>", "<table><colgroup><col><col></colgroup></table>");
        check!("<table><colgroup><col></col>", "<table><colgroup><col></colgroup></table>", "<table><colgroup><col></colgroup></table>");
        check!("<table><colgroup></span><col>", "<table><colgroup></colgroup><colgroup><col></colgroup></table>", "<table><colgroup></colgroup><colgroup><col></colgroup></table>");
        check!("<template><table><tr><td></template>x", "<template><table><tbody><tr><td></td></tr></tbody></table></template>x", "<template><table><tbody><tr><td></td></tr></tbody></table></template>x");
        check!("<div><object><template></div><textarea>a<b>c</textarea>", "<div><object><template><textarea>a&lt;b&gt;c</textarea></template></object></div>", "<div><object><template><textarea>a&lt;b&gt;c</textarea></template></object></div>");
        check!("<div><object><template></template></div>", "<div><object><template></template></object></div>", "<div><object><template></template></object></div>");
        check!("<template><div></template>x", "<template><div></div></template>x", "<template><div></div></template>x");
        check!("<div><svg></body><textarea>a<b>c</textarea>", "<div><svg><textarea>a</textarea></svg><b>c</b></div>", "<div><svg><textarea>a</textarea></svg><b>c</b></div>");
        check!("<div><svg></html><textarea>a<b>c</textarea>", "<div><svg><textarea>a</textarea></svg><b>c</b></div>", "<div><svg><textarea>a</textarea></svg><b>c</b></div>");
        check!("<div><svg><desc></body><textarea>a<b>c</textarea>", "<div><svg><desc><textarea>a&lt;b&gt;c</textarea></desc></svg></div>", "<div><svg><desc><textarea>a&lt;b&gt;c</textarea></desc></svg></div>");
        check!("<table><template></template></table>x", "<table><template></template></table>x", "<table><template></template></table>x");
        check!("<template><template></template>x", "<template><template></template>x</template>", "<template><template></template>x</template>");
        check!("<template><template>x</template>y", "<template><template>x</template>y</template>", "<template><template>x</template>y</template>");
        check!("<div><template></div><script>a<b>c</script>", "<div><template><script>a<b>c</script></template></div>", "<div><template><script>a<b>c</script></template></div>");
        check!("<div><template></div><![CDATA[x]]><textarea>t</textarea>", "<div><template><!--[CDATA[x]]--><textarea>t</textarea></template></div>", "<div><template><!--[CDATA[x]]--><textarea>t</textarea></template></div>");
        check!("<table><colgroup><template></template></colgroup></table>x", "<table><colgroup><template></template></colgroup></table>x", "<table><colgroup><template></template></colgroup></table>x");
        check!("<div><p><template></div>", "<div><p><template></template></p></div>", "<div><p><template></template></p></div>");
        check!("<ul><li><template></ul>", "<ul><li><template></template></li></ul>", "<ul><li><template></template></li></ul>");
        check!("<dl><dt><template></dl>", "<dl><dt><template></template></dt></dl>", "<dl><dt><template></template></dt></dl>");
        check!("<table><tr><td><template></td></tr></table>x", "<table><tbody><tr><td><template>x</template></td></tr></tbody></table>", "<table><tbody><tr><td><template>x</template></td></tr></tbody></table>");
        check!("<div><template></div><style>a<b>c</style>", "<div><template><style>a<b>c</style></template></div>", "<div><template><style>a<b>c</style></template></div>");
        check!("a</br>b", "a<br>b", "a<br>b");
        in_template!("a</br>b", "ab");
        check!("</br>", "<br>", "<br>");
        in_template!("</br>", "");
        check!("<p>x</br>y", "<p>x<br>y</p>", "<p>x<br>y</p>");
        check!("a</img>b", "ab", "ab");
        check!("a</col>b", "ab", "ab");
        check!("<table><tr><td>x</td></tr></table></td>", "<table><tbody><tr><td>x</td></tr></tbody></table>", "<table><tbody><tr><td>x</td></tr></tbody></table>");
        check!("<span></span></br>", "<span></span><br>", "<span></span><br>");
        check!("</br></br>", "<br><br>", "<br><br>");
        in_template!("</br></br>", "");
        check!("<ul><li>a</li></ul></li>x", "<ul><li>a</li></ul>x", "<ul><li>a</li></ul>x");
        check!("<b>a</br></b>", "<b>a<br></b>", "<b>a<br></b>");
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    #[test]
    fn end_tag_classes_follow_chrome_159() {
        // Chrome 159 (endtag_class_159.py: `</p>` and `</br>` pop a foreign current node, `</form>` needs the current node, foreign scope elements stop the walks but the table one).
        // Left out: 4 cases that need foster parenting (not modeled yet).
        // Left out: 2 cases that need reconstruction of the active formatting elements (not modeled yet).
        let mut failures = Vec::new();
        macro_rules! check {
            ($markup:expr, $doc:expr, $frag:expr) => {
                let doc = parse_html(&format!("<!doctype html><body>{}", $markup));
                let fragment = parse_fragment($markup, Namespace::Html);
                let actual = [
                    doc.inner_html(doc.body().unwrap()),
                    fragment.inner_html(fragment.root()),
                ];
                let expected = [$doc.to_owned(), $frag.to_owned()];
                if actual != expected {
                    failures.push(format!(
                        "{}\n  doc: {}\n   vs: {}\n frag: {}\n   vs: {}",
                        $markup, actual[0], expected[0], actual[1], expected[1]
                    ));
                }
            };
        }
        check!("<div><svg></br><textarea>a<b>c</textarea>", "<div><svg></svg><br><textarea>a&lt;b&gt;c</textarea></div>", "<div><svg></svg><br><textarea>a&lt;b&gt;c</textarea></div>");
        check!("<div><svg></p><textarea>a<b>c</textarea>", "<div><svg></svg><p></p><textarea>a&lt;b&gt;c</textarea></div>", "<div><svg></svg><p></p><textarea>a&lt;b&gt;c</textarea></div>");
        check!("<div><svg><g></br><textarea>a<b>c</textarea>", "<div><svg><g></g></svg><br><textarea>a&lt;b&gt;c</textarea></div>", "<div><svg><g></g></svg><br><textarea>a&lt;b&gt;c</textarea></div>");
        check!("<div><svg><desc></br><textarea>a<b>c</textarea>", "<div><svg><desc><br><textarea>a&lt;b&gt;c</textarea></desc></svg></div>", "<div><svg><desc><br><textarea>a&lt;b&gt;c</textarea></desc></svg></div>");
        check!("<div><math></p><textarea>a<b>c</textarea>", "<div><math></math><p></p><textarea>a&lt;b&gt;c</textarea></div>", "<div><math></math><p></p><textarea>a&lt;b&gt;c</textarea></div>");
        check!("<div><math><mtext></p><textarea>a<b>c</textarea>", "<div><math><mtext><p></p><textarea>a&lt;b&gt;c</textarea></mtext></math></div>", "<div><math><mtext><p></p><textarea>a&lt;b&gt;c</textarea></mtext></math></div>");
        check!("<div><svg><foreignObject></br><textarea>a<b>c</textarea>", "<div><svg><foreignObject><br><textarea>a&lt;b&gt;c</textarea></foreignObject></svg></div>", "<div><svg><foreignObject><br><textarea>a&lt;b&gt;c</textarea></foreignObject></svg></div>");
        check!("<div><svg></br>", "<div><svg></svg><br></div>", "<div><svg></svg><br></div>");
        check!("<div><svg></p>", "<div><svg></svg><p></p></div>", "<div><svg></svg><p></p></div>");
        check!("<p>x<svg></p>y", "<p>x<svg></svg></p>y", "<p>x<svg></svg></p>y");
        check!("<select><option><svg></option><textarea>a<b>c</textarea>", "<select><option><svg></svg></option><textarea>a&lt;b&gt;c</textarea></select>", "<select><option><svg></svg></option><textarea>a&lt;b&gt;c</textarea></select>");
        check!("<select><option><div>x</option>y", "<select><option><div>xy</div></option></select>", "<select><option><div>xy</div></option></select>");
        check!("<select><option><svg></optgroup><textarea>a<b>c</textarea>", "<select><option><svg><textarea>a</textarea></svg><b>c</b></option></select>", "<select><option><svg><textarea>a</textarea></svg><b>c</b></option></select>");
        check!("<span><svg><desc></span><textarea>a<b>c</textarea>", "<span><svg><desc><textarea>a&lt;b&gt;c</textarea></desc></svg></span>", "<span><svg><desc><textarea>a&lt;b&gt;c</textarea></desc></svg></span>");
        check!("<table><tr><td><svg><desc></td></tr></table><textarea>a<b>c</textarea>", "<table><tbody><tr><td><svg><desc></desc></svg></td></tr></tbody></table><textarea>a&lt;b&gt;c</textarea>", "<table><tbody><tr><td><svg><desc></desc></svg></td></tr></tbody></table><textarea>a&lt;b&gt;c</textarea>");
        check!("<table><tr><td><svg></td></tr></table><textarea>a<b>c</textarea>", "<table><tbody><tr><td><svg></svg></td></tr></tbody></table><textarea>a&lt;b&gt;c</textarea>", "<table><tbody><tr><td><svg></svg></td></tr></tbody></table><textarea>a&lt;b&gt;c</textarea>");
        check!("<table><tr><td><math><mi></td></tr></table><textarea>a<b>c</textarea>", "<table><tbody><tr><td><math><mi></mi></math></td></tr></tbody></table><textarea>a&lt;b&gt;c</textarea>", "<table><tbody><tr><td><math><mi></mi></math></td></tr></tbody></table><textarea>a&lt;b&gt;c</textarea>");
        check!("<p>x<button></p>y", "<p>x<button><p></p>y</button></p>", "<p>x<button><p></p>y</button></p>");
        check!("<p>x<button></p><textarea>a<b>c</textarea>", "<p>x<button><p></p><textarea>a&lt;b&gt;c</textarea></button></p>", "<p>x<button><p></p><textarea>a&lt;b&gt;c</textarea></button></p>");
        check!("<ul><li><svg></ul><textarea>a<b>c</textarea>", "<ul><li><svg></svg></li></ul><textarea>a&lt;b&gt;c</textarea>", "<ul><li><svg></svg></li></ul><textarea>a&lt;b&gt;c</textarea>");
        check!("<dl><dt><svg></dd><textarea>a<b>c</textarea>", "<dl><dt><svg><textarea>a</textarea></svg><b>c</b></dt></dl>", "<dl><dt><svg><textarea>a</textarea></svg><b>c</b></dt></dl>");
        check!("<p><svg><desc></p><textarea>a<b>c</textarea>", "<p><svg><desc><p></p><textarea>a&lt;b&gt;c</textarea></desc></svg></p>", "<p><svg><desc><p></p><textarea>a&lt;b&gt;c</textarea></desc></svg></p>");
        check!("<h1><svg></h1><textarea>a<b>c</textarea>", "<h1><svg></svg></h1><textarea>a&lt;b&gt;c</textarea>", "<h1><svg></svg></h1><textarea>a&lt;b&gt;c</textarea>");
        check!("<a><svg></a><textarea>a<b>c</textarea>", "<a><svg></svg></a><textarea>a&lt;b&gt;c</textarea>", "<a><svg></svg></a><textarea>a&lt;b&gt;c</textarea>");
        check!("<div><svg><g></a><textarea>a<b>c</textarea>", "<div><svg><g><textarea>a</textarea></g></svg><b>c</b></div>", "<div><svg><g><textarea>a</textarea></g></svg><b>c</b></div>");
        check!("<custom><svg></custom><textarea>a<b>c</textarea>", "<custom><svg></svg></custom><textarea>a&lt;b&gt;c</textarea>", "<custom><svg></svg></custom><textarea>a&lt;b&gt;c</textarea>");
        check!("<b><svg></b><textarea>a<b>c</textarea>", "<b><svg></svg></b><textarea>a&lt;b&gt;c</textarea>", "<b><svg></svg></b><textarea>a&lt;b&gt;c</textarea>");
        check!("<div><object><svg></div><textarea>a<b>c</textarea>", "<div><object><svg><textarea>a</textarea></svg><b>c</b></object></div>", "<div><object><svg><textarea>a</textarea></svg><b>c</b></object></div>");
        check!("<table><tr><td><svg></table><textarea>a<b>c</textarea>", "<table><tbody><tr><td><svg></svg></td></tr></tbody></table><textarea>a&lt;b&gt;c</textarea>", "<table><tbody><tr><td><svg></svg></td></tr></tbody></table><textarea>a&lt;b&gt;c</textarea>");
        check!("<div><svg></p></p><textarea>a<b>c</textarea>", "<div><svg></svg><p></p><p></p><textarea>a&lt;b&gt;c</textarea></div>", "<div><svg></svg><p></p><p></p><textarea>a&lt;b&gt;c</textarea></div>");
        check!("<div><svg><g></p>y", "<div><svg><g></g></svg><p></p>y</div>", "<div><svg><g></g></svg><p></p>y</div>");
        check!("<div><svg><desc><b>x</p>y", "<div><svg><desc><b>x<p></p>y</b></desc></svg></div>", "<div><svg><desc><b>x<p></p>y</b></desc></svg></div>");
        check!("<p><svg><g></p>y", "<p><svg><g></g></svg></p>y", "<p><svg><g></g></svg></p>y");
        check!("<div><span><svg></span><textarea>a<b>c</textarea>", "<div><span><svg></svg></span><textarea>a&lt;b&gt;c</textarea></div>", "<div><span><svg></svg></span><textarea>a&lt;b&gt;c</textarea></div>");
        check!("<select><option><object></option>y", "<select><option><object>y</object></option></select>", "<select><option><object>y</object></option></select>");
        check!("<select><option><template></option>y", "<select><option><template>y</template></option></select>", "<select><option><template>y</template></option></select>");
        check!("<div><svg><script></p>x", "<div><svg><script></script></svg><p></p>x</div>", "<div><svg><script></script></svg><p></p>x</div>");
        check!("<p><button></p><textarea>a<b>c</textarea>", "<p><button><p></p><textarea>a&lt;b&gt;c</textarea></button></p>", "<p><button><p></p><textarea>a&lt;b&gt;c</textarea></button></p>");
        check!("<div><svg></dd>", "<div><svg></svg></div>", "<div><svg></svg></div>");
        check!("<div><svg></dt>", "<div><svg></svg></div>", "<div><svg></svg></div>");
        check!("<div><svg></h3>", "<div><svg></svg></div>", "<div><svg></svg></div>");
        check!("<div><svg></form>", "<div><svg></svg></div>", "<div><svg></svg></div>");
        check!("<form><svg></form><textarea>a<b>c</textarea>", "<form><svg><textarea>a</textarea></svg></form><b>c</b>", "<form><svg><textarea>a</textarea></svg></form><b>c</b>");
        check!("<div><svg></address>", "<div><svg></svg></div>", "<div><svg></svg></div>");
        check!("<div><svg></listing>", "<div><svg></svg></div>", "<div><svg></svg></div>");
        check!("<div><svg></center>", "<div><svg></svg></div>", "<div><svg></svg></div>");
        check!("<div><svg></plaintext>", "<div><svg></svg></div>", "<div><svg></svg></div>");
        check!("<div><svg></nobr>", "<div><svg></svg></div>", "<div><svg></svg></div>");
        check!("<div><svg></font>", "<div><svg></svg></div>", "<div><svg></svg></div>");
        check!("<div><svg></label>", "<div><svg></svg></div>", "<div><svg></svg></div>");
        check!("<div><svg></em>", "<div><svg></svg></div>", "<div><svg></svg></div>");
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    #[test]
    fn option_end_tags_follow_chrome_159() {
        // Chrome 159 (endtag_opt_159.py: `</option>` and `</optgroup>` walk through non-special elements, `</p>` without a `p` in button scope inserts `<p></p>`).
        // Left out: 1 case that need foster parenting (not modeled yet).
        // Left out: 4 cases that need reconstruction of the active formatting elements (not modeled yet).
        let mut failures = Vec::new();
        macro_rules! check {
            ($markup:expr, $doc:expr, $frag:expr) => {
                let doc = parse_html(&format!("<!doctype html><body>{}", $markup));
                let fragment = parse_fragment($markup, Namespace::Html);
                let actual = [
                    doc.inner_html(doc.body().unwrap()),
                    fragment.inner_html(fragment.root()),
                ];
                let expected = [$doc.to_owned(), $frag.to_owned()];
                if actual != expected {
                    failures.push(format!(
                        "{}\n  doc: {}\n   vs: {}\n frag: {}\n   vs: {}",
                        $markup, actual[0], expected[0], actual[1], expected[1]
                    ));
                }
            };
        }
        check!("<select><option><span>x</option>y", "<select><option><span>x</span></option>y</select>", "<select><option><span>x</span></option>y</select>");
        check!("<select><option><custom>x</option>y", "<select><option><custom>x</custom></option>y</select>", "<select><option><custom>x</custom></option>y</select>");
        check!("<select><option><label>x</option>y", "<select><option><label>x</label></option>y</select>", "<select><option><label>x</label></option>y</select>");
        check!("<select><optgroup><option><span>x</optgroup>y", "<select><optgroup><option><span>x</span></option></optgroup>y</select>", "<select><optgroup><option><span>x</span></option></optgroup>y</select>");
        check!("<select><optgroup><option><div>x</optgroup>y", "<select><optgroup><option><div>xy</div></option></optgroup></select>", "<select><optgroup><option><div>xy</div></option></optgroup></select>");
        check!("<select><optgroup><option>x</optgroup>y", "<select><optgroup><option>x</option></optgroup>y</select>", "<select><optgroup><option>x</option></optgroup>y</select>");
        check!("<select><option><svg><desc></option><textarea>a<b>c</textarea>", "<select><option><svg><desc><textarea>a&lt;b&gt;c</textarea></desc></svg></option></select>", "<select><option><svg><desc><textarea>a&lt;b&gt;c</textarea></desc></svg></option></select>");
        check!("<select><option><object><svg></option><textarea>a<b>c</textarea>", "<select><option><object><svg><textarea>a</textarea></svg><b>c</b></object></option></select>", "<select><option><object><svg><textarea>a</textarea></svg><b>c</b></object></option></select>");
        check!("<select><option><b><svg></option><textarea>a<b>c</textarea>", "<select><option><b><svg></svg></b></option><textarea>a&lt;b&gt;c</textarea></select>", "<select><option><b><svg></svg></b></option><textarea>a&lt;b&gt;c</textarea></select>");
        check!("<select><option><svg></option></select><textarea>a<b>c</textarea>", "<select><option><svg></svg></option></select><textarea>a&lt;b&gt;c</textarea>", "<select><option><svg></svg></option></select><textarea>a&lt;b&gt;c</textarea>");
        check!("<select><optgroup><option><svg></optgroup><textarea>a<b>c</textarea>", "<select><optgroup><option><svg></svg></option></optgroup><textarea>a&lt;b&gt;c</textarea></select>", "<select><optgroup><option><svg></svg></option></optgroup><textarea>a&lt;b&gt;c</textarea></select>");
        check!("<select><optgroup><svg><option>x</optgroup><textarea>a<b>c</textarea>", "<select><optgroup><svg><option>x</option></svg></optgroup><textarea>a&lt;b&gt;c</textarea></select>", "<select><optgroup><svg><option>x</option></svg></optgroup><textarea>a&lt;b&gt;c</textarea></select>");
        check!("<select><option><b>x</optgroup>y", "<select><option><b>xy</b></option></select>", "<select><option><b>xy</b></option></select>");
        check!("<select><option><b>x<optgroup>y", "<select><option><b>x<optgroup>y</optgroup></b></option></select>", "<select><option><b>x<optgroup>y</optgroup></b></option></select>");
        check!("<select><option><b>x<option>y", "<select><option><b>x<option>y</option></b></option></select>", "<select><option><b>x<option>y</option></b></option></select>");
        check!("<select><option><object></option>y", "<select><option><object>y</object></option></select>", "<select><option><object>y</object></option></select>");
        check!("<select><option><template></option>y", "<select><option><template>y</template></option></select>", "<select><option><template>y</template></option></select>");
        check!("<select><option><template><b>x</option>y", "<select><option><template><b>xy</b></template></option></select>", "<select><option><template><b>xy</b></template></option></select>");
        check!("<select><option>a<object><option>b", "<select><option>a<object><option>b</option></object></option></select>", "<select><option>a<object><option>b</option></object></option></select>");
        check!("<select><option><b>a<object><option>b", "<select><option><b>a<object><option>b</option></object></b></option></select>", "<select><option><b>a<object><option>b</option></object></b></option></select>");
        check!("<select><option><div>a<object><option>b", "<select><option><div>a<object><option>b</option></object></div></option></select>", "<select><option><div>a<object><option>b</option></object></div></option></select>");
        check!("<select><option><svg><option>b</select>", "<select><option><svg><option>b</option></svg></option></select>", "<select><option><svg><option>b</option></svg></option></select>");
        check!("<form><b></form><textarea>a<b>c</textarea>", "<form><b><textarea>a&lt;b&gt;c</textarea></b></form>", "<form><b><textarea>a&lt;b&gt;c</textarea></b></form>");
        check!("<form><b></b></form><textarea>a<b>c</textarea>", "<form><b></b></form><textarea>a&lt;b&gt;c</textarea>", "<form><b></b></form><textarea>a&lt;b&gt;c</textarea>");
        check!("<form><div></form>x", "<form><div>x</div></form>", "<form><div>x</div></form>");
        check!("<button>a</p>b", "<button>a<p></p>b</button>", "<button>a<p></p>b</button>");
        check!("<form><svg></form><textarea>a<b>c</textarea>", "<form><svg><textarea>a</textarea></svg></form><b>c</b>", "<form><svg><textarea>a</textarea></svg></form><b>c</b>");
        check!("<form><p><svg></form><textarea>a<b>c</textarea>", "<form><p><svg><textarea>a</textarea></svg><b>c</b></p></form>", "<form><p><svg><textarea>a</textarea></svg><b>c</b></p></form>");
        check!("<template><form><svg></form><textarea>a<b>c</textarea>", "<template><form><svg></svg></form><textarea>a&lt;b&gt;c</textarea></template>", "<template><form><svg></svg></form><textarea>a&lt;b&gt;c</textarea></template>");
        check!("<form id=f><svg></form><textarea>a<b>c</textarea></form>x", "<form id=\"f\"><svg><textarea>a</textarea></svg></form><b>cx</b>", "<form id=\"f\"><svg><textarea>a</textarea></svg></form><b>cx</b>");
        check!("<div><p></p>a</p>b", "<div><p></p>a<p></p>b</div>", "<div><p></p>a<p></p>b</div>");
        check!("<select><option></p>a</option>", "<select><option><p></p>a</option></select>", "<select><option><p></p>a</option></select>");
        check!("<svg></p>a</svg>", "<svg></svg><p></p>a", "<svg></svg><p></p>a");
        check!("<math></p>a", "<math></math><p></p>a", "<math></math><p></p>a");
        check!("<div><svg><desc></p>a</div>", "<div><svg><desc><p></p>a</desc></svg></div>", "<div><svg><desc><p></p>a</desc></svg></div>");
        check!("<div><svg><g></br></g>a", "<div><svg><g></g></svg><br>a</div>", "<div><svg><g></g></svg><br>a</div>");
        check!("<div><svg></br></br>a", "<div><svg></svg><br><br>a</div>", "<div><svg></svg><br><br>a</div>");
        check!("<p>a<br></p>b", "<p>a<br></p>b", "<p>a<br></p>b");
        check!("<table><tr><td><svg></p></td></tr></table>x", "<table><tbody><tr><td><svg></svg><p></p></td></tr></tbody></table>x", "<table><tbody><tr><td><svg></svg><p></p></td></tr></tbody></table>x");
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    #[test]
    fn form_end_tags_follow_chrome_159() {
        // Chrome 159 (endtag_form_159.py: `</br>` and `</p>` pop foreign content up to an integration point; a nested `form` is ignored, `</form>` removes the form from the stack and keeps what is open above it).
        let mut failures = Vec::new();
        macro_rules! check {
            ($markup:expr, $doc:expr, $frag:expr) => {
                let doc = parse_html(&format!("<!doctype html><body>{}", $markup));
                let fragment = parse_fragment($markup, Namespace::Html);
                let actual = [
                    doc.inner_html(doc.body().unwrap()),
                    fragment.inner_html(fragment.root()),
                ];
                let expected = [$doc.to_owned(), $frag.to_owned()];
                if actual != expected {
                    failures.push(format!(
                        "{}\n  doc: {}\n   vs: {}\n frag: {}\n   vs: {}",
                        $markup, actual[0], expected[0], actual[1], expected[1]
                    ));
                }
            };
        }
        check!("<div><svg><g></br><textarea>a<b>c</textarea>", "<div><svg><g></g></svg><br><textarea>a&lt;b&gt;c</textarea></div>", "<div><svg><g></g></svg><br><textarea>a&lt;b&gt;c</textarea></div>");
        check!("<div><svg><g><g></br><textarea>a<b>c</textarea>", "<div><svg><g><g></g></g></svg><br><textarea>a&lt;b&gt;c</textarea></div>", "<div><svg><g><g></g></g></svg><br><textarea>a&lt;b&gt;c</textarea></div>");
        check!("<div><svg><desc><svg><g></br><textarea>a<b>c</textarea>", "<div><svg><desc><svg><g></g></svg><br><textarea>a&lt;b&gt;c</textarea></desc></svg></div>", "<div><svg><desc><svg><g></g></svg><br><textarea>a&lt;b&gt;c</textarea></desc></svg></div>");
        check!("<div><svg><foreignObject><svg><g></br><textarea>a<b>c</textarea>", "<div><svg><foreignObject><svg><g></g></svg><br><textarea>a&lt;b&gt;c</textarea></foreignObject></svg></div>", "<div><svg><foreignObject><svg><g></g></svg><br><textarea>a&lt;b&gt;c</textarea></foreignObject></svg></div>");
        check!("<div><svg><desc><svg><g></p><textarea>a<b>c</textarea>", "<div><svg><desc><svg><g></g></svg><p></p><textarea>a&lt;b&gt;c</textarea></desc></svg></div>", "<div><svg><desc><svg><g></g></svg><p></p><textarea>a&lt;b&gt;c</textarea></desc></svg></div>");
        check!("<div><math><mtext><math><mi></p><textarea>a<b>c</textarea>", "<div><math><mtext><math><mi><p></p><textarea>a&lt;b&gt;c</textarea></mi></math></mtext></math></div>", "<div><math><mtext><math><mi><p></p><textarea>a&lt;b&gt;c</textarea></mi></math></mtext></math></div>");
        check!("<div><svg><g></p><textarea>a<b>c</textarea>", "<div><svg><g></g></svg><p></p><textarea>a&lt;b&gt;c</textarea></div>", "<div><svg><g></g></svg><p></p><textarea>a&lt;b&gt;c</textarea></div>");
        check!("<div><svg><g></br></br><textarea>a<b>c</textarea>", "<div><svg><g></g></svg><br><br><textarea>a&lt;b&gt;c</textarea></div>", "<div><svg><g></g></svg><br><br><textarea>a&lt;b&gt;c</textarea></div>");
        check!("<form><form>x", "<form>x</form>", "<form>x</form>");
        check!("<form><div><form>y", "<form><div>y</div></form>", "<form><div>y</div></form>");
        check!("<template><form><form>x", "<template><form><form>x</form></form></template>", "<template><form><form>x</form></form></template>");
        check!("<form><object></form><form>2", "<form><object><form>2</form></object></form>", "<form><object><form>2</form></object></form>");
        check!("<form><p></form><form>2", "<form><p></p></form><form>2</form>", "<form><p></p></form><form>2</form>");
        check!("<form><svg></form><b>c</b><textarea>a<b>c</textarea>", "<form><svg></svg></form><b>c</b><textarea>a&lt;b&gt;c</textarea>", "<form><svg></svg></form><b>c</b><textarea>a&lt;b&gt;c</textarea>");
        check!("<form><svg></form></form><b>c</b><textarea>a<b>c</textarea>", "<form><svg></svg></form><b>c</b><textarea>a&lt;b&gt;c</textarea>", "<form><svg></svg></form><b>c</b><textarea>a&lt;b&gt;c</textarea>");
        check!("<form><object><b></form>x", "<form><object><b>x</b></object></form>", "<form><object><b>x</b></object></form>");
        check!("<form><div><b></form>x", "<form><div><b>x</b></div></form>", "<form><div><b>x</b></div></form>");
        check!("<form><template></template></form>x", "<form><template></template></form>x", "<form><template></template></form>x");
        check!("<form><div></div></form>x", "<form><div></div></form>x", "<form><div></div></form>x");
        check!("<form><svg></form></div><textarea>a<b>c</textarea>", "<form><svg><textarea>a</textarea></svg></form><b>c</b>", "<form><svg><textarea>a</textarea></svg></form><b>c</b>");
        check!("<form id=a><form id=b>x</form>y", "<form id=\"a\">x</form>y", "<form id=\"a\">x</form>y");
        check!("<form><svg></form><div>d</div>", "<form><svg></svg></form><div>d</div>", "<form><svg></svg></form><div>d</div>");
        check!("<form><table></form><td>x", "<form><table><tbody><tr><td>x</td></tr></tbody></table></form>", "<form><table><tbody><tr><td>x</td></tr></tbody></table></form>");
        check!("<form><svg></form><p>p</p>", "<form><svg></svg></form><p>p</p>", "<form><svg></svg></form><p>p</p>");
        check!("<div><form><svg></form><span>s</span>", "<div><form><svg></svg></form><span>s</span></div>", "<div><form><svg></svg></form><span>s</span></div>");
        check!("<form><svg></form></form></form><textarea>a<b>c</textarea>", "<form><svg><textarea>a</textarea></svg></form><b>c</b>", "<form><svg><textarea>a</textarea></svg></form><b>c</b>");
        check!("<template><form><svg></form><textarea>a<b>c</textarea>", "<template><form><svg></svg></form><textarea>a&lt;b&gt;c</textarea></template>", "<template><form><svg></svg></form><textarea>a&lt;b&gt;c</textarea></template>");
        check!("<template><form><b></form><textarea>a<b>c</textarea>", "<template><form><b></b></form><textarea>a&lt;b&gt;c</textarea></template>", "<template><form><b></b></form><textarea>a&lt;b&gt;c</textarea></template>");
        check!("<form><p><svg></form><textarea>a<b>c</textarea>", "<form><p><svg><textarea>a</textarea></svg><b>c</b></p></form>", "<form><p><svg><textarea>a</textarea></svg><b>c</b></p></form>");
        check!("<form><p>x<form>y", "<form><p>xy</p></form>", "<form><p>xy</p></form>");
        check!("<form id=a><template></form><form id=b>x", "<form id=\"a\"><template><form id=\"b\">x</form></template></form>", "<form id=\"a\"><template><form id=\"b\">x</form></template></form>");
        check!("<form id=a><template></form></template></form>x", "<form id=\"a\"><template></template></form>x", "<form id=\"a\"><template></template></form>x");
        check!("<form><p>x</form>y", "<form><p>x</p></form>y", "<form><p>x</p></form>y");
        check!("<form><li>x</form>y", "<form><li>x</li></form>y", "<form><li>x</li></form>y");
        check!("<form><option>x</form>y", "<form><option>x</option></form>y", "<form><option>x</option></form>y");
        check!("<form><dl><dd>x</form>y", "<form><dl><dd>x</dd>y</dl></form>", "<form><dl><dd>x</dd>y</dl></form>");
        check!("<form><ruby><rt>x</form>y", "<form><ruby><rt>x</rt>y</ruby></form>", "<form><ruby><rt>x</rt>y</ruby></form>");
        check!("<form><table><caption>x</form>y", "<form><table><caption>xy</caption></table></form>", "<form><table><caption>xy</caption></table></form>");
        check!("<form><table><tr><td>x</form>y", "<form><table><tbody><tr><td>xy</td></tr></tbody></table></form>", "<form><table><tbody><tr><td>xy</td></tr></tbody></table></form>");
        check!("<form><b>x</form>y", "<form><b>xy</b></form>", "<form><b>xy</b></form>");
        check!("<template></form><form>x", "<template><form>x</form></template>", "<template><form>x</form></template>");
        check!("<form><svg><g></form><textarea>a<b>c</textarea>", "<form><svg><g><textarea>a</textarea></g></svg></form><b>c</b>", "<form><svg><g><textarea>a</textarea></g></svg></form><b>c</b>");
        check!("<form><p><svg></form><b>c</b>", "<form><p><svg></svg><b>c</b></p></form>", "<form><p><svg></svg><b>c</b></p></form>");
        check!("<form><p>a</p></form>b<form>c", "<form><p>a</p></form>b<form>c</form>", "<form><p>a</p></form>b<form>c</form>");
        check!("<p><form>x</p></form>y", "<p></p><form>x<p></p></form>y", "<p></p><form>x<p></p></form>y");
        check!("<form><div><form id=b>x</form>y", "<form><div>xy</div></form>", "<form><div>xy</div></form>");
        check!("<form><template><form id=b>x</form></template></form>y", "<form><template><form id=\"b\">x</form></template></form>y", "<form><template><form id=\"b\">x</form></template></form>y");
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    #[test]
    fn codex7_end_tags_follow_chrome_159() {
        // Chrome 159 (codex7_159.py: a foreign end tag closes its element through integration points, address/div/p do not stop `<dt>`/`<dd>`, the form pointer survives `</form>` under a template, and "in template" is tracked per template).
        let mut failures = Vec::new();
        macro_rules! check {
            ($markup:expr, $doc:expr, $frag:expr) => {
                let doc = parse_html(&format!("<!doctype html><body>{}", $markup));
                let fragment = parse_fragment($markup, Namespace::Html);
                let actual = [
                    doc.inner_html(doc.body().unwrap()),
                    fragment.inner_html(fragment.root()),
                ];
                let expected = [$doc.to_owned(), $frag.to_owned()];
                if actual != expected {
                    failures.push(format!(
                        "{}\n  doc: {}\n   vs: {}\n frag: {}\n   vs: {}",
                        $markup, actual[0], expected[0], actual[1], expected[1]
                    ));
                }
            };
        }
        macro_rules! in_template {
            ($markup:expr, $expected:expr) => {{
                let context = FragmentContext {
                    namespace: Namespace::Html,
                    tag_name: "template",
                    attrs: &[],
                };
                let fragment = parse_fragment_with_context($markup, context);
                let actual = fragment.inner_html(fragment.root());
                if actual != $expected {
                    failures.push(format!("{} (template)
  got: {}
   vs: {}", $markup, actual, $expected));
                }
            }};
        }
        check!("<svg><desc>x</svg><p>y", "<svg><desc>x</desc></svg><p>y</p>", "<svg><desc>x</desc></svg><p>y</p>");
        check!("<svg><desc><g></svg>", "<svg><desc><g></g></desc></svg>", "<svg><desc><g></g></desc></svg>");
        check!("<svg><foreignObject><g></svg>", "<svg><foreignObject><g></g></foreignObject></svg>", "<svg><foreignObject><g></g></foreignObject></svg>");
        check!("<svg><title>x</svg>", "<svg><title>x</title></svg>", "<svg><title>x</title></svg>");
        check!("<math><mtext>x</math>", "<math><mtext>x</mtext></math>", "<math><mtext>x</mtext></math>");
        check!("<math><annotation-xml encoding=text/html><g></math>", "<math><annotation-xml encoding=\"text/html\"><g></g></annotation-xml></math>", "<math><annotation-xml encoding=\"text/html\"><g></g></annotation-xml></math>");
        check!("<math><annotation-xml encoding=application/xml><g></math>", "<math><annotation-xml encoding=\"application/xml\"><g></g></annotation-xml></math>", "<math><annotation-xml encoding=\"application/xml\"><g></g></annotation-xml></math>");
        check!("<math><mi><g></math>", "<math><mi><g></g></mi></math>", "<math><mi><g></g></mi></math>");
        check!("<svg><desc><b>x</svg>", "<svg><desc><b>x</b></desc></svg>", "<svg><desc><b>x</b></desc></svg>");
        check!("<svg><desc>x</desc><g></svg>", "<svg><desc>x</desc><g></g></svg>", "<svg><desc>x</desc><g></g></svg>");
        check!("<svg><desc>x</svg><textarea>a<b>c</textarea>", "<svg><desc>x</desc></svg><textarea>a&lt;b&gt;c</textarea>", "<svg><desc>x</desc></svg><textarea>a&lt;b&gt;c</textarea>");
        check!("<svg><desc>x</svg><![CDATA[y]]><textarea>t</textarea>", "<svg><desc>x</desc></svg><!--[CDATA[y]]--><textarea>t</textarea>", "<svg><desc>x</desc></svg><!--[CDATA[y]]--><textarea>t</textarea>");
        check!("<svg><desc>x</svg><script>a<b>c</script>", "<svg><desc>x</desc></svg><script>a<b>c</script>", "<svg><desc>x</desc></svg><script>a<b>c</script>");
        check!("<div><svg><desc>x</svg></div><textarea>a<b>c</textarea>", "<div><svg><desc>x</desc></svg></div><textarea>a&lt;b&gt;c</textarea>", "<div><svg><desc>x</desc></svg></div><textarea>a&lt;b&gt;c</textarea>");
        check!("<svg><g><desc>x</g>", "<svg><g><desc>x</desc></g></svg>", "<svg><g><desc>x</desc></g></svg>");
        check!("<svg><g><desc>x</desc></g><textarea>a<b>c</textarea>", "<svg><g><desc>x</desc></g><textarea>a</textarea></svg><b>c</b>", "<svg><g><desc>x</desc></g><textarea>a</textarea></svg><b>c</b>");
        check!("<svg><foreignObject><p>x</foreignObject><g></svg>", "<svg><foreignObject><p>x<g></g></p></foreignObject></svg>", "<svg><foreignObject><p>x<g></g></p></foreignObject></svg>");
        check!("<svg><desc><svg><desc>x</svg>", "<svg><desc><svg><desc>x</desc></svg></desc></svg>", "<svg><desc><svg><desc>x</desc></svg></desc></svg>");
        check!("<svg><desc><svg><desc>x</desc></svg></svg><textarea>a<b>c</textarea>", "<svg><desc><svg><desc>x</desc></svg></desc></svg><textarea>a&lt;b&gt;c</textarea>", "<svg><desc><svg><desc>x</desc></svg></desc></svg><textarea>a&lt;b&gt;c</textarea>");
        check!("<math><mtext><math><mtext>x</math>", "<math><mtext><math><mtext>x</mtext></math></mtext></math>", "<math><mtext><math><mtext>x</mtext></math></mtext></math>");
        check!("<dl><dt><p>first<dd>second", "<dl><dt><p>first</p></dt><dd>second</dd></dl>", "<dl><dt><p>first</p></dt><dd>second</dd></dl>");
        check!("<dl><dd><address>a<dt>b", "<dl><dd><address>a</address></dd><dt>b</dt></dl>", "<dl><dd><address>a</address></dd><dt>b</dt></dl>");
        check!("<dl><dt><div>a<dd>b", "<dl><dt><div>a</div></dt><dd>b</dd></dl>", "<dl><dt><div>a</div></dt><dd>b</dd></dl>");
        check!("<dl><dt><p>a<dt>b", "<dl><dt><p>a</p></dt><dt>b</dt></dl>", "<dl><dt><p>a</p></dt><dt>b</dt></dl>");
        check!("<dl><dt><section>a<dd>b", "<dl><dt><section>a<dd>b</dd></section></dt></dl>", "<dl><dt><section>a<dd>b</dd></section></dt></dl>");
        check!("<dl><dt><address>a<dd>b", "<dl><dt><address>a</address></dt><dd>b</dd></dl>", "<dl><dt><address>a</address></dt><dd>b</dd></dl>");
        check!("<dl><dd><div>a<dt>b", "<dl><dd><div>a</div></dd><dt>b</dt></dl>", "<dl><dd><div>a</div></dd><dt>b</dt></dl>");
        check!("<dl><dt><p>a<dd>b<dl>", "<dl><dt><p>a</p></dt><dd>b<dl></dl></dd></dl>", "<dl><dt><p>a</p></dt><dd>b<dl></dl></dd></dl>");
        check!("<dl><dt><ul><li>a<dd>b", "<dl><dt><ul><li>a<dd>b</dd></li></ul></dt></dl>", "<dl><dt><ul><li>a<dd>b</dd></li></ul></dt></dl>");
        check!("<form><template><form></form></template><svg><foreignObject><form></foreignObject><script><![CDATA[x]]></script></svg>", "<form><template><form></form></template><svg><foreignObject></foreignObject><script>x</script></svg></form>", "<form><template><form></form></template><svg><foreignObject></foreignObject><script>x</script></svg></form>");
        check!("<form><template><form id=b></form></template></form>x", "<form><template><form id=\"b\"></form></template></form>x", "<form><template><form id=\"b\"></form></template></form>x");
        check!("<form><template></form></template><form id=c>x", "<form><template></template>x</form>", "<form><template></template>x</form>");
        check!("<form id=a><template></form><form id=b>x</form></template></form>y", "<form id=\"a\"><template><form id=\"b\">x</form></template></form>y", "<form id=\"a\"><template><form id=\"b\">x</form></template></form>y");
        check!("<form><template><form id=b>x</form></template><form id=c>y", "<form><template><form id=\"b\">x</form></template>y</form>", "<form><template><form id=\"b\">x</form></template>y</form>");
        check!("<form><template><div></div></form><form id=b>x</form></template></form>y", "<form><template><div></div><form id=\"b\">x</form></template></form>y", "<form><template><div></div><form id=\"b\">x</form></template></form>y");
        check!("<form><template><form></form></template></form><form id=b>x", "<form><template><form></form></template></form><form id=\"b\">x</form>", "<form><template><form></form></template></form><form id=\"b\">x</form>");
        check!("<template><template><div></div></template></p>x", "<template><template><div></div></template>x</template>", "<template><template><div></div></template>x</template>");
        check!("<template><div><template><div></div></template></p>x", "<template><div><template><div></div></template><p></p>x</div></template>", "<template><div><template><div></div></template><p></p>x</div></template>");
        check!("<template><template><div></div></template><br></p>x", "<template><template><div></div></template><br><p></p>x</template>", "<template><template><div></div></template><br><p></p>x</template>");
        check!("<template><template><div></div></template></template></p>x", "<template><template><div></div></template></template><p></p>x", "<template><template><div></div></template></template><p></p>x");
        in_template!("<template><template><div></div></template></template></p>x", "<template><template><div></div></template></template>x");
        check!("<template><template><template><div></div></template></template></p>x", "<template><template><template><div></div></template></template>x</template>", "<template><template><template><div></div></template></template>x</template>");
        check!("<template><template></template></p>x", "<template><template></template>x</template>", "<template><template></template>x</template>");
        check!("<template><template><div></div></template></br>x", "<template><template><div></div></template>x</template>", "<template><template><div></div></template>x</template>");
        check!("<template><div></div><template><div></div></template></p>x", "<template><div></div><template><div></div></template><p></p>x</template>", "<template><div></div><template><div></div></template><p></p>x</template>");
        check!("<template><template><div></div></template></form><form>y", "<template><template><div></div></template><form>y</form></template>", "<template><template><div></div></template><form>y</form></template>");
        check!("<template><template><table></table></template></p>x", "<template><template><table></table></template>x</template>", "<template><template><table></table></template>x</template>");
        check!("<div><template><template><div></div></template></p>x", "<div><template><template><div></div></template>x</template></div>", "<div><template><template><div></div></template>x</template></div>");
        check!("<template><template><div></div></template></template></div><textarea>a<b>c</textarea>", "<template><template><div></div></template></template><textarea>a&lt;b&gt;c</textarea>", "<template><template><div></div></template></template><textarea>a&lt;b&gt;c</textarea>");
        check!("<form><template><template><form id=b></form></template></form></template></form>x", "<form><template><template><form id=\"b\"></form></template></template></form>x", "<form><template><template><form id=\"b\"></form></template></template></form>x");
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    #[test]
    fn table_end_tags_follow_chrome_159() {
        // Chrome 159 (endtag_table_159.py: `</tbody>`, `</thead>` and `</tfoot>` use the default scope, the other table end tags the table scope; a template context starts "in template").
        // Left out: 8 cases that need foster parenting (not modeled yet).
        let mut failures = Vec::new();
        macro_rules! check {
            ($markup:expr, $doc:expr, $frag:expr) => {
                let doc = parse_html(&format!("<!doctype html><body>{}", $markup));
                let fragment = parse_fragment($markup, Namespace::Html);
                let actual = [
                    doc.inner_html(doc.body().unwrap()),
                    fragment.inner_html(fragment.root()),
                ];
                let expected = [$doc.to_owned(), $frag.to_owned()];
                if actual != expected {
                    failures.push(format!(
                        "{}\n  doc: {}\n   vs: {}\n frag: {}\n   vs: {}",
                        $markup, actual[0], expected[0], actual[1], expected[1]
                    ));
                }
            };
        }
        check!("<table><tr><td>x</thead>y</table>", "<table><tbody><tr><td>xy</td></tr></tbody></table>", "<table><tbody><tr><td>xy</td></tr></tbody></table>");
        check!("<table><tr><td>x</tfoot>y</table>", "<table><tbody><tr><td>xy</td></tr></tbody></table>", "<table><tbody><tr><td>xy</td></tr></tbody></table>");
        check!("<table><tr><td>x</table>", "<table><tbody><tr><td>x</td></tr></tbody></table>", "<table><tbody><tr><td>x</td></tr></tbody></table>");
        check!("<table><thead><tr><td>x</tbody>y</table>", "<table><thead><tr><td>xy</td></tr></thead></table>", "<table><thead><tr><td>xy</td></tr></thead></table>");
        check!("<table><tr><td><svg><desc></tr></table><textarea>a<b>c</textarea>", "<table><tbody><tr><td><svg><desc></desc></svg></td></tr></tbody></table><textarea>a&lt;b&gt;c</textarea>", "<table><tbody><tr><td><svg><desc></desc></svg></td></tr></tbody></table><textarea>a&lt;b&gt;c</textarea>");
        check!("<table><tr><td><svg><desc></tbody></table><textarea>a<b>c</textarea>", "<table><tbody><tr><td><svg><desc></desc></svg></td></tr></tbody></table><textarea>a&lt;b&gt;c</textarea>", "<table><tbody><tr><td><svg><desc></desc></svg></td></tr></tbody></table><textarea>a&lt;b&gt;c</textarea>");
        check!("<table><tr><td><svg><desc></table><textarea>a<b>c</textarea>", "<table><tbody><tr><td><svg><desc></desc></svg></td></tr></tbody></table><textarea>a&lt;b&gt;c</textarea>", "<table><tbody><tr><td><svg><desc></desc></svg></td></tr></tbody></table><textarea>a&lt;b&gt;c</textarea>");
        check!("<table><caption><object></table>", "<table><caption><object></object></caption></table>", "<table><caption><object></object></caption></table>");
        check!("<table><colgroup><template></colgroup><col>", "<table><colgroup><template><col></template></colgroup></table>", "<table><colgroup><template><col></template></colgroup></table>");
        check!("<table><colgroup></caption><col>", "<table><colgroup></colgroup><colgroup><col></colgroup></table>", "<table><colgroup></colgroup><colgroup><col></colgroup></table>");
        check!("<div><template></template><form><svg></form><textarea>a<b>c</textarea>", "<div><template></template><form><svg><textarea>a</textarea></svg></form><b>c</b></div>", "<div><template></template><form><svg><textarea>a</textarea></svg></form><b>c</b></div>");
        check!("<template><form><svg></form><textarea>a<b>c</textarea>", "<template><form><svg></svg></form><textarea>a&lt;b&gt;c</textarea></template>", "<template><form><svg></svg></form><textarea>a&lt;b&gt;c</textarea></template>");
        check!("<template><div></div></p>x", "<template><div></div><p></p>x</template>", "<template><div></div><p></p>x</template>");
        check!("<template><table></table></p>x", "<template><table></table><p></p>x</template>", "<template><table></table><p></p>x</template>");
        check!("<template></p>x", "<template>x</template>", "<template>x</template>");
        check!("<template><b>x</p>y", "<template><b>x<p></p>y</b></template>", "<template><b>x<p></p>y</b></template>");
        check!("<template><br></p>x", "<template><br><p></p>x</template>", "<template><br><p></p>x</template>");
        check!("<div><template></p>x", "<div><template>x</template></div>", "<div><template>x</template></div>");
        check!("<div><template><br></p>x", "<div><template><br><p></p>x</template></div>", "<div><template><br><p></p>x</template></div>");
        check!("<table><tr><td><svg><desc></td></tr></table><textarea>a<b>c</textarea>", "<table><tbody><tr><td><svg><desc></desc></svg></td></tr></tbody></table><textarea>a&lt;b&gt;c</textarea>", "<table><tbody><tr><td><svg><desc></desc></svg></td></tr></tbody></table><textarea>a&lt;b&gt;c</textarea>");
        check!("<table><tr><td><svg><foreignObject><p></td></tr></table><textarea>a<b>c</textarea>", "<table><tbody><tr><td><svg><foreignObject><p></p></foreignObject></svg></td></tr></tbody></table><textarea>a&lt;b&gt;c</textarea>", "<table><tbody><tr><td><svg><foreignObject><p></p></foreignObject></svg></td></tr></tbody></table><textarea>a&lt;b&gt;c</textarea>");
        check!("<table><tr><td><math><annotation-xml encoding=application/xml></td></tr></table><textarea>a<b>c</textarea>", "<table><tbody><tr><td><math><annotation-xml encoding=\"application/xml\"></annotation-xml></math></td></tr></tbody></table><textarea>a&lt;b&gt;c</textarea>", "<table><tbody><tr><td><math><annotation-xml encoding=\"application/xml\"></annotation-xml></math></td></tr></tbody></table><textarea>a&lt;b&gt;c</textarea>");
        check!("<table><tr><td><math><annotation-xml encoding=text/html></td></tr></table><textarea>a<b>c</textarea>", "<table><tbody><tr><td><math><annotation-xml encoding=\"text/html\"></annotation-xml></math></td></tr></tbody></table><textarea>a&lt;b&gt;c</textarea>", "<table><tbody><tr><td><math><annotation-xml encoding=\"text/html\"></annotation-xml></math></td></tr></tbody></table><textarea>a&lt;b&gt;c</textarea>");
        check!("<table><tr><td><math><mtext></td></tr></table><textarea>a<b>c</textarea>", "<table><tbody><tr><td><math><mtext></mtext></math></td></tr></tbody></table><textarea>a&lt;b&gt;c</textarea>", "<table><tbody><tr><td><math><mtext></mtext></math></td></tr></tbody></table><textarea>a&lt;b&gt;c</textarea>");
        check!("<table><tr><td></table></td></table>", "<table><tbody><tr><td></td></tr></tbody></table>", "<table><tbody><tr><td></td></tr></tbody></table>");
        check!("<select><option></optgroup>x", "<select><option>x</option></select>", "<select><option>x</option></select>");
        check!("<select><optgroup><option><object></optgroup>x", "<select><optgroup><option><object>x</object></option></optgroup></select>", "<select><optgroup><option><object>x</object></option></optgroup></select>");
        check!("<select><optgroup><option><template></optgroup>x", "<select><optgroup><option><template>x</template></option></optgroup></select>", "<select><optgroup><option><template>x</template></option></optgroup></select>");
        check!("<select><optgroup><option><div><span>x</optgroup>y", "<select><optgroup><option><div><span>xy</span></div></option></optgroup></select>", "<select><optgroup><option><div><span>xy</span></div></option></optgroup></select>");
        check!("<select><optgroup><option><span><div>x</optgroup>y", "<select><optgroup><option><span><div>xy</div></span></option></optgroup></select>", "<select><optgroup><option><span><div>xy</div></span></option></optgroup></select>");
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    // END-TAG-TESTS-END
    // CODEX8-TESTS-START
    #[test]
    fn codex8_foreign_template_and_frameset_follow_chrome_159() {
        // Chrome 159 (codex8_159.py): an SVG or MathML element named `template` is no
        // template element; "in frameset" takes `frame`, `frameset`, `noframes`,
        // comments and whitespace only, and a `frameset` replaces the body of a
        // document while the frameset-ok flag is set.
        // Left out: 1 case(s) that need table insertion modes: a table part inside a template closes the open section (not modeled yet).
        let mut failures = Vec::new();
        macro_rules! check {
            ($markup:expr, $doc:expr) => {
                let doc = parse_html(&format!("<!doctype html><body>{}", $markup));
                let fragment = parse_fragment($markup, Namespace::Html);
                let actual = [doc.inner_html(doc.body().unwrap()), fragment.inner_html(fragment.root())];
                let expected = [$doc.to_owned(), $doc.to_owned()];
                if actual[0] != expected[0] {
                    failures.push(format!(
                        "{}\n  doc: {}\n   vs: {}", $markup, actual[0], expected[0]
                    ));
                }
                if actual[1] != expected[1] {
                    failures.push(format!(
                        "{}\n frag: {}\n   vs: {}", $markup, actual[1], expected[1]
                    ));
                }
            };
        }
        macro_rules! in_context {
            ($markup:expr, $ns:expr, $tag:expr, $expected:expr) => {
                let context = FragmentContext {
                    namespace: $ns,
                    tag_name: $tag,
                    attrs: &[],
                };
                let fragment = parse_fragment_with_context($markup, context);
                let actual = fragment.inner_html(fragment.root());
                if actual != $expected {
                    failures.push(format!("{} [{}]\n  got: {}\n   vs: {}", $markup, $tag, actual, $expected));
                }
            };
        }
        macro_rules! document {
            ($markup:expr, $expected:expr) => {
                let doc = parse_html(&format!("<!doctype html>{}", $markup));
                let html = doc.document_element().unwrap();
                let actual = doc.outer_html(html);
                if actual != $expected {
                    failures.push(format!("{} (document)\n  got: {}\n   vs: {}", $markup, actual, $expected));
                }
            };
        }
        check!("<svg><template></svg><textarea>a<b>c</textarea>", "<svg><template></template></svg><textarea>a&lt;b&gt;c</textarea>");
        in_context!("<svg><template></svg><textarea>a<b>c</textarea>", Namespace::Html, "td", "<svg><template></template></svg><textarea>a&lt;b&gt;c</textarea>");
        in_context!("<svg><template></svg><textarea>a<b>c</textarea>", Namespace::Html, "template", "<svg><template></template></svg><textarea>a&lt;b&gt;c</textarea>");
        in_context!("<svg><template></svg><textarea>a<b>c</textarea>", Namespace::Html, "frameset", "");
        in_context!("<svg><template></svg><textarea>a<b>c</textarea>", Namespace::Svg, "svg", "<svg><template></template></svg><textarea>a</textarea><b>c</b>");
        check!("<svg><template><g></template></svg><title>a<b>c</title>", "<svg><template><g></g></template></svg><title>a&lt;b&gt;c</title>");
        in_context!("<svg><template><g></template></svg><title>a<b>c</title>", Namespace::Html, "td", "<svg><template><g></g></template></svg><title>a&lt;b&gt;c</title>");
        in_context!("<svg><template><g></template></svg><title>a<b>c</title>", Namespace::Html, "template", "<svg><template><g></g></template></svg><title>a&lt;b&gt;c</title>");
        in_context!("<svg><template><g></template></svg><title>a<b>c</title>", Namespace::Html, "frameset", "");
        in_context!("<svg><template><g></template></svg><title>a<b>c</title>", Namespace::Svg, "svg", "<svg><template><g></g></template></svg><title>a<b>c</b></title>");
        check!("<math><template></math><textarea>a<b>c</textarea>", "<math><template></template></math><textarea>a&lt;b&gt;c</textarea>");
        in_context!("<math><template></math><textarea>a<b>c</textarea>", Namespace::Html, "td", "<math><template></template></math><textarea>a&lt;b&gt;c</textarea>");
        in_context!("<math><template></math><textarea>a<b>c</textarea>", Namespace::Html, "template", "<math><template></template></math><textarea>a&lt;b&gt;c</textarea>");
        in_context!("<math><template></math><textarea>a<b>c</textarea>", Namespace::Html, "frameset", "");
        in_context!("<math><template></math><textarea>a<b>c</textarea>", Namespace::Svg, "svg", "<math><template></template></math><textarea>a</textarea><b>c</b>");
        check!("<svg><template></svg><script>a<b>c</script>", "<svg><template></template></svg><script>a<b>c</script>");
        in_context!("<svg><template></svg><script>a<b>c</script>", Namespace::Html, "td", "<svg><template></template></svg><script>a<b>c</script>");
        in_context!("<svg><template></svg><script>a<b>c</script>", Namespace::Html, "template", "<svg><template></template></svg><script>a<b>c</script>");
        in_context!("<svg><template></svg><script>a<b>c</script>", Namespace::Html, "frameset", "");
        in_context!("<svg><template></svg><script>a<b>c</script>", Namespace::Svg, "svg", "<svg><template></template></svg><script>a</script><b>c</b>");
        check!("<div><svg><template></div><textarea>a<b>c</textarea>", "<div><svg><template></template></svg></div><textarea>a&lt;b&gt;c</textarea>");
        in_context!("<div><svg><template></div><textarea>a<b>c</textarea>", Namespace::Html, "td", "<div><svg><template></template></svg></div><textarea>a&lt;b&gt;c</textarea>");
        in_context!("<div><svg><template></div><textarea>a<b>c</textarea>", Namespace::Html, "template", "<div><svg><template></template></svg></div><textarea>a&lt;b&gt;c</textarea>");
        in_context!("<div><svg><template></div><textarea>a<b>c</textarea>", Namespace::Html, "frameset", "");
        in_context!("<div><svg><template></div><textarea>a<b>c</textarea>", Namespace::Svg, "svg", "<div><svg><template></template></svg></div><textarea>a</textarea><b>c</b>");
        check!("<svg><template><b>x</template><textarea>a<b>c</textarea>", "<svg><template></template></svg><b>x<textarea>a&lt;b&gt;c</textarea></b>");
        in_context!("<svg><template><b>x</template><textarea>a<b>c</textarea>", Namespace::Html, "td", "<svg><template></template></svg><b>x<textarea>a&lt;b&gt;c</textarea></b>");
        in_context!("<svg><template><b>x</template><textarea>a<b>c</textarea>", Namespace::Html, "template", "<svg><template></template></svg><b>x<textarea>a&lt;b&gt;c</textarea></b>");
        in_context!("<svg><template><b>x</template><textarea>a<b>c</textarea>", Namespace::Html, "frameset", "");
        in_context!("<svg><template><b>x</template><textarea>a<b>c</textarea>", Namespace::Svg, "svg", "<svg><template></template></svg><b>x<textarea>a&lt;b&gt;c</textarea></b>");
        check!("<svg><template></template></svg><textarea>a<b>c</textarea>", "<svg><template></template></svg><textarea>a&lt;b&gt;c</textarea>");
        in_context!("<svg><template></template></svg><textarea>a<b>c</textarea>", Namespace::Html, "td", "<svg><template></template></svg><textarea>a&lt;b&gt;c</textarea>");
        in_context!("<svg><template></template></svg><textarea>a<b>c</textarea>", Namespace::Html, "template", "<svg><template></template></svg><textarea>a&lt;b&gt;c</textarea>");
        in_context!("<svg><template></template></svg><textarea>a<b>c</textarea>", Namespace::Html, "frameset", "");
        in_context!("<svg><template></template></svg><textarea>a<b>c</textarea>", Namespace::Svg, "svg", "<svg><template></template></svg><textarea>a</textarea><b>c</b>");
        check!("<svg><desc><template></svg><textarea>a<b>c</textarea>", "<svg><desc><template><textarea>a&lt;b&gt;c</textarea></template></desc></svg>");
        in_context!("<svg><desc><template></svg><textarea>a<b>c</textarea>", Namespace::Html, "td", "<svg><desc><template><textarea>a&lt;b&gt;c</textarea></template></desc></svg>");
        in_context!("<svg><desc><template></svg><textarea>a<b>c</textarea>", Namespace::Html, "template", "<svg><desc><template><textarea>a&lt;b&gt;c</textarea></template></desc></svg>");
        in_context!("<svg><desc><template></svg><textarea>a<b>c</textarea>", Namespace::Html, "frameset", "");
        in_context!("<svg><desc><template></svg><textarea>a<b>c</textarea>", Namespace::Svg, "svg", "<svg><desc><template><textarea>a&lt;b&gt;c</textarea></template></desc></svg>");
        check!("<svg><template><template></template></svg><textarea>a<b>c</textarea>", "<svg><template><template></template></template></svg><textarea>a&lt;b&gt;c</textarea>");
        in_context!("<svg><template><template></template></svg><textarea>a<b>c</textarea>", Namespace::Html, "td", "<svg><template><template></template></template></svg><textarea>a&lt;b&gt;c</textarea>");
        in_context!("<svg><template><template></template></svg><textarea>a<b>c</textarea>", Namespace::Html, "template", "<svg><template><template></template></template></svg><textarea>a&lt;b&gt;c</textarea>");
        in_context!("<svg><template><template></template></svg><textarea>a<b>c</textarea>", Namespace::Html, "frameset", "");
        in_context!("<svg><template><template></template></svg><textarea>a<b>c</textarea>", Namespace::Svg, "svg", "<svg><template><template></template></template></svg><textarea>a</textarea><b>c</b>");
        check!("<svg><foreignObject><template></foreignObject><textarea>a<b>c</textarea>", "<svg><foreignObject><template><textarea>a&lt;b&gt;c</textarea></template></foreignObject></svg>");
        in_context!("<svg><foreignObject><template></foreignObject><textarea>a<b>c</textarea>", Namespace::Html, "td", "<svg><foreignObject><template><textarea>a&lt;b&gt;c</textarea></template></foreignObject></svg>");
        in_context!("<svg><foreignObject><template></foreignObject><textarea>a<b>c</textarea>", Namespace::Html, "template", "<svg><foreignObject><template><textarea>a&lt;b&gt;c</textarea></template></foreignObject></svg>");
        in_context!("<svg><foreignObject><template></foreignObject><textarea>a<b>c</textarea>", Namespace::Html, "frameset", "");
        in_context!("<svg><foreignObject><template></foreignObject><textarea>a<b>c</textarea>", Namespace::Svg, "svg", "<svg><foreignObject><template><textarea>a&lt;b&gt;c</textarea></template></foreignObject></svg>");
        check!("<svg><template></svg></p><textarea>a<b>c</textarea>", "<svg><template></template></svg><p></p><textarea>a&lt;b&gt;c</textarea>");
        in_context!("<svg><template></svg></p><textarea>a<b>c</textarea>", Namespace::Html, "td", "<svg><template></template></svg><p></p><textarea>a&lt;b&gt;c</textarea>");
        in_context!("<svg><template></svg></p><textarea>a<b>c</textarea>", Namespace::Html, "template", "<svg><template></template></svg><p></p><textarea>a&lt;b&gt;c</textarea>");
        in_context!("<svg><template></svg></p><textarea>a<b>c</textarea>", Namespace::Html, "frameset", "");
        in_context!("<svg><template></svg></p><textarea>a<b>c</textarea>", Namespace::Svg, "svg", "<svg><template></template></svg><p></p><textarea>a</textarea><b>c</b>");
        check!("<svg><g><template></g><textarea>a<b>c</textarea>", "<svg><g><template></template></g><textarea>a</textarea></svg><b>c</b>");
        in_context!("<svg><g><template></g><textarea>a<b>c</textarea>", Namespace::Html, "td", "<svg><g><template></template></g><textarea>a</textarea></svg><b>c</b>");
        in_context!("<svg><g><template></g><textarea>a<b>c</textarea>", Namespace::Html, "template", "<svg><g><template></template></g><textarea>a</textarea></svg><b>c</b>");
        in_context!("<svg><g><template></g><textarea>a<b>c</textarea>", Namespace::Html, "frameset", "");
        in_context!("<svg><g><template></g><textarea>a<b>c</textarea>", Namespace::Svg, "svg", "<svg><g><template></template></g><textarea>a</textarea></svg><b>c</b>");
        check!("<frameset><frame src=a></frameset>", "");
        in_context!("<frameset><frame src=a></frameset>", Namespace::Html, "td", "");
        in_context!("<frameset><frame src=a></frameset>", Namespace::Html, "template", "");
        in_context!("<frameset><frame src=a></frameset>", Namespace::Html, "frameset", "<frameset><frame src=\"a\"></frameset>");
        in_context!("<frameset><frame src=a></frameset>", Namespace::Svg, "svg", "<frameset><frame src=\"a\"></frame></frameset>");
        check!("<frameset><frame src=a><p>x", "<p>x</p>");
        in_context!("<frameset><frame src=a><p>x", Namespace::Html, "td", "<p>x</p>");
        in_context!("<frameset><frame src=a><p>x", Namespace::Html, "template", "<p>x</p>");
        in_context!("<frameset><frame src=a><p>x", Namespace::Html, "frameset", "<frameset><frame src=\"a\"></frameset>");
        in_context!("<frameset><frame src=a><p>x", Namespace::Svg, "svg", "<frameset><frame src=\"a\"></frame></frameset><p>x</p>");
        check!("<frameset><div>x</div><frame src=b>", "<div>x</div>");
        in_context!("<frameset><div>x</div><frame src=b>", Namespace::Html, "td", "<div>x</div>");
        in_context!("<frameset><div>x</div><frame src=b>", Namespace::Html, "template", "<div>x</div>");
        in_context!("<frameset><div>x</div><frame src=b>", Namespace::Html, "frameset", "<frameset><frame src=\"b\"></frameset>");
        in_context!("<frameset><div>x</div><frame src=b>", Namespace::Svg, "svg", "<frameset></frameset><div>x</div><frame src=\"b\"></frame>");
        check!("<frameset><textarea>a<b>c</textarea>", "<textarea>a&lt;b&gt;c</textarea>");
        in_context!("<frameset><textarea>a<b>c</textarea>", Namespace::Html, "td", "<textarea>a&lt;b&gt;c</textarea>");
        in_context!("<frameset><textarea>a<b>c</textarea>", Namespace::Html, "template", "<textarea>a&lt;b&gt;c</textarea>");
        in_context!("<frameset><textarea>a<b>c</textarea>", Namespace::Html, "frameset", "<frameset></frameset>");
        in_context!("<frameset><textarea>a<b>c</textarea>", Namespace::Svg, "svg", "<frameset><textarea>a</textarea></frameset><b>c</b>");
        check!("<frameset><script>a<b>c</script>", "<script>a<b>c</script>");
        in_context!("<frameset><script>a<b>c</script>", Namespace::Html, "td", "<script>a<b>c</script>");
        in_context!("<frameset><script>a<b>c</script>", Namespace::Html, "template", "<script>a<b>c</script>");
        in_context!("<frameset><script>a<b>c</script>", Namespace::Html, "frameset", "<frameset></frameset>");
        in_context!("<frameset><script>a<b>c</script>", Namespace::Svg, "svg", "<frameset><script>a</script></frameset><b>c</b>");
        check!("<frameset><style>a</style>x", "<style>a</style>x");
        in_context!("<frameset><style>a</style>x", Namespace::Html, "td", "<style>a</style>x");
        in_context!("<frameset><style>a</style>x", Namespace::Html, "template", "<style>a</style>x");
        in_context!("<frameset><style>a</style>x", Namespace::Html, "frameset", "<frameset></frameset>");
        in_context!("<frameset><style>a</style>x", Namespace::Svg, "svg", "<frameset><style>a</style>x</frameset>");
        check!("<frameset><title>a<b>c</title>", "<title>a&lt;b&gt;c</title>");
        in_context!("<frameset><title>a<b>c</title>", Namespace::Html, "td", "<title>a&lt;b&gt;c</title>");
        in_context!("<frameset><title>a<b>c</title>", Namespace::Html, "template", "<title>a&lt;b&gt;c</title>");
        in_context!("<frameset><title>a<b>c</title>", Namespace::Html, "frameset", "<frameset></frameset>");
        in_context!("<frameset><title>a<b>c</title>", Namespace::Svg, "svg", "<frameset><title>a<b>c</b></title></frameset>");
        check!("<frameset><!--c--><frame src=a>", "<!--c-->");
        in_context!("<frameset><!--c--><frame src=a>", Namespace::Html, "td", "<!--c-->");
        in_context!("<frameset><!--c--><frame src=a>", Namespace::Html, "template", "<!--c-->");
        in_context!("<frameset><!--c--><frame src=a>", Namespace::Html, "frameset", "<frameset><!--c--><frame src=\"a\"></frameset>");
        in_context!("<frameset><!--c--><frame src=a>", Namespace::Svg, "svg", "<frameset><!--c--><frame src=\"a\"></frame></frameset>");
        check!("<frameset><noframes>a<b>c</noframes>", "<noframes>a<b>c</noframes>");
        in_context!("<frameset><noframes>a<b>c</noframes>", Namespace::Html, "td", "<noframes>a<b>c</noframes>");
        in_context!("<frameset><noframes>a<b>c</noframes>", Namespace::Html, "template", "<noframes>a<b>c</noframes>");
        in_context!("<frameset><noframes>a<b>c</noframes>", Namespace::Html, "frameset", "<frameset><noframes>a<b>c</noframes></frameset>");
        in_context!("<frameset><noframes>a<b>c</noframes>", Namespace::Svg, "svg", "<frameset><noframes>a</noframes></frameset><b>c</b>");
        check!("<frameset></frameset><frame src=a>", "");
        in_context!("<frameset></frameset><frame src=a>", Namespace::Html, "td", "");
        in_context!("<frameset></frameset><frame src=a>", Namespace::Html, "template", "");
        in_context!("<frameset></frameset><frame src=a>", Namespace::Html, "frameset", "<frameset></frameset><frame src=\"a\">");
        in_context!("<frameset></frameset><frame src=a>", Namespace::Svg, "svg", "<frameset></frameset><frame src=\"a\"></frame>");
        check!("<frame src=a></frameset>", "");
        in_context!("<frame src=a></frameset>", Namespace::Html, "td", "");
        in_context!("<frame src=a></frameset>", Namespace::Html, "template", "");
        in_context!("<frame src=a></frameset>", Namespace::Html, "frameset", "<frame src=\"a\">");
        in_context!("<frame src=a></frameset>", Namespace::Svg, "svg", "<frame src=\"a\"></frame>");
        check!("<frameset><frameset><frame src=a></frameset><frame src=b>", "");
        in_context!("<frameset><frameset><frame src=a></frameset><frame src=b>", Namespace::Html, "td", "");
        in_context!("<frameset><frameset><frame src=a></frameset><frame src=b>", Namespace::Html, "template", "");
        in_context!("<frameset><frameset><frame src=a></frameset><frame src=b>", Namespace::Html, "frameset", "<frameset><frameset><frame src=\"a\"></frameset><frame src=\"b\"></frameset>");
        in_context!("<frameset><frameset><frame src=a></frameset><frame src=b>", Namespace::Svg, "svg", "<frameset><frameset><frame src=\"a\"></frame></frameset><frame src=\"b\"></frame></frameset>");
        check!("<frameset><html x=1>", "");
        in_context!("<frameset><html x=1>", Namespace::Html, "td", "");
        in_context!("<frameset><html x=1>", Namespace::Html, "template", "");
        in_context!("<frameset><html x=1>", Namespace::Html, "frameset", "<frameset></frameset>");
        in_context!("<frameset><html x=1>", Namespace::Svg, "svg", "<frameset><html x=\"1\"></html></frameset>");
        check!("<frameset><col>", "");
        in_context!("<frameset><col>", Namespace::Html, "td", "");
        in_context!("<frameset><col>", Namespace::Html, "template", "");
        in_context!("<frameset><col>", Namespace::Html, "frameset", "<frameset></frameset>");
        in_context!("<frameset><col>", Namespace::Svg, "svg", "<frameset><col></col></frameset>");
        check!("<frameset><frame src=a></frameset><frame src=b>", "");
        in_context!("<frameset><frame src=a></frameset><frame src=b>", Namespace::Html, "td", "");
        in_context!("<frameset><frame src=a></frameset><frame src=b>", Namespace::Html, "template", "");
        in_context!("<frameset><frame src=a></frameset><frame src=b>", Namespace::Html, "frameset", "<frameset><frame src=\"a\"></frameset><frame src=\"b\">");
        in_context!("<frameset><frame src=a></frameset><frame src=b>", Namespace::Svg, "svg", "<frameset><frame src=\"a\"></frame></frameset><frame src=\"b\"></frame>");
        check!("<frameset> <frame src=a>", " ");
        in_context!("<frameset> <frame src=a>", Namespace::Html, "td", " ");
        in_context!("<frameset> <frame src=a>", Namespace::Html, "template", " ");
        in_context!("<frameset> <frame src=a>", Namespace::Html, "frameset", "<frameset> <frame src=\"a\"></frameset>");
        in_context!("<frameset> <frame src=a>", Namespace::Svg, "svg", "<frameset> <frame src=\"a\"></frame></frameset>");
        check!("<form><svg><template><form>x", "<form><svg><template><form>x</form></template></svg></form>");
        in_context!("<form><svg><template><form>x", Namespace::Html, "td", "<form><svg><template><form>x</form></template></svg></form>");
        in_context!("<form><svg><template><form>x", Namespace::Html, "template", "<form><svg><template><form>x</form></template></svg></form>");
        in_context!("<form><svg><template><form>x", Namespace::Html, "frameset", "");
        in_context!("<form><svg><template><form>x", Namespace::Svg, "svg", "<form><svg><template><form>x</form></template></svg></form>");
        check!("<form><svg><template></form><p>x", "<form><svg><template></template></svg></form><p>x</p>");
        in_context!("<form><svg><template></form><p>x", Namespace::Html, "td", "<form><svg><template></template></svg></form><p>x</p>");
        in_context!("<form><svg><template></form><p>x", Namespace::Html, "template", "<form><svg><template></template></svg></form><p>x</p>");
        in_context!("<form><svg><template></form><p>x", Namespace::Html, "frameset", "");
        in_context!("<form><svg><template></form><p>x", Namespace::Svg, "svg", "<form><svg><template></template></svg></form><p>x</p>");
        check!("<frameset><textarea><frame src=a></textarea>", "<textarea>&lt;frame src=a&gt;</textarea>");
        in_context!("<frameset><textarea><frame src=a></textarea>", Namespace::Html, "td", "<textarea>&lt;frame src=a&gt;</textarea>");
        in_context!("<frameset><textarea><frame src=a></textarea>", Namespace::Html, "template", "<textarea>&lt;frame src=a&gt;</textarea>");
        in_context!("<frameset><textarea><frame src=a></textarea>", Namespace::Html, "frameset", "<frameset><frame src=\"a\"></frameset>");
        in_context!("<frameset><textarea><frame src=a></textarea>", Namespace::Svg, "svg", "<frameset><textarea><frame src=\"a\"></frame></textarea></frameset>");
        check!("<frameset><script><frame src=a></script>", "<script><frame src=a></script>");
        in_context!("<frameset><script><frame src=a></script>", Namespace::Html, "td", "<script><frame src=a></script>");
        in_context!("<frameset><script><frame src=a></script>", Namespace::Html, "template", "<script><frame src=a></script>");
        in_context!("<frameset><script><frame src=a></script>", Namespace::Html, "frameset", "<frameset><frame src=\"a\"></frameset>");
        in_context!("<frameset><script><frame src=a></script>", Namespace::Svg, "svg", "<frameset><script><frame src=\"a\"></frame></script></frameset>");
        check!("<form><svg><template></form><g>x", "<form><svg><template><g>x</g></template></svg></form>");
        in_context!("<form><svg><template></form><g>x", Namespace::Html, "td", "<form><svg><template><g>x</g></template></svg></form>");
        in_context!("<form><svg><template></form><g>x", Namespace::Html, "template", "<form><svg><template><g>x</g></template></svg></form>");
        in_context!("<form><svg><template></form><g>x", Namespace::Html, "frameset", "");
        in_context!("<form><svg><template></form><g>x", Namespace::Svg, "svg", "<form><svg><template></template></svg></form><g>x</g>");
        check!("<frameset>a b<frame src=a>", "a b");
        in_context!("<frameset>a b<frame src=a>", Namespace::Html, "td", "a b");
        in_context!("<frameset>a b<frame src=a>", Namespace::Html, "template", "a b");
        in_context!("<frameset>a b<frame src=a>", Namespace::Html, "frameset", "<frameset> <frame src=\"a\"></frameset>");
        in_context!("<frameset>a b<frame src=a>", Namespace::Svg, "svg", "<frameset>a b<frame src=\"a\"></frame></frameset>");
        check!("<frameset><!doctype html><frame src=a>", "");
        in_context!("<frameset><!doctype html><frame src=a>", Namespace::Html, "td", "");
        in_context!("<frameset><!doctype html><frame src=a>", Namespace::Html, "template", "");
        in_context!("<frameset><!doctype html><frame src=a>", Namespace::Html, "frameset", "<frameset><frame src=\"a\"></frameset>");
        in_context!("<frameset><!doctype html><frame src=a>", Namespace::Svg, "svg", "<frameset><frame src=\"a\"></frame></frameset>");
        check!("<template><frameset><col>", "<template></template>");
        in_context!("<template><frameset><col>", Namespace::Html, "td", "<template></template>");
        in_context!("<template><frameset><col>", Namespace::Html, "template", "<template></template>");
        in_context!("<template><frameset><col>", Namespace::Html, "frameset", "<frameset></frameset>");
        in_context!("<template><frameset><col>", Namespace::Svg, "svg", "<template><frameset><col></col></frameset></template>");
        check!("<template><div><col>", "<template><div></div></template>");
        in_context!("<template><div><col>", Namespace::Html, "td", "<template><div></div></template>");
        in_context!("<template><div><col>", Namespace::Html, "template", "<template><div></div></template>");
        in_context!("<template><div><col>", Namespace::Html, "frameset", "");
        in_context!("<template><div><col>", Namespace::Svg, "svg", "<template></template><div></div>");
        check!("<template><div><tr>", "<template><div></div></template>");
        in_context!("<template><div><tr>", Namespace::Html, "td", "<template><div></div></template>");
        in_context!("<template><div><tr>", Namespace::Html, "template", "<template><div></div></template>");
        in_context!("<template><div><tr>", Namespace::Html, "frameset", "");
        in_context!("<template><div><tr>", Namespace::Svg, "svg", "<template></template><div></div>");
        check!("<template><script>1</script><col>", "<template><script>1</script><col></template>");
        in_context!("<template><script>1</script><col>", Namespace::Html, "td", "<template><script>1</script><col></template>");
        in_context!("<template><script>1</script><col>", Namespace::Html, "template", "<template><script>1</script><col></template>");
        in_context!("<template><script>1</script><col>", Namespace::Html, "frameset", "");
        in_context!("<template><script>1</script><col>", Namespace::Svg, "svg", "<template><script>1</script><col></col></template>");
        document!("<frameset><frame src=a></frameset>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<frameset><frame src=a><p>x", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<frameset><div>x</div><frame src=b", "<html><head></head><frameset></frameset></html>");
        document!("<html><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<title>t</title><frameset><frame src=a>", "<html><head><title>t</title></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<script>1</script><frameset><frame src=a>", "<html><head><script>1</script></head><frameset><frame src=\"a\"></frameset></html>");
        document!(" x<frameset><frame src=a>", "<html><head></head><body>x</body></html>");
        document!("<!--c--><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<frameset><noframes>a<b>c</noframes>", "<html><head></head><frameset><noframes>a<b>c</noframes></frameset></html>");
        document!("<frameset></frameset>x", "<html><head></head><frameset></frameset></html>");
        document!("<frameset><frame src=a></frameset><frame src=b>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<body><frameset><frame src=a>", "<html><head></head><body></body></html>");
        document!("<frameset><body>x", "<html><head></head><frameset></frameset></html>");
        document!("<frameset><p>x</frameset><p>y", "<html><head></head><frameset></frameset></html>");
        document!("<frameset><frame src=a></frameset><!--c-->", "<html><head></head><frameset><frame src=\"a\"></frameset><!--c--></html>");
        document!(" <frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<html><head><title>t</title></head><frameset><frame src=a></frameset></html>", "<html><head><title>t</title></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<frameset></frameset> x", "<html><head></head><frameset></frameset> </html>");
        document!("<frameset><!doctype html><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<frameset>a b<frame src=a>", "<html><head></head><frameset> <frame src=\"a\"></frameset></html>");
        document!("<frameset></frameset><noframes>a<b>c</noframes>", "<html><head></head><frameset></frameset><noframes>a<b>c</noframes></html>");
        document!("<frameset></frameset><body>x", "<html><head></head><frameset></frameset></html>");
        document!("<frameset></frameset><frame src=b>", "<html><head></head><frameset></frameset></html>");
        document!("<frameset><frameset></frameset><frame src=b>", "<html><head></head><frameset><frameset></frameset><frame src=\"b\"></frameset></html>");
        document!("<frameset><noframes>a<b>c</noframes><frame src=b>", "<html><head></head><frameset><noframes>a<b>c</noframes><frame src=\"b\"></frameset></html>");
        document!(" x", "<html><head></head><body>x</body></html>");
        document!("\n x", "<html><head></head><body>x</body></html>");
        document!("<noscript></noscript><frameset><frame src=a>", "<html><head><noscript></noscript></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<frameset></frameset><!--c-->", "<html><head></head><frameset></frameset><!--c--></html>");
        document!("<frameset><html x=1><frame src=a>", "<html x=\"1\"><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<template></template><frameset><frame src=a>", "<html><head><template></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<template><frameset><frame src=a>", "<html><head><template></template></head><body></body></html>");
        document!("<head><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<frameset><script>a<b>c</script><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        in_context!("<tr><td>cell</td></tr>", Namespace::Html, "template", "<tr><td>cell</td></tr>");
        in_context!("<td>x", Namespace::Html, "template", "<td>x</td>");
        in_context!("<caption>c", Namespace::Html, "template", "<caption>c</caption>");
        in_context!("<col>", Namespace::Html, "template", "<col>");
        in_context!("<colgroup><col>", Namespace::Html, "template", "<colgroup><col></colgroup>");
        in_context!("<tbody><tr><td>x", Namespace::Html, "template", "<tbody><tr><td>x</td></tr></tbody>");
        in_context!("<body>x", Namespace::Html, "template", "x");
        in_context!("<frameset>", Namespace::Html, "template", "");
        in_context!("<frame>", Namespace::Html, "template", "");
        in_context!("<html x=1>y", Namespace::Html, "template", "y");
        in_context!("<head>", Namespace::Html, "template", "");
        in_context!("<script>1</script>", Namespace::Html, "template", "<script>1</script>");
        in_context!("<p>a<div>b", Namespace::Html, "template", "<p>a</p><div>b</div>");
        in_context!("<table><tr><td>x", Namespace::Html, "template", "<table><tbody><tr><td>x</td></tr></tbody></table>");
        in_context!("<template><tr>", Namespace::Html, "template", "<template><tr></tr></template>");
        in_context!("<option>x", Namespace::Html, "template", "<option>x</option>");
        in_context!("<li>x", Namespace::Html, "template", "<li>x</li>");
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    #[test]
    fn template_inner_html_parses_in_the_template_context_like_chrome_159() {
        // Chrome 159 (codex8_159.py): `template.innerHTML` parses with the template
        // as the context element, so table parts are kept.
        // Left out: 1 case(s) that need table insertion modes: text in "in row" is inserted after the row closes (not modeled yet).
        for (html, expected) in [
            ("<tr><td>cell</td></tr>", "<tr><td>cell</td></tr>"),
            ("<td>x", "<td>x</td>"),
            ("<caption>c", "<caption>c</caption>"),
            ("<col>", "<col>"),
            ("<colgroup><col>", "<colgroup><col></colgroup>"),
            ("<tbody><tr><td>x", "<tbody><tr><td>x</td></tr></tbody>"),
            ("<body>x", "x"),
            ("<frameset>", ""),
            ("<frame>", ""),
            ("<html x=1>y", "y"),
            ("<head>", ""),
            ("<script>1</script>", "<script>1</script>"),
            ("<p>a<div>b", "<p>a</p><div>b</div>"),
            ("<table><tr><td>x", "<table><tbody><tr><td>x</td></tr></tbody></table>"),
            ("<template><tr>", "<template><tr></tr></template>"),
            ("<option>x", "<option>x</option>"),
            ("<li>x", "<li>x</li>"),
        ] {
            let mut doc = Document::new();
            let template = doc.create_element("template", Namespace::Html, Vec::new());
            doc.set_inner_html(template, html);
            assert_eq!(doc.inner_html(template), expected, "{html}");
        }
    }

    // CODEX8-TESTS-END
    // CODEX9-TESTS-START
    #[test]
    fn codex9_foreign_scope_and_after_frameset_follow_chrome_159() {
        // Chrome 159 (codex9_159.py): a scope boundary of MathML or SVG counts in
        // its own namespace only, `</form>` closes a foreign form in the
        // tokenizer as in the tree builders, a comment between the `html` and
        // `head` start tags stays in `html`, and after the frameset of a
        // document the tokenizer takes no start tag but `noframes`.
        // Left out: 1 case(s) that need foster parenting (not modeled yet).
        let mut failures = Vec::new();
        macro_rules! check {
            ($markup:expr, $doc:expr) => {
                let doc = parse_html(&format!("<!doctype html><body>{}", $markup));
                let actual = doc.inner_html(doc.body().unwrap());
                if actual != $doc {
                    failures.push(format!(
                        "{}\n  doc: {}\n   vs: {}", $markup, actual, $doc
                    ));
                }
            };
        }
        macro_rules! document {
            ($markup:expr, $expected:expr) => {
                let doc = parse_html(&format!("<!doctype html>{}", $markup));
                let html = doc.document_element().unwrap();
                let actual = format!("{}|{}", doc.outer_html(html), doc.child_ids(doc.root()).count());
                if actual != $expected {
                    failures.push(format!("{} (document)\n  got: {}\n   vs: {}", $markup, actual, $expected));
                }
            };
        }
        macro_rules! in_context {
            ($markup:expr, $expected:expr) => {
                let context = FragmentContext {
                    namespace: Namespace::Html,
                    tag_name: "frameset",
                    attrs: &[],
                };
                let fragment = parse_fragment_with_context($markup, context);
                let actual = fragment.inner_html(fragment.root());
                if actual != $expected {
                    failures.push(format!("{} [frameset]\n  got: {}\n   vs: {}", $markup, actual, $expected));
                }
            };
        }
        check!("<div><svg><form><foreignObject></form></div></foreignObject><textarea>a<b>c</textarea>", "<div><svg><form><foreignObject></foreignObject></form></svg></div><textarea>a&lt;b&gt;c</textarea>");
        check!("<div><svg><form></form></div><textarea>a<b>c</textarea>", "<div><svg><form></form></svg></div><textarea>a&lt;b&gt;c</textarea>");
        check!("<div><svg><g><form></form></div><textarea>a<b>c</textarea>", "<div><svg><g><form></form></g></svg></div><textarea>a&lt;b&gt;c</textarea>");
        check!("<div><math><form><mi></form></div><textarea>a<b>c</textarea>", "<div><math><form><mi></mi></form></math></div><textarea>a&lt;b&gt;c</textarea>");
        check!("<div><svg><form></div><textarea>a<b>c</textarea>", "<div><svg><form></form></svg></div><textarea>a&lt;b&gt;c</textarea>");
        check!("<div><svg><mi></div><textarea>a<b>c</textarea>", "<div><svg><mi></mi></svg></div><textarea>a&lt;b&gt;c</textarea>");
        check!("<div><svg><mo></div><textarea>a<b>c</textarea>", "<div><svg><mo></mo></svg></div><textarea>a&lt;b&gt;c</textarea>");
        check!("<div><svg><mparsed></div><textarea>a<b>c</textarea>", "<div><svg><mparsed></mparsed></svg></div><textarea>a&lt;b&gt;c</textarea>");
        check!("<div><svg><mtext></div><textarea>a<b>c</textarea>", "<div><svg><mtext></mtext></svg></div><textarea>a&lt;b&gt;c</textarea>");
        check!("<div><svg><annotation-xml></div><textarea>a<b>c</textarea>", "<div><svg><annotation-xml></annotation-xml></svg></div><textarea>a&lt;b&gt;c</textarea>");
        check!("<div><svg><foreignObject></div><textarea>a<b>c</textarea>", "<div><svg><foreignObject><textarea>a&lt;b&gt;c</textarea></foreignObject></svg></div>");
        check!("<div><svg><desc></div><textarea>a<b>c</textarea>", "<div><svg><desc><textarea>a&lt;b&gt;c</textarea></desc></svg></div>");
        check!("<div><svg><title></div><textarea>a<b>c</textarea>", "<div><svg><title><textarea>a&lt;b&gt;c</textarea></title></svg></div>");
        check!("<div><math><title></div><textarea>a<b>c</textarea>", "<div><math><title></title></math></div><textarea>a&lt;b&gt;c</textarea>");
        check!("<div><math><desc></div><textarea>a<b>c</textarea>", "<div><math><desc></desc></math></div><textarea>a&lt;b&gt;c</textarea>");
        check!("<div><math><foreignObject></div><textarea>a<b>c</textarea>", "<div><math><foreignobject></foreignobject></math></div><textarea>a&lt;b&gt;c</textarea>");
        check!("<td><svg><mi></td><textarea>a<b>c</textarea>", "<svg><mi><textarea>a</textarea></mi></svg><b>c</b>");
        check!("<button><svg><mi></button><textarea>a<b>c</textarea>", "<button><svg><mi></mi></svg></button><textarea>a&lt;b&gt;c</textarea>");
        check!("<template><svg><mi></template><textarea>a<b>c</textarea>", "<template><svg><mi></mi></svg></template><textarea>a&lt;b&gt;c</textarea>");
        check!("<p><svg><form><g></form></p><textarea>a<b>c</textarea>", "<p><svg><form><g></g></form></svg></p><textarea>a&lt;b&gt;c</textarea>");
        check!("<form><svg><form></form></form><textarea>a<b>c</textarea>", "<form><svg><form></form><textarea>a</textarea></svg></form><b>c</b>");
        document!("<html><!--marker--><head></head><body>x", "<html><!--marker--><head></head><body>x</body></html>|2");
        document!("<!--a--><html><!--b--><head></head><body>x", "<html><!--b--><head></head><body>x</body></html>|3");
        document!("<!--a--><!--b--><html><body>x", "<html><head></head><body>x</body></html>|4");
        document!("<html><!--c--><body>x", "<html><!--c--><head></head><body>x</body></html>|2");
        document!("<html x=1><!--c--><head></head><body>x", "<html x=\"1\"><!--c--><head></head><body>x</body></html>|2");
        document!("<!--c--><head></head><body>x", "<html><head></head><body>x</body></html>|3");
        document!("<head></head><!--c--><body>x", "<html><head></head><!--c--><body>x</body></html>|2");
        document!("<head><title>t</title></head><!--c--><body>x", "<html><head><title>t</title></head><!--c--><body>x</body></html>|2");
        document!("<html><!--a--><html><!--b--><body>x", "<html><!--a--><!--b--><head></head><body>x</body></html>|2");
        document!("<frameset></frameset><svg><noframes>a<b>c</noframes>", "<html><head></head><frameset></frameset><noframes>a<b>c</noframes></html>|2");
        document!("<frameset></frameset><div><noframes>a<b>c</noframes>", "<html><head></head><frameset></frameset><noframes>a<b>c</noframes></html>|2");
        document!("<frameset></frameset><textarea><noframes>a<b>c</noframes>", "<html><head></head><frameset></frameset><noframes>a<b>c</noframes></html>|2");
        document!("<frameset></frameset><noframes><div></noframes><p>x", "<html><head></head><frameset></frameset><noframes><div></noframes></html>|2");
        document!("<frameset></frameset><script>a<b>c</script>", "<html><head></head><frameset></frameset></html>|2");
        document!("<frameset></frameset><title>a<b>c</title><noframes>d<e</noframes>", "<html><head></head><frameset></frameset><noframes>d<e</noframes></html>|2");
        document!("<frameset><noframes>a<b>c</noframes></frameset><noframes>x<y</noframes>", "<html><head></head><frameset><noframes>a<b>c</noframes></frameset><noframes>x<y</noframes></html>|2");
        document!("<frameset><frameset></frameset></frameset><svg><noframes>a<b>c</noframes>", "<html><head></head><frameset><frameset></frameset></frameset><noframes>a<b>c</noframes></html>|2");
        document!("<frameset></frameset><html><noframes>a<b>c</noframes>", "<html><head></head><frameset></frameset><noframes>a<b>c</noframes></html>|2");
        document!("<frameset></frameset><!--c--><noframes>a<b>c</noframes>", "<html><head></head><frameset></frameset><!--c--><noframes>a<b>c</noframes></html>|2");
        in_context!("<head><title>t</title></head><!--c--><body>x", "<!--c-->");
        in_context!("<html><!--a--><html><!--b--><body>x", "<!--a--><!--b-->");
        in_context!("<frameset></frameset><svg><noframes>a<b>c</noframes>", "<frameset></frameset><noframes>a<b>c</noframes>");
        in_context!("<frameset></frameset><div><noframes>a<b>c</noframes>", "<frameset></frameset><noframes>a<b>c</noframes>");
        in_context!("<frameset></frameset><textarea><noframes>a<b>c</noframes>", "<frameset></frameset><noframes>a<b>c</noframes>");
        in_context!("<frameset></frameset><noframes><div></noframes><p>x", "<frameset></frameset><noframes><div></noframes>");
        in_context!("<frameset></frameset><script>a<b>c</script>", "<frameset></frameset>");
        in_context!("<frameset></frameset><title>a<b>c</title><noframes>d<e</noframes>", "<frameset></frameset><noframes>d<e</noframes>");
        in_context!("<frameset><noframes>a<b>c</noframes></frameset><noframes>x<y</noframes>", "<frameset><noframes>a<b>c</noframes></frameset><noframes>x<y</noframes>");
        in_context!("<frameset><frameset></frameset></frameset><svg><noframes>a<b>c</noframes>", "<frameset><frameset></frameset></frameset><noframes>a<b>c</noframes>");
        in_context!("<frameset></frameset><html><noframes>a<b>c</noframes>", "<frameset></frameset><noframes>a<b>c</noframes>");
        in_context!("<frameset></frameset><!--c--><noframes>a<b>c</noframes>", "<frameset></frameset><!--c--><noframes>a<b>c</noframes>");
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    // CODEX9-TESTS-END
    // CODEX10-TESTS-START
    #[test]
    fn codex10_void_end_tags_in_foreign_content_follow_chrome_159() {
        // Chrome 159 (codex10_159.py): an end tag closes the foreign element of
        // its name even where HTML calls the element void; text other than HTML
        // whitespace starts the body of a document, so a `frameset` after it is
        // ignored, and only HTML whitespace is dropped before the first content.
        // Left out: 12 case(s) that need the adoption agency algorithm (active formatting elements) (not modeled yet).
        let mut failures = Vec::new();
        macro_rules! check {
            ($markup:expr, $doc:expr) => {
                let doc = parse_html(&format!("<!doctype html><body>{}", $markup));
                let actual = doc.inner_html(doc.body().unwrap());
                if actual != $doc {
                    failures.push(format!(
                        "{}\n  doc: {}\n   vs: {}", $markup, actual, $doc
                    ));
                }
            };
        }
        macro_rules! document {
            ($markup:expr, $expected:expr) => {
                let doc = parse_html(&format!("<!doctype html>{}", $markup));
                let html = doc.document_element().unwrap();
                let actual = doc.outer_html(html);
                if actual != $expected {
                    failures.push(format!("{} (document)\n  got: {}\n   vs: {}", $markup, actual, $expected));
                }
            };
        }
        macro_rules! in_context {
            ($markup:expr, $ns:expr, $tag:expr, $expected:expr) => {
                let context = FragmentContext {
                    namespace: $ns,
                    tag_name: $tag,
                    attrs: &[],
                };
                let fragment = parse_fragment_with_context($markup, context);
                let actual = fragment.inner_html(fragment.root());
                if actual != $expected {
                    failures.push(format!("{} [{}]\n  got: {}\n   vs: {}", $markup, $tag, actual, $expected));
                }
            };
        }
        check!("<span><p>s</span>plain", "<span><p>splain</p></span>");
        check!("<label><p>l</label>plain", "<label><p>lplain</p></label>");
        check!("<a><table><tr><td>t</a>plain", "<a><table><tbody><tr><td>tplain</td></tr></tbody></table></a>");
        check!("<a><p>1</p>2</a>3", "<a><p>1</p>2</a>3");
        check!("<a href=x><p>link</p></a>plain", "<a href=\"x\"><p>link</p></a>plain");
        check!("<svg><link></link><circle/></svg>", "<svg><link></link><circle></circle></svg>");
        check!("<svg><br></br><circle/></svg>", "<svg></svg><br><br><circle></circle>");
        check!("<math><img></img><mi/></math>", "<math></math><img><mi></mi>");
        check!("<svg><link><g></link><circle/></svg>", "<svg><link><g></g></link><circle></circle></svg>");
        check!("<svg><desc><link></link></desc></svg>", "<svg><desc><link></desc></svg>");
        check!("<svg><foreignObject><link></link></foreignObject></svg>", "<svg><foreignObject><link></foreignObject></svg>");
        document!("x<frameset><textarea>a<b>c</textarea>", "<html><head></head><body>x<textarea>a&lt;b&gt;c</textarea></body></html>");
        document!(" x<frameset><textarea>a<b>c</textarea>", "<html><head></head><body>x<textarea>a&lt;b&gt;c</textarea></body></html>");
        document!("	\n x<frameset><textarea>a<b>c</textarea>", "<html><head></head><body>x<textarea>a&lt;b&gt;c</textarea></body></html>");
        document!("<p>x</p><frameset><textarea>a<b>c</textarea>", "<html><head></head><body><p>x</p><textarea>a&lt;b&gt;c</textarea></body></html>");
        document!("&nbsp;hello", "<html><head></head><body>&nbsp;hello</body></html>");
        document!("<html>&nbsp;hello", "<html><head></head><body>&nbsp;hello</body></html>");
        document!("&#160;a", "<html><head></head><body>&nbsp;a</body></html>");
        document!(" b", "<html><head></head><body> b</body></html>");
        document!("	\n c", "<html><head></head><body>c</body></html>");
        document!("&#9;a", "<html><head></head><body>a</body></html>");
        document!(" x<frameset><textarea>a<b>c</textarea>", "<html><head></head><body>&nbsp;x<textarea>a&lt;b&gt;c</textarea></body></html>");
        document!(" x", "<html><head></head><body> x</body></html>");
        document!("﻿x", "<html><head></head><body>﻿x</body></html>");
        document!("　x", "<html><head></head><body>　x</body></html>");
        document!(" ", "<html><head></head><body> </body></html>");
        document!(" ", "<html><head></head><body>&nbsp;</body></html>");
        document!("   ", "<html><head></head><body>  </body></html>");
        document!(" ", "<html><head></head><body> </body></html>");
        in_context!("<link></link><circle/>", Namespace::Svg, "svg", "<link></link><circle></circle>");
        in_context!("<link><circle/></link>", Namespace::Svg, "svg", "<link><circle></circle></link>");
        in_context!("<br></br><circle/>", Namespace::Svg, "svg", "<br><br><circle></circle>");
        in_context!("<img></img><circle/>", Namespace::Svg, "svg", "<img><circle></circle>");
        in_context!("<input></input>", Namespace::Svg, "svg", "<input></input>");
        in_context!("<meta></meta>", Namespace::Svg, "svg", "<meta>");
        in_context!("<area></area>", Namespace::Svg, "svg", "<area></area>");
        in_context!("<hr></hr>", Namespace::Svg, "svg", "<hr>");
        in_context!("<wbr></wbr>", Namespace::Svg, "svg", "<wbr></wbr>");
        in_context!("<col></col>", Namespace::Svg, "svg", "<col></col>");
        in_context!("<source></source>", Namespace::Svg, "svg", "<source></source>");
        in_context!("<track></track>", Namespace::Svg, "svg", "<track></track>");
        in_context!("<param></param>", Namespace::Svg, "svg", "<param></param>");
        in_context!("<embed></embed>", Namespace::Svg, "svg", "<embed>");
        in_context!("<base></base>", Namespace::Svg, "svg", "<base></base>");
        in_context!("<keygen></keygen>", Namespace::Svg, "svg", "<keygen></keygen>");
        in_context!("<link><g></link><circle/>", Namespace::Svg, "svg", "<link><g></g></link><circle></circle>");
        in_context!("<a></a><circle/>", Namespace::Svg, "svg", "<a></a><circle></circle>");
        in_context!("<p></p><circle/>", Namespace::Svg, "svg", "<p></p><circle></circle>");
        in_context!("<link></link><circle/>", Namespace::MathMl, "math", "<link></link><circle></circle>");
        in_context!("<link><circle/></link>", Namespace::MathMl, "math", "<link><circle></circle></link>");
        in_context!("<br></br><circle/>", Namespace::MathMl, "math", "<br><br><circle></circle>");
        in_context!("<img></img><circle/>", Namespace::MathMl, "math", "<img><circle></circle>");
        in_context!("<input></input>", Namespace::MathMl, "math", "<input></input>");
        in_context!("<meta></meta>", Namespace::MathMl, "math", "<meta>");
        in_context!("<area></area>", Namespace::MathMl, "math", "<area></area>");
        in_context!("<hr></hr>", Namespace::MathMl, "math", "<hr>");
        in_context!("<wbr></wbr>", Namespace::MathMl, "math", "<wbr></wbr>");
        in_context!("<col></col>", Namespace::MathMl, "math", "<col></col>");
        in_context!("<source></source>", Namespace::MathMl, "math", "<source></source>");
        in_context!("<track></track>", Namespace::MathMl, "math", "<track></track>");
        in_context!("<param></param>", Namespace::MathMl, "math", "<param></param>");
        in_context!("<embed></embed>", Namespace::MathMl, "math", "<embed>");
        in_context!("<base></base>", Namespace::MathMl, "math", "<base></base>");
        in_context!("<keygen></keygen>", Namespace::MathMl, "math", "<keygen></keygen>");
        in_context!("<link><g></link><circle/>", Namespace::MathMl, "math", "<link><g></g></link><circle></circle>");
        in_context!("<a></a><circle/>", Namespace::MathMl, "math", "<a></a><circle></circle>");
        in_context!("<p></p><circle/>", Namespace::MathMl, "math", "<p></p><circle></circle>");
        in_context!("<span><p>s</span>plain", Namespace::Html, "div", "<span><p>splain</p></span>");
        in_context!("<label><p>l</label>plain", Namespace::Html, "div", "<label><p>lplain</p></label>");
        in_context!("<a><table><tr><td>t</a>plain", Namespace::Html, "div", "<a><table><tbody><tr><td>tplain</td></tr></tbody></table></a>");
        in_context!("<a><p>1</p>2</a>3", Namespace::Html, "div", "<a><p>1</p>2</a>3");
        in_context!("<a href=x><p>link</p></a>plain", Namespace::Html, "div", "<a href=\"x\"><p>link</p></a>plain");
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    #[test]
    fn serializes_nbsp_and_attribute_characters_like_chrome_159() {
        // Chrome 159 (ser_159.py): the no-break space is written as `&nbsp;` in
        // text, RCDATA and attribute values; an attribute value escapes `<`, `>`
        // and the quote as well; the text of `script` stays literal.
        for (html, outer, inner) in [
            ("<div id=d>t&nbsp;u</div>", "<div id=\"d\">t&nbsp;u</div>", "t&nbsp;u"),
            ("<div id=d a=\"<>\" b=\"x&nbsp;y\" c=\"&amp;\" d=\"&lt;\">z</div>", "<div id=\"d\" a=\"&lt;&gt;\" b=\"x&nbsp;y\" c=\"&amp;\" d=\"&lt;\">z</div>", "z"),
            ("<div id=d>a b</div>", "<div id=\"d\">a&nbsp;b</div>", "a&nbsp;b"),
            ("<svg id=d><text>a&nbsp;b</text></svg>", "<svg id=\"d\"><text>a&nbsp;b</text></svg>", "<text>a&nbsp;b</text>"),
            ("<textarea id=d>a&nbsp;b</textarea>", "<textarea id=\"d\">a&nbsp;b</textarea>", "a&nbsp;b"),
            ("<script id=d>var x=1<2&&3;</script>", "<script id=\"d\">var x=1<2&&3;</script>", "var x=1<2&&3;"),
        ] {
            let doc = parse_html(&format!("<!doctype html><body>{}", html));
            let mut found = None;
            for id in doc.descendant_ids(doc.root()) {
                if doc.get_attribute(id, "id").as_deref() == Some("d") {
                    found = Some(id);
                }
            }
            let node = found.expect("element with id");
            assert_eq!(doc.outer_html(node), outer, "{html}");
            assert_eq!(doc.inner_html(node), inner, "{html}");
        }
    }
    // CODEX10-TESTS-END
    // CODEX11-TESTS-START
    #[test]
    fn codex11_table_sections_and_after_head_follow_chrome_159() {
        // Chrome 159 (codex11_159.py): `</tbody>`, `</thead>` and `</tfoot>` use
        // the table scope, so they close the open cell and row and need a
        // section of their own; after an explicit `</head>` the tags that "in
        // head" takes go back into the head and keep the frameset-ok flag,
        // while `noscript` is dropped.
        // Left out: 6 case(s) that need foster parenting (not modeled yet): 2 documents and 4 fragments.
        let mut failures = Vec::new();
        macro_rules! check {
            ($markup:expr, $doc:expr) => {
                let doc = parse_html(&format!("<!doctype html><body>{}", $markup));
                let actual = doc.inner_html(doc.body().unwrap());
                if actual != $doc {
                    failures.push(format!(
                        "{}\n  doc: {}\n   vs: {}", $markup, actual, $doc
                    ));
                }
            };
        }
        macro_rules! document {
            ($markup:expr, $expected:expr) => {
                let doc = parse_html(&format!("<!doctype html>{}", $markup));
                let html = doc.document_element().unwrap();
                let actual = doc.outer_html(html);
                if actual != $expected {
                    failures.push(format!("{} (document)\n  got: {}\n   vs: {}", $markup, actual, $expected));
                }
            };
        }
        macro_rules! in_context {
            ($markup:expr, $ctx:expr, $expected:expr) => {
                let context = FragmentContext {
                    namespace: Namespace::Html,
                    tag_name: $ctx,
                    attrs: &[],
                };
                let fragment = parse_fragment_with_context($markup, context);
                let actual = fragment.inner_html(fragment.root());
                if actual != $expected {
                    failures.push(format!("{} [{}]\n  got: {}\n   vs: {}", $markup, $ctx, actual, $expected));
                }
            };
        }
        check!("<table><tbody id=a><tr><td>x</tbody><tr><td>y</table>", "<table><tbody id=\"a\"><tr><td>x</td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table>");
        check!("<table><thead><tr><td>x</tfoot><tr><td>y</table>", "<table><thead><tr><td>x</td></tr><tr><td>y</td></tr></thead></table>");
        check!("<table><tr><td>x</tbody><tr><td>y</table>", "<table><tbody><tr><td>x</td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table>");
        check!("<table><tbody><tr><td>x</thead><tr><td>y", "<table><tbody><tr><td>x</td></tr><tr><td>y</td></tr></tbody></table>");
        check!("<table><tbody><tr><td>x</tbody></table>", "<table><tbody><tr><td>x</td></tr></tbody></table>");
        check!("<table><tbody><tr><td>x</tr><tr><td>y</tbody>", "<table><tbody><tr><td>x</td></tr><tr><td>y</td></tr></tbody></table>");
        check!("<table><tbody><tr><td><p>x</tbody><tr><td>y</table>", "<table><tbody><tr><td><p>x</p></td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table>");
        check!("<table><tbody><td>x</tbody><tr><td>y", "<table><tbody><tr><td>x</td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table>");
        check!("<table><caption><tbody><tr><td>x</tbody><tr><td>y", "<table><caption></caption><tbody><tr><td>x</td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table>");
        check!("<table><tbody><tr><td><table><tr><td>in</tbody><tr><td>y</table>", "<table><tbody><tr><td><table><tbody><tr><td>in</td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table></td></tr></tbody></table>");
        check!("<table><tbody><tr><td><template></tbody><tr><td>y", "<table><tbody><tr><td><template><tr><td>y</td></tr></template></td></tr></tbody></table>");
        check!("<table><tbody><tr><td><button></tbody><tr><td>y", "<table><tbody><tr><td><button></button></td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table>");
        check!("<table><tbody><tr><td><svg><desc></tbody><tr><td>y", "<table><tbody><tr><td><svg><desc></desc></svg></td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table>");
        check!("<table><tbody><tr><td><object></tbody><tr><td>y", "<table><tbody><tr><td><object></object></td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table>");
        check!("<table><tbody><tr><td><form></tbody><tr><td>y", "<table><tbody><tr><td><form></form></td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table>");
        check!("<table><tbody><tr><td>x</tbody><script>1<2</script>", "<table><tbody><tr><td>x</td></tr></tbody><script>1<2</script></table>");
        check!("<table><tbody><tr><td><textarea></tbody><tr><td>y", "<table><tbody><tr><td><textarea>&lt;/tbody&gt;&lt;tr&gt;&lt;td&gt;y</textarea></td></tr></tbody></table>");
        check!("<table><tr><td>x</thead><tr><td>y", "<table><tbody><tr><td>x</td></tr><tr><td>y</td></tr></tbody></table>");
        check!("<table><thead><tr><td>x</tbody><tr><td>y", "<table><thead><tr><td>x</td></tr><tr><td>y</td></tr></thead></table>");
        document!("<head></head><script></script><frameset><textarea>a<b>c</textarea>", "<html><head><script></script></head><frameset></frameset></html>");
        document!("<head></head><style></style><frameset><textarea>a<b>c</textarea>", "<html><head><style></style></head><frameset></frameset></html>");
        document!("<head></head><title>t</title><frameset><textarea>a<b>c</textarea>", "<html><head><title>t</title></head><frameset></frameset></html>");
        document!("<head></head><base href=x><frameset><textarea>a<b>c</textarea>", "<html><head><base href=\"x\"></head><frameset></frameset></html>");
        document!("<head></head><link><frameset><textarea>a<b>c</textarea>", "<html><head><link></head><frameset></frameset></html>");
        document!("<head></head><meta><frameset><textarea>a<b>c</textarea>", "<html><head><meta></head><frameset></frameset></html>");
        document!("<head></head><noscript></noscript><frameset><textarea>a<b>c</textarea>", "<html><head></head><frameset></frameset></html>");
        document!("<head></head><template></template><frameset><textarea>a<b>c</textarea>", "<html><head><template></template></head><frameset></frameset></html>");
        document!("<head></head><noframes>a</noframes><frameset><frame src=a>", "<html><head><noframes>a</noframes></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head> <frameset><frame src=a>", "<html><head></head> <frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><!--c--><frameset><frame src=a>", "<html><head></head><!--c--><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><html><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<script></script><frameset><frame src=a>", "<html><head><script></script></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<title>t</title></head><frameset><frame src=a>", "<html><head><title>t</title></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head><title>t</title></head><frameset><frame src=a>", "<html><head><title>t</title></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head></head><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head><title>t</title></head><script></script><frameset><textarea>a<b>c</textarea>", "<html><head><title>t</title><script></script></head><frameset></frameset></html>");
        document!("<head><title>t</title></head><body><frameset><textarea>a<b>c</textarea>", "<html><head><title>t</title></head><body><textarea>a&lt;b&gt;c</textarea></body></html>");
        document!("<head></head><head><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><template></template><script></script><frameset><textarea>a<b>c</textarea>", "<html><head><template></template><script></script></head><frameset></frameset></html>");
        document!("<noscript></noscript><frameset><frame src=a>", "<html><head><noscript></noscript></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<template></template><script></script><frameset><frame src=a>", "<html><head><template></template><script></script></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<html><head></head><script>1</script><frameset><textarea>a<b>c</textarea>", "<html><head><script>1</script></head><frameset></frameset></html>");
        document!("<head></head> <p>x", "<html><head></head> <body><p>x</p></body></html>");
        document!("<head></head> x", "<html><head></head> <body>x</body></html>");
        document!("<head></head>\n\n<body>x", "<html><head></head>\n\n<body>x</body></html>");
        document!("<head></head> <!--c--> <p>x", "<html><head></head> <!--c--> <body><p>x</p></body></html>");
        document!("<title>t</title> <p>x", "<html><head><title>t</title> </head><body><p>x</p></body></html>");
        document!("<title>t</title></head> <p>x", "<html><head><title>t</title></head> <body><p>x</p></body></html>");
        document!("<head></head>  <frameset><frame src=a>", "<html><head></head>  <frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><script>1</script> <frameset><frame src=a>", "<html><head><script>1</script></head> <frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head> <script>1</script> <p>x", "<html><head><script>1</script></head>  <body><p>x</p></body></html>");
        in_context!("<table><tbody id=a><tr><td>x</tbody><tr><td>y</table>", "div", "<table><tbody id=\"a\"><tr><td>x</td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table>");
        in_context!("<table><tbody id=a><tr><td>x</tbody><tr><td>y</table>", "template", "<table><tbody id=\"a\"><tr><td>x</td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table>");
        in_context!("<table><thead><tr><td>x</tfoot><tr><td>y</table>", "div", "<table><thead><tr><td>x</td></tr><tr><td>y</td></tr></thead></table>");
        in_context!("<table><thead><tr><td>x</tfoot><tr><td>y</table>", "template", "<table><thead><tr><td>x</td></tr><tr><td>y</td></tr></thead></table>");
        in_context!("<table><tr><td>x</tbody><tr><td>y</table>", "div", "<table><tbody><tr><td>x</td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table>");
        in_context!("<table><tr><td>x</tbody><tr><td>y</table>", "template", "<table><tbody><tr><td>x</td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table>");
        in_context!("<table><tbody><tr><td>x</thead><tr><td>y", "div", "<table><tbody><tr><td>x</td></tr><tr><td>y</td></tr></tbody></table>");
        in_context!("<table><tbody><tr><td>x</thead><tr><td>y", "template", "<table><tbody><tr><td>x</td></tr><tr><td>y</td></tr></tbody></table>");
        in_context!("<table><tbody><tr><td>x</tbody></table>", "div", "<table><tbody><tr><td>x</td></tr></tbody></table>");
        in_context!("<table><tbody><tr><td>x</tbody></table>", "template", "<table><tbody><tr><td>x</td></tr></tbody></table>");
        in_context!("<table><tbody><tr><td>x</tr><tr><td>y</tbody>", "div", "<table><tbody><tr><td>x</td></tr><tr><td>y</td></tr></tbody></table>");
        in_context!("<table><tbody><tr><td>x</tr><tr><td>y</tbody>", "template", "<table><tbody><tr><td>x</td></tr><tr><td>y</td></tr></tbody></table>");
        in_context!("<table><tbody><tr><td><p>x</tbody><tr><td>y</table>", "div", "<table><tbody><tr><td><p>x</p></td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table>");
        in_context!("<table><tbody><tr><td><p>x</tbody><tr><td>y</table>", "template", "<table><tbody><tr><td><p>x</p></td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table>");
        in_context!("<table><tbody><td>x</tbody><tr><td>y", "div", "<table><tbody><tr><td>x</td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table>");
        in_context!("<table><tbody><td>x</tbody><tr><td>y", "template", "<table><tbody><tr><td>x</td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table>");
        in_context!("<table><caption><tbody><tr><td>x</tbody><tr><td>y", "div", "<table><caption></caption><tbody><tr><td>x</td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table>");
        in_context!("<table><caption><tbody><tr><td>x</tbody><tr><td>y", "template", "<table><caption></caption><tbody><tr><td>x</td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table>");
        in_context!("<table><tbody><tr><td><table><tr><td>in</tbody><tr><td>y</table>", "div", "<table><tbody><tr><td><table><tbody><tr><td>in</td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table></td></tr></tbody></table>");
        in_context!("<table><tbody><tr><td><table><tr><td>in</tbody><tr><td>y</table>", "template", "<table><tbody><tr><td><table><tbody><tr><td>in</td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table></td></tr></tbody></table>");
        in_context!("<table><tbody><tr><td><template></tbody><tr><td>y", "div", "<table><tbody><tr><td><template><tr><td>y</td></tr></template></td></tr></tbody></table>");
        in_context!("<table><tbody><tr><td><template></tbody><tr><td>y", "template", "<table><tbody><tr><td><template><tr><td>y</td></tr></template></td></tr></tbody></table>");
        in_context!("<table><tbody><tr><td><button></tbody><tr><td>y", "div", "<table><tbody><tr><td><button></button></td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table>");
        in_context!("<table><tbody><tr><td><button></tbody><tr><td>y", "template", "<table><tbody><tr><td><button></button></td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table>");
        in_context!("<table><tbody><tr><td><svg><desc></tbody><tr><td>y", "div", "<table><tbody><tr><td><svg><desc></desc></svg></td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table>");
        in_context!("<table><tbody><tr><td><svg><desc></tbody><tr><td>y", "template", "<table><tbody><tr><td><svg><desc></desc></svg></td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table>");
        in_context!("<table><tbody><tr><td><object></tbody><tr><td>y", "div", "<table><tbody><tr><td><object></object></td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table>");
        in_context!("<table><tbody><tr><td><object></tbody><tr><td>y", "template", "<table><tbody><tr><td><object></object></td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table>");
        in_context!("<table><tbody><tr><td><form></tbody><tr><td>y", "div", "<table><tbody><tr><td><form></form></td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table>");
        in_context!("<table><tbody><tr><td><form></tbody><tr><td>y", "template", "<table><tbody><tr><td><form></form></td></tr></tbody><tbody><tr><td>y</td></tr></tbody></table>");
        in_context!("<table><tbody><tr><td>x</tbody><script>1<2</script>", "div", "<table><tbody><tr><td>x</td></tr></tbody><script>1<2</script></table>");
        in_context!("<table><tbody><tr><td>x</tbody><script>1<2</script>", "template", "<table><tbody><tr><td>x</td></tr></tbody><script>1<2</script></table>");
        in_context!("<table><tbody><tr><td><textarea></tbody><tr><td>y", "div", "<table><tbody><tr><td><textarea>&lt;/tbody&gt;&lt;tr&gt;&lt;td&gt;y</textarea></td></tr></tbody></table>");
        in_context!("<table><tbody><tr><td><textarea></tbody><tr><td>y", "template", "<table><tbody><tr><td><textarea>&lt;/tbody&gt;&lt;tr&gt;&lt;td&gt;y</textarea></td></tr></tbody></table>");
        in_context!("<table><tr><td>x</thead><tr><td>y", "div", "<table><tbody><tr><td>x</td></tr><tr><td>y</td></tr></tbody></table>");
        in_context!("<table><tr><td>x</thead><tr><td>y", "template", "<table><tbody><tr><td>x</td></tr><tr><td>y</td></tr></tbody></table>");
        in_context!("<table><thead><tr><td>x</tbody><tr><td>y", "div", "<table><thead><tr><td>x</td></tr><tr><td>y</td></tr></thead></table>");
        in_context!("<table><thead><tr><td>x</tbody><tr><td>y", "template", "<table><thead><tr><td>x</td></tr><tr><td>y</td></tr></thead></table>");
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    // CODEX11-TESTS-END
    // CODEX12-TESTS-START
    #[test]
    fn codex12_after_head_self_closing_and_templates_follow_chrome_159() {
        // Chrome 159 (codex12_159.py): after an explicit `</head>` an HTML
        // start tag ignores its self-closing flag, so `script`, `style`,
        // `title`, `noframes` and `template` stay open until their end tag;
        // a template there runs the "in template" mode like any other.
        // Left out: 4 case(s) that need foster parenting (not modeled yet).
        let mut failures = Vec::new();
        macro_rules! document {
            ($markup:expr, $expected:expr) => {
                let doc = parse_html(&format!("<!doctype html>{}", $markup));
                let html = doc.document_element().unwrap();
                let actual = doc.outer_html(html);
                if actual != $expected {
                    failures.push(format!("{} (document)\n  got: {}\n   vs: {}", $markup, actual, $expected));
                }
            };
        }
        macro_rules! in_context {
            ($markup:expr, $ctx:expr, $expected:expr) => {
                let context = FragmentContext {
                    namespace: Namespace::Html,
                    tag_name: $ctx,
                    attrs: &[],
                };
                let fragment = parse_fragment_with_context($markup, context);
                let actual = fragment.inner_html(fragment.root());
                if actual != $expected {
                    failures.push(format!("{} [{}]\n  got: {}\n   vs: {}", $markup, $ctx, actual, $expected));
                }
            };
        }
        macro_rules! inner_html_of {
            ($ctx:expr, $markup:expr, $expected:expr) => {
                let mut doc = Document::new();
                let el = doc.create_element($ctx, Namespace::Html, Vec::new());
                doc.set_inner_html(el, $markup);
                let actual = doc.inner_html(el);
                if actual != $expected {
                    failures.push(format!("{} [innerHTML of {}]\n  got: {}\n   vs: {}", $markup, $ctx, actual, $expected));
                }
            };
        }
        document!("<head></head><script/>window.x=1</script><p>ok", "<html><head><script>window.x=1</script></head><body><p>ok</p></body></html>");
        document!("<head></head><style/>p{color:red}</style><p>ok", "<html><head><style>p{color:red}</style></head><body><p>ok</p></body></html>");
        document!("<head></head><title/>t</title><p>ok", "<html><head><title>t</title></head><body><p>ok</p></body></html>");
        document!("<head></head><noframes/>a</noframes><p>ok", "<html><head><noframes>a</noframes></head><body><p>ok</p></body></html>");
        document!("<head></head><template/><p>x</template><p>ok", "<html><head><template><p>x</p></template></head><body><p>ok</p></body></html>");
        document!("<head></head><script/>window.x=1</script><frameset><frame src=a>", "<html><head><script>window.x=1</script></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><style/>1</style> <frameset><frame src=a>", "<html><head><style>1</style></head> <frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><title/>t</title><template><p>q</template><p>ok", "<html><head><title>t</title><template><p>q</p></template></head><body><p>ok</p></body></html>");
        document!("<head></head><script src=a/><p>ok", "<html><head><script src=\"a/\"><p>ok</script></head><body></body></html>");
        document!("<head></head><base/><p>ok", "<html><head><base></head><body><p>ok</p></body></html>");
        document!("<head></head><link/><p>ok", "<html><head><link></head><body><p>ok</p></body></html>");
        document!("<head></head><meta/><p>ok", "<html><head><meta></head><body><p>ok</p></body></html>");
        document!("<head></head><bgsound/><p>ok", "<html><head><bgsound></head><body><p>ok</p></body></html>");
        document!("<head></head><script>window.x=1</script><p>ok", "<html><head><script>window.x=1</script></head><body><p>ok</p></body></html>");
        document!("<head></head><script/>window.x=1<p>ok", "<html><head><script>window.x=1<p>ok</script></head><body></body></html>");
        document!("<head></head><style/>a{}<p>ok", "<html><head><style>a{}<p>ok</style></head><body></body></html>");
        document!("<head></head><title/>t<p>ok", "<html><head><title>t&lt;p&gt;ok</title></head><body></body></html>");
        document!("<head></head><template/><p>ok", "<html><head><template><p>ok</p></template></head><body></body></html>");
        document!("<script/>window.x=1</script><p>ok", "<html><head><script>window.x=1</script></head><body><p>ok</p></body></html>");
        document!("<head><script/>window.x=1</script></head><p>ok", "<html><head><script>window.x=1</script></head><body><p>ok</p></body></html>");
        document!("<head><style/>p{color:red}</style></head><p>ok", "<html><head><style>p{color:red}</style></head><body><p>ok</p></body></html>");
        document!("<head><title/>t</title></head><p>ok", "<html><head><title>t</title></head><body><p>ok</p></body></html>");
        document!("<body><script/>window.x=1</script><p>ok", "<html><head></head><body><script>window.x=1</script><p>ok</p></body></html>");
        document!("<body><style/>p{color:red}</style><p>ok", "<html><head></head><body><style>p{color:red}</style><p>ok</p></body></html>");
        document!("<body><title/>t</title><p>ok", "<html><head></head><body><title>t</title><p>ok</p></body></html>");
        document!("<body><template/><p>x</template><p>ok", "<html><head></head><body><template><p>x</p></template><p>ok</p></body></html>");
        document!("<body><noframes/>a</noframes><p>ok", "<html><head></head><body><noframes>a</noframes><p>ok</p></body></html>");
        document!("<body><textarea/>a</textarea><p>ok", "<html><head></head><body><textarea>a</textarea><p>ok</p></body></html>");
        document!("<body><div/>x<p>ok", "<html><head></head><body><div>x<p>ok</p></div></body></html>");
        document!("<head></head><template></p>x</template><p>y", "<html><head><template>x</template></head><body><p>y</p></body></html>");
        document!("<body><template></p>x</template><p>y", "<html><head></head><body><template>x</template><p>y</p></body></html>");
        document!("<head></head><template><p>q</p></template><p>y", "<html><head><template><p>q</p></template></head><body><p>y</p></body></html>");
        document!("<body><template><p>q</p></template><p>y", "<html><head></head><body><template><p>q</p></template><p>y</p></body></html>");
        document!("<head></head><template><tr><td>x</template><p>y", "<html><head><template><tr><td>x</td></tr></template></head><body><p>y</p></body></html>");
        document!("<body><template><tr><td>x</template><p>y", "<html><head></head><body><template><tr><td>x</td></tr></template><p>y</p></body></html>");
        document!("<head></head><template><p>q<tr><td>x</template>y", "<html><head><template><p>qx</p></template></head><body>y</body></html>");
        document!("<body><template><p>q<tr><td>x</template>y", "<html><head></head><body><template><p>qx</p></template>y</body></html>");
        document!("<head></head><template><td>x</template>y", "<html><head><template><td>x</td></template></head><body>y</body></html>");
        document!("<body><template><td>x</template>y", "<html><head></head><body><template><td>x</td></template>y</body></html>");
        document!("<head></head><template></td></tr>x</template>y", "<html><head><template>x</template></head><body>y</body></html>");
        document!("<body><template></td></tr>x</template>y", "<html><head></head><body><template>x</template>y</body></html>");
        document!("<head></head><template><div></p>x</template>y", "<html><head><template><div><p></p>x</div></template></head><body>y</body></html>");
        document!("<body><template><div></p>x</template>y", "<html><head></head><body><template><div><p></p>x</div></template>y</body></html>");
        document!("<head></head><template><table><tr><td>x</template>y", "<html><head><template><table><tbody><tr><td>x</td></tr></tbody></table></template></head><body>y</body></html>");
        document!("<body><template><table><tr><td>x</template>y", "<html><head></head><body><template><table><tbody><tr><td>x</td></tr></tbody></table></template>y</body></html>");
        document!("<head></head><template></template><p>y", "<html><head><template></template></head><body><p>y</p></body></html>");
        document!("<body><template></template><p>y", "<html><head></head><body><template></template><p>y</p></body></html>");
        document!("<head></head><template><template><p>q</template></template><p>y", "<html><head><template><template><p>q</p></template></template></head><body><p>y</p></body></html>");
        document!("<body><template><template><p>q</template></template><p>y", "<html><head></head><body><template><template><p>q</p></template></template><p>y</p></body></html>");
        document!("<head></head><template><li>a</template><p>y", "<html><head><template><li>a</li></template></head><body><p>y</p></body></html>");
        document!("<body><template><li>a</template><p>y", "<html><head></head><body><template><li>a</li></template><p>y</p></body></html>");
        document!("<head></head><template></option>x</template><p>y", "<html><head><template>x</template></head><body><p>y</p></body></html>");
        document!("<body><template></option>x</template><p>y", "<html><head></head><body><template>x</template><p>y</p></body></html>");
        document!("<head></head><template><option>x</template><p>y", "<html><head><template><option>x</option></template></head><body><p>y</p></body></html>");
        document!("<body><template><option>x</template><p>y", "<html><head></head><body><template><option>x</option></template><p>y</p></body></html>");
        document!("<head></head><template><tbody><tr><td>x</template>y", "<html><head><template><tbody><tr><td>x</td></tr></tbody></template></head><body>y</body></html>");
        document!("<body><template><tbody><tr><td>x</template>y", "<html><head></head><body><template><tbody><tr><td>x</td></tr></tbody></template>y</body></html>");
        document!("<head></head><template><caption>x</template>y", "<html><head><template><caption>x</caption></template></head><body>y</body></html>");
        document!("<body><template><caption>x</template>y", "<html><head></head><body><template><caption>x</caption></template>y</body></html>");
        document!("<head></head><template><colgroup>x</template>y", "<html><head><template><colgroup></colgroup>x</template></head><body>y</body></html>");
        document!("<body><template><colgroup>x</template>y", "<html><head></head><body><template><colgroup></colgroup>x</template>y</body></html>");
        in_context!("<template></p>x</template><p>y", "div", "<template>x</template><p>y</p>");
        inner_html_of!("template", "<template></p>x</template><p>y", "<template>x</template><p>y</p>");
        in_context!("<template><p>q</p></template><p>y", "div", "<template><p>q</p></template><p>y</p>");
        inner_html_of!("template", "<template><p>q</p></template><p>y", "<template><p>q</p></template><p>y</p>");
        in_context!("<template><tr><td>x</template><p>y", "div", "<template><tr><td>x</td></tr></template><p>y</p>");
        inner_html_of!("template", "<template><tr><td>x</template><p>y", "<template><tr><td>x</td></tr></template><p>y</p>");
        in_context!("<template><p>q<tr><td>x</template>y", "div", "<template><p>qx</p></template>y");
        inner_html_of!("template", "<template><p>q<tr><td>x</template>y", "<template><p>qx</p></template>y");
        in_context!("<template><td>x</template>y", "div", "<template><td>x</td></template>y");
        inner_html_of!("template", "<template><td>x</template>y", "<template><td>x</td></template>y");
        in_context!("<template></td></tr>x</template>y", "div", "<template>x</template>y");
        inner_html_of!("template", "<template></td></tr>x</template>y", "<template>x</template>y");
        in_context!("<template><div></p>x</template>y", "div", "<template><div><p></p>x</div></template>y");
        inner_html_of!("template", "<template><div></p>x</template>y", "<template><div><p></p>x</div></template>y");
        in_context!("<template><table><tr><td>x</template>y", "div", "<template><table><tbody><tr><td>x</td></tr></tbody></table></template>y");
        inner_html_of!("template", "<template><table><tr><td>x</template>y", "<template><table><tbody><tr><td>x</td></tr></tbody></table></template>y");
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    #[test]
    fn codex12_select_and_search_end_tags_follow_chrome_159() {
        // Chrome 159 (codex12_159.py): `</select>` and `</search>` look for
        // their element through other special ones; `select` itself is a
        // scope element, and its content follows the "in body" rules.
        // Left out: 4 case(s) that need foster parenting (not modeled yet).
        // Left out: 4 case(s) that need reconstruction of formatting elements (not modeled yet).
        let mut failures = Vec::new();
        macro_rules! check {
            ($markup:expr, $doc:expr) => {
                let doc = parse_html(&format!("<!doctype html><body>{}", $markup));
                let actual = doc.inner_html(doc.body().unwrap());
                if actual != $doc {
                    failures.push(format!(
                        "{}\n  doc: {}\n   vs: {}", $markup, actual, $doc
                    ));
                }
            };
        }
        macro_rules! in_context {
            ($markup:expr, $ctx:expr, $expected:expr) => {
                let context = FragmentContext {
                    namespace: Namespace::Html,
                    tag_name: $ctx,
                    attrs: &[],
                };
                let fragment = parse_fragment_with_context($markup, context);
                let actual = fragment.inner_html(fragment.root());
                if actual != $expected {
                    failures.push(format!("{} [{}]\n  got: {}\n   vs: {}", $markup, $ctx, actual, $expected));
                }
            };
        }
        macro_rules! inner_html_of {
            ($ctx:expr, $markup:expr, $expected:expr) => {
                let mut doc = Document::new();
                let el = doc.create_element($ctx, Namespace::Html, Vec::new());
                doc.set_inner_html(el, $markup);
                let actual = doc.inner_html(el);
                if actual != $expected {
                    failures.push(format!("{} [innerHTML of {}]\n  got: {}\n   vs: {}", $markup, $ctx, actual, $expected));
                }
            };
        }
        check!("<select><div><option>A</select><p>after", "<select><div><option>A</option></div></select><p>after</p>");
        check!("<select><option>A<div></select><p>after", "<select><option>A<div></div></option></select><p>after</p>");
        check!("<select><div>x</select><p>after", "<select><div>x</div></select><p>after</p>");
        check!("<select><optgroup><option>A</select><p>after", "<select><optgroup><option>A</option></optgroup></select><p>after</p>");
        check!("<select><option>A</optgroup></select><p>after", "<select><option>A</option></select><p>after</p>");
        check!("<select><option>A</select><p>after", "<select><option>A</option></select><p>after</p>");
        check!("<select><select><option>A</select><p>after", "<select></select><option>A<p>after</p></option>");
        check!("<select><template><div></template></select><p>after", "<select><template><div></div></template></select><p>after</p>");
        check!("<select><button>x</select><p>after", "<select><button>x</button></select><p>after</p>");
        check!("<select><hr></select><p>after", "<select><hr></select><p>after</p>");
        check!("<select><input></select><p>after", "<select></select><input><p>after</p>");
        check!("<select><textarea></select><p>after", "<select><textarea>&lt;/select&gt;&lt;p&gt;after</textarea></select>");
        check!("<select><script>1</script><option>A</select><p>after", "<select><script>1</script><option>A</option></select><p>after</p>");
        check!("<select><svg><desc>x</select><p>after", "<select><svg><desc>x<p>after</p></desc></svg></select>");
        check!("<select><math><mi>x</select><p>after", "<select><math><mi>x<p>after</p></mi></math></select>");
        check!("<select><option>A</select></select><p>after", "<select><option>A</option></select><p>after</p>");
        check!("<div><select><option>A</div></select><p>after", "<div><select><option>A</option></select><p>after</p></div>");
        check!("<select><div><option>A</div></select><p>after", "<select><div><option>A</option></div></select><p>after</p>");
        check!("<select><option>A</div></select><p>after", "<select><option>A</option></select><p>after</p>");
        check!("<search><div>x</search><p>after", "<search><div>x</div></search><p>after</p>");
        check!("<search><span>x</search><p>after", "<search><span>x</span></search><p>after</p>");
        check!("<search><div><p>x</search><p>after", "<search><div><p>x</p></div></search><p>after</p>");
        check!("<search><div><button>x</search><p>after", "<search><div><button>x</button></div></search><p>after</p>");
        check!("<search><div><object>x</search><p>after", "<search><div><object>x<p>after</p></object></div></search>");
        check!("<search><div><table><tr><td>x</table></search><p>after", "<search><div><table><tbody><tr><td>x</td></tr></tbody></table></div></search><p>after</p>");
        check!("<search><div><template></template></search><p>after", "<search><div><template></template></div></search><p>after</p>");
        check!("<search><div><svg><desc>x</search><p>after", "<search><div><svg><desc>x<p>after</p></desc></svg></div></search>");
        check!("<search><div><math><mi>x</search><p>after", "<search><div><math><mi>x<p>after</p></mi></math></div></search>");
        check!("<search><div><select><option>x</search><p>after", "<search><div><select><option>x<p>after</p></option></select></div></search>");
        check!("<search><div><applet>x</search><p>after", "<search><div><applet>x<p>after</p></applet></div></search>");
        check!("<search><div><caption>x</search><p>after", "<search><div>x</div></search><p>after</p>");
        check!("<search><div><marquee>x</search><p>after", "<search><div><marquee>x<p>after</p></marquee></div></search>");
        check!("<search><option>x</search><p>after", "<search><option>x</option></search><p>after</p>");
        check!("<search><optgroup>x</search><p>after", "<search><optgroup>x</optgroup></search><p>after</p>");
        check!("<search><li>x</search><p>after", "<search><li>x</li></search><p>after</p>");
        check!("<search><div><li>x</search><p>after", "<search><div><li>x</li></div></search><p>after</p>");
        check!("<search><div><h1>x</search><p>after", "<search><div><h1>x</h1></div></search><p>after</p>");
        check!("</search><p>after", "<p>after</p>");
        check!("<search><search><div>x</search><p>after", "<search><search><div>x</div></search><p>after</p></search>");
        check!("<div><search><div>x</search></div><p>after", "<div><search><div>x</div></search></div><p>after</p>");
        check!("<search><div>x</search></search><p>after", "<search><div>x</div></search><p>after</p>");
        check!("<select><div><option>A</select></select><p>after", "<select><div><option>A</option></div></select><p>after</p>");
        in_context!("<select><div><option>A</select><p>after", "div", "<select><div><option>A</option></div></select><p>after</p>");
        inner_html_of!("template", "<select><div><option>A</select><p>after", "<select><div><option>A</option></div></select><p>after</p>");
        in_context!("<select><div><option>A</select><p>after", "select", "<div><option>A<p>after</p></option></div>");
        in_context!("<select><option>A<div></select><p>after", "div", "<select><option>A<div></div></option></select><p>after</p>");
        inner_html_of!("template", "<select><option>A<div></select><p>after", "<select><option>A<div></div></option></select><p>after</p>");
        in_context!("<select><option>A<div></select><p>after", "select", "<option>A<div><p>after</p></div></option>");
        in_context!("<select><div>x</select><p>after", "div", "<select><div>x</div></select><p>after</p>");
        inner_html_of!("template", "<select><div>x</select><p>after", "<select><div>x</div></select><p>after</p>");
        in_context!("<select><div>x</select><p>after", "select", "<div>x<p>after</p></div>");
        in_context!("<select><optgroup><option>A</select><p>after", "div", "<select><optgroup><option>A</option></optgroup></select><p>after</p>");
        inner_html_of!("template", "<select><optgroup><option>A</select><p>after", "<select><optgroup><option>A</option></optgroup></select><p>after</p>");
        in_context!("<select><optgroup><option>A</select><p>after", "select", "<optgroup><option>A<p>after</p></option></optgroup>");
        in_context!("<select><option>A</optgroup></select><p>after", "div", "<select><option>A</option></select><p>after</p>");
        inner_html_of!("template", "<select><option>A</optgroup></select><p>after", "<select><option>A</option></select><p>after</p>");
        in_context!("<select><option>A</optgroup></select><p>after", "select", "<option>A<p>after</p></option>");
        in_context!("<select><option>A</select><p>after", "div", "<select><option>A</option></select><p>after</p>");
        inner_html_of!("template", "<select><option>A</select><p>after", "<select><option>A</option></select><p>after</p>");
        in_context!("<select><option>A</select><p>after", "select", "<option>A<p>after</p></option>");
        in_context!("<select><select><option>A</select><p>after", "div", "<select></select><option>A<p>after</p></option>");
        inner_html_of!("template", "<select><select><option>A</select><p>after", "<select></select><option>A<p>after</p></option>");
        in_context!("<select><select><option>A</select><p>after", "select", "<option>A<p>after</p></option>");
        in_context!("<select><template><div></template></select><p>after", "div", "<select><template><div></div></template></select><p>after</p>");
        inner_html_of!("template", "<select><template><div></template></select><p>after", "<select><template><div></div></template></select><p>after</p>");
        in_context!("<select><template><div></template></select><p>after", "select", "<template><div></div></template><p>after</p>");
        in_context!("<select><button>x</select><p>after", "div", "<select><button>x</button></select><p>after</p>");
        inner_html_of!("template", "<select><button>x</select><p>after", "<select><button>x</button></select><p>after</p>");
        in_context!("<select><button>x</select><p>after", "select", "<button>x<p>after</p></button>");
        in_context!("<select><hr></select><p>after", "div", "<select><hr></select><p>after</p>");
        inner_html_of!("template", "<select><hr></select><p>after", "<select><hr></select><p>after</p>");
        in_context!("<select><hr></select><p>after", "select", "<hr><p>after</p>");
        in_context!("<select><input></select><p>after", "div", "<select></select><input><p>after</p>");
        inner_html_of!("template", "<select><input></select><p>after", "<select></select><input><p>after</p>");
        in_context!("<select><input></select><p>after", "select", "<input><p>after</p>");
        in_context!("<select><textarea></select><p>after", "div", "<select><textarea>&lt;/select&gt;&lt;p&gt;after</textarea></select>");
        inner_html_of!("template", "<select><textarea></select><p>after", "<select><textarea>&lt;/select&gt;&lt;p&gt;after</textarea></select>");
        in_context!("<select><textarea></select><p>after", "select", "<textarea>&lt;/select&gt;&lt;p&gt;after</textarea>");
        in_context!("<select><script>1</script><option>A</select><p>after", "div", "<select><script>1</script><option>A</option></select><p>after</p>");
        inner_html_of!("template", "<select><script>1</script><option>A</select><p>after", "<select><script>1</script><option>A</option></select><p>after</p>");
        in_context!("<select><script>1</script><option>A</select><p>after", "select", "<script>1</script><option>A<p>after</p></option>");
        in_context!("<select><svg><desc>x</select><p>after", "div", "<select><svg><desc>x<p>after</p></desc></svg></select>");
        inner_html_of!("template", "<select><svg><desc>x</select><p>after", "<select><svg><desc>x<p>after</p></desc></svg></select>");
        in_context!("<select><svg><desc>x</select><p>after", "select", "<svg><desc>x<p>after</p></desc></svg>");
        in_context!("<select><math><mi>x</select><p>after", "div", "<select><math><mi>x<p>after</p></mi></math></select>");
        inner_html_of!("template", "<select><math><mi>x</select><p>after", "<select><math><mi>x<p>after</p></mi></math></select>");
        in_context!("<select><math><mi>x</select><p>after", "select", "<math><mi>x<p>after</p></mi></math>");
        in_context!("<select><option>A</select></select><p>after", "div", "<select><option>A</option></select><p>after</p>");
        inner_html_of!("template", "<select><option>A</select></select><p>after", "<select><option>A</option></select><p>after</p>");
        in_context!("<select><option>A</select></select><p>after", "select", "<option>A<p>after</p></option>");
        in_context!("<div><select><option>A</div></select><p>after", "div", "<div><select><option>A</option></select><p>after</p></div>");
        inner_html_of!("template", "<div><select><option>A</div></select><p>after", "<div><select><option>A</option></select><p>after</p></div>");
        in_context!("<div><select><option>A</div></select><p>after", "select", "<div><option>A</option></div><p>after</p>");
        in_context!("<select><div><option>A</div></select><p>after", "div", "<select><div><option>A</option></div></select><p>after</p>");
        inner_html_of!("template", "<select><div><option>A</div></select><p>after", "<select><div><option>A</option></div></select><p>after</p>");
        in_context!("<select><div><option>A</div></select><p>after", "select", "<div><option>A</option></div><p>after</p>");
        in_context!("<select><option>A</div></select><p>after", "div", "<select><option>A</option></select><p>after</p>");
        inner_html_of!("template", "<select><option>A</div></select><p>after", "<select><option>A</option></select><p>after</p>");
        in_context!("<select><option>A</div></select><p>after", "select", "<option>A<p>after</p></option>");
        in_context!("<search><div>x</search><p>after", "div", "<search><div>x</div></search><p>after</p>");
        inner_html_of!("template", "<search><div>x</search><p>after", "<search><div>x</div></search><p>after</p>");
        in_context!("<search><div>x</search><p>after", "select", "<search><div>x</div></search><p>after</p>");
        in_context!("<search><span>x</search><p>after", "div", "<search><span>x</span></search><p>after</p>");
        inner_html_of!("template", "<search><span>x</search><p>after", "<search><span>x</span></search><p>after</p>");
        in_context!("<search><span>x</search><p>after", "select", "<search><span>x</span></search><p>after</p>");
        in_context!("<search><div><p>x</search><p>after", "div", "<search><div><p>x</p></div></search><p>after</p>");
        inner_html_of!("template", "<search><div><p>x</search><p>after", "<search><div><p>x</p></div></search><p>after</p>");
        in_context!("<search><div><p>x</search><p>after", "select", "<search><div><p>x</p></div></search><p>after</p>");
        in_context!("<search><div><button>x</search><p>after", "div", "<search><div><button>x</button></div></search><p>after</p>");
        inner_html_of!("template", "<search><div><button>x</search><p>after", "<search><div><button>x</button></div></search><p>after</p>");
        in_context!("<search><div><button>x</search><p>after", "select", "<search><div><button>x</button></div></search><p>after</p>");
        in_context!("<search><div><object>x</search><p>after", "div", "<search><div><object>x<p>after</p></object></div></search>");
        inner_html_of!("template", "<search><div><object>x</search><p>after", "<search><div><object>x<p>after</p></object></div></search>");
        in_context!("<search><div><object>x</search><p>after", "select", "<search><div><object>x<p>after</p></object></div></search>");
        in_context!("<search><div><table><tr><td>x</table></search><p>after", "div", "<search><div><table><tbody><tr><td>x</td></tr></tbody></table></div></search><p>after</p>");
        inner_html_of!("template", "<search><div><table><tr><td>x</table></search><p>after", "<search><div><table><tbody><tr><td>x</td></tr></tbody></table></div></search><p>after</p>");
        in_context!("<search><div><table><tr><td>x</table></search><p>after", "select", "<search><div><table><tbody><tr><td>x</td></tr></tbody></table></div></search><p>after</p>");
        in_context!("<search><div><template></template></search><p>after", "div", "<search><div><template></template></div></search><p>after</p>");
        inner_html_of!("template", "<search><div><template></template></search><p>after", "<search><div><template></template></div></search><p>after</p>");
        in_context!("<search><div><template></template></search><p>after", "select", "<search><div><template></template></div></search><p>after</p>");
        in_context!("<search><div><svg><desc>x</search><p>after", "div", "<search><div><svg><desc>x<p>after</p></desc></svg></div></search>");
        inner_html_of!("template", "<search><div><svg><desc>x</search><p>after", "<search><div><svg><desc>x<p>after</p></desc></svg></div></search>");
        in_context!("<search><div><svg><desc>x</search><p>after", "select", "<search><div><svg><desc>x<p>after</p></desc></svg></div></search>");
        in_context!("<search><div><math><mi>x</search><p>after", "div", "<search><div><math><mi>x<p>after</p></mi></math></div></search>");
        inner_html_of!("template", "<search><div><math><mi>x</search><p>after", "<search><div><math><mi>x<p>after</p></mi></math></div></search>");
        in_context!("<search><div><math><mi>x</search><p>after", "select", "<search><div><math><mi>x<p>after</p></mi></math></div></search>");
        in_context!("<search><div><select><option>x</search><p>after", "div", "<search><div><select><option>x<p>after</p></option></select></div></search>");
        inner_html_of!("template", "<search><div><select><option>x</search><p>after", "<search><div><select><option>x<p>after</p></option></select></div></search>");
        in_context!("<search><div><select><option>x</search><p>after", "select", "<search><div><option>x</option></div></search><p>after</p>");
        in_context!("<search><div><applet>x</search><p>after", "div", "<search><div><applet>x<p>after</p></applet></div></search>");
        inner_html_of!("template", "<search><div><applet>x</search><p>after", "<search><div><applet>x<p>after</p></applet></div></search>");
        in_context!("<search><div><applet>x</search><p>after", "select", "<search><div><applet>x<p>after</p></applet></div></search>");
        in_context!("<search><div><caption>x</search><p>after", "div", "<search><div>x</div></search><p>after</p>");
        inner_html_of!("template", "<search><div><caption>x</search><p>after", "<search><div>x</div></search><p>after</p>");
        in_context!("<search><div><caption>x</search><p>after", "select", "<search><div>x</div></search><p>after</p>");
        in_context!("<search><div><marquee>x</search><p>after", "div", "<search><div><marquee>x<p>after</p></marquee></div></search>");
        inner_html_of!("template", "<search><div><marquee>x</search><p>after", "<search><div><marquee>x<p>after</p></marquee></div></search>");
        in_context!("<search><div><marquee>x</search><p>after", "select", "<search><div><marquee>x<p>after</p></marquee></div></search>");
        in_context!("<search><option>x</search><p>after", "div", "<search><option>x</option></search><p>after</p>");
        inner_html_of!("template", "<search><option>x</search><p>after", "<search><option>x</option></search><p>after</p>");
        in_context!("<search><option>x</search><p>after", "select", "<search><option>x</option></search><p>after</p>");
        in_context!("<search><optgroup>x</search><p>after", "div", "<search><optgroup>x</optgroup></search><p>after</p>");
        inner_html_of!("template", "<search><optgroup>x</search><p>after", "<search><optgroup>x</optgroup></search><p>after</p>");
        in_context!("<search><optgroup>x</search><p>after", "select", "<search><optgroup>x</optgroup></search><p>after</p>");
        in_context!("<search><li>x</search><p>after", "div", "<search><li>x</li></search><p>after</p>");
        inner_html_of!("template", "<search><li>x</search><p>after", "<search><li>x</li></search><p>after</p>");
        in_context!("<search><li>x</search><p>after", "select", "<search><li>x</li></search><p>after</p>");
        in_context!("<search><div><li>x</search><p>after", "div", "<search><div><li>x</li></div></search><p>after</p>");
        inner_html_of!("template", "<search><div><li>x</search><p>after", "<search><div><li>x</li></div></search><p>after</p>");
        in_context!("<search><div><li>x</search><p>after", "select", "<search><div><li>x</li></div></search><p>after</p>");
        in_context!("<search><div><h1>x</search><p>after", "div", "<search><div><h1>x</h1></div></search><p>after</p>");
        inner_html_of!("template", "<search><div><h1>x</search><p>after", "<search><div><h1>x</h1></div></search><p>after</p>");
        in_context!("<search><div><h1>x</search><p>after", "select", "<search><div><h1>x</h1></div></search><p>after</p>");
        in_context!("</search><p>after", "div", "<p>after</p>");
        inner_html_of!("template", "</search><p>after", "<p>after</p>");
        in_context!("</search><p>after", "select", "<p>after</p>");
        in_context!("<search><search><div>x</search><p>after", "div", "<search><search><div>x</div></search><p>after</p></search>");
        inner_html_of!("template", "<search><search><div>x</search><p>after", "<search><search><div>x</div></search><p>after</p></search>");
        in_context!("<search><search><div>x</search><p>after", "select", "<search><search><div>x</div></search><p>after</p></search>");
        in_context!("<div><search><div>x</search></div><p>after", "div", "<div><search><div>x</div></search></div><p>after</p>");
        inner_html_of!("template", "<div><search><div>x</search></div><p>after", "<div><search><div>x</div></search></div><p>after</p>");
        in_context!("<div><search><div>x</search></div><p>after", "select", "<div><search><div>x</div></search></div><p>after</p>");
        in_context!("<search><div>x</search></search><p>after", "div", "<search><div>x</div></search><p>after</p>");
        inner_html_of!("template", "<search><div>x</search></search><p>after", "<search><div>x</div></search><p>after</p>");
        in_context!("<search><div>x</search></search><p>after", "select", "<search><div>x</div></search><p>after</p>");
        in_context!("<select><div><option>A</select></select><p>after", "div", "<select><div><option>A</option></div></select><p>after</p>");
        inner_html_of!("template", "<select><div><option>A</select></select><p>after", "<select><div><option>A</option></div></select><p>after</p>");
        in_context!("<select><div><option>A</select></select><p>after", "select", "<div><option>A<p>after</p></option></div>");
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    #[test]
    fn codex12_select_content_follow_chrome_159() {
        // Chrome 159 (codex12b_159.py, codex12c_159.py): the content of a
        // `select` is parsed with the "in body" rules. A `select` or `input`
        // start tag closes the open select, `hr`, `optgroup` and `option`
        // close the implied end tags above it, and a fragment whose context
        // is a `select` drops a `select` start tag.
        // Left out: 5 case(s) that need foster parenting (not modeled yet).
        // Left out: 8 case(s) that need reconstruction of formatting elements (not modeled yet).
        let mut failures = Vec::new();
        macro_rules! check {
            ($markup:expr, $doc:expr) => {
                let doc = parse_html(&format!("<!doctype html><body>{}", $markup));
                let actual = doc.inner_html(doc.body().unwrap());
                if actual != $doc {
                    failures.push(format!(
                        "{}\n  doc: {}\n   vs: {}", $markup, actual, $doc
                    ));
                }
            };
        }
        macro_rules! in_context {
            ($markup:expr, $ctx:expr, $expected:expr) => {
                let context = FragmentContext {
                    namespace: Namespace::Html,
                    tag_name: $ctx,
                    attrs: &[],
                };
                let fragment = parse_fragment_with_context($markup, context);
                let actual = fragment.inner_html(fragment.root());
                if actual != $expected {
                    failures.push(format!("{} [{}]\n  got: {}\n   vs: {}", $markup, $ctx, actual, $expected));
                }
            };
        }
        macro_rules! inner_html_of {
            ($ctx:expr, $markup:expr, $expected:expr) => {
                let mut doc = Document::new();
                let el = doc.create_element($ctx, Namespace::Html, Vec::new());
                doc.set_inner_html(el, $markup);
                let actual = doc.inner_html(el);
                if actual != $expected {
                    failures.push(format!("{} [innerHTML of {}]\n  got: {}\n   vs: {}", $markup, $ctx, actual, $expected));
                }
            };
        }
        check!("<div><select><p>A</div><p>after", "<div><select><p>A</p><p>after</p></select></div>");
        check!("<div><select>A</div><p>after", "<div><select>A<p>after</p></select></div>");
        check!("<div><select><div>B</div><p>after", "<div><select><div>B</div><p>after</p></select></div>");
        check!("<div><select><div>B<p>C</div><p>after", "<div><select><div>B<p>C</p></div><p>after</p></select></div>");
        check!("<div><select><button>B</div><p>after", "<div><select><button>B<p>after</p></button></select></div>");
        check!("<div><select><object>B</div><p>after", "<div><select><object>B<p>after</p></object></select></div>");
        check!("<div><select><li>B</div><p>after", "<div><select><li>B<p>after</p></li></select></div>");
        check!("<div><select><h1>B</div><p>after", "<div><select><h1>B<p>after</p></h1></select></div>");
        check!("<div><select><option>A</div></div><p>after", "<div><select><option>A<p>after</p></option></select></div>");
        check!("<p><select><option>A</p>x", "<p><select><option>A<p></p>x</option></select></p>");
        check!("<search><select><option>A</search><p>x", "<search><select><option>A<p>x</p></option></select></search>");
        check!("<search><div><select><option>A</div></search><p>after", "<search><div><select><option>A<p>after</p></option></select></div></search>");
        check!("<select><option>A</search></select><p>after", "<select><option>A</option></select><p>after</p>");
        check!("<select><div><option>A</li></select><p>after", "<select><div><option>A</option></div></select><p>after</p>");
        check!("<li><select><option>A</li><p>after", "<li><select><option>A<p>after</p></option></select></li>");
        check!("<select><option><div>A</option></select><p>x", "<select><option><div>A</div></option></select><p>x</p>");
        check!("<select><option><div>A</div></select><p>x", "<select><option><div>A</div></option></select><p>x</p>");
        check!("<select><div><option>A</option></div></select><p>x", "<select><div><option>A</option></div></select><p>x</p>");
        check!("<select><option>A<p>b</select><p>x", "<select><option>A<p>b</p></option></select><p>x</p>");
        check!("<select><p>a<p>b</select>", "<select><p>a</p><p>b</p></select>");
        check!("<select><p>a<div>b</select>", "<select><p>a</p><div>b</div></select>");
        check!("<select><div><input>x</select><p>y", "<select><div></div></select><input>x<p>y</p>");
        check!("<select><option>A<input></select><p>x", "<select><option>A</option></select><input><p>x</p>");
        check!("<select><keygen></select><p>x", "<select><keygen></select><p>x</p>");
        check!("<select><input><option>A</select><p>x", "<select></select><input><option>A<p>x</p></option>");
        check!("<select><textarea>a</textarea></select><p>x", "<select><textarea>a</textarea></select><p>x</p>");
        check!("<select><script>a</script><p>x", "<select><script>a</script><p>x</p></select>");
        check!("<select><svg><desc><option>x</select><p>y", "<select><svg><desc><option>x<p>y</p></option></desc></svg></select>");
        check!("<select><option><svg><desc>x</select><p>after", "<select><option><svg><desc>x<p>after</p></desc></svg></option></select>");
        check!("<select><template><option>A</template></select><p>x", "<select><template><option>A</option></template></select><p>x</p>");
        check!("<select><optgroup><option>A</optgroup></select><p>x", "<select><optgroup><option>A</option></optgroup></select><p>x</p>");
        check!("<select><optgroup><div><option>A</select><p>x", "<select><optgroup><div><option>A</option></div></optgroup></select><p>x</p>");
        check!("<select><div>x</select></select><p>x", "<select><div>x</div></select><p>x</p>");
        check!("<select><select><p>x", "<select></select><p>x</p>");
        check!("<select><div><select><p>x", "<select><div></div></select><p>x</p>");
        check!("<select><template><select><p>x", "<select><template><select><p>x</p></select></template></select>");
        check!("<select><input><div>x</select><p>y", "<select></select><input><div>x<p>y</p></div>");
        check!("<div><select><div><option>A</div></div><p>x", "<div><select><div><option>A</option></div><p>x</p></select></div>");
        check!("<select><div><span>x</span>y</select><p>z", "<select><div><span>x</span>y</div></select><p>z</p>");
        check!("<select><div><span>x</div></select><p>z", "<select><div><span>x</span></div></select><p>z</p>");
        check!("<select><option><span>x</option></select><p>z", "<select><option><span>x</span></option></select><p>z</p>");
        check!("<div><select><span>x</div><p>after", "<div><select><span>x<p>after</p></span></select></div>");
        check!("<search><select><span>x</search><p>after", "<search><select><span>x<p>after</p></span></select></search>");
        check!("<search><select><option><span>x</search><p>after", "<search><select><option><span>x<p>after</p></span></option></select></search>");
        check!("<select><div><span>x</select><p>z", "<select><div><span>x</span></div></select><p>z</p>");
        check!("<select><span><div>x</select><p>z", "<select><span><div>x</div></span></select><p>z</p>");
        check!("<select><span><option>x</select><p>z", "<select><span><option>x</option></span></select><p>z</p>");
        check!("<select><div><section>x</section></select><p>z", "<select><div><section>x</section></div></select><p>z</p>");
        check!("<select><div><section>x</div></select><p>z", "<select><div><section>x</section></div></select><p>z</p>");
        check!("<select><option>A</option></select></select><p>x", "<select><option>A</option></select><p>x</p>");
        check!("<select><option>A</p></select><p>x", "<select><option>A<p></p></option></select><p>x</p>");
        check!("<select><option>A</li></select><p>x", "<select><option>A</option></select><p>x</p>");
        check!("<select><option>A</h1></select><p>x", "<select><option>A</option></select><p>x</p>");
        check!("<select><option>A</span></select><p>x", "<select><option>A</option></select><p>x</p>");
        check!("<select><div><option>A</span></select><p>x", "<select><div><option>A</option></div></select><p>x</p>");
        check!("<select><div><option>A</h1></select><p>x", "<select><div><option>A</option></div></select><p>x</p>");
        check!("<select><div><option>A</section></select><p>x", "<select><div><option>A</option></div></select><p>x</p>");
        check!("<select><option>A</div></select><p>x", "<select><option>A</option></select><p>x</p>");
        check!("<div><select><option>A</span></div><p>after", "<div><select><option>A<p>after</p></option></select></div>");
        check!("<div><select><option>A</p></div><p>after", "<div><select><option>A<p></p><p>after</p></option></select></div>");
        check!("<div><select><option>A</section></div><p>after", "<div><select><option>A<p>after</p></option></select></div>");
        check!("<div><select><div><option>A</section></div><p>after", "<div><select><div><option>A</option></div><p>after</p></select></div>");
        check!("<div><select><div>B<p>C</section></div><p>after", "<div><select><div>B<p>C</p></div><p>after</p></select></div>");
        check!("<select><option><p>x</option></select><p>y", "<select><option><p>x</p></option></select><p>y</p>");
        check!("<select><option><p>x<p>y</select>", "<select><option><p>x</p><p>y</p></option></select>");
        check!("<select><option><p>x<div>z</select>", "<select><option><p>x</p><div>z</div></option></select>");
        check!("<select><option>A<hr></select><p>B", "<select><option>A</option><hr></select><p>B</p>");
        check!("<select><option>A<optgroup>B</select><p>C", "<select><option>A</option><optgroup>B</optgroup></select><p>C</p>");
        check!("<select><optgroup>A<option>B</select><p>C", "<select><optgroup>A<option>B</option></optgroup></select><p>C</p>");
        check!("<select><option>A<select><p>B", "<select><option>A</option></select><p>B</p>");
        check!("<select><optgroup>A<select><p>B", "<select><optgroup>A</optgroup></select><p>B</p>");
        check!("<select><div><option>A</div><p>B", "<select><div><option>A</option></div><p>B</p></select>");
        check!("<select><option>A</div></div><p>B", "<select><option>A<p>B</p></option></select>");
        check!("<select><div><option>A</div></div><p>B", "<select><div><option>A</option></div><p>B</p></select>");
        check!("<select><div><option>A</div></div></div><p>B", "<select><div><option>A</option></div><p>B</p></select>");
        check!("<select><div><option>A</section></section><p>B", "<select><div><option>A<p>B</p></option></div></select>");
        check!("<select><table><tr><td><select><option>A</select><p>B", "<select><table><tbody><tr><td><select><option>A</option></select><p>B</p></td></tr></tbody></table></select>");
        check!("<select><div><table></table><option>A</select><p>B", "<select><div><table></table><option>A</option></div></select><p>B</p>");
        check!("<select><div><table><tr><td>A</select><p>B", "<select><div><table><tbody><tr><td>A<p>B</p></td></tr></tbody></table></div></select>");
        check!("<select><div><object><option>A</select><p>B", "<select><div><object><option>A<p>B</p></option></object></div></select>");
        check!("<select><div><object></object><option>A</select><p>B", "<select><div><object></object><option>A</option></div></select><p>B</p>");
        check!("<select><div><template></template><option>A</select><p>B", "<select><div><template></template><option>A</option></div></select><p>B</p>");
        check!("<select><div><svg></svg><option>A</select><p>B", "<select><div><svg></svg><option>A</option></div></select><p>B</p>");
        check!("<select><div><svg><desc></desc></svg><option>A</select><p>B", "<select><div><svg><desc></desc></svg><option>A</option></div></select><p>B</p>");
        check!("<select><div><math><mi>x</mi></math><option>A</select><p>B", "<select><div><math><mi>x</mi></math><option>A</option></div></select><p>B</p>");
        check!("<select><div><button></button><option>A</select><p>B", "<select><div><button></button><option>A</option></div></select><p>B</p>");
        check!("<select><div><marquee></marquee><option>A</select><p>B", "<select><div><marquee></marquee><option>A</option></div></select><p>B</p>");
        check!("<select><div><applet></applet><option>A</select><p>B", "<select><div><applet></applet><option>A</option></div></select><p>B</p>");
        check!("<select><div><caption></caption><option>A</select><p>B", "<select><div><option>A</option></div></select><p>B</p>");
        check!("<select><div><td></td><option>A</select><p>B", "<select><div><option>A</option></div></select><p>B</p>");
        check!("<select><div><frameset><option>A</select><p>B", "<select><div><option>A</option></div></select><p>B</p>");
        check!("<select><div><body><option>A</select><p>B", "<select><div><option>A</option></div></select><p>B</p>");
        check!("<select><div><html><option>A</select><p>B", "<select><div><option>A</option></div></select><p>B</p>");
        check!("<select><div><head><option>A</select><p>B", "<select><div><option>A</option></div></select><p>B</p>");
        check!("<select><div><iframe></iframe><option>A</select><p>B", "<select><div><iframe></iframe><option>A</option></div></select><p>B</p>");
        check!("<select><div><noscript></noscript><option>A</select><p>B", "<select><div><noscript></noscript><option>A</option></div></select><p>B</p>");
        check!("<select><div><style></style><option>A</select><p>B", "<select><div><style></style><option>A</option></div></select><p>B</p>");
        check!("<select><div><textarea></textarea><option>A</select><p>B", "<select><div><textarea></textarea><option>A</option></div></select><p>B</p>");
        check!("<select><div><title></title><option>A</select><p>B", "<select><div><title></title><option>A</option></div></select><p>B</p>");
        check!("<select><div><plaintext></select><p>B", "<select><div><plaintext></select><p>B</plaintext></div></select>");
        check!("<select><div><hr><option>A</select><p>B", "<select><div><hr><option>A</option></div></select><p>B</p>");
        check!("<select><div><ul><li>a</ul><option>A</select><p>B", "<select><div><ul><li>a</li></ul><option>A</option></div></select><p>B</p>");
        check!("<select><div><form><option>A</select><p>B", "<select><div><form><option>A</option></form></div></select><p>B</p>");
        check!("<select><div><fieldset><option>A</select><p>B", "<select><div><fieldset><option>A</option></fieldset></div></select><p>B</p>");
        in_context!("<div><select><p>A</div><p>after", "div", "<div><select><p>A</p><p>after</p></select></div>");
        inner_html_of!("template", "<div><select><p>A</div><p>after", "<div><select><p>A</p><p>after</p></select></div>");
        in_context!("<div><select><p>A</div><p>after", "select", "<div><p>A</p></div><p>after</p>");
        in_context!("<div><select>A</div><p>after", "div", "<div><select>A<p>after</p></select></div>");
        inner_html_of!("template", "<div><select>A</div><p>after", "<div><select>A<p>after</p></select></div>");
        in_context!("<div><select>A</div><p>after", "select", "<div>A</div><p>after</p>");
        in_context!("<div><select><div>B</div><p>after", "div", "<div><select><div>B</div><p>after</p></select></div>");
        inner_html_of!("template", "<div><select><div>B</div><p>after", "<div><select><div>B</div><p>after</p></select></div>");
        in_context!("<div><select><div>B</div><p>after", "select", "<div><div>B</div><p>after</p></div>");
        in_context!("<div><select><div>B<p>C</div><p>after", "div", "<div><select><div>B<p>C</p></div><p>after</p></select></div>");
        inner_html_of!("template", "<div><select><div>B<p>C</div><p>after", "<div><select><div>B<p>C</p></div><p>after</p></select></div>");
        in_context!("<div><select><div>B<p>C</div><p>after", "select", "<div><div>B<p>C</p></div><p>after</p></div>");
        in_context!("<div><select><button>B</div><p>after", "div", "<div><select><button>B<p>after</p></button></select></div>");
        inner_html_of!("template", "<div><select><button>B</div><p>after", "<div><select><button>B<p>after</p></button></select></div>");
        in_context!("<div><select><button>B</div><p>after", "select", "<div><button>B</button></div><p>after</p>");
        in_context!("<div><select><object>B</div><p>after", "div", "<div><select><object>B<p>after</p></object></select></div>");
        inner_html_of!("template", "<div><select><object>B</div><p>after", "<div><select><object>B<p>after</p></object></select></div>");
        in_context!("<div><select><object>B</div><p>after", "select", "<div><object>B<p>after</p></object></div>");
        in_context!("<div><select><li>B</div><p>after", "div", "<div><select><li>B<p>after</p></li></select></div>");
        inner_html_of!("template", "<div><select><li>B</div><p>after", "<div><select><li>B<p>after</p></li></select></div>");
        in_context!("<div><select><li>B</div><p>after", "select", "<div><li>B</li></div><p>after</p>");
        in_context!("<div><select><h1>B</div><p>after", "div", "<div><select><h1>B<p>after</p></h1></select></div>");
        inner_html_of!("template", "<div><select><h1>B</div><p>after", "<div><select><h1>B<p>after</p></h1></select></div>");
        in_context!("<div><select><h1>B</div><p>after", "select", "<div><h1>B</h1></div><p>after</p>");
        in_context!("<div><select><option>A</div></div><p>after", "div", "<div><select><option>A<p>after</p></option></select></div>");
        inner_html_of!("template", "<div><select><option>A</div></div><p>after", "<div><select><option>A<p>after</p></option></select></div>");
        in_context!("<div><select><option>A</div></div><p>after", "select", "<div><option>A</option></div><p>after</p>");
        in_context!("<p><select><option>A</p>x", "div", "<p><select><option>A<p></p>x</option></select></p>");
        inner_html_of!("template", "<p><select><option>A</p>x", "<p><select><option>A<p></p>x</option></select></p>");
        in_context!("<p><select><option>A</p>x", "select", "<p><option>A</option></p>x");
        in_context!("<search><select><option>A</search><p>x", "div", "<search><select><option>A<p>x</p></option></select></search>");
        inner_html_of!("template", "<search><select><option>A</search><p>x", "<search><select><option>A<p>x</p></option></select></search>");
        in_context!("<search><select><option>A</search><p>x", "select", "<search><option>A</option></search><p>x</p>");
        in_context!("<search><div><select><option>A</div></search><p>after", "div", "<search><div><select><option>A<p>after</p></option></select></div></search>");
        inner_html_of!("template", "<search><div><select><option>A</div></search><p>after", "<search><div><select><option>A<p>after</p></option></select></div></search>");
        in_context!("<search><div><select><option>A</div></search><p>after", "select", "<search><div><option>A</option></div></search><p>after</p>");
        in_context!("<select><option>A</search></select><p>after", "div", "<select><option>A</option></select><p>after</p>");
        inner_html_of!("template", "<select><option>A</search></select><p>after", "<select><option>A</option></select><p>after</p>");
        in_context!("<select><option>A</search></select><p>after", "select", "<option>A<p>after</p></option>");
        in_context!("<select><div><option>A</li></select><p>after", "div", "<select><div><option>A</option></div></select><p>after</p>");
        inner_html_of!("template", "<select><div><option>A</li></select><p>after", "<select><div><option>A</option></div></select><p>after</p>");
        in_context!("<select><div><option>A</li></select><p>after", "select", "<div><option>A<p>after</p></option></div>");
        in_context!("<li><select><option>A</li><p>after", "div", "<li><select><option>A<p>after</p></option></select></li>");
        inner_html_of!("template", "<li><select><option>A</li><p>after", "<li><select><option>A<p>after</p></option></select></li>");
        in_context!("<li><select><option>A</li><p>after", "select", "<li><option>A</option></li><p>after</p>");
        in_context!("<select><option><div>A</option></select><p>x", "div", "<select><option><div>A</div></option></select><p>x</p>");
        inner_html_of!("template", "<select><option><div>A</option></select><p>x", "<select><option><div>A</div></option></select><p>x</p>");
        in_context!("<select><option><div>A</option></select><p>x", "select", "<option><div>A<p>x</p></div></option>");
        in_context!("<select><option><div>A</div></select><p>x", "div", "<select><option><div>A</div></option></select><p>x</p>");
        inner_html_of!("template", "<select><option><div>A</div></select><p>x", "<select><option><div>A</div></option></select><p>x</p>");
        in_context!("<select><option><div>A</div></select><p>x", "select", "<option><div>A</div><p>x</p></option>");
        in_context!("<select><div><option>A</option></div></select><p>x", "div", "<select><div><option>A</option></div></select><p>x</p>");
        inner_html_of!("template", "<select><div><option>A</option></div></select><p>x", "<select><div><option>A</option></div></select><p>x</p>");
        in_context!("<select><div><option>A</option></div></select><p>x", "select", "<div><option>A</option></div><p>x</p>");
        in_context!("<select><option>A<p>b</select><p>x", "div", "<select><option>A<p>b</p></option></select><p>x</p>");
        inner_html_of!("template", "<select><option>A<p>b</select><p>x", "<select><option>A<p>b</p></option></select><p>x</p>");
        in_context!("<select><option>A<p>b</select><p>x", "select", "<option>A<p>b</p><p>x</p></option>");
        in_context!("<select><p>a<p>b</select>", "div", "<select><p>a</p><p>b</p></select>");
        inner_html_of!("template", "<select><p>a<p>b</select>", "<select><p>a</p><p>b</p></select>");
        in_context!("<select><p>a<p>b</select>", "select", "<p>a</p><p>b</p>");
        in_context!("<select><p>a<div>b</select>", "div", "<select><p>a</p><div>b</div></select>");
        inner_html_of!("template", "<select><p>a<div>b</select>", "<select><p>a</p><div>b</div></select>");
        in_context!("<select><p>a<div>b</select>", "select", "<p>a</p><div>b</div>");
        in_context!("<select><div><input>x</select><p>y", "div", "<select><div></div></select><input>x<p>y</p>");
        inner_html_of!("template", "<select><div><input>x</select><p>y", "<select><div></div></select><input>x<p>y</p>");
        in_context!("<select><div><input>x</select><p>y", "select", "<div><input>x<p>y</p></div>");
        in_context!("<select><option>A<input></select><p>x", "div", "<select><option>A</option></select><input><p>x</p>");
        inner_html_of!("template", "<select><option>A<input></select><p>x", "<select><option>A</option></select><input><p>x</p>");
        in_context!("<select><option>A<input></select><p>x", "select", "<option>A<input><p>x</p></option>");
        in_context!("<select><keygen></select><p>x", "div", "<select><keygen></select><p>x</p>");
        inner_html_of!("template", "<select><keygen></select><p>x", "<select><keygen></select><p>x</p>");
        in_context!("<select><keygen></select><p>x", "select", "<keygen><p>x</p>");
        in_context!("<select><input><option>A</select><p>x", "div", "<select></select><input><option>A<p>x</p></option>");
        inner_html_of!("template", "<select><input><option>A</select><p>x", "<select></select><input><option>A<p>x</p></option>");
        in_context!("<select><input><option>A</select><p>x", "select", "<input><option>A<p>x</p></option>");
        in_context!("<select><textarea>a</textarea></select><p>x", "div", "<select><textarea>a</textarea></select><p>x</p>");
        inner_html_of!("template", "<select><textarea>a</textarea></select><p>x", "<select><textarea>a</textarea></select><p>x</p>");
        in_context!("<select><textarea>a</textarea></select><p>x", "select", "<textarea>a</textarea><p>x</p>");
        in_context!("<select><script>a</script><p>x", "div", "<select><script>a</script><p>x</p></select>");
        inner_html_of!("template", "<select><script>a</script><p>x", "<select><script>a</script><p>x</p></select>");
        in_context!("<select><script>a</script><p>x", "select", "<script>a</script><p>x</p>");
        in_context!("<select><svg><desc><option>x</select><p>y", "div", "<select><svg><desc><option>x<p>y</p></option></desc></svg></select>");
        inner_html_of!("template", "<select><svg><desc><option>x</select><p>y", "<select><svg><desc><option>x<p>y</p></option></desc></svg></select>");
        in_context!("<select><svg><desc><option>x</select><p>y", "select", "<svg><desc><option>x<p>y</p></option></desc></svg>");
        in_context!("<select><option><svg><desc>x</select><p>after", "div", "<select><option><svg><desc>x<p>after</p></desc></svg></option></select>");
        inner_html_of!("template", "<select><option><svg><desc>x</select><p>after", "<select><option><svg><desc>x<p>after</p></desc></svg></option></select>");
        in_context!("<select><option><svg><desc>x</select><p>after", "select", "<option><svg><desc>x<p>after</p></desc></svg></option>");
        in_context!("<select><template><option>A</template></select><p>x", "div", "<select><template><option>A</option></template></select><p>x</p>");
        inner_html_of!("template", "<select><template><option>A</template></select><p>x", "<select><template><option>A</option></template></select><p>x</p>");
        in_context!("<select><template><option>A</template></select><p>x", "select", "<template><option>A</option></template><p>x</p>");
        in_context!("<select><optgroup><option>A</optgroup></select><p>x", "div", "<select><optgroup><option>A</option></optgroup></select><p>x</p>");
        inner_html_of!("template", "<select><optgroup><option>A</optgroup></select><p>x", "<select><optgroup><option>A</option></optgroup></select><p>x</p>");
        in_context!("<select><optgroup><option>A</optgroup></select><p>x", "select", "<optgroup><option>A</option></optgroup><p>x</p>");
        in_context!("<select><optgroup><div><option>A</select><p>x", "div", "<select><optgroup><div><option>A</option></div></optgroup></select><p>x</p>");
        inner_html_of!("template", "<select><optgroup><div><option>A</select><p>x", "<select><optgroup><div><option>A</option></div></optgroup></select><p>x</p>");
        in_context!("<select><optgroup><div><option>A</select><p>x", "select", "<optgroup><div><option>A<p>x</p></option></div></optgroup>");
        in_context!("<select><div>x</select></select><p>x", "div", "<select><div>x</div></select><p>x</p>");
        inner_html_of!("template", "<select><div>x</select></select><p>x", "<select><div>x</div></select><p>x</p>");
        in_context!("<select><div>x</select></select><p>x", "select", "<div>x<p>x</p></div>");
        in_context!("<select><select><p>x", "div", "<select></select><p>x</p>");
        inner_html_of!("template", "<select><select><p>x", "<select></select><p>x</p>");
        in_context!("<select><select><p>x", "select", "<p>x</p>");
        in_context!("<select><div><select><p>x", "div", "<select><div></div></select><p>x</p>");
        inner_html_of!("template", "<select><div><select><p>x", "<select><div></div></select><p>x</p>");
        in_context!("<select><div><select><p>x", "select", "<div><p>x</p></div>");
        in_context!("<select><template><select><p>x", "div", "<select><template><select><p>x</p></select></template></select>");
        inner_html_of!("template", "<select><template><select><p>x", "<select><template><select><p>x</p></select></template></select>");
        in_context!("<select><template><select><p>x", "select", "<template><p>x</p></template>");
        in_context!("<select><input><div>x</select><p>y", "div", "<select></select><input><div>x<p>y</p></div>");
        inner_html_of!("template", "<select><input><div>x</select><p>y", "<select></select><input><div>x<p>y</p></div>");
        in_context!("<select><input><div>x</select><p>y", "select", "<input><div>x<p>y</p></div>");
        in_context!("<div><select><div><option>A</div></div><p>x", "div", "<div><select><div><option>A</option></div><p>x</p></select></div>");
        inner_html_of!("template", "<div><select><div><option>A</div></div><p>x", "<div><select><div><option>A</option></div><p>x</p></select></div>");
        in_context!("<div><select><div><option>A</div></div><p>x", "select", "<div><div><option>A</option></div></div><p>x</p>");
        in_context!("<select><div><span>x</span>y</select><p>z", "div", "<select><div><span>x</span>y</div></select><p>z</p>");
        inner_html_of!("template", "<select><div><span>x</span>y</select><p>z", "<select><div><span>x</span>y</div></select><p>z</p>");
        in_context!("<select><div><span>x</span>y</select><p>z", "select", "<div><span>x</span>y<p>z</p></div>");
        in_context!("<select><div><span>x</div></select><p>z", "div", "<select><div><span>x</span></div></select><p>z</p>");
        inner_html_of!("template", "<select><div><span>x</div></select><p>z", "<select><div><span>x</span></div></select><p>z</p>");
        in_context!("<select><div><span>x</div></select><p>z", "select", "<div><span>x</span></div><p>z</p>");
        in_context!("<select><option><span>x</option></select><p>z", "div", "<select><option><span>x</span></option></select><p>z</p>");
        inner_html_of!("template", "<select><option><span>x</option></select><p>z", "<select><option><span>x</span></option></select><p>z</p>");
        in_context!("<select><option><span>x</option></select><p>z", "select", "<option><span>x</span></option><p>z</p>");
        in_context!("<div><select><span>x</div><p>after", "div", "<div><select><span>x<p>after</p></span></select></div>");
        inner_html_of!("template", "<div><select><span>x</div><p>after", "<div><select><span>x<p>after</p></span></select></div>");
        in_context!("<div><select><span>x</div><p>after", "select", "<div><span>x</span></div><p>after</p>");
        in_context!("<search><select><span>x</search><p>after", "div", "<search><select><span>x<p>after</p></span></select></search>");
        inner_html_of!("template", "<search><select><span>x</search><p>after", "<search><select><span>x<p>after</p></span></select></search>");
        in_context!("<search><select><span>x</search><p>after", "select", "<search><span>x</span></search><p>after</p>");
        in_context!("<search><select><option><span>x</search><p>after", "div", "<search><select><option><span>x<p>after</p></span></option></select></search>");
        inner_html_of!("template", "<search><select><option><span>x</search><p>after", "<search><select><option><span>x<p>after</p></span></option></select></search>");
        in_context!("<search><select><option><span>x</search><p>after", "select", "<search><option><span>x</span></option></search><p>after</p>");
        in_context!("<select><div><span>x</select><p>z", "div", "<select><div><span>x</span></div></select><p>z</p>");
        inner_html_of!("template", "<select><div><span>x</select><p>z", "<select><div><span>x</span></div></select><p>z</p>");
        in_context!("<select><div><span>x</select><p>z", "select", "<div><span>x<p>z</p></span></div>");
        in_context!("<select><span><div>x</select><p>z", "div", "<select><span><div>x</div></span></select><p>z</p>");
        inner_html_of!("template", "<select><span><div>x</select><p>z", "<select><span><div>x</div></span></select><p>z</p>");
        in_context!("<select><span><div>x</select><p>z", "select", "<span><div>x<p>z</p></div></span>");
        in_context!("<select><span><option>x</select><p>z", "div", "<select><span><option>x</option></span></select><p>z</p>");
        inner_html_of!("template", "<select><span><option>x</select><p>z", "<select><span><option>x</option></span></select><p>z</p>");
        in_context!("<select><span><option>x</select><p>z", "select", "<span><option>x<p>z</p></option></span>");
        in_context!("<select><div><section>x</section></select><p>z", "div", "<select><div><section>x</section></div></select><p>z</p>");
        inner_html_of!("template", "<select><div><section>x</section></select><p>z", "<select><div><section>x</section></div></select><p>z</p>");
        in_context!("<select><div><section>x</section></select><p>z", "select", "<div><section>x</section><p>z</p></div>");
        in_context!("<select><div><section>x</div></select><p>z", "div", "<select><div><section>x</section></div></select><p>z</p>");
        inner_html_of!("template", "<select><div><section>x</div></select><p>z", "<select><div><section>x</section></div></select><p>z</p>");
        in_context!("<select><div><section>x</div></select><p>z", "select", "<div><section>x</section></div><p>z</p>");
        in_context!("<select><option>A</option></select></select><p>x", "div", "<select><option>A</option></select><p>x</p>");
        inner_html_of!("template", "<select><option>A</option></select></select><p>x", "<select><option>A</option></select><p>x</p>");
        in_context!("<select><option>A</option></select></select><p>x", "select", "<option>A</option><p>x</p>");
        in_context!("<select><option>A</p></select><p>x", "div", "<select><option>A<p></p></option></select><p>x</p>");
        inner_html_of!("template", "<select><option>A</p></select><p>x", "<select><option>A<p></p></option></select><p>x</p>");
        in_context!("<select><option>A</p></select><p>x", "select", "<option>A<p></p><p>x</p></option>");
        in_context!("<select><option>A</li></select><p>x", "div", "<select><option>A</option></select><p>x</p>");
        inner_html_of!("template", "<select><option>A</li></select><p>x", "<select><option>A</option></select><p>x</p>");
        in_context!("<select><option>A</li></select><p>x", "select", "<option>A<p>x</p></option>");
        in_context!("<select><option>A</h1></select><p>x", "div", "<select><option>A</option></select><p>x</p>");
        inner_html_of!("template", "<select><option>A</h1></select><p>x", "<select><option>A</option></select><p>x</p>");
        in_context!("<select><option>A</h1></select><p>x", "select", "<option>A<p>x</p></option>");
        in_context!("<select><option>A</span></select><p>x", "div", "<select><option>A</option></select><p>x</p>");
        inner_html_of!("template", "<select><option>A</span></select><p>x", "<select><option>A</option></select><p>x</p>");
        in_context!("<select><option>A</span></select><p>x", "select", "<option>A<p>x</p></option>");
        in_context!("<select><div><option>A</span></select><p>x", "div", "<select><div><option>A</option></div></select><p>x</p>");
        inner_html_of!("template", "<select><div><option>A</span></select><p>x", "<select><div><option>A</option></div></select><p>x</p>");
        in_context!("<select><div><option>A</span></select><p>x", "select", "<div><option>A<p>x</p></option></div>");
        in_context!("<select><div><option>A</h1></select><p>x", "div", "<select><div><option>A</option></div></select><p>x</p>");
        inner_html_of!("template", "<select><div><option>A</h1></select><p>x", "<select><div><option>A</option></div></select><p>x</p>");
        in_context!("<select><div><option>A</h1></select><p>x", "select", "<div><option>A<p>x</p></option></div>");
        in_context!("<select><div><option>A</section></select><p>x", "div", "<select><div><option>A</option></div></select><p>x</p>");
        inner_html_of!("template", "<select><div><option>A</section></select><p>x", "<select><div><option>A</option></div></select><p>x</p>");
        in_context!("<select><div><option>A</section></select><p>x", "select", "<div><option>A<p>x</p></option></div>");
        in_context!("<select><option>A</div></select><p>x", "div", "<select><option>A</option></select><p>x</p>");
        inner_html_of!("template", "<select><option>A</div></select><p>x", "<select><option>A</option></select><p>x</p>");
        in_context!("<select><option>A</div></select><p>x", "select", "<option>A<p>x</p></option>");
        in_context!("<div><select><option>A</span></div><p>after", "div", "<div><select><option>A<p>after</p></option></select></div>");
        inner_html_of!("template", "<div><select><option>A</span></div><p>after", "<div><select><option>A<p>after</p></option></select></div>");
        in_context!("<div><select><option>A</span></div><p>after", "select", "<div><option>A</option></div><p>after</p>");
        in_context!("<div><select><option>A</p></div><p>after", "div", "<div><select><option>A<p></p><p>after</p></option></select></div>");
        inner_html_of!("template", "<div><select><option>A</p></div><p>after", "<div><select><option>A<p></p><p>after</p></option></select></div>");
        in_context!("<div><select><option>A</p></div><p>after", "select", "<div><option>A<p></p></option></div><p>after</p>");
        in_context!("<div><select><option>A</section></div><p>after", "div", "<div><select><option>A<p>after</p></option></select></div>");
        inner_html_of!("template", "<div><select><option>A</section></div><p>after", "<div><select><option>A<p>after</p></option></select></div>");
        in_context!("<div><select><option>A</section></div><p>after", "select", "<div><option>A</option></div><p>after</p>");
        in_context!("<div><select><div><option>A</section></div><p>after", "div", "<div><select><div><option>A</option></div><p>after</p></select></div>");
        inner_html_of!("template", "<div><select><div><option>A</section></div><p>after", "<div><select><div><option>A</option></div><p>after</p></select></div>");
        in_context!("<div><select><div><option>A</section></div><p>after", "select", "<div><div><option>A</option></div><p>after</p></div>");
        in_context!("<div><select><div>B<p>C</section></div><p>after", "div", "<div><select><div>B<p>C</p></div><p>after</p></select></div>");
        inner_html_of!("template", "<div><select><div>B<p>C</section></div><p>after", "<div><select><div>B<p>C</p></div><p>after</p></select></div>");
        in_context!("<div><select><div>B<p>C</section></div><p>after", "select", "<div><div>B<p>C</p></div><p>after</p></div>");
        in_context!("<select><option><p>x</option></select><p>y", "div", "<select><option><p>x</p></option></select><p>y</p>");
        inner_html_of!("template", "<select><option><p>x</option></select><p>y", "<select><option><p>x</p></option></select><p>y</p>");
        in_context!("<select><option><p>x</option></select><p>y", "select", "<option><p>x</p><p>y</p></option>");
        in_context!("<select><option><p>x<p>y</select>", "div", "<select><option><p>x</p><p>y</p></option></select>");
        inner_html_of!("template", "<select><option><p>x<p>y</select>", "<select><option><p>x</p><p>y</p></option></select>");
        in_context!("<select><option><p>x<p>y</select>", "select", "<option><p>x</p><p>y</p></option>");
        in_context!("<select><option><p>x<div>z</select>", "div", "<select><option><p>x</p><div>z</div></option></select>");
        inner_html_of!("template", "<select><option><p>x<div>z</select>", "<select><option><p>x</p><div>z</div></option></select>");
        in_context!("<select><option><p>x<div>z</select>", "select", "<option><p>x</p><div>z</div></option>");
        in_context!("<select><option>A<hr></select><p>B", "div", "<select><option>A</option><hr></select><p>B</p>");
        inner_html_of!("template", "<select><option>A<hr></select><p>B", "<select><option>A</option><hr></select><p>B</p>");
        in_context!("<select><option>A<hr></select><p>B", "select", "<option>A<hr><p>B</p></option>");
        in_context!("<select><option>A<optgroup>B</select><p>C", "div", "<select><option>A</option><optgroup>B</optgroup></select><p>C</p>");
        inner_html_of!("template", "<select><option>A<optgroup>B</select><p>C", "<select><option>A</option><optgroup>B</optgroup></select><p>C</p>");
        in_context!("<select><option>A<optgroup>B</select><p>C", "select", "<option>A</option><optgroup>B<p>C</p></optgroup>");
        in_context!("<select><optgroup>A<option>B</select><p>C", "div", "<select><optgroup>A<option>B</option></optgroup></select><p>C</p>");
        inner_html_of!("template", "<select><optgroup>A<option>B</select><p>C", "<select><optgroup>A<option>B</option></optgroup></select><p>C</p>");
        in_context!("<select><optgroup>A<option>B</select><p>C", "select", "<optgroup>A<option>B<p>C</p></option></optgroup>");
        in_context!("<select><option>A<select><p>B", "div", "<select><option>A</option></select><p>B</p>");
        inner_html_of!("template", "<select><option>A<select><p>B", "<select><option>A</option></select><p>B</p>");
        in_context!("<select><option>A<select><p>B", "select", "<option>A<p>B</p></option>");
        in_context!("<select><optgroup>A<select><p>B", "div", "<select><optgroup>A</optgroup></select><p>B</p>");
        inner_html_of!("template", "<select><optgroup>A<select><p>B", "<select><optgroup>A</optgroup></select><p>B</p>");
        in_context!("<select><optgroup>A<select><p>B", "select", "<optgroup>A<p>B</p></optgroup>");
        in_context!("<select><div><option>A</div><p>B", "div", "<select><div><option>A</option></div><p>B</p></select>");
        inner_html_of!("template", "<select><div><option>A</div><p>B", "<select><div><option>A</option></div><p>B</p></select>");
        in_context!("<select><div><option>A</div><p>B", "select", "<div><option>A</option></div><p>B</p>");
        in_context!("<select><option>A</div></div><p>B", "div", "<select><option>A<p>B</p></option></select>");
        inner_html_of!("template", "<select><option>A</div></div><p>B", "<select><option>A<p>B</p></option></select>");
        in_context!("<select><option>A</div></div><p>B", "select", "<option>A<p>B</p></option>");
        in_context!("<select><div><option>A</div></div><p>B", "div", "<select><div><option>A</option></div><p>B</p></select>");
        inner_html_of!("template", "<select><div><option>A</div></div><p>B", "<select><div><option>A</option></div><p>B</p></select>");
        in_context!("<select><div><option>A</div></div><p>B", "select", "<div><option>A</option></div><p>B</p>");
        in_context!("<select><div><option>A</div></div></div><p>B", "div", "<select><div><option>A</option></div><p>B</p></select>");
        inner_html_of!("template", "<select><div><option>A</div></div></div><p>B", "<select><div><option>A</option></div><p>B</p></select>");
        in_context!("<select><div><option>A</div></div></div><p>B", "select", "<div><option>A</option></div><p>B</p>");
        in_context!("<select><div><option>A</section></section><p>B", "div", "<select><div><option>A<p>B</p></option></div></select>");
        inner_html_of!("template", "<select><div><option>A</section></section><p>B", "<select><div><option>A<p>B</p></option></div></select>");
        in_context!("<select><div><option>A</section></section><p>B", "select", "<div><option>A<p>B</p></option></div>");
        in_context!("<select><table><tr><td><select><option>A</select><p>B", "div", "<select><table><tbody><tr><td><select><option>A</option></select><p>B</p></td></tr></tbody></table></select>");
        inner_html_of!("template", "<select><table><tr><td><select><option>A</select><p>B", "<select><table><tbody><tr><td><select><option>A</option></select><p>B</p></td></tr></tbody></table></select>");
        in_context!("<select><table><tr><td><select><option>A</select><p>B", "select", "<table><tbody><tr><td><option>A<p>B</p></option></td></tr></tbody></table>");
        in_context!("<select><div><table></table><option>A</select><p>B", "div", "<select><div><table></table><option>A</option></div></select><p>B</p>");
        inner_html_of!("template", "<select><div><table></table><option>A</select><p>B", "<select><div><table></table><option>A</option></div></select><p>B</p>");
        in_context!("<select><div><table></table><option>A</select><p>B", "select", "<div><table></table><option>A<p>B</p></option></div>");
        in_context!("<select><div><table><tr><td>A</select><p>B", "div", "<select><div><table><tbody><tr><td>A<p>B</p></td></tr></tbody></table></div></select>");
        inner_html_of!("template", "<select><div><table><tr><td>A</select><p>B", "<select><div><table><tbody><tr><td>A<p>B</p></td></tr></tbody></table></div></select>");
        in_context!("<select><div><table><tr><td>A</select><p>B", "select", "<div><table><tbody><tr><td>A<p>B</p></td></tr></tbody></table></div>");
        in_context!("<select><div><object><option>A</select><p>B", "div", "<select><div><object><option>A<p>B</p></option></object></div></select>");
        inner_html_of!("template", "<select><div><object><option>A</select><p>B", "<select><div><object><option>A<p>B</p></option></object></div></select>");
        in_context!("<select><div><object><option>A</select><p>B", "select", "<div><object><option>A<p>B</p></option></object></div>");
        in_context!("<select><div><object></object><option>A</select><p>B", "div", "<select><div><object></object><option>A</option></div></select><p>B</p>");
        inner_html_of!("template", "<select><div><object></object><option>A</select><p>B", "<select><div><object></object><option>A</option></div></select><p>B</p>");
        in_context!("<select><div><object></object><option>A</select><p>B", "select", "<div><object></object><option>A<p>B</p></option></div>");
        in_context!("<select><div><template></template><option>A</select><p>B", "div", "<select><div><template></template><option>A</option></div></select><p>B</p>");
        inner_html_of!("template", "<select><div><template></template><option>A</select><p>B", "<select><div><template></template><option>A</option></div></select><p>B</p>");
        in_context!("<select><div><template></template><option>A</select><p>B", "select", "<div><template></template><option>A<p>B</p></option></div>");
        in_context!("<select><div><svg></svg><option>A</select><p>B", "div", "<select><div><svg></svg><option>A</option></div></select><p>B</p>");
        inner_html_of!("template", "<select><div><svg></svg><option>A</select><p>B", "<select><div><svg></svg><option>A</option></div></select><p>B</p>");
        in_context!("<select><div><svg></svg><option>A</select><p>B", "select", "<div><svg></svg><option>A<p>B</p></option></div>");
        in_context!("<select><div><svg><desc></desc></svg><option>A</select><p>B", "div", "<select><div><svg><desc></desc></svg><option>A</option></div></select><p>B</p>");
        inner_html_of!("template", "<select><div><svg><desc></desc></svg><option>A</select><p>B", "<select><div><svg><desc></desc></svg><option>A</option></div></select><p>B</p>");
        in_context!("<select><div><svg><desc></desc></svg><option>A</select><p>B", "select", "<div><svg><desc></desc></svg><option>A<p>B</p></option></div>");
        in_context!("<select><div><math><mi>x</mi></math><option>A</select><p>B", "div", "<select><div><math><mi>x</mi></math><option>A</option></div></select><p>B</p>");
        inner_html_of!("template", "<select><div><math><mi>x</mi></math><option>A</select><p>B", "<select><div><math><mi>x</mi></math><option>A</option></div></select><p>B</p>");
        in_context!("<select><div><math><mi>x</mi></math><option>A</select><p>B", "select", "<div><math><mi>x</mi></math><option>A<p>B</p></option></div>");
        in_context!("<select><div><button></button><option>A</select><p>B", "div", "<select><div><button></button><option>A</option></div></select><p>B</p>");
        inner_html_of!("template", "<select><div><button></button><option>A</select><p>B", "<select><div><button></button><option>A</option></div></select><p>B</p>");
        in_context!("<select><div><button></button><option>A</select><p>B", "select", "<div><button></button><option>A<p>B</p></option></div>");
        in_context!("<select><div><marquee></marquee><option>A</select><p>B", "div", "<select><div><marquee></marquee><option>A</option></div></select><p>B</p>");
        inner_html_of!("template", "<select><div><marquee></marquee><option>A</select><p>B", "<select><div><marquee></marquee><option>A</option></div></select><p>B</p>");
        in_context!("<select><div><marquee></marquee><option>A</select><p>B", "select", "<div><marquee></marquee><option>A<p>B</p></option></div>");
        in_context!("<select><div><applet></applet><option>A</select><p>B", "div", "<select><div><applet></applet><option>A</option></div></select><p>B</p>");
        inner_html_of!("template", "<select><div><applet></applet><option>A</select><p>B", "<select><div><applet></applet><option>A</option></div></select><p>B</p>");
        in_context!("<select><div><applet></applet><option>A</select><p>B", "select", "<div><applet></applet><option>A<p>B</p></option></div>");
        in_context!("<select><div><caption></caption><option>A</select><p>B", "div", "<select><div><option>A</option></div></select><p>B</p>");
        inner_html_of!("template", "<select><div><caption></caption><option>A</select><p>B", "<select><div><option>A</option></div></select><p>B</p>");
        in_context!("<select><div><caption></caption><option>A</select><p>B", "select", "<div><option>A<p>B</p></option></div>");
        in_context!("<select><div><td></td><option>A</select><p>B", "div", "<select><div><option>A</option></div></select><p>B</p>");
        inner_html_of!("template", "<select><div><td></td><option>A</select><p>B", "<select><div><option>A</option></div></select><p>B</p>");
        in_context!("<select><div><td></td><option>A</select><p>B", "select", "<div><option>A<p>B</p></option></div>");
        in_context!("<select><div><frameset><option>A</select><p>B", "div", "<select><div><option>A</option></div></select><p>B</p>");
        inner_html_of!("template", "<select><div><frameset><option>A</select><p>B", "<select><div><option>A</option></div></select><p>B</p>");
        in_context!("<select><div><frameset><option>A</select><p>B", "select", "<div><option>A<p>B</p></option></div>");
        in_context!("<select><div><body><option>A</select><p>B", "div", "<select><div><option>A</option></div></select><p>B</p>");
        inner_html_of!("template", "<select><div><body><option>A</select><p>B", "<select><div><option>A</option></div></select><p>B</p>");
        in_context!("<select><div><body><option>A</select><p>B", "select", "<div><option>A<p>B</p></option></div>");
        in_context!("<select><div><html><option>A</select><p>B", "div", "<select><div><option>A</option></div></select><p>B</p>");
        inner_html_of!("template", "<select><div><html><option>A</select><p>B", "<select><div><option>A</option></div></select><p>B</p>");
        in_context!("<select><div><html><option>A</select><p>B", "select", "<div><option>A<p>B</p></option></div>");
        in_context!("<select><div><head><option>A</select><p>B", "div", "<select><div><option>A</option></div></select><p>B</p>");
        inner_html_of!("template", "<select><div><head><option>A</select><p>B", "<select><div><option>A</option></div></select><p>B</p>");
        in_context!("<select><div><head><option>A</select><p>B", "select", "<div><option>A<p>B</p></option></div>");
        in_context!("<select><div><iframe></iframe><option>A</select><p>B", "div", "<select><div><iframe></iframe><option>A</option></div></select><p>B</p>");
        inner_html_of!("template", "<select><div><iframe></iframe><option>A</select><p>B", "<select><div><iframe></iframe><option>A</option></div></select><p>B</p>");
        in_context!("<select><div><iframe></iframe><option>A</select><p>B", "select", "<div><iframe></iframe><option>A<p>B</p></option></div>");
        in_context!("<select><div><noscript></noscript><option>A</select><p>B", "div", "<select><div><noscript></noscript><option>A</option></div></select><p>B</p>");
        inner_html_of!("template", "<select><div><noscript></noscript><option>A</select><p>B", "<select><div><noscript></noscript><option>A</option></div></select><p>B</p>");
        in_context!("<select><div><noscript></noscript><option>A</select><p>B", "select", "<div><noscript></noscript><option>A<p>B</p></option></div>");
        in_context!("<select><div><style></style><option>A</select><p>B", "div", "<select><div><style></style><option>A</option></div></select><p>B</p>");
        inner_html_of!("template", "<select><div><style></style><option>A</select><p>B", "<select><div><style></style><option>A</option></div></select><p>B</p>");
        in_context!("<select><div><style></style><option>A</select><p>B", "select", "<div><style></style><option>A<p>B</p></option></div>");
        in_context!("<select><div><textarea></textarea><option>A</select><p>B", "div", "<select><div><textarea></textarea><option>A</option></div></select><p>B</p>");
        inner_html_of!("template", "<select><div><textarea></textarea><option>A</select><p>B", "<select><div><textarea></textarea><option>A</option></div></select><p>B</p>");
        in_context!("<select><div><textarea></textarea><option>A</select><p>B", "select", "<div><textarea></textarea><option>A<p>B</p></option></div>");
        in_context!("<select><div><title></title><option>A</select><p>B", "div", "<select><div><title></title><option>A</option></div></select><p>B</p>");
        inner_html_of!("template", "<select><div><title></title><option>A</select><p>B", "<select><div><title></title><option>A</option></div></select><p>B</p>");
        in_context!("<select><div><title></title><option>A</select><p>B", "select", "<div><title></title><option>A<p>B</p></option></div>");
        in_context!("<select><div><plaintext></select><p>B", "div", "<select><div><plaintext></select><p>B</plaintext></div></select>");
        inner_html_of!("template", "<select><div><plaintext></select><p>B", "<select><div><plaintext></select><p>B</plaintext></div></select>");
        in_context!("<select><div><plaintext></select><p>B", "select", "<div><plaintext></select><p>B</plaintext></div>");
        in_context!("<select><div><hr><option>A</select><p>B", "div", "<select><div><hr><option>A</option></div></select><p>B</p>");
        inner_html_of!("template", "<select><div><hr><option>A</select><p>B", "<select><div><hr><option>A</option></div></select><p>B</p>");
        in_context!("<select><div><hr><option>A</select><p>B", "select", "<div><hr><option>A<p>B</p></option></div>");
        in_context!("<select><div><ul><li>a</ul><option>A</select><p>B", "div", "<select><div><ul><li>a</li></ul><option>A</option></div></select><p>B</p>");
        inner_html_of!("template", "<select><div><ul><li>a</ul><option>A</select><p>B", "<select><div><ul><li>a</li></ul><option>A</option></div></select><p>B</p>");
        in_context!("<select><div><ul><li>a</ul><option>A</select><p>B", "select", "<div><ul><li>a</li></ul><option>A<p>B</p></option></div>");
        in_context!("<select><div><form><option>A</select><p>B", "div", "<select><div><form><option>A</option></form></div></select><p>B</p>");
        inner_html_of!("template", "<select><div><form><option>A</select><p>B", "<select><div><form><option>A</option></form></div></select><p>B</p>");
        in_context!("<select><div><form><option>A</select><p>B", "select", "<div><form><option>A<p>B</p></option></form></div>");
        in_context!("<select><div><fieldset><option>A</select><p>B", "div", "<select><div><fieldset><option>A</option></fieldset></div></select><p>B</p>");
        inner_html_of!("template", "<select><div><fieldset><option>A</select><p>B", "<select><div><fieldset><option>A</option></fieldset></div></select><p>B</p>");
        in_context!("<select><div><fieldset><option>A</select><p>B", "select", "<div><fieldset><option>A<p>B</p></option></fieldset></div>");
        in_context!("<div><option>A</div><p>after", "select", "<div><option>A</option></div><p>after</p>");
        in_context!("<div><option>A</div>p", "select", "<div><option>A</option></div>p");
        in_context!("<div><option>A</div>", "select", "<div><option>A</option></div>");
        in_context!("<div><option>A</div></div>", "select", "<div><option>A</option></div>");
        in_context!("<div><li>A</div>", "select", "<div><li>A</li></div>");
        in_context!("<div><p>A</div>", "select", "<div><p>A</p></div>");
        in_context!("<div><option>A</section>", "select", "<div><option>A</option></div>");
        in_context!("<div><option><b>A</div>", "select", "<div><option><b>A</b></option></div>");
        in_context!("<div><optgroup>A</div>", "select", "<div><optgroup>A</optgroup></div>");
        in_context!("<div><p><option>A</div>", "select", "<div><p><option>A</option></p></div>");
        in_context!("<div><li><option>A</div>", "select", "<div><li><option>A</option></li></div>");
        in_context!("<div><option>A</div></div><p>after", "select", "<div><option>A</option></div><p>after</p>");
        in_context!("<div><select><option>A</div><p>after", "select", "<div><option>A</option></div><p>after</p>");
        in_context!("<div><select><li>A</div><p>after", "select", "<div><li>A</li></div><p>after</p>");
        in_context!("<div><select><option>A</div></div>", "select", "<div><option>A</option></div>");
        in_context!("<div><select><option>A</p></div>", "select", "<div><option>A<p></p></option></div>");
        in_context!("<div><select><option><span>A</span></div>", "select", "<div><option><span>A</span></option></div>");
        in_context!("<div><select><option><div>A</div></div>", "select", "<div><option><div>A</div></option></div>");
        in_context!("<option>A<hr>B", "select", "<option>A<hr>B</option>");
        in_context!("<option>A<optgroup>B", "select", "<option>A</option><optgroup>B</optgroup>");
        in_context!("<option>A<option>B", "select", "<option>A</option><option>B</option>");
        in_context!("<optgroup>A<option>B", "select", "<optgroup>A<option>B</option></optgroup>");
        in_context!("<optgroup>A<optgroup>B", "select", "<optgroup>A<optgroup>B</optgroup></optgroup>");
        in_context!("<p>A<option>B", "select", "<p>A<option>B</option></p>");
        in_context!("<div><option>A<hr>B", "select", "<div><option>A<hr>B</option></div>");
        in_context!("<option>A</optgroup>B", "select", "<option>AB</option>");
        in_context!("<option>A</option>B", "select", "<option>A</option>B");
        in_context!("<optgroup><option>A</optgroup>B", "select", "<optgroup><option>A</option></optgroup>B");
        in_context!("<option>A<input>B", "select", "<option>A<input>B</option>");
        in_context!("<option>A<div>B</div>", "select", "<option>A<div>B</div></option>");
        in_context!("<option><span>A</option>B", "select", "<option><span>A</span></option>B");
        in_context!("<option><span>A</span></option>B", "select", "<option><span>A</span></option>B");
        in_context!("<option>A</div>B", "select", "<option>AB</option>");
        in_context!("<select>", "select", "");
        in_context!("<select><p>x", "select", "<p>x</p>");
        in_context!("<option>A</select>B", "select", "<option>AB</option>");
        in_context!("<option>A</li>B", "select", "<option>AB</option>");
        in_context!("<option>A</p>B", "select", "<option>A<p></p>B</option>");
        in_context!("<div><select></div>", "select", "<div></div>");
        in_context!("<select></select><p>x", "select", "<p>x</p>");
        in_context!("<option>A<p>B", "select", "<option>A<p>B</p></option>");
        in_context!("<optgroup><option>A<hr>B", "select", "<optgroup><option>A<hr>B</option></optgroup>");
        in_context!("<optgroup><option>A<optgroup>B", "select", "<optgroup><option>A</option><optgroup>B</optgroup></optgroup>");
        in_context!("<option>A<optgroup>B</option>C", "select", "<option>A</option><optgroup>BC</optgroup>");
        in_context!("<optgroup><option>A</option></optgroup>B", "select", "<optgroup><option>A</option></optgroup>B");
        in_context!("<optgroup><div><option>A</optgroup>B", "select", "<optgroup><div><option>AB</option></div></optgroup>");
        in_context!("<optgroup><option>A</div></optgroup>B", "select", "<optgroup><option>A</option></optgroup>B");
        in_context!("<option><optgroup>A", "select", "<option></option><optgroup>A</optgroup>");
        in_context!("<select><optgroup><option>A</optgroup></select>", "select", "<optgroup><option>A</option></optgroup>");
        in_context!("<div><select><option>A</li></div>", "select", "<div><option>A</option></div>");
        in_context!("<div><select><option>A</span></div>", "select", "<div><option>A</option></div>");
        in_context!("<button><option>A</button>", "select", "<button><option>A</option></button>");
        in_context!("<object><option>A</object>", "select", "<object><option>A</option></object>");
        in_context!("<td><option>A</td>", "select", "<option>A</option>");
        in_context!("<template><option>A</template>", "select", "<template><option>A</option></template>");
        in_context!("<svg><desc><option>A</desc></svg>", "select", "<svg><desc><option>A</option></desc></svg>");
        in_context!("<p><select><option>A</p>", "select", "<p><option>A</option></p>");
        in_context!("<li><select><option>A</li>", "select", "<li><option>A</option></li>");
        in_context!("<search><select><option>A</search>", "select", "<search><option>A</option></search>");
        in_context!("<h1><select><option>A</h1>", "select", "<h1><option>A</option></h1>");
        in_context!("<div><select><h1>A</div>", "select", "<div><h1>A</h1></div>");
        in_context!("<div><select><pre>A</div>", "select", "<div><pre>A</pre></div>");
        in_context!("<div><select><listing>A</div>", "select", "<div><listing>A</listing></div>");
        check!("<body><option>A<hr>B</option><p>x", "<option>A<hr>B</option><p>x</p>");
        check!("<select><div><option>A<hr>B</select>", "<select><div><option>A</option><hr>B</div></select>");
        check!("<select><option><div>A<hr>B</select>", "<select><option><div>A<hr>B</div></option></select>");
        check!("<select><optgroup>A<hr></select>", "<select><optgroup>A</optgroup><hr></select>");
        check!("<select><option><span>A</option>B</select>", "<select><option><span>A</span></option>B</select>");
        check!("<select><option><span>A</span></option>B</select>", "<select><option><span>A</span></option>B</select>");
        check!("<select><div><option>A</div>B</select>", "<select><div><option>A</option></div>B</select>");
        check!("<table><tr><td><select><option>A</table><p>x", "<table><tbody><tr><td><select><option>A</option></select></td></tr></tbody></table><p>x</p>");
        check!("<table><tr><td><select><option>A</td></table>", "<table><tbody><tr><td><select><option>A</option></select></td></tr></tbody></table>");
        check!("<table><tr><td><select><option>A</tr>", "<table><tbody><tr><td><select><option>A</option></select></td></tr></tbody></table>");
        check!("<select><option>A</tbody>", "<select><option>A</option></select>");
        check!("<select><option>A</td>", "<select><option>A</option></select>");
        check!("<select><option>A</caption>", "<select><option>A</option></select>");
        check!("<select><option>A</col>", "<select><option>A</option></select>");
        check!("<p><select><div>x</div></select>y", "<p><select><div>x</div></select>y</p>");
        check!("<p><select><li>x", "<p><select><li>x</li></select></p>");
        check!("<p><select><p>x", "<p><select><p>x</p></select></p>");
        check!("<p><select><ul><li>x", "<p><select><ul><li>x</li></ul></select></p>");
        check!("<li><select><li>x", "<li><select><li>x</li></select></li>");
        check!("<div><select><h1>A</div>", "<div><select><h1>A</h1></select></div>");
        check!("<div><select><pre>A</div>", "<div><select><pre>A</pre></select></div>");
        check!("<div><select><option>A</optgroup></select>", "<div><select><option>A</option></select></div>");
        check!("<select><option><optgroup>A</select>", "<select><option></option><optgroup>A</optgroup></select>");
        check!("<select><optgroup><div><option>A</optgroup>B</select>", "<select><optgroup><div><option>AB</option></div></optgroup></select>");
        check!("<select><option>A</div>B</select>", "<select><option>AB</option></select>");
        check!("<select><option>A<span>B</option>C</select>", "<select><option>A<span>B</span></option>C</select>");
        check!("<select><optgroup><option>A<hr>B</select>", "<select><optgroup><option>A</option></optgroup><hr>B</select>");
        check!("<select><div><option>A<optgroup>B</select>", "<select><div><option>A</option><optgroup>B</optgroup></div></select>");
        check!("<select><option>A<li>B</select>", "<select><option>A<li>B</li></option></select>");
        check!("<select><option>A<dd>B</select>", "<select><option>A<dd>B</dd></option></select>");
        check!("<select><option>A<h1>B</select>", "<select><option>A<h1>B</h1></option></select>");
        check!("<select><template><hr></template></select>", "<select><template><hr></template></select>");
        check!("<select><template><option>A</option><hr></template></select>", "<select><template><option>A</option><hr></template></select>");
        check!("<select><template><option>A<hr></template></select>", "<select><template><option>A<hr></option></template></select>");
        check!("<select><template><input></template></select>", "<select><template><input></template></select>");
        check!("<select><template><select></template></select>", "<select><template><select></select></template></select>");
        check!("<select><svg><desc><option>A</desc></select>", "<select><svg><desc><option>A</option></desc></svg></select>");
        check!("<select><svg><desc><option>A<hr></desc></select>", "<select><svg><desc><option>A<hr></option></desc></svg></select>");
        check!("<select><svg><desc><input></desc></select>", "<select><svg><desc><input></desc></svg></select>");
        check!("<select><svg><desc><select></desc></select>", "<select><svg><desc><select></select></desc></svg></select>");
        check!("<select><div><svg><desc><input></desc></div></select>", "<select><div><svg><desc><input></desc></svg></div></select>");
        check!("<select><table><tr><td><input></table>", "<select><table><tbody><tr><td><input></td></tr></tbody></table></select>");
        check!("<select><table><tr><td><select><p>x", "<select><table><tbody><tr><td><select><p>x</p></select></td></tr></tbody></table></select>");
        check!("<select><option>A<input><p>B", "<select><option>A</option></select><input><p>B</p>");
        check!("<select><option>A</select><p>B", "<select><option>A</option></select><p>B</p>");
        check!("<select><optgroup><option>A</select><p>B", "<select><optgroup><option>A</option></optgroup></select><p>B</p>");
        check!("<select><optgroup><option>A</optgroup></select><p>B", "<select><optgroup><option>A</option></optgroup></select><p>B</p>");
        check!("<select><optgroup>A</select><p>B", "<select><optgroup>A</optgroup></select><p>B</p>");
        check!("<select><div><option>A</option></div></select><p>B", "<select><div><option>A</option></div></select><p>B</p>");
        check!("<select><option>A</option></select><p>B", "<select><option>A</option></select><p>B</p>");
        check!("<div><select><div><option>A</div></div></div>", "<div><select><div><option>A</option></div></select></div>");
        check!("<select><li><option>A</li></select>", "<select><li></li><option>A</option></select>");
        check!("<select><dd><option>A</dd></select>", "<select><dd></dd><option>A</option></select>");
        check!("<select><p><option>A</p></select>", "<select><p></p><option>A<p></p></option></select>");
        check!("<select><h1><option>A</h1></select>", "<select><h1><option>A</option></h1></select>");
        check!("<select><button><option>A</button></select>", "<select><button><option>A</option></button></select>");
        check!("<select><section><option>A</section></select>", "<select><section><option>A</option></section></select>");
        check!("<select><address><option>A</address></select>", "<select><address><option>A</option></address></select>");
        check!("<select><span><option>A</span></select>", "<select><span><option>A</option></span></select>");
        check!("<select><font><option>A</font></select>", "<select><font><option>A</option></font></select>");
        check!("<select><object><option>A</object></select>", "<select><object><option>A</option></object></select>");
        check!("<select><marquee><option>A</marquee></select>", "<select><marquee><option>A</option></marquee></select>");
        check!("<select><applet><option>A</applet></select>", "<select><applet><option>A</option></applet></select>");
        check!("<select><form><option>A</form></select>", "<select><form><option>A</option></form></select>");
        check!("<select><fieldset><option>A</fieldset></select>", "<select><fieldset><option>A</option></fieldset></select>");
        check!("<select><label><option>A</label></select>", "<select><label><option>A</option></label></select>");
        check!("<select><ruby><option>A</ruby></select>", "<select><ruby><option>A</option></ruby></select>");
        check!("<select><rt><option>A</rt></select>", "<select><rt></rt><option>A</option></select>");
        check!("<select><b><option>A</b></select>", "<select><b><option>A</option></b></select>");
        check!("<select><em><option>A</em></select>", "<select><em><option>A</option></em></select>");
        check!("<select><nobr><option>A</nobr></select>", "<select><nobr><option>A</option></nobr></select>");
        check!("<select><search><option>A</search></select>", "<select><search><option>A</option></search></select>");
        check!("<select><details><option>A</details></select>", "<select><details><option>A</option></details></select>");
        check!("<select><dialog><option>A</dialog></select>", "<select><dialog><option>A</option></dialog></select>");
        check!("<select><center><option>A</center></select>", "<select><center><option>A</option></center></select>");
        check!("<select><dir><option>A</dir></select>", "<select><dir><option>A</option></dir></select>");
        check!("<select><menu><option>A</menu></select>", "<select><menu><option>A</option></menu></select>");
        check!("<select><main><option>A</main></select>", "<select><main><option>A</option></main></select>");
        check!("<select><nav><option>A</nav></select>", "<select><nav><option>A</option></nav></select>");
        check!("<select><figure><option>A</figure></select>", "<select><figure><option>A</option></figure></select>");
        check!("<select><figcaption><option>A</figcaption></select>", "<select><figcaption><option>A</option></figcaption></select>");
        check!("<select><footer><option>A</footer></select>", "<select><footer><option>A</option></footer></select>");
        check!("<select><header><option>A</header></select>", "<select><header><option>A</option></header></select>");
        check!("<select><hgroup><option>A</hgroup></select>", "<select><hgroup><option>A</option></hgroup></select>");
        check!("<select><summary><option>A</summary></select>", "<select><summary><option>A</option></summary></select>");
        check!("<select><pre><option>A</pre></select>", "<select><pre><option>A</option></pre></select>");
        check!("<select><listing><option>A</listing></select>", "<select><listing><option>A</option></listing></select>");
        check!("<select><dl><option>A</dl></select>", "<select><dl><option>A</option></dl></select>");
        check!("<select><blockquote><option>A</blockquote></select>", "<select><blockquote><option>A</option></blockquote></select>");
        check!("<select><article><option>A</article></select>", "<select><article><option>A</option></article></select>");
        check!("<select><aside><option>A</aside></select>", "<select><aside><option>A</option></aside></select>");
        in_context!("<body><option>A<hr>B</option><p>x", "div", "<option>A<hr>B</option><p>x</p>");
        inner_html_of!("template", "<body><option>A<hr>B</option><p>x", "<option>A<hr>B</option><p>x</p>");
        in_context!("<body><option>A<hr>B</option><p>x", "select", "<option>A<hr>B</option><p>x</p>");
        in_context!("<select><div><option>A<hr>B</select>", "div", "<select><div><option>A</option><hr>B</div></select>");
        inner_html_of!("template", "<select><div><option>A<hr>B</select>", "<select><div><option>A</option><hr>B</div></select>");
        in_context!("<select><div><option>A<hr>B</select>", "select", "<div><option>A<hr>B</option></div>");
        in_context!("<select><option><div>A<hr>B</select>", "div", "<select><option><div>A<hr>B</div></option></select>");
        inner_html_of!("template", "<select><option><div>A<hr>B</select>", "<select><option><div>A<hr>B</div></option></select>");
        in_context!("<select><option><div>A<hr>B</select>", "select", "<option><div>A<hr>B</div></option>");
        in_context!("<select><optgroup>A<hr></select>", "div", "<select><optgroup>A</optgroup><hr></select>");
        inner_html_of!("template", "<select><optgroup>A<hr></select>", "<select><optgroup>A</optgroup><hr></select>");
        in_context!("<select><optgroup>A<hr></select>", "select", "<optgroup>A<hr></optgroup>");
        in_context!("<select><option><span>A</option>B</select>", "div", "<select><option><span>A</span></option>B</select>");
        inner_html_of!("template", "<select><option><span>A</option>B</select>", "<select><option><span>A</span></option>B</select>");
        in_context!("<select><option><span>A</option>B</select>", "select", "<option><span>A</span></option>B");
        in_context!("<select><option><span>A</span></option>B</select>", "div", "<select><option><span>A</span></option>B</select>");
        inner_html_of!("template", "<select><option><span>A</span></option>B</select>", "<select><option><span>A</span></option>B</select>");
        in_context!("<select><option><span>A</span></option>B</select>", "select", "<option><span>A</span></option>B");
        in_context!("<select><div><option>A</div>B</select>", "div", "<select><div><option>A</option></div>B</select>");
        inner_html_of!("template", "<select><div><option>A</div>B</select>", "<select><div><option>A</option></div>B</select>");
        in_context!("<select><div><option>A</div>B</select>", "select", "<div><option>A</option></div>B");
        in_context!("<table><tr><td><select><option>A</table><p>x", "div", "<table><tbody><tr><td><select><option>A</option></select></td></tr></tbody></table><p>x</p>");
        inner_html_of!("template", "<table><tr><td><select><option>A</table><p>x", "<table><tbody><tr><td><select><option>A</option></select></td></tr></tbody></table><p>x</p>");
        in_context!("<table><tr><td><select><option>A</table><p>x", "select", "<table><tbody><tr><td><option>A</option></td></tr></tbody></table><p>x</p>");
        in_context!("<table><tr><td><select><option>A</td></table>", "div", "<table><tbody><tr><td><select><option>A</option></select></td></tr></tbody></table>");
        inner_html_of!("template", "<table><tr><td><select><option>A</td></table>", "<table><tbody><tr><td><select><option>A</option></select></td></tr></tbody></table>");
        in_context!("<table><tr><td><select><option>A</td></table>", "select", "<table><tbody><tr><td><option>A</option></td></tr></tbody></table>");
        in_context!("<table><tr><td><select><option>A</tr>", "div", "<table><tbody><tr><td><select><option>A</option></select></td></tr></tbody></table>");
        inner_html_of!("template", "<table><tr><td><select><option>A</tr>", "<table><tbody><tr><td><select><option>A</option></select></td></tr></tbody></table>");
        in_context!("<table><tr><td><select><option>A</tr>", "select", "<table><tbody><tr><td><option>A</option></td></tr></tbody></table>");
        in_context!("<select><option>A</tbody>", "div", "<select><option>A</option></select>");
        inner_html_of!("template", "<select><option>A</tbody>", "<select><option>A</option></select>");
        in_context!("<select><option>A</tbody>", "select", "<option>A</option>");
        in_context!("<select><option>A</td>", "div", "<select><option>A</option></select>");
        inner_html_of!("template", "<select><option>A</td>", "<select><option>A</option></select>");
        in_context!("<select><option>A</td>", "select", "<option>A</option>");
        in_context!("<select><option>A</caption>", "div", "<select><option>A</option></select>");
        inner_html_of!("template", "<select><option>A</caption>", "<select><option>A</option></select>");
        in_context!("<select><option>A</caption>", "select", "<option>A</option>");
        in_context!("<select><option>A</col>", "div", "<select><option>A</option></select>");
        inner_html_of!("template", "<select><option>A</col>", "<select><option>A</option></select>");
        in_context!("<select><option>A</col>", "select", "<option>A</option>");
        in_context!("<p><select><div>x</div></select>y", "div", "<p><select><div>x</div></select>y</p>");
        inner_html_of!("template", "<p><select><div>x</div></select>y", "<p><select><div>x</div></select>y</p>");
        in_context!("<p><select><div>x</div></select>y", "select", "<p></p><div>x</div>y");
        in_context!("<p><select><li>x", "div", "<p><select><li>x</li></select></p>");
        inner_html_of!("template", "<p><select><li>x", "<p><select><li>x</li></select></p>");
        in_context!("<p><select><li>x", "select", "<p></p><li>x</li>");
        in_context!("<p><select><p>x", "div", "<p><select><p>x</p></select></p>");
        inner_html_of!("template", "<p><select><p>x", "<p><select><p>x</p></select></p>");
        in_context!("<p><select><p>x", "select", "<p></p><p>x</p>");
        in_context!("<p><select><ul><li>x", "div", "<p><select><ul><li>x</li></ul></select></p>");
        inner_html_of!("template", "<p><select><ul><li>x", "<p><select><ul><li>x</li></ul></select></p>");
        in_context!("<p><select><ul><li>x", "select", "<p></p><ul><li>x</li></ul>");
        in_context!("<li><select><li>x", "div", "<li><select><li>x</li></select></li>");
        inner_html_of!("template", "<li><select><li>x", "<li><select><li>x</li></select></li>");
        in_context!("<li><select><li>x", "select", "<li></li><li>x</li>");
        in_context!("<div><select><h1>A</div>", "div", "<div><select><h1>A</h1></select></div>");
        inner_html_of!("template", "<div><select><h1>A</div>", "<div><select><h1>A</h1></select></div>");
        in_context!("<div><select><pre>A</div>", "div", "<div><select><pre>A</pre></select></div>");
        inner_html_of!("template", "<div><select><pre>A</div>", "<div><select><pre>A</pre></select></div>");
        in_context!("<div><select><option>A</optgroup></select>", "div", "<div><select><option>A</option></select></div>");
        inner_html_of!("template", "<div><select><option>A</optgroup></select>", "<div><select><option>A</option></select></div>");
        in_context!("<div><select><option>A</optgroup></select>", "select", "<div><option>A</option></div>");
        in_context!("<select><option><optgroup>A</select>", "div", "<select><option></option><optgroup>A</optgroup></select>");
        inner_html_of!("template", "<select><option><optgroup>A</select>", "<select><option></option><optgroup>A</optgroup></select>");
        in_context!("<select><option><optgroup>A</select>", "select", "<option></option><optgroup>A</optgroup>");
        in_context!("<select><optgroup><div><option>A</optgroup>B</select>", "div", "<select><optgroup><div><option>AB</option></div></optgroup></select>");
        inner_html_of!("template", "<select><optgroup><div><option>A</optgroup>B</select>", "<select><optgroup><div><option>AB</option></div></optgroup></select>");
        in_context!("<select><optgroup><div><option>A</optgroup>B</select>", "select", "<optgroup><div><option>AB</option></div></optgroup>");
        in_context!("<select><option>A</div>B</select>", "div", "<select><option>AB</option></select>");
        inner_html_of!("template", "<select><option>A</div>B</select>", "<select><option>AB</option></select>");
        in_context!("<select><option>A</div>B</select>", "select", "<option>AB</option>");
        in_context!("<select><option>A<span>B</option>C</select>", "div", "<select><option>A<span>B</span></option>C</select>");
        inner_html_of!("template", "<select><option>A<span>B</option>C</select>", "<select><option>A<span>B</span></option>C</select>");
        in_context!("<select><option>A<span>B</option>C</select>", "select", "<option>A<span>B</span></option>C");
        in_context!("<select><optgroup><option>A<hr>B</select>", "div", "<select><optgroup><option>A</option></optgroup><hr>B</select>");
        inner_html_of!("template", "<select><optgroup><option>A<hr>B</select>", "<select><optgroup><option>A</option></optgroup><hr>B</select>");
        in_context!("<select><optgroup><option>A<hr>B</select>", "select", "<optgroup><option>A<hr>B</option></optgroup>");
        in_context!("<select><div><option>A<optgroup>B</select>", "div", "<select><div><option>A</option><optgroup>B</optgroup></div></select>");
        inner_html_of!("template", "<select><div><option>A<optgroup>B</select>", "<select><div><option>A</option><optgroup>B</optgroup></div></select>");
        in_context!("<select><div><option>A<optgroup>B</select>", "select", "<div><option>A</option><optgroup>B</optgroup></div>");
        in_context!("<select><option>A<li>B</select>", "div", "<select><option>A<li>B</li></option></select>");
        inner_html_of!("template", "<select><option>A<li>B</select>", "<select><option>A<li>B</li></option></select>");
        in_context!("<select><option>A<li>B</select>", "select", "<option>A<li>B</li></option>");
        in_context!("<select><option>A<dd>B</select>", "div", "<select><option>A<dd>B</dd></option></select>");
        inner_html_of!("template", "<select><option>A<dd>B</select>", "<select><option>A<dd>B</dd></option></select>");
        in_context!("<select><option>A<dd>B</select>", "select", "<option>A<dd>B</dd></option>");
        in_context!("<select><option>A<h1>B</select>", "div", "<select><option>A<h1>B</h1></option></select>");
        inner_html_of!("template", "<select><option>A<h1>B</select>", "<select><option>A<h1>B</h1></option></select>");
        in_context!("<select><option>A<h1>B</select>", "select", "<option>A<h1>B</h1></option>");
        in_context!("<select><template><hr></template></select>", "div", "<select><template><hr></template></select>");
        inner_html_of!("template", "<select><template><hr></template></select>", "<select><template><hr></template></select>");
        in_context!("<select><template><hr></template></select>", "select", "<template><hr></template>");
        in_context!("<select><template><option>A</option><hr></template></select>", "div", "<select><template><option>A</option><hr></template></select>");
        inner_html_of!("template", "<select><template><option>A</option><hr></template></select>", "<select><template><option>A</option><hr></template></select>");
        in_context!("<select><template><option>A</option><hr></template></select>", "select", "<template><option>A</option><hr></template>");
        in_context!("<select><template><option>A<hr></template></select>", "div", "<select><template><option>A<hr></option></template></select>");
        inner_html_of!("template", "<select><template><option>A<hr></template></select>", "<select><template><option>A<hr></option></template></select>");
        in_context!("<select><template><option>A<hr></template></select>", "select", "<template><option>A<hr></option></template>");
        in_context!("<select><template><input></template></select>", "div", "<select><template><input></template></select>");
        inner_html_of!("template", "<select><template><input></template></select>", "<select><template><input></template></select>");
        in_context!("<select><template><input></template></select>", "select", "<template><input></template>");
        in_context!("<select><template><select></template></select>", "div", "<select><template><select></select></template></select>");
        inner_html_of!("template", "<select><template><select></template></select>", "<select><template><select></select></template></select>");
        in_context!("<select><template><select></template></select>", "select", "<template></template>");
        in_context!("<select><svg><desc><option>A</desc></select>", "div", "<select><svg><desc><option>A</option></desc></svg></select>");
        inner_html_of!("template", "<select><svg><desc><option>A</desc></select>", "<select><svg><desc><option>A</option></desc></svg></select>");
        in_context!("<select><svg><desc><option>A</desc></select>", "select", "<svg><desc><option>A</option></desc></svg>");
        in_context!("<select><svg><desc><option>A<hr></desc></select>", "div", "<select><svg><desc><option>A<hr></option></desc></svg></select>");
        inner_html_of!("template", "<select><svg><desc><option>A<hr></desc></select>", "<select><svg><desc><option>A<hr></option></desc></svg></select>");
        in_context!("<select><svg><desc><option>A<hr></desc></select>", "select", "<svg><desc><option>A<hr></option></desc></svg>");
        in_context!("<select><svg><desc><input></desc></select>", "div", "<select><svg><desc><input></desc></svg></select>");
        inner_html_of!("template", "<select><svg><desc><input></desc></select>", "<select><svg><desc><input></desc></svg></select>");
        in_context!("<select><svg><desc><input></desc></select>", "select", "<svg><desc><input></desc></svg>");
        in_context!("<select><svg><desc><select></desc></select>", "div", "<select><svg><desc><select></select></desc></svg></select>");
        inner_html_of!("template", "<select><svg><desc><select></desc></select>", "<select><svg><desc><select></select></desc></svg></select>");
        in_context!("<select><svg><desc><select></desc></select>", "select", "<svg><desc></desc></svg>");
        in_context!("<select><div><svg><desc><input></desc></div></select>", "div", "<select><div><svg><desc><input></desc></svg></div></select>");
        inner_html_of!("template", "<select><div><svg><desc><input></desc></div></select>", "<select><div><svg><desc><input></desc></svg></div></select>");
        in_context!("<select><div><svg><desc><input></desc></div></select>", "select", "<div><svg><desc><input></desc></svg></div>");
        in_context!("<select><table><tr><td><input></table>", "div", "<select><table><tbody><tr><td><input></td></tr></tbody></table></select>");
        inner_html_of!("template", "<select><table><tr><td><input></table>", "<select><table><tbody><tr><td><input></td></tr></tbody></table></select>");
        in_context!("<select><table><tr><td><input></table>", "select", "<table><tbody><tr><td><input></td></tr></tbody></table>");
        in_context!("<select><table><tr><td><select><p>x", "div", "<select><table><tbody><tr><td><select><p>x</p></select></td></tr></tbody></table></select>");
        inner_html_of!("template", "<select><table><tr><td><select><p>x", "<select><table><tbody><tr><td><select><p>x</p></select></td></tr></tbody></table></select>");
        in_context!("<select><table><tr><td><select><p>x", "select", "<table><tbody><tr><td><p>x</p></td></tr></tbody></table>");
        in_context!("<select><option>A<input><p>B", "div", "<select><option>A</option></select><input><p>B</p>");
        inner_html_of!("template", "<select><option>A<input><p>B", "<select><option>A</option></select><input><p>B</p>");
        in_context!("<select><option>A<input><p>B", "select", "<option>A<input><p>B</p></option>");
        in_context!("<select><option>A</select><p>B", "div", "<select><option>A</option></select><p>B</p>");
        inner_html_of!("template", "<select><option>A</select><p>B", "<select><option>A</option></select><p>B</p>");
        in_context!("<select><option>A</select><p>B", "select", "<option>A<p>B</p></option>");
        in_context!("<select><optgroup><option>A</select><p>B", "div", "<select><optgroup><option>A</option></optgroup></select><p>B</p>");
        inner_html_of!("template", "<select><optgroup><option>A</select><p>B", "<select><optgroup><option>A</option></optgroup></select><p>B</p>");
        in_context!("<select><optgroup><option>A</select><p>B", "select", "<optgroup><option>A<p>B</p></option></optgroup>");
        in_context!("<select><optgroup><option>A</optgroup></select><p>B", "div", "<select><optgroup><option>A</option></optgroup></select><p>B</p>");
        inner_html_of!("template", "<select><optgroup><option>A</optgroup></select><p>B", "<select><optgroup><option>A</option></optgroup></select><p>B</p>");
        in_context!("<select><optgroup><option>A</optgroup></select><p>B", "select", "<optgroup><option>A</option></optgroup><p>B</p>");
        in_context!("<select><optgroup>A</select><p>B", "div", "<select><optgroup>A</optgroup></select><p>B</p>");
        inner_html_of!("template", "<select><optgroup>A</select><p>B", "<select><optgroup>A</optgroup></select><p>B</p>");
        in_context!("<select><optgroup>A</select><p>B", "select", "<optgroup>A<p>B</p></optgroup>");
        in_context!("<select><div><option>A</option></div></select><p>B", "div", "<select><div><option>A</option></div></select><p>B</p>");
        inner_html_of!("template", "<select><div><option>A</option></div></select><p>B", "<select><div><option>A</option></div></select><p>B</p>");
        in_context!("<select><div><option>A</option></div></select><p>B", "select", "<div><option>A</option></div><p>B</p>");
        in_context!("<select><option>A</option></select><p>B", "div", "<select><option>A</option></select><p>B</p>");
        inner_html_of!("template", "<select><option>A</option></select><p>B", "<select><option>A</option></select><p>B</p>");
        in_context!("<select><option>A</option></select><p>B", "select", "<option>A</option><p>B</p>");
        in_context!("<div><select><div><option>A</div></div></div>", "div", "<div><select><div><option>A</option></div></select></div>");
        inner_html_of!("template", "<div><select><div><option>A</div></div></div>", "<div><select><div><option>A</option></div></select></div>");
        in_context!("<div><select><div><option>A</div></div></div>", "select", "<div><div><option>A</option></div></div>");
        in_context!("<select><li><option>A</li></select>", "div", "<select><li></li><option>A</option></select>");
        inner_html_of!("template", "<select><li><option>A</li></select>", "<select><li></li><option>A</option></select>");
        in_context!("<select><li><option>A</li></select>", "select", "<li><option>A</option></li>");
        in_context!("<select><dd><option>A</dd></select>", "div", "<select><dd></dd><option>A</option></select>");
        inner_html_of!("template", "<select><dd><option>A</dd></select>", "<select><dd></dd><option>A</option></select>");
        in_context!("<select><dd><option>A</dd></select>", "select", "<dd><option>A</option></dd>");
        in_context!("<select><p><option>A</p></select>", "div", "<select><p></p><option>A<p></p></option></select>");
        inner_html_of!("template", "<select><p><option>A</p></select>", "<select><p></p><option>A<p></p></option></select>");
        in_context!("<select><p><option>A</p></select>", "select", "<p><option>A</option></p>");
        in_context!("<select><h1><option>A</h1></select>", "div", "<select><h1><option>A</option></h1></select>");
        inner_html_of!("template", "<select><h1><option>A</h1></select>", "<select><h1><option>A</option></h1></select>");
        in_context!("<select><h1><option>A</h1></select>", "select", "<h1><option>A</option></h1>");
        in_context!("<select><button><option>A</button></select>", "div", "<select><button><option>A</option></button></select>");
        inner_html_of!("template", "<select><button><option>A</button></select>", "<select><button><option>A</option></button></select>");
        in_context!("<select><button><option>A</button></select>", "select", "<button><option>A</option></button>");
        in_context!("<select><section><option>A</section></select>", "div", "<select><section><option>A</option></section></select>");
        inner_html_of!("template", "<select><section><option>A</section></select>", "<select><section><option>A</option></section></select>");
        in_context!("<select><section><option>A</section></select>", "select", "<section><option>A</option></section>");
        in_context!("<select><address><option>A</address></select>", "div", "<select><address><option>A</option></address></select>");
        inner_html_of!("template", "<select><address><option>A</address></select>", "<select><address><option>A</option></address></select>");
        in_context!("<select><address><option>A</address></select>", "select", "<address><option>A</option></address>");
        in_context!("<select><span><option>A</span></select>", "div", "<select><span><option>A</option></span></select>");
        inner_html_of!("template", "<select><span><option>A</span></select>", "<select><span><option>A</option></span></select>");
        in_context!("<select><span><option>A</span></select>", "select", "<span><option>A</option></span>");
        in_context!("<select><font><option>A</font></select>", "div", "<select><font><option>A</option></font></select>");
        inner_html_of!("template", "<select><font><option>A</font></select>", "<select><font><option>A</option></font></select>");
        in_context!("<select><font><option>A</font></select>", "select", "<font><option>A</option></font>");
        in_context!("<select><object><option>A</object></select>", "div", "<select><object><option>A</option></object></select>");
        inner_html_of!("template", "<select><object><option>A</object></select>", "<select><object><option>A</option></object></select>");
        in_context!("<select><object><option>A</object></select>", "select", "<object><option>A</option></object>");
        in_context!("<select><marquee><option>A</marquee></select>", "div", "<select><marquee><option>A</option></marquee></select>");
        inner_html_of!("template", "<select><marquee><option>A</marquee></select>", "<select><marquee><option>A</option></marquee></select>");
        in_context!("<select><marquee><option>A</marquee></select>", "select", "<marquee><option>A</option></marquee>");
        in_context!("<select><applet><option>A</applet></select>", "div", "<select><applet><option>A</option></applet></select>");
        inner_html_of!("template", "<select><applet><option>A</applet></select>", "<select><applet><option>A</option></applet></select>");
        in_context!("<select><applet><option>A</applet></select>", "select", "<applet><option>A</option></applet>");
        in_context!("<select><form><option>A</form></select>", "div", "<select><form><option>A</option></form></select>");
        inner_html_of!("template", "<select><form><option>A</form></select>", "<select><form><option>A</option></form></select>");
        in_context!("<select><form><option>A</form></select>", "select", "<form><option>A</option></form>");
        in_context!("<select><fieldset><option>A</fieldset></select>", "div", "<select><fieldset><option>A</option></fieldset></select>");
        inner_html_of!("template", "<select><fieldset><option>A</fieldset></select>", "<select><fieldset><option>A</option></fieldset></select>");
        in_context!("<select><fieldset><option>A</fieldset></select>", "select", "<fieldset><option>A</option></fieldset>");
        in_context!("<select><label><option>A</label></select>", "div", "<select><label><option>A</option></label></select>");
        inner_html_of!("template", "<select><label><option>A</label></select>", "<select><label><option>A</option></label></select>");
        in_context!("<select><label><option>A</label></select>", "select", "<label><option>A</option></label>");
        in_context!("<select><ruby><option>A</ruby></select>", "div", "<select><ruby><option>A</option></ruby></select>");
        inner_html_of!("template", "<select><ruby><option>A</ruby></select>", "<select><ruby><option>A</option></ruby></select>");
        in_context!("<select><ruby><option>A</ruby></select>", "select", "<ruby><option>A</option></ruby>");
        in_context!("<select><rt><option>A</rt></select>", "div", "<select><rt></rt><option>A</option></select>");
        inner_html_of!("template", "<select><rt><option>A</rt></select>", "<select><rt></rt><option>A</option></select>");
        in_context!("<select><rt><option>A</rt></select>", "select", "<rt><option>A</option></rt>");
        in_context!("<select><b><option>A</b></select>", "div", "<select><b><option>A</option></b></select>");
        inner_html_of!("template", "<select><b><option>A</b></select>", "<select><b><option>A</option></b></select>");
        in_context!("<select><b><option>A</b></select>", "select", "<b><option>A</option></b>");
        in_context!("<select><em><option>A</em></select>", "div", "<select><em><option>A</option></em></select>");
        inner_html_of!("template", "<select><em><option>A</em></select>", "<select><em><option>A</option></em></select>");
        in_context!("<select><em><option>A</em></select>", "select", "<em><option>A</option></em>");
        in_context!("<select><nobr><option>A</nobr></select>", "div", "<select><nobr><option>A</option></nobr></select>");
        inner_html_of!("template", "<select><nobr><option>A</nobr></select>", "<select><nobr><option>A</option></nobr></select>");
        in_context!("<select><nobr><option>A</nobr></select>", "select", "<nobr><option>A</option></nobr>");
        in_context!("<select><search><option>A</search></select>", "div", "<select><search><option>A</option></search></select>");
        inner_html_of!("template", "<select><search><option>A</search></select>", "<select><search><option>A</option></search></select>");
        in_context!("<select><search><option>A</search></select>", "select", "<search><option>A</option></search>");
        in_context!("<select><details><option>A</details></select>", "div", "<select><details><option>A</option></details></select>");
        inner_html_of!("template", "<select><details><option>A</details></select>", "<select><details><option>A</option></details></select>");
        in_context!("<select><details><option>A</details></select>", "select", "<details><option>A</option></details>");
        in_context!("<select><dialog><option>A</dialog></select>", "div", "<select><dialog><option>A</option></dialog></select>");
        inner_html_of!("template", "<select><dialog><option>A</dialog></select>", "<select><dialog><option>A</option></dialog></select>");
        in_context!("<select><dialog><option>A</dialog></select>", "select", "<dialog><option>A</option></dialog>");
        in_context!("<select><center><option>A</center></select>", "div", "<select><center><option>A</option></center></select>");
        inner_html_of!("template", "<select><center><option>A</center></select>", "<select><center><option>A</option></center></select>");
        in_context!("<select><center><option>A</center></select>", "select", "<center><option>A</option></center>");
        in_context!("<select><dir><option>A</dir></select>", "div", "<select><dir><option>A</option></dir></select>");
        inner_html_of!("template", "<select><dir><option>A</dir></select>", "<select><dir><option>A</option></dir></select>");
        in_context!("<select><dir><option>A</dir></select>", "select", "<dir><option>A</option></dir>");
        in_context!("<select><menu><option>A</menu></select>", "div", "<select><menu><option>A</option></menu></select>");
        inner_html_of!("template", "<select><menu><option>A</menu></select>", "<select><menu><option>A</option></menu></select>");
        in_context!("<select><menu><option>A</menu></select>", "select", "<menu><option>A</option></menu>");
        in_context!("<select><main><option>A</main></select>", "div", "<select><main><option>A</option></main></select>");
        inner_html_of!("template", "<select><main><option>A</main></select>", "<select><main><option>A</option></main></select>");
        in_context!("<select><main><option>A</main></select>", "select", "<main><option>A</option></main>");
        in_context!("<select><nav><option>A</nav></select>", "div", "<select><nav><option>A</option></nav></select>");
        inner_html_of!("template", "<select><nav><option>A</nav></select>", "<select><nav><option>A</option></nav></select>");
        in_context!("<select><nav><option>A</nav></select>", "select", "<nav><option>A</option></nav>");
        in_context!("<select><figure><option>A</figure></select>", "div", "<select><figure><option>A</option></figure></select>");
        inner_html_of!("template", "<select><figure><option>A</figure></select>", "<select><figure><option>A</option></figure></select>");
        in_context!("<select><figure><option>A</figure></select>", "select", "<figure><option>A</option></figure>");
        in_context!("<select><figcaption><option>A</figcaption></select>", "div", "<select><figcaption><option>A</option></figcaption></select>");
        inner_html_of!("template", "<select><figcaption><option>A</figcaption></select>", "<select><figcaption><option>A</option></figcaption></select>");
        in_context!("<select><figcaption><option>A</figcaption></select>", "select", "<figcaption><option>A</option></figcaption>");
        in_context!("<select><footer><option>A</footer></select>", "div", "<select><footer><option>A</option></footer></select>");
        inner_html_of!("template", "<select><footer><option>A</footer></select>", "<select><footer><option>A</option></footer></select>");
        in_context!("<select><footer><option>A</footer></select>", "select", "<footer><option>A</option></footer>");
        in_context!("<select><header><option>A</header></select>", "div", "<select><header><option>A</option></header></select>");
        inner_html_of!("template", "<select><header><option>A</header></select>", "<select><header><option>A</option></header></select>");
        in_context!("<select><header><option>A</header></select>", "select", "<header><option>A</option></header>");
        in_context!("<select><hgroup><option>A</hgroup></select>", "div", "<select><hgroup><option>A</option></hgroup></select>");
        inner_html_of!("template", "<select><hgroup><option>A</hgroup></select>", "<select><hgroup><option>A</option></hgroup></select>");
        in_context!("<select><hgroup><option>A</hgroup></select>", "select", "<hgroup><option>A</option></hgroup>");
        in_context!("<select><summary><option>A</summary></select>", "div", "<select><summary><option>A</option></summary></select>");
        inner_html_of!("template", "<select><summary><option>A</summary></select>", "<select><summary><option>A</option></summary></select>");
        in_context!("<select><summary><option>A</summary></select>", "select", "<summary><option>A</option></summary>");
        in_context!("<select><pre><option>A</pre></select>", "div", "<select><pre><option>A</option></pre></select>");
        inner_html_of!("template", "<select><pre><option>A</pre></select>", "<select><pre><option>A</option></pre></select>");
        in_context!("<select><pre><option>A</pre></select>", "select", "<pre><option>A</option></pre>");
        in_context!("<select><listing><option>A</listing></select>", "div", "<select><listing><option>A</option></listing></select>");
        inner_html_of!("template", "<select><listing><option>A</listing></select>", "<select><listing><option>A</option></listing></select>");
        in_context!("<select><listing><option>A</listing></select>", "select", "<listing><option>A</option></listing>");
        in_context!("<select><dl><option>A</dl></select>", "div", "<select><dl><option>A</option></dl></select>");
        inner_html_of!("template", "<select><dl><option>A</dl></select>", "<select><dl><option>A</option></dl></select>");
        in_context!("<select><dl><option>A</dl></select>", "select", "<dl><option>A</option></dl>");
        in_context!("<select><blockquote><option>A</blockquote></select>", "div", "<select><blockquote><option>A</option></blockquote></select>");
        inner_html_of!("template", "<select><blockquote><option>A</blockquote></select>", "<select><blockquote><option>A</option></blockquote></select>");
        in_context!("<select><blockquote><option>A</blockquote></select>", "select", "<blockquote><option>A</option></blockquote>");
        in_context!("<select><article><option>A</article></select>", "div", "<select><article><option>A</option></article></select>");
        inner_html_of!("template", "<select><article><option>A</article></select>", "<select><article><option>A</option></article></select>");
        in_context!("<select><article><option>A</article></select>", "select", "<article><option>A</option></article>");
        in_context!("<select><aside><option>A</aside></select>", "div", "<select><aside><option>A</option></aside></select>");
        inner_html_of!("template", "<select><aside><option>A</aside></select>", "<select><aside><option>A</option></aside></select>");
        in_context!("<select><aside><option>A</aside></select>", "select", "<aside><option>A</option></aside>");
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    #[test]
    fn codex12_plaintext_and_noscript_follow_chrome_159() {
        // Chrome 159 (codex12e_159.py, codex12g_159.py): `plaintext` takes
        // the rest of the input as text, with NUL as the replacement
        // character, and serializes it as it is; `noscript` is raw text while
        // scripting is on, except in a fragment whose context is a template,
        // where its markup is parsed and its text serialized escaped.
        // Left out: 5 case(s) that need foster parenting (not modeled yet).
        // Left out: 1 case(s) that need reconstruction of formatting elements (not modeled yet).
        let mut failures = Vec::new();
        macro_rules! check {
            ($markup:expr, $doc:expr) => {
                let doc = parse_html(&format!("<!doctype html><body>{}", $markup));
                let actual = doc.inner_html(doc.body().unwrap());
                if actual != $doc {
                    failures.push(format!(
                        "{}\n  doc: {}\n   vs: {}", $markup, actual, $doc
                    ));
                }
            };
        }
        macro_rules! document {
            ($markup:expr, $expected:expr) => {
                let doc = parse_html(&format!("<!doctype html>{}", $markup));
                let html = doc.document_element().unwrap();
                let actual = doc.outer_html(html);
                if actual != $expected {
                    failures.push(format!("{} (document)\n  got: {}\n   vs: {}", $markup, actual, $expected));
                }
            };
        }
        macro_rules! in_context {
            ($markup:expr, $ctx:expr, $expected:expr) => {
                let context = FragmentContext {
                    namespace: Namespace::Html,
                    tag_name: $ctx,
                    attrs: &[],
                };
                let fragment = parse_fragment_with_context($markup, context);
                let actual = fragment.inner_html(fragment.root());
                if actual != $expected {
                    failures.push(format!("{} [{}]\n  got: {}\n   vs: {}", $markup, $ctx, actual, $expected));
                }
            };
        }
        macro_rules! inner_html_of {
            ($ctx:expr, $markup:expr, $expected:expr) => {
                let mut doc = Document::new();
                let el = doc.create_element($ctx, Namespace::Html, Vec::new());
                doc.set_inner_html(el, $markup);
                let actual = doc.inner_html(el);
                if actual != $expected {
                    failures.push(format!("{} [innerHTML of {}]\n  got: {}\n   vs: {}", $markup, $ctx, actual, $expected));
                }
            };
        }
        check!("<plaintext>a<b>c&d", "<plaintext>a<b>c&d</plaintext>");
        check!("<div><plaintext>x</div>y", "<div><plaintext>x</div>y</plaintext></div>");
        check!("<plaintext>", "<plaintext></plaintext>");
        check!("<plaintext>\0a", "<plaintext>�a</plaintext>");
        check!("<plaintext>a\0b", "<plaintext>a�b</plaintext>");
        check!("<plaintext> a ", "<plaintext> a </plaintext>");
        check!("<plaintext>a<!--c-->b", "<plaintext>a<!--c-->b</plaintext>");
        check!("<plaintext/>a<b>", "<plaintext>a<b></plaintext>");
        check!("<plaintext a=1 >x", "<plaintext a=\"1\">x</plaintext>");
        check!("<PLAINTEXT>a<B>", "<plaintext>a<B></plaintext>");
        check!("<div><plaintext>x</div>", "<div><plaintext>x</div></plaintext></div>");
        check!("<select><option><plaintext></select><p>B", "<select><option><plaintext></select><p>B</plaintext></option></select>");
        check!("<head></head><plaintext>a", "<plaintext>a</plaintext>");
        check!("<frameset><plaintext>a", "<plaintext>a</plaintext>");
        check!("<body><frameset><plaintext>a", "<plaintext>a</plaintext>");
        check!("<template><plaintext>a<b>", "<template><plaintext>a<b></plaintext></template>");
        check!("<template><plaintext>a</template>b", "<template><plaintext>a</template>b</plaintext></template>");
        check!("<head><plaintext>a", "<plaintext>a</plaintext>");
        check!("<textarea><plaintext>a</textarea>b", "<textarea>&lt;plaintext&gt;a</textarea>b");
        check!("<script><plaintext>a</script>b", "<script><plaintext>a</script>b");
        check!("<title><plaintext>a</title>b", "<title>&lt;plaintext&gt;a</title>b");
        check!("<style><plaintext>a</style>b", "<style><plaintext>a</style>b");
        check!("<noscript><plaintext>a</noscript>b", "<noscript><plaintext>a</noscript>b");
        check!("<xmp><plaintext>a</xmp>b", "<xmp><plaintext>a</xmp>b");
        check!("<svg><plaintext>a<b>", "<svg><plaintext>a</plaintext></svg><b></b>");
        check!("<svg><desc><plaintext>a<b>", "<svg><desc><plaintext>a<b></plaintext></desc></svg>");
        check!("<math><mi><plaintext>a<b>", "<math><mi><plaintext>a<b></plaintext></mi></math>");
        check!("<svg></svg><plaintext>a<b>", "<svg></svg><plaintext>a<b></plaintext>");
        check!("<option><plaintext>a</option>b", "<option><plaintext>a</option>b</plaintext></option>");
        check!("<p><plaintext>a</p>b", "<p></p><plaintext>a</p>b</plaintext>");
        check!("<td><plaintext>a", "<plaintext>a</plaintext>");
        check!("<colgroup><plaintext>a", "<plaintext>a</plaintext>");
        check!("<button><plaintext>a</button>b", "<button><plaintext>a</button>b</plaintext></button>");
        check!("<plaintext>\na", "<plaintext>\na</plaintext>");
        check!("<plaintext>&amp;", "<plaintext>&amp;</plaintext>");
        check!("<plaintext>a</plaintext>b", "<plaintext>a</plaintext>b</plaintext>");
        check!("<div></div><plaintext><div>x", "<div></div><plaintext><div>x</plaintext>");
        check!("<body><plaintext>a", "<plaintext>a</plaintext>");
        check!("<html><plaintext>a", "<plaintext>a</plaintext>");
        check!("</div><plaintext>a", "<plaintext>a</plaintext>");
        document!("<plaintext>a<b>c&d", "<html><head></head><body><plaintext>a<b>c&d</plaintext></body></html>");
        document!("<div><plaintext>x</div>y", "<html><head></head><body><div><plaintext>x</div>y</plaintext></div></body></html>");
        document!("<plaintext>", "<html><head></head><body><plaintext></plaintext></body></html>");
        document!("<plaintext>\0a", "<html><head></head><body><plaintext>�a</plaintext></body></html>");
        document!("<plaintext>a\0b", "<html><head></head><body><plaintext>a�b</plaintext></body></html>");
        document!("<plaintext> a ", "<html><head></head><body><plaintext> a </plaintext></body></html>");
        document!("<plaintext a=1 >x", "<html><head></head><body><plaintext a=\"1\">x</plaintext></body></html>");
        document!("<template><plaintext>a</template>b", "<html><head><template><plaintext>a</template>b</plaintext></template></head><body></body></html>");
        document!("<xmp><plaintext>a</xmp>b", "<html><head></head><body><xmp><plaintext>a</xmp>b</body></html>");
        document!("<svg><plaintext>a<b>", "<html><head></head><body><svg><plaintext>a</plaintext></svg><b></b></body></html>");
        document!("<svg><desc><plaintext>a<b>", "<html><head></head><body><svg><desc><plaintext>a<b></plaintext></desc></svg></body></html>");
        document!("<math><mi><plaintext>a<b>", "<html><head></head><body><math><mi><plaintext>a<b></plaintext></mi></math></body></html>");
        document!("<td><plaintext>a", "<html><head></head><body><plaintext>a</plaintext></body></html>");
        document!("<colgroup><plaintext>a", "<html><head></head><body><plaintext>a</plaintext></body></html>");
        in_context!("<plaintext>a<b>c&d", "div", "<plaintext>a<b>c&d</plaintext>");
        inner_html_of!("template", "<plaintext>a<b>c&d", "<plaintext>a<b>c&d</plaintext>");
        in_context!("<plaintext>a<b>c&d", "select", "<plaintext>a<b>c&d</plaintext>");
        in_context!("<div><plaintext>x</div>y", "div", "<div><plaintext>x</div>y</plaintext></div>");
        inner_html_of!("template", "<div><plaintext>x</div>y", "<div><plaintext>x</div>y</plaintext></div>");
        in_context!("<div><plaintext>x</div>y", "select", "<div><plaintext>x</div>y</plaintext></div>");
        in_context!("<plaintext>", "div", "<plaintext></plaintext>");
        inner_html_of!("template", "<plaintext>", "<plaintext></plaintext>");
        in_context!("<plaintext>", "select", "<plaintext></plaintext>");
        in_context!("<plaintext>\0a", "div", "<plaintext>�a</plaintext>");
        inner_html_of!("template", "<plaintext>\0a", "<plaintext>�a</plaintext>");
        in_context!("<plaintext>\0a", "select", "<plaintext>�a</plaintext>");
        in_context!("<plaintext>a\0b", "div", "<plaintext>a�b</plaintext>");
        inner_html_of!("template", "<plaintext>a\0b", "<plaintext>a�b</plaintext>");
        in_context!("<plaintext>a\0b", "select", "<plaintext>a�b</plaintext>");
        in_context!("<plaintext> a ", "div", "<plaintext> a </plaintext>");
        inner_html_of!("template", "<plaintext> a ", "<plaintext> a </plaintext>");
        in_context!("<plaintext> a ", "select", "<plaintext> a </plaintext>");
        in_context!("<plaintext>a<!--c-->b", "div", "<plaintext>a<!--c-->b</plaintext>");
        inner_html_of!("template", "<plaintext>a<!--c-->b", "<plaintext>a<!--c-->b</plaintext>");
        in_context!("<plaintext>a<!--c-->b", "select", "<plaintext>a<!--c-->b</plaintext>");
        in_context!("<plaintext/>a<b>", "div", "<plaintext>a<b></plaintext>");
        inner_html_of!("template", "<plaintext/>a<b>", "<plaintext>a<b></plaintext>");
        in_context!("<plaintext/>a<b>", "select", "<plaintext>a<b></plaintext>");
        in_context!("<plaintext a=1 >x", "div", "<plaintext a=\"1\">x</plaintext>");
        inner_html_of!("template", "<plaintext a=1 >x", "<plaintext a=\"1\">x</plaintext>");
        in_context!("<plaintext a=1 >x", "select", "<plaintext a=\"1\">x</plaintext>");
        in_context!("<PLAINTEXT>a<B>", "div", "<plaintext>a<B></plaintext>");
        inner_html_of!("template", "<PLAINTEXT>a<B>", "<plaintext>a<B></plaintext>");
        in_context!("<PLAINTEXT>a<B>", "select", "<plaintext>a<B></plaintext>");
        in_context!("<div><plaintext>x</div>", "div", "<div><plaintext>x</div></plaintext></div>");
        inner_html_of!("template", "<div><plaintext>x</div>", "<div><plaintext>x</div></plaintext></div>");
        in_context!("<div><plaintext>x</div>", "select", "<div><plaintext>x</div></plaintext></div>");
        in_context!("<select><option><plaintext></select><p>B", "div", "<select><option><plaintext></select><p>B</plaintext></option></select>");
        inner_html_of!("template", "<select><option><plaintext></select><p>B", "<select><option><plaintext></select><p>B</plaintext></option></select>");
        in_context!("<select><option><plaintext></select><p>B", "select", "<option><plaintext></select><p>B</plaintext></option>");
        in_context!("<head></head><plaintext>a", "div", "<plaintext>a</plaintext>");
        inner_html_of!("template", "<head></head><plaintext>a", "<plaintext>a</plaintext>");
        in_context!("<head></head><plaintext>a", "select", "<plaintext>a</plaintext>");
        in_context!("<frameset><plaintext>a", "div", "<plaintext>a</plaintext>");
        inner_html_of!("template", "<frameset><plaintext>a", "<plaintext>a</plaintext>");
        in_context!("<frameset><plaintext>a", "select", "<plaintext>a</plaintext>");
        in_context!("<body><frameset><plaintext>a", "div", "<plaintext>a</plaintext>");
        inner_html_of!("template", "<body><frameset><plaintext>a", "<plaintext>a</plaintext>");
        in_context!("<body><frameset><plaintext>a", "select", "<plaintext>a</plaintext>");
        in_context!("<template><plaintext>a<b>", "div", "<template><plaintext>a<b></plaintext></template>");
        inner_html_of!("template", "<template><plaintext>a<b>", "<template><plaintext>a<b></plaintext></template>");
        in_context!("<template><plaintext>a<b>", "select", "<template><plaintext>a<b></plaintext></template>");
        in_context!("<template><plaintext>a</template>b", "div", "<template><plaintext>a</template>b</plaintext></template>");
        inner_html_of!("template", "<template><plaintext>a</template>b", "<template><plaintext>a</template>b</plaintext></template>");
        in_context!("<template><plaintext>a</template>b", "select", "<template><plaintext>a</template>b</plaintext></template>");
        in_context!("<head><plaintext>a", "div", "<plaintext>a</plaintext>");
        inner_html_of!("template", "<head><plaintext>a", "<plaintext>a</plaintext>");
        in_context!("<head><plaintext>a", "select", "<plaintext>a</plaintext>");
        in_context!("<textarea><plaintext>a</textarea>b", "div", "<textarea>&lt;plaintext&gt;a</textarea>b");
        inner_html_of!("template", "<textarea><plaintext>a</textarea>b", "<textarea>&lt;plaintext&gt;a</textarea>b");
        in_context!("<textarea><plaintext>a</textarea>b", "select", "<textarea>&lt;plaintext&gt;a</textarea>b");
        in_context!("<script><plaintext>a</script>b", "div", "<script><plaintext>a</script>b");
        inner_html_of!("template", "<script><plaintext>a</script>b", "<script><plaintext>a</script>b");
        in_context!("<script><plaintext>a</script>b", "select", "<script><plaintext>a</script>b");
        in_context!("<title><plaintext>a</title>b", "div", "<title>&lt;plaintext&gt;a</title>b");
        inner_html_of!("template", "<title><plaintext>a</title>b", "<title>&lt;plaintext&gt;a</title>b");
        in_context!("<title><plaintext>a</title>b", "select", "<title>&lt;plaintext&gt;a</title>b");
        in_context!("<style><plaintext>a</style>b", "div", "<style><plaintext>a</style>b");
        inner_html_of!("template", "<style><plaintext>a</style>b", "<style><plaintext>a</style>b");
        in_context!("<style><plaintext>a</style>b", "select", "<style><plaintext>a</style>b");
        in_context!("<noscript><plaintext>a</noscript>b", "div", "<noscript><plaintext>a</noscript>b");
        inner_html_of!("template", "<noscript><plaintext>a</noscript>b", "<noscript><plaintext>a</noscript>b</plaintext></noscript>");
        in_context!("<noscript><plaintext>a</noscript>b", "select", "<noscript><plaintext>a</noscript>b");
        in_context!("<xmp><plaintext>a</xmp>b", "div", "<xmp><plaintext>a</xmp>b");
        inner_html_of!("template", "<xmp><plaintext>a</xmp>b", "<xmp><plaintext>a</xmp>b");
        in_context!("<xmp><plaintext>a</xmp>b", "select", "<xmp><plaintext>a</xmp>b");
        in_context!("<svg><plaintext>a<b>", "div", "<svg><plaintext>a</plaintext></svg><b></b>");
        inner_html_of!("template", "<svg><plaintext>a<b>", "<svg><plaintext>a</plaintext></svg><b></b>");
        in_context!("<svg><plaintext>a<b>", "select", "<svg><plaintext>a</plaintext></svg><b></b>");
        in_context!("<svg><desc><plaintext>a<b>", "div", "<svg><desc><plaintext>a<b></plaintext></desc></svg>");
        inner_html_of!("template", "<svg><desc><plaintext>a<b>", "<svg><desc><plaintext>a<b></plaintext></desc></svg>");
        in_context!("<svg><desc><plaintext>a<b>", "select", "<svg><desc><plaintext>a<b></plaintext></desc></svg>");
        in_context!("<math><mi><plaintext>a<b>", "div", "<math><mi><plaintext>a<b></plaintext></mi></math>");
        inner_html_of!("template", "<math><mi><plaintext>a<b>", "<math><mi><plaintext>a<b></plaintext></mi></math>");
        in_context!("<math><mi><plaintext>a<b>", "select", "<math><mi><plaintext>a<b></plaintext></mi></math>");
        in_context!("<svg></svg><plaintext>a<b>", "div", "<svg></svg><plaintext>a<b></plaintext>");
        inner_html_of!("template", "<svg></svg><plaintext>a<b>", "<svg></svg><plaintext>a<b></plaintext>");
        in_context!("<svg></svg><plaintext>a<b>", "select", "<svg></svg><plaintext>a<b></plaintext>");
        in_context!("<option><plaintext>a</option>b", "div", "<option><plaintext>a</option>b</plaintext></option>");
        inner_html_of!("template", "<option><plaintext>a</option>b", "<option><plaintext>a</option>b</plaintext></option>");
        in_context!("<option><plaintext>a</option>b", "select", "<option><plaintext>a</option>b</plaintext></option>");
        in_context!("<p><plaintext>a</p>b", "div", "<p></p><plaintext>a</p>b</plaintext>");
        inner_html_of!("template", "<p><plaintext>a</p>b", "<p></p><plaintext>a</p>b</plaintext>");
        in_context!("<p><plaintext>a</p>b", "select", "<p></p><plaintext>a</p>b</plaintext>");
        in_context!("<td><plaintext>a", "div", "<plaintext>a</plaintext>");
        inner_html_of!("template", "<td><plaintext>a", "<td><plaintext>a</plaintext></td>");
        in_context!("<td><plaintext>a", "select", "<plaintext>a</plaintext>");
        in_context!("<colgroup><plaintext>a", "div", "<plaintext>a</plaintext>");
        inner_html_of!("template", "<colgroup><plaintext>a", "<colgroup></colgroup><plaintext>a</plaintext>");
        in_context!("<colgroup><plaintext>a", "select", "<plaintext>a</plaintext>");
        in_context!("<button><plaintext>a</button>b", "div", "<button><plaintext>a</button>b</plaintext></button>");
        inner_html_of!("template", "<button><plaintext>a</button>b", "<button><plaintext>a</button>b</plaintext></button>");
        in_context!("<button><plaintext>a</button>b", "select", "<button><plaintext>a</button>b</plaintext></button>");
        in_context!("<plaintext>\na", "div", "<plaintext>\na</plaintext>");
        inner_html_of!("template", "<plaintext>\na", "<plaintext>\na</plaintext>");
        in_context!("<plaintext>\na", "select", "<plaintext>\na</plaintext>");
        in_context!("<plaintext>&amp;", "div", "<plaintext>&amp;</plaintext>");
        inner_html_of!("template", "<plaintext>&amp;", "<plaintext>&amp;</plaintext>");
        in_context!("<plaintext>&amp;", "select", "<plaintext>&amp;</plaintext>");
        in_context!("<plaintext>a</plaintext>b", "div", "<plaintext>a</plaintext>b</plaintext>");
        inner_html_of!("template", "<plaintext>a</plaintext>b", "<plaintext>a</plaintext>b</plaintext>");
        in_context!("<plaintext>a</plaintext>b", "select", "<plaintext>a</plaintext>b</plaintext>");
        in_context!("<div></div><plaintext><div>x", "div", "<div></div><plaintext><div>x</plaintext>");
        inner_html_of!("template", "<div></div><plaintext><div>x", "<div></div><plaintext><div>x</plaintext>");
        in_context!("<div></div><plaintext><div>x", "select", "<div></div><plaintext><div>x</plaintext>");
        in_context!("<body><plaintext>a", "div", "<plaintext>a</plaintext>");
        inner_html_of!("template", "<body><plaintext>a", "<plaintext>a</plaintext>");
        in_context!("<body><plaintext>a", "select", "<plaintext>a</plaintext>");
        in_context!("<html><plaintext>a", "div", "<plaintext>a</plaintext>");
        inner_html_of!("template", "<html><plaintext>a", "<plaintext>a</plaintext>");
        in_context!("<html><plaintext>a", "select", "<plaintext>a</plaintext>");
        in_context!("</div><plaintext>a", "div", "<plaintext>a</plaintext>");
        inner_html_of!("template", "</div><plaintext>a", "<plaintext>a</plaintext>");
        in_context!("</div><plaintext>a", "select", "<plaintext>a</plaintext>");
        inner_html_of!("plaintext", "<b>x&amp;", "<b>x&amp;");
        inner_html_of!("xmp", "<b>x&amp;", "<b>x&amp;");
        inner_html_of!("style", "<b>x&amp;", "<b>x&amp;");
        inner_html_of!("noscript", "<b>x&amp;", "<b>x&amp;");
        inner_html_of!("iframe", "<b>x&amp;", "<b>x&amp;");
        inner_html_of!("noembed", "<b>x&amp;", "<b>x&amp;");
        inner_html_of!("noframes", "<b>x&amp;", "<b>x&amp;");
        inner_html_of!("script", "<b>x&amp;", "<b>x&amp;");
        inner_html_of!("textarea", "<b>x&amp;", "&lt;b&gt;x&amp;");
        inner_html_of!("title", "<b>x&amp;", "&lt;b&gt;x&amp;");
        inner_html_of!("plaintext", "a</plaintext>b", "a</plaintext>b");
        inner_html_of!("xmp", "a</xmp>b", "a</xmp>b");
        inner_html_of!("noscript", "a</noscript>b", "a</noscript>b");
        check!("<noscript><p>x</noscript>y", "<noscript><p>x</noscript>y");
        check!("<noscript><p>x", "<noscript><p>x</noscript>");
        check!("<noscript>a<b>c</noscript>d", "<noscript>a<b>c</noscript>d");
        check!("<noscript>&amp;</noscript>", "<noscript>&amp;</noscript>");
        check!("<noscript>\n</noscript>", "<noscript>\n</noscript>");
        check!("<noscript><script>a</script>b</noscript>c", "<noscript><script>a</script>b</noscript>c");
        check!("<noscript><style>a</noscript>b", "<noscript><style>a</noscript>b");
        check!("<select><option><noscript><p></noscript></select>", "<select><option><noscript><p></noscript></option></select>");
        check!("<template><noscript><p>x</noscript></template>y", "<template><noscript>&lt;p&gt;x</noscript></template>y");
        check!("<svg><noscript><p>x</noscript>y", "<svg><noscript></noscript></svg><p>xy</p>");
        check!("<svg><desc><noscript><p>x</noscript>y", "<svg><desc><noscript><p>x</noscript>y</desc></svg>");
        check!("<noscript></NOSCRIPT>x", "<noscript></noscript>x");
        check!("<noscript/>x</noscript>y", "<noscript>x</noscript>y");
        check!("<noscript>x</noscript >y", "<noscript>x</noscript>y");
        check!("<noscript>x</noscripty>z", "<noscript>x</noscripty>z</noscript>");
        check!("<noscript>x</noscript foo=y>z", "<noscript>x</noscript>z");
        check!("<noscript>a</noscript", "<noscript>a</noscript</noscript>");
        check!("<noscript", "");
        check!("<noscript a=", "");
        check!("<p><noscript>x</noscript>y", "<p><noscript>x</noscript>y</p>");
        check!("<noscript><div>x</div></noscript>", "<noscript><div>x</div></noscript>");
        check!("<noframes><noscript>a</noscript>b", "<noframes><noscript>a</noscript>b</noframes>");
        check!("<noscript><textarea>a</noscript>b", "<noscript><textarea>a</noscript>b");
        check!("<noscript>\0a</noscript>b", "<noscript>�a</noscript>b");
        check!("<noscript>a<!--c--></noscript>b", "<noscript>a<!--c--></noscript>b");
        check!("<noscript>a</noscript></noscript>b", "<noscript>a</noscript>b");
        check!("<button><noscript><p>x</noscript>y</button>", "<button><noscript><p>x</noscript>y</button>");
        check!("<table><td><noscript><p>x</noscript></table>", "<table><tbody><tr><td><noscript><p>x</noscript></td></tr></tbody></table>");
        check!("<select><div><noscript><p>x</noscript><option>A</select>", "<select><div><noscript><p>x</noscript><option>A</option></div></select>");
        check!("<head><noscript><link rel=stylesheet></noscript></head><p>y", "<noscript><link rel=stylesheet></noscript><p>y</p>");
        check!("<noscript><link rel=stylesheet></noscript><p>y", "<noscript><link rel=stylesheet></noscript><p>y</p>");
        check!("<noscript><link rel=stylesheet><p>y", "<noscript><link rel=stylesheet><p>y</noscript>");
        check!("<head><noscript><link rel=stylesheet></noscript>", "<noscript><link rel=stylesheet></noscript>");
        check!("<head><noscript><link rel=stylesheet>", "<noscript><link rel=stylesheet></noscript>");
        document!("<noscript><link rel=stylesheet></noscript><p>y", "<html><head><noscript><link rel=stylesheet></noscript></head><body><p>y</p></body></html>");
        document!("<noscript><link rel=stylesheet><p>y", "<html><head><noscript><link rel=stylesheet><p>y</noscript></head><body></body></html>");
        document!("<head><noscript><link rel=stylesheet></noscript>", "<html><head><noscript><link rel=stylesheet></noscript></head><body></body></html>");
        document!("<head><noscript><link rel=stylesheet>", "<html><head><noscript><link rel=stylesheet></noscript></head><body></body></html>");
        document!("<noscript><p>x</noscript>y", "<html><head><noscript><p>x</noscript></head><body>y</body></html>");
        document!("<noscript><p>x", "<html><head><noscript><p>x</noscript></head><body></body></html>");
        document!("<noscript>a<b>c</noscript>d", "<html><head><noscript>a<b>c</noscript></head><body>d</body></html>");
        in_context!("<noscript><p>x</noscript>y", "div", "<noscript><p>x</noscript>y");
        inner_html_of!("template", "<noscript><p>x</noscript>y", "<noscript><p>xy</p></noscript>");
        in_context!("<noscript><p>x</noscript>y", "select", "<noscript><p>x</noscript>y");
        in_context!("<noscript><p>x", "div", "<noscript><p>x</noscript>");
        inner_html_of!("template", "<noscript><p>x", "<noscript><p>x</p></noscript>");
        in_context!("<noscript><p>x", "select", "<noscript><p>x</noscript>");
        in_context!("<noscript>a<b>c</noscript>d", "div", "<noscript>a<b>c</noscript>d");
        in_context!("<noscript>a<b>c</noscript>d", "select", "<noscript>a<b>c</noscript>d");
        in_context!("<noscript>&amp;</noscript>", "div", "<noscript>&amp;</noscript>");
        inner_html_of!("template", "<noscript>&amp;</noscript>", "<noscript>&amp;</noscript>");
        in_context!("<noscript>&amp;</noscript>", "select", "<noscript>&amp;</noscript>");
        in_context!("<noscript>\n</noscript>", "div", "<noscript>\n</noscript>");
        inner_html_of!("template", "<noscript>\n</noscript>", "<noscript>\n</noscript>");
        in_context!("<noscript>\n</noscript>", "select", "<noscript>\n</noscript>");
        in_context!("<noscript><script>a</script>b</noscript>c", "div", "<noscript><script>a</script>b</noscript>c");
        inner_html_of!("template", "<noscript><script>a</script>b</noscript>c", "<noscript><script>a</script>b</noscript>c");
        in_context!("<noscript><script>a</script>b</noscript>c", "select", "<noscript><script>a</script>b</noscript>c");
        in_context!("<noscript><style>a</noscript>b", "div", "<noscript><style>a</noscript>b");
        inner_html_of!("template", "<noscript><style>a</noscript>b", "<noscript><style>a</noscript>b</style></noscript>");
        in_context!("<noscript><style>a</noscript>b", "select", "<noscript><style>a</noscript>b");
        in_context!("<select><option><noscript><p></noscript></select>", "div", "<select><option><noscript><p></noscript></option></select>");
        inner_html_of!("template", "<select><option><noscript><p></noscript></select>", "<select><option><noscript><p></p></noscript></option></select>");
        in_context!("<select><option><noscript><p></noscript></select>", "select", "<option><noscript><p></noscript></option>");
        in_context!("<template><noscript><p>x</noscript></template>y", "div", "<template><noscript>&lt;p&gt;x</noscript></template>y");
        inner_html_of!("template", "<template><noscript><p>x</noscript></template>y", "<template><noscript><p>x</p></noscript></template>y");
        in_context!("<template><noscript><p>x</noscript></template>y", "select", "<template><noscript>&lt;p&gt;x</noscript></template>y");
        in_context!("<svg><noscript><p>x</noscript>y", "div", "<svg><noscript></noscript></svg><p>xy</p>");
        inner_html_of!("template", "<svg><noscript><p>x</noscript>y", "<svg><noscript></noscript></svg><p>xy</p>");
        in_context!("<svg><noscript><p>x</noscript>y", "select", "<svg><noscript></noscript></svg><p>xy</p>");
        in_context!("<svg><desc><noscript><p>x</noscript>y", "div", "<svg><desc><noscript><p>x</noscript>y</desc></svg>");
        inner_html_of!("template", "<svg><desc><noscript><p>x</noscript>y", "<svg><desc><noscript><p>xy</p></noscript></desc></svg>");
        in_context!("<svg><desc><noscript><p>x</noscript>y", "select", "<svg><desc><noscript><p>x</noscript>y</desc></svg>");
        in_context!("<noscript></NOSCRIPT>x", "div", "<noscript></noscript>x");
        inner_html_of!("template", "<noscript></NOSCRIPT>x", "<noscript></noscript>x");
        in_context!("<noscript></NOSCRIPT>x", "select", "<noscript></noscript>x");
        in_context!("<noscript/>x</noscript>y", "div", "<noscript>x</noscript>y");
        inner_html_of!("template", "<noscript/>x</noscript>y", "<noscript>x</noscript>y");
        in_context!("<noscript/>x</noscript>y", "select", "<noscript>x</noscript>y");
        in_context!("<noscript>x</noscript >y", "div", "<noscript>x</noscript>y");
        inner_html_of!("template", "<noscript>x</noscript >y", "<noscript>x</noscript>y");
        in_context!("<noscript>x</noscript >y", "select", "<noscript>x</noscript>y");
        in_context!("<noscript>x</noscripty>z", "div", "<noscript>x</noscripty>z</noscript>");
        inner_html_of!("template", "<noscript>x</noscripty>z", "<noscript>xz</noscript>");
        in_context!("<noscript>x</noscripty>z", "select", "<noscript>x</noscripty>z</noscript>");
        in_context!("<noscript>x</noscript foo=y>z", "div", "<noscript>x</noscript>z");
        inner_html_of!("template", "<noscript>x</noscript foo=y>z", "<noscript>x</noscript>z");
        in_context!("<noscript>x</noscript foo=y>z", "select", "<noscript>x</noscript>z");
        in_context!("<noscript>a</noscript", "div", "<noscript>a</noscript</noscript>");
        inner_html_of!("template", "<noscript>a</noscript", "<noscript>a</noscript>");
        in_context!("<noscript>a</noscript", "select", "<noscript>a</noscript</noscript>");
        in_context!("<noscript", "div", "");
        inner_html_of!("template", "<noscript", "");
        in_context!("<noscript", "select", "");
        in_context!("<noscript a=", "div", "");
        inner_html_of!("template", "<noscript a=", "");
        in_context!("<noscript a=", "select", "");
        in_context!("<p><noscript>x</noscript>y", "div", "<p><noscript>x</noscript>y</p>");
        inner_html_of!("template", "<p><noscript>x</noscript>y", "<p><noscript>x</noscript>y</p>");
        in_context!("<p><noscript>x</noscript>y", "select", "<p><noscript>x</noscript>y</p>");
        in_context!("<noscript><div>x</div></noscript>", "div", "<noscript><div>x</div></noscript>");
        inner_html_of!("template", "<noscript><div>x</div></noscript>", "<noscript><div>x</div></noscript>");
        in_context!("<noscript><div>x</div></noscript>", "select", "<noscript><div>x</div></noscript>");
        in_context!("<noframes><noscript>a</noscript>b", "div", "<noframes><noscript>a</noscript>b</noframes>");
        inner_html_of!("template", "<noframes><noscript>a</noscript>b", "<noframes><noscript>a</noscript>b</noframes>");
        in_context!("<noframes><noscript>a</noscript>b", "select", "<noframes><noscript>a</noscript>b</noframes>");
        in_context!("<noscript><textarea>a</noscript>b", "div", "<noscript><textarea>a</noscript>b");
        inner_html_of!("template", "<noscript><textarea>a</noscript>b", "<noscript><textarea>a&lt;/noscript&gt;b</textarea></noscript>");
        in_context!("<noscript><textarea>a</noscript>b", "select", "<noscript><textarea>a</noscript>b");
        in_context!("<noscript>\0a</noscript>b", "div", "<noscript>�a</noscript>b");
        inner_html_of!("template", "<noscript>\0a</noscript>b", "<noscript>a</noscript>b");
        in_context!("<noscript>\0a</noscript>b", "select", "<noscript>�a</noscript>b");
        in_context!("<noscript>a<!--c--></noscript>b", "div", "<noscript>a<!--c--></noscript>b");
        inner_html_of!("template", "<noscript>a<!--c--></noscript>b", "<noscript>a<!--c--></noscript>b");
        in_context!("<noscript>a<!--c--></noscript>b", "select", "<noscript>a<!--c--></noscript>b");
        in_context!("<noscript>a</noscript></noscript>b", "div", "<noscript>a</noscript>b");
        inner_html_of!("template", "<noscript>a</noscript></noscript>b", "<noscript>a</noscript>b");
        in_context!("<noscript>a</noscript></noscript>b", "select", "<noscript>a</noscript>b");
        in_context!("<button><noscript><p>x</noscript>y</button>", "div", "<button><noscript><p>x</noscript>y</button>");
        inner_html_of!("template", "<button><noscript><p>x</noscript>y</button>", "<button><noscript><p>xy</p></noscript></button>");
        in_context!("<button><noscript><p>x</noscript>y</button>", "select", "<button><noscript><p>x</noscript>y</button>");
        in_context!("<table><td><noscript><p>x</noscript></table>", "div", "<table><tbody><tr><td><noscript><p>x</noscript></td></tr></tbody></table>");
        inner_html_of!("template", "<table><td><noscript><p>x</noscript></table>", "<table><tbody><tr><td><noscript><p>x</p></noscript></td></tr></tbody></table>");
        in_context!("<table><td><noscript><p>x</noscript></table>", "select", "<table><tbody><tr><td><noscript><p>x</noscript></td></tr></tbody></table>");
        in_context!("<select><div><noscript><p>x</noscript><option>A</select>", "div", "<select><div><noscript><p>x</noscript><option>A</option></div></select>");
        inner_html_of!("template", "<select><div><noscript><p>x</noscript><option>A</select>", "<select><div><noscript><p>x</p><option>A</option></noscript></div></select>");
        in_context!("<select><div><noscript><p>x</noscript><option>A</select>", "select", "<div><noscript><p>x</noscript><option>A</option></div>");
        in_context!("<head><noscript><link rel=stylesheet></noscript></head><p>y", "div", "<noscript><link rel=stylesheet></noscript><p>y</p>");
        inner_html_of!("template", "<head><noscript><link rel=stylesheet></noscript></head><p>y", "<noscript><link rel=\"stylesheet\"></noscript><p>y</p>");
        in_context!("<head><noscript><link rel=stylesheet></noscript></head><p>y", "select", "<noscript><link rel=stylesheet></noscript><p>y</p>");
        in_context!("<noscript><link rel=stylesheet></noscript><p>y", "div", "<noscript><link rel=stylesheet></noscript><p>y</p>");
        inner_html_of!("template", "<noscript><link rel=stylesheet></noscript><p>y", "<noscript><link rel=\"stylesheet\"></noscript><p>y</p>");
        in_context!("<noscript><link rel=stylesheet></noscript><p>y", "select", "<noscript><link rel=stylesheet></noscript><p>y</p>");
        in_context!("<noscript><link rel=stylesheet><p>y", "div", "<noscript><link rel=stylesheet><p>y</noscript>");
        inner_html_of!("template", "<noscript><link rel=stylesheet><p>y", "<noscript><link rel=\"stylesheet\"><p>y</p></noscript>");
        in_context!("<noscript><link rel=stylesheet><p>y", "select", "<noscript><link rel=stylesheet><p>y</noscript>");
        in_context!("<head><noscript><link rel=stylesheet></noscript>", "div", "<noscript><link rel=stylesheet></noscript>");
        inner_html_of!("template", "<head><noscript><link rel=stylesheet></noscript>", "<noscript><link rel=\"stylesheet\"></noscript>");
        in_context!("<head><noscript><link rel=stylesheet></noscript>", "select", "<noscript><link rel=stylesheet></noscript>");
        in_context!("<head><noscript><link rel=stylesheet>", "div", "<noscript><link rel=stylesheet></noscript>");
        inner_html_of!("template", "<head><noscript><link rel=stylesheet>", "<noscript><link rel=\"stylesheet\"></noscript>");
        in_context!("<head><noscript><link rel=stylesheet>", "select", "<noscript><link rel=stylesheet></noscript>");
        inner_html_of!("noscript", "<p>x&amp;", "<p>x&amp;");
        inner_html_of!("noscript", "<p>x</p>", "<p>x</p>");
        inner_html_of!("plaintext", "<p>x&amp;", "<p>x&amp;");
        inner_html_of!("plaintext", "<p>x</p>", "<p>x</p>");
        inner_html_of!("xmp", "<p>x&amp;", "<p>x&amp;");
        inner_html_of!("xmp", "<p>x</p>", "<p>x</p>");
        inner_html_of!("iframe", "<p>x&amp;", "<p>x&amp;");
        inner_html_of!("iframe", "a</iframe>b", "a</iframe>b");
        inner_html_of!("iframe", "<p>x</p>", "<p>x</p>");
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    #[test]
    fn codex12_list_items_p_closers_raw_text_eof_and_nul_follow_chrome_159() {
        // Chrome 159 (codex12f_159.py, codex12h_159.py, codex12i_159.py):
        // `center`, `dialog`, `summary`, `search`, `listing`, `xmp`,
        // `plaintext`, `li`, `dd` and `dt` close an open `p`; a raw text end
        // tag cut off at EOF stays in the text; a NUL is dropped in HTML
        // text, and is the replacement character in raw text, RCDATA and
        // attribute values.
        // Left out: 2 case(s) that need foster parenting (not modeled yet).
        // Left out: 4 case(s) that need reconstruction of formatting elements (not modeled yet).
        let mut failures = Vec::new();
        macro_rules! check {
            ($markup:expr, $doc:expr) => {
                let doc = parse_html(&format!("<!doctype html><body>{}", $markup));
                let actual = doc.inner_html(doc.body().unwrap());
                if actual != $doc {
                    failures.push(format!(
                        "{}\n  doc: {}\n   vs: {}", $markup, actual, $doc
                    ));
                }
            };
        }
        macro_rules! document {
            ($markup:expr, $expected:expr) => {
                let doc = parse_html(&format!("<!doctype html>{}", $markup));
                let html = doc.document_element().unwrap();
                let actual = doc.outer_html(html);
                if actual != $expected {
                    failures.push(format!("{} (document)\n  got: {}\n   vs: {}", $markup, actual, $expected));
                }
            };
        }
        macro_rules! in_context {
            ($markup:expr, $ctx:expr, $expected:expr) => {
                let context = FragmentContext {
                    namespace: Namespace::Html,
                    tag_name: $ctx,
                    attrs: &[],
                };
                let fragment = parse_fragment_with_context($markup, context);
                let actual = fragment.inner_html(fragment.root());
                if actual != $expected {
                    failures.push(format!("{} [{}]\n  got: {}\n   vs: {}", $markup, $ctx, actual, $expected));
                }
            };
        }
        macro_rules! inner_html_of {
            ($ctx:expr, $markup:expr, $expected:expr) => {
                let mut doc = Document::new();
                let el = doc.create_element($ctx, Namespace::Html, Vec::new());
                doc.set_inner_html(el, $markup);
                let actual = doc.inner_html(el);
                if actual != $expected {
                    failures.push(format!("{} [innerHTML of {}]\n  got: {}\n   vs: {}", $markup, $ctx, actual, $expected));
                }
            };
        }
        check!("<p>a<center>b", "<p>a</p><center>b</center>");
        check!("<p>a</p><p>b<center>c", "<p>a</p><p>b</p><center>c</center>");
        check!("<p>a<dialog>b", "<p>a</p><dialog>b</dialog>");
        check!("<p>a</p><p>b<dialog>c", "<p>a</p><p>b</p><dialog>c</dialog>");
        check!("<p>a<summary>b", "<p>a</p><summary>b</summary>");
        check!("<p>a</p><p>b<summary>c", "<p>a</p><p>b</p><summary>c</summary>");
        check!("<p>a<search>b", "<p>a</p><search>b</search>");
        check!("<p>a</p><p>b<search>c", "<p>a</p><p>b</p><search>c</search>");
        check!("<p>a<listing>b", "<p>a</p><listing>b</listing>");
        check!("<p>a</p><p>b<listing>c", "<p>a</p><p>b</p><listing>c</listing>");
        check!("<p>a<xmp>b", "<p>a</p><xmp>b</xmp>");
        check!("<p>a</p><p>b<xmp>c", "<p>a</p><p>b</p><xmp>c</xmp>");
        check!("<p>a<plaintext>b", "<p>a</p><plaintext>b</plaintext>");
        check!("<p>a</p><p>b<plaintext>c", "<p>a</p><p>b</p><plaintext>c</plaintext>");
        check!("<p>a<hr>b", "<p>a</p><hr>b");
        check!("<p>a</p><p>b<hr>c", "<p>a</p><p>b</p><hr>c");
        check!("<p>a<form>b", "<p>a</p><form>b</form>");
        check!("<p>a</p><p>b<form>c", "<p>a</p><p>b</p><form>c</form>");
        check!("<p>a<li>b", "<p>a</p><li>b</li>");
        check!("<p>a</p><p>b<li>c", "<p>a</p><p>b</p><li>c</li>");
        check!("<p>a<dd>b", "<p>a</p><dd>b</dd>");
        check!("<p>a</p><p>b<dd>c", "<p>a</p><p>b</p><dd>c</dd>");
        check!("<p>a<dt>b", "<p>a</p><dt>b</dt>");
        check!("<p>a</p><p>b<dt>c", "<p>a</p><p>b</p><dt>c</dt>");
        check!("<p>a<h1>b", "<p>a</p><h1>b</h1>");
        check!("<p>a</p><p>b<h1>c", "<p>a</p><p>b</p><h1>c</h1>");
        check!("<p>a<h6>b", "<p>a</p><h6>b</h6>");
        check!("<p>a</p><p>b<h6>c", "<p>a</p><p>b</p><h6>c</h6>");
        check!("<p>a<div>b", "<p>a</p><div>b</div>");
        check!("<p>a</p><p>b<div>c", "<p>a</p><p>b</p><div>c</div>");
        check!("<p>a<pre>b", "<p>a</p><pre>b</pre>");
        check!("<p>a</p><p>b<pre>c", "<p>a</p><p>b</p><pre>c</pre>");
        check!("<p>a<address>b", "<p>a</p><address>b</address>");
        check!("<p>a</p><p>b<address>c", "<p>a</p><p>b</p><address>c</address>");
        check!("<p>a<ul>b", "<p>a</p><ul>b</ul>");
        check!("<p>a</p><p>b<ul>c", "<p>a</p><p>b</p><ul>c</ul>");
        check!("<p>a<ol>b", "<p>a</p><ol>b</ol>");
        check!("<p>a</p><p>b<ol>c", "<p>a</p><p>b</p><ol>c</ol>");
        check!("<p>a<section>b", "<p>a</p><section>b</section>");
        check!("<p>a</p><p>b<section>c", "<p>a</p><p>b</p><section>c</section>");
        check!("<p>a<article>b", "<p>a</p><article>b</article>");
        check!("<p>a</p><p>b<article>c", "<p>a</p><p>b</p><article>c</article>");
        check!("<p>a<aside>b", "<p>a</p><aside>b</aside>");
        check!("<p>a</p><p>b<aside>c", "<p>a</p><p>b</p><aside>c</aside>");
        check!("<p>a<blockquote>b", "<p>a</p><blockquote>b</blockquote>");
        check!("<p>a</p><p>b<blockquote>c", "<p>a</p><p>b</p><blockquote>c</blockquote>");
        check!("<p>a<details>b", "<p>a</p><details>b</details>");
        check!("<p>a</p><p>b<details>c", "<p>a</p><p>b</p><details>c</details>");
        check!("<p>a<dir>b", "<p>a</p><dir>b</dir>");
        check!("<p>a</p><p>b<dir>c", "<p>a</p><p>b</p><dir>c</dir>");
        check!("<p>a<dl>b", "<p>a</p><dl>b</dl>");
        check!("<p>a</p><p>b<dl>c", "<p>a</p><p>b</p><dl>c</dl>");
        check!("<p>a<fieldset>b", "<p>a</p><fieldset>b</fieldset>");
        check!("<p>a</p><p>b<fieldset>c", "<p>a</p><p>b</p><fieldset>c</fieldset>");
        check!("<p>a<figcaption>b", "<p>a</p><figcaption>b</figcaption>");
        check!("<p>a</p><p>b<figcaption>c", "<p>a</p><p>b</p><figcaption>c</figcaption>");
        check!("<p>a<figure>b", "<p>a</p><figure>b</figure>");
        check!("<p>a</p><p>b<figure>c", "<p>a</p><p>b</p><figure>c</figure>");
        check!("<p>a<footer>b", "<p>a</p><footer>b</footer>");
        check!("<p>a</p><p>b<footer>c", "<p>a</p><p>b</p><footer>c</footer>");
        check!("<p>a<header>b", "<p>a</p><header>b</header>");
        check!("<p>a</p><p>b<header>c", "<p>a</p><p>b</p><header>c</header>");
        check!("<p>a<hgroup>b", "<p>a</p><hgroup>b</hgroup>");
        check!("<p>a</p><p>b<hgroup>c", "<p>a</p><p>b</p><hgroup>c</hgroup>");
        check!("<p>a<main>b", "<p>a</p><main>b</main>");
        check!("<p>a</p><p>b<main>c", "<p>a</p><p>b</p><main>c</main>");
        check!("<p>a<menu>b", "<p>a</p><menu>b</menu>");
        check!("<p>a</p><p>b<menu>c", "<p>a</p><p>b</p><menu>c</menu>");
        check!("<p>a<nav>b", "<p>a</p><nav>b</nav>");
        check!("<p>a</p><p>b<nav>c", "<p>a</p><p>b</p><nav>c</nav>");
        check!("<p>a<p>b", "<p>a</p><p>b</p>");
        check!("<p>a</p><p>b<p>c", "<p>a</p><p>b</p><p>c</p>");
        check!("<p>a<select>b", "<p>a<select>b</select></p>");
        check!("<p>a</p><p>b<select>c", "<p>a</p><p>b<select>c</select></p>");
        check!("<p>a<option>b", "<p>a<option>b</option></p>");
        check!("<p>a</p><p>b<option>c", "<p>a</p><p>b<option>c</option></p>");
        check!("<p>a<optgroup>b", "<p>a<optgroup>b</optgroup></p>");
        check!("<p>a</p><p>b<optgroup>c", "<p>a</p><p>b<optgroup>c</optgroup></p>");
        check!("<p>a<button>b", "<p>a<button>b</button></p>");
        check!("<p>a</p><p>b<button>c", "<p>a</p><p>b<button>c</button></p>");
        check!("<p>a<span>b", "<p>a<span>b</span></p>");
        check!("<p>a</p><p>b<span>c", "<p>a</p><p>b<span>c</span></p>");
        check!("<p>a<legend>b", "<p>a<legend>b</legend></p>");
        check!("<p>a</p><p>b<legend>c", "<p>a</p><p>b<legend>c</legend></p>");
        check!("<p>a<noscript>b", "<p>a<noscript>b</noscript></p>");
        check!("<p>a</p><p>b<noscript>c", "<p>a</p><p>b<noscript>c</noscript></p>");
        check!("<p>a<iframe>b", "<p>a<iframe>b</iframe></p>");
        check!("<p>a</p><p>b<iframe>c", "<p>a</p><p>b<iframe>c</iframe></p>");
        check!("<p>a<object>b", "<p>a<object>b</object></p>");
        check!("<p>a</p><p>b<object>c", "<p>a</p><p>b<object>c</object></p>");
        check!("<p>a<applet>b", "<p>a<applet>b</applet></p>");
        check!("<p>a</p><p>b<applet>c", "<p>a</p><p>b<applet>c</applet></p>");
        check!("<p>a<marquee>b", "<p>a<marquee>b</marquee></p>");
        check!("<p>a</p><p>b<marquee>c", "<p>a</p><p>b<marquee>c</marquee></p>");
        check!("<p>a<template>b", "<p>a<template>b</template></p>");
        check!("<p>a</p><p>b<template>c", "<p>a</p><p>b<template>c</template></p>");
        check!("<p>a<body>b", "<p>ab</p>");
        check!("<p>a</p><p>b<body>c", "<p>a</p><p>bc</p>");
        check!("<p>a<html>b", "<p>ab</p>");
        check!("<p>a</p><p>b<html>c", "<p>a</p><p>bc</p>");
        check!("<p>a<head>b", "<p>ab</p>");
        check!("<p>a</p><p>b<head>c", "<p>a</p><p>bc</p>");
        check!("<p>a<base>b", "<p>a<base>b</p>");
        check!("<p>a</p><p>b<base>c", "<p>a</p><p>b<base>c</p>");
        check!("<p>a<link>b", "<p>a<link>b</p>");
        check!("<p>a</p><p>b<link>c", "<p>a</p><p>b<link>c</p>");
        check!("<p>a<meta>b", "<p>a<meta>b</p>");
        check!("<p>a</p><p>b<meta>c", "<p>a</p><p>b<meta>c</p>");
        check!("<button><p>a<select>b</button>", "<button><p>a<select>b</select></p></button>");
        check!("<p><button><p>a<select>b", "<p><button><p>a<select>b</select></p></button></p>");
        check!("<button><p>a<option>b</button>", "<button><p>a<option>b</option></p></button>");
        check!("<p><button><p>a<option>b", "<p><button><p>a<option>b</option></p></button></p>");
        check!("<button><p>a<optgroup>b</button>", "<button><p>a<optgroup>b</optgroup></p></button>");
        check!("<p><button><p>a<optgroup>b", "<p><button><p>a<optgroup>b</optgroup></p></button></p>");
        check!("<button><p>a<input>b</button>", "<button><p>a<input>b</p></button>");
        check!("<p><button><p>a<input>b", "<p><button><p>a<input>b</p></button></p>");
        check!("<button><p>a<hr>b</button>", "<button><p>a</p><hr>b</button>");
        check!("<p><button><p>a<hr>b", "<p><button><p>a</p><hr>b</button></p>");
        check!("<button><p>a<keygen>b</button>", "<button><p>a<keygen>b</p></button>");
        check!("<p><button><p>a<keygen>b", "<p><button><p>a<keygen>b</p></button></p>");
        check!("<button><p>a<textarea>b</button>", "<button><p>a<textarea>b&lt;/button&gt;</textarea></p></button>");
        check!("<p><button><p>a<textarea>b", "<p><button><p>a<textarea>b</textarea></p></button></p>");
        check!("<button><p>a<li>b</button>", "<button><p>a</p><li>b</li></button>");
        check!("<p><button><p>a<li>b", "<p><button><p>a</p><li>b</li></button></p>");
        check!("<button><p>a<xmp>b</button>", "<button><p>a</p><xmp>b</button></xmp></button>");
        check!("<p><button><p>a<xmp>b", "<p><button><p>a</p><xmp>b</xmp></button></p>");
        check!("<select><optgroup>A<optgroup>B</select>", "<select><optgroup>A</optgroup><optgroup>B</optgroup></select>");
        check!("<select><option>A<optgroup>B</select>", "<select><option>A</option><optgroup>B</optgroup></select>");
        check!("<select><optgroup>A<option>B<optgroup>C</select>", "<select><optgroup>A<option>B</option></optgroup><optgroup>C</optgroup></select>");
        check!("<select><optgroup>A<hr>B</select>", "<select><optgroup>A</optgroup><hr>B</select>");
        check!("<select><hr>A<hr>B</select>", "<select><hr>A<hr>B</select>");
        check!("<select><p>a<hr>b</select>", "<select><p>a</p><hr>b</select>");
        check!("<select><p>a<p>b<optgroup>c</select>", "<select><p>a</p><p>b</p><optgroup>c</optgroup></select>");
        check!("<select><li>a<option>b</select>", "<select><li>a</li><option>b</option></select>");
        check!("<select><li>a<optgroup>b</select>", "<select><li>a</li><optgroup>b</optgroup></select>");
        check!("<select><dd>a<option>b</select>", "<select><dd>a</dd><option>b</option></select>");
        check!("<select><rt>a<option>b</select>", "<select><rt>a</rt><option>b</option></select>");
        check!("<select><ruby>a<option>b</select>", "<select><ruby>a<option>b</option></ruby></select>");
        check!("<select><b>a<option>b</select>", "<select><b>a<option>b</option></b></select>");
        check!("<select><p>a<input>b</select>", "<select><p>a</p></select><input>b");
        check!("<select><li>a<input>b</select>", "<select><li>a</li></select><input>b");
        check!("<select><option>a<input>b</select>", "<select><option>a</option></select><input>b");
        check!("<select><optgroup>a<input>b</select>", "<select><optgroup>a</optgroup></select><input>b");
        check!("<select><li>a<select>b</select>", "<select><li>a</li></select>b");
        check!("<select><div><li>a<select>b</select>", "<select><div><li>a</li></div></select>b");
        check!("<select><div><li>a<input>b</select>", "<select><div><li>a</li></div></select><input>b");
        check!("<select><p>a<select>b</select>", "<select><p>a</p></select>b");
        check!("<select><p>a</select>b", "<select><p>a</p></select>b");
        check!("<p><select><option>a</select>b", "<p><select><option>a</option></select>b</p>");
        check!("<p><select><option>a</select></p>b", "<p><select><option>a</option></select></p>b");
        check!("<select><option>a</p>b</select>", "<select><option>a<p></p>b</option></select>");
        check!("<select><option>a<p>b</p>c</select>", "<select><option>a<p>b</p>c</option></select>");
        check!("<select><p><option>a</p></select>", "<select><p></p><option>a<p></p></option></select>");
        check!("<select><p><option>a</select>", "<select><p></p><option>a</option></select>");
        check!("<select><p>x</select>y", "<select><p>x</p></select>y");
        check!("<select><p>x</p>y", "<select><p>x</p>y</select>");
        in_context!("<select><optgroup>A<optgroup>B</select>", "div", "<select><optgroup>A</optgroup><optgroup>B</optgroup></select>");
        inner_html_of!("template", "<select><optgroup>A<optgroup>B</select>", "<select><optgroup>A</optgroup><optgroup>B</optgroup></select>");
        in_context!("<select><optgroup>A<optgroup>B</select>", "select", "<optgroup>A<optgroup>B</optgroup></optgroup>");
        in_context!("<select><option>A<optgroup>B</select>", "div", "<select><option>A</option><optgroup>B</optgroup></select>");
        inner_html_of!("template", "<select><option>A<optgroup>B</select>", "<select><option>A</option><optgroup>B</optgroup></select>");
        in_context!("<select><option>A<optgroup>B</select>", "select", "<option>A</option><optgroup>B</optgroup>");
        in_context!("<select><optgroup>A<option>B<optgroup>C</select>", "div", "<select><optgroup>A<option>B</option></optgroup><optgroup>C</optgroup></select>");
        inner_html_of!("template", "<select><optgroup>A<option>B<optgroup>C</select>", "<select><optgroup>A<option>B</option></optgroup><optgroup>C</optgroup></select>");
        in_context!("<select><optgroup>A<option>B<optgroup>C</select>", "select", "<optgroup>A<option>B</option><optgroup>C</optgroup></optgroup>");
        in_context!("<select><optgroup>A<hr>B</select>", "div", "<select><optgroup>A</optgroup><hr>B</select>");
        inner_html_of!("template", "<select><optgroup>A<hr>B</select>", "<select><optgroup>A</optgroup><hr>B</select>");
        in_context!("<select><optgroup>A<hr>B</select>", "select", "<optgroup>A<hr>B</optgroup>");
        in_context!("<select><hr>A<hr>B</select>", "div", "<select><hr>A<hr>B</select>");
        inner_html_of!("template", "<select><hr>A<hr>B</select>", "<select><hr>A<hr>B</select>");
        in_context!("<select><hr>A<hr>B</select>", "select", "<hr>A<hr>B");
        in_context!("<select><p>a<hr>b</select>", "div", "<select><p>a</p><hr>b</select>");
        inner_html_of!("template", "<select><p>a<hr>b</select>", "<select><p>a</p><hr>b</select>");
        in_context!("<select><p>a<hr>b</select>", "select", "<p>a</p><hr>b");
        in_context!("<select><p>a<p>b<optgroup>c</select>", "div", "<select><p>a</p><p>b</p><optgroup>c</optgroup></select>");
        inner_html_of!("template", "<select><p>a<p>b<optgroup>c</select>", "<select><p>a</p><p>b</p><optgroup>c</optgroup></select>");
        in_context!("<select><p>a<p>b<optgroup>c</select>", "select", "<p>a</p><p>b<optgroup>c</optgroup></p>");
        in_context!("<select><li>a<option>b</select>", "div", "<select><li>a</li><option>b</option></select>");
        inner_html_of!("template", "<select><li>a<option>b</select>", "<select><li>a</li><option>b</option></select>");
        in_context!("<select><li>a<option>b</select>", "select", "<li>a<option>b</option></li>");
        in_context!("<select><li>a<optgroup>b</select>", "div", "<select><li>a</li><optgroup>b</optgroup></select>");
        inner_html_of!("template", "<select><li>a<optgroup>b</select>", "<select><li>a</li><optgroup>b</optgroup></select>");
        in_context!("<select><li>a<optgroup>b</select>", "select", "<li>a<optgroup>b</optgroup></li>");
        in_context!("<select><dd>a<option>b</select>", "div", "<select><dd>a</dd><option>b</option></select>");
        inner_html_of!("template", "<select><dd>a<option>b</select>", "<select><dd>a</dd><option>b</option></select>");
        in_context!("<select><dd>a<option>b</select>", "select", "<dd>a<option>b</option></dd>");
        in_context!("<select><rt>a<option>b</select>", "div", "<select><rt>a</rt><option>b</option></select>");
        inner_html_of!("template", "<select><rt>a<option>b</select>", "<select><rt>a</rt><option>b</option></select>");
        in_context!("<select><rt>a<option>b</select>", "select", "<rt>a<option>b</option></rt>");
        in_context!("<select><ruby>a<option>b</select>", "div", "<select><ruby>a<option>b</option></ruby></select>");
        inner_html_of!("template", "<select><ruby>a<option>b</select>", "<select><ruby>a<option>b</option></ruby></select>");
        in_context!("<select><ruby>a<option>b</select>", "select", "<ruby>a<option>b</option></ruby>");
        in_context!("<select><b>a<option>b</select>", "div", "<select><b>a<option>b</option></b></select>");
        inner_html_of!("template", "<select><b>a<option>b</select>", "<select><b>a<option>b</option></b></select>");
        in_context!("<select><b>a<option>b</select>", "select", "<b>a<option>b</option></b>");
        in_context!("<select><p>a<input>b</select>", "div", "<select><p>a</p></select><input>b");
        inner_html_of!("template", "<select><p>a<input>b</select>", "<select><p>a</p></select><input>b");
        in_context!("<select><p>a<input>b</select>", "select", "<p>a<input>b</p>");
        in_context!("<select><li>a<input>b</select>", "div", "<select><li>a</li></select><input>b");
        inner_html_of!("template", "<select><li>a<input>b</select>", "<select><li>a</li></select><input>b");
        in_context!("<select><li>a<input>b</select>", "select", "<li>a<input>b</li>");
        in_context!("<select><option>a<input>b</select>", "div", "<select><option>a</option></select><input>b");
        inner_html_of!("template", "<select><option>a<input>b</select>", "<select><option>a</option></select><input>b");
        in_context!("<select><option>a<input>b</select>", "select", "<option>a<input>b</option>");
        in_context!("<select><optgroup>a<input>b</select>", "div", "<select><optgroup>a</optgroup></select><input>b");
        inner_html_of!("template", "<select><optgroup>a<input>b</select>", "<select><optgroup>a</optgroup></select><input>b");
        in_context!("<select><optgroup>a<input>b</select>", "select", "<optgroup>a<input>b</optgroup>");
        in_context!("<select><li>a<select>b</select>", "div", "<select><li>a</li></select>b");
        inner_html_of!("template", "<select><li>a<select>b</select>", "<select><li>a</li></select>b");
        in_context!("<select><li>a<select>b</select>", "select", "<li>ab</li>");
        in_context!("<select><div><li>a<select>b</select>", "div", "<select><div><li>a</li></div></select>b");
        inner_html_of!("template", "<select><div><li>a<select>b</select>", "<select><div><li>a</li></div></select>b");
        in_context!("<select><div><li>a<select>b</select>", "select", "<div><li>ab</li></div>");
        in_context!("<select><div><li>a<input>b</select>", "div", "<select><div><li>a</li></div></select><input>b");
        inner_html_of!("template", "<select><div><li>a<input>b</select>", "<select><div><li>a</li></div></select><input>b");
        in_context!("<select><div><li>a<input>b</select>", "select", "<div><li>a<input>b</li></div>");
        in_context!("<select><p>a<select>b</select>", "div", "<select><p>a</p></select>b");
        inner_html_of!("template", "<select><p>a<select>b</select>", "<select><p>a</p></select>b");
        in_context!("<select><p>a<select>b</select>", "select", "<p>ab</p>");
        in_context!("<select><p>a</select>b", "div", "<select><p>a</p></select>b");
        inner_html_of!("template", "<select><p>a</select>b", "<select><p>a</p></select>b");
        in_context!("<select><p>a</select>b", "select", "<p>ab</p>");
        in_context!("<p><select><option>a</select>b", "div", "<p><select><option>a</option></select>b</p>");
        inner_html_of!("template", "<p><select><option>a</select>b", "<p><select><option>a</option></select>b</p>");
        in_context!("<p><select><option>a</select>b", "select", "<p><option>ab</option></p>");
        in_context!("<p><select><option>a</select></p>b", "div", "<p><select><option>a</option></select></p>b");
        inner_html_of!("template", "<p><select><option>a</select></p>b", "<p><select><option>a</option></select></p>b");
        in_context!("<p><select><option>a</select></p>b", "select", "<p><option>a</option></p>b");
        in_context!("<select><option>a</p>b</select>", "div", "<select><option>a<p></p>b</option></select>");
        inner_html_of!("template", "<select><option>a</p>b</select>", "<select><option>a<p></p>b</option></select>");
        in_context!("<select><option>a</p>b</select>", "select", "<option>a<p></p>b</option>");
        in_context!("<select><option>a<p>b</p>c</select>", "div", "<select><option>a<p>b</p>c</option></select>");
        inner_html_of!("template", "<select><option>a<p>b</p>c</select>", "<select><option>a<p>b</p>c</option></select>");
        in_context!("<select><option>a<p>b</p>c</select>", "select", "<option>a<p>b</p>c</option>");
        in_context!("<select><p><option>a</p></select>", "div", "<select><p></p><option>a<p></p></option></select>");
        inner_html_of!("template", "<select><p><option>a</p></select>", "<select><p></p><option>a<p></p></option></select>");
        in_context!("<select><p><option>a</p></select>", "select", "<p><option>a</option></p>");
        in_context!("<select><p><option>a</select>", "div", "<select><p></p><option>a</option></select>");
        inner_html_of!("template", "<select><p><option>a</select>", "<select><p></p><option>a</option></select>");
        in_context!("<select><p><option>a</select>", "select", "<p><option>a</option></p>");
        in_context!("<select><p>x</select>y", "div", "<select><p>x</p></select>y");
        inner_html_of!("template", "<select><p>x</select>y", "<select><p>x</p></select>y");
        in_context!("<select><p>x</select>y", "select", "<p>xy</p>");
        in_context!("<select><p>x</p>y", "div", "<select><p>x</p>y</select>");
        inner_html_of!("template", "<select><p>x</p>y", "<select><p>x</p>y</select>");
        in_context!("<select><p>x</p>y", "select", "<p>x</p>y");
        document!("<frameset><plaintext>a", "<html><head></head><frameset></frameset></html>");
        document!("<frameset><frame src=a><plaintext>a", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<frameset></frameset><plaintext>a", "<html><head></head><frameset></frameset></html>");
        document!("<head></head><plaintext>a", "<html><head></head><body><plaintext>a</plaintext></body></html>");
        document!("<head></head><body><plaintext>a", "<html><head></head><body><plaintext>a</plaintext></body></html>");
        document!("<head></head><p>a<plaintext>b", "<html><head></head><body><p>a</p><plaintext>b</plaintext></body></html>");
        document!("<template><plaintext>a", "<html><head><template><plaintext>a</plaintext></template></head><body></body></html>");
        check!("<dt>a<dd>b", "<dt>a</dt><dd>b</dd>");
        check!("<dd>a<dt>b", "<dd>a</dd><dt>b</dt>");
        check!("<li>a<dd>b", "<li>a<dd>b</dd></li>");
        check!("<dd>a<li>b", "<dd>a<li>b</li></dd>");
        check!("<ul><li>a<li>b", "<ul><li>a</li><li>b</li></ul>");
        check!("<dl><dt>a<dt>b</dl>", "<dl><dt>a</dt><dt>b</dt></dl>");
        check!("<dl><dd>a<dd>b</dl>", "<dl><dd>a</dd><dd>b</dd></dl>");
        check!("<li>a<p>b<li>c", "<li>a<p>b</p></li><li>c</li>");
        check!("<p><li>a<li>b", "<p></p><li>a</li><li>b</li>");
        check!("<button><li>a<li>b</button>", "<button><li>a</li><li>b</li></button>");
        check!("<li><p>a<dd>b", "<li><p>a</p><dd>b</dd></li>");
        check!("<address><li>a<li>b", "<address><li>a</li><li>b</li></address>");
        check!("<div><li>a<li>b", "<div><li>a</li><li>b</li></div>");
        check!("<p><address><li>a<li>b", "<p></p><address><li>a</li><li>b</li></address>");
        check!("<li>a<address>b", "<li>a<address>b</address></li>");
        check!("<li><address>a<li>b", "<li><address>a</address></li><li>b</li>");
        check!("<li><div>a<li>b", "<li><div>a</div></li><li>b</li>");
        check!("<li><p>a<li>b", "<li><p>a</p></li><li>b</li>");
        check!("<li><button>a<li>b", "<li><button>a<li>b</li></button></li>");
        check!("<li><span>a<li>b", "<li><span>a</span></li><li>b</li>");
        check!("<li><object>a<li>b", "<li><object>a<li>b</li></object></li>");
        check!("<select><li>a<li>b", "<select><li>a</li><li>b</li></select>");
        check!("<select><option><li>a<li>b</select>", "<select><option><li>a</li><li>b</li></option></select>");
        check!("<dl><p>a<dt>b", "<dl><p>a</p><dt>b</dt></dl>");
        check!("<dl><dt><p>a<dd>b", "<dl><dt><p>a</p></dt><dd>b</dd></dl>");
        check!("<dl><dt>a<p><dd>b", "<dl><dt>a<p></p></dt><dd>b</dd></dl>");
        check!("<p><li>a<p>b", "<p></p><li>a<p>b</p></li>");
        check!("<p><dl><dt>a", "<p></p><dl><dt>a</dt></dl>");
        check!("<script>a</script", "<script>a</script</script>");
        check!("<style>a</style", "<style>a</style</style>");
        check!("<textarea>a</textarea", "<textarea>a&lt;/textarea</textarea>");
        check!("<title>a</title", "<title>a&lt;/title</title>");
        check!("<xmp>a</xmp", "<xmp>a</xmp</xmp>");
        check!("<iframe>a</iframe", "<iframe>a</iframe</iframe>");
        check!("<noembed>a</noembed", "<noembed>a</noembed</noembed>");
        check!("<noframes>a</noframes", "<noframes>a</noframes</noframes>");
        check!("<div>a</div", "<div>a</div>");
        check!("<script>a</script foo", "<script>a</script>");
        check!("<script>a</script/", "<script>a</script>");
        check!("<script>a</script x", "<script>a</script>");
        check!("<script>a</scrip>", "<script>a</scrip></script>");
        check!("<script>a</scriptb>b", "<script>a</scriptb>b</script>");
        check!("<script>a</script\n", "<script>a</script>");
        check!("<script>a</script	", "<script>a</script>");
        check!("<script>a</script ", "<script>a</script>");
        check!("<script>a</sCrIpT", "<script>a</sCrIpT</script>");
        check!("<script>a</script foo=\"bar", "<script>a</script>");
        check!("<script>a</", "<script>a</</script>");
        in_context!("<dt>a<dd>b", "div", "<dt>a</dt><dd>b</dd>");
        inner_html_of!("template", "<dt>a<dd>b", "<dt>a</dt><dd>b</dd>");
        in_context!("<dt>a<dd>b", "select", "<dt>a</dt><dd>b</dd>");
        in_context!("<dd>a<dt>b", "div", "<dd>a</dd><dt>b</dt>");
        inner_html_of!("template", "<dd>a<dt>b", "<dd>a</dd><dt>b</dt>");
        in_context!("<dd>a<dt>b", "select", "<dd>a</dd><dt>b</dt>");
        in_context!("<li>a<dd>b", "div", "<li>a<dd>b</dd></li>");
        inner_html_of!("template", "<li>a<dd>b", "<li>a<dd>b</dd></li>");
        in_context!("<li>a<dd>b", "select", "<li>a<dd>b</dd></li>");
        in_context!("<dd>a<li>b", "div", "<dd>a<li>b</li></dd>");
        inner_html_of!("template", "<dd>a<li>b", "<dd>a<li>b</li></dd>");
        in_context!("<dd>a<li>b", "select", "<dd>a<li>b</li></dd>");
        in_context!("<ul><li>a<li>b", "div", "<ul><li>a</li><li>b</li></ul>");
        inner_html_of!("template", "<ul><li>a<li>b", "<ul><li>a</li><li>b</li></ul>");
        in_context!("<ul><li>a<li>b", "select", "<ul><li>a</li><li>b</li></ul>");
        in_context!("<dl><dt>a<dt>b</dl>", "div", "<dl><dt>a</dt><dt>b</dt></dl>");
        inner_html_of!("template", "<dl><dt>a<dt>b</dl>", "<dl><dt>a</dt><dt>b</dt></dl>");
        in_context!("<dl><dt>a<dt>b</dl>", "select", "<dl><dt>a</dt><dt>b</dt></dl>");
        in_context!("<dl><dd>a<dd>b</dl>", "div", "<dl><dd>a</dd><dd>b</dd></dl>");
        inner_html_of!("template", "<dl><dd>a<dd>b</dl>", "<dl><dd>a</dd><dd>b</dd></dl>");
        in_context!("<dl><dd>a<dd>b</dl>", "select", "<dl><dd>a</dd><dd>b</dd></dl>");
        in_context!("<li>a<p>b<li>c", "div", "<li>a<p>b</p></li><li>c</li>");
        inner_html_of!("template", "<li>a<p>b<li>c", "<li>a<p>b</p></li><li>c</li>");
        in_context!("<li>a<p>b<li>c", "select", "<li>a<p>b</p></li><li>c</li>");
        in_context!("<p><li>a<li>b", "div", "<p></p><li>a</li><li>b</li>");
        inner_html_of!("template", "<p><li>a<li>b", "<p></p><li>a</li><li>b</li>");
        in_context!("<p><li>a<li>b", "select", "<p></p><li>a</li><li>b</li>");
        in_context!("<button><li>a<li>b</button>", "div", "<button><li>a</li><li>b</li></button>");
        inner_html_of!("template", "<button><li>a<li>b</button>", "<button><li>a</li><li>b</li></button>");
        in_context!("<button><li>a<li>b</button>", "select", "<button><li>a</li><li>b</li></button>");
        in_context!("<li><p>a<dd>b", "div", "<li><p>a</p><dd>b</dd></li>");
        inner_html_of!("template", "<li><p>a<dd>b", "<li><p>a</p><dd>b</dd></li>");
        in_context!("<li><p>a<dd>b", "select", "<li><p>a</p><dd>b</dd></li>");
        in_context!("<address><li>a<li>b", "div", "<address><li>a</li><li>b</li></address>");
        inner_html_of!("template", "<address><li>a<li>b", "<address><li>a</li><li>b</li></address>");
        in_context!("<address><li>a<li>b", "select", "<address><li>a</li><li>b</li></address>");
        in_context!("<div><li>a<li>b", "div", "<div><li>a</li><li>b</li></div>");
        inner_html_of!("template", "<div><li>a<li>b", "<div><li>a</li><li>b</li></div>");
        in_context!("<div><li>a<li>b", "select", "<div><li>a</li><li>b</li></div>");
        in_context!("<p><address><li>a<li>b", "div", "<p></p><address><li>a</li><li>b</li></address>");
        inner_html_of!("template", "<p><address><li>a<li>b", "<p></p><address><li>a</li><li>b</li></address>");
        in_context!("<p><address><li>a<li>b", "select", "<p></p><address><li>a</li><li>b</li></address>");
        in_context!("<p>a<address>b", "div", "<p>a</p><address>b</address>");
        inner_html_of!("template", "<p>a<address>b", "<p>a</p><address>b</address>");
        in_context!("<p>a<address>b", "select", "<p>a</p><address>b</address>");
        in_context!("<li>a<address>b", "div", "<li>a<address>b</address></li>");
        inner_html_of!("template", "<li>a<address>b", "<li>a<address>b</address></li>");
        in_context!("<li>a<address>b", "select", "<li>a<address>b</address></li>");
        in_context!("<li><address>a<li>b", "div", "<li><address>a</address></li><li>b</li>");
        inner_html_of!("template", "<li><address>a<li>b", "<li><address>a</address></li><li>b</li>");
        in_context!("<li><address>a<li>b", "select", "<li><address>a</address></li><li>b</li>");
        in_context!("<li><div>a<li>b", "div", "<li><div>a</div></li><li>b</li>");
        inner_html_of!("template", "<li><div>a<li>b", "<li><div>a</div></li><li>b</li>");
        in_context!("<li><div>a<li>b", "select", "<li><div>a</div></li><li>b</li>");
        in_context!("<li><p>a<li>b", "div", "<li><p>a</p></li><li>b</li>");
        inner_html_of!("template", "<li><p>a<li>b", "<li><p>a</p></li><li>b</li>");
        in_context!("<li><p>a<li>b", "select", "<li><p>a</p></li><li>b</li>");
        in_context!("<li><button>a<li>b", "div", "<li><button>a<li>b</li></button></li>");
        inner_html_of!("template", "<li><button>a<li>b", "<li><button>a<li>b</li></button></li>");
        in_context!("<li><button>a<li>b", "select", "<li><button>a<li>b</li></button></li>");
        in_context!("<li><span>a<li>b", "div", "<li><span>a</span></li><li>b</li>");
        inner_html_of!("template", "<li><span>a<li>b", "<li><span>a</span></li><li>b</li>");
        in_context!("<li><span>a<li>b", "select", "<li><span>a</span></li><li>b</li>");
        in_context!("<li><object>a<li>b", "div", "<li><object>a<li>b</li></object></li>");
        inner_html_of!("template", "<li><object>a<li>b", "<li><object>a<li>b</li></object></li>");
        in_context!("<li><object>a<li>b", "select", "<li><object>a<li>b</li></object></li>");
        in_context!("<select><li>a<li>b", "div", "<select><li>a</li><li>b</li></select>");
        inner_html_of!("template", "<select><li>a<li>b", "<select><li>a</li><li>b</li></select>");
        in_context!("<select><li>a<li>b", "select", "<li>a</li><li>b</li>");
        in_context!("<select><option><li>a<li>b</select>", "div", "<select><option><li>a</li><li>b</li></option></select>");
        inner_html_of!("template", "<select><option><li>a<li>b</select>", "<select><option><li>a</li><li>b</li></option></select>");
        in_context!("<select><option><li>a<li>b</select>", "select", "<option><li>a</li><li>b</li></option>");
        in_context!("<dl><p>a<dt>b", "div", "<dl><p>a</p><dt>b</dt></dl>");
        inner_html_of!("template", "<dl><p>a<dt>b", "<dl><p>a</p><dt>b</dt></dl>");
        in_context!("<dl><p>a<dt>b", "select", "<dl><p>a</p><dt>b</dt></dl>");
        in_context!("<dl><dt><p>a<dd>b", "div", "<dl><dt><p>a</p></dt><dd>b</dd></dl>");
        inner_html_of!("template", "<dl><dt><p>a<dd>b", "<dl><dt><p>a</p></dt><dd>b</dd></dl>");
        in_context!("<dl><dt><p>a<dd>b", "select", "<dl><dt><p>a</p></dt><dd>b</dd></dl>");
        in_context!("<dl><dt>a<p><dd>b", "div", "<dl><dt>a<p></p></dt><dd>b</dd></dl>");
        inner_html_of!("template", "<dl><dt>a<p><dd>b", "<dl><dt>a<p></p></dt><dd>b</dd></dl>");
        in_context!("<dl><dt>a<p><dd>b", "select", "<dl><dt>a<p></p></dt><dd>b</dd></dl>");
        in_context!("<p><li>a<p>b", "div", "<p></p><li>a<p>b</p></li>");
        inner_html_of!("template", "<p><li>a<p>b", "<p></p><li>a<p>b</p></li>");
        in_context!("<p><li>a<p>b", "select", "<p></p><li>a<p>b</p></li>");
        in_context!("<p>a<dt>b", "div", "<p>a</p><dt>b</dt>");
        inner_html_of!("template", "<p>a<dt>b", "<p>a</p><dt>b</dt>");
        in_context!("<p>a<dt>b", "select", "<p>a</p><dt>b</dt>");
        in_context!("<p>a<dd>b", "div", "<p>a</p><dd>b</dd>");
        inner_html_of!("template", "<p>a<dd>b", "<p>a</p><dd>b</dd>");
        in_context!("<p>a<dd>b", "select", "<p>a</p><dd>b</dd>");
        in_context!("<p><dl><dt>a", "div", "<p></p><dl><dt>a</dt></dl>");
        inner_html_of!("template", "<p><dl><dt>a", "<p></p><dl><dt>a</dt></dl>");
        in_context!("<p><dl><dt>a", "select", "<p></p><dl><dt>a</dt></dl>");
        in_context!("<script>a</script", "div", "<script>a</script</script>");
        inner_html_of!("template", "<script>a</script", "<script>a</script</script>");
        in_context!("<script>a</script", "select", "<script>a</script</script>");
        in_context!("<style>a</style", "div", "<style>a</style</style>");
        inner_html_of!("template", "<style>a</style", "<style>a</style</style>");
        in_context!("<style>a</style", "select", "<style>a</style</style>");
        in_context!("<textarea>a</textarea", "div", "<textarea>a&lt;/textarea</textarea>");
        inner_html_of!("template", "<textarea>a</textarea", "<textarea>a&lt;/textarea</textarea>");
        in_context!("<textarea>a</textarea", "select", "<textarea>a&lt;/textarea</textarea>");
        in_context!("<title>a</title", "div", "<title>a&lt;/title</title>");
        inner_html_of!("template", "<title>a</title", "<title>a&lt;/title</title>");
        in_context!("<title>a</title", "select", "<title>a&lt;/title</title>");
        in_context!("<xmp>a</xmp", "div", "<xmp>a</xmp</xmp>");
        inner_html_of!("template", "<xmp>a</xmp", "<xmp>a</xmp</xmp>");
        in_context!("<xmp>a</xmp", "select", "<xmp>a</xmp</xmp>");
        in_context!("<iframe>a</iframe", "div", "<iframe>a</iframe</iframe>");
        inner_html_of!("template", "<iframe>a</iframe", "<iframe>a</iframe</iframe>");
        in_context!("<iframe>a</iframe", "select", "<iframe>a</iframe</iframe>");
        in_context!("<noembed>a</noembed", "div", "<noembed>a</noembed</noembed>");
        inner_html_of!("template", "<noembed>a</noembed", "<noembed>a</noembed</noembed>");
        in_context!("<noembed>a</noembed", "select", "<noembed>a</noembed</noembed>");
        in_context!("<noframes>a</noframes", "div", "<noframes>a</noframes</noframes>");
        inner_html_of!("template", "<noframes>a</noframes", "<noframes>a</noframes</noframes>");
        in_context!("<noframes>a</noframes", "select", "<noframes>a</noframes</noframes>");
        in_context!("<div>a</div", "div", "<div>a</div>");
        inner_html_of!("template", "<div>a</div", "<div>a</div>");
        in_context!("<div>a</div", "select", "<div>a</div>");
        in_context!("<script>a</script foo", "div", "<script>a</script>");
        inner_html_of!("template", "<script>a</script foo", "<script>a</script>");
        in_context!("<script>a</script foo", "select", "<script>a</script>");
        in_context!("<script>a</script/", "div", "<script>a</script>");
        inner_html_of!("template", "<script>a</script/", "<script>a</script>");
        in_context!("<script>a</script/", "select", "<script>a</script>");
        in_context!("<script>a</script x", "div", "<script>a</script>");
        inner_html_of!("template", "<script>a</script x", "<script>a</script>");
        in_context!("<script>a</script x", "select", "<script>a</script>");
        in_context!("<script>a</scrip>", "div", "<script>a</scrip></script>");
        inner_html_of!("template", "<script>a</scrip>", "<script>a</scrip></script>");
        in_context!("<script>a</scrip>", "select", "<script>a</scrip></script>");
        in_context!("<script>a</scriptb>b", "div", "<script>a</scriptb>b</script>");
        inner_html_of!("template", "<script>a</scriptb>b", "<script>a</scriptb>b</script>");
        in_context!("<script>a</scriptb>b", "select", "<script>a</scriptb>b</script>");
        in_context!("<script>a</script\n", "div", "<script>a</script>");
        inner_html_of!("template", "<script>a</script\n", "<script>a</script>");
        in_context!("<script>a</script\n", "select", "<script>a</script>");
        in_context!("<script>a</script	", "div", "<script>a</script>");
        inner_html_of!("template", "<script>a</script	", "<script>a</script>");
        in_context!("<script>a</script	", "select", "<script>a</script>");
        in_context!("<script>a</script ", "div", "<script>a</script>");
        inner_html_of!("template", "<script>a</script ", "<script>a</script>");
        in_context!("<script>a</script ", "select", "<script>a</script>");
        in_context!("<script>a</sCrIpT", "div", "<script>a</sCrIpT</script>");
        inner_html_of!("template", "<script>a</sCrIpT", "<script>a</sCrIpT</script>");
        in_context!("<script>a</sCrIpT", "select", "<script>a</sCrIpT</script>");
        in_context!("<script>a</script foo=\"bar", "div", "<script>a</script>");
        inner_html_of!("template", "<script>a</script foo=\"bar", "<script>a</script>");
        in_context!("<script>a</script foo=\"bar", "select", "<script>a</script>");
        in_context!("<script>a</", "div", "<script>a</</script>");
        inner_html_of!("template", "<script>a</", "<script>a</</script>");
        in_context!("<script>a</", "select", "<script>a</</script>");
        check!("<div>a\0b</div>", "<div>ab</div>");
        check!("<script>a\0b</script>", "<script>a�b</script>");
        check!("<style>a\0b</style>", "<style>a�b</style>");
        check!("<xmp>a\0b</xmp>", "<xmp>a�b</xmp>");
        check!("<textarea>a\0b</textarea>", "<textarea>a�b</textarea>");
        check!("<title>a\0b</title>", "<title>a�b</title>");
        check!("<iframe>a\0b</iframe>", "<iframe>a�b</iframe>");
        check!("<noembed>a\0b</noembed>", "<noembed>a�b</noembed>");
        check!("<noframes>a\0b</noframes>", "<noframes>a�b</noframes>");
        check!("<noscript>a\0b</noscript>", "<noscript>a�b</noscript>");
        check!("<div>\0</div>", "<div></div>");
        check!("<div>a\0", "<div>a</div>");
        check!("\0", "");
        check!("<p>a\0b</p>", "<p>ab</p>");
        check!("<!--a\0b-->", "<!--a�b-->");
        check!("<div title=\"a\0b\">x</div>", "<div title=\"a�b\">x</div>");
        check!("<svg><title>a\0b</title></svg>", "<svg><title>ab</title></svg>");
        check!("<svg><text>a\0b</text></svg>", "<svg><text>a�b</text></svg>");
        check!("<math><mi>a\0b</mi></math>", "<math><mi>ab</mi></math>");
        check!("<template>a\0b</template>", "<template>ab</template>");
        check!("<div>a\0\0b</div>", "<div>ab</div>");
        check!("<script>\0</script>", "<script>�</script>");
        check!("<style>\0</style>", "<style>�</style>");
        check!("<textarea>\0</textarea>", "<textarea>�</textarea>");
        in_context!("<div>a\0b</div>", "div", "<div>ab</div>");
        inner_html_of!("template", "<div>a\0b</div>", "<div>ab</div>");
        in_context!("<div>a\0b</div>", "select", "<div>ab</div>");
        in_context!("<script>a\0b</script>", "div", "<script>a�b</script>");
        inner_html_of!("template", "<script>a\0b</script>", "<script>a�b</script>");
        in_context!("<script>a\0b</script>", "select", "<script>a�b</script>");
        in_context!("<style>a\0b</style>", "div", "<style>a�b</style>");
        inner_html_of!("template", "<style>a\0b</style>", "<style>a�b</style>");
        in_context!("<style>a\0b</style>", "select", "<style>a�b</style>");
        in_context!("<xmp>a\0b</xmp>", "div", "<xmp>a�b</xmp>");
        inner_html_of!("template", "<xmp>a\0b</xmp>", "<xmp>a�b</xmp>");
        in_context!("<xmp>a\0b</xmp>", "select", "<xmp>a�b</xmp>");
        in_context!("<textarea>a\0b</textarea>", "div", "<textarea>a�b</textarea>");
        inner_html_of!("template", "<textarea>a\0b</textarea>", "<textarea>a�b</textarea>");
        in_context!("<textarea>a\0b</textarea>", "select", "<textarea>a�b</textarea>");
        in_context!("<title>a\0b</title>", "div", "<title>a�b</title>");
        inner_html_of!("template", "<title>a\0b</title>", "<title>a�b</title>");
        in_context!("<title>a\0b</title>", "select", "<title>a�b</title>");
        in_context!("<iframe>a\0b</iframe>", "div", "<iframe>a�b</iframe>");
        inner_html_of!("template", "<iframe>a\0b</iframe>", "<iframe>a�b</iframe>");
        in_context!("<iframe>a\0b</iframe>", "select", "<iframe>a�b</iframe>");
        in_context!("<noembed>a\0b</noembed>", "div", "<noembed>a�b</noembed>");
        inner_html_of!("template", "<noembed>a\0b</noembed>", "<noembed>a�b</noembed>");
        in_context!("<noembed>a\0b</noembed>", "select", "<noembed>a�b</noembed>");
        in_context!("<noframes>a\0b</noframes>", "div", "<noframes>a�b</noframes>");
        inner_html_of!("template", "<noframes>a\0b</noframes>", "<noframes>a�b</noframes>");
        in_context!("<noframes>a\0b</noframes>", "select", "<noframes>a�b</noframes>");
        in_context!("<noscript>a\0b</noscript>", "div", "<noscript>a�b</noscript>");
        inner_html_of!("template", "<noscript>a\0b</noscript>", "<noscript>ab</noscript>");
        in_context!("<noscript>a\0b</noscript>", "select", "<noscript>a�b</noscript>");
        in_context!("<div>\0</div>", "div", "<div></div>");
        inner_html_of!("template", "<div>\0</div>", "<div></div>");
        in_context!("<div>\0</div>", "select", "<div></div>");
        in_context!("<div>a\0", "div", "<div>a</div>");
        inner_html_of!("template", "<div>a\0", "<div>a</div>");
        in_context!("<div>a\0", "select", "<div>a</div>");
        in_context!("\0", "div", "");
        inner_html_of!("template", "\0", "");
        in_context!("\0", "select", "");
        in_context!("<p>a\0b</p>", "div", "<p>ab</p>");
        inner_html_of!("template", "<p>a\0b</p>", "<p>ab</p>");
        in_context!("<p>a\0b</p>", "select", "<p>ab</p>");
        in_context!("<!--a\0b-->", "div", "<!--a�b-->");
        inner_html_of!("template", "<!--a\0b-->", "<!--a�b-->");
        in_context!("<!--a\0b-->", "select", "<!--a�b-->");
        in_context!("<div title=\"a\0b\">x</div>", "div", "<div title=\"a�b\">x</div>");
        inner_html_of!("template", "<div title=\"a\0b\">x</div>", "<div title=\"a�b\">x</div>");
        in_context!("<div title=\"a\0b\">x</div>", "select", "<div title=\"a�b\">x</div>");
        in_context!("<svg><title>a\0b</title></svg>", "div", "<svg><title>ab</title></svg>");
        inner_html_of!("template", "<svg><title>a\0b</title></svg>", "<svg><title>ab</title></svg>");
        in_context!("<svg><title>a\0b</title></svg>", "select", "<svg><title>ab</title></svg>");
        in_context!("<svg><text>a\0b</text></svg>", "div", "<svg><text>a�b</text></svg>");
        inner_html_of!("template", "<svg><text>a\0b</text></svg>", "<svg><text>a�b</text></svg>");
        in_context!("<svg><text>a\0b</text></svg>", "select", "<svg><text>a�b</text></svg>");
        in_context!("<math><mi>a\0b</mi></math>", "div", "<math><mi>ab</mi></math>");
        inner_html_of!("template", "<math><mi>a\0b</mi></math>", "<math><mi>ab</mi></math>");
        in_context!("<math><mi>a\0b</mi></math>", "select", "<math><mi>ab</mi></math>");
        in_context!("<template>a\0b</template>", "div", "<template>ab</template>");
        inner_html_of!("template", "<template>a\0b</template>", "<template>ab</template>");
        in_context!("<template>a\0b</template>", "select", "<template>ab</template>");
        in_context!("<div>a\0\0b</div>", "div", "<div>ab</div>");
        inner_html_of!("template", "<div>a\0\0b</div>", "<div>ab</div>");
        in_context!("<div>a\0\0b</div>", "select", "<div>ab</div>");
        in_context!("<script>\0</script>", "div", "<script>�</script>");
        inner_html_of!("template", "<script>\0</script>", "<script>�</script>");
        in_context!("<script>\0</script>", "select", "<script>�</script>");
        in_context!("<style>\0</style>", "div", "<style>�</style>");
        inner_html_of!("template", "<style>\0</style>", "<style>�</style>");
        in_context!("<style>\0</style>", "select", "<style>�</style>");
        in_context!("<textarea>\0</textarea>", "div", "<textarea>�</textarea>");
        inner_html_of!("template", "<textarea>\0</textarea>", "<textarea>�</textarea>");
        in_context!("<textarea>\0</textarea>", "select", "<textarea>�</textarea>");
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    // CODEX12-TESTS-END
    // CODEX13-TESTS-START
    #[test]
    fn codex13_nested_templates_follow_chrome_159() {
        // Chrome 159 (codex13_159.py): a template inside the contents of a
        // template runs the "in template" mode again, so it takes table parts
        // (`td`, `tr`, `col`, `caption`, `tbody`) and a `td` in it keeps the
        // "in cell" rules above an HTML integration point.
        // Left out: 3 case(s) that need foster parenting (not modeled yet).
        // Left out: 3 case(s) that need the table insertion modes (not modeled yet).
        let mut failures = Vec::new();
        macro_rules! inner_html_of {
            ($ctx:expr, $markup:expr, $expected:expr) => {
                let mut doc = Document::new();
                let el = doc.create_element($ctx, Namespace::Html, Vec::new());
                doc.set_inner_html(el, $markup);
                let actual = doc.inner_html(el);
                if actual != $expected {
                    failures.push(format!("{} [innerHTML of {}]\n  got: {}\n   vs: {}", $markup, $ctx, actual, $expected));
                }
            };
        }
        macro_rules! in_context {
            ($markup:expr, $ctx:expr, $expected:expr) => {
                let context = FragmentContext {
                    namespace: Namespace::Html,
                    tag_name: $ctx,
                    attrs: &[],
                };
                let fragment = parse_fragment_with_context($markup, context);
                let actual = fragment.inner_html(fragment.root());
                if actual != $expected {
                    failures.push(format!("{} [{}]\n  got: {}\n   vs: {}", $markup, $ctx, actual, $expected));
                }
            };
        }
        macro_rules! check {
            ($markup:expr, $doc:expr) => {
                let doc = parse_html(&format!("<!doctype html><body>{}", $markup));
                let actual = doc.inner_html(doc.body().unwrap());
                if actual != $doc {
                    failures.push(format!(
                        "{}\n  doc: {}\n   vs: {}", $markup, actual, $doc
                    ));
                }
            };
        }
        inner_html_of!("template", "<div></div><template><td><svg></td><textarea>a<b>c</textarea>", "<div></div><template><td><svg></svg></td><textarea>a&lt;b&gt;c</textarea></template>");
        in_context!("<div></div><template><td><svg></td><textarea>a<b>c</textarea>", "div", "<div></div><template><td><svg></svg></td><textarea>a&lt;b&gt;c</textarea></template>");
        inner_html_of!("template", "<div></div><template><td>x</template>", "<div></div><template><td>x</td></template>");
        in_context!("<div></div><template><td>x</template>", "div", "<div></div><template><td>x</td></template>");
        inner_html_of!("template", "<p>q</p><template><tr><td>x</template>y", "<p>q</p><template><tr><td>x</td></tr></template>y");
        in_context!("<p>q</p><template><tr><td>x</template>y", "div", "<p>q</p><template><tr><td>x</td></tr></template>y");
        inner_html_of!("template", "<div></div><template><tr><td>x</template>y", "<div></div><template><tr><td>x</td></tr></template>y");
        in_context!("<div></div><template><tr><td>x</template>y", "div", "<div></div><template><tr><td>x</td></tr></template>y");
        inner_html_of!("template", "<div></div><template><tbody><tr><td>x</template>y", "<div></div><template><tbody><tr><td>x</td></tr></tbody></template>y");
        in_context!("<div></div><template><tbody><tr><td>x</template>y", "div", "<div></div><template><tbody><tr><td>x</td></tr></tbody></template>y");
        inner_html_of!("template", "<div></div><template><caption>x</template>y", "<div></div><template><caption>x</caption></template>y");
        in_context!("<div></div><template><caption>x</template>y", "div", "<div></div><template><caption>x</caption></template>y");
        inner_html_of!("template", "<div></div><template></template><td>x", "<div></div><template></template>x");
        in_context!("<div></div><template></template><td>x", "div", "<div></div><template></template>x");
        inner_html_of!("template", "<div></div><template><div></div><td>x</template>", "<div></div><template><div></div>x</template>");
        in_context!("<div></div><template><div></div><td>x</template>", "div", "<div></div><template><div></div>x</template>");
        inner_html_of!("template", "<div></div><template><template><td>x</template></template>", "<div></div><template><template><td>x</td></template></template>");
        in_context!("<div></div><template><template><td>x</template></template>", "div", "<div></div><template><template><td>x</td></template></template>");
        inner_html_of!("template", "<div></div><template><table><td>x</table></template>", "<div></div><template><table><tbody><tr><td>x</td></tr></tbody></table></template>");
        in_context!("<div></div><template><table><td>x</table></template>", "div", "<div></div><template><table><tbody><tr><td>x</td></tr></tbody></table></template>");
        inner_html_of!("template", "<div></div><template><script>1</script><td>x</template>", "<div></div><template><script>1</script><td>x</td></template>");
        in_context!("<div></div><template><script>1</script><td>x</template>", "div", "<div></div><template><script>1</script><td>x</td></template>");
        inner_html_of!("template", "<div></div><template><td><template><td><svg></td><textarea>a<b>c</textarea>", "<div></div><template><td><template><td><svg></svg></td><textarea>a&lt;b&gt;c</textarea></template></td></template>");
        in_context!("<div></div><template><td><template><td><svg></td><textarea>a<b>c</textarea>", "div", "<div></div><template><td><template><td><svg></svg></td><textarea>a&lt;b&gt;c</textarea></template></td></template>");
        inner_html_of!("template", "<table><tr><td><template><div></div><template><td><svg></td><textarea>a<b>c</textarea>", "<table><tbody><tr><td><template><div></div><template><td><svg></svg></td><textarea>a&lt;b&gt;c</textarea></template></template></td></tr></tbody></table>");
        in_context!("<table><tr><td><template><div></div><template><td><svg></td><textarea>a<b>c</textarea>", "div", "<table><tbody><tr><td><template><div></div><template><td><svg></svg></td><textarea>a&lt;b&gt;c</textarea></template></template></td></tr></tbody></table>");
        inner_html_of!("template", "<div></div><template><td><svg></div><textarea>a<b>c</textarea>", "<div></div><template><td><svg><textarea>a</textarea></svg><b>c</b></td></template>");
        in_context!("<div></div><template><td><svg></div><textarea>a<b>c</textarea>", "div", "<div></div><template><td><svg><textarea>a</textarea></svg><b>c</b></td></template>");
        check!("<div></div><template><td><svg></td><textarea>a<b>c</textarea>", "<div></div><template><td><svg></svg></td><textarea>a&lt;b&gt;c</textarea></template>");
        check!("<div></div><template><td>x</template>", "<div></div><template><td>x</td></template>");
        check!("<p>q</p><template><tr><td>x</template>y", "<p>q</p><template><tr><td>x</td></tr></template>y");
        check!("<div></div><template><tr><td>x</template>y", "<div></div><template><tr><td>x</td></tr></template>y");
        check!("<div></div><template><tbody><tr><td>x</template>y", "<div></div><template><tbody><tr><td>x</td></tr></tbody></template>y");
        check!("<div></div><template><caption>x</template>y", "<div></div><template><caption>x</caption></template>y");
        check!("<div></div><template></template><td>x", "<div></div><template></template>x");
        check!("<div></div><template><div></div><td>x</template>", "<div></div><template><div></div>x</template>");
        check!("<div></div><template><template><td>x</template></template>", "<div></div><template><template><td>x</td></template></template>");
        check!("<div></div><template><table><td>x</table></template>", "<div></div><template><table><tbody><tr><td>x</td></tr></tbody></table></template>");
        check!("<div></div><template><script>1</script><td>x</template>", "<div></div><template><script>1</script><td>x</td></template>");
        check!("<div></div><template><td><template><td><svg></td><textarea>a<b>c</textarea>", "<div></div><template><td><template><td><svg></svg></td><textarea>a&lt;b&gt;c</textarea></template></td></template>");
        check!("<table><tr><td><template><div></div><template><td><svg></td><textarea>a<b>c</textarea>", "<table><tbody><tr><td><template><div></div><template><td><svg></svg></td><textarea>a&lt;b&gt;c</textarea></template></template></td></tr></tbody></table>");
        check!("<div></div><template><td><svg></div><textarea>a<b>c</textarea>", "<div></div><template><td><svg><textarea>a</textarea></svg><b>c</b></td></template>");
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    #[test]
    fn codex13_noscript_with_scripting_follows_chrome_159() {
        // Chrome 159 (codex13_159.py, codex13c_159.py): with scripting on, a
        // `noscript` is raw text in a document, in a fragment and in a shadow
        // root, serialized as it is; in a fragment whose context is a template
        // its markup is parsed, and inside template contents its text is
        // serialized escaped.
        let mut failures = Vec::new();
        macro_rules! shadow_html {
            ($markup:expr, $expected:expr) => {{
                let mut doc = Document::new();
                let host = doc.create_element("div", Namespace::Html, Vec::new());
                let root = doc
                    .attach_shadow(ShadowRoot {
                        host,
                        closed: false,
                        delegates_focus: false,
                        manual: false,
                        clonable: false,
                        serializable: false,
                        declarative: false,
                    })
                    .expect("attach_shadow");
                doc.set_inner_html(root, $markup);
                let actual = doc.inner_html(root);
                if actual != $expected {
                    failures.push(format!(
                        "{} [shadow root]\n  got: {}\n   vs: {}", $markup, actual, $expected
                    ));
                }
            }};
        }
        macro_rules! in_context {
            ($markup:expr, $ctx:expr, $expected:expr) => {
                let context = FragmentContext {
                    namespace: Namespace::Html,
                    tag_name: $ctx,
                    attrs: &[],
                };
                let fragment = parse_fragment_with_context($markup, context);
                let actual = fragment.inner_html(fragment.root());
                if actual != $expected {
                    failures.push(format!("{} [{}]\n  got: {}\n   vs: {}", $markup, $ctx, actual, $expected));
                }
            };
        }
        macro_rules! inner_html_of {
            ($ctx:expr, $markup:expr, $expected:expr) => {
                let mut doc = Document::new();
                let el = doc.create_element($ctx, Namespace::Html, Vec::new());
                doc.set_inner_html(el, $markup);
                let actual = doc.inner_html(el);
                if actual != $expected {
                    failures.push(format!("{} [innerHTML of {}]\n  got: {}\n   vs: {}", $markup, $ctx, actual, $expected));
                }
            };
        }
        macro_rules! check {
            ($markup:expr, $doc:expr) => {
                let doc = parse_html(&format!("<!doctype html><body>{}", $markup));
                let actual = doc.inner_html(doc.body().unwrap());
                if actual != $doc {
                    failures.push(format!(
                        "{}\n  doc: {}\n   vs: {}", $markup, actual, $doc
                    ));
                }
            };
        }
        shadow_html!("<noscript><b>x</b></noscript>", "<noscript><b>x</b></noscript>");
        in_context!("<noscript><b>x</b></noscript>", "div", "<noscript><b>x</b></noscript>");
        inner_html_of!("template", "<noscript><b>x</b></noscript>", "<noscript><b>x</b></noscript>");
        shadow_html!("<noscript><p>x</noscript>y", "<noscript><p>x</noscript>y");
        in_context!("<noscript><p>x</noscript>y", "div", "<noscript><p>x</noscript>y");
        inner_html_of!("template", "<noscript><p>x</noscript>y", "<noscript><p>xy</p></noscript>");
        shadow_html!("<noscript>&amp;</noscript>", "<noscript>&amp;</noscript>");
        in_context!("<noscript>&amp;</noscript>", "div", "<noscript>&amp;</noscript>");
        inner_html_of!("template", "<noscript>&amp;</noscript>", "<noscript>&amp;</noscript>");
        shadow_html!("<template><noscript><b>x</b></noscript></template>", "<template><noscript>&lt;b&gt;x&lt;/b&gt;</noscript></template>");
        in_context!("<template><noscript><b>x</b></noscript></template>", "div", "<template><noscript>&lt;b&gt;x&lt;/b&gt;</noscript></template>");
        inner_html_of!("template", "<template><noscript><b>x</b></noscript></template>", "<template><noscript><b>x</b></noscript></template>");
        shadow_html!("<div><noscript><p>x</p></noscript></div>", "<div><noscript><p>x</p></noscript></div>");
        in_context!("<div><noscript><p>x</p></noscript></div>", "div", "<div><noscript><p>x</p></noscript></div>");
        inner_html_of!("template", "<div><noscript><p>x</p></noscript></div>", "<div><noscript><p>x</p></noscript></div>");
        shadow_html!("<noscript></noscript>", "<noscript></noscript>");
        in_context!("<noscript></noscript>", "div", "<noscript></noscript>");
        inner_html_of!("template", "<noscript></noscript>", "<noscript></noscript>");
        in_context!("<body><noscript><p id=fallback>fallback</p></noscript>", "div", "<noscript><p id=fallback>fallback</p></noscript>");
        inner_html_of!("template", "<body><noscript><p id=fallback>fallback</p></noscript>", "<noscript><p id=\"fallback\">fallback</p></noscript>");
        in_context!("<noscript><p>x</noscript>", "div", "<noscript><p>x</noscript>");
        inner_html_of!("template", "<noscript><p>x</noscript>", "<noscript><p>x</p></noscript>");
        in_context!("<head><noscript><link rel=stylesheet></noscript></head><p>y", "div", "<noscript><link rel=stylesheet></noscript><p>y</p>");
        inner_html_of!("template", "<head><noscript><link rel=stylesheet></noscript></head><p>y", "<noscript><link rel=\"stylesheet\"></noscript><p>y</p>");
        in_context!("<head><noscript><link rel=stylesheet><p>x</noscript>y", "div", "<noscript><link rel=stylesheet><p>x</noscript>y");
        inner_html_of!("template", "<head><noscript><link rel=stylesheet><p>x</noscript>y", "<noscript><link rel=\"stylesheet\"><p>xy</p></noscript>");
        in_context!("<head></head><noscript><p>x</noscript>", "div", "<noscript><p>x</noscript>");
        inner_html_of!("template", "<head></head><noscript><p>x</noscript>", "<noscript><p>x</p></noscript>");
        in_context!("<noscript><style>a</noscript>b", "div", "<noscript><style>a</noscript>b");
        inner_html_of!("template", "<noscript><style>a</noscript>b", "<noscript><style>a</noscript>b</style></noscript>");
        in_context!("<noscript>&amp;</noscript>", "div", "<noscript>&amp;</noscript>");
        inner_html_of!("template", "<noscript>&amp;</noscript>", "<noscript>&amp;</noscript>");
        in_context!("<noscript><b>x</b></noscript>y", "div", "<noscript><b>x</b></noscript>y");
        inner_html_of!("template", "<noscript><b>x</b></noscript>y", "<noscript><b>x</b></noscript>y");
        in_context!("<noscript>a</noscript", "div", "<noscript>a</noscript</noscript>");
        inner_html_of!("template", "<noscript>a</noscript", "<noscript>a</noscript>");
        in_context!("<noscript", "div", "");
        inner_html_of!("template", "<noscript", "");
        in_context!("<noscript><textarea>a</noscript>b", "div", "<noscript><textarea>a</noscript>b");
        inner_html_of!("template", "<noscript><textarea>a</noscript>b", "<noscript><textarea>a&lt;/noscript&gt;b</textarea></noscript>");
        in_context!("<template><noscript><p>x</noscript></template>", "div", "<template><noscript>&lt;p&gt;x</noscript></template>");
        inner_html_of!("template", "<template><noscript><p>x</noscript></template>", "<template><noscript><p>x</p></noscript></template>");
        in_context!("<body><noscript>\0a</noscript>b", "div", "<noscript>�a</noscript>b");
        inner_html_of!("template", "<body><noscript>\0a</noscript>b", "<noscript>a</noscript>b");
        in_context!("<body><noscript><link><div>x</div></noscript>y", "div", "<noscript><link><div>x</div></noscript>y");
        inner_html_of!("template", "<body><noscript><link><div>x</div></noscript>y", "<noscript><link><div>x</div></noscript>y");
        in_context!("<head><noscript><title>t</title></noscript><title>u</title>", "div", "<noscript><title>t</title></noscript><title>u</title>");
        inner_html_of!("template", "<head><noscript><title>t</title></noscript><title>u</title>", "<noscript><title>t</title></noscript><title>u</title>");
        in_context!("<head><noscript><noscript><p>x</noscript></noscript>", "div", "<noscript><noscript><p>x</noscript>");
        inner_html_of!("template", "<head><noscript><noscript><p>x</noscript></noscript>", "<noscript><noscript><p>x</p></noscript></noscript>");
        in_context!("<body><noscript><script>1</script><p>x</noscript>", "div", "<noscript><script>1</script><p>x</noscript>");
        inner_html_of!("template", "<body><noscript><script>1</script><p>x</noscript>", "<noscript><script>1</script><p>x</p></noscript>");
        in_context!("<body><noscript><plaintext>a</noscript>b", "div", "<noscript><plaintext>a</noscript>b");
        inner_html_of!("template", "<body><noscript><plaintext>a</noscript>b", "<noscript><plaintext>a</noscript>b</plaintext></noscript>");
        in_context!("<body><noscript><svg><p>x</noscript>y", "div", "<noscript><svg><p>x</noscript>y");
        inner_html_of!("template", "<body><noscript><svg><p>x</noscript>y", "<noscript><svg></svg><p>xy</p></noscript>");
        in_context!("<frameset><noscript><p>x</noscript>", "div", "<noscript><p>x</noscript>");
        inner_html_of!("template", "<frameset><noscript><p>x</noscript>", "<noscript><p>x</p></noscript>");
        in_context!("<head></head><noscript><p>x</noscript><frameset><frame src=a>", "div", "<noscript><p>x</noscript>");
        inner_html_of!("template", "<head></head><noscript><p>x</noscript><frameset><frame src=a>", "<noscript><p>x</p></noscript>");
        in_context!("<body><noscript></noscript><p>x", "div", "<noscript></noscript><p>x</p>");
        inner_html_of!("template", "<body><noscript></noscript><p>x", "<noscript></noscript><p>x</p>");
        in_context!("<body><noscript> <p>x</noscript>", "div", "<noscript> <p>x</noscript>");
        inner_html_of!("template", "<body><noscript> <p>x</noscript>", "<noscript> <p>x</p></noscript>");
        in_context!("<body><noscript><div><p>x</p></div></noscript>y", "div", "<noscript><div><p>x</p></div></noscript>y");
        inner_html_of!("template", "<body><noscript><div><p>x</p></div></noscript>y", "<noscript><div><p>x</p></div></noscript>y");
        in_context!("<body><noscript><li>a</li></noscript>", "div", "<noscript><li>a</li></noscript>");
        inner_html_of!("template", "<body><noscript><li>a</li></noscript>", "<noscript><li>a</li></noscript>");
        in_context!("<body><noscript><!--c--><p>x</noscript>", "div", "<noscript><!--c--><p>x</noscript>");
        inner_html_of!("template", "<body><noscript><!--c--><p>x</noscript>", "<noscript><!--c--><p>x</p></noscript>");
        in_context!("<body><noscript><table><tr><td>x</table></noscript>", "div", "<noscript><table><tr><td>x</table></noscript>");
        inner_html_of!("template", "<body><noscript><table><tr><td>x</table></noscript>", "<noscript><table><tbody><tr><td>x</td></tr></tbody></table></noscript>");
        check!("<body><noscript><p id=fallback>fallback</p></noscript>", "<noscript><p id=fallback>fallback</p></noscript>");
        check!("<noscript><p>x</noscript>", "<noscript><p>x</noscript>");
        check!("<head><noscript><link rel=stylesheet></noscript></head><p>y", "<noscript><link rel=stylesheet></noscript><p>y</p>");
        check!("<head><noscript><link rel=stylesheet><p>x</noscript>y", "<noscript><link rel=stylesheet><p>x</noscript>y");
        check!("<head></head><noscript><p>x</noscript>", "<noscript><p>x</noscript>");
        check!("<noscript><style>a</noscript>b", "<noscript><style>a</noscript>b");
        check!("<noscript>&amp;</noscript>", "<noscript>&amp;</noscript>");
        check!("<noscript><b>x</b></noscript>y", "<noscript><b>x</b></noscript>y");
        check!("<noscript>a</noscript", "<noscript>a</noscript</noscript>");
        check!("<noscript", "");
        check!("<noscript><textarea>a</noscript>b", "<noscript><textarea>a</noscript>b");
        check!("<template><noscript><p>x</noscript></template>", "<template><noscript>&lt;p&gt;x</noscript></template>");
        check!("<body><noscript>\0a</noscript>b", "<noscript>�a</noscript>b");
        check!("<body><noscript><link><div>x</div></noscript>y", "<noscript><link><div>x</div></noscript>y");
        check!("<head><noscript><title>t</title></noscript><title>u</title>", "<noscript><title>t</title></noscript><title>u</title>");
        check!("<head><noscript><noscript><p>x</noscript></noscript>", "<noscript><noscript><p>x</noscript>");
        in_context!("<noscript> <p>x</noscript>", "div", "<noscript> <p>x</noscript>");
        inner_html_of!("template", "<noscript> <p>x</noscript>", "<noscript> <p>x</p></noscript>");
        in_context!("<noscript>a <p>x</noscript>", "div", "<noscript>a <p>x</noscript>");
        inner_html_of!("template", "<noscript>a <p>x</noscript>", "<noscript>a <p>x</p></noscript>");
        in_context!("<noscript><meta charset=x><p>x</noscript>", "div", "<noscript><meta charset=x><p>x</noscript>");
        inner_html_of!("template", "<noscript><meta charset=x><p>x</noscript>", "<noscript><meta charset=\"x\"><p>x</p></noscript>");
        in_context!("<noscript><noframes><p>x</noframes></noscript>", "div", "<noscript><noframes><p>x</noframes></noscript>");
        inner_html_of!("template", "<noscript><noframes><p>x</noframes></noscript>", "<noscript><noframes><p>x</noframes></noscript>");
        in_context!("<noscript><br>x</noscript>", "div", "<noscript><br>x</noscript>");
        inner_html_of!("template", "<noscript><br>x</noscript>", "<noscript><br>x</noscript>");
        in_context!("<noscript><body>x", "div", "<noscript><body>x</noscript>");
        inner_html_of!("template", "<noscript><body>x", "<noscript>x</noscript>");
        in_context!("<noscript><input><p>x</noscript>", "div", "<noscript><input><p>x</noscript>");
        inner_html_of!("template", "<noscript><input><p>x</noscript>", "<noscript><input><p>x</p></noscript>");
        in_context!("<noscript><image src=a>", "div", "<noscript><image src=a></noscript>");
        inner_html_of!("template", "<noscript><image src=a>", "<noscript><img src=\"a\"></noscript>");
        in_context!("<noscript><template><td>x</template></noscript>", "div", "<noscript><template><td>x</template></noscript>");
        inner_html_of!("template", "<noscript><template><td>x</template></noscript>", "<noscript><template><td>x</td></template></noscript>");
        in_context!("<noscript><frameset><frame src=a>", "div", "<noscript><frameset><frame src=a></noscript>");
        inner_html_of!("template", "<noscript><frameset><frame src=a>", "<noscript></noscript>");
        in_context!("<noscript><html><p>x</noscript>", "div", "<noscript><html><p>x</noscript>");
        inner_html_of!("template", "<noscript><html><p>x</noscript>", "<noscript><p>x</p></noscript>");
        in_context!("<noscript><div></noscript><p>x", "div", "<noscript><div></noscript><p>x</p>");
        inner_html_of!("template", "<noscript><div></noscript><p>x", "<noscript><div><p>x</p></div></noscript>");
        in_context!("<noscript></head><p>x", "div", "<noscript></head><p>x</noscript>");
        inner_html_of!("template", "<noscript></head><p>x", "<noscript><p>x</p></noscript>");
        in_context!("<noscript></br><p>x", "div", "<noscript></br><p>x</noscript>");
        inner_html_of!("template", "<noscript></br><p>x", "<noscript><br><p>x</p></noscript>");
        in_context!("<noscript><style></noscript>x</style><p>y", "div", "<noscript><style></noscript>x<p>y</p>");
        inner_html_of!("template", "<noscript><style></noscript>x</style><p>y", "<noscript><style></noscript>x</style><p>y</p></noscript>");
        in_context!("<noscript><link><p>x</noscript><p>z", "div", "<noscript><link><p>x</noscript><p>z</p>");
        inner_html_of!("template", "<noscript><link><p>x</noscript><p>z", "<noscript><link><p>x</p><p>z</p></noscript>");
        in_context!("<head><noscript><p>x</noscript></head><p>y", "div", "<noscript><p>x</noscript><p>y</p>");
        inner_html_of!("template", "<head><noscript><p>x</noscript></head><p>y", "<noscript><p>x</p><p>y</p></noscript>");
        in_context!("<head><noscript> <link> </noscript></head>", "div", "<noscript> <link> </noscript>");
        inner_html_of!("template", "<head><noscript> <link> </noscript></head>", "<noscript> <link> </noscript>");
        in_context!("<noscript><textarea>a</noscript>b</textarea><p>c", "div", "<noscript><textarea>a</noscript>b<p>c</p>");
        inner_html_of!("template", "<noscript><textarea>a</noscript>b</textarea><p>c", "<noscript><textarea>a&lt;/noscript&gt;b</textarea><p>c</p></noscript>");
        in_context!("<noscript><script></noscript><p>x", "div", "<noscript><script></noscript><p>x</p>");
        inner_html_of!("template", "<noscript><script></noscript><p>x", "<noscript><script></noscript><p>x</script></noscript>");
        in_context!("<noscript><svg><p>x</svg></noscript>y", "div", "<noscript><svg><p>x</svg></noscript>y");
        inner_html_of!("template", "<noscript><svg><p>x</svg></noscript>y", "<noscript><svg></svg><p>xy</p></noscript>");
        check!("<noscript> <p>x</noscript>", "<noscript> <p>x</noscript>");
        check!("<noscript>a <p>x</noscript>", "<noscript>a <p>x</noscript>");
        check!("<noscript><meta charset=x><p>x</noscript>", "<noscript><meta charset=x><p>x</noscript>");
        check!("<noscript><noframes><p>x</noframes></noscript>", "<noscript><noframes><p>x</noframes></noscript>");
        check!("<noscript><br>x</noscript>", "<noscript><br>x</noscript>");
        check!("<noscript><body>x", "<noscript><body>x</noscript>");
        check!("<noscript><input><p>x</noscript>", "<noscript><input><p>x</noscript>");
        check!("<noscript><image src=a>", "<noscript><image src=a></noscript>");
        check!("<noscript><template><td>x</template></noscript>", "<noscript><template><td>x</template></noscript>");
        check!("<noscript><frameset><frame src=a>", "<noscript><frameset><frame src=a></noscript>");
        check!("<noscript><html><p>x</noscript>", "<noscript><html><p>x</noscript>");
        check!("<noscript><div></noscript><p>x", "<noscript><div></noscript><p>x</p>");
        check!("<noscript></head><p>x", "<noscript></head><p>x</noscript>");
        check!("<noscript></br><p>x", "<noscript></br><p>x</noscript>");
        check!("<noscript><style></noscript>x</style><p>y", "<noscript><style></noscript>x<p>y</p>");
        check!("<noscript><link><p>x</noscript><p>z", "<noscript><link><p>x</noscript><p>z</p>");
        check!("<head><noscript><p>x</noscript></head><p>y", "<noscript><p>x</noscript><p>y</p>");
        check!("<head><noscript> <link> </noscript></head>", "<noscript> <link> </noscript>");
        check!("<noscript><textarea>a</noscript>b</textarea><p>c", "<noscript><textarea>a</noscript>b<p>c</p>");
        check!("<noscript><script></noscript><p>x", "<noscript><script></noscript><p>x</p>");
        check!("<noscript><svg><p>x</svg></noscript>y", "<noscript><svg><p>x</svg></noscript>y");
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    #[test]
    fn codex13_noscript_without_scripting_follows_chrome_159() {
        // Chrome 159 (codex13_159.py, codex13c_159.py): in a document made by
        // `DOMParser` a `noscript` is an ordinary element; "in head" opens
        // "in head noscript": whitespace and the head tags stay in it, anything
        // else closes it and goes on "in head". Its text serializes escaped,
        // and `innerHTML` of its body parses the same way.
        let mut failures = Vec::new();
        fn child_element(doc: &Document, parent: NodeId, tag: &str) -> Option<NodeId> {
            doc.children(parent).into_iter().find(|&id| {
                doc.as_element(id)
                    .is_some_and(|el| el.namespace == Namespace::Html && el.tag_name == tag)
            })
        }
        macro_rules! inert_document {
            ($markup:expr, $html:expr, $body:expr) => {{
                let mut doc = Document::new();
                let d = crate::parser::parse_inert_subdocument(&mut doc, $markup);
                let html = child_element(&doc, d, "html").expect("html");
                let actual = doc.outer_html(html);
                if actual != $html {
                    failures.push(format!(
                        "{} (DOMParser document)\n  got: {}\n   vs: {}", $markup, actual, $html
                    ));
                }
                // `document.body` is the `frameset` when there is no `body`.
                let body = child_element(&doc, html, "body")
                    .or_else(|| child_element(&doc, html, "frameset"))
                    .map(|body| doc.outer_html(body));
                if body.as_deref() != $body {
                    failures.push(format!(
                        "{} (DOMParser body)\n  got: {:?}\n   vs: {:?}", $markup, body, $body
                    ));
                }
            }};
        }
        macro_rules! inert_inner_html {
            ($markup:expr, $expected:expr) => {{
                let mut doc = Document::new();
                let d = crate::parser::parse_inert_subdocument(&mut doc, "<!doctype html>");
                let html = child_element(&doc, d, "html").expect("html");
                let body = child_element(&doc, html, "body").expect("body");
                doc.set_inner_html(body, $markup);
                let actual = doc.inner_html(body);
                if actual != $expected {
                    failures.push(format!(
                        "{} [innerHTML of a DOMParser body]\n  got: {}\n   vs: {}", $markup, actual, $expected
                    ));
                }
            }};
        }
        inert_document!("<body><noscript><p id=fallback>fallback</p></noscript>", "<html><head></head><body><noscript><p id=\"fallback\">fallback</p></noscript></body></html>", Some("<body><noscript><p id=\"fallback\">fallback</p></noscript></body>"));
        inert_inner_html!("<body><noscript><p id=fallback>fallback</p></noscript>", "<noscript><p id=\"fallback\">fallback</p></noscript>");
        inert_document!("<noscript><p>x</noscript>", "<html><head><noscript></noscript></head><body><p>x</p></body></html>", Some("<body><p>x</p></body>"));
        inert_inner_html!("<noscript><p>x</noscript>", "<noscript><p>x</p></noscript>");
        inert_document!("<head><noscript><link rel=stylesheet></noscript></head><p>y", "<html><head><noscript><link rel=\"stylesheet\"></noscript></head><body><p>y</p></body></html>", Some("<body><p>y</p></body>"));
        inert_inner_html!("<head><noscript><link rel=stylesheet></noscript></head><p>y", "<noscript><link rel=\"stylesheet\"></noscript><p>y</p>");
        inert_document!("<head><noscript><link rel=stylesheet><p>x</noscript>y", "<html><head><noscript><link rel=\"stylesheet\"></noscript></head><body><p>xy</p></body></html>", Some("<body><p>xy</p></body>"));
        inert_inner_html!("<head><noscript><link rel=stylesheet><p>x</noscript>y", "<noscript><link rel=\"stylesheet\"><p>xy</p></noscript>");
        inert_document!("<head></head><noscript><p>x</noscript>", "<html><head></head><body><noscript><p>x</p></noscript></body></html>", Some("<body><noscript><p>x</p></noscript></body>"));
        inert_inner_html!("<head></head><noscript><p>x</noscript>", "<noscript><p>x</p></noscript>");
        inert_document!("<noscript><style>a</noscript>b", "<html><head><noscript><style>a</noscript>b</style></noscript></head><body></body></html>", Some("<body></body>"));
        inert_inner_html!("<noscript><style>a</noscript>b", "<noscript><style>a</noscript>b</style></noscript>");
        inert_document!("<noscript>&amp;</noscript>", "<html><head><noscript></noscript></head><body>&amp;</body></html>", Some("<body>&amp;</body>"));
        inert_inner_html!("<noscript>&amp;</noscript>", "<noscript>&amp;</noscript>");
        inert_document!("<noscript><b>x</b></noscript>y", "<html><head><noscript></noscript></head><body><b>x</b>y</body></html>", Some("<body><b>x</b>y</body>"));
        inert_inner_html!("<noscript><b>x</b></noscript>y", "<noscript><b>x</b></noscript>y");
        inert_document!("<noscript>a</noscript", "<html><head><noscript></noscript></head><body>a</body></html>", Some("<body>a</body>"));
        inert_inner_html!("<noscript>a</noscript", "<noscript>a</noscript>");
        inert_document!("<noscript", "<html><head></head><body></body></html>", Some("<body></body>"));
        inert_inner_html!("<noscript", "");
        inert_document!("<noscript><textarea>a</noscript>b", "<html><head><noscript></noscript></head><body><textarea>a&lt;/noscript&gt;b</textarea></body></html>", Some("<body><textarea>a&lt;/noscript&gt;b</textarea></body>"));
        inert_inner_html!("<noscript><textarea>a</noscript>b", "<noscript><textarea>a&lt;/noscript&gt;b</textarea></noscript>");
        inert_document!("<template><noscript><p>x</noscript></template>", "<html><head><template><noscript><p>x</p></noscript></template></head><body></body></html>", Some("<body></body>"));
        inert_inner_html!("<template><noscript><p>x</noscript></template>", "<template><noscript><p>x</p></noscript></template>");
        inert_document!("<body><noscript>\0a</noscript>b", "<html><head></head><body><noscript>a</noscript>b</body></html>", Some("<body><noscript>a</noscript>b</body>"));
        inert_inner_html!("<body><noscript>\0a</noscript>b", "<noscript>a</noscript>b");
        inert_document!("<body><noscript><link><div>x</div></noscript>y", "<html><head></head><body><noscript><link><div>x</div></noscript>y</body></html>", Some("<body><noscript><link><div>x</div></noscript>y</body>"));
        inert_inner_html!("<body><noscript><link><div>x</div></noscript>y", "<noscript><link><div>x</div></noscript>y");
        inert_document!("<head><noscript><title>t</title></noscript><title>u</title>", "<html><head><noscript></noscript><title>t</title><title>u</title></head><body></body></html>", Some("<body></body>"));
        inert_inner_html!("<head><noscript><title>t</title></noscript><title>u</title>", "<noscript><title>t</title></noscript><title>u</title>");
        inert_document!("<head><noscript><noscript><p>x</noscript></noscript>", "<html><head><noscript></noscript></head><body><p>x</p></body></html>", Some("<body><p>x</p></body>"));
        inert_inner_html!("<head><noscript><noscript><p>x</noscript></noscript>", "<noscript><noscript><p>x</p></noscript></noscript>");
        inert_document!("<body><noscript><script>1</script><p>x</noscript>", "<html><head></head><body><noscript><script>1</script><p>x</p></noscript></body></html>", Some("<body><noscript><script>1</script><p>x</p></noscript></body>"));
        inert_inner_html!("<body><noscript><script>1</script><p>x</noscript>", "<noscript><script>1</script><p>x</p></noscript>");
        inert_document!("<body><noscript><plaintext>a</noscript>b", "<html><head></head><body><noscript><plaintext>a</noscript>b</plaintext></noscript></body></html>", Some("<body><noscript><plaintext>a</noscript>b</plaintext></noscript></body>"));
        inert_inner_html!("<body><noscript><plaintext>a</noscript>b", "<noscript><plaintext>a</noscript>b</plaintext></noscript>");
        inert_document!("<body><noscript><svg><p>x</noscript>y", "<html><head></head><body><noscript><svg></svg><p>xy</p></noscript></body></html>", Some("<body><noscript><svg></svg><p>xy</p></noscript></body>"));
        inert_inner_html!("<body><noscript><svg><p>x</noscript>y", "<noscript><svg></svg><p>xy</p></noscript>");
        inert_document!("<frameset><noscript><p>x</noscript>", "<html><head></head><frameset></frameset></html>", Some("<frameset></frameset>"));
        inert_inner_html!("<frameset><noscript><p>x</noscript>", "<noscript><p>x</p></noscript>");
        inert_document!("<head></head><noscript><p>x</noscript><frameset><frame src=a>", "<html><head></head><body><noscript><p>x</p></noscript></body></html>", Some("<body><noscript><p>x</p></noscript></body>"));
        inert_inner_html!("<head></head><noscript><p>x</noscript><frameset><frame src=a>", "<noscript><p>x</p></noscript>");
        inert_document!("<body><noscript></noscript><p>x", "<html><head></head><body><noscript></noscript><p>x</p></body></html>", Some("<body><noscript></noscript><p>x</p></body>"));
        inert_inner_html!("<body><noscript></noscript><p>x", "<noscript></noscript><p>x</p>");
        inert_document!("<body><noscript> <p>x</noscript>", "<html><head></head><body><noscript> <p>x</p></noscript></body></html>", Some("<body><noscript> <p>x</p></noscript></body>"));
        inert_inner_html!("<body><noscript> <p>x</noscript>", "<noscript> <p>x</p></noscript>");
        inert_document!("<body><noscript><div><p>x</p></div></noscript>y", "<html><head></head><body><noscript><div><p>x</p></div></noscript>y</body></html>", Some("<body><noscript><div><p>x</p></div></noscript>y</body>"));
        inert_inner_html!("<body><noscript><div><p>x</p></div></noscript>y", "<noscript><div><p>x</p></div></noscript>y");
        inert_document!("<body><noscript><li>a</li></noscript>", "<html><head></head><body><noscript><li>a</li></noscript></body></html>", Some("<body><noscript><li>a</li></noscript></body>"));
        inert_inner_html!("<body><noscript><li>a</li></noscript>", "<noscript><li>a</li></noscript>");
        inert_document!("<body><noscript><!--c--><p>x</noscript>", "<html><head></head><body><noscript><!--c--><p>x</p></noscript></body></html>", Some("<body><noscript><!--c--><p>x</p></noscript></body>"));
        inert_inner_html!("<body><noscript><!--c--><p>x</noscript>", "<noscript><!--c--><p>x</p></noscript>");
        inert_document!("<body><noscript><table><tr><td>x</table></noscript>", "<html><head></head><body><noscript><table><tbody><tr><td>x</td></tr></tbody></table></noscript></body></html>", Some("<body><noscript><table><tbody><tr><td>x</td></tr></tbody></table></noscript></body>"));
        inert_inner_html!("<body><noscript><table><tr><td>x</table></noscript>", "<noscript><table><tbody><tr><td>x</td></tr></tbody></table></noscript>");
        inert_document!("<noscript> <p>x</noscript>", "<html><head><noscript> </noscript></head><body><p>x</p></body></html>", Some("<body><p>x</p></body>"));
        inert_inner_html!("<noscript> <p>x</noscript>", "<noscript> <p>x</p></noscript>");
        inert_document!("<noscript>a <p>x</noscript>", "<html><head><noscript></noscript></head><body>a <p>x</p></body></html>", Some("<body>a <p>x</p></body>"));
        inert_inner_html!("<noscript>a <p>x</noscript>", "<noscript>a <p>x</p></noscript>");
        inert_document!("<noscript><meta charset=x><p>x</noscript>", "<html><head><noscript><meta charset=\"x\"></noscript></head><body><p>x</p></body></html>", Some("<body><p>x</p></body>"));
        inert_inner_html!("<noscript><meta charset=x><p>x</noscript>", "<noscript><meta charset=\"x\"><p>x</p></noscript>");
        inert_document!("<noscript><noframes><p>x</noframes></noscript>", "<html><head><noscript><noframes><p>x</noframes></noscript></head><body></body></html>", Some("<body></body>"));
        inert_inner_html!("<noscript><noframes><p>x</noframes></noscript>", "<noscript><noframes><p>x</noframes></noscript>");
        inert_document!("<noscript><br>x</noscript>", "<html><head><noscript></noscript></head><body><br>x</body></html>", Some("<body><br>x</body>"));
        inert_inner_html!("<noscript><br>x</noscript>", "<noscript><br>x</noscript>");
        inert_document!("<noscript><body>x", "<html><head><noscript></noscript></head><body>x</body></html>", Some("<body>x</body>"));
        inert_inner_html!("<noscript><body>x", "<noscript>x</noscript>");
        inert_document!("<noscript><input><p>x</noscript>", "<html><head><noscript></noscript></head><body><input><p>x</p></body></html>", Some("<body><input><p>x</p></body>"));
        inert_inner_html!("<noscript><input><p>x</noscript>", "<noscript><input><p>x</p></noscript>");
        inert_document!("<noscript><image src=a>", "<html><head><noscript></noscript></head><body><img src=\"a\"></body></html>", Some("<body><img src=\"a\"></body>"));
        inert_inner_html!("<noscript><image src=a>", "<noscript><img src=\"a\"></noscript>");
        inert_document!("<noscript><template><td>x</template></noscript>", "<html><head><noscript></noscript><template><td>x</td></template></head><body></body></html>", Some("<body></body>"));
        inert_inner_html!("<noscript><template><td>x</template></noscript>", "<noscript><template><td>x</td></template></noscript>");
        inert_document!("<noscript><frameset><frame src=a>", "<html><head><noscript></noscript></head><frameset><frame src=\"a\"></frameset></html>", Some("<frameset><frame src=\"a\"></frameset>"));
        inert_inner_html!("<noscript><frameset><frame src=a>", "<noscript></noscript>");
        inert_document!("<noscript><html><p>x</noscript>", "<html><head><noscript></noscript></head><body><p>x</p></body></html>", Some("<body><p>x</p></body>"));
        inert_inner_html!("<noscript><html><p>x</noscript>", "<noscript><p>x</p></noscript>");
        inert_document!("<noscript><div></noscript><p>x", "<html><head><noscript></noscript></head><body><div><p>x</p></div></body></html>", Some("<body><div><p>x</p></div></body>"));
        inert_inner_html!("<noscript><div></noscript><p>x", "<noscript><div><p>x</p></div></noscript>");
        inert_document!("<noscript></head><p>x", "<html><head><noscript></noscript></head><body><p>x</p></body></html>", Some("<body><p>x</p></body>"));
        inert_inner_html!("<noscript></head><p>x", "<noscript><p>x</p></noscript>");
        inert_document!("<noscript></br><p>x", "<html><head><noscript></noscript></head><body><br><p>x</p></body></html>", Some("<body><br><p>x</p></body>"));
        inert_inner_html!("<noscript></br><p>x", "<noscript><br><p>x</p></noscript>");
        inert_document!("<noscript><style></noscript>x</style><p>y", "<html><head><noscript><style></noscript>x</style></noscript></head><body><p>y</p></body></html>", Some("<body><p>y</p></body>"));
        inert_inner_html!("<noscript><style></noscript>x</style><p>y", "<noscript><style></noscript>x</style><p>y</p></noscript>");
        inert_document!("<noscript><link><p>x</noscript><p>z", "<html><head><noscript><link></noscript></head><body><p>x</p><p>z</p></body></html>", Some("<body><p>x</p><p>z</p></body>"));
        inert_inner_html!("<noscript><link><p>x</noscript><p>z", "<noscript><link><p>x</p><p>z</p></noscript>");
        inert_document!("<head><noscript><p>x</noscript></head><p>y", "<html><head><noscript></noscript></head><body><p>x</p><p>y</p></body></html>", Some("<body><p>x</p><p>y</p></body>"));
        inert_inner_html!("<head><noscript><p>x</noscript></head><p>y", "<noscript><p>x</p><p>y</p></noscript>");
        inert_document!("<head><noscript> <link> </noscript></head>", "<html><head><noscript> <link> </noscript></head><body></body></html>", Some("<body></body>"));
        inert_inner_html!("<head><noscript> <link> </noscript></head>", "<noscript> <link> </noscript>");
        inert_document!("<noscript><textarea>a</noscript>b</textarea><p>c", "<html><head><noscript></noscript></head><body><textarea>a&lt;/noscript&gt;b</textarea><p>c</p></body></html>", Some("<body><textarea>a&lt;/noscript&gt;b</textarea><p>c</p></body>"));
        inert_inner_html!("<noscript><textarea>a</noscript>b</textarea><p>c", "<noscript><textarea>a&lt;/noscript&gt;b</textarea><p>c</p></noscript>");
        inert_document!("<noscript><script></noscript><p>x", "<html><head><noscript></noscript><script></noscript><p>x</script></head><body></body></html>", Some("<body></body>"));
        inert_inner_html!("<noscript><script></noscript><p>x", "<noscript><script></noscript><p>x</script></noscript>");
        inert_document!("<noscript><svg><p>x</svg></noscript>y", "<html><head><noscript></noscript></head><body><svg></svg><p>xy</p></body></html>", Some("<body><svg></svg><p>xy</p></body>"));
        inert_inner_html!("<noscript><svg><p>x</svg></noscript>y", "<noscript><svg></svg><p>xy</p></noscript>");
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    #[test]
    fn codex13_image_start_tag_and_br_end_tag_follow_chrome_159() {
        // Chrome 159 (codex13d_159.py): an `image` start tag handled by the
        // HTML rules is an `img` with the same attributes, and stays an
        // `image` in SVG and MathML; `</br>` acts as a `<br>` start tag, and
        // before the body it leaves the head and creates the body first.
        // Left out: 9 case(s) that need foster parenting (not modeled yet).
        let mut failures = Vec::new();
        macro_rules! check {
            ($markup:expr, $doc:expr) => {
                let doc = parse_html(&format!("<!doctype html><body>{}", $markup));
                let actual = doc.inner_html(doc.body().unwrap());
                if actual != $doc {
                    failures.push(format!(
                        "{}\n  doc: {}\n   vs: {}", $markup, actual, $doc
                    ));
                }
            };
        }
        macro_rules! in_context {
            ($markup:expr, $ctx:expr, $expected:expr) => {
                let context = FragmentContext {
                    namespace: Namespace::Html,
                    tag_name: $ctx,
                    attrs: &[],
                };
                let fragment = parse_fragment_with_context($markup, context);
                let actual = fragment.inner_html(fragment.root());
                if actual != $expected {
                    failures.push(format!("{} [{}]\n  got: {}\n   vs: {}", $markup, $ctx, actual, $expected));
                }
            };
        }
        macro_rules! inner_html_of {
            ($ctx:expr, $markup:expr, $expected:expr) => {
                let mut doc = Document::new();
                let el = doc.create_element($ctx, Namespace::Html, Vec::new());
                doc.set_inner_html(el, $markup);
                let actual = doc.inner_html(el);
                if actual != $expected {
                    failures.push(format!("{} [innerHTML of {}]\n  got: {}\n   vs: {}", $markup, $ctx, actual, $expected));
                }
            };
        }
        macro_rules! document {
            ($markup:expr, $expected:expr) => {
                let doc = parse_html(&format!("<!doctype html>{}", $markup));
                let html = doc.document_element().unwrap();
                let actual = doc.outer_html(html);
                if actual != $expected {
                    failures.push(format!("{} (document)\n  got: {}\n   vs: {}", $markup, actual, $expected));
                }
            };
        }
        check!("<image src=a>", "<img src=\"a\">");
        check!("<head><image src=a></head>", "<img src=\"a\">");
        check!("<p>q<image src=a>", "<p>q<img src=\"a\"></p>");
        check!("<image src=a></image>x", "<img src=\"a\">x");
        check!("<IMAGE SRC=A>", "<img src=\"A\">");
        check!("<image/>x", "<img>x");
        check!("<image\n src=a	alt=b>", "<img src=\"a\" alt=\"b\">");
        check!("<template><image src=a></template>", "<template><img src=\"a\"></template>");
        check!("<svg><image src=a></svg>", "<svg><image src=\"a\"></image></svg>");
        check!("<svg><image src=a></image></svg>", "<svg><image src=\"a\"></image></svg>");
        check!("<math><image src=a></math>", "<math><image src=\"a\"></image></math>");
        check!("<svg><foreignObject><image src=a></foreignObject></svg>", "<svg><foreignObject><img src=\"a\"></foreignObject></svg>");
        check!("<svg><desc><image src=a></desc></svg>", "<svg><desc><img src=\"a\"></desc></svg>");
        check!("<math><mtext><image src=a></mtext></math>", "<math><mtext><img src=\"a\"></mtext></math>");
        check!("<math><annotation-xml encoding=\"text/html\"><image src=a></annotation-xml></math>", "<math><annotation-xml encoding=\"text/html\"><img src=\"a\"></annotation-xml></math>");
        check!("<select><image src=a></select>", "<select><img src=\"a\"></select>");
        check!("<select><option><image src=a></select>", "<select><option><img src=\"a\"></option></select>");
        check!("<frameset><image src=a></frameset>", "<img src=\"a\">");
        check!("<textarea><image src=a></textarea>", "<textarea>&lt;image src=a&gt;</textarea>");
        check!("<title><image src=a></title>", "<title>&lt;image src=a&gt;</title>");
        check!("<xmp><image src=a></xmp>", "<xmp><image src=a></xmp>");
        check!("<button><image src=a></button>", "<button><img src=\"a\"></button>");
        check!("<table><tr><td><image src=a></table>", "<table><tbody><tr><td><img src=\"a\"></td></tr></tbody></table>");
        check!("<colgroup><image src=a>", "<img src=\"a\">");
        in_context!("<image src=a>", "div", "<img src=\"a\">");
        inner_html_of!("template", "<image src=a>", "<img src=\"a\">");
        in_context!("<image src=a>", "svg", "<img src=\"a\">");
        in_context!("<image src=a>", "select", "<img src=\"a\">");
        in_context!("<head><image src=a></head>", "div", "<img src=\"a\">");
        inner_html_of!("template", "<head><image src=a></head>", "<img src=\"a\">");
        in_context!("<head><image src=a></head>", "svg", "<img src=\"a\">");
        in_context!("<head><image src=a></head>", "select", "<img src=\"a\">");
        in_context!("<p>q<image src=a>", "div", "<p>q<img src=\"a\"></p>");
        inner_html_of!("template", "<p>q<image src=a>", "<p>q<img src=\"a\"></p>");
        in_context!("<p>q<image src=a>", "svg", "<p>q<img src=\"a\"></p>");
        in_context!("<p>q<image src=a>", "select", "<p>q<img src=\"a\"></p>");
        in_context!("<image src=a></image>x", "div", "<img src=\"a\">x");
        inner_html_of!("template", "<image src=a></image>x", "<img src=\"a\">x");
        in_context!("<image src=a></image>x", "svg", "<img src=\"a\">x");
        in_context!("<image src=a></image>x", "select", "<img src=\"a\">x");
        in_context!("<IMAGE SRC=A>", "div", "<img src=\"A\">");
        inner_html_of!("template", "<IMAGE SRC=A>", "<img src=\"A\">");
        in_context!("<IMAGE SRC=A>", "svg", "<img src=\"A\">");
        in_context!("<IMAGE SRC=A>", "select", "<img src=\"A\">");
        in_context!("<image/>x", "div", "<img>x");
        inner_html_of!("template", "<image/>x", "<img>x");
        in_context!("<image/>x", "svg", "<img>x");
        in_context!("<image/>x", "select", "<img>x");
        in_context!("<image\n src=a	alt=b>", "div", "<img src=\"a\" alt=\"b\">");
        inner_html_of!("template", "<image\n src=a	alt=b>", "<img src=\"a\" alt=\"b\">");
        in_context!("<image\n src=a	alt=b>", "svg", "<img src=\"a\" alt=\"b\">");
        in_context!("<image\n src=a	alt=b>", "select", "<img src=\"a\" alt=\"b\">");
        in_context!("<template><image src=a></template>", "div", "<template><img src=\"a\"></template>");
        inner_html_of!("template", "<template><image src=a></template>", "<template><img src=\"a\"></template>");
        in_context!("<template><image src=a></template>", "svg", "<template><img src=\"a\"></template>");
        in_context!("<template><image src=a></template>", "select", "<template><img src=\"a\"></template>");
        in_context!("<svg><image src=a></svg>", "div", "<svg><image src=\"a\"></image></svg>");
        inner_html_of!("template", "<svg><image src=a></svg>", "<svg><image src=\"a\"></image></svg>");
        in_context!("<svg><image src=a></svg>", "svg", "<svg><image src=\"a\"></image></svg>");
        in_context!("<svg><image src=a></svg>", "select", "<svg><image src=\"a\"></image></svg>");
        in_context!("<math><image src=a></math>", "div", "<math><image src=\"a\"></image></math>");
        inner_html_of!("template", "<math><image src=a></math>", "<math><image src=\"a\"></image></math>");
        in_context!("<math><image src=a></math>", "svg", "<math><image src=\"a\"></image></math>");
        in_context!("<math><image src=a></math>", "select", "<math><image src=\"a\"></image></math>");
        in_context!("<svg><foreignObject><image src=a></foreignObject></svg>", "div", "<svg><foreignObject><img src=\"a\"></foreignObject></svg>");
        inner_html_of!("template", "<svg><foreignObject><image src=a></foreignObject></svg>", "<svg><foreignObject><img src=\"a\"></foreignObject></svg>");
        in_context!("<svg><foreignObject><image src=a></foreignObject></svg>", "svg", "<svg><foreignObject><img src=\"a\"></foreignObject></svg>");
        in_context!("<svg><foreignObject><image src=a></foreignObject></svg>", "select", "<svg><foreignObject><img src=\"a\"></foreignObject></svg>");
        in_context!("<select><image src=a></select>", "div", "<select><img src=\"a\"></select>");
        inner_html_of!("template", "<select><image src=a></select>", "<select><img src=\"a\"></select>");
        in_context!("<select><image src=a></select>", "svg", "<select><img src=\"a\"></select>");
        in_context!("<select><image src=a></select>", "select", "<img src=\"a\">");
        in_context!("<title><image src=a></title>", "div", "<title>&lt;image src=a&gt;</title>");
        inner_html_of!("template", "<title><image src=a></title>", "<title>&lt;image src=a&gt;</title>");
        in_context!("<title><image src=a></title>", "svg", "<title>&lt;image src=a&gt;</title>");
        in_context!("<title><image src=a></title>", "select", "<title>&lt;image src=a&gt;</title>");
        in_context!("<table><tr><td><image src=a></table>", "div", "<table><tbody><tr><td><img src=\"a\"></td></tr></tbody></table>");
        inner_html_of!("template", "<table><tr><td><image src=a></table>", "<table><tbody><tr><td><img src=\"a\"></td></tr></tbody></table>");
        in_context!("<table><tr><td><image src=a></table>", "svg", "<table><tbody><tr><td><img src=\"a\"></td></tr></tbody></table>");
        in_context!("<table><tr><td><image src=a></table>", "select", "<table><tbody><tr><td><img src=\"a\"></td></tr></tbody></table>");
        document!("<head><image src=a></head><p>x", "<html><head></head><body><img src=\"a\"><p>x</p></body></html>");
        check!("</br>x", "<br>x");
        check!("<head></br>x", "<br>x");
        check!("<head></head></br>x", "<br>x");
        check!("<head></head></br>x</head>y", "<br>xy");
        check!("<html></br>x", "<br>x");
        check!("<frameset></br>x</frameset>", "<br>x");
        check!("<frameset><frame src=a></frameset></br>x", "<br>x");
        check!("<head></head><html></br>x", "<br>x");
        check!("</br>", "<br>");
        check!(" </br>x", " <br>x");
        check!("<!--c--></br>x", "<!--c--><br>x");
        check!("<table><tr><td></br>", "<table><tbody><tr><td><br></td></tr></tbody></table>");
        check!("<select></br>x", "<select><br>x</select>");
        check!("<template></br></template>", "<template></template>");
        check!("<svg></br>x", "<svg></svg><br>x");
        in_context!("<head></head><html></br>x", "div", "<br>x");
        inner_html_of!("template", "<head></head><html></br>x", "<br>x");
        in_context!("<head></head><html></br>x", "select", "<br>x");
        in_context!("<table><tr><td></br>", "div", "<table><tbody><tr><td><br></td></tr></tbody></table>");
        inner_html_of!("template", "<table><tr><td></br>", "<table><tbody><tr><td><br></td></tr></tbody></table>");
        in_context!("<table><tr><td></br>", "select", "<table><tbody><tr><td><br></td></tr></tbody></table>");
        in_context!("<select></br>x", "div", "<select><br>x</select>");
        inner_html_of!("template", "<select></br>x", "<select><br>x</select>");
        in_context!("<select></br>x", "select", "<br>x");
        in_context!("<template></br></template>", "div", "<template></template>");
        inner_html_of!("template", "<template></br></template>", "<template></template>");
        in_context!("<template></br></template>", "select", "<template></template>");
        in_context!("<svg></br>x", "div", "<svg></svg><br>x");
        inner_html_of!("template", "<svg></br>x", "<svg></svg><br>x");
        in_context!("<svg></br>x", "select", "<svg></svg><br>x");
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    // CODEX13-TESTS-END
    // CODEX14-TESTS-START
    #[test]
    fn codex14_basefont_and_bgsound_are_head_tags_like_chrome_159() {
        // Chrome 159 (codex14_159.py): `basefont` and `bgsound` are head tags.
        // They stay in the head and keep a later `frameset` possible, so a
        // `textarea` after them is still raw text in the body; a fragment
        // treats them the same way in a `div` and in a template.
        let mut failures = Vec::new();
        macro_rules! document {
            ($markup:expr, $expected:expr) => {
                let doc = parse_html(&format!("<!doctype html>{}", $markup));
                let html = doc.document_element().unwrap();
                let actual = doc.outer_html(html);
                if actual != $expected {
                    failures.push(format!("{} (document)\n  got: {}\n   vs: {}", $markup, actual, $expected));
                }
            };
        }
        macro_rules! in_context {
            ($markup:expr, $ctx:expr, $expected:expr) => {
                // `innerHTML` of a `createElement(ctx)` element: even an `svg`
                // context lies in the HTML namespace here.
                let context = FragmentContext {
                    namespace: Namespace::Html,
                    tag_name: $ctx,
                    attrs: &[],
                };
                let fragment = parse_fragment_with_context($markup, context);
                let actual = fragment.inner_html(fragment.root());
                if actual != $expected {
                    failures.push(format!("{} [{}]\n  got: {}\n   vs: {}", $markup, $ctx, actual, $expected));
                }
            };
        }
        macro_rules! inner_html_of {
            ($markup:expr, $expected:expr) => {{
                let mut doc = Document::new();
                let template = doc.create_element("template", Namespace::Html, Vec::new());
                doc.set_inner_html(template, $markup);
                let actual = doc.inner_html(template);
                if actual != $expected {
                    failures.push(format!(
                        "{} [innerHTML of a template]\n  got: {}\n   vs: {}", $markup, actual, $expected
                    ));
                }
            }};
        }
        document!("<head><basefont></head><p>x", "<html><head><basefont></head><body><p>x</p></body></html>");
        document!("<head><basefont><p>x", "<html><head><basefont></head><body><p>x</p></body></html>");
        document!("<basefont><frameset><frame src=a>", "<html><head><basefont></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head><basefont></head><frameset><frame src=a>", "<html><head><basefont></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head><basefont><frameset><frame src=a>", "<html><head><basefont></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<bgsound><frameset><frame src=a>", "<html><head><bgsound></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head><bgsound src=x></head> <frameset><frame src=a>", "<html><head><bgsound src=\"x\"></head> <frameset><frame src=\"a\"></frameset></html>");
        document!("<head><basefont><textarea>a<b>c</textarea>", "<html><head><basefont></head><body><textarea>a&lt;b&gt;c</textarea></body></html>");
        document!("<head><basefont></head><textarea>a<b>c</textarea>", "<html><head><basefont></head><body><textarea>a&lt;b&gt;c</textarea></body></html>");
        document!("<basefont><frameset><frame src=a><textarea>a<b>c</textarea>", "<html><head><basefont></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<basefont><title>t</title><p>x", "<html><head><basefont><title>t</title></head><body><p>x</p></body></html>");
        document!("<basefont>x<frameset><frame src=a>", "<html><head><basefont></head><body>x</body></html>");
        document!("<head><basefont><link><frameset><frame src=a>", "<html><head><basefont><link></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head><basefont/></head><frameset><frame src=a>", "<html><head><basefont></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head><basefont><body><frameset><frame src=a>", "<html><head><basefont></head><body></body></html>");
        document!("<head><basefont><script></script><frameset><frame src=a>", "<html><head><basefont><script></script></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<style></style><basefont><frameset><frame src=a>", "<html><head><style></style><basefont></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<basefont><p>x<frameset><frame src=a>", "<html><head><basefont></head><body><p>x</p></body></html>");
        document!("<head><basefont id=b></head><p>x", "<html><head><basefont id=\"b\"></head><body><p>x</p></body></html>");
        document!("<head><basefont><noframes>a</noframes><frameset><frame src=a>", "<html><head><basefont><noframes>a</noframes></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head><basefont><template></template><frameset><frame src=a>", "<html><head><basefont><template></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head><basefont><style></style><frameset><frame src=a>", "<html><head><basefont><style></style></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head><basefont><meta charset=x><frameset><frame src=a>", "<html><head><basefont><meta charset=\"x\"></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head><basefont><div></div><frameset><frame src=a>", "<html><head><basefont></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head><basefont><br><frameset><frame src=a>", "<html><head><basefont></head><body><br></body></html>");
        document!("<bgsound><textarea>a<b>c</textarea>", "<html><head><bgsound></head><body><textarea>a&lt;b&gt;c</textarea></body></html>");
        document!("<basefont><input><frameset><frame src=a>", "<html><head><basefont></head><body><input></body></html>");
        document!("<link><frameset><frame src=a>", "<html><head><link></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<meta><frameset><frame src=a>", "<html><head><meta></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head><basefont></head><!--c--><frameset><frame src=a>", "<html><head><basefont></head><!--c--><frameset><frame src=\"a\"></frameset></html>");
        document!("<head><basefont></head> <frameset><frame src=a>", "<html><head><basefont></head> <frameset><frame src=\"a\"></frameset></html>");
        in_context!("<head><basefont><textarea>a<b>c</textarea>", "div", "<basefont><textarea>a&lt;b&gt;c</textarea>");
        inner_html_of!("<head><basefont><textarea>a<b>c</textarea>", "<basefont><textarea>a&lt;b&gt;c</textarea>");
        in_context!("<head><basefont></head><textarea>a<b>c</textarea>", "div", "<basefont><textarea>a&lt;b&gt;c</textarea>");
        inner_html_of!("<head><basefont></head><textarea>a<b>c</textarea>", "<basefont><textarea>a&lt;b&gt;c</textarea>");
        in_context!("<basefont><input><frameset><frame src=a>", "div", "<basefont><input>");
        inner_html_of!("<basefont><input><frameset><frame src=a>", "<basefont><input>");
        in_context!("<basefont><p>x", "div", "<basefont><p>x</p>");
        inner_html_of!("<basefont><p>x", "<basefont><p>x</p>");
        in_context!("<basefont>", "div", "<basefont>");
        inner_html_of!("<basefont>", "<basefont>");
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    #[test]
    fn codex14_frameset_ok_flag_follows_chrome_159() {
        // Chrome 159 (codex14b_159.py ... codex14e_159.py, codex14g_159.py):
        // a `frameset` is taken while the body is not open,
        // and in the body only while the frameset-ok flag is set. The flag is
        // cleared by non-space text outside template contents and by the start
        // tags the HTML rules handle (`body button dd dt hr iframe img input`
        // but not a hidden one, `li pre listing plaintext select table
        // textarea object applet marquee embed keygen wbr area br xmp image`)
        // and by a `template` in the body; whitespace, comments, the other
        // tags (`div`, `p`, `svg`, the head tags, `noscript`) and everything
        // inside template contents keep it.
        // Left out: 1 case(s) that need foster parenting (not modeled yet).
        // Not included: 2 case(s) with an executing `document.write` in a script are left out:
        // the written nodes open the body.
        let mut failures = Vec::new();
        macro_rules! document {
            ($markup:expr, $expected:expr) => {
                let doc = parse_html(&format!("<!doctype html>{}", $markup));
                let html = doc.document_element().unwrap();
                let actual = doc.outer_html(html);
                if actual != $expected {
                    failures.push(format!("{} (document)\n  got: {}\n   vs: {}", $markup, actual, $expected));
                }
            };
        }
        document!("<head></head><address></address><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><article></article><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><aside></aside><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><blockquote></blockquote><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><body></body><frameset><frame src=a>", "<html><head></head><body></body></html>");
        document!("<head></head><button></button><frameset><frame src=a>", "<html><head></head><body><button></button></body></html>");
        document!("<head></head><canvas></canvas><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><caption></caption><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><center></center><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><details></details><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><dialog></dialog><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><dir></dir><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><div></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><dl></dl><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><dt></dt><frameset><frame src=a>", "<html><head></head><body><dt></dt></body></html>");
        document!("<head></head><dd></dd><frameset><frame src=a>", "<html><head></head><body><dd></dd></body></html>");
        document!("<head></head><fieldset></fieldset><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><figcaption></figcaption><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><figure></figure><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><footer></footer><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><form></form><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><h1></h1><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><h2></h2><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><h3></h3><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><h4></h4><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><h5></h5><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><h6></h6><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><header></header><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><hgroup></hgroup><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><hr><frameset><frame src=a>", "<html><head></head><body><hr></body></html>");
        document!("<head></head><i></i><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><iframe></iframe><frameset><frame src=a>", "<html><head></head><body><iframe></iframe></body></html>");
        document!("<head></head><img><frameset><frame src=a>", "<html><head></head><body><img></body></html>");
        document!("<head></head><input><frameset><frame src=a>", "<html><head></head><body><input></body></html>");
        document!("<head></head><ins></ins><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><kbd></kbd><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><label></label><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><legend></legend><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><li></li><frameset><frame src=a>", "<html><head></head><body><li></li></body></html>");
        document!("<head></head><main></main><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><mark></mark><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><menu></menu><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><nav></nav><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><ol></ol><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><optgroup></optgroup><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><option></option><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><output></output><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><p></p><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><pre></pre><frameset><frame src=a>", "<html><head></head><body><pre></pre></body></html>");
        document!("<head></head><listing></listing><frameset><frame src=a>", "<html><head></head><body><listing></listing></body></html>");
        document!("<head></head><plaintext></plaintext><frameset><frame src=a>", "<html><head></head><body><plaintext></plaintext><frameset><frame src=a></plaintext></body></html>");
        document!("<head></head><q></q><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><rp></rp><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><rt></rt><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><ruby></ruby><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><s></s><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><section></section><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><select></select><frameset><frame src=a>", "<html><head></head><body><select></select></body></html>");
        document!("<head></head><slot></slot><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><small></small><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><span></span><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><strong></strong><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><sub></sub><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><summary></summary><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><sup></sup><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><table></table><frameset><frame src=a>", "<html><head></head><body><table></table></body></html>");
        document!("<head></head><tbody></tbody><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><td></td><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><tfoot></tfoot><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><th></th><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><thead></thead><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><tr></tr><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><template></template><frameset><frame src=a>", "<html><head><template></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><textarea></textarea><frameset><frame src=a>", "<html><head></head><body><textarea></textarea></body></html>");
        document!("<head></head><u></u><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><ul></ul><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><var></var><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><video></video><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><audio></audio><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><picture></picture><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><source><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><track><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><svg></svg><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><math></math><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><object></object><frameset><frame src=a>", "<html><head></head><body><object></object></body></html>");
        document!("<head></head><embed><frameset><frame src=a>", "<html><head></head><body><embed></body></html>");
        document!("<head></head><keygen><frameset><frame src=a>", "<html><head></head><body><keygen></body></html>");
        document!("<head></head><wbr><frameset><frame src=a>", "<html><head></head><body><wbr></body></html>");
        document!("<head></head><area><frameset><frame src=a>", "<html><head></head><body><area></body></html>");
        document!("<head></head><br><frameset><frame src=a>", "<html><head></head><body><br></body></html>");
        document!("<head></head><base><frameset><frame src=a>", "<html><head><base></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><basefont><frameset><frame src=a>", "<html><head><basefont></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><bgsound><frameset><frame src=a>", "<html><head><bgsound></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><link><frameset><frame src=a>", "<html><head><link></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><meta><frameset><frame src=a>", "<html><head><meta></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><noframes></noframes><frameset><frame src=a>", "<html><head><noframes></noframes></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><script></script><frameset><frame src=a>", "<html><head><script></script></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><style></style><frameset><frame src=a>", "<html><head><style></style></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><title></title><frameset><frame src=a>", "<html><head><title></title></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><noscript></noscript><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><frame><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><frameset></frameset><frameset><frame src=a>", "<html><head></head><frameset></frameset></html>");
        document!("<head></head><head></head><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><xmp></xmp><frameset><frame src=a>", "<html><head></head><body><xmp></xmp></body></html>");
        document!("<head></head><big></big><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><strike></strike><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><tt></tt><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><code></code><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><em></em><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><abbr></abbr><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><bdo></bdo><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><cite></cite><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><dfn></dfn><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><samp></samp><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><time></time><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><custom-el></custom-el><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><a></a><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><b></b><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><font></font><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><nobr></nobr><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><del></del><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><acronym></acronym><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><marquee></marquee><frameset><frame src=a>", "<html><head></head><body><marquee></marquee></body></html>");
        document!("<head></head><applet></applet><frameset><frame src=a>", "<html><head></head><body><applet></applet></body></html>");
        document!("<head></head><param></param><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><isindex></isindex><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><spacer></spacer><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<template>x</template><frameset><frame src=a>", "<html><head><template>x</template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<template> </template><frameset><frame src=a>", "<html><head><template> </template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<template><p>x</p></template><frameset><frame src=a>", "<html><head><template><p>x</p></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<template><div></div></template><frameset><frame src=a>", "<html><head><template><div></div></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<template><br></template><frameset><frame src=a>", "<html><head><template><br></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<template><input type=hidden></template><frameset><frame src=a>", "<html><head><template><input type=\"hidden\"></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<svg>x</svg><frameset><frame src=a>", "<html><head></head><body><svg>x</svg></body></html>");
        document!("<svg> </svg><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<svg><desc>x</desc></svg><frameset><frame src=a>", "<html><head></head><body><svg><desc>x</desc></svg></body></html>");
        document!("<math><mi>x</mi></math><frameset><frame src=a>", "<html><head></head><body><math><mi>x</mi></math></body></html>");
        document!("<svg><foreignObject><br></foreignObject></svg><frameset><frame src=a>", "<html><head></head><body><svg><foreignObject><br></foreignObject></svg></body></html>");
        document!("<svg><foreignObject><div></div></foreignObject></svg><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<svg><image></svg><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<svg><foreignObject><img></foreignObject></svg><frameset><frame src=a>", "<html><head></head><body><svg><foreignObject><img></foreignObject></svg></body></html>");
        document!("<svg><desc><input type=hidden></desc></svg><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<svg><desc><p>x</p></desc></svg><frameset><frame src=a>", "<html><head></head><body><svg><desc><p>x</p></desc></svg></body></html>");
        document!("<math><mtext><input type=hidden></mtext></math><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div><!--c--></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div><template><br></template></div><frameset><frame src=a>", "<html><head></head><body><div><template><br></template></div></body></html>");
        document!("<input type=hidden><div></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<body onload=x><frameset><frame src=a>", "<html><head></head><body onload=\"x\"></body></html>");
        document!("<html onload=x><div></div><frameset><frame src=a>", "<html onload=\"x\"><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<input TYPE=HIDDEN><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<input type=\" hidden \"><frameset><frame src=a>", "<html><head></head><body><input type=\" hidden \"></body></html>");
        document!("<input type=hidden type=text><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<input type=text type=hidden><frameset><frame src=a>", "<html><head></head><body><input type=\"text\"></body></html>");
        document!("<input type=Hidden><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<input type = hidden ><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<input value=hidden><frameset><frame src=a>", "<html><head></head><body><input value=\"hidden\"></body></html>");
        document!("<input type=\"\"><frameset><frame src=a>", "<html><head></head><body><input type=\"\"></body></html>");
        document!("<keygen/><frameset><frame src=a>", "<html><head></head><body><keygen></body></html>");
        document!("<wbr/><frameset><frame src=a>", "<html><head></head><body><wbr></body></html>");
        document!("<iframe src=a></iframe><frameset><frame src=a>", "<html><head></head><body><iframe src=\"a\"></iframe></body></html>");
        document!("<noscript><br></noscript><frameset><frame src=a>", "<html><head><noscript><br></noscript></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div></div><input type=hidden><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<a href=x><div></div></a><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<form><input type=hidden></form><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><spacer></spacer><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><custom-el><br></custom-el><frameset><frame src=a>", "<html><head></head><body><custom-el><br></custom-el></body></html>");
        document!("<head></head><select><input type=hidden></select><frameset><frame src=a>", "<html><head></head><body><select></select><input type=\"hidden\"></body></html>");
        document!("<head></head><table><input type=hidden></table><frameset><frame src=a>", "<html><head></head><body><table><input type=\"hidden\"></table></body></html>");
        document!("<head></head><colgroup><input type=hidden></colgroup><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><li><div></div></li><frameset><frame src=a>", "<html><head></head><body><li><div></div></li></body></html>");
        document!("<head></head><dl><dt></dt><dd></dd></dl><frameset><frame src=a>", "<html><head></head><body><dl><dt></dt><dd></dd></dl></body></html>");
        document!("<head></head><menu><li></li></menu><frameset><frame src=a>", "<html><head></head><body><menu><li></li></menu></body></html>");
        document!("<head></head><textarea></textarea><input type=hidden><frameset><frame src=a>", "<html><head></head><body><textarea></textarea><input type=\"hidden\"></body></html>");
        document!("<head></head><div><textarea></textarea></div><frameset><frame src=a>", "<html><head></head><body><div><textarea></textarea></div></body></html>");
        document!("<head></head><div><li></li></div><frameset><frame src=a>", "<html><head></head><body><div><li></li></div></body></html>");
        document!("<head></head><div><hr></hr></div><frameset><frame src=a>", "<html><head></head><body><div><hr></div></body></html>");
        document!("<head></head><div><wbr></div><frameset><frame src=a>", "<html><head></head><body><div><wbr></div></body></html>");
        document!("<head></head><div><area></div><frameset><frame src=a>", "<html><head></head><body><div><area></div></body></html>");
        document!("<head></head><div><embed></div><frameset><frame src=a>", "<html><head></head><body><div><embed></div></body></html>");
        document!("<head></head><div><marquee></marquee></div><frameset><frame src=a>", "<html><head></head><body><div><marquee></marquee></div></body></html>");
        document!("<head></head><div><object></object></div><frameset><frame src=a>", "<html><head></head><body><div><object></object></div></body></html>");
        document!("<head></head><div><applet></applet></div><frameset><frame src=a>", "<html><head></head><body><div><applet></applet></div></body></html>");
        document!("<head></head><div><button></button></div><frameset><frame src=a>", "<html><head></head><body><div><button></button></div></body></html>");
        document!("<head></head><div><pre></pre></div><frameset><frame src=a>", "<html><head></head><body><div><pre></pre></div></body></html>");
        document!("<head></head><div><listing></listing></div><frameset><frame src=a>", "<html><head></head><body><div><listing></listing></div></body></html>");
        document!("<head></head><div><xmp></xmp></div><frameset><frame src=a>", "<html><head></head><body><div><xmp></xmp></div></body></html>");
        document!("<head></head><div><iframe></iframe></div><frameset><frame src=a>", "<html><head></head><body><div><iframe></iframe></div></body></html>");
        document!("<head></head><div><select></select></div><frameset><frame src=a>", "<html><head></head><body><div><select></select></div></body></html>");
        document!("<head></head><div><table></table></div><frameset><frame src=a>", "<html><head></head><body><div><table></table></div></body></html>");
        document!("<head></head><div><img></div><frameset><frame src=a>", "<html><head></head><body><div><img></div></body></html>");
        document!("<head></head><div><keygen></div><frameset><frame src=a>", "<html><head></head><body><div><keygen></div></body></html>");
        document!("<head></head><div><input></div><frameset><frame src=a>", "<html><head></head><body><div><input></div></body></html>");
        document!("<head></head><div><input type=HIDDEN></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><div><svg><br></svg></div><frameset><frame src=a>", "<html><head></head><body><div><svg></svg><br></div></body></html>");
        document!("<head></head><div><svg><rect/></svg></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><div><math><mo>x</mo></math></div><frameset><frame src=a>", "<html><head></head><body><div><math><mo>x</mo></math></div></body></html>");
        document!("<frameset><frame src=a><input type=hidden><frame src=b>", "<html><head></head><frameset><frame src=\"a\"><frame src=\"b\"></frameset></html>");
        document!("<frameset><frame src=a><div></div><frame src=b>", "<html><head></head><frameset><frame src=\"a\"><frame src=\"b\"></frameset></html>");
        document!("<frameset><frame src=a><br><frame src=b>", "<html><head></head><frameset><frame src=\"a\"><frame src=\"b\"></frameset></html>");
        document!("<head></head><div></div><frameset><frame src=a></frameset><frameset><frame src=b>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><div></div><frameset><frame src=a></frameset><p>x", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><div></div><frameset></frameset><noframes>a</noframes>", "<html><head></head><frameset></frameset><noframes>a</noframes></html>");
        document!("<head></head><div></div></frameset>", "<html><head></head><body><div></div></body></html>");
        document!("<head></head><div></div><frameset>", "<html><head></head><frameset></frameset></html>");
        document!("<template><br></template><div></div><frameset><frame src=a>", "<html><head><template><br></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<template>x</template><div></div><frameset><frame src=a>", "<html><head><template>x</template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<template> </template><div></div><frameset><frame src=a>", "<html><head><template> </template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<template><p>x</p></template><div></div><frameset><frame src=a>", "<html><head><template><p>x</p></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<template><input type=hidden></template><div></div><frameset><frame src=a>", "<html><head><template><input type=\"hidden\"></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<template><table></table></template><div></div><frameset><frame src=a>", "<html><head><template><table></table></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<template><frameset><frame src=a></template><frameset><frame src=b>", "<html><head><template></template></head><frameset><frame src=\"b\"></frameset></html>");
        document!("<template><frameset><frame src=a></template><p>x", "<html><head><template></template></head><body><p>x</p></body></html>");
        document!("<template><div></div><frameset><frame src=a></template>x", "<html><head><template><div></div></template></head><body>x</body></html>");
        document!("<div><template><div></div></template></div><frameset><frame src=a>", "<html><head></head><body><div><template><div></div></template></div></body></html>");
        document!("<div><template> </template></div><frameset><frame src=a>", "<html><head></head><body><div><template> </template></div></body></html>");
        document!("<div><template><!--c--></template></div><frameset><frame src=a>", "<html><head></head><body><div><template><!--c--></template></div></body></html>");
        document!("<div><template><input type=hidden></template></div><frameset><frame src=a>", "<html><head></head><body><div><template><input type=\"hidden\"></template></div></body></html>");
        document!("<div><template><svg><rect/></svg></template></div><frameset><frame src=a>", "<html><head></head><body><div><template><svg><rect></rect></svg></template></div></body></html>");
        document!("<div><template><li></li></template></div><frameset><frame src=a>", "<html><head></head><body><div><template><li></li></template></div></body></html>");
        document!("<head><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head><script>/*x*/</script><div></div><frameset><frame src=a>", "<html><head><script>/*x*/</script></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<script>document.write(\"<div></div>\")</script><frameset><frame src=a>", "<html><head><script>document.write(\"<div></div>\")</script></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<svg><br></svg><frameset><frame src=a>", "<html><head></head><body><svg></svg><br></body></html>");
        document!("<head></head><button></button><frameset><frame src=a>", "<html><head></head><body><button></button></body></html>");
        document!("<head></head><button><input type=hidden></button><frameset><frame src=a>", "<html><head></head><body><button><input type=\"hidden\"></button></body></html>");
        document!("<head></head><table><input type=hidden></table><frameset><frame src=a>", "<html><head></head><body><table><input type=\"hidden\"></table></body></html>");
        document!("<frameset><frame src=a></frameset><div></div><frameset><frame src=b>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<frameset><frame src=a></frameset><noframes>a</noframes><frameset><frame src=b>", "<html><head></head><frameset><frame src=\"a\"></frameset><noframes>a</noframes></html>");
        document!("<div></div><frameset><frame src=a></frameset><p>x", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div></div><frameset><frame src=a></frameset></frameset><p>x", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div></div><frameset><frame src=a></frameset><input type=hidden><frameset><frame src=b>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div></div><frameset></frameset><div></div><frameset><frame src=a>", "<html><head></head><frameset></frameset></html>");
        document!("<p></p><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<p></p><frameset>", "<html><head></head><frameset></frameset></html>");
        document!("<a></a><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<form></form><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><li></li><frameset><frame src=a>", "<html><head></head><body><li></li></body></html>");
        document!("<head></head><dl><dd></dd></dl><frameset><frame src=a>", "<html><head></head><body><dl><dd></dd></dl></body></html>");
        document!("<head></head><dl><dt></dt></dl><frameset><frame src=a>", "<html><head></head><body><dl><dt></dt></dl></body></html>");
        document!("<head></head><optgroup></optgroup><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><option></option><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><td></td><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><caption></caption><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><col><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><frame><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><head></head><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><html></html><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><frameset></html><frameset><frame src=a>", "<html><head></head><frameset><frameset><frame src=\"a\"></frameset></frameset></html>");
        document!("<div></div><base href=a><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div><base href=a></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><base href=a><frameset><frame src=a>", "<html><head><base href=\"a\"></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<base href=a><frameset><frame src=a>", "<html><head><base href=\"a\"></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div></div><basefont><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div><basefont></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><basefont><frameset><frame src=a>", "<html><head><basefont></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<basefont><frameset><frame src=a>", "<html><head><basefont></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div></div><bgsound><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div><bgsound></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><bgsound><frameset><frame src=a>", "<html><head><bgsound></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<bgsound><frameset><frame src=a>", "<html><head><bgsound></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div></div><link><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div><link></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><link><frameset><frame src=a>", "<html><head><link></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<link><frameset><frame src=a>", "<html><head><link></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div></div><meta charset=x><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div><meta charset=x></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><meta charset=x><frameset><frame src=a>", "<html><head><meta charset=\"x\"></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<meta charset=x><frameset><frame src=a>", "<html><head><meta charset=\"x\"></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div></div><noframes>a</noframes><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div><noframes>a</noframes></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><noframes>a</noframes><frameset><frame src=a>", "<html><head><noframes>a</noframes></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<noframes>a</noframes><frameset><frame src=a>", "<html><head><noframes>a</noframes></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div></div><script>/*a*/</script><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div><script>/*a*/</script></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><script>/*a*/</script><frameset><frame src=a>", "<html><head><script>/*a*/</script></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<script>/*a*/</script><frameset><frame src=a>", "<html><head><script>/*a*/</script></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div></div><style>/*a*/</style><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div><style>/*a*/</style></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><style>/*a*/</style><frameset><frame src=a>", "<html><head><style>/*a*/</style></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<style>/*a*/</style><frameset><frame src=a>", "<html><head><style>/*a*/</style></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div></div><template>a</template><frameset><frame src=a>", "<html><head></head><body><div></div><template>a</template></body></html>");
        document!("<div><template>a</template></div><frameset><frame src=a>", "<html><head></head><body><div><template>a</template></div></body></html>");
        document!("<head></head><template>a</template><frameset><frame src=a>", "<html><head><template>a</template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<template>a</template><frameset><frame src=a>", "<html><head><template>a</template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div></div><title>t</title><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div><title>t</title></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><title>t</title><frameset><frame src=a>", "<html><head><title>t</title></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<title>t</title><frameset><frame src=a>", "<html><head><title>t</title></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div><template></template></div><frameset><frame src=a>", "<html><head></head><body><div><template></template></div></body></html>");
        document!("<span><template></template></span><frameset><frame src=a>", "<html><head></head><body><span><template></template></span></body></html>");
        document!("<template></template><div></div><frameset><frame src=a>", "<html><head><template></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div></div><template></template><frameset><frame src=a>", "<html><head></head><body><div></div><template></template></body></html>");
        document!("<div></div><template></template><div></div><frameset><frame src=a>", "<html><head></head><body><div></div><template></template><div></div></body></html>");
        document!("<div><template></template>x</div><frameset><frame src=a>", "<html><head></head><body><div><template></template>x</div></body></html>");
        document!("<template></template><template></template><frameset><frame src=a>", "<html><head><template></template><template></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><div><template></template></div><frameset><frame src=a>", "<html><head></head><body><div><template></template></div></body></html>");
        document!("<svg><template></template></svg><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<svg><desc><template></template></desc></svg><frameset><frame src=a>", "<html><head></head><body><svg><desc><template></template></desc></svg></body></html>");
        document!("<div><template><template></template></template></div><frameset><frame src=a>", "<html><head></head><body><div><template><template></template></template></div></body></html>");
        document!("<div><template></template", "<html><head></head><body><div><template></template></div></body></html>");
        document!("<div><template></template></div><frameset><frame src=a></frameset><p>x", "<html><head></head><body><div><template></template></div><p>x</p></body></html>");
        document!("<div><template></template></div><input type=hidden><frameset><frame src=a>", "<html><head></head><body><div><template></template></div><input type=\"hidden\"></body></html>");
        document!("<div><template></template></div><body onload=x><frameset><frame src=a>", "<html><head></head><body onload=\"x\"><div><template></template></div></body></html>");
        document!("<div><template></template></div></body><frameset><frame src=a>", "<html><head></head><body><div><template></template></div></body></html>");
        document!("<table><template></template></table><frameset><frame src=a>", "<html><head></head><body><table><template></template></table></body></html>");
        document!("<table><tr><td><template></template></td></tr></table><frameset><frame src=a>", "<html><head></head><body><table><tbody><tr><td><template></template></td></tr></tbody></table></body></html>");
        document!("<select><template></template></select><frameset><frame src=a>", "<html><head></head><body><select><template></template></select></body></html>");
        document!("<button><template></template></button><frameset><frame src=a>", "<html><head></head><body><button><template></template></button></body></html>");
        document!("<p><template></template>", "<html><head></head><body><p><template></template></p></body></html>");
        document!("<p><template></template><frameset><frame src=a>", "<html><head></head><body><p><template></template></p></body></html>");
        document!("<ul><template></template></ul><frameset><frame src=a>", "<html><head></head><body><ul><template></template></ul></body></html>");
        document!("<head><template></template></head><frameset><frame src=a>", "<html><head><template></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head><template></template><frameset><frame src=a>", "<html><head><template></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div><script>/*a*/</script></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div><script></script></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div><script type=template></script></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div><title></title></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div><style></style></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div><link></link></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div><meta></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div><basefont></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div><bgsound></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div><base></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div><noframes></noframes></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<noscript></noscript><frameset><frame src=a>", "<html><head><noscript></noscript></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<noscript></noscript><template></template><frameset><frame src=a>", "<html><head><noscript></noscript><template></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<noscript></noscript><div></div><frameset><frame src=a>", "<html><head><noscript></noscript></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<noscript></noscript><frameset><textarea>a<b>c</textarea>", "<html><head><noscript></noscript></head><frameset></frameset></html>");
        document!("<noscript></noscript><template></template><frameset><textarea>a<b>c</textarea>", "<html><head><noscript></noscript><template></template></head><frameset></frameset></html>");
        document!("<noscript></noscript> <frameset><frame src=a>", "<html><head><noscript></noscript> </head><frameset><frame src=\"a\"></frameset></html>");
        document!("<noscript>x</noscript><frameset><frame src=a>", "<html><head><noscript>x</noscript></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<noscript>x</noscript><template></template><frameset><frame src=a>", "<html><head><noscript>x</noscript><template></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<noscript>x</noscript><div></div><frameset><frame src=a>", "<html><head><noscript>x</noscript></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<noscript>x</noscript><frameset><textarea>a<b>c</textarea>", "<html><head><noscript>x</noscript></head><frameset></frameset></html>");
        document!("<noscript>x</noscript><template></template><frameset><textarea>a<b>c</textarea>", "<html><head><noscript>x</noscript><template></template></head><frameset></frameset></html>");
        document!("<noscript>x</noscript> <frameset><frame src=a>", "<html><head><noscript>x</noscript> </head><frameset><frame src=\"a\"></frameset></html>");
        document!("<title>t</title><frameset><frame src=a>", "<html><head><title>t</title></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<title>t</title><template></template><frameset><frame src=a>", "<html><head><title>t</title><template></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<title>t</title><div></div><frameset><frame src=a>", "<html><head><title>t</title></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<title>t</title><frameset><textarea>a<b>c</textarea>", "<html><head><title>t</title></head><frameset></frameset></html>");
        document!("<title>t</title><template></template><frameset><textarea>a<b>c</textarea>", "<html><head><title>t</title><template></template></head><frameset></frameset></html>");
        document!("<title>t</title> <frameset><frame src=a>", "<html><head><title>t</title> </head><frameset><frame src=\"a\"></frameset></html>");
        document!("<style></style><frameset><frame src=a>", "<html><head><style></style></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<style></style><template></template><frameset><frame src=a>", "<html><head><style></style><template></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<style></style><div></div><frameset><frame src=a>", "<html><head><style></style></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<style></style><frameset><textarea>a<b>c</textarea>", "<html><head><style></style></head><frameset></frameset></html>");
        document!("<style></style><template></template><frameset><textarea>a<b>c</textarea>", "<html><head><style></style><template></template></head><frameset></frameset></html>");
        document!("<style></style> <frameset><frame src=a>", "<html><head><style></style> </head><frameset><frame src=\"a\"></frameset></html>");
        document!("<script>/*a*/</script><frameset><frame src=a>", "<html><head><script>/*a*/</script></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<script>/*a*/</script><template></template><frameset><frame src=a>", "<html><head><script>/*a*/</script><template></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<script>/*a*/</script><div></div><frameset><frame src=a>", "<html><head><script>/*a*/</script></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<script>/*a*/</script><frameset><textarea>a<b>c</textarea>", "<html><head><script>/*a*/</script></head><frameset></frameset></html>");
        document!("<script>/*a*/</script><template></template><frameset><textarea>a<b>c</textarea>", "<html><head><script>/*a*/</script><template></template></head><frameset></frameset></html>");
        document!("<script>/*a*/</script> <frameset><frame src=a>", "<html><head><script>/*a*/</script> </head><frameset><frame src=\"a\"></frameset></html>");
        document!("<template></template><frameset><frame src=a>", "<html><head><template></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<template></template><template></template><frameset><frame src=a>", "<html><head><template></template><template></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<template></template><div></div><frameset><frame src=a>", "<html><head><template></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<template></template><frameset><textarea>a<b>c</textarea>", "<html><head><template></template></head><frameset></frameset></html>");
        document!("<template></template><template></template><frameset><textarea>a<b>c</textarea>", "<html><head><template></template><template></template></head><frameset></frameset></html>");
        document!("<template></template> <frameset><frame src=a>", "<html><head><template></template> </head><frameset><frame src=\"a\"></frameset></html>");
        document!("<noframes>a</noframes><frameset><frame src=a>", "<html><head><noframes>a</noframes></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<noframes>a</noframes><template></template><frameset><frame src=a>", "<html><head><noframes>a</noframes><template></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<noframes>a</noframes><div></div><frameset><frame src=a>", "<html><head><noframes>a</noframes></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<noframes>a</noframes><frameset><textarea>a<b>c</textarea>", "<html><head><noframes>a</noframes></head><frameset></frameset></html>");
        document!("<noframes>a</noframes><template></template><frameset><textarea>a<b>c</textarea>", "<html><head><noframes>a</noframes><template></template></head><frameset></frameset></html>");
        document!("<noframes>a</noframes> <frameset><frame src=a>", "<html><head><noframes>a</noframes> </head><frameset><frame src=\"a\"></frameset></html>");
        document!("<link><frameset><frame src=a>", "<html><head><link></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<link><template></template><frameset><frame src=a>", "<html><head><link><template></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<link><div></div><frameset><frame src=a>", "<html><head><link></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<link><frameset><textarea>a<b>c</textarea>", "<html><head><link></head><frameset></frameset></html>");
        document!("<link><template></template><frameset><textarea>a<b>c</textarea>", "<html><head><link><template></template></head><frameset></frameset></html>");
        document!("<link> <frameset><frame src=a>", "<html><head><link> </head><frameset><frame src=\"a\"></frameset></html>");
        document!("<meta charset=x><frameset><frame src=a>", "<html><head><meta charset=\"x\"></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<meta charset=x><template></template><frameset><frame src=a>", "<html><head><meta charset=\"x\"><template></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<meta charset=x><div></div><frameset><frame src=a>", "<html><head><meta charset=\"x\"></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<meta charset=x><frameset><textarea>a<b>c</textarea>", "<html><head><meta charset=\"x\"></head><frameset></frameset></html>");
        document!("<meta charset=x><template></template><frameset><textarea>a<b>c</textarea>", "<html><head><meta charset=\"x\"><template></template></head><frameset></frameset></html>");
        document!("<meta charset=x> <frameset><frame src=a>", "<html><head><meta charset=\"x\"> </head><frameset><frame src=\"a\"></frameset></html>");
        document!("<base href=a><frameset><frame src=a>", "<html><head><base href=\"a\"></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<base href=a><template></template><frameset><frame src=a>", "<html><head><base href=\"a\"><template></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<base href=a><div></div><frameset><frame src=a>", "<html><head><base href=\"a\"></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<base href=a><frameset><textarea>a<b>c</textarea>", "<html><head><base href=\"a\"></head><frameset></frameset></html>");
        document!("<base href=a><template></template><frameset><textarea>a<b>c</textarea>", "<html><head><base href=\"a\"><template></template></head><frameset></frameset></html>");
        document!("<base href=a> <frameset><frame src=a>", "<html><head><base href=\"a\"> </head><frameset><frame src=\"a\"></frameset></html>");
        document!("<basefont><frameset><frame src=a>", "<html><head><basefont></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<basefont><template></template><frameset><frame src=a>", "<html><head><basefont><template></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<basefont><div></div><frameset><frame src=a>", "<html><head><basefont></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<basefont><frameset><textarea>a<b>c</textarea>", "<html><head><basefont></head><frameset></frameset></html>");
        document!("<basefont><template></template><frameset><textarea>a<b>c</textarea>", "<html><head><basefont><template></template></head><frameset></frameset></html>");
        document!("<basefont> <frameset><frame src=a>", "<html><head><basefont> </head><frameset><frame src=\"a\"></frameset></html>");
        document!("<bgsound><frameset><frame src=a>", "<html><head><bgsound></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<bgsound><template></template><frameset><frame src=a>", "<html><head><bgsound><template></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<bgsound><div></div><frameset><frame src=a>", "<html><head><bgsound></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<bgsound><frameset><textarea>a<b>c</textarea>", "<html><head><bgsound></head><frameset></frameset></html>");
        document!("<bgsound><template></template><frameset><textarea>a<b>c</textarea>", "<html><head><bgsound><template></template></head><frameset></frameset></html>");
        document!("<bgsound> <frameset><frame src=a>", "<html><head><bgsound> </head><frameset><frame src=\"a\"></frameset></html>");
        document!("<html><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<html><template></template><frameset><frame src=a>", "<html><head><template></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<html><div></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<html><frameset><textarea>a<b>c</textarea>", "<html><head></head><frameset></frameset></html>");
        document!("<html><template></template><frameset><textarea>a<b>c</textarea>", "<html><head><template></template></head><frameset></frameset></html>");
        document!("<html> <frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head><template></template><frameset><frame src=a>", "<html><head><template></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head><div></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head><frameset><textarea>a<b>c</textarea>", "<html><head></head><frameset></frameset></html>");
        document!("<head><template></template><frameset><textarea>a<b>c</textarea>", "<html><head><template></template></head><frameset></frameset></html>");
        document!("<head> <frameset><frame src=a>", "<html><head> </head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head> <frameset><frame src=a>", "<html><head></head> <frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head>\n	<frameset><frame src=a>", "<html><head></head>\n	<frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><!--c--><frameset><frame src=a>", "<html><head></head><!--c--><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><!doctype html><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><p></p><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><ul><li></li></ul><frameset><frame src=a>", "<html><head></head><body><ul><li></li></ul></body></html>");
        document!("<head></head><form></form><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><template></template><frameset><frame src=a>", "<html><head><template></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><script>1</script><frameset><frame src=a>", "<html><head><script>1</script></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><style></style><frameset><frame src=a>", "<html><head><style></style></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><title>t</title><frameset><frame src=a>", "<html><head><title>t</title></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><noframes>a</noframes><frameset><frame src=a>", "<html><head><noframes>a</noframes></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><noscript></noscript><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><input type=hidden><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><input type=\"HIDDEN\"><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><input type=hidden value=x><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<p></p><div></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<p><span></span></p><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div><b><i></i></b></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<ul><li></li></ul><frameset><frame src=a>", "<html><head></head><body><ul><li></li></ul></body></html>");
        document!("<head></head><div>&nbsp;</div><frameset><frame src=a>", "<html><head></head><body><div>&nbsp;</div></body></html>");
        document!("<head></head><div>&#32;</div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><div>&#9;</div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><div>&#13;</div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><div>\n</div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><div></div> <frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><div><input type=hidden></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><div><br></div><frameset><frame src=a>", "<html><head></head><body><div><br></div></body></html>");
        document!("<head></head><div><p></p></div><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><div><hr></div><frameset><frame src=a>", "<html><head></head><body><div><hr></div></body></html>");
        document!("<head></head><textarea></textarea><frameset><frame src=a>", "<html><head></head><body><textarea></textarea></body></html>");
        document!("<head></head><textarea> </textarea><frameset><frame src=a>", "<html><head></head><body><textarea> </textarea></body></html>");
        document!("<head></head><pre></pre><frameset><frame src=a>", "<html><head></head><body><pre></pre></body></html>");
        document!("<head></head><pre> </pre><frameset><frame src=a>", "<html><head></head><body><pre> </pre></body></html>");
        document!("<head></head><listing></listing><frameset><frame src=a>", "<html><head></head><body><listing></listing></body></html>");
        document!("<head></head><button></button><frameset><frame src=a>", "<html><head></head><body><button></button></body></html>");
        document!("<head></head><table></table><frameset><frame src=a>", "<html><head></head><body><table></table></body></html>");
        document!("<head></head><table><tr><td></td></tr></table><frameset><frame src=a>", "<html><head></head><body><table><tbody><tr><td></td></tr></tbody></table></body></html>");
        document!("<head></head><xmp></xmp><frameset><frame src=a>", "<html><head></head><body><xmp></xmp></body></html>");
        document!("<head></head><iframe></iframe><frameset><frame src=a>", "<html><head></head><body><iframe></iframe></body></html>");
        document!("<head></head><select></select><frameset><frame src=a>", "<html><head></head><body><select></select></body></html>");
        document!("<head></head><svg></svg><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><svg><desc></desc></svg><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><math></math><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><image src=a><frameset><frame src=a>", "<html><head></head><body><img src=\"a\"></body></html>");
        document!("<head></head><object></object><frameset><frame src=a>", "<html><head></head><body><object></object></body></html>");
        document!("<head></head><applet></applet><frameset><frame src=a>", "<html><head></head><body><applet></applet></body></html>");
        document!("<head></head><marquee></marquee><frameset><frame src=a>", "<html><head></head><body><marquee></marquee></body></html>");
        document!("<head></head><fieldset></fieldset><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><isindex><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><spacer><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><plaintext><frameset><frame src=a>", "<html><head></head><body><plaintext><frameset><frame src=a></plaintext></body></html>");
        document!("<head></head><keygen><frameset><frame src=a>", "<html><head></head><body><keygen></body></html>");
        document!("<head></head><a></a><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><div></div></body><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><div></div></html><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><div></div><html><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><body></body><frameset><frame src=a>", "<html><head></head><body></body></html>");
        document!("<head></head><div></div><head><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><template><div></div></template><frameset><frame src=a>", "<html><head><template><div></div></template></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><script>/* */</script><frameset><frame src=a>", "<html><head><script>/* */</script></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><style> </style><frameset><frame src=a>", "<html><head><style> </style></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><title> </title><frameset><frame src=a>", "<html><head><title> </title></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<head></head><textarea></textarea>x<frameset><frame src=a>", "<html><head></head><body><textarea></textarea>x</body></html>");
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    #[test]
    fn codex14_attribute_names_follow_chrome_159() {
        // Chrome 159 (codex14f_159.py): attribute names are ASCII-lowercased
        // and a repeated name keeps its first occurrence, in a document, in a
        // fragment, in a template and in a DOMParser document. SVG attributes
        // take their mixed-case names (`viewBox`), MathML `definitionurl` is
        // `definitionURL`, and letters outside ASCII keep their case.
        let mut failures = Vec::new();
        fn child_element(doc: &Document, parent: NodeId, tag: &str) -> Option<NodeId> {
            doc.children(parent).into_iter().find(|&id| {
                doc.as_element(id)
                    .is_some_and(|el| el.namespace == Namespace::Html && el.tag_name == tag)
            })
        }
        macro_rules! document {
            ($markup:expr, $expected:expr) => {
                let doc = parse_html(&format!("<!doctype html>{}", $markup));
                let html = doc.document_element().unwrap();
                let actual = doc.outer_html(html);
                if actual != $expected {
                    failures.push(format!("{} (document)\n  got: {}\n   vs: {}", $markup, actual, $expected));
                }
            };
        }
        macro_rules! in_context {
            ($markup:expr, $ctx:expr, $expected:expr) => {
                // `innerHTML` of a `createElement(ctx)` element: even an `svg`
                // context lies in the HTML namespace here.
                let context = FragmentContext {
                    namespace: Namespace::Html,
                    tag_name: $ctx,
                    attrs: &[],
                };
                let fragment = parse_fragment_with_context($markup, context);
                let actual = fragment.inner_html(fragment.root());
                if actual != $expected {
                    failures.push(format!("{} [{}]\n  got: {}\n   vs: {}", $markup, $ctx, actual, $expected));
                }
            };
        }
        macro_rules! inert_document {
            ($markup:expr, $html:expr, $body:expr) => {{
                let mut doc = Document::new();
                let d = crate::parser::parse_inert_subdocument(&mut doc, $markup);
                let html = child_element(&doc, d, "html").expect("html");
                let actual = doc.outer_html(html);
                if actual != $html {
                    failures.push(format!(
                        "{} (DOMParser document)\n  got: {}\n   vs: {}", $markup, actual, $html
                    ));
                }
                // `document.body` is the `frameset` when there is no `body`.
                let body = child_element(&doc, html, "body")
                    .or_else(|| child_element(&doc, html, "frameset"))
                    .map(|body| doc.outer_html(body));
                if body.as_deref() != $body {
                    failures.push(format!(
                        "{} (DOMParser body)\n  got: {:?}\n   vs: {:?}", $markup, body, $body
                    ));
                }
            }};
        }
        macro_rules! inner_html_of {
            ($markup:expr, $expected:expr) => {{
                let mut doc = Document::new();
                let template = doc.create_element("template", Namespace::Html, Vec::new());
                doc.set_inner_html(template, $markup);
                let actual = doc.inner_html(template);
                if actual != $expected {
                    failures.push(format!(
                        "{} [innerHTML of a template]\n  got: {}\n   vs: {}", $markup, actual, $expected
                    ));
                }
            }};
        }
        document!("<div A=1 a=2>", "<html><head></head><body><div a=\"1\"></div></body></html>");
        document!("<div a=1 A=2>", "<html><head></head><body><div a=\"1\"></div></body></html>");
        document!("<div A=1 A=2>", "<html><head></head><body><div a=\"1\"></div></body></html>");
        document!("<div a=1 a=2 b=3>", "<html><head></head><body><div a=\"1\" b=\"3\"></div></body></html>");
        document!("<div A=1 a=2 a=3>", "<html><head></head><body><div a=\"1\"></div></body></html>");
        document!("<div a=\"1\" a>", "<html><head></head><body><div a=\"1\"></div></body></html>");
        document!("<div a b a>", "<html><head></head><body><div a=\"\" b=\"\"></div></body></html>");
        document!("<div a=1 b=2 a=3 b=4 c=5>", "<html><head></head><body><div a=\"1\" b=\"2\" c=\"5\"></div></body></html>");
        document!("<div A=1 B=2 C=3>", "<html><head></head><body><div a=\"1\" b=\"2\" c=\"3\"></div></body></html>");
        document!("<div DATA-X=1 Data-Y=\"2\">", "<html><head></head><body><div data-x=\"1\" data-y=\"2\"></div></body></html>");
        document!("<div onclick=\"A\" ONCLICK=\"B\">", "<html><head></head><body><div onclick=\"A\"></div></body></html>");
        document!("<div class=\"a\" CLASS=\"b\">", "<html><head></head><body><div class=\"a\"></div></body></html>");
        document!("<input type=text TYPE=hidden>", "<html><head></head><body><input type=\"text\"></body></html>");
        document!("<input TYPE=HIDDEN>", "<html><head></head><body><input type=\"HIDDEN\"></body></html>");
        document!("<img src=a SRC=b alt=c ALT=d>", "<html><head></head><body><img src=\"a\" alt=\"c\"></body></html>");
        document!("<div a=1 a=2><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<div A=1><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>");
        document!("<body A=1 a=2 onload=x ONLOAD=y>", "<html><head></head><body a=\"1\" onload=\"x\"></body></html>");
        document!("<html LANG=en lang=ru><body x=1>", "<html lang=\"en\"><head></head><body x=\"1\"></body></html>");
        document!("<div A=1 a=2/><span>", "<html><head></head><body><div a=\"1\"><span></span></div></body></html>");
        document!("<div a=1 a =2>", "<html><head></head><body><div a=\"1\"></div></body></html>");
        document!("<div a=1\n A=2>", "<html><head></head><body><div a=\"1\"></div></body></html>");
        document!("<div a = 1 A = 2>", "<html><head></head><body><div a=\"1\"></div></body></html>");
        document!("<div a=1/>", "<html><head></head><body><div a=\"1/\"></div></body></html>");
        document!("<div A=1/>", "<html><head></head><body><div a=\"1/\"></div></body></html>");
        document!("<div/ A=1 a=2>", "<html><head></head><body><div a=\"1\"></div></body></html>");
        document!("<div a=1<!----> a=2>", "<html><head></head><body><div a=\"1&lt;!----\"> a=2&gt;</div></body></html>");
        document!("<div a = 1 = 2 a = 3>", "<html><head></head><body><div a=\"1\" ==\"\" 2=\"\"></div></body></html>");
        document!("<div a=b=c a=d>", "<html><head></head><body><div a=\"b=c\"></div></body></html>");
        document!("<div é=1 É=2>", "<html><head></head><body><div é=\"1\" É=\"2\"></div></body></html>");
        document!("<div а=1 А=2>", "<html><head></head><body><div а=\"1\" А=\"2\"></div></body></html>");
        in_context!("<div A=1 a=2>", "div", "<div a=\"1\"></div>");
        inert_document!("<div A=1 a=2>", "<html><head></head><body><div a=\"1\"></div></body></html>", Some("<body><div a=\"1\"></div></body>"));
        inner_html_of!("<div A=1 a=2>", "<div a=\"1\"></div>");
        in_context!("<div a=1 A=2>", "div", "<div a=\"1\"></div>");
        inert_document!("<div a=1 A=2>", "<html><head></head><body><div a=\"1\"></div></body></html>", Some("<body><div a=\"1\"></div></body>"));
        inner_html_of!("<div a=1 A=2>", "<div a=\"1\"></div>");
        in_context!("<div A=1 A=2>", "div", "<div a=\"1\"></div>");
        inert_document!("<div A=1 A=2>", "<html><head></head><body><div a=\"1\"></div></body></html>", Some("<body><div a=\"1\"></div></body>"));
        inner_html_of!("<div A=1 A=2>", "<div a=\"1\"></div>");
        in_context!("<div a=1 a=2 b=3>", "div", "<div a=\"1\" b=\"3\"></div>");
        inert_document!("<div a=1 a=2 b=3>", "<html><head></head><body><div a=\"1\" b=\"3\"></div></body></html>", Some("<body><div a=\"1\" b=\"3\"></div></body>"));
        inner_html_of!("<div a=1 a=2 b=3>", "<div a=\"1\" b=\"3\"></div>");
        in_context!("<div A=1 a=2 a=3>", "div", "<div a=\"1\"></div>");
        inert_document!("<div A=1 a=2 a=3>", "<html><head></head><body><div a=\"1\"></div></body></html>", Some("<body><div a=\"1\"></div></body>"));
        inner_html_of!("<div A=1 a=2 a=3>", "<div a=\"1\"></div>");
        in_context!("<div a=\"1\" a>", "div", "<div a=\"1\"></div>");
        inert_document!("<div a=\"1\" a>", "<html><head></head><body><div a=\"1\"></div></body></html>", Some("<body><div a=\"1\"></div></body>"));
        inner_html_of!("<div a=\"1\" a>", "<div a=\"1\"></div>");
        in_context!("<div a b a>", "div", "<div a=\"\" b=\"\"></div>");
        inert_document!("<div a b a>", "<html><head></head><body><div a=\"\" b=\"\"></div></body></html>", Some("<body><div a=\"\" b=\"\"></div></body>"));
        inner_html_of!("<div a b a>", "<div a=\"\" b=\"\"></div>");
        in_context!("<div a=1 b=2 a=3 b=4 c=5>", "div", "<div a=\"1\" b=\"2\" c=\"5\"></div>");
        inert_document!("<div a=1 b=2 a=3 b=4 c=5>", "<html><head></head><body><div a=\"1\" b=\"2\" c=\"5\"></div></body></html>", Some("<body><div a=\"1\" b=\"2\" c=\"5\"></div></body>"));
        inner_html_of!("<div a=1 b=2 a=3 b=4 c=5>", "<div a=\"1\" b=\"2\" c=\"5\"></div>");
        in_context!("<div A=1 B=2 C=3>", "div", "<div a=\"1\" b=\"2\" c=\"3\"></div>");
        inert_document!("<div A=1 B=2 C=3>", "<html><head></head><body><div a=\"1\" b=\"2\" c=\"3\"></div></body></html>", Some("<body><div a=\"1\" b=\"2\" c=\"3\"></div></body>"));
        inner_html_of!("<div A=1 B=2 C=3>", "<div a=\"1\" b=\"2\" c=\"3\"></div>");
        in_context!("<div DATA-X=1 Data-Y=\"2\">", "div", "<div data-x=\"1\" data-y=\"2\"></div>");
        inert_document!("<div DATA-X=1 Data-Y=\"2\">", "<html><head></head><body><div data-x=\"1\" data-y=\"2\"></div></body></html>", Some("<body><div data-x=\"1\" data-y=\"2\"></div></body>"));
        inner_html_of!("<div DATA-X=1 Data-Y=\"2\">", "<div data-x=\"1\" data-y=\"2\"></div>");
        in_context!("<div onclick=\"A\" ONCLICK=\"B\">", "div", "<div onclick=\"A\"></div>");
        inert_document!("<div onclick=\"A\" ONCLICK=\"B\">", "<html><head></head><body><div onclick=\"A\"></div></body></html>", Some("<body><div onclick=\"A\"></div></body>"));
        inner_html_of!("<div onclick=\"A\" ONCLICK=\"B\">", "<div onclick=\"A\"></div>");
        in_context!("<div class=\"a\" CLASS=\"b\">", "div", "<div class=\"a\"></div>");
        inert_document!("<div class=\"a\" CLASS=\"b\">", "<html><head></head><body><div class=\"a\"></div></body></html>", Some("<body><div class=\"a\"></div></body>"));
        inner_html_of!("<div class=\"a\" CLASS=\"b\">", "<div class=\"a\"></div>");
        in_context!("<input type=text TYPE=hidden>", "div", "<input type=\"text\">");
        inert_document!("<input type=text TYPE=hidden>", "<html><head></head><body><input type=\"text\"></body></html>", Some("<body><input type=\"text\"></body>"));
        inner_html_of!("<input type=text TYPE=hidden>", "<input type=\"text\">");
        in_context!("<input TYPE=HIDDEN>", "div", "<input type=\"HIDDEN\">");
        inert_document!("<input TYPE=HIDDEN>", "<html><head></head><body><input type=\"HIDDEN\"></body></html>", Some("<body><input type=\"HIDDEN\"></body>"));
        inner_html_of!("<input TYPE=HIDDEN>", "<input type=\"HIDDEN\">");
        in_context!("<img src=a SRC=b alt=c ALT=d>", "div", "<img src=\"a\" alt=\"c\">");
        inert_document!("<img src=a SRC=b alt=c ALT=d>", "<html><head></head><body><img src=\"a\" alt=\"c\"></body></html>", Some("<body><img src=\"a\" alt=\"c\"></body>"));
        inner_html_of!("<img src=a SRC=b alt=c ALT=d>", "<img src=\"a\" alt=\"c\">");
        in_context!("<div a=1 a=2><frameset><frame src=a>", "div", "<div a=\"1\"></div>");
        inert_document!("<div a=1 a=2><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>", Some("<frameset><frame src=\"a\"></frameset>"));
        inner_html_of!("<div a=1 a=2><frameset><frame src=a>", "<div a=\"1\"></div>");
        in_context!("<div A=1><frameset><frame src=a>", "div", "<div a=\"1\"></div>");
        inert_document!("<div A=1><frameset><frame src=a>", "<html><head></head><frameset><frame src=\"a\"></frameset></html>", Some("<frameset><frame src=\"a\"></frameset>"));
        inner_html_of!("<div A=1><frameset><frame src=a>", "<div a=\"1\"></div>");
        in_context!("<body A=1 a=2 onload=x ONLOAD=y>", "div", "");
        inert_document!("<body A=1 a=2 onload=x ONLOAD=y>", "<html><head></head><body a=\"1\" onload=\"x\"></body></html>", Some("<body a=\"1\" onload=\"x\"></body>"));
        inner_html_of!("<body A=1 a=2 onload=x ONLOAD=y>", "");
        in_context!("<html LANG=en lang=ru><body x=1>", "div", "");
        inert_document!("<html LANG=en lang=ru><body x=1>", "<html lang=\"en\"><head></head><body x=\"1\"></body></html>", Some("<body x=\"1\"></body>"));
        inner_html_of!("<html LANG=en lang=ru><body x=1>", "");
        in_context!("<div A=1 a=2/><span>", "div", "<div a=\"1\"><span></span></div>");
        inert_document!("<div A=1 a=2/><span>", "<html><head></head><body><div a=\"1\"><span></span></div></body></html>", Some("<body><div a=\"1\"><span></span></div></body>"));
        inner_html_of!("<div A=1 a=2/><span>", "<div a=\"1\"><span></span></div>");
        in_context!("<div a=1 a =2>", "div", "<div a=\"1\"></div>");
        inert_document!("<div a=1 a =2>", "<html><head></head><body><div a=\"1\"></div></body></html>", Some("<body><div a=\"1\"></div></body>"));
        inner_html_of!("<div a=1 a =2>", "<div a=\"1\"></div>");
        in_context!("<div a=1\n A=2>", "div", "<div a=\"1\"></div>");
        inert_document!("<div a=1\n A=2>", "<html><head></head><body><div a=\"1\"></div></body></html>", Some("<body><div a=\"1\"></div></body>"));
        inner_html_of!("<div a=1\n A=2>", "<div a=\"1\"></div>");
        in_context!("<div a = 1 A = 2>", "div", "<div a=\"1\"></div>");
        inert_document!("<div a = 1 A = 2>", "<html><head></head><body><div a=\"1\"></div></body></html>", Some("<body><div a=\"1\"></div></body>"));
        inner_html_of!("<div a = 1 A = 2>", "<div a=\"1\"></div>");
        in_context!("<div a=1/>", "div", "<div a=\"1/\"></div>");
        inert_document!("<div a=1/>", "<html><head></head><body><div a=\"1/\"></div></body></html>", Some("<body><div a=\"1/\"></div></body>"));
        inner_html_of!("<div a=1/>", "<div a=\"1/\"></div>");
        in_context!("<div A=1/>", "div", "<div a=\"1/\"></div>");
        inert_document!("<div A=1/>", "<html><head></head><body><div a=\"1/\"></div></body></html>", Some("<body><div a=\"1/\"></div></body>"));
        inner_html_of!("<div A=1/>", "<div a=\"1/\"></div>");
        in_context!("<div/ A=1 a=2>", "div", "<div a=\"1\"></div>");
        inert_document!("<div/ A=1 a=2>", "<html><head></head><body><div a=\"1\"></div></body></html>", Some("<body><div a=\"1\"></div></body>"));
        inner_html_of!("<div/ A=1 a=2>", "<div a=\"1\"></div>");
        in_context!("<div a=1<!----> a=2>", "div", "<div a=\"1&lt;!----\"> a=2&gt;</div>");
        inert_document!("<div a=1<!----> a=2>", "<html><head></head><body><div a=\"1&lt;!----\"> a=2&gt;</div></body></html>", Some("<body><div a=\"1&lt;!----\"> a=2&gt;</div></body>"));
        inner_html_of!("<div a=1<!----> a=2>", "<div a=\"1&lt;!----\"> a=2&gt;</div>");
        in_context!("<div a = 1 = 2 a = 3>", "div", "<div a=\"1\" ==\"\" 2=\"\"></div>");
        inert_document!("<div a = 1 = 2 a = 3>", "<html><head></head><body><div a=\"1\" ==\"\" 2=\"\"></div></body></html>", Some("<body><div a=\"1\" ==\"\" 2=\"\"></div></body>"));
        inner_html_of!("<div a = 1 = 2 a = 3>", "<div a=\"1\" ==\"\" 2=\"\"></div>");
        in_context!("<div a=b=c a=d>", "div", "<div a=\"b=c\"></div>");
        inert_document!("<div a=b=c a=d>", "<html><head></head><body><div a=\"b=c\"></div></body></html>", Some("<body><div a=\"b=c\"></div></body>"));
        inner_html_of!("<div a=b=c a=d>", "<div a=\"b=c\"></div>");
        in_context!("<div é=1 É=2>", "div", "<div é=\"1\" É=\"2\"></div>");
        inert_document!("<div é=1 É=2>", "<html><head></head><body><div é=\"1\" É=\"2\"></div></body></html>", Some("<body><div é=\"1\" É=\"2\"></div></body>"));
        inner_html_of!("<div é=1 É=2>", "<div é=\"1\" É=\"2\"></div>");
        in_context!("<div а=1 А=2>", "div", "<div а=\"1\" А=\"2\"></div>");
        inert_document!("<div а=1 А=2>", "<html><head></head><body><div а=\"1\" А=\"2\"></div></body></html>", Some("<body><div а=\"1\" А=\"2\"></div></body>"));
        inner_html_of!("<div а=1 А=2>", "<div а=\"1\" А=\"2\"></div>");
        document!("<svg viewBox=\"0 0 1 1\"></svg>", "<html><head></head><body><svg viewBox=\"0 0 1 1\"></svg></body></html>");
        document!("<svg viewbox=\"0 0 1 1\"></svg>", "<html><head></head><body><svg viewBox=\"0 0 1 1\"></svg></body></html>");
        document!("<svg VIEWBOX=\"0 0 1 1\"></svg>", "<html><head></head><body><svg viewBox=\"0 0 1 1\"></svg></body></html>");
        document!("<svg viewBox=\"0 0 1 1\" viewbox=\"1 1 1 1\"></svg>", "<html><head></head><body><svg viewBox=\"0 0 1 1\"></svg></body></html>");
        document!("<svg viewbox=\"0 0 1 1\" viewBox=\"1 1 1 1\"></svg>", "<html><head></head><body><svg viewBox=\"0 0 1 1\"></svg></body></html>");
        document!("<svg preserveAspectRatio=\"none\" PRESERVEASPECTRATIO=\"xMidYMid\"></svg>", "<html><head></head><body><svg preserveAspectRatio=\"none\"></svg></body></html>");
        document!("<svg><text textLength=\"5\" TEXTLENGTH=\"6\" lengthAdjust=\"spacing\" LENGTHADJUST=\"spacingAndGlyphs\">x</text></svg>", "<html><head></head><body><svg><text textLength=\"5\" lengthAdjust=\"spacing\">x</text></svg></body></html>");
        document!("<svg><foreignObject width=\"1\" HEIGHT=\"2\"><div A=1 a=2></div></foreignObject></svg>", "<html><head></head><body><svg><foreignObject width=\"1\" height=\"2\"><div a=\"1\"></div></foreignObject></svg></body></html>");
        document!("<svg><foreignobject WIDTH=\"1\" height=\"2\"><div A=1 a=2></div></foreignobject></svg>", "<html><head></head><body><svg><foreignObject width=\"1\" height=\"2\"><div a=\"1\"></div></foreignObject></svg></body></html>");
        document!("<svg><a xlink:href=\"#a\" XLINK:HREF=\"#b\"><text x=\"1\" X=\"2\">t</text></a></svg>", "<html><head></head><body><svg><a xlink:href=\"#a\"><text x=\"1\">t</text></a></svg></body></html>");
        document!("<svg><a xlink:actuate=\"x\" xlink:show=\"y\" XLINK:TYPE=\"z\"></a></svg>", "<html><head></head><body><svg><a xlink:actuate=\"x\" xlink:show=\"y\" xlink:type=\"z\"></a></svg></body></html>");
        document!("<svg><use href=\"#a\" HREF=\"#b\"></use></svg>", "<html><head></head><body><svg><use href=\"#a\"></use></svg></body></html>");
        document!("<svg><image href=\"a\" HREF=\"b\"></image></svg>", "<html><head></head><body><svg><image href=\"a\"></image></svg></body></html>");
        document!("<svg><desc><div A=1 a=2></div></desc><title><span B=1 b=2></span></title></svg>", "<html><head></head><body><svg><desc><div a=\"1\"></div></desc><title><span b=\"1\"></span></title></svg></body></html>");
        document!("<svg><foreignObject><svg viewBox=\"0 0 1 1\"></svg></foreignObject></svg>", "<html><head></head><body><svg><foreignObject><svg viewBox=\"0 0 1 1\"></svg></foreignObject></svg></body></html>");
        document!("<svg><template><div A=1 a=2></div><svg viewbox=\"0 0 1 1\"></svg></template></svg>", "<html><head></head><body><svg><template></template></svg><div a=\"1\"></div><svg viewBox=\"0 0 1 1\"></svg></body></html>");
        document!("<svg><template viewBox=\"0 0 1 1\" viewbox=\"1 1 1 1\"></template></svg>", "<html><head></head><body><svg><template viewBox=\"0 0 1 1\"></template></svg></body></html>");
        document!("<svg><style A=1 a=2>x</style><title B=1 b=2>t</title></svg>", "<html><head></head><body><svg><style a=\"1\">x</style><title b=\"1\">t</title></svg></body></html>");
        document!("<svg><clipPath clipPathUnits=\"userSpaceOnUse\" CLIPPATHUNITS=\"objectBoundingBox\"></clipPath></svg>", "<html><head></head><body><svg><clipPath clipPathUnits=\"userSpaceOnUse\"></clipPath></svg></body></html>");
        document!("<svg><feColorMatrix type=\"saturate\" TYPE=\"hueRotate\" values=\"1\"></feColorMatrix></svg>", "<html><head></head><body><svg><feColorMatrix type=\"saturate\" values=\"1\"></feColorMatrix></svg></body></html>");
        document!("<svg><animate attributeName=\"x\" ATTRIBUTENAME=\"y\"></animate></svg>", "<html><head></head><body><svg><animate attributeName=\"x\"></animate></svg></body></html>");
        document!("<svg><glyph unicode=\"a\" UNICODE=\"b\"></glyph></svg>", "<html><head></head><body><svg><glyph unicode=\"a\"></glyph></svg></body></html>");
        document!("<svg><script type=\"text/javascript\" TYPE=\"x\">/*a*/</script></svg>", "<html><head></head><body><svg><script type=\"text/javascript\">/*a*/</script></svg></body></html>");
        document!("<svg><g requiredExtensions=\"a\" REQUIREDEXTENSIONS=\"b\" requiredFeatures=\"c\" systemLanguage=\"d\"></g></svg>", "<html><head></head><body><svg><g requiredExtensions=\"a\" requiredFeatures=\"c\" systemLanguage=\"d\"></g></svg></body></html>");
        document!("<svg><text zoomAndPan=\"disable\" ZOOMPAN=\"disable\"></text></svg>", "<html><head></head><body><svg><text zoomAndPan=\"disable\" zoompan=\"disable\"></text></svg></body></html>");
        document!("<svg><view viewTarget=\"a\" VIEWTARGET=\"b\"></view></svg>", "<html><head></head><body><svg><view viewTarget=\"a\"></view></svg></body></html>");
        document!("<svg><animateMotion path=\"a\" PATH=\"b\" keyPoints=\"c\" KEYSPLINES=\"d\"></animateMotion></svg>", "<html><head></head><body><svg><animateMotion path=\"a\" keyPoints=\"c\" keySplines=\"d\"></animateMotion></svg></body></html>");
        document!("<svg><textPath startOffset=\"a\" STARTOFFSET=\"b\">t</textPath></svg>", "<html><head></head><body><svg><textPath startOffset=\"a\">t</textPath></svg></body></html>");
        document!("<svg><mask maskContentUnits=\"a\" MASKCONTENTUNITS=\"b\"></mask></svg>", "<html><head></head><body><svg><mask maskContentUnits=\"a\"></mask></svg></body></html>");
        document!("<svg><pattern patternContentUnits=\"a\" PATTERNUITS=\"b\"></pattern></svg>", "<html><head></head><body><svg><pattern patternContentUnits=\"a\" patternuits=\"b\"></pattern></svg></body></html>");
        document!("<svg><filter primitiveUnits=\"a\" PRIMITIVEUNITS=\"b\"></filter></svg>", "<html><head></head><body><svg><filter primitiveUnits=\"a\"></filter></svg></body></html>");
        document!("<svg><feDiffuseLighting surfaceScale=\"1\" SURFACESCALE=\"2\" diffuseConstant=\"3\" kernelUnitLength=\"4\"></feDiffuseLighting></svg>", "<html><head></head><body><svg><feDiffuseLighting surfaceScale=\"1\" diffuseConstant=\"3\" kernelUnitLength=\"4\"></feDiffuseLighting></svg></body></html>");
        document!("<svg><feConvolveMatrix order=\"1\" ORDER=\"2\" edgeMode=\"a\"></feConvolveMatrix></svg>", "<html><head></head><body><svg><feConvolveMatrix order=\"1\" edgeMode=\"a\"></feConvolveMatrix></svg></body></html>");
        document!("<svg><feComposite k1=\"1\" K1=\"2\" k2=\"3\" k3=\"4\" k4=\"5\" in=\"a\" IN=\"b\" in2=\"c\" operator=\"d\" OPERATOR=\"e\"></feComposite></svg>", "<html><head></head><body><svg><feComposite k1=\"1\" k2=\"3\" k3=\"4\" k4=\"5\" in=\"a\" in2=\"c\" operator=\"d\"></feComposite></svg></body></html>");
        document!("<svg><feComponentTransfer><feFuncR type=\"table\" TYPE=\"gamma\" tableValues=\"1\" amplitude=\"2\" exponent=\"3\" offset=\"4\" slope=\"5\" intercept=\"6\"></feFuncR></feComponentTransfer></svg>", "<html><head></head><body><svg><feComponentTransfer><feFuncR type=\"table\" tableValues=\"1\" amplitude=\"2\" exponent=\"3\" offset=\"4\" slope=\"5\" intercept=\"6\"></feFuncR></feComponentTransfer></svg></body></html>");
        document!("<svg><g gradientUnits=\"a\" GRADIENTUNITS=\"b\" gradientTransform=\"c\" spreadMethod=\"d\" SPREADMETHOD=\"e\"></g></svg>", "<html><head></head><body><svg><g gradientUnits=\"a\" gradientTransform=\"c\" spreadMethod=\"d\"></g></svg></body></html>");
        document!("<svg><g baseFrequency=\"a\" BASEFREQUENCY=\"b\" numOctaves=\"c\" stitchTiles=\"d\" stitchTiles=\"e\"></g></svg>", "<html><head></head><body><svg><g baseFrequency=\"a\" numOctaves=\"c\" stitchTiles=\"d\"></g></svg></body></html>");
        document!("<svg><g limitingConeAngle=\"a\" LIMITINGCONEANGLE=\"b\"></g></svg>", "<html><head></head><body><svg><g limitingConeAngle=\"a\"></g></svg></body></html>");
        document!("<svg><g edgeMode=\"a\" preserveAlpha=\"b\" preserveAlpha=\"c\"></g></svg>", "<html><head></head><body><svg><g edgeMode=\"a\" preserveAlpha=\"b\"></g></svg></body></html>");
        document!("<svg><text x=\"1\" y=\"2\" X=\"3\" Y=\"4\" dx=\"5\" DX=\"6\">t</text></svg>", "<html><head></head><body><svg><text x=\"1\" y=\"2\" dx=\"5\">t</text></svg></body></html>");
        document!("<svg><g transform=\"a\" TRANSFORM=\"b\" style=\"c\" STYLE=\"d\" class=\"e\" CLASS=\"f\" id=\"g\" ID=\"h\"></g></svg>", "<html><head></head><body><svg><g transform=\"a\" style=\"c\" class=\"e\" id=\"g\"></g></svg></body></html>");
        document!("<svg><g clip-path=\"a\" CLIP-PATH=\"b\" fill-rule=\"c\" FILL-RULE=\"d\" stroke-width=\"e\"></g></svg>", "<html><head></head><body><svg><g clip-path=\"a\" fill-rule=\"c\" stroke-width=\"e\"></g></svg></body></html>");
        document!("<svg><g xml:lang=\"a\" XML:LANG=\"b\" xml:space=\"c\" XML:SPACE=\"d\"></g></svg>", "<html><head></head><body><svg><g xml:lang=\"a\" xml:space=\"c\"></g></svg></body></html>");
        document!("<svg><g xmlns=\"a\" XMLNS=\"b\" xmlns:xlink=\"c\" XMLNS:XLINK=\"d\"></g></svg>", "<html><head></head><body><svg><g xmlns=\"a\" xmlns:xlink=\"c\"></g></svg></body></html>");
        document!("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 1 1\"></svg>", "<html><head></head><body><svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 1 1\"></svg></body></html>");
        document!("<math><mi mathvariant=\"bold\" MATHVARIANT=\"normal\">x</mi></math>", "<html><head></head><body><math><mi mathvariant=\"bold\">x</mi></math></body></html>");
        document!("<math><mi definitionurl=\"a\" DEFINITIONURL=\"b\">x</mi></math>", "<html><head></head><body><math><mi definitionURL=\"a\">x</mi></math></body></html>");
        document!("<math><mi DEFINITIONURL=\"b\" definitionurl=\"a\">x</mi></math>", "<html><head></head><body><math><mi definitionURL=\"b\">x</mi></math></body></html>");
        document!("<math><mspace width=\"1\" WIDTH=\"2\"></mspace>", "<html><head></head><body><math><mspace width=\"1\"></mspace></math></body></html>");
        document!("<math><mtext mathbackground=\"a\" MATHBACKGROUND=\"b\">x</mtext></math>", "<html><head></head><body><math><mtext mathbackground=\"a\">x</mtext></math></body></html>");
        document!("<math><mrow scriptlevel=\"1\" SCRIPTLEVEL=\"2\" displaystyle=\"true\" DISPLAYSTYLE=\"false\"><mi>x</mi></mrow></math>", "<html><head></head><body><math><mrow scriptlevel=\"1\" displaystyle=\"true\"><mi>x</mi></mrow></math></body></html>");
        document!("<math><annotation-xml encoding=\"text/html\"><div A=1 a=2></div></annotation-xml></math>", "<html><head></head><body><math><annotation-xml encoding=\"text/html\"><div a=\"1\"></div></annotation-xml></math></body></html>");
        document!("<math><mtext><div A=1 a=2></div></mtext></math>", "<html><head></head><body><math><mtext><div a=\"1\"></div></mtext></math></body></html>");
        document!("<math><ms><mglyph src=\"a\" SRC=\"b\"></mglyph><malignmark edge=\"left\" EDGE=\"right\"></malignmark></ms></math>", "<html><head></head><body><math><ms><mglyph src=\"a\"></mglyph><malignmark edge=\"left\"></malignmark></ms></math></body></html>");
        document!("<math><mo lspace=\"1\" LSPACE=\"2\" rspace=\"3\" stretchy=\"true\" STRETCHY=\"false\">+</mo></math>", "<html><head></head><body><math><mo lspace=\"1\" rspace=\"3\" stretchy=\"true\">+</mo></math></body></html>");
        document!("<math><mo largeop=\"true\" LARGEOP=\"false\" movablelimits=\"true\" MOVABLELIMITS=\"false\" accent=\"true\" ACCENT=\"false\">x</mo></math>", "<html><head></head><body><math><mo largeop=\"true\" movablelimits=\"true\" accent=\"true\">x</mo></math></body></html>");
        document!("<math><mo fence=\"true\" FENCE=\"false\" separator=\"true\" SEPARATOR=\"false\" symmetric=\"true\" SYMMETRIC=\"false\">x</mo></math>", "<html><head></head><body><math><mo fence=\"true\" separator=\"true\" symmetric=\"true\">x</mo></math></body></html>");
        document!("<math><mo maxsize=\"1\" MAXSIZE=\"2\" minsize=\"3\" MINSIZE=\"4\">x</mo></math>", "<html><head></head><body><math><mo maxsize=\"1\" minsize=\"3\">x</mo></math></body></html>");
        document!("<math><mo form=\"prefix\" FORM=\"infix\" fence=\"true\" stretchy=\"false\">x</mo></math>", "<html><head></head><body><math><mo form=\"prefix\" fence=\"true\" stretchy=\"false\">x</mo></math></body></html>");
        document!("<math><mo linebreak=\"before\" LINEBREAK=\"after\" linebreakstyle=\"before\" LINEBREAKSTYLE=\"after\" linebreakmultchar=\"a\" LINEBREAKMULTCHAR=\"b\">x</mo></math>", "<html><head></head><body><math><mo linebreak=\"before\" linebreakstyle=\"before\" linebreakmultchar=\"a\">x</mo></math></body></html>");
        document!("<math><mo mathcolor=\"a\" MATHCOLOR=\"b\" mathsize=\"1\" MATHSIZE=\"2\" dir=\"ltr\" DIR=\"rtl\">x</mo></math>", "<html><head></head><body><math><mo mathcolor=\"a\" mathsize=\"1\" dir=\"ltr\">x</mo></math></body></html>");
        document!("<math><mfrac bevelled=\"true\" BEVELLED=\"false\" numalign=\"left\" NUMALIGN=\"right\" denomalign=\"center\" DENOMALIGN=\"right\"><mi>a</mi><mi>b</mi></mfrac></math>", "<html><head></head><body><math><mfrac bevelled=\"true\" numalign=\"left\" denomalign=\"center\"><mi>a</mi><mi>b</mi></mfrac></math></body></html>");
        document!("<math><mroot notation=\"a\" NOTATION=\"b\"></mroot><menclose notation=\"a\" NOTATION=\"b\"><mi>x</mi></menclose></math>", "<html><head></head><body><math><mroot notation=\"a\"></mroot><menclose notation=\"a\"><mi>x</mi></menclose></math></body></html>");
        document!("<math><mstyle scriptminsize=\"1\" SCRIPTMINSIZE=\"2\" scriptsizemultiplier=\"3\" SCRIPTSIZEMULTIPLIER=\"4\" infixlinebreakstyle=\"before\" INFIXLINEBREAKSTYLE=\"after\"></mstyle></math>", "<html><head></head><body><math><mstyle scriptminsize=\"1\" scriptsizemultiplier=\"3\" infixlinebreakstyle=\"before\"></mstyle></math></body></html>");
        document!("<math><mpadded voffset=\"1\" VOFFSET=\"2\" height=\"3\" HEIGHT=\"4\" depth=\"5\" DEPTH=\"6\" lsoffset=\"7\" LSOFFSET=\"8\"></mpadded>", "<html><head></head><body><math><mpadded voffset=\"1\" height=\"3\" depth=\"5\" lsoffset=\"7\"></mpadded></math></body></html>");
        document!("<math><mtd columnalign=\"left\" COLUMNALIGN=\"right\" rowalign=\"top\" ROWALIGN=\"bottom\" columnlines=\"a\" COLUMNLINES=\"b\" rowlines=\"c\" ROWLINES=\"d\" columnspan=\"1\" COLUMNSPAN=\"2\" rowspan=\"3\" ROWSPAN=\"4\"><mi>x</mi></mtd></math>", "<html><head></head><body><math><mtd columnalign=\"left\" rowalign=\"top\" columnlines=\"a\" rowlines=\"c\" columnspan=\"1\" rowspan=\"3\"><mi>x</mi></mtd></math></body></html>");
        document!("<math><mtable align=\"left\" ALIGN=\"right\" rowalign=\"top\" ROWALIGN=\"bottom\" columnalign=\"left\" COLUMNALIGN=\"right\" groupalign=\"a\" GROUPALIGN=\"b\" alignmentscope=\"c\" ALIGNMENTSCOPE=\"d\" columnwidth=\"1\" COLUMNWIDTH=\"2\" width=\"3\" WIDTH=\"4\" rowspacing=\"5\" ROWSPACING=\"6\" columnspacing=\"7\" COLUMNSPACING=\"8\" framespacing=\"9\" FRAMESPACING=\"10\" frame=\"solid\" FRAME=\"dashed\" equalrows=\"true\" EQUALROWS=\"false\" equalcolumns=\"true\" EQUALCOLUMNS=\"false\" displaystyle=\"true\" DISPLAYSTYLE=\"false\" side=\"left\" SIDE=\"right\" minlabelspacing=\"1\" MINLABELSPACING=\"2\"></mtable></math>", "<html><head></head><body><math><mtable align=\"left\" rowalign=\"top\" columnalign=\"left\" groupalign=\"a\" alignmentscope=\"c\" columnwidth=\"1\" width=\"3\" rowspacing=\"5\" columnspacing=\"7\" framespacing=\"9\" frame=\"solid\" equalrows=\"true\" equalcolumns=\"true\" displaystyle=\"true\" side=\"left\" minlabelspacing=\"1\"></mtable></math></body></html>");
        document!("<math><maction actiontype=\"toggle\" ACTIONTYPE=\"statusline\" xref=\"a\" XREF=\"b\"><mi>x</mi></maction></math>", "<html><head></head><body><math><maction actiontype=\"toggle\" xref=\"a\"><mi>x</mi></maction></math></body></html>");
        document!("<math><semantics><mi>x</mi><annotation encoding=\"a\" ENCODING=\"b\" src=\"c\" SRC=\"d\" cd=\"e\" CD=\"f\" name=\"g\" NAME=\"h\"></annotation></semantics></math>", "<html><head></head><body><math><semantics><mi>x</mi><annotation encoding=\"a\" src=\"c\" cd=\"e\" name=\"g\"></annotation></semantics></math></body></html>");
        document!("<math><mglyph alt=\"a\" ALT=\"b\" index=\"1\" INDEX=\"2\" mathbackground=\"c\" MATHBACKGROUND=\"d\" width=\"1\" WIDTH=\"2\" height=\"3\" HEIGHT=\"4\" valign=\"top\" VALIGN=\"bottom\"></mglyph></math>", "<html><head></head><body><math><mglyph alt=\"a\" index=\"1\" mathbackground=\"c\" width=\"1\" height=\"3\" valign=\"top\"></mglyph></math></body></html>");
        document!("<math><maligngroup groupalign=\"left\" GROUPALIGN=\"right\"></maligngroup></math>", "<html><head></head><body><math><maligngroup groupalign=\"left\"></maligngroup></math></body></html>");
        document!("<math><mlabeledtr><mtd><mi>x</mi></mtd></mlabeledtr></math>", "<html><head></head><body><math><mlabeledtr><mtd><mi>x</mi></mtd></mlabeledtr></math></body></html>");
        document!("<math><mmultiscripts><mi>x</mi><mprescripts></mprescripts><none></none></mmultiscripts></math>", "<html><head></head><body><math><mmultiscripts><mi>x</mi><mprescripts></mprescripts><none></none></mmultiscripts></math></body></html>");
        document!("<svg><math><mi mathvariant=\"bold\" MATHVARIANT=\"normal\">x</mi></math></svg>", "<html><head></head><body><svg><math><mi mathvariant=\"bold\">x</mi></math></svg></body></html>");
        document!("<svg><desc><math><mi definitionurl=\"a\" DEFINITIONURL=\"b\">x</mi></math></desc></svg>", "<html><head></head><body><svg><desc><math><mi definitionURL=\"a\">x</mi></math></desc></svg></body></html>");
        document!("<math><mtext><svg viewbox=\"0 0 1 1\"></svg></mtext></math>", "<html><head></head><body><math><mtext><svg viewBox=\"0 0 1 1\"></svg></mtext></math></body></html>");
        in_context!("<svg viewBox=\"0 0 1 1\"></svg>", "svg", "<svg viewBox=\"0 0 1 1\"></svg>");
        in_context!("<svg viewbox=\"0 0 1 1\"></svg>", "svg", "<svg viewBox=\"0 0 1 1\"></svg>");
        in_context!("<svg VIEWBOX=\"0 0 1 1\"></svg>", "svg", "<svg viewBox=\"0 0 1 1\"></svg>");
        in_context!("<svg viewBox=\"0 0 1 1\" viewbox=\"1 1 1 1\"></svg>", "svg", "<svg viewBox=\"0 0 1 1\"></svg>");
        in_context!("<svg viewbox=\"0 0 1 1\" viewBox=\"1 1 1 1\"></svg>", "svg", "<svg viewBox=\"0 0 1 1\"></svg>");
        in_context!("<svg preserveAspectRatio=\"none\" PRESERVEASPECTRATIO=\"xMidYMid\"></svg>", "svg", "<svg preserveAspectRatio=\"none\"></svg>");
        in_context!("<svg><text textLength=\"5\" TEXTLENGTH=\"6\" lengthAdjust=\"spacing\" LENGTHADJUST=\"spacingAndGlyphs\">x</text></svg>", "svg", "<svg><text textLength=\"5\" lengthAdjust=\"spacing\">x</text></svg>");
        in_context!("<svg><foreignObject width=\"1\" HEIGHT=\"2\"><div A=1 a=2></div></foreignObject></svg>", "svg", "<svg><foreignObject width=\"1\" height=\"2\"><div a=\"1\"></div></foreignObject></svg>");
        in_context!("<svg><foreignobject WIDTH=\"1\" height=\"2\"><div A=1 a=2></div></foreignobject></svg>", "svg", "<svg><foreignObject width=\"1\" height=\"2\"><div a=\"1\"></div></foreignObject></svg>");
        in_context!("<svg><a xlink:href=\"#a\" XLINK:HREF=\"#b\"><text x=\"1\" X=\"2\">t</text></a></svg>", "svg", "<svg><a xlink:href=\"#a\"><text x=\"1\">t</text></a></svg>");
        in_context!("<svg><a xlink:actuate=\"x\" xlink:show=\"y\" XLINK:TYPE=\"z\"></a></svg>", "svg", "<svg><a xlink:actuate=\"x\" xlink:show=\"y\" xlink:type=\"z\"></a></svg>");
        in_context!("<svg><use href=\"#a\" HREF=\"#b\"></use></svg>", "svg", "<svg><use href=\"#a\"></use></svg>");
        in_context!("<svg><image href=\"a\" HREF=\"b\"></image></svg>", "svg", "<svg><image href=\"a\"></image></svg>");
        in_context!("<svg><desc><div A=1 a=2></div></desc><title><span B=1 b=2></span></title></svg>", "svg", "<svg><desc><div a=\"1\"></div></desc><title><span b=\"1\"></span></title></svg>");
        in_context!("<svg><foreignObject><svg viewBox=\"0 0 1 1\"></svg></foreignObject></svg>", "svg", "<svg><foreignObject><svg viewBox=\"0 0 1 1\"></svg></foreignObject></svg>");
        in_context!("<svg><template><div A=1 a=2></div><svg viewbox=\"0 0 1 1\"></svg></template></svg>", "svg", "<svg><template></template></svg><div a=\"1\"></div><svg viewBox=\"0 0 1 1\"></svg>");
        in_context!("<svg><template viewBox=\"0 0 1 1\" viewbox=\"1 1 1 1\"></template></svg>", "svg", "<svg><template viewBox=\"0 0 1 1\"></template></svg>");
        in_context!("<svg><style A=1 a=2>x</style><title B=1 b=2>t</title></svg>", "svg", "<svg><style a=\"1\">x</style><title b=\"1\">t</title></svg>");
        in_context!("<svg><clipPath clipPathUnits=\"userSpaceOnUse\" CLIPPATHUNITS=\"objectBoundingBox\"></clipPath></svg>", "svg", "<svg><clipPath clipPathUnits=\"userSpaceOnUse\"></clipPath></svg>");
        in_context!("<svg><feColorMatrix type=\"saturate\" TYPE=\"hueRotate\" values=\"1\"></feColorMatrix></svg>", "svg", "<svg><feColorMatrix type=\"saturate\" values=\"1\"></feColorMatrix></svg>");
        in_context!("<svg><animate attributeName=\"x\" ATTRIBUTENAME=\"y\"></animate></svg>", "svg", "<svg><animate attributeName=\"x\"></animate></svg>");
        in_context!("<svg><glyph unicode=\"a\" UNICODE=\"b\"></glyph></svg>", "svg", "<svg><glyph unicode=\"a\"></glyph></svg>");
        in_context!("<svg><script type=\"text/javascript\" TYPE=\"x\">/*a*/</script></svg>", "svg", "<svg><script type=\"text/javascript\">/*a*/</script></svg>");
        in_context!("<svg><g requiredExtensions=\"a\" REQUIREDEXTENSIONS=\"b\" requiredFeatures=\"c\" systemLanguage=\"d\"></g></svg>", "svg", "<svg><g requiredExtensions=\"a\" requiredFeatures=\"c\" systemLanguage=\"d\"></g></svg>");
        in_context!("<svg><text zoomAndPan=\"disable\" ZOOMPAN=\"disable\"></text></svg>", "svg", "<svg><text zoomAndPan=\"disable\" zoompan=\"disable\"></text></svg>");
        in_context!("<svg><view viewTarget=\"a\" VIEWTARGET=\"b\"></view></svg>", "svg", "<svg><view viewTarget=\"a\"></view></svg>");
        in_context!("<svg><animateMotion path=\"a\" PATH=\"b\" keyPoints=\"c\" KEYSPLINES=\"d\"></animateMotion></svg>", "svg", "<svg><animateMotion path=\"a\" keyPoints=\"c\" keySplines=\"d\"></animateMotion></svg>");
        in_context!("<svg><textPath startOffset=\"a\" STARTOFFSET=\"b\">t</textPath></svg>", "svg", "<svg><textPath startOffset=\"a\">t</textPath></svg>");
        in_context!("<svg><mask maskContentUnits=\"a\" MASKCONTENTUNITS=\"b\"></mask></svg>", "svg", "<svg><mask maskContentUnits=\"a\"></mask></svg>");
        in_context!("<svg><pattern patternContentUnits=\"a\" PATTERNUITS=\"b\"></pattern></svg>", "svg", "<svg><pattern patternContentUnits=\"a\" patternuits=\"b\"></pattern></svg>");
        in_context!("<svg><filter primitiveUnits=\"a\" PRIMITIVEUNITS=\"b\"></filter></svg>", "svg", "<svg><filter primitiveUnits=\"a\"></filter></svg>");
        in_context!("<svg><feDiffuseLighting surfaceScale=\"1\" SURFACESCALE=\"2\" diffuseConstant=\"3\" kernelUnitLength=\"4\"></feDiffuseLighting></svg>", "svg", "<svg><feDiffuseLighting surfaceScale=\"1\" diffuseConstant=\"3\" kernelUnitLength=\"4\"></feDiffuseLighting></svg>");
        in_context!("<svg><feConvolveMatrix order=\"1\" ORDER=\"2\" edgeMode=\"a\"></feConvolveMatrix></svg>", "svg", "<svg><feConvolveMatrix order=\"1\" edgeMode=\"a\"></feConvolveMatrix></svg>");
        in_context!("<svg><feComposite k1=\"1\" K1=\"2\" k2=\"3\" k3=\"4\" k4=\"5\" in=\"a\" IN=\"b\" in2=\"c\" operator=\"d\" OPERATOR=\"e\"></feComposite></svg>", "svg", "<svg><feComposite k1=\"1\" k2=\"3\" k3=\"4\" k4=\"5\" in=\"a\" in2=\"c\" operator=\"d\"></feComposite></svg>");
        in_context!("<svg><feComponentTransfer><feFuncR type=\"table\" TYPE=\"gamma\" tableValues=\"1\" amplitude=\"2\" exponent=\"3\" offset=\"4\" slope=\"5\" intercept=\"6\"></feFuncR></feComponentTransfer></svg>", "svg", "<svg><feComponentTransfer><feFuncR type=\"table\" tableValues=\"1\" amplitude=\"2\" exponent=\"3\" offset=\"4\" slope=\"5\" intercept=\"6\"></feFuncR></feComponentTransfer></svg>");
        in_context!("<svg><g gradientUnits=\"a\" GRADIENTUNITS=\"b\" gradientTransform=\"c\" spreadMethod=\"d\" SPREADMETHOD=\"e\"></g></svg>", "svg", "<svg><g gradientUnits=\"a\" gradientTransform=\"c\" spreadMethod=\"d\"></g></svg>");
        in_context!("<svg><g baseFrequency=\"a\" BASEFREQUENCY=\"b\" numOctaves=\"c\" stitchTiles=\"d\" stitchTiles=\"e\"></g></svg>", "svg", "<svg><g baseFrequency=\"a\" numOctaves=\"c\" stitchTiles=\"d\"></g></svg>");
        in_context!("<svg><g limitingConeAngle=\"a\" LIMITINGCONEANGLE=\"b\"></g></svg>", "svg", "<svg><g limitingConeAngle=\"a\"></g></svg>");
        in_context!("<svg><g edgeMode=\"a\" preserveAlpha=\"b\" preserveAlpha=\"c\"></g></svg>", "svg", "<svg><g edgeMode=\"a\" preserveAlpha=\"b\"></g></svg>");
        in_context!("<svg><text x=\"1\" y=\"2\" X=\"3\" Y=\"4\" dx=\"5\" DX=\"6\">t</text></svg>", "svg", "<svg><text x=\"1\" y=\"2\" dx=\"5\">t</text></svg>");
        in_context!("<svg><g transform=\"a\" TRANSFORM=\"b\" style=\"c\" STYLE=\"d\" class=\"e\" CLASS=\"f\" id=\"g\" ID=\"h\"></g></svg>", "svg", "<svg><g transform=\"a\" style=\"c\" class=\"e\" id=\"g\"></g></svg>");
        in_context!("<svg><g clip-path=\"a\" CLIP-PATH=\"b\" fill-rule=\"c\" FILL-RULE=\"d\" stroke-width=\"e\"></g></svg>", "svg", "<svg><g clip-path=\"a\" fill-rule=\"c\" stroke-width=\"e\"></g></svg>");
        in_context!("<svg><g xml:lang=\"a\" XML:LANG=\"b\" xml:space=\"c\" XML:SPACE=\"d\"></g></svg>", "svg", "<svg><g xml:lang=\"a\" xml:space=\"c\"></g></svg>");
        in_context!("<svg><g xmlns=\"a\" XMLNS=\"b\" xmlns:xlink=\"c\" XMLNS:XLINK=\"d\"></g></svg>", "svg", "<svg><g xmlns=\"a\" xmlns:xlink=\"c\"></g></svg>");
        in_context!("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 1 1\"></svg>", "svg", "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 1 1\"></svg>");
        in_context!("<math><mi mathvariant=\"bold\" MATHVARIANT=\"normal\">x</mi></math>", "svg", "<math><mi mathvariant=\"bold\">x</mi></math>");
        in_context!("<math><mi definitionurl=\"a\" DEFINITIONURL=\"b\">x</mi></math>", "svg", "<math><mi definitionURL=\"a\">x</mi></math>");
        in_context!("<math><mi DEFINITIONURL=\"b\" definitionurl=\"a\">x</mi></math>", "svg", "<math><mi definitionURL=\"b\">x</mi></math>");
        in_context!("<math><mspace width=\"1\" WIDTH=\"2\"></mspace>", "svg", "<math><mspace width=\"1\"></mspace></math>");
        in_context!("<math><mtext mathbackground=\"a\" MATHBACKGROUND=\"b\">x</mtext></math>", "svg", "<math><mtext mathbackground=\"a\">x</mtext></math>");
        in_context!("<math><mrow scriptlevel=\"1\" SCRIPTLEVEL=\"2\" displaystyle=\"true\" DISPLAYSTYLE=\"false\"><mi>x</mi></mrow></math>", "svg", "<math><mrow scriptlevel=\"1\" displaystyle=\"true\"><mi>x</mi></mrow></math>");
        in_context!("<math><annotation-xml encoding=\"text/html\"><div A=1 a=2></div></annotation-xml></math>", "svg", "<math><annotation-xml encoding=\"text/html\"><div a=\"1\"></div></annotation-xml></math>");
        in_context!("<math><mtext><div A=1 a=2></div></mtext></math>", "svg", "<math><mtext><div a=\"1\"></div></mtext></math>");
        in_context!("<math><ms><mglyph src=\"a\" SRC=\"b\"></mglyph><malignmark edge=\"left\" EDGE=\"right\"></malignmark></ms></math>", "svg", "<math><ms><mglyph src=\"a\"></mglyph><malignmark edge=\"left\"></malignmark></ms></math>");
        in_context!("<math><mo lspace=\"1\" LSPACE=\"2\" rspace=\"3\" stretchy=\"true\" STRETCHY=\"false\">+</mo></math>", "svg", "<math><mo lspace=\"1\" rspace=\"3\" stretchy=\"true\">+</mo></math>");
        in_context!("<math><mo largeop=\"true\" LARGEOP=\"false\" movablelimits=\"true\" MOVABLELIMITS=\"false\" accent=\"true\" ACCENT=\"false\">x</mo></math>", "svg", "<math><mo largeop=\"true\" movablelimits=\"true\" accent=\"true\">x</mo></math>");
        in_context!("<math><mo fence=\"true\" FENCE=\"false\" separator=\"true\" SEPARATOR=\"false\" symmetric=\"true\" SYMMETRIC=\"false\">x</mo></math>", "svg", "<math><mo fence=\"true\" separator=\"true\" symmetric=\"true\">x</mo></math>");
        in_context!("<math><mo maxsize=\"1\" MAXSIZE=\"2\" minsize=\"3\" MINSIZE=\"4\">x</mo></math>", "svg", "<math><mo maxsize=\"1\" minsize=\"3\">x</mo></math>");
        in_context!("<math><mo form=\"prefix\" FORM=\"infix\" fence=\"true\" stretchy=\"false\">x</mo></math>", "svg", "<math><mo form=\"prefix\" fence=\"true\" stretchy=\"false\">x</mo></math>");
        in_context!("<math><mo linebreak=\"before\" LINEBREAK=\"after\" linebreakstyle=\"before\" LINEBREAKSTYLE=\"after\" linebreakmultchar=\"a\" LINEBREAKMULTCHAR=\"b\">x</mo></math>", "svg", "<math><mo linebreak=\"before\" linebreakstyle=\"before\" linebreakmultchar=\"a\">x</mo></math>");
        in_context!("<math><mo mathcolor=\"a\" MATHCOLOR=\"b\" mathsize=\"1\" MATHSIZE=\"2\" dir=\"ltr\" DIR=\"rtl\">x</mo></math>", "svg", "<math><mo mathcolor=\"a\" mathsize=\"1\" dir=\"ltr\">x</mo></math>");
        in_context!("<math><mfrac bevelled=\"true\" BEVELLED=\"false\" numalign=\"left\" NUMALIGN=\"right\" denomalign=\"center\" DENOMALIGN=\"right\"><mi>a</mi><mi>b</mi></mfrac></math>", "svg", "<math><mfrac bevelled=\"true\" numalign=\"left\" denomalign=\"center\"><mi>a</mi><mi>b</mi></mfrac></math>");
        in_context!("<math><mroot notation=\"a\" NOTATION=\"b\"></mroot><menclose notation=\"a\" NOTATION=\"b\"><mi>x</mi></menclose></math>", "svg", "<math><mroot notation=\"a\"></mroot><menclose notation=\"a\"><mi>x</mi></menclose></math>");
        in_context!("<math><mstyle scriptminsize=\"1\" SCRIPTMINSIZE=\"2\" scriptsizemultiplier=\"3\" SCRIPTSIZEMULTIPLIER=\"4\" infixlinebreakstyle=\"before\" INFIXLINEBREAKSTYLE=\"after\"></mstyle></math>", "svg", "<math><mstyle scriptminsize=\"1\" scriptsizemultiplier=\"3\" infixlinebreakstyle=\"before\"></mstyle></math>");
        in_context!("<math><mpadded voffset=\"1\" VOFFSET=\"2\" height=\"3\" HEIGHT=\"4\" depth=\"5\" DEPTH=\"6\" lsoffset=\"7\" LSOFFSET=\"8\"></mpadded>", "svg", "<math><mpadded voffset=\"1\" height=\"3\" depth=\"5\" lsoffset=\"7\"></mpadded></math>");
        in_context!("<math><mtd columnalign=\"left\" COLUMNALIGN=\"right\" rowalign=\"top\" ROWALIGN=\"bottom\" columnlines=\"a\" COLUMNLINES=\"b\" rowlines=\"c\" ROWLINES=\"d\" columnspan=\"1\" COLUMNSPAN=\"2\" rowspan=\"3\" ROWSPAN=\"4\"><mi>x</mi></mtd></math>", "svg", "<math><mtd columnalign=\"left\" rowalign=\"top\" columnlines=\"a\" rowlines=\"c\" columnspan=\"1\" rowspan=\"3\"><mi>x</mi></mtd></math>");
        in_context!("<math><mtable align=\"left\" ALIGN=\"right\" rowalign=\"top\" ROWALIGN=\"bottom\" columnalign=\"left\" COLUMNALIGN=\"right\" groupalign=\"a\" GROUPALIGN=\"b\" alignmentscope=\"c\" ALIGNMENTSCOPE=\"d\" columnwidth=\"1\" COLUMNWIDTH=\"2\" width=\"3\" WIDTH=\"4\" rowspacing=\"5\" ROWSPACING=\"6\" columnspacing=\"7\" COLUMNSPACING=\"8\" framespacing=\"9\" FRAMESPACING=\"10\" frame=\"solid\" FRAME=\"dashed\" equalrows=\"true\" EQUALROWS=\"false\" equalcolumns=\"true\" EQUALCOLUMNS=\"false\" displaystyle=\"true\" DISPLAYSTYLE=\"false\" side=\"left\" SIDE=\"right\" minlabelspacing=\"1\" MINLABELSPACING=\"2\"></mtable></math>", "svg", "<math><mtable align=\"left\" rowalign=\"top\" columnalign=\"left\" groupalign=\"a\" alignmentscope=\"c\" columnwidth=\"1\" width=\"3\" rowspacing=\"5\" columnspacing=\"7\" framespacing=\"9\" frame=\"solid\" equalrows=\"true\" equalcolumns=\"true\" displaystyle=\"true\" side=\"left\" minlabelspacing=\"1\"></mtable></math>");
        in_context!("<math><maction actiontype=\"toggle\" ACTIONTYPE=\"statusline\" xref=\"a\" XREF=\"b\"><mi>x</mi></maction></math>", "svg", "<math><maction actiontype=\"toggle\" xref=\"a\"><mi>x</mi></maction></math>");
        in_context!("<math><semantics><mi>x</mi><annotation encoding=\"a\" ENCODING=\"b\" src=\"c\" SRC=\"d\" cd=\"e\" CD=\"f\" name=\"g\" NAME=\"h\"></annotation></semantics></math>", "svg", "<math><semantics><mi>x</mi><annotation encoding=\"a\" src=\"c\" cd=\"e\" name=\"g\"></annotation></semantics></math>");
        in_context!("<math><mglyph alt=\"a\" ALT=\"b\" index=\"1\" INDEX=\"2\" mathbackground=\"c\" MATHBACKGROUND=\"d\" width=\"1\" WIDTH=\"2\" height=\"3\" HEIGHT=\"4\" valign=\"top\" VALIGN=\"bottom\"></mglyph></math>", "svg", "<math><mglyph alt=\"a\" index=\"1\" mathbackground=\"c\" width=\"1\" height=\"3\" valign=\"top\"></mglyph></math>");
        in_context!("<math><maligngroup groupalign=\"left\" GROUPALIGN=\"right\"></maligngroup></math>", "svg", "<math><maligngroup groupalign=\"left\"></maligngroup></math>");
        in_context!("<math><mlabeledtr><mtd><mi>x</mi></mtd></mlabeledtr></math>", "svg", "<math><mlabeledtr><mtd><mi>x</mi></mtd></mlabeledtr></math>");
        in_context!("<math><mmultiscripts><mi>x</mi><mprescripts></mprescripts><none></none></mmultiscripts></math>", "svg", "<math><mmultiscripts><mi>x</mi><mprescripts></mprescripts><none></none></mmultiscripts></math>");
        in_context!("<svg><math><mi mathvariant=\"bold\" MATHVARIANT=\"normal\">x</mi></math></svg>", "svg", "<svg><math><mi mathvariant=\"bold\">x</mi></math></svg>");
        in_context!("<svg><desc><math><mi definitionurl=\"a\" DEFINITIONURL=\"b\">x</mi></math></desc></svg>", "svg", "<svg><desc><math><mi definitionURL=\"a\">x</mi></math></desc></svg>");
        in_context!("<math><mtext><svg viewbox=\"0 0 1 1\"></svg></mtext></math>", "svg", "<math><mtext><svg viewBox=\"0 0 1 1\"></svg></mtext></math>");
        inert_document!("<svg viewBox=\"0 0 1 1\"></svg>", "<html><head></head><body><svg viewBox=\"0 0 1 1\"></svg></body></html>", Some("<body><svg viewBox=\"0 0 1 1\"></svg></body>"));
        inert_document!("<svg viewbox=\"0 0 1 1\"></svg>", "<html><head></head><body><svg viewBox=\"0 0 1 1\"></svg></body></html>", Some("<body><svg viewBox=\"0 0 1 1\"></svg></body>"));
        inert_document!("<svg VIEWBOX=\"0 0 1 1\"></svg>", "<html><head></head><body><svg viewBox=\"0 0 1 1\"></svg></body></html>", Some("<body><svg viewBox=\"0 0 1 1\"></svg></body>"));
        inert_document!("<svg viewBox=\"0 0 1 1\" viewbox=\"1 1 1 1\"></svg>", "<html><head></head><body><svg viewBox=\"0 0 1 1\"></svg></body></html>", Some("<body><svg viewBox=\"0 0 1 1\"></svg></body>"));
        inert_document!("<svg viewbox=\"0 0 1 1\" viewBox=\"1 1 1 1\"></svg>", "<html><head></head><body><svg viewBox=\"0 0 1 1\"></svg></body></html>", Some("<body><svg viewBox=\"0 0 1 1\"></svg></body>"));
        inert_document!("<svg preserveAspectRatio=\"none\" PRESERVEASPECTRATIO=\"xMidYMid\"></svg>", "<html><head></head><body><svg preserveAspectRatio=\"none\"></svg></body></html>", Some("<body><svg preserveAspectRatio=\"none\"></svg></body>"));
        inert_document!("<svg><text textLength=\"5\" TEXTLENGTH=\"6\" lengthAdjust=\"spacing\" LENGTHADJUST=\"spacingAndGlyphs\">x</text></svg>", "<html><head></head><body><svg><text textLength=\"5\" lengthAdjust=\"spacing\">x</text></svg></body></html>", Some("<body><svg><text textLength=\"5\" lengthAdjust=\"spacing\">x</text></svg></body>"));
        inert_document!("<svg><foreignObject width=\"1\" HEIGHT=\"2\"><div A=1 a=2></div></foreignObject></svg>", "<html><head></head><body><svg><foreignObject width=\"1\" height=\"2\"><div a=\"1\"></div></foreignObject></svg></body></html>", Some("<body><svg><foreignObject width=\"1\" height=\"2\"><div a=\"1\"></div></foreignObject></svg></body>"));
        inert_document!("<svg><foreignobject WIDTH=\"1\" height=\"2\"><div A=1 a=2></div></foreignobject></svg>", "<html><head></head><body><svg><foreignObject width=\"1\" height=\"2\"><div a=\"1\"></div></foreignObject></svg></body></html>", Some("<body><svg><foreignObject width=\"1\" height=\"2\"><div a=\"1\"></div></foreignObject></svg></body>"));
        inert_document!("<svg><a xlink:href=\"#a\" XLINK:HREF=\"#b\"><text x=\"1\" X=\"2\">t</text></a></svg>", "<html><head></head><body><svg><a xlink:href=\"#a\"><text x=\"1\">t</text></a></svg></body></html>", Some("<body><svg><a xlink:href=\"#a\"><text x=\"1\">t</text></a></svg></body>"));
        inert_document!("<svg><a xlink:actuate=\"x\" xlink:show=\"y\" XLINK:TYPE=\"z\"></a></svg>", "<html><head></head><body><svg><a xlink:actuate=\"x\" xlink:show=\"y\" xlink:type=\"z\"></a></svg></body></html>", Some("<body><svg><a xlink:actuate=\"x\" xlink:show=\"y\" xlink:type=\"z\"></a></svg></body>"));
        inert_document!("<svg><use href=\"#a\" HREF=\"#b\"></use></svg>", "<html><head></head><body><svg><use href=\"#a\"></use></svg></body></html>", Some("<body><svg><use href=\"#a\"></use></svg></body>"));
        inert_document!("<svg><image href=\"a\" HREF=\"b\"></image></svg>", "<html><head></head><body><svg><image href=\"a\"></image></svg></body></html>", Some("<body><svg><image href=\"a\"></image></svg></body>"));
        inert_document!("<svg><desc><div A=1 a=2></div></desc><title><span B=1 b=2></span></title></svg>", "<html><head></head><body><svg><desc><div a=\"1\"></div></desc><title><span b=\"1\"></span></title></svg></body></html>", Some("<body><svg><desc><div a=\"1\"></div></desc><title><span b=\"1\"></span></title></svg></body>"));
        inert_document!("<svg><foreignObject><svg viewBox=\"0 0 1 1\"></svg></foreignObject></svg>", "<html><head></head><body><svg><foreignObject><svg viewBox=\"0 0 1 1\"></svg></foreignObject></svg></body></html>", Some("<body><svg><foreignObject><svg viewBox=\"0 0 1 1\"></svg></foreignObject></svg></body>"));
        inert_document!("<svg><template><div A=1 a=2></div><svg viewbox=\"0 0 1 1\"></svg></template></svg>", "<html><head></head><body><svg><template></template></svg><div a=\"1\"></div><svg viewBox=\"0 0 1 1\"></svg></body></html>", Some("<body><svg><template></template></svg><div a=\"1\"></div><svg viewBox=\"0 0 1 1\"></svg></body>"));
        inert_document!("<svg><template viewBox=\"0 0 1 1\" viewbox=\"1 1 1 1\"></template></svg>", "<html><head></head><body><svg><template viewBox=\"0 0 1 1\"></template></svg></body></html>", Some("<body><svg><template viewBox=\"0 0 1 1\"></template></svg></body>"));
        inert_document!("<svg><style A=1 a=2>x</style><title B=1 b=2>t</title></svg>", "<html><head></head><body><svg><style a=\"1\">x</style><title b=\"1\">t</title></svg></body></html>", Some("<body><svg><style a=\"1\">x</style><title b=\"1\">t</title></svg></body>"));
        inert_document!("<svg><clipPath clipPathUnits=\"userSpaceOnUse\" CLIPPATHUNITS=\"objectBoundingBox\"></clipPath></svg>", "<html><head></head><body><svg><clipPath clipPathUnits=\"userSpaceOnUse\"></clipPath></svg></body></html>", Some("<body><svg><clipPath clipPathUnits=\"userSpaceOnUse\"></clipPath></svg></body>"));
        inert_document!("<svg><feColorMatrix type=\"saturate\" TYPE=\"hueRotate\" values=\"1\"></feColorMatrix></svg>", "<html><head></head><body><svg><feColorMatrix type=\"saturate\" values=\"1\"></feColorMatrix></svg></body></html>", Some("<body><svg><feColorMatrix type=\"saturate\" values=\"1\"></feColorMatrix></svg></body>"));
        inert_document!("<svg><animate attributeName=\"x\" ATTRIBUTENAME=\"y\"></animate></svg>", "<html><head></head><body><svg><animate attributeName=\"x\"></animate></svg></body></html>", Some("<body><svg><animate attributeName=\"x\"></animate></svg></body>"));
        inert_document!("<svg><glyph unicode=\"a\" UNICODE=\"b\"></glyph></svg>", "<html><head></head><body><svg><glyph unicode=\"a\"></glyph></svg></body></html>", Some("<body><svg><glyph unicode=\"a\"></glyph></svg></body>"));
        inert_document!("<svg><script type=\"text/javascript\" TYPE=\"x\">/*a*/</script></svg>", "<html><head></head><body><svg><script type=\"text/javascript\">/*a*/</script></svg></body></html>", Some("<body><svg><script type=\"text/javascript\">/*a*/</script></svg></body>"));
        inert_document!("<svg><g requiredExtensions=\"a\" REQUIREDEXTENSIONS=\"b\" requiredFeatures=\"c\" systemLanguage=\"d\"></g></svg>", "<html><head></head><body><svg><g requiredExtensions=\"a\" requiredFeatures=\"c\" systemLanguage=\"d\"></g></svg></body></html>", Some("<body><svg><g requiredExtensions=\"a\" requiredFeatures=\"c\" systemLanguage=\"d\"></g></svg></body>"));
        inert_document!("<svg><text zoomAndPan=\"disable\" ZOOMPAN=\"disable\"></text></svg>", "<html><head></head><body><svg><text zoomAndPan=\"disable\" zoompan=\"disable\"></text></svg></body></html>", Some("<body><svg><text zoomAndPan=\"disable\" zoompan=\"disable\"></text></svg></body>"));
        inert_document!("<svg><view viewTarget=\"a\" VIEWTARGET=\"b\"></view></svg>", "<html><head></head><body><svg><view viewTarget=\"a\"></view></svg></body></html>", Some("<body><svg><view viewTarget=\"a\"></view></svg></body>"));
        inert_document!("<svg><animateMotion path=\"a\" PATH=\"b\" keyPoints=\"c\" KEYSPLINES=\"d\"></animateMotion></svg>", "<html><head></head><body><svg><animateMotion path=\"a\" keyPoints=\"c\" keySplines=\"d\"></animateMotion></svg></body></html>", Some("<body><svg><animateMotion path=\"a\" keyPoints=\"c\" keySplines=\"d\"></animateMotion></svg></body>"));
        inert_document!("<svg><textPath startOffset=\"a\" STARTOFFSET=\"b\">t</textPath></svg>", "<html><head></head><body><svg><textPath startOffset=\"a\">t</textPath></svg></body></html>", Some("<body><svg><textPath startOffset=\"a\">t</textPath></svg></body>"));
        inert_document!("<svg><mask maskContentUnits=\"a\" MASKCONTENTUNITS=\"b\"></mask></svg>", "<html><head></head><body><svg><mask maskContentUnits=\"a\"></mask></svg></body></html>", Some("<body><svg><mask maskContentUnits=\"a\"></mask></svg></body>"));
        inert_document!("<svg><pattern patternContentUnits=\"a\" PATTERNUITS=\"b\"></pattern></svg>", "<html><head></head><body><svg><pattern patternContentUnits=\"a\" patternuits=\"b\"></pattern></svg></body></html>", Some("<body><svg><pattern patternContentUnits=\"a\" patternuits=\"b\"></pattern></svg></body>"));
        inert_document!("<svg><filter primitiveUnits=\"a\" PRIMITIVEUNITS=\"b\"></filter></svg>", "<html><head></head><body><svg><filter primitiveUnits=\"a\"></filter></svg></body></html>", Some("<body><svg><filter primitiveUnits=\"a\"></filter></svg></body>"));
        inert_document!("<svg><feDiffuseLighting surfaceScale=\"1\" SURFACESCALE=\"2\" diffuseConstant=\"3\" kernelUnitLength=\"4\"></feDiffuseLighting></svg>", "<html><head></head><body><svg><feDiffuseLighting surfaceScale=\"1\" diffuseConstant=\"3\" kernelUnitLength=\"4\"></feDiffuseLighting></svg></body></html>", Some("<body><svg><feDiffuseLighting surfaceScale=\"1\" diffuseConstant=\"3\" kernelUnitLength=\"4\"></feDiffuseLighting></svg></body>"));
        inert_document!("<svg><feConvolveMatrix order=\"1\" ORDER=\"2\" edgeMode=\"a\"></feConvolveMatrix></svg>", "<html><head></head><body><svg><feConvolveMatrix order=\"1\" edgeMode=\"a\"></feConvolveMatrix></svg></body></html>", Some("<body><svg><feConvolveMatrix order=\"1\" edgeMode=\"a\"></feConvolveMatrix></svg></body>"));
        inert_document!("<svg><feComposite k1=\"1\" K1=\"2\" k2=\"3\" k3=\"4\" k4=\"5\" in=\"a\" IN=\"b\" in2=\"c\" operator=\"d\" OPERATOR=\"e\"></feComposite></svg>", "<html><head></head><body><svg><feComposite k1=\"1\" k2=\"3\" k3=\"4\" k4=\"5\" in=\"a\" in2=\"c\" operator=\"d\"></feComposite></svg></body></html>", Some("<body><svg><feComposite k1=\"1\" k2=\"3\" k3=\"4\" k4=\"5\" in=\"a\" in2=\"c\" operator=\"d\"></feComposite></svg></body>"));
        inert_document!("<svg><feComponentTransfer><feFuncR type=\"table\" TYPE=\"gamma\" tableValues=\"1\" amplitude=\"2\" exponent=\"3\" offset=\"4\" slope=\"5\" intercept=\"6\"></feFuncR></feComponentTransfer></svg>", "<html><head></head><body><svg><feComponentTransfer><feFuncR type=\"table\" tableValues=\"1\" amplitude=\"2\" exponent=\"3\" offset=\"4\" slope=\"5\" intercept=\"6\"></feFuncR></feComponentTransfer></svg></body></html>", Some("<body><svg><feComponentTransfer><feFuncR type=\"table\" tableValues=\"1\" amplitude=\"2\" exponent=\"3\" offset=\"4\" slope=\"5\" intercept=\"6\"></feFuncR></feComponentTransfer></svg></body>"));
        inert_document!("<svg><g gradientUnits=\"a\" GRADIENTUNITS=\"b\" gradientTransform=\"c\" spreadMethod=\"d\" SPREADMETHOD=\"e\"></g></svg>", "<html><head></head><body><svg><g gradientUnits=\"a\" gradientTransform=\"c\" spreadMethod=\"d\"></g></svg></body></html>", Some("<body><svg><g gradientUnits=\"a\" gradientTransform=\"c\" spreadMethod=\"d\"></g></svg></body>"));
        inert_document!("<svg><g baseFrequency=\"a\" BASEFREQUENCY=\"b\" numOctaves=\"c\" stitchTiles=\"d\" stitchTiles=\"e\"></g></svg>", "<html><head></head><body><svg><g baseFrequency=\"a\" numOctaves=\"c\" stitchTiles=\"d\"></g></svg></body></html>", Some("<body><svg><g baseFrequency=\"a\" numOctaves=\"c\" stitchTiles=\"d\"></g></svg></body>"));
        inert_document!("<svg><g limitingConeAngle=\"a\" LIMITINGCONEANGLE=\"b\"></g></svg>", "<html><head></head><body><svg><g limitingConeAngle=\"a\"></g></svg></body></html>", Some("<body><svg><g limitingConeAngle=\"a\"></g></svg></body>"));
        inert_document!("<svg><g edgeMode=\"a\" preserveAlpha=\"b\" preserveAlpha=\"c\"></g></svg>", "<html><head></head><body><svg><g edgeMode=\"a\" preserveAlpha=\"b\"></g></svg></body></html>", Some("<body><svg><g edgeMode=\"a\" preserveAlpha=\"b\"></g></svg></body>"));
        inert_document!("<svg><text x=\"1\" y=\"2\" X=\"3\" Y=\"4\" dx=\"5\" DX=\"6\">t</text></svg>", "<html><head></head><body><svg><text x=\"1\" y=\"2\" dx=\"5\">t</text></svg></body></html>", Some("<body><svg><text x=\"1\" y=\"2\" dx=\"5\">t</text></svg></body>"));
        inert_document!("<svg><g transform=\"a\" TRANSFORM=\"b\" style=\"c\" STYLE=\"d\" class=\"e\" CLASS=\"f\" id=\"g\" ID=\"h\"></g></svg>", "<html><head></head><body><svg><g transform=\"a\" style=\"c\" class=\"e\" id=\"g\"></g></svg></body></html>", Some("<body><svg><g transform=\"a\" style=\"c\" class=\"e\" id=\"g\"></g></svg></body>"));
        inert_document!("<svg><g clip-path=\"a\" CLIP-PATH=\"b\" fill-rule=\"c\" FILL-RULE=\"d\" stroke-width=\"e\"></g></svg>", "<html><head></head><body><svg><g clip-path=\"a\" fill-rule=\"c\" stroke-width=\"e\"></g></svg></body></html>", Some("<body><svg><g clip-path=\"a\" fill-rule=\"c\" stroke-width=\"e\"></g></svg></body>"));
        inert_document!("<svg><g xml:lang=\"a\" XML:LANG=\"b\" xml:space=\"c\" XML:SPACE=\"d\"></g></svg>", "<html><head></head><body><svg><g xml:lang=\"a\" xml:space=\"c\"></g></svg></body></html>", Some("<body><svg><g xml:lang=\"a\" xml:space=\"c\"></g></svg></body>"));
        inert_document!("<svg><g xmlns=\"a\" XMLNS=\"b\" xmlns:xlink=\"c\" XMLNS:XLINK=\"d\"></g></svg>", "<html><head></head><body><svg><g xmlns=\"a\" xmlns:xlink=\"c\"></g></svg></body></html>", Some("<body><svg><g xmlns=\"a\" xmlns:xlink=\"c\"></g></svg></body>"));
        inert_document!("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 1 1\"></svg>", "<html><head></head><body><svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 1 1\"></svg></body></html>", Some("<body><svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 1 1\"></svg></body>"));
        inert_document!("<math><mi mathvariant=\"bold\" MATHVARIANT=\"normal\">x</mi></math>", "<html><head></head><body><math><mi mathvariant=\"bold\">x</mi></math></body></html>", Some("<body><math><mi mathvariant=\"bold\">x</mi></math></body>"));
        inert_document!("<math><mi definitionurl=\"a\" DEFINITIONURL=\"b\">x</mi></math>", "<html><head></head><body><math><mi definitionURL=\"a\">x</mi></math></body></html>", Some("<body><math><mi definitionURL=\"a\">x</mi></math></body>"));
        inert_document!("<math><mi DEFINITIONURL=\"b\" definitionurl=\"a\">x</mi></math>", "<html><head></head><body><math><mi definitionURL=\"b\">x</mi></math></body></html>", Some("<body><math><mi definitionURL=\"b\">x</mi></math></body>"));
        inert_document!("<math><mspace width=\"1\" WIDTH=\"2\"></mspace>", "<html><head></head><body><math><mspace width=\"1\"></mspace></math></body></html>", Some("<body><math><mspace width=\"1\"></mspace></math></body>"));
        inert_document!("<math><mtext mathbackground=\"a\" MATHBACKGROUND=\"b\">x</mtext></math>", "<html><head></head><body><math><mtext mathbackground=\"a\">x</mtext></math></body></html>", Some("<body><math><mtext mathbackground=\"a\">x</mtext></math></body>"));
        inert_document!("<math><mrow scriptlevel=\"1\" SCRIPTLEVEL=\"2\" displaystyle=\"true\" DISPLAYSTYLE=\"false\"><mi>x</mi></mrow></math>", "<html><head></head><body><math><mrow scriptlevel=\"1\" displaystyle=\"true\"><mi>x</mi></mrow></math></body></html>", Some("<body><math><mrow scriptlevel=\"1\" displaystyle=\"true\"><mi>x</mi></mrow></math></body>"));
        inert_document!("<math><annotation-xml encoding=\"text/html\"><div A=1 a=2></div></annotation-xml></math>", "<html><head></head><body><math><annotation-xml encoding=\"text/html\"><div a=\"1\"></div></annotation-xml></math></body></html>", Some("<body><math><annotation-xml encoding=\"text/html\"><div a=\"1\"></div></annotation-xml></math></body>"));
        inert_document!("<math><mtext><div A=1 a=2></div></mtext></math>", "<html><head></head><body><math><mtext><div a=\"1\"></div></mtext></math></body></html>", Some("<body><math><mtext><div a=\"1\"></div></mtext></math></body>"));
        inert_document!("<math><ms><mglyph src=\"a\" SRC=\"b\"></mglyph><malignmark edge=\"left\" EDGE=\"right\"></malignmark></ms></math>", "<html><head></head><body><math><ms><mglyph src=\"a\"></mglyph><malignmark edge=\"left\"></malignmark></ms></math></body></html>", Some("<body><math><ms><mglyph src=\"a\"></mglyph><malignmark edge=\"left\"></malignmark></ms></math></body>"));
        inert_document!("<math><mo lspace=\"1\" LSPACE=\"2\" rspace=\"3\" stretchy=\"true\" STRETCHY=\"false\">+</mo></math>", "<html><head></head><body><math><mo lspace=\"1\" rspace=\"3\" stretchy=\"true\">+</mo></math></body></html>", Some("<body><math><mo lspace=\"1\" rspace=\"3\" stretchy=\"true\">+</mo></math></body>"));
        inert_document!("<math><mo largeop=\"true\" LARGEOP=\"false\" movablelimits=\"true\" MOVABLELIMITS=\"false\" accent=\"true\" ACCENT=\"false\">x</mo></math>", "<html><head></head><body><math><mo largeop=\"true\" movablelimits=\"true\" accent=\"true\">x</mo></math></body></html>", Some("<body><math><mo largeop=\"true\" movablelimits=\"true\" accent=\"true\">x</mo></math></body>"));
        inert_document!("<math><mo fence=\"true\" FENCE=\"false\" separator=\"true\" SEPARATOR=\"false\" symmetric=\"true\" SYMMETRIC=\"false\">x</mo></math>", "<html><head></head><body><math><mo fence=\"true\" separator=\"true\" symmetric=\"true\">x</mo></math></body></html>", Some("<body><math><mo fence=\"true\" separator=\"true\" symmetric=\"true\">x</mo></math></body>"));
        inert_document!("<math><mo maxsize=\"1\" MAXSIZE=\"2\" minsize=\"3\" MINSIZE=\"4\">x</mo></math>", "<html><head></head><body><math><mo maxsize=\"1\" minsize=\"3\">x</mo></math></body></html>", Some("<body><math><mo maxsize=\"1\" minsize=\"3\">x</mo></math></body>"));
        inert_document!("<math><mo form=\"prefix\" FORM=\"infix\" fence=\"true\" stretchy=\"false\">x</mo></math>", "<html><head></head><body><math><mo form=\"prefix\" fence=\"true\" stretchy=\"false\">x</mo></math></body></html>", Some("<body><math><mo form=\"prefix\" fence=\"true\" stretchy=\"false\">x</mo></math></body>"));
        inert_document!("<math><mo linebreak=\"before\" LINEBREAK=\"after\" linebreakstyle=\"before\" LINEBREAKSTYLE=\"after\" linebreakmultchar=\"a\" LINEBREAKMULTCHAR=\"b\">x</mo></math>", "<html><head></head><body><math><mo linebreak=\"before\" linebreakstyle=\"before\" linebreakmultchar=\"a\">x</mo></math></body></html>", Some("<body><math><mo linebreak=\"before\" linebreakstyle=\"before\" linebreakmultchar=\"a\">x</mo></math></body>"));
        inert_document!("<math><mo mathcolor=\"a\" MATHCOLOR=\"b\" mathsize=\"1\" MATHSIZE=\"2\" dir=\"ltr\" DIR=\"rtl\">x</mo></math>", "<html><head></head><body><math><mo mathcolor=\"a\" mathsize=\"1\" dir=\"ltr\">x</mo></math></body></html>", Some("<body><math><mo mathcolor=\"a\" mathsize=\"1\" dir=\"ltr\">x</mo></math></body>"));
        inert_document!("<math><mfrac bevelled=\"true\" BEVELLED=\"false\" numalign=\"left\" NUMALIGN=\"right\" denomalign=\"center\" DENOMALIGN=\"right\"><mi>a</mi><mi>b</mi></mfrac></math>", "<html><head></head><body><math><mfrac bevelled=\"true\" numalign=\"left\" denomalign=\"center\"><mi>a</mi><mi>b</mi></mfrac></math></body></html>", Some("<body><math><mfrac bevelled=\"true\" numalign=\"left\" denomalign=\"center\"><mi>a</mi><mi>b</mi></mfrac></math></body>"));
        inert_document!("<math><mroot notation=\"a\" NOTATION=\"b\"></mroot><menclose notation=\"a\" NOTATION=\"b\"><mi>x</mi></menclose></math>", "<html><head></head><body><math><mroot notation=\"a\"></mroot><menclose notation=\"a\"><mi>x</mi></menclose></math></body></html>", Some("<body><math><mroot notation=\"a\"></mroot><menclose notation=\"a\"><mi>x</mi></menclose></math></body>"));
        inert_document!("<math><mstyle scriptminsize=\"1\" SCRIPTMINSIZE=\"2\" scriptsizemultiplier=\"3\" SCRIPTSIZEMULTIPLIER=\"4\" infixlinebreakstyle=\"before\" INFIXLINEBREAKSTYLE=\"after\"></mstyle></math>", "<html><head></head><body><math><mstyle scriptminsize=\"1\" scriptsizemultiplier=\"3\" infixlinebreakstyle=\"before\"></mstyle></math></body></html>", Some("<body><math><mstyle scriptminsize=\"1\" scriptsizemultiplier=\"3\" infixlinebreakstyle=\"before\"></mstyle></math></body>"));
        inert_document!("<math><mpadded voffset=\"1\" VOFFSET=\"2\" height=\"3\" HEIGHT=\"4\" depth=\"5\" DEPTH=\"6\" lsoffset=\"7\" LSOFFSET=\"8\"></mpadded>", "<html><head></head><body><math><mpadded voffset=\"1\" height=\"3\" depth=\"5\" lsoffset=\"7\"></mpadded></math></body></html>", Some("<body><math><mpadded voffset=\"1\" height=\"3\" depth=\"5\" lsoffset=\"7\"></mpadded></math></body>"));
        inert_document!("<math><mtd columnalign=\"left\" COLUMNALIGN=\"right\" rowalign=\"top\" ROWALIGN=\"bottom\" columnlines=\"a\" COLUMNLINES=\"b\" rowlines=\"c\" ROWLINES=\"d\" columnspan=\"1\" COLUMNSPAN=\"2\" rowspan=\"3\" ROWSPAN=\"4\"><mi>x</mi></mtd></math>", "<html><head></head><body><math><mtd columnalign=\"left\" rowalign=\"top\" columnlines=\"a\" rowlines=\"c\" columnspan=\"1\" rowspan=\"3\"><mi>x</mi></mtd></math></body></html>", Some("<body><math><mtd columnalign=\"left\" rowalign=\"top\" columnlines=\"a\" rowlines=\"c\" columnspan=\"1\" rowspan=\"3\"><mi>x</mi></mtd></math></body>"));
        inert_document!("<math><mtable align=\"left\" ALIGN=\"right\" rowalign=\"top\" ROWALIGN=\"bottom\" columnalign=\"left\" COLUMNALIGN=\"right\" groupalign=\"a\" GROUPALIGN=\"b\" alignmentscope=\"c\" ALIGNMENTSCOPE=\"d\" columnwidth=\"1\" COLUMNWIDTH=\"2\" width=\"3\" WIDTH=\"4\" rowspacing=\"5\" ROWSPACING=\"6\" columnspacing=\"7\" COLUMNSPACING=\"8\" framespacing=\"9\" FRAMESPACING=\"10\" frame=\"solid\" FRAME=\"dashed\" equalrows=\"true\" EQUALROWS=\"false\" equalcolumns=\"true\" EQUALCOLUMNS=\"false\" displaystyle=\"true\" DISPLAYSTYLE=\"false\" side=\"left\" SIDE=\"right\" minlabelspacing=\"1\" MINLABELSPACING=\"2\"></mtable></math>", "<html><head></head><body><math><mtable align=\"left\" rowalign=\"top\" columnalign=\"left\" groupalign=\"a\" alignmentscope=\"c\" columnwidth=\"1\" width=\"3\" rowspacing=\"5\" columnspacing=\"7\" framespacing=\"9\" frame=\"solid\" equalrows=\"true\" equalcolumns=\"true\" displaystyle=\"true\" side=\"left\" minlabelspacing=\"1\"></mtable></math></body></html>", Some("<body><math><mtable align=\"left\" rowalign=\"top\" columnalign=\"left\" groupalign=\"a\" alignmentscope=\"c\" columnwidth=\"1\" width=\"3\" rowspacing=\"5\" columnspacing=\"7\" framespacing=\"9\" frame=\"solid\" equalrows=\"true\" equalcolumns=\"true\" displaystyle=\"true\" side=\"left\" minlabelspacing=\"1\"></mtable></math></body>"));
        inert_document!("<math><maction actiontype=\"toggle\" ACTIONTYPE=\"statusline\" xref=\"a\" XREF=\"b\"><mi>x</mi></maction></math>", "<html><head></head><body><math><maction actiontype=\"toggle\" xref=\"a\"><mi>x</mi></maction></math></body></html>", Some("<body><math><maction actiontype=\"toggle\" xref=\"a\"><mi>x</mi></maction></math></body>"));
        inert_document!("<math><semantics><mi>x</mi><annotation encoding=\"a\" ENCODING=\"b\" src=\"c\" SRC=\"d\" cd=\"e\" CD=\"f\" name=\"g\" NAME=\"h\"></annotation></semantics></math>", "<html><head></head><body><math><semantics><mi>x</mi><annotation encoding=\"a\" src=\"c\" cd=\"e\" name=\"g\"></annotation></semantics></math></body></html>", Some("<body><math><semantics><mi>x</mi><annotation encoding=\"a\" src=\"c\" cd=\"e\" name=\"g\"></annotation></semantics></math></body>"));
        inert_document!("<math><mglyph alt=\"a\" ALT=\"b\" index=\"1\" INDEX=\"2\" mathbackground=\"c\" MATHBACKGROUND=\"d\" width=\"1\" WIDTH=\"2\" height=\"3\" HEIGHT=\"4\" valign=\"top\" VALIGN=\"bottom\"></mglyph></math>", "<html><head></head><body><math><mglyph alt=\"a\" index=\"1\" mathbackground=\"c\" width=\"1\" height=\"3\" valign=\"top\"></mglyph></math></body></html>", Some("<body><math><mglyph alt=\"a\" index=\"1\" mathbackground=\"c\" width=\"1\" height=\"3\" valign=\"top\"></mglyph></math></body>"));
        inert_document!("<math><maligngroup groupalign=\"left\" GROUPALIGN=\"right\"></maligngroup></math>", "<html><head></head><body><math><maligngroup groupalign=\"left\"></maligngroup></math></body></html>", Some("<body><math><maligngroup groupalign=\"left\"></maligngroup></math></body>"));
        inert_document!("<math><mlabeledtr><mtd><mi>x</mi></mtd></mlabeledtr></math>", "<html><head></head><body><math><mlabeledtr><mtd><mi>x</mi></mtd></mlabeledtr></math></body></html>", Some("<body><math><mlabeledtr><mtd><mi>x</mi></mtd></mlabeledtr></math></body>"));
        inert_document!("<math><mmultiscripts><mi>x</mi><mprescripts></mprescripts><none></none></mmultiscripts></math>", "<html><head></head><body><math><mmultiscripts><mi>x</mi><mprescripts></mprescripts><none></none></mmultiscripts></math></body></html>", Some("<body><math><mmultiscripts><mi>x</mi><mprescripts></mprescripts><none></none></mmultiscripts></math></body>"));
        inert_document!("<svg><math><mi mathvariant=\"bold\" MATHVARIANT=\"normal\">x</mi></math></svg>", "<html><head></head><body><svg><math><mi mathvariant=\"bold\">x</mi></math></svg></body></html>", Some("<body><svg><math><mi mathvariant=\"bold\">x</mi></math></svg></body>"));
        inert_document!("<svg><desc><math><mi definitionurl=\"a\" DEFINITIONURL=\"b\">x</mi></math></desc></svg>", "<html><head></head><body><svg><desc><math><mi definitionURL=\"a\">x</mi></math></desc></svg></body></html>", Some("<body><svg><desc><math><mi definitionURL=\"a\">x</mi></math></desc></svg></body>"));
        inert_document!("<math><mtext><svg viewbox=\"0 0 1 1\"></svg></mtext></math>", "<html><head></head><body><math><mtext><svg viewBox=\"0 0 1 1\"></svg></mtext></math></body></html>", Some("<body><math><mtext><svg viewBox=\"0 0 1 1\"></svg></mtext></math></body>"));
        inner_html_of!("<svg viewbox=\"0 0 1 1\"></svg>", "<svg viewBox=\"0 0 1 1\"></svg>");
        inner_html_of!("<svg viewBox=\"0 0 1 1\"></svg>", "<svg viewBox=\"0 0 1 1\"></svg>");
        inner_html_of!("<div A=1 a=2></div>", "<div a=\"1\"></div>");
        inner_html_of!("<math><mi definitionurl=\"a\" DEFINITIONURL=\"b\">x</mi></math>", "<math><mi definitionURL=\"a\">x</mi></math>");
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    // CODEX14-TESTS-END
    #[test]
    fn svg_script_keeps_the_source_location_of_its_text() {
        let doc = parse_html("<svg>\n<script>throw Error()</script></svg>");
        let id = doc.get_elements_by_tag_name(doc.root(), "script")[0];
        assert_eq!(doc.script_positions.get(&id), Some(&(2, 9)));
    }

    #[test]
    fn svg_script_needs_its_own_end_tag() {
        for (tail, closed) in [
            ("", false),
            ("</script", false),
            ("</svg>", false),
            ("</script>", true),
            ("</script></svg>", true),
        ] {
            let doc = parse_html(&format!("<!doctype html><svg><script id=s>x{tail}"));
            let script = doc.get_element_by_id("s").unwrap();
            assert_eq!(doc.as_element(script).unwrap().raw_text_unterminated, !closed, "{tail}");
        }
    }

    #[test]
    fn obsolete_void_elements_match_chrome_159() {
        // Chrome 159 (void_probe.py): keygen, basefont, bgsound and param
        // hold no content, and a `frame` outside a frameset is ignored.
        let body = |html: &str| {
            let doc = parse_html(html);
            let body = doc.body().expect("implicit body");
            doc.inner_html(body)
        };
        for tag in ["keygen", "basefont", "bgsound", "param"] {
            assert_eq!(
                body(&format!("<!doctype html><body><{tag}>x</{tag}>y")),
                format!("<{tag}>xy"),
                "{tag}"
            );
        }
        assert_eq!(body("<!doctype html><body><frame>x</frame>y"), "xy");
        let doc = parse_html("<!doctype html><frameset><frame src=a><frame src=b></frameset>");
        let frames = doc.get_elements_by_tag_name(doc.root(), "frame");
        assert_eq!(frames.len(), 2);
        assert_eq!(
            doc.as_element(frames[0]).and_then(|e| e.get_attr("src")),
            Some("a")
        );
    }
}
