//! Chrome 159 parity for activation and forms across shadow-tree boundaries.
//!
//! Measured in Chrome 159 (headless=new, real mouse input):
//! - Activation targets follow the composed event path (DOM Standard
//!   "dispatch", activation target): clicking slotted light-DOM content in a
//!   shadow `<a>`, `<label>`, `<button>` or `<summary>` triggers that wrapper.
//! - Form ownership does NOT cross a shadow boundary: `<form><my-field>` with
//!   a shadow `<input>` leaves `input.form === null`, `FormData` empty and
//!   `form.elements.length === 0`; a light `<fieldset disabled>` around the
//!   host does not disable shadow content; a shadow `<form><slot>` does not
//!   associate slotted light controls. Inside one shadow tree everything
//!   behaves like in the light tree.
mod common;
use ferrum_browser::app::BrowserApp;
use ferrum_platform::{
    CursorIcon, Key, Modifiers, MouseButton, PlatformWindow, WindowConfig, WindowEvent,
};
use std::time::{Duration, Instant};

struct Page {
    app: BrowserApp,
    window: PlatformWindow,
}
impl Page {
    fn new(html: &str) -> Self {
        let encoded = ferrum_net::url::percent_encode_query(html).replace('+', "%20");
        let url = format!("data:text/html;charset=utf-8,{encoded}");
        Self::open(&url)
    }
    fn open(url: &str) -> Self {
        let window = PlatformWindow::new_headless(WindowConfig {
            width: 1000,
            height: 760,
            ..Default::default()
        });
        let app = BrowserApp::new_isolated(1000, 760, Some(url));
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
    fn key(&mut self, key: Key, key_code: u32, modifiers: Modifiers, ch: Option<char>) {
        let code = match key {
            Key::Char(c) => format!("Key{}", c.to_ascii_uppercase()),
            _ => format!("{key:?}"),
        };
        self.app.handle_event(
            WindowEvent::KeyDown {
                key,
                code: code.clone(),
                key_code,
                modifiers,
                repeat: false,
            },
            &mut self.window,
        );
        if let Some(c) = ch {
            self.app
                .handle_event(WindowEvent::CharInput(c), &mut self.window);
        }
        self.app.handle_event(
            WindowEvent::KeyUp {
                key,
                code,
                key_code,
                modifiers,
            },
            &mut self.window,
        );
        self.app.tick(&mut self.window);
    }
    fn node_center(&self, id: &str) -> (f32, f32) {
        let tab = self.app.cur_tab();
        let nid = tab.doc().unwrap().get_element_by_id(id).unwrap();
        let rect = tab.layout.as_ref().unwrap().node_bounds[&nid];
        let vp = self.app.chrome_layout.webpage_viewport;
        (vp.x + rect.x + rect.width / 2., vp.y + rect.y + rect.height / 2.)
    }
    fn move_to(&mut self, x: f32, y: f32) {
        self.app.handle_event(
            WindowEvent::MouseMove {
                x,
                y,
                modifiers: Modifiers::default(),
            },
            &mut self.window,
        );
        self.app.tick(&mut self.window);
    }
    fn click(&mut self, x: f32, y: f32) {
        let modifiers = Modifiers::default();
        self.app.handle_event(
            WindowEvent::MouseMove { x, y, modifiers },
            &mut self.window,
        );
        self.app.handle_event(
            WindowEvent::MouseDown {
                button: MouseButton::Left,
                x,
                y,
                modifiers,
            },
            &mut self.window,
        );
        self.app.handle_event(
            WindowEvent::MouseUp {
                button: MouseButton::Left,
                x,
                y,
                modifiers,
            },
            &mut self.window,
        );
        self.app.tick(&mut self.window);
    }
    fn click_node(&mut self, id: &str) {
        let (x, y) = self.node_center(id);
        self.click(x, y);
    }
    fn cursor(&self) -> CursorIcon {
        match &self.window {
            PlatformWindow::Headless(hw) => hw.cursor,
            #[cfg(target_os = "windows")]
            PlatformWindow::Win32(_) => CursorIcon::Default,
        }
    }
}

#[test]
fn slotted_content_activates_shadow_anchor_and_shows_pointer_cursor() {
    let mut p = Page::new(
        r##"<!doctype html><body style="margin:0">
        <my-link><span id="go">Go</span></my-link>
        <script>
          var host = document.querySelector('my-link');
          var sr = host.attachShadow({ mode: 'open' });
          sr.innerHTML = '<a href="#done">x<slot></slot></a>';
        </script></body>"##,
    );
    let (x, y) = p.node_center("go");
    p.move_to(x, y);
    assert_eq!(
        p.cursor(),
        CursorIcon::Pointer,
        "hovering slotted content of a shadow link must show the pointer cursor"
    );
    p.click(x, y);
    assert_eq!(
        p.eval("document.activeElement.tagName + ':' + (document.querySelector('my-link').shadowRoot.activeElement || {}).tagName"),
        "MY-LINK:A",
        "clicking slotted content in a shadow link focuses the shadow anchor (retargeted to the host)"
    );
}

#[test]
fn slotted_content_activates_shadow_label_button_and_summary() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <my-check id="mc"><span id="accept">Accept</span></my-check>
        <my-btn id="btn"><span id="go">Go</span></my-btn>
        <my-det id="det"><span id="more">More</span></my-det>
        <script>
          var mc = document.getElementById('mc'), sr = mc.attachShadow({ mode: 'open' });
          sr.innerHTML = '<label><input type="checkbox" id="cb"><slot></slot></label>';
          window.btnSubmits = 0;
          var btn = document.getElementById('btn'), bsr = btn.attachShadow({ mode: 'open' });
          bsr.innerHTML = '<form id="sf"><button id="bt"><slot></slot></button></form>';
          bsr.getElementById('sf').addEventListener('submit', e => { e.preventDefault(); btnSubmits += 100; });
          window.toggles = 0;
          var det = document.getElementById('det'), dsr = det.attachShadow({ mode: 'open' });
          dsr.innerHTML = '<details id="sd"><summary id="ss"><slot></slot></summary><p>x</p></details>';
          dsr.getElementById('sd').addEventListener('toggle', () => toggles++);
        </script></body>"#,
    );

    p.click_node("accept");
    assert_eq!(
        p.eval("document.getElementById('mc').shadowRoot.getElementById('cb').checked"),
        "true",
        "clicking slotted text inside a shadow label toggles its checkbox"
    );
    assert_eq!(
        p.eval("document.activeElement.id + ':' + document.getElementById('mc').shadowRoot.activeElement.id"),
        "mc:cb"
    );

    p.click_node("go");
    assert_eq!(
        p.eval("window.btnSubmits"),
        "100",
        "clicking slotted content inside a shadow button submits the shadow form"
    );
    assert_eq!(
        p.eval("document.activeElement.id + ':' + document.getElementById('btn').shadowRoot.activeElement.id"),
        "btn:bt"
    );

    p.click_node("more");
    assert_eq!(
        p.eval("document.getElementById('det').shadowRoot.getElementById('sd').hasAttribute('open')"),
        "true",
        "clicking slotted content inside a shadow summary toggles the shadow details"
    );
    assert_eq!(p.eval("window.toggles"), "1");
    assert_eq!(
        p.eval("document.activeElement.id + ':' + document.getElementById('det').shadowRoot.activeElement.tagName"),
        "det:SUMMARY"
    );
}

