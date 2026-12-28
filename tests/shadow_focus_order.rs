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
        if let Key::Char(c) = key {
            self.app.handle_event(WindowEvent::CharInput(c), &mut self.window);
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
        "h/inside",
        "slotted content under a hidden shadow wrapper is skipped"
    );
    p.tab(false);
    assert_eq!(active_info(&mut p), "after/-");
}

#[test]
fn tab_order_orders_by_scopes_like_chrome_s1() {
    // s1: a0, h{s0, s2(2), s1(1)}, b0, c3(3) -> c3, a0, s1, s2, s0, b0.
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <button id="a0" style="display:block">a</button>
        <div id="h" style="display:block"></div>
        <button id="b0" style="display:block">b</button>
        <button id="c3" tabindex="3" style="display:block">c</button>
        <script>
            h.attachShadow({mode: 'open'}).innerHTML =
                '<button id="s0" style="display:block">s0</button>' +
                '<button id="s2" tabindex="2" style="display:block">s2</button>' +
                '<button id="s1" tabindex="1" style="display:block">s1</button>';
        </script></body>"#,
    );
    p.tab(false);
    assert_eq!(active_info(&mut p), "c3/-");
    p.tab(false);
    assert_eq!(active_info(&mut p), "a0/-");
    p.tab(false);
    assert_eq!(active_info(&mut p), "h/s1");
    p.tab(false);
    assert_eq!(active_info(&mut p), "h/s2");
    p.tab(false);
    assert_eq!(active_info(&mut p), "h/s0");
    p.tab(false);
    assert_eq!(active_info(&mut p), "b0/-");
    // Shift+Tab reverses the same list from the first stop.
    p.eval("document.activeElement.blur()");
    p.tab(true);
    assert_eq!(active_info(&mut p), "b0/-");
    p.tab(true);
    assert_eq!(active_info(&mut p), "h/s0");
    p.tab(true);
    assert_eq!(active_info(&mut p), "h/s2");
    p.tab(true);
    assert_eq!(active_info(&mut p), "h/s1");
}

#[test]
fn tab_order_slot_scope_and_host_tabindex_like_chrome() {
    // s2: h{sh0, slot <- l5(5), sh9(9)}, b0 -> sh9, sh0, l5, b0.
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="h" style="display:block"><button id="l5" tabindex="5" style="display:block">l5</button></div>
        <button id="b0" style="display:block">b</button>
        <script>
            const r = h.attachShadow({mode: 'open'});
            r.innerHTML = '<button id="sh0" style="display:block">sh0</button><slot></slot><button id="sh9" tabindex="9" style="display:block">sh9</button>';
        </script></body>"#,
    );
    p.tab(false);
    assert_eq!(active_info(&mut p), "h/sh9");
    p.tab(false);
    assert_eq!(active_info(&mut p), "h/sh0");
    p.tab(false);
    assert_eq!(active_info(&mut p), "l5/-");
    p.tab(false);
    assert_eq!(active_info(&mut p), "b0/-");

    // s13: b0, h{s0, s7(7)} -> b0, s7, s0 (host tree sits where host is among zeros).
    let mut q = Page::new(
        r#"<!doctype html><body style="margin:0">
        <button id="b0" style="display:block">b</button>
        <div id="h" style="display:block"></div>
        <script>
            h.attachShadow({mode: 'open'}).innerHTML =
                '<button id="s0" style="display:block">s0</button><button id="s7" tabindex="7" style="display:block">s7</button>';
        </script></body>"#,
    );
    q.tab(false);
    assert_eq!(active_info(&mut q), "b0/-");
    q.tab(false);
    assert_eq!(active_info(&mut q), "h/s7");
    q.tab(false);
    assert_eq!(active_info(&mut q), "h/s0");

    // s10: a0, h(tabindex=3, delegatesFocus){s1(1), s0}, b0, c3(3)
    // -> s1, s0, c3, a0, b0.
    let mut w = Page::new(
        r#"<!doctype html><body style="margin:0">
        <button id="a0" style="display:block">a</button>
        <div id="h" tabindex="3" style="display:block"></div>
        <button id="b0" style="display:block">b</button>
        <button id="c3" tabindex="3" style="display:block">c</button>
        <script>
            h.attachShadow({mode: 'open', delegatesFocus: true}).innerHTML =
                '<button id="s1" tabindex="1" style="display:block">s1</button><button id="s0" style="display:block">s0</button>';
        </script></body>"#,
    );
    w.tab(false);
    assert_eq!(active_info(&mut w), "h/s1");
    w.tab(false);
    assert_eq!(active_info(&mut w), "h/s0");
    w.tab(false);
    assert_eq!(active_info(&mut w), "c3/-");
    w.tab(false);
    assert_eq!(active_info(&mut w), "a0/-");
    w.tab(false);
    assert_eq!(active_info(&mut w), "b0/-");
}

