//! Documents truncated inside a tag or a script: the tokenizer at EOF.
use ferrum_browser::app::BrowserApp;
use ferrum_platform::{PlatformWindow, WindowConfig};
use std::time::{Duration, Instant};

struct Page {
    app: BrowserApp,
    window: PlatformWindow,
}

impl Page {
    fn new(html: &str) -> Self {
        let encoded = ferrum_net::url::percent_encode_query(html).replace('+', "%20");
        let url = format!("data:text/html;charset=utf-8,{encoded}");
        let window = PlatformWindow::new_headless(WindowConfig {
            width: 1000,
            height: 760,
            ..Default::default()
        });
        let app = BrowserApp::new_isolated(1000, 760, Some(&url));
        let mut page = Self { app, window };
        page.load();
        page
    }
    fn load(&mut self) {
        let start = Instant::now();
        loop {
            assert!(
                start.elapsed() < Duration::from_secs(8),
                "navigation did not settle"
            );
            self.app.tick(&mut self.window);
            if self.app.needs_redraw {
                self.app.render_and_present(&mut self.window);
            }
            if !self.app.cur_tab().is_loading() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    fn eval(&mut self, expression: &str) -> String {
        let js = self.app.cur_tab_mut().js.as_mut().unwrap();
        let value = js.eval_script(expression).unwrap();
        let result = js.val_to_string(&value);
        self.app.tick(&mut self.window);
        result
    }
}

#[test]
fn script_without_end_tag_at_eof_is_not_executed() {
    // Chrome 159 (cdata_probe.py, truncated_doc_probe.py): a script whose
    // `</script>` never comes is never prepared or executed; its text stays in
    // the DOM, while a script closed before the cut has run.
    for tag in ["<script>", "<script/>"] {
        let mut p = Page::new(&format!("<!doctype html><body><p>1{tag}window.__s=1"));
        assert_eq!(
            p.eval(
                "String(window.__s === undefined) + '|' + document.getElementsByTagName('script')[0].textContent"
            ),
            "true|window.__s=1",
            "{tag}"
        );
    }
    let mut p = Page::new(
        "<!doctype html><body><p>1<script>window.__s=2</script><p>2<script>window.__t=3",
    );
    assert_eq!(
        p.eval("String(window.__s) + '|' + String(window.__t === undefined)"),
        "2|true"
    );
    assert_eq!(
        p.eval(
            "document.getElementsByTagName('script').length + '|' + document.getElementsByTagName('script')[1].textContent"
        ),
        "2|window.__t=3"
    );
}

#[test]
fn script_end_tag_needs_a_delimiter_and_a_closing_bracket() {
    for (tail, expected) in [
        ("</script", "-|window.__v=1</script"),
        ("</SCRIPT", "-|window.__v=1</SCRIPT"),
        ("</script ", "-|window.__v=1"),
        ("</script/", "-|window.__v=1"),
        ("</script foo = '>", "-|window.__v=1"),
        ("</script foo = '>'>", "1|window.__v=1"),
        ("</script>", "1|window.__v=1"),
    ] {
        let mut p = Page::new(&format!("<!doctype html><body><script>window.__v=1{tail}"));
        assert_eq!(
            p.eval("(window.__v || '-') + '|' + document.querySelector('script').textContent"),
            expected,
            "{tail:?}"
        );
    }
}

#[test]
fn eof_script_is_not_armed_by_reinsertion() {
    let mut p = Page::new("<!doctype html><body><script>window.__moved=1");
    assert_eq!(
        p.eval("const s = document.querySelector('script'); s.remove(); document.body.appendChild(s); String(window.__moved)"),
        "undefined"
    );
}

#[test]
fn moving_template_content_does_not_run_an_eof_script() {
    let mut p = Page::new("<!doctype html><body><template><script>window.cut=1");
    assert_eq!(
        p.eval("document.body.appendChild(document.querySelector('template').content); String(window.cut)"),
        "undefined"
    );
}

#[test]
fn only_an_explicitly_closed_inline_svg_script_runs() {
    for (tail, expected) in [("", "undefined"), ("</script", "undefined"), ("</svg>", "undefined"), ("</script>", "1")] {
        let mut p = Page::new(&format!("<!doctype html><body><svg><script>window.__s=1{tail}"));
        assert_eq!(p.eval("String(window.__s)"), expected, "{tail:?}");
    }
}

#[test]
fn svg_fragment_recognizes_cdata_without_an_explicit_svg_start_tag() {
    let mut p = Page::new("<!doctype html><body><svg id=sv></svg>");
    assert_eq!(
        p.eval("const s = document.getElementById('sv'); s.innerHTML = '<![CDATA[x]]>'; s.firstChild.nodeType + '|' + s.textContent"),
        "3|x"
    );
}

#[test]
fn child_document_only_executes_the_complete_script() {
    let mut p = Page::new(
        r#"<!doctype html><body><script>
            const f = document.body.appendChild(document.createElement('iframe'));
            f.srcdoc = "<!doctype html><body><script>document.body.id='ok'<\/script><script>document.body.id='cut'";
        </script>"#,
    );
    assert_eq!(
        p.eval("document.querySelector('iframe').contentDocument.body.id"),
        "ok"
    );
}

#[test]
fn mathml_script_is_inert_even_when_cdata_looks_like_javascript() {
    for tail in ["", "</script></math>"] {
        let mut p = Page::new(&format!(
            "<!doctype html><body><math><script><![CDATA[window.x=1]]>{tail}"
        ));
        assert_eq!(
            p.eval("String(window.x) + '|' + document.querySelector('script').namespaceURI"),
            "undefined|http://www.w3.org/1998/Math/MathML",
            "{tail}"
        );
    }
}

#[test]
fn html_breakout_does_not_close_and_execute_an_svg_script() {
    let mut p = Page::new("<!doctype html><body><svg><script>window.x=1;<b></b></script>");
    assert_eq!(
        p.eval("String(window.x) + '|' + document.body.innerHTML"),
        "undefined|<svg><script>window.x=1;</script></svg><b></b>"
    );
}

#[test]
fn integration_points_switch_children_to_html() {
    for html in [
        "<svg><foreignObject><script>window.x=1;</script></foreignObject></svg>",
        "<math><mtext><script>window.x=1;</script></mtext></math>",
    ] {
        let mut p = Page::new(&format!("<!doctype html><body>{html}"));
        assert_eq!(
            p.eval("String(window.x) + '|' + document.querySelector('script').namespaceURI"),
            "1|http://www.w3.org/1999/xhtml",
            "{html}"
        );
    }
}

#[test]
fn implicit_html_end_tags_restore_the_svg_script_context() {
    // Chrome 159 (foreign_stack_159.py, foreign_implied_159.py): once the
    // last HTML child of the integration point is closed, `</foreignObject>`
    // pops it however the child was closed.
    for inner in [
        "<p>a<div>b</div>",
        "<p>a<p>b</p>",
        "<li>a<li>b</li>",
        "<dt>a<dd>b</dd>",
        "<option>a<option>b</option>",
        "<table><tr><td>a<td>b</table>",
        "<table><col><tbody><tr><td>a</table>",
        "<table><col><caption>c</caption></table>",
        "<table><colgroup>x<col></colgroup></table>",
        "<table><colgroup><span display:contents><col></span><col></colgroup><tr><td>a</table>",
        "<table><col><tr><td>a</table>",
        "<p>a<hr>",
        "<p>a</p>",
        "<div>x</div>",
        "<span>a</span>",
        "<style>a</style>",
    ] {
        let mut p = Page::new(&format!(
            "<!doctype html><svg><foreignObject>{inner}</foreignObject><script><![CDATA[window.x=1]]></script></svg>"
        ));
        assert_eq!(
            p.eval("const s=document.querySelector('script'); [s.namespaceURI,s.textContent,String(window.x)].join('|')"),
            "http://www.w3.org/2000/svg|window.x=1|1",
            "{inner}"
        );
    }
}

#[test]
fn open_html_child_keeps_the_integration_point_in_html() {
    // Chrome 159 (foreign_implied_159.py): with any HTML child still open,
    // even a non-special one, `</foreignObject>` is a parse error and the
    // following script stays an HTML script.
    for inner in [
        "<p>a<br>",
        "<span>a",
        "<b>a",
        "<label>a",
        "<custom-el>a",
        "<em><i>a",
        "<select><option>a<option>b",
        "<ul><li>a<li>b</li>",
        "<dl><dt>a<dd>b</dd>",
        "<table><tr><td>a<td>b</td></tr>",
        // Chrome 159 (table_in_fo_159.py): the caption closes, the table
        // stays open and keeps the following script inside itself.
        "<table><col><caption>c</caption>",
    ] {
        let mut p = Page::new(&format!(
            "<!doctype html><svg><foreignObject>{inner}</foreignObject><script><![CDATA[window.x=1]]></script></svg>"
        ));
        assert_eq!(
            p.eval("const s=document.querySelector('script'); [s.namespaceURI,s.textContent,String(window.x)].join('|')"),
            "http://www.w3.org/1999/xhtml|<![CDATA[window.x=1]]>|undefined",
            "{inner}"
        );
    }
}

#[test]
fn html_ancestor_end_tag_returns_tokenization_to_html() {
    // Chrome 159 (ancestor_close_159.py): `</div>` closes the unclosed SVG
    // subtree inside it, so the following raw text elements are HTML again.
    let mut p = Page::new("<!doctype html><body><div><svg></div><textarea>a<b>c</textarea>");
    assert_eq!(
        p.eval("const t=document.querySelector('textarea'); [t.namespaceURI,t.value,t.textContent].join('|')"),
        "http://www.w3.org/1999/xhtml|a<b>c|a<b>c"
    );
    let mut p = Page::new("<!doctype html><body><div><svg></div><title>a<b>c</title>");
    assert_eq!(
        p.eval("const t=document.querySelector('title'); [t.namespaceURI,t.textContent].join('|')"),
        "http://www.w3.org/1999/xhtml|a<b>c"
    );
    // The same through innerHTML (scope_frag_159.py, context `div`).
    let mut p = Page::new("<!doctype html><body><div id=d></div>");
    assert_eq!(
        p.eval(
            "document.getElementById('d').innerHTML='<div><svg></div><textarea>a<b>c</textarea>'; const t=document.querySelector('textarea'); [t.namespaceURI,t.textContent,t.parentNode.tagName].join('|')"
        ),
        "http://www.w3.org/1999/xhtml|a<b>c|DIV"
    );
    // A scope boundary keeps the ancestor and the subtree open.
    let mut p = Page::new(
        "<!doctype html><body><div><svg><desc></div><textarea>a<b>c</textarea>",
    );
    assert_eq!(
        p.eval("const t=document.querySelector('textarea'); [t.namespaceURI,t.value,t.parentNode.tagName].join('|')"),
        "http://www.w3.org/1999/xhtml|a<b>c|desc"
    );
}

#[test]
fn root_tags_and_table_parts_do_not_open_elements_in_an_integration_point() {
    // Chrome 159 (root_tags_159.py): a table part without a table, `head`
    // and `frame` are dropped, `<body>` and `<html>` only pass attributes on
    // to the real elements, and none of them leaves the foreign subtree.
    for (inner, body_class, html_x, text) in [
        ("<td>x", "", "false", "x"),
        ("<tr>x", "", "false", "x"),
        ("<tbody>x", "", "false", "x"),
        ("<caption>x", "", "false", "x"),
        ("<body class=added>x</body>", "added", "false", "x"),
        ("<head>x</head>", "", "false", "x"),
        ("<html x=1>y</html>", "", "true", "y"),
        ("<frame>", "", "false", ""),
    ] {
        let mut p = Page::new(&format!(
            "<!doctype html><body><svg><foreignObject>{inner}</foreignObject><script><![CDATA[window.x=1]]></script></svg>"
        ));
        assert_eq!(
            p.eval(
                "const s=document.querySelector('script'); [s.namespaceURI,String(window.x),document.body.className,document.documentElement.hasAttribute('x'),document.querySelectorAll('td,tr,tbody,caption,frame').length,document.querySelector('foreignObject').textContent].join('|')"
            ),
            format!("http://www.w3.org/2000/svg|1|{body_class}|{html_x}|0|{text}"),
            "{inner}"
        );
    }
}

#[test]
fn malformed_foreign_end_tag_does_not_change_html_script_data() {
    for child in ["table", "div"] {
        let mut p = Page::new(&format!(
            "<!doctype html><body><svg><foreignObject><{child}></foreignObject><script><![CDATA[window.x=1]]></script>"
        ));
        assert_eq!(
            p.eval("const s=document.querySelector('script'); [s.namespaceURI,s.textContent,String(window.x)].join('|')"),
            "http://www.w3.org/1999/xhtml|<![CDATA[window.x=1]]>|undefined",
            "{child}"
        );
    }
}

#[test]
fn annotation_xml_svg_child_keeps_svg_script_semantics() {
    for (prefix, suffix, expected) in [
        ("", "", "1|http://www.w3.org/2000/svg"),
        ("<x>", "</x>", "undefined|http://www.w3.org/1998/Math/MathML"),
    ] {
        let mut p = Page::new(&format!(
            "<!doctype html><body><math><annotation-xml>{prefix}<svg><script>window.__ran=1</script></svg>{suffix}</annotation-xml></math>"
        ));
        assert_eq!(
            p.eval("String(window.__ran) + '|' + document.querySelector('script').namespaceURI"),
            expected,
            "{prefix}"
        );
    }
}

#[test]
fn foreign_fragment_context_is_not_just_a_namespace() {
    for tag in ["foreignObject", "title", "desc"] {
        let mut p = Page::new(&format!("<!doctype html><svg><{tag} id=a></{tag}></svg>"));
        assert_eq!(
            p.eval("const a=document.getElementById('a'); a.innerHTML='<textarea><b>x</b></textarea>'; a.textContent + '|' + a.firstChild.namespaceURI"),
            "<b>x</b>|http://www.w3.org/1999/xhtml",
            "{tag}"
        );
    }
}

#[test]
fn document_truncated_inside_a_tag_has_no_trace_of_it() {
    // Chrome 159 (truncated_probe.py): a document that ends inside a tag
    // keeps the markup before it and nothing of the cut tag.
    let mut p = Page::new("<!doctype html><body><a href=\"#f\">link</a><div class=\"x");
    assert_eq!(
        p.eval("document.body.innerHTML + '|' + document.getElementsByTagName('div').length"),
        "<a href=\"#f\">link</a>|0"
    );
    let mut p = Page::new("<!doctype html><body>a<![CDATA[x]]><p>1");
    assert_eq!(
        p.eval(
            "document.body.childNodes.length + '|' + document.body.firstChild.nodeValue + '|' + document.body.childNodes[1].nodeType"
        ),
        "3|a|8"
    );
}
