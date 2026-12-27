//! Sequential focus navigation (flat tree order) and `delegatesFocus`.
use ferrum_browser::app::BrowserApp;
use ferrum_platform::{Key, Modifiers, PlatformWindow, WindowConfig, WindowEvent};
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
    fn key(&mut self, key: Key, key_code: u32, modifiers: Modifiers) {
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
    fn tab(&mut self, shift: bool) {
        self.key(
            Key::Tab,
            9,
            Modifiers {
                shift,
                ..Default::default()
            },
        );
    }
    fn click_at(&mut self, x: f32, y: f32) {
        use ferrum_platform::MouseButton;
        let modifiers = Modifiers::default();
        for event in [
            WindowEvent::MouseDown {
                button: MouseButton::Left,
                x,
                y,
                modifiers,
            },
            WindowEvent::MouseUp {
                button: MouseButton::Left,
                x,
                y,
                modifiers,
            },
        ] {
            self.app.handle_event(event, &mut self.window);
            self.app.tick(&mut self.window);
        }
    }
    /// Clicks a point inside the border box of `id` (`fx`/`fy` in 0..1).
    fn click_node(&mut self, id: &str, fx: f32, fy: f32) {
        let tab = self.app.cur_tab();
        let node = tab.doc().unwrap().get_element_by_id(id).unwrap();
        let rect = tab.layout.as_ref().unwrap().node_bounds[&node];
        let vp = self.app.chrome_layout.webpage_viewport;
        let x = vp.x + rect.x + rect.width * fx;
        let y = vp.y + rect.y + rect.height * fy;
        self.click_at(x, y);
    }
}

/// Reports `document.activeElement` and, when it is a shadow host, the id of
/// its `shadowRoot.activeElement`.
fn active_info(p: &mut Page) -> String {
    p.eval(
        r#"(() => {
            const a = document.activeElement;
            const s = a && a.shadowRoot && a.shadowRoot.activeElement;
            return (a.id || a.tagName) + '/' + (s ? (s.id || s.tagName) : '-');
        })()"#,
    )
}

#[test]
fn slotted_light_content_follows_flat_tree_order() {
    // <my-card><button id=ok>OK</button></my-card> with shadow
    // <slot></slot><button id=close>x</button>:
    // flat tree order is host -> slot -> ok -> close.
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <my-card id="card" style="display:block;width:220px"><button id="ok" style="display:block;width:120px;height:24px">OK</button></my-card>
        <button id="after" style="display:block;width:120px;height:24px">after</button>
        <script>
            const card = document.getElementById('card');
            const root = card.attachShadow({mode: 'open'});
            root.innerHTML = '<slot></slot><button id="close" style="display:block;width:120px;height:24px">x</button>';
        </script></body>"#,
    );
    p.tab(false);
    assert_eq!(active_info(&mut p), "ok/-", "slotted content comes first");
    p.tab(false);
    assert_eq!(
        active_info(&mut p),
        "card/close",
        "shadow content after the slot follows its slotted content"
    );
    p.tab(false);
    assert_eq!(active_info(&mut p), "after/-");
}

#[test]
fn delegates_focus_host_focuses_delegate_and_is_not_a_tab_stop() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <button id="before" style="display:block;width:120px;height:24px">before</button>
        <div id="h" tabindex="0" style="display:block;width:220px;height:70px;padding:10px;background:#eee"></div>
        <button id="after" style="display:block;width:120px;height:24px">after</button>
        <script>
            const h = document.getElementById('h');
            const root = h.attachShadow({mode: 'open', delegatesFocus: true});
            root.innerHTML = '<span id="sp">empty shadow text</span><input id="i" style="display:block;width:120px;height:24px">';
        </script></body>"#,
    );
    p.tab(false);
    assert_eq!(active_info(&mut p), "before/-");
    // One Tab from the previous control lands on the delegate, not on the
    // host as a separate stop.
    p.tab(false);
    assert_eq!(active_info(&mut p), "h/i");
    // The next Tab leaves the host entirely; the host is not a second stop.
    p.tab(false);
    assert_eq!(active_info(&mut p), "after/-");

    // h.focus() focuses the focus delegate.
    p.eval("document.getElementById('after').focus()");
    p.eval("document.getElementById('h').focus()");
    assert_eq!(active_info(&mut p), "h/i");

    // Clicking a non-focusable shadow area focuses the focus delegate.
    p.eval("document.activeElement.blur()");
    assert_eq!(p.eval("document.activeElement.tagName"), "BODY");
    p.click_node("h", 0.5, 0.08);
    assert_eq!(active_info(&mut p), "h/i");
}