#[test]
fn negative_tabindex_host_or_slot_excludes_scope_from_outside() {
    // s16: h(tabindex=-1){s0, s1(1)} -> c3, a0, b0 (host scope skipped).
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <button id="a0" style="display:block">a</button>
        <div id="h" tabindex="-1" style="display:block"></div>
        <button id="b0" style="display:block">b</button>
        <button id="c3" tabindex="3" style="display:block">c</button>
        <script>
            h.attachShadow({mode: 'open'}).innerHTML =
                '<button id="s0" style="display:block">s0</button><button id="s1" tabindex="1" style="display:block">s1</button>';
        </script></body>"#,
    );
    p.tab(false);
    assert_eq!(active_info(&mut p), "c3/-");
    p.tab(false);
    assert_eq!(active_info(&mut p), "a0/-");
    p.tab(false);
    assert_eq!(active_info(&mut p), "b0/-");

    // q6: starting inside an excluded host still navigates within it and
    // exits after the last element.
    let mut q = Page::new(
        r#"<!doctype html><body style="margin:0">
        <button id="a0" style="display:block">a</button>
        <div id="h" tabindex="-1" style="display:block"></div>
        <button id="b0" style="display:block">b</button>
        <script>
            h.attachShadow({mode: 'open'}).innerHTML =
                '<button id="x" style="display:block">x</button><button id="y" style="display:block">y</button>';
        </script></body>"#,
    );
    q.eval("h.shadowRoot.getElementById('x').focus()");
    assert_eq!(active_info(&mut q), "h/x");
    q.tab(false);
    assert_eq!(active_info(&mut q), "h/y");
    q.tab(false);
    assert_eq!(active_info(&mut q), "b0/-");
    // From outside the excluded host its scope is skipped in both
    // directions: Shift+Tab from b0 goes to a0, not back into h.
    q.tab(true);
    assert_eq!(active_info(&mut q), "a0/-");
    q.eval("document.getElementById('b0').focus()");
    q.tab(true);
    assert_eq!(active_info(&mut q), "a0/-");

    // q8: slot with tabindex=-1 excludes its assigned content.
    let mut w = Page::new(
        r#"<!doctype html><body style="margin:0">
        <button id="a0" style="display:block">a</button>
        <div id="h" style="display:block"><button id="lb" style="display:block">lb</button></div>
        <button id="b0" style="display:block">b</button>
        <script>
            h.attachShadow({mode: 'open'}).innerHTML = '<slot tabindex="-1"></slot>';
        </script></body>"#,
    );
    w.tab(false);
    assert_eq!(active_info(&mut w), "a0/-");
    w.tab(false);
    assert_eq!(active_info(&mut w), "b0/-");
}

#[test]
fn host_without_tabindex_places_shadow_tree_at_host_position() {
    // s4: outer{o3(3), in{i9(9), i0}, o0}, a0, d1(1)
    // -> d1, o3, i9, i0, o0, a0.
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="outer" style="display:block"></div>
        <button id="a0" style="display:block">a</button>
        <button id="d1" tabindex="1" style="display:block">d1</button>
        <script>
            const o = outer.attachShadow({mode: 'open'});
            o.innerHTML = '<button id="o3" tabindex="3" style="display:block">o3</button><x-in id="in"></x-in><button id="o0" style="display:block">o0</button>';
            o.querySelector('#in').attachShadow({mode: 'open'}).innerHTML =
                '<button id="i9" tabindex="9" style="display:block">i9</button><button id="i0" style="display:block">i0</button>';
        </script></body>"#,
    );
    for expected in ["d1/-", "outer/o3", "outer/in", "outer/in", "outer/o0", "a0/-"] {
        p.tab(false);
        assert_eq!(active_info(&mut p), expected);
    }
}