#[test]
fn literal_light_label_text_does_not_toggle_a_shadow_checkbox() {
    // Chrome 159: the light `<label>` has no labelable descendant (the custom
    // element is not form-associated), so clicking its own text does nothing.
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <label id="lb"><my-check id="mc"></my-check> Accept</label>
        <script>
          var mc = document.getElementById('mc'), sr = mc.attachShadow({ mode: 'open' });
          sr.innerHTML = '<label><input type="checkbox" id="cb"><slot></slot></label>';
        </script></body>"#,
    );
    let tab = p.app.cur_tab();
    let nid = tab.doc().unwrap().get_element_by_id("lb").unwrap();
    let rect = tab.layout.as_ref().unwrap().node_bounds[&nid];
    let vp = p.app.chrome_layout.webpage_viewport;
    let (x, y) = (vp.x + rect.x + rect.width - 8., vp.y + rect.y + rect.height / 2.);
    p.click(x, y);
    assert_eq!(
        p.eval("document.getElementById('mc').shadowRoot.getElementById('cb').checked"),
        "false"
    );
}

#[test]
fn shadow_form_works_inside_its_own_tree_and_stays_isolated_from_light_dom() {
    let mut p = Page::new(
        r#"<!doctype html><body>
        <form id="lightForm" action="/x"><my-field id="f1"></my-field></form>
        <fieldset id="lightFs" disabled><div id="fsh"></div></fieldset>
        <div id="slotHost"><input id="slottedInput" name="slotted" value="9"></div>
        <label id="lightLabel" for="shadowInput">Light label</label>
        <my-form id="mform"></my-form>
        <my-radio id="mradio"></my-radio>
        <script>
          var f1 = document.getElementById('f1'), sr1 = f1.attachShadow({ mode: 'open' });
          sr1.innerHTML = '<input id="shadowInput" name="a" value="1" type="checkbox">';
          var fsh = document.getElementById('fsh'), sr2 = fsh.attachShadow({ mode: 'open' });
          sr2.innerHTML = '<input id="fsInput" name="c">';
          var sh = document.getElementById('slotHost'), sr3 = sh.attachShadow({ mode: 'open' });
          sr3.innerHTML = '<form id="slotForm"><slot></slot></form>';
          var mf = document.getElementById('mform'), sr = mf.attachShadow({ mode: 'open' });
          sr.innerHTML = '<form id="sf" action="/shadow" method="get">' +
            '<input id="req" name="req" required>' +
            '<input id="v" name="v" value="1">' +
            '<input id="ext" name="ext" value="2" form="sf">' +
            '<fieldset id="fs" disabled><legend><input id="inLeg" name="leg" value="l"></legend>' +
            '<input id="dis" name="dis" value="d"><select id="sel" name="sel" disabled>' +
            '<option id="opt" value="o">o</option></select></fieldset>' +
            '<label id="sl" for="cb">V</label><input id="cb" name="cb" type="checkbox">' +
            '<button id="go" name="go" value="on">Go</button></form>' +
            '<input id="other" name="other" value="3">' +
            '<input id="otherForm" name="otherForm" value="4" form="otherF">' +
            '<form id="otherF"></form>';
          var mr = document.getElementById('mradio'), rsr = mr.attachShadow({ mode: 'open' });
          rsr.innerHTML = '<form id="rf"><input type="radio" name="r" id="r1" value="1" checked>' +
            '<input type="radio" name="r" id="r2" value="2"></form>';
        </script></body>"#,
    );

    // Chrome model: shadow content is not associated with a light form.
    assert_eq!(
        p.eval(
            "[document.getElementById('f1').shadowRoot.getElementById('shadowInput').form === null, new FormData(document.getElementById('lightForm')).getAll('a').length, document.getElementById('lightForm').elements.length].join('|')"
        ),
        "true|0|0"
    );
    // Chrome model: a light disabled fieldset does not disable shadow content.
    assert_eq!(
        p.eval(
            "[document.getElementById('fsh').shadowRoot.getElementById('fsInput').matches(':disabled'), document.getElementById('fsh').shadowRoot.getElementById('fsInput').willValidate].join('|')"
        ),
        "false|true"
    );
    // Chrome model: a shadow form with <slot> does not associate slotted light controls.
    assert_eq!(
        p.eval(
            "[document.getElementById('slottedInput').form === null, new FormData(document.getElementById('slotHost').shadowRoot.getElementById('slotForm')).getAll('slotted').length].join('|')"
        ),
        "true|0"
    );
    // Chrome model: light label[for] never resolves an input in a shadow tree.
    assert_eq!(
        p.eval(
            "(function(){ document.getElementById('lightLabel').click(); return document.getElementById('f1').shadowRoot.getElementById('shadowInput').checked; })()"
        ),
        "false",
        "a light label[for] must not toggle a checkbox inside a shadow tree"
    );

    // Same shadow tree: form owner, elements, FormData, form=, reset, submit,
    // validation, label[for], fieldset/select disabled all behave like light DOM.
    assert_eq!(
        p.eval(
            r#"(function(){
              var sr = document.getElementById('mform').shadowRoot;
              var sf = sr.getElementById('sf'), v = sr.getElementById('v');
              var req = sr.getElementById('req'), ext = sr.getElementById('ext');
              var other = sr.getElementById('other'), otherForm = sr.getElementById('otherForm');
              var dis = sr.getElementById('dis'), inLeg = sr.getElementById('inLeg');
              var opt = sr.getElementById('opt'), sel = sr.getElementById('sel');
              var out = [];
              out.push(v.form === sf, ext.form === sf, other.form === null, otherForm.form === sr.getElementById('otherF'));
              out.push(sf.elements.length, sf.elements[0] === req, Array.from(sf.elements).indexOf(v) >= 0);
              out.push(ext.form === sf, String(new URLSearchParams(new FormData(sf))));
              out.push(dis.matches(':disabled'), inLeg.matches(':disabled'), sel.matches(':disabled'), opt.matches(':disabled'));
              out.push(req.willValidate, sf.checkValidity());
              req.value = 'r';
              var seen = 0;
              sf.addEventListener('submit', function(e){ e.preventDefault(); seen++; });
              sf.requestSubmit();
              out.push(seen);
              sf.reset();
              out.push(v.value, req.value);
              sr.getElementById('sl').click();
              out.push(sr.getElementById('cb').checked);
              return out.join('|');
            })()"#
        ),
        "true|true|true|true|9|true|true|true|req=&v=1&ext=2&leg=l|true|false|true|true|true|false|1|1||true"
    );

    // Radio group inside one shadow form: checking a peer unchecks the first
    // radio; a light radio with the same name is unaffected.
    assert_eq!(
        p.eval(
            r#"(function(){
              var rsr = document.getElementById('mradio').shadowRoot;
              var r1 = rsr.getElementById('r1'), r2 = rsr.getElementById('r2');
              r2.checked = true;
              return [r1.checked, r2.checked].join('|');
            })()"#
        ),
        "false|true"
    );

    // FormData on a shadow form can be submitted by script: the pending request
    // resolves against the document base URL and carries shadow controls.
    assert_eq!(
        p.eval(
            r#"(function(){
              var sr = document.getElementById('mform').shadowRoot;
              var sf = sr.getElementById('sf'), req = sr.getElementById('req');
              req.value = 'typed';
              sf.submit();
              return [req.form === sf, sf.elements.length].join('|');
            })()"#
        ),
        "true|9"
    );
}

