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
        // Left out: 1 case(s) that need the adoption agency algorithm (active formatting elements) (not modeled yet).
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
        // Left out: 1 document case(s) and as many fragment cases that need foster parenting (not modeled yet).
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