#[test]
fn tabindex_parsing_and_idl_getter_follow_html_integer_rules() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="p1" tabindex="abc">x</div>
        <div id="p2" tabindex="">x</div>
        <div id="p3" tabindex=" 2 ">x</div>
        <div id="p4" tabindex="+2">x</div>
        <div id="p5" tabindex="-0">x</div>
        <div id="p6" tabindex="2.5">x</div>
        <div id="p7" tabindex="1e3">x</div>
        <div id="p8" tabindex="2147483648">x</div>
        <div id="p9" tabindex="2147483647">x</div>
        <div id="p10" tabindex="-2147483648">x</div>
        <div id="p11" tabindex="0b11">x</div>
        <div id="p12" tabindex="+-1">x</div>
        <div id="p13">x</div>
        <div id="p14" tabindex="3.9">x</div>
        <script>
            document.getElementById('p13').setAttribute('tabindex', '\t\n 5 ');
        </script></body>"#,
    );
    assert_eq!(
        p.eval(
            "['p1','p2','p3','p4','p5','p6','p7','p8','p9','p10','p11','p12','p13','p14'].map(i => document.getElementById(i).tabIndex).join(',')"
        ),
        "-1,-1,2,2,0,2,1,-1,2147483647,-2147483648,0,-1,5,3"
    );
    // Setting tabIndex reflects the stringified value into the attribute.
    assert_eq!(
        p.eval(
            "var e=document.getElementById('p1'); e.tabIndex=7; e.getAttribute('tabindex') + ':' + e.tabIndex"
        ),
        "7:7"
    );
    // Invalid tabindex suppresses focusability on a non-native element.
    assert_eq!(
        p.eval("document.getElementById('p2').focus(); document.activeElement.tagName"),
        "BODY"
    );
    // Native controls stay focusable with invalid tabindex (default 0).
    let mut q = Page::new(
        r#"<!doctype html><body style="margin:0">
        <button id="b" tabindex="abc" style="display:block">b</button>
        <button id="c" style="display:block">c</button>
        </body>"#,
    );
    assert_eq!(
        q.eval("document.getElementById('b').tabIndex"),
        "0",
        "invalid tabindex on a button falls back to the native default"
    );
    q.tab(false);
    assert_eq!(active_info(&mut q), "b/-");
    q.tab(false);
    assert_eq!(active_info(&mut q), "c/-");
}

#[test]
fn non_sequential_target_keeps_navigation_wrapping() {
    // w1/w2 (Chrome 159): Tab from `tabindex="-1"` placed after the last stop
    // first leaves the document for the browser UI and then reaches the first
    // stop; Shift+Tab from such an element before the first stop behaves the
    // same towards the last stop. Ferrum keeps focus inside the page (a
    // regular stop at the edge wraps straight away), so the step goes to the
    // first or last stop directly instead of stranding focus.
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <button id="a0" style="display:block">a</button><button id="b0" style="display:block">b</button>
        <div id="neg" tabindex="-1" style="display:block">n</div>
        </body>"#,
    );
    p.eval("document.getElementById('neg').focus()");
    assert_eq!(active_info(&mut p), "neg/-");
    p.tab(false);
    assert_eq!(active_info(&mut p), "a0/-", "Tab after the last stop wraps");
    p.tab(false);
    assert_eq!(active_info(&mut p), "b0/-");
    let mut q = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="neg" tabindex="-1" style="display:block">n</div>
        <button id="a0" style="display:block">a</button><button id="b0" style="display:block">b</button>
        </body>"#,
    );
    q.eval("document.getElementById('neg').focus()");
    q.tab(true);
    assert_eq!(
        active_info(&mut q),
        "b0/-",
        "Shift+Tab before the first stop wraps"
    );
    q.tab(true);
    assert_eq!(active_info(&mut q), "a0/-");
}

#[test]
fn visibility_visible_child_of_hidden_ancestor_is_focusable() {
    // v1 (Chrome 159): `visibility` is inherited, so the input restores it,
    // takes focus and joins Tab order; the hidden button next to it and the
    // input under `display: none` stay unfocusable.
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="hid" style="visibility:hidden">h<button id="vb" style="display:block">vb</button><input id="vi" style="visibility:visible;display:block"></div>
        <div id="dn" style="display:none"><input id="di" style="visibility:visible"></div>
        <button id="a0" style="display:block">a</button>
        </body>"#,
    );
    for (id, expected) in [("vi", "vi"), ("vb", "BODY"), ("di", "BODY")] {
        p.eval("document.activeElement.blur()");
        p.eval(&format!("document.getElementById('{id}').focus()"));
        assert_eq!(
            p.eval("(document.activeElement.id || document.activeElement.tagName)"),
            expected,
            "focus() on #{id}"
        );
    }
    p.eval("document.activeElement.blur()");
    p.tab(false);
    assert_eq!(active_info(&mut p), "vi/-");
    p.tab(false);
    assert_eq!(active_info(&mut p), "a0/-");
}