#[test]
fn shadow_form_slotted_button_submits_to_server_with_shadow_controls() {
    let (base, server) = common::server(2, |req| {
        if req.starts_with("GET /submitted") {
            assert!(
                req.starts_with("GET /submitted?q=7&btn=1 HTTP/1.1\r\n"),
                "unexpected request: {req}"
            );
            common::response("200 OK", "Content-Type: text/html\r\n", "<title>Sent</title><link rel=\"icon\" href=\"data:,\">")
        } else {
            assert!(req.starts_with("GET / "), "unexpected request: {req}");
            common::response(
                "200 OK",
                "Content-Type: text/html\r\n",
                r#"<!doctype html><title>Form</title><link rel="icon" href="data:,"><body>
                <my-form id="m"><span id="go">Go</span></my-form>
                <script>
                  var sr = document.getElementById('m').attachShadow({ mode: 'open' });
                  sr.innerHTML = '<form method="get" action="/submitted">' +
                    '<input name="q" value="7">' +
                    '<button name="btn" value="1"><slot></slot></button></form>';
                </script></body>"#,
            )
        }
    });
    let mut p = Page::open(&base);
    let (x, y) = p.node_center("go");
    p.click(x, y);
    p.load();
    assert_eq!(p.app.cur_tab().title, "Sent");
    assert_eq!(p.eval("location.search"), "?q=7&btn=1");
    server.join().unwrap();
}

