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
    is_void_element, CanvasSurface, CompatMode, DocNodeMeta, DocWrapperKind, DoctypeData, Document,
    ElementData, Namespace, Node, NodeId, NodeKind,
};
pub use parser::{parse_fragment, parse_fragment_with_context, parse_html, FragmentContext};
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
    fn compat_mode_handles_legacy_doctypes_xml_fixed_mode_and_subdocuments() {
        let mode = |html: &str| {
            let doc = parse_html(html);
            doc.compat_mode(doc.root(), "text/html")
        };
        // No doctype and non-HTML doctype names are quirks.
        assert_eq!(mode("<p>x"), CompatMode::Quirks);
        assert_eq!(mode("<!DOCTYPE foo><p>x"), CompatMode::Quirks);
        // HTML5 and empty public id are standards.
        assert_eq!(mode("<!DOCTYPE html><p>x"), CompatMode::Standards);
        assert_eq!(
            mode("<!DOCTYPE html SYSTEM \"about:legacy-compat\"><p>x"),
            CompatMode::Standards
        );
        // HTML 4.01 Transitional/Frameset are quirks without a system id and
        // limited-quirks with one.
        assert_eq!(
            mode("<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 4.01 Transitional//EN\">"),
            CompatMode::Quirks
        );
        assert_eq!(
            mode("<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 4.01 Frameset//EN\">"),
            CompatMode::Quirks
        );
        assert_eq!(
            mode("<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 4.01 Transitional//EN\" \"http://www.w3.org/TR/html4/loose.dtd\">"),
            CompatMode::LimitedQuirks
        );
        // XHTML 1.0 Transitional/Frameset are limited-quirks mode.
        assert_eq!(
            mode("<!DOCTYPE HTML PUBLIC \"-//W3C//DTD XHTML 1.0 Transitional//EN\">"),
            CompatMode::LimitedQuirks
        );
        assert_eq!(
            mode("<!DOCTYPE HTML PUBLIC \"-//W3C//DTD XHTML 1.0 Frameset//EN\">"),
            CompatMode::LimitedQuirks
        );
        // Vendor public ids, IBM system id and old W3C/HTML prefix lists.
        assert_eq!(
            mode("<!DOCTYPE HTML PUBLIC \"-//Microsoft//DTD Internet Explorer 3.0 HTML//\">"),
            CompatMode::Quirks
        );
        assert_eq!(
            mode("<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 3.2//EN\">"),
            CompatMode::Quirks
        );
        assert_eq!(
            mode("<!DOCTYPE HTML PUBLIC \"x\" \"http://www.ibm.com/data/dtd/v11/ibmxhtml1-transitional.dtd\">"),
            CompatMode::Quirks
        );
        // XML content types and standalone SVG documents are standards.
        let doc = parse_html("<p>x");
        assert_eq!(
            doc.compat_mode(doc.root(), "application/xml"),
            CompatMode::Standards
        );
        let svg = parse_xml_strict(
            b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>",
        )
        .unwrap();
        assert_eq!(
            svg.compat_mode(svg.root(), "image/svg+xml"),
            CompatMode::Standards
        );
        // An about:srcdoc document is fixed to no-quirks regardless of its
        // content, and document.open() can temporarily force no-quirks on an
        // otherwise quirks document. Neither inherits from another document.
        let mut srcdoc = parse_html("<p>x");
        srcdoc.set_fixed_no_quirks(srcdoc.root(), true);
        assert_eq!(
            srcdoc.compat_mode(srcdoc.root(), "text/html"),
            CompatMode::Standards
        );
        srcdoc.set_fixed_no_quirks(srcdoc.root(), false);
        assert_eq!(
            srcdoc.compat_mode(srcdoc.root(), "text/html"),
            CompatMode::Quirks
        );
        let mut opened = parse_html("<p>x");
        assert_eq!(opened.compat_mode(opened.root(), "text/html"), CompatMode::Quirks);
        opened.set_compat_override(opened.root(), Some(CompatMode::Standards));
        assert_eq!(
            opened.compat_mode(opened.root(), "text/html"),
            CompatMode::Standards
        );
        opened.set_compat_override(opened.root(), None);
        assert_eq!(
            opened.compat_mode(opened.root(), "text/html"),
            CompatMode::Quirks
        );
        // A standalone subdocument has its own doctype despite a standards
        // main document.
        let mut doc = parse_html("<!doctype html><html><body></body></html>");
        let sub = doc.alloc_node(NodeKind::Document);
        let html = doc.create_element("html", Namespace::Html, Vec::new());
        doc.append_child(sub, html);
        assert_eq!(
            doc.compat_mode(doc.root(), "text/html"),
            CompatMode::Standards
        );
        assert_eq!(
            doc.compat_mode(sub, "text/html"),
            CompatMode::Quirks
        );
        let dt = doc.alloc_node(NodeKind::Doctype(Box::new(DoctypeData {
            name: "html".into(),
            ..Default::default()
        })));
        doc.append_child(sub, dt);
        assert_eq!(
            doc.compat_mode(sub, "text/html"),
            CompatMode::Standards
        );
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