#[test]
fn tabindex_idl_setter_converts_like_webidl_long() {
    // t1 (Chrome 159): the setter converts the value through Web IDL `long`
    // (ToNumber, then the ECMAScript modulo-2^32 conversion) and reflects the
    // result into the attribute as a decimal string; a throwing `valueOf`
    // propagates its exception.
    let mut p = Page::new("<!doctype html><body></body>");
    assert_eq!(
        p.eval(
            r#"(() => {
                const vals = [4294967295, 2147483648, -2147483649, 2147483647, -2147483648, 4294967296, 2.7, -2.7, "3", "abc", NaN, Infinity, undefined, null, true, [5], 1e21];
                const out = vals.map(v => {
                    const e = document.createElement('div');
                    document.body.appendChild(e);
                    e.tabIndex = v;
                    return e.getAttribute('tabindex') + ':' + e.tabIndex;
                });
                const e = document.createElement('div');
                let thrown = 'no-throw';
                try { e.tabIndex = {valueOf(){ throw new RangeError('boom'); }}; } catch (err) { thrown = err.name; }
                return out.join(' ') + '|' + thrown;
            })()"#
        ),
        concat!(
            "-1:-1 -2147483648:-2147483648 2147483647:2147483647 2147483647:2147483647 ",
            "-2147483648:-2147483648 0:0 2:2 -2:-2 3:3 0:0 0:0 0:0 0:0 0:0 1:1 5:5 ",
            "-559939584:-559939584|RangeError"
        )
    );
}

#[test]
fn focus_right_after_revealing_a_hidden_panel_matches_chrome() {
    // f1 (Chrome 159): focusability follows a style change made in the same
    // task — an input inside a panel revealed by an inline style takes focus
    // immediately, and hiding the panel blocks focus again.
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="panel" style="display:none"><input id="i" value="v"></div>
        <div id="panel2" style="visibility:hidden"><input id="i2" value="v"></div>
        <input id="other" value="o">
        </body>"#,
    );
    // A style snapshot is taken while both panels are still hidden.
    p.eval(
        "getComputedStyle(document.getElementById('panel')).display + getComputedStyle(document.getElementById('panel2')).visibility"
    );
    assert_eq!(
        p.eval(
            r#"(() => {
                document.getElementById('i').focus();
                const before = document.activeElement.id;
                document.getElementById('panel').style.display = 'block';
                document.getElementById('i').focus();
                return before + '|' + document.activeElement.id;
            })()"#
        ),
        "|i"
    );
    assert_eq!(
        p.eval(
            r#"(() => {
                document.getElementById('panel2').style.visibility = 'visible';
                document.getElementById('i2').focus();
                return document.activeElement.id;
            })()"#
        ),
        "i2"
    );
    assert_eq!(
        p.eval(
            r#"(() => {
                document.getElementById('panel').style.display = 'none';
                document.getElementById('other').focus();
                document.getElementById('i').focus();
                return document.activeElement.id;
            })()"#
        ),
        "other"
    );
}

#[test]
fn non_sequential_shadow_child_steps_back_to_its_focusable_host() {
    // f2 (Chrome 159): a host with `tabindex="0"` and no delegatesFocus is a
    // stop placed before its shadow tree; from a `tabindex="-1"` shadow child
    // Tab goes on to the next shadow stop and Shift+Tab lands on the host.
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <button id="a0" style="display:block">a</button>
        <div id="h" tabindex="0" style="display:block;border:2px solid red">host</div>
        <button id="z0" style="display:block">z</button>
        <script>
            const root = document.getElementById('h').attachShadow({mode: 'open'});
            root.innerHTML = '<input id="c" tabindex="-1" value="c"><button id="b" style="display:block">b</button>';
        </script></body>"#,
    );
    for expected in ["a0/-", "h/-", "h/b", "z0/-"] {
        p.tab(false);
        assert_eq!(active_info(&mut p), expected);
    }
    p.eval("document.getElementById('h').shadowRoot.getElementById('c').focus()");
    assert_eq!(active_info(&mut p), "h/c");
    p.tab(true);
    assert_eq!(
        active_info(&mut p),
        "h/-",
        "Shift+Tab from the -1 child lands on the host"
    );
    p.eval("document.getElementById('h').shadowRoot.getElementById('c').focus()");
    p.tab(false);
    assert_eq!(active_info(&mut p), "h/b");
    p.tab(false);
    assert_eq!(active_info(&mut p), "z0/-");
}

#[test]
fn display_contents_host_is_neither_a_tab_stop_nor_focusable() {
    // f3 (Chrome 159): a `tabindex="0"` host with `display: contents` has no
    // box — Tab skips it and goes straight to its shadow controls, Shift+Tab
    // from the first shadow stop leaves for the previous outer stop, and
    // `.focus()` does nothing.
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <button id="a0" style="display:block">a</button>
        <div id="h" tabindex="0" style="display:contents">host</div>
        <button id="z0" style="display:block">z</button>
        <script>
            const root = document.getElementById('h').attachShadow({mode: 'open'});
            root.innerHTML = '<button id="sb" style="display:block">sb</button>';
        </script></body>"#,
    );
    for expected in ["a0/-", "h/sb", "z0/-"] {
        p.tab(false);
        assert_eq!(active_info(&mut p), expected);
    }
    p.eval("document.getElementById('h').focus()");
    assert_eq!(
        active_info(&mut p),
        "z0/-",
        "focus() on the boxless host is ignored"
    );
    p.eval("document.getElementById('h').shadowRoot.getElementById('sb').focus()");
    p.tab(true);
    assert_eq!(active_info(&mut p), "a0/-");
}

