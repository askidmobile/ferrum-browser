//! Scratch-built HTML5 parser, entity decoder, and arena DOM for Ferrum Browser.

mod component;
pub use component::{Reaction, ShadowRoot, valid_custom_element_name};
mod control;
pub use control::{InputKind, RangeSpec, SegmentOutcome, StepError, TemporalKind};
pub mod dom;
pub mod mutation;
pub mod entities;
pub mod parser;
pub mod tokenizer;
pub mod xml;

pub use dom::{
    is_void_element, CanvasSurface, DocNodeMeta, DocWrapperKind, DoctypeData, Document,
    ElementData, Namespace, Node, NodeId, NodeKind,
};
pub use parser::{parse_fragment, parse_html};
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
}