#[test]
fn delegates_focus_without_focusable_descendant_does_not_focus_the_host() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <button id="before" style="display:block;width:120px;height:24px">before</button>
        <div id="h" tabindex="0" style="display:block;width:220px;height:60px;padding:10px;background:#eee"></div>
        <button id="after" style="display:block;width:120px;height:24px">after</button>
        <script>
            const h = document.getElementById('h');
            const root = h.attachShadow({mode: 'open', delegatesFocus: true});
            root.innerHTML = '<span id="sp">only text</span>';
        </script></body>"#,
    );
    // Tab: the host is not a stop and has no focus delegate.
    p.tab(false);
    assert_eq!(active_info(&mut p), "before/-");
    p.tab(false);
    assert_eq!(active_info(&mut p), "after/-");

    // h.focus() does nothing, even with tabindex="0".
    p.eval("document.getElementById('before').focus()");
    assert_eq!(active_info(&mut p), "before/-");
    p.eval("document.getElementById('h').focus()");
    assert_eq!(active_info(&mut p), "before/-");

    // Clicking the host does nothing either.
    p.eval("document.activeElement.blur()");
    assert_eq!(p.eval("document.activeElement.tagName"), "BODY");
    p.click_node("h", 0.5, 0.5);
    assert_eq!(active_info(&mut p), "BODY/-");
}

#[test]
fn delegates_focus_without_shadow_focusable_keeps_slotted_stop() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="h" tabindex="0" style="display:block;width:220px;height:60px;padding:10px;background:#eee">
            <button id="slotted" style="display:block;width:120px;height:24px">slotted</button>
        </div>
        <button id="after" style="display:block;width:120px;height:24px">after</button>
        <script>
            const h = document.getElementById('h');
            const root = h.attachShadow({mode: 'open', delegatesFocus: true});
            // Shadow tree has no focusable area; only a slot.
            root.innerHTML = '<slot></slot>';
        </script></body>"#,
    );
    // The slotted button is not a focus delegate (focus delegate only looks
    // at the shadow tree), but it remains a sequential stop.
    p.tab(false);
    assert_eq!(active_info(&mut p), "slotted/-");
    p.tab(false);
    assert_eq!(active_info(&mut p), "after/-");

    // h.focus() has no delegate: nothing changes.
    p.eval("document.getElementById('h').focus()");
    assert_eq!(active_info(&mut p), "after/-");

    // Clicking the slotted button focuses it directly (not via the host).
    p.eval("document.activeElement.blur()");
    p.click_node("slotted", 0.5, 0.5);
    assert_eq!(active_info(&mut p), "slotted/-");
}

#[test]
fn contenteditable_delegating_host_focuses_delegate_and_tabs_shadow_tree() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <button id="before" style="display:block;width:120px;height:24px">before</button>
        <div id="h" tabindex="0" contenteditable="true" style="display:block;width:220px;height:60px;padding:10px;background:#eee">ce</div>
        <button id="after" style="display:block;width:120px;height:24px">after</button>
        <script>
            const h = document.getElementById('h');
            h.attachShadow({mode: 'open', delegatesFocus: true}).innerHTML =
                '<button id="d" style="display:block;width:120px;height:24px">d</button>';
        </script></body>"#,
    );
    // Tab order: host is not a separate stop; the shadow button is a stop
    // and retargets activeElement to the host (Chrome: host > d).
    p.tab(false);
    assert_eq!(active_info(&mut p), "before/-");
    p.tab(false);
    assert_eq!(active_info(&mut p), "h/d");
    p.tab(false);
    assert_eq!(active_info(&mut p), "after/-");

    // .focus() on the editing host delegates to the shadow button.
    p.eval("document.getElementById('h').focus()");
    assert_eq!(active_info(&mut p), "h/d");

    // Clicking the editable host text delegates to the shadow button.
    p.eval("document.activeElement.blur()");
    p.click_node("h", 0.05, 0.5);
    assert_eq!(active_info(&mut p), "h/d");
}