#[test]
fn links_and_editing_hosts_inside_disabled_fieldset_stay_focusable() {
    // Chrome 159 (codex_round2_probe.py, B/F): a disabled fieldset disables
    // only its form controls. Links, editing hosts and `tabindex` elements
    // inside it stay focusable and remain Tab stops, and a bare `disabled`
    // attribute on such elements has no effect either.
    let mut p = Page::new(
        r##"<!doctype html><body style="margin:0">
        <a id="first" href="#f">f</a>
        <fieldset id="fs" disabled><a id="help" href="#help">Help</a><div id="ce" contenteditable>ed</div><div id="tb" tabindex="0">tb</div><button id="b">b</button><input id="i"></fieldset>
        <a id="ad" href="#" disabled>ad</a><div id="dd" tabindex="0" disabled>dd</div>
        <button id="z0" style="display:block">z</button>
        </body>"##,
    );
    assert_eq!(
        p.eval(
            r##"(() => {
                const out = [];
                for (const id of ['help', 'ce', 'tb', 'b', 'i', 'ad', 'dd']) {
                    document.getElementById(id).focus();
                    out.push(id + '>' + document.activeElement.id);
                }
                return out.join(',');
            })()"##
        ),
        "help>help,ce>ce,tb>tb,b>tb,i>tb,ad>ad,dd>dd"
    );
    p.eval("document.getElementById('first').focus()");
    for expected in ["help/-", "ce/-", "tb/-", "ad/-", "dd/-", "z0/-"] {
        p.tab(false);
        assert_eq!(active_info(&mut p), expected);
    }
}

const DISABLED_FIELDSET: &str = r##"<!doctype html><body>
    <button id=before>before</button>
    <fieldset disabled id=fs tabindex=0>
        <legend><input id=good></legend>
        <input id=bad><a id=link href="#l">link</a>
    </fieldset><button id=after>after</button>"##;

#[test]
fn disabled_fieldset_itself_accepts_focus_with_tabindex() {
    let mut p = Page::new(DISABLED_FIELDSET);
    p.eval("document.getElementById('before').focus(); document.getElementById('fs').focus()");
    assert_eq!(active_info(&mut p), "fs/-");
    assert_eq!(p.eval("document.getElementById('fs').matches(':disabled')"), "true");
    p.eval("document.getElementById('before').focus()");
    for expected in ["fs/-", "good/-", "link/-", "after/-"] {
        p.tab(false);
        assert_eq!(active_info(&mut p), expected);
    }
}

#[test]
fn disabled_fieldset_filters_click_focus_except_in_first_legend() {
    for (attr, expected) in [("tabindex=0", "fs/-"), ("", "BODY/-")] {
        let mut p = Page::new(&DISABLED_FIELDSET.replace("tabindex=0", attr));
        p.eval("window.hits=0; document.getElementById('bad').addEventListener('focus',()=>window.hits++); document.getElementById('before').focus()");
        p.click_node("bad", 0.5, 0.5);
        assert_eq!(active_info(&mut p), expected, "{attr}");
        assert_eq!(p.eval("window.hits"), "0");
        p.click_node("good", 0.5, 0.5);
        assert_eq!(active_info(&mut p), "good/-");
    }
}

#[test]
fn clicking_delegating_host_padding_preserves_focused_descendant() {
    let mut p = Page::new(
        r#"<!doctype html><body>
        <div id=h style="display:block;width:500px;height:80px;padding:10px;background:#eee"></div>
        <script>
            const sr = document.getElementById('h').attachShadow({mode:'open',delegatesFocus:true});
            sr.innerHTML = '<input id=one style="width:90px"><input id=two style="width:90px">';
            window.events = [];
            for (const i of sr.querySelectorAll('input')) {
                for (const k of ['focus','blur']) i.addEventListener(k,()=>window.events.push(i.id+':'+k));
            }
        </script>"#,
    );
    p.eval("document.getElementById('h').shadowRoot.getElementById('two').focus(); window.events.length = 0; document.getElementById('h').focus()");
    assert_eq!(active_info(&mut p), "h/two");
    p.click_node("h", 0.95, 0.5);
    assert_eq!(active_info(&mut p), "h/two");
    assert_eq!(p.eval("window.events.join(',')"), "");
}