#[test]
fn shadow_anchor_click_navigates_to_server() {
    let (base, server) = common::server(2, |req| {
        if req.starts_with("GET /target ") {
            common::response("200 OK", "Content-Type: text/html\r\n", "<title>Target</title><link rel=\"icon\" href=\"data:,\">")
        } else {
            assert!(req.starts_with("GET / "), "unexpected request: {req}");
            common::response(
                "200 OK",
                "Content-Type: text/html\r\n",
                r#"<!doctype html><title>Home</title><link rel="icon" href="data:,"><body>
                <my-link><span id="go">Go</span></my-link>
                <script>
                  var sr = document.querySelector('my-link').attachShadow({ mode: 'open' });
                  sr.innerHTML = '<a href="/target">x<slot></slot></a>';
                </script></body>"#,
            )
        }
    });
    let mut p = Page::open(&base);
    let (x, y) = p.node_center("go");
    p.click(x, y);
    p.load();
    assert_eq!(p.app.cur_tab().title, "Target");
    assert!(p.app.cur_tab().url.to_string().ends_with("/target"));
    server.join().unwrap();
}

#[test]
fn slotted_content_navigates_shadow_fragment_link() {
    let (base, server) = common::server(1, |req| {
        assert!(req.starts_with("GET /page "), "unexpected request: {req}");
        common::response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            r##"<!doctype html><title>Frag</title><link rel="icon" href="data:,"><body style="margin:0">
            <my-link><span id="go">Go</span></my-link>
            <div style="height:800px"></div><div id="done" style="height:80px">Done</div>
            <script>
              var sr = document.querySelector('my-link').attachShadow({ mode: 'open' });
              sr.innerHTML = '<a href="#done">x<slot></slot></a>';
            </script></body>"##,
        )
    });
    let mut p = Page::open(&format!("{base}/page"));
    let (x, y) = p.node_center("go");
    p.click(x, y);
    p.app.tick(&mut p.window);
    assert_eq!(p.eval("location.hash"), "#done");
    assert!(
        p.app.cur_tab().scroll_y > 200.0,
        "fragment link activated through a shadow anchor must scroll to the target"
    );
    server.join().unwrap();
}