#[test]
fn tag_focusable_host_rejects_attach_shadow_like_chrome() {
    // Chrome rejects attachShadow on button/input/a/textarea/select/summary;
    // such a control stays a normal focusable element and has no shadow tree.
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <button id="before" style="display:block;width:120px;height:24px">before</button>
        <button id="h" style="display:block;width:160px;height:32px">host button</button>
        <button id="after" style="display:block;width:120px;height:24px">after</button>
        <script>
            window.attachError = 'none';
            try {
                document.getElementById('h').attachShadow({mode: 'open', delegatesFocus: true});
            } catch (e) {
                window.attachError = e.name;
            }
        </script></body>"#,
    );
    assert_eq!(p.eval("attachError"), "NotSupportedError");
    assert_eq!(p.eval("String(document.getElementById('h').shadowRoot === null)"), "true");
    p.tab(false);
    assert_eq!(active_info(&mut p), "before/-");
    p.tab(false);
    assert_eq!(active_info(&mut p), "h/-");
    p.tab(false);
    assert_eq!(active_info(&mut p), "after/-");
    p.eval("document.getElementById('h').focus()");
    assert_eq!(active_info(&mut p), "h/-");
}

#[test]
fn nested_delegates_focus_resolves_focus_delegate_recursively() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="outer" style="display:block;width:260px;height:80px;padding:10px"></div>
        <script>
            const outer = document.getElementById('outer');
            const outerShadow = outer.attachShadow({mode: 'open', delegatesFocus: true});
            const inner = document.createElement('div');
            inner.id = 'inner';
            outerShadow.appendChild(inner);
            const innerShadow = inner.attachShadow({mode: 'open', delegatesFocus: true});
            innerShadow.innerHTML = '<span id="text">inner text</span><input id="innerChild">';
            const outerChild = document.createElement('input');
            outerChild.id = 'outerChild';
            outerShadow.appendChild(outerChild);
            window.dom = { outer, inner, outerShadow, innerShadow, innerChild: innerShadow.getElementById('innerChild') };
        </script></body>"#,
    );
    p.eval("dom.outer.focus()");
    assert_eq!(p.eval("document.activeElement === dom.outer"), "true");
    assert_eq!(
        p.eval("dom.outerShadow.activeElement === dom.inner"),
        "true",
        "outer shadow's active element is the nested host"
    );
    assert_eq!(
        p.eval("dom.innerShadow.activeElement === dom.innerChild"),
        "true",
        "nested delegating host resolves recursively to its focus delegate"
    );

    // With inner delegatesFocus=false, the inner shadow's focusable input is
    // not reachable through delegation; the next focusable in the outer
    // shadow tree wins.
    let mut q = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="outer" style="display:block;width:260px;height:80px"></div>
        <script>
            const outer = document.getElementById('outer');
            const outerShadow = outer.attachShadow({mode: 'open', delegatesFocus: true});
            const inner = document.createElement('div');
            outerShadow.appendChild(inner);
            inner.attachShadow({mode: 'open', delegatesFocus: false}).innerHTML = '<input id="innerChild">';
            const outerChild = document.createElement('input');
            outerChild.id = 'outerChild';
            outerShadow.appendChild(outerChild);
            window.dom = { outer, outerShadow, outerChild };
        </script></body>"#,
    );
    q.eval("dom.outer.focus()");
    assert_eq!(q.eval("document.activeElement === dom.outer"), "true");
    assert_eq!(
        q.eval("dom.outerShadow.activeElement === dom.outerChild"),
        "true"
    );
}

#[test]
fn positive_tabindex_inside_shadow_comes_first() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="h" style="display:block;width:220px;height:70px"></div>
        <script>
            const h = document.getElementById('h');
            const root = h.attachShadow({mode: 'open', delegatesFocus: true});
            root.innerHTML = '<input id="normal" style="display:block;height:20px"><input id="priority" tabindex="2" style="display:block;height:20px">';
        </script></body>"#,
    );
    p.tab(false);
    assert_eq!(
        active_info(&mut p),
        "h/priority",
        "tabindex > 0 is ordered before default stops"
    );
    p.tab(false);
    assert_eq!(active_info(&mut p), "h/normal");
}

#[test]
fn hidden_or_inert_slot_wrapper_hides_slotted_light_content() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="h"><button id="slotted" style="display:block;width:120px;height:24px">slotted</button></div>
        <button id="after" style="display:block;width:120px;height:24px">after</button>
        <script>
            const h = document.getElementById('h');
            const root = h.attachShadow({mode: 'open'});
            root.innerHTML = '<div id="wrap" hidden><slot></slot></div><button id="inside" style="display:block;width:120px;height:24px">inside</button>';
        </script></body>"#,
    );
    p.tab(false);
    assert_eq!(
        active_info(&mut p),
        "inside/-",
        "slotted content under a hidden shadow wrapper is skipped"
    );
    p.tab(false);
    assert_eq!(active_info(&mut p), "after/-");
}