#[test]
fn delegating_host_preserves_slotted_focus_but_does_not_choose_it_as_a_delegate() {
    for shadow in ["<slot></slot><input id=inner>", "<input id=inner><slot></slot>"] {
        let mut p = Page::new(&format!(
            r#"<!doctype html><body><button id=outside>o</button>
            <div id=h style="display:block;width:700px;height:80px;padding:10px;background:#eee"><input id=light></div>
            <script>
                const h = document.getElementById('h');
                const light = document.getElementById('light');
                const sr = h.attachShadow({{mode:'open', delegatesFocus:true}});
                sr.innerHTML = '{shadow}';
                window.ev = [];
                for (const i of [light, sr.getElementById('inner')]) {{
                    for (const t of ['focus','blur']) i.addEventListener(t, () => window.ev.push(i.id+':'+t));
                }}
            </script>"#
        ));
        let state = "document.activeElement.id + '/' + (document.getElementById('h').shadowRoot.activeElement?.id || '-') + '|' + window.ev.join(',')";
        let reset = "document.getElementById('light').focus(); window.ev.length=0";
        p.eval(reset);
        p.eval("document.getElementById('h').focus()");
        let focus = p.eval(state);
        p.eval(reset);
        p.click_node("h", 0.95, 0.5);
        let click = p.eval(state);
        p.eval("document.getElementById('outside').focus(); window.ev.length=0; document.getElementById('h').focus()");
        let outside = p.eval(state);
        assert_eq!([focus, click, outside], ["light/-|", "light/-|", "h/inner|inner:focus"], "{shadow}");
    }
}

#[test]
fn autofocus_under_deep_light_dom_precedes_shallow_fallback() {
    let mut p = Page::new(&format!(
        "<!doctype html><body>{}<input id=deep autofocus>{}<input id=other autofocus>",
        "<div>".repeat(70),
        "</div>".repeat(70)
    ));
    assert_eq!(active_info(&mut p), "deep/-");
}

#[test]
fn shadow_scopes_do_not_consume_the_iframe_depth_budget() {
    let mut p = Page::new(
        r#"<!doctype html><body><button id=before>prev</button><div id=host></div><button id=after>next</button>
        <script>
            let h = document.getElementById('host');
            for (let i=0; i<16; ++i) {
                const sr = h.attachShadow({mode:'open'});
                h = sr.appendChild(document.createElement('div'));
            }
            window.fr = h.appendChild(document.createElement('iframe'));
            window.fr.srcdoc = '<input id=leaf>';
        </script>"#,
    );
    assert_eq!(p.eval("!!window.fr.contentDocument.getElementById('leaf')"), "true");
    for (shift, start, exit) in [(false, "before", "after/-"), (true, "after", "before/-")] {
        p.eval(&format!("document.getElementById('{start}').focus()"));
        p.tab(shift);
        assert_eq!(p.eval("document.activeElement.id + '/' + window.fr.contentDocument.activeElement.id"), "host/leaf", "shift={shift}");
        p.tab(shift);
        assert_eq!(active_info(&mut p), exit);
    }
}

#[test]
fn svg_hyperlink_with_href_is_focusable_like_html_anchor() {
    // Chrome 159 (codex_round2_probe.py, C): an SVG `<a href>` is a focusable
    // area and a Tab stop; both SVG anchors report `tabIndex === 0`, but the
    // one without `href` is not focusable.
    let mut p = Page::new(
        r##"<!doctype html><body style="margin:0">
        <a id="first" href="#f">f</a>
        <svg width="100" height="50"><a id="sa" href="#x"><text x="5" y="20">t</text></a></svg>
        <svg width="100" height="50"><a id="na"><text x="5" y="20">u</text></a></svg>
        <input id="in">
        </body>"##,
    );
    assert_eq!(
        p.eval("document.getElementById('sa').tabIndex + ',' + document.getElementById('na').tabIndex"),
        "0,0",
        "SVG anchors default to tabIndex 0"
    );
    assert_eq!(
        p.eval(
            r##"(() => {
                const out = [];
                document.getElementById('sa').focus(); out.push(document.activeElement.id);
                document.getElementById('first').focus();
                document.getElementById('na').focus(); out.push(document.activeElement.id);
                return out.join(',');
            })()"##
        ),
        "sa,first"
    );
    p.eval("document.getElementById('first').focus()");
    for expected in ["sa/-", "in/-"] {
        p.tab(false);
        assert_eq!(active_info(&mut p), expected);
    }
}