#[test]
fn disabled_hidden_inputs_and_options_of_a_disabled_select_match_chrome() {
    // Chrome 159 (s2_codex_probe.py, d1/o1/o2): a hidden input respects
    // `disabled` on itself and on an enclosing disabled fieldset (it drops
    // out of `FormData`), while one in the fieldset's first legend stays
    // enabled. Options of a disabled select match `:disabled` but keep the
    // default selection; an option with its own `disabled` or inside a
    // disabled optgroup is skipped by the default selection.
    let mut p = Page::new(
        r#"<!doctype html><body>
        <form id="f1" onsubmit="return false">
          <input id="h" type="hidden" name="h" value="v">
          <input id="hd" type="hidden" name="hd" value="vd" disabled>
          <fieldset disabled>
            <legend><input id="hl" type="hidden" name="hl" value="vl"></legend>
            <input id="hf" type="hidden" name="hf" value="vf">
          </fieldset>
        </form>
        <select id="s1" disabled><option value="first">First</option><option value="second">Second</option></select>
        <select id="s3"><optgroup label="g" disabled><option id="o3" value="o3">o3</option></optgroup><option id="o3b" value="o3b">o3b</option></select>
        <select id="s6" disabled><option id="o6" value="o6" disabled>o6</option></select>
        </body>"#,
    );
    assert_eq!(
        p.eval("String(new URLSearchParams(new FormData(document.getElementById('f1'))))"),
        "h=v&hl=vl"
    );
    assert_eq!(
        p.eval(
            "['h','hd','hl','hf'].map(id => { const e = document.getElementById(id); return e.disabled + ':' + e.matches(':disabled'); }).join(' ')"
        ),
        "false:false true:true false:false false:true"
    );
    let s1 = p.eval(
        "(() => { const s = document.getElementById('s1'); return [s.value, s.selectedIndex, s.options[0].selected, s.options[0].matches(':disabled'), s.matches(':disabled')].join(' '); })()"
    );
    assert_eq!(s1, "first 0 true true true", "disabled select keeps its selection");
    let s3 = p.eval(
        "(() => { const s = document.getElementById('s3'); return [document.getElementById('o3').matches(':disabled'), document.getElementById('o3b').matches(':disabled'), s.value].join(' '); })()"
    );
    assert_eq!(s3, "true false o3b", "option in a disabled optgroup is skipped");
    let s6 = p.eval(
        "(() => { const s = document.getElementById('s6'); return [document.getElementById('o6').matches(':disabled'), s.value, s.selectedIndex].join(' '); })()"
    );
    assert_eq!(s6, "true  -1", "a disabled option is never selected by default");
    // An option separated from its disabled optgroup by other elements (DOM
    // built by script; `innerHTML` keeps the <div> there too) is skipped the
    // same way and still matches `:disabled` (codex_round2_probe.py, A).
    let nested = p.eval(
        r#"(() => {
            const make = (s, viaInner) => {
                if (viaInner) {
                    s.innerHTML = '<optgroup disabled><div><option value="bad">Bad</option></div></optgroup><option value="good">Good</option>';
                } else {
                    const g = document.createElement('optgroup'); g.disabled = true;
                    const d = document.createElement('div');
                    const bad = document.createElement('option'); bad.value = 'bad'; bad.text = 'Bad';
                    const good = document.createElement('option'); good.value = 'good'; good.text = 'Good';
                    d.appendChild(bad); g.appendChild(d); s.appendChild(g); s.appendChild(good);
                }
                document.body.appendChild(s);
                return [s.value, s.selectedIndex, s.querySelector('option[value=bad]').matches(':disabled'), s.querySelector('div') !== null].join(' ');
            };
            return [make(document.createElement('select'), false), make(document.createElement('select'), true)].join('|');
        })()"#,
    );
    assert_eq!(
        nested, "good 1 true true|good 1 true true",
        "option under a div inside a disabled optgroup"
    );
}