#[test]
fn deeply_nested_shadow_hosts_keep_their_controls_reachable() {
    // Chrome 159 (codex_round2_probe.py, E): a button under 21 nested shadow
    // hosts is an ordinary Tab stop in both directions. The navigation limit
    // counts scope nesting once, like the scope builder, not per helper call.
    let mut p = Page::new(
        r##"<!doctype html><body style="margin:0">
        <a id="first" href="#f">f</a><div id="h0"></div><button id="z0" style="display:block">z</button>
        <script>
            let host = document.getElementById('h0');
            for (let k = 0; k < 20; k++) {
                const next = document.createElement('div');
                host.attachShadow({mode: 'open'}).appendChild(next);
                host = next;
            }
            const root = host.attachShadow({mode: 'open'});
            root.innerHTML = '<button id="btn" style="display:block">b</button>';
            window.__btn = root.getElementById('btn');
        </script></body>"##,
    );
    let on_button = "String(window.__btn.getRootNode().activeElement === window.__btn)";
    p.eval("document.getElementById('first').focus()");
    p.tab(false);
    assert_eq!(active_info(&mut p), "h0/DIV");
    assert_eq!(p.eval(on_button), "true", "Tab reaches the nested button");
    p.tab(false);
    assert_eq!(active_info(&mut p), "z0/-");
    p.tab(true);
    assert_eq!(
        p.eval(on_button),
        "true",
        "Shift+Tab from the last stop returns to the nested button"
    );
    p.tab(true);
    assert_eq!(active_info(&mut p), "first/-");
}

#[test]
fn autofocus_candidates_are_registered_when_connected() {
    for (markup, expected) in [
        (r#"<div id=h></div><script>
            document.getElementById('h').attachShadow({mode:'open'}).innerHTML='<input id=inner autofocus>';
        </script>"#, "h/inner"),
        (r#"<div id=h></div><script>
            const child=document.createElement('input');
            child.id='late'; child.setAttribute('autofocus','');
            document.getElementById('h').appendChild(child);
        </script>"#, "late/-"),
        (r#"<input id=i><script>document.getElementById('i').setAttribute('autofocus','')</script>"#, "BODY/-"),
        (r#"<input id=i autofocus><script>document.getElementById('i').removeAttribute('autofocus')</script>"#, "i/-"),
    ] {
        let mut p = Page::new(&format!("<!doctype html><body>{markup}"));
        assert_eq!(active_info(&mut p), expected, "{markup}");
    }
}

#[test]
fn shadow_autofocus_routes_the_first_key_to_the_actual_input() {
    let mut p = Page::new(
        r#"<!doctype html><body><div id=h autofocus tabindex=0></div>
        <script>
            const root = document.getElementById('h').attachShadow({mode:'open',delegatesFocus:true});
            root.innerHTML = '<input id=inner>';
            window.hit = [];
            root.getElementById('inner').addEventListener('keydown', e => window.hit.push(e.target.id));
            document.addEventListener('keydown', e => window.hit.push(e.target.id));
        </script>"#,
    );
    p.key(Key::Char('a'), 65, Modifiers::default());
    assert_eq!(active_info(&mut p), "h/inner");
    assert_eq!(
        p.eval("document.getElementById('h').shadowRoot.getElementById('inner').value + '|' + window.hit.join(',')"),
        "a|inner,h"
    );
}

#[test]
fn autofocus_on_iframe_routes_the_first_key_into_the_frame() {
    let mut p = Page::new(
        r#"<!doctype html><body>
        <iframe id=fr autofocus hidden style="display:block" srcdoc="<body onkeydown='parent.postMessage(123,&quot;*&quot;)'>ok"></iframe>
        <script>
            window.which = [];
            addEventListener('keydown', () => window.which.push('parent'));
            addEventListener('message', e => { if (e.data === 123) window.which.push('child'); });
        </script>"#,
    );
    assert_eq!(active_info(&mut p), "fr/-");
    p.key(Key::Char('a'), 65, Modifiers::default());
    let start = Instant::now();
    while p.eval("window.which.length") == "0" && start.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(p.eval("window.which.join(',')"), "child");
}

#[test]
fn autofocus_registration_survives_a_blocking_script() {
    let mut p = Page::new(
        r#"<!doctype html><body><script src="data:text/javascript,window.ran%3D1"></script>
        <script>
            const item = document.createElement('input');
            item.id = 'afterBlocking'; item.setAttribute('autofocus', '');
            document.body.appendChild(item);
        </script>"#,
    );
    assert_eq!(p.eval("String(window.ran)"), "1");
    assert_eq!(active_info(&mut p), "afterBlocking/-");
}

#[test]
fn autofocus_batch_registers_before_running_inserted_scripts() {
    let mut p = Page::new(
        r#"<!doctype html><body><script>
            const s = document.createElement('script');
            const i = document.createElement('input');
            i.id = 'batch'; i.setAttribute('autofocus', '');
            s.textContent = "document.getElementById('batch').removeAttribute('autofocus')";
            document.body.append(s, i);
        </script>"#,
    );
    assert_eq!(p.eval("document.getElementById('batch').hasAttribute('autofocus')"), "false");
    assert_eq!(active_info(&mut p), "batch/-");
}

#[test]
fn detached_input_cannot_take_focus_with_cached_style() {
    let mut p = Page::new("<!doctype html><body><input id=i><input id=good>");
    p.eval("const i=document.getElementById('i'); i.getBoundingClientRect(); document.getElementById('good').focus(); i.remove(); i.hidden=true; i.focus()");
    assert_eq!(active_info(&mut p), "good/-");
}

const DISPLAY_OVERRIDES_HIDDEN: &str = r#"<!doctype html><body>
    <button id=start>start</button>
    <div hidden><input autofocus id=hiddenOnly></div>
    <div hidden style="display:block"><input id=shown autofocus></div>
    <div inert style="display:block"><input id=inertChild></div>
    <input id=selfShown hidden style="display:inline-block"><input id=last>"#;

#[test]
fn computed_display_overrides_hidden_for_autofocus() {
    let mut p = Page::new(DISPLAY_OVERRIDES_HIDDEN);
    assert_eq!(active_info(&mut p), "shown/-");
}

#[test]
fn computed_display_overrides_hidden_but_not_inert_for_script_focus() {
    let mut p = Page::new(DISPLAY_OVERRIDES_HIDDEN);
    assert_eq!(
        p.eval(r#"(() => {
            const out = [];
            for (const id of ['start', 'hiddenOnly', 'shown', 'inertChild', 'selfShown']) {
                document.getElementById(id).focus();
                out.push(document.activeElement.id);
            }
            return out.join(',');
        })()"#),
        "start,start,shown,shown,selfShown"
    );
    p.eval("const i=document.getElementById('hiddenOnly'); i.parentElement.style.display='block'; i.focus()");
    assert_eq!(active_info(&mut p), "hiddenOnly/-");
}

#[test]
fn computed_display_overrides_hidden_but_not_inert_for_tab() {
    let mut p = Page::new(DISPLAY_OVERRIDES_HIDDEN);
    p.eval("document.getElementById('start').focus()");
    for expected in ["shown/-", "selfShown/-", "last/-"] {
        p.tab(false);
        assert_eq!(active_info(&mut p), expected);
    }
}

#[test]
fn autofocus_resolves_against_the_tree_after_synchronous_scripts() {
    // Chrome 159 (autofocus_flush_probe.py, codex_round2_probe.py D): the
    // autofocus candidate is chosen when the focus is flushed, after the
    // synchronous scripts — the first candidate in tree order that is
    // focusable at that moment, a delegating host through its focus delegate.
    let focus_after_load = |html: &str| {
        let mut page = Page::new(html);
        active_info(&mut page)
    };
    // A script hides the first candidate: the second one is focused.
    assert_eq!(
        focus_after_load(
            r##"<!doctype html><body><div id="a" tabindex="0" autofocus></div><input id="b" autofocus><script>document.getElementById('a').style.display='none'</script></body>"##
        ),
        "b/-"
    );
    // Nothing else is focusable: nothing is focused.
    assert_eq!(
        focus_after_load(
            r##"<!doctype html><body><div id="a" tabindex="0" autofocus></div><script>document.getElementById('a').style.display='none'</script></body>"##
        ),
        "BODY/-"
    );
    // A script makes the first candidate focusable: it is focused.
    assert_eq!(
        focus_after_load(
            r##"<!doctype html><body><div id="a" autofocus></div><input id="b" autofocus><script>document.getElementById('a').tabIndex=0</script></body>"##
        ),
        "a/-"
    );
    // Both focusable: the first one wins.
    assert_eq!(
        focus_after_load(
            r##"<!doctype html><body><div id="a" tabindex="0" autofocus></div><input id="b" autofocus></body>"##
        ),
        "a/-"
    );
    // A delegating shadow root attached by a script moves the focus to its
    // focus delegate.
    assert_eq!(
        focus_after_load(
            r##"<!doctype html><body><div id="h" tabindex="0" autofocus></div><script>document.getElementById('h').attachShadow({mode:'open', delegatesFocus:true}).innerHTML='<input id="i2">'</script></body>"##
        ),
        "h/i2"
    );
    // A delegating host without a focus delegate is not focused at all.
    assert_eq!(
        focus_after_load(
            r##"<!doctype html><body><div id="h" tabindex="0" autofocus></div><script>document.getElementById('h').attachShadow({mode:'open', delegatesFocus:true}).innerHTML='<input disabled>'</script></body>"##
        ),
        "BODY/-"
    );
}
