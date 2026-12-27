//! T-008c1: native contenteditable/designMode focus, caret, editing and events.
mod common;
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
    fn new_url(url: &str) -> Self {
        let window = PlatformWindow::new_headless(WindowConfig {
            width: 1000,
            height: 760,
            ..Default::default()
        });
        let app = BrowserApp::new_isolated(1000, 760, Some(url));
        let mut page = Self { app, window };
        page.load();
        for _ in 0..5 {
            page.tick();
        }
        page
    }
    fn tick(&mut self) {
        self.app.tick(&mut self.window);
        if self.app.needs_redraw {
            self.app.render_and_present(&mut self.window);
        }
    }
    fn frame_point(&self, id: &str, dx: f32, dy: f32) -> (f32, f32) {
        let tab = self.app.cur_tab();
        let nid = tab.doc().unwrap().get_element_by_id(id).unwrap();
        let rect = tab.layout.as_ref().unwrap().node_bounds[&nid];
        let vp = self.app.chrome_layout.webpage_viewport;
        (vp.x + rect.x + dx, vp.y + rect.y + dy)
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
    fn type_text(&mut self, text: &str) {
        for c in text.chars() {
            let key = if c == ' ' { Key::Space } else { Key::Char(c) };
            self.key(
                key,
                c.to_ascii_uppercase() as u32,
                Modifiers::default(),
                Some(c),
            );
        }
    }
    fn click(&mut self, x: f32, y: f32) {
        use ferrum_platform::MouseButton;
        let modifiers = Modifiers::default();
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
    fn click_node(&mut self, id: &str, fx: f32, fy: f32) {
        let tab = self.app.cur_tab();
        let node = tab.doc().unwrap().get_element_by_id(id).unwrap();
        let rect = tab.layout.as_ref().unwrap().node_bounds[&node];
        let vp = self.app.chrome_layout.webpage_viewport;
        let x = vp.x + rect.x + rect.width * fx;
        let y = vp.y + rect.y + rect.height * fy;
        self.click(x, y);
    }
}

#[test]
fn contenteditable_click_tab_focus_and_active_element() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:320px;height:50px;font-size:20px">hello world</div>
        <div id="off" contenteditable="false" style="width:320px;height:40px;font-size:20px">not editable</div>
        <input id="after" style="width:200px;height:30px">
        <script>
            window.log = [];
            document.addEventListener('focusin', e => log.push('focus:' + (e.target.id || e.target.tagName)));
            document.addEventListener('focusout', e => log.push('blur:' + (e.target.id || e.target.tagName)));
            document.addEventListener('selectionchange', () => log.push('sel:' + window.getSelection().anchorOffset));
        </script></body>"#,
    );
    assert_eq!(
        p.eval(
            "[document.getElementById('ed').isContentEditable, document.getElementById('off').isContentEditable, document.getElementById('after').isContentEditable].join(',')"
        ),
        "true,false,false"
    );
    p.eval("document.getElementById('ed').focus()");
    assert_eq!(p.eval("document.activeElement.id"), "ed");
    assert!(p.eval("log.join('|')").contains("focus:ed"));
    assert_eq!(
        p.eval("var s = window.getSelection(); String(s.anchorNode === document.getElementById('ed').firstChild && s.anchorOffset === 0)"),
        "true"
    );
    p.eval("document.getElementById('ed').blur()");
    assert_eq!(p.eval("document.activeElement.id"), "");
    assert_eq!(p.eval("document.activeElement.tagName"), "BODY");
    p.eval("document.body.focus()");
    assert_eq!(p.eval("document.activeElement.tagName"), "BODY");

    // Clicking near the end of the editable text focuses the host and puts the caret there.
    p.eval("log.length = 0");
    p.click_node("ed", 0.98, 0.5);
    assert_eq!(p.eval("document.activeElement.id"), "ed");
    assert_eq!(
        p.eval("var s = window.getSelection(); String(s.anchorNode === document.getElementById('ed').firstChild) + ':' + s.anchorOffset"),
        "true:11"
    );
    p.type_text("!");
    assert_eq!(p.eval("document.getElementById('ed').textContent"), "hello world!");
    assert_eq!(
        p.eval("var s = window.getSelection(); String(s.anchorNode === document.getElementById('ed').firstChild) + ':' + s.anchorOffset"),
        "true:12"
    );
    let log = p.eval("log.join('|')");
    assert!(log.contains("sel:12"), "selectionchange missing: {log}");

    // Clicking a contenteditable=false region does not focus the outer editable.
    p.eval("document.getElementById('ed').blur()");
    p.click_node("off", 0.3, 0.5);
    assert_eq!(p.eval("document.activeElement.id"), "");
    assert_eq!(p.eval("document.getElementById('off').textContent"), "not editable");

    // Tab focuses the contenteditable host and places the caret at the start.
    p.eval("document.activeElement.blur(); log.length = 0");
    p.key(Key::Tab, 9, Modifiers::default(), None);
    assert_eq!(p.eval("document.activeElement.id"), "ed");
    assert_eq!(
        p.eval("var s = window.getSelection(); String(s.anchorNode === document.getElementById('ed').firstChild) + ':' + s.anchorOffset"),
        "true:0"
    );
    p.key(Key::Tab, 9, Modifiers::default(), None);
    assert_eq!(p.eval("document.activeElement.id"), "after");
    p.eval("document.getElementById('after').blur()");
    p.key(Key::Tab, 9, Modifiers::default(), None);
    assert_eq!(p.eval("document.activeElement.id"), "ed");
}

#[test]
fn contenteditable_input_types_cancel_selection_and_enter() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:420px;height:100px;font-size:16px"></div>
        <script>
            window.ev = [];
            window.ed = document.getElementById('ed');
            ed.addEventListener('beforeinput', e => {
                ev.push('b:' + e.inputType + ':' + (e.data === null ? 'null' : e.data) + ':' + e.isTrusted + ':' + (e instanceof InputEvent));
                if (e.inputType === 'insertText' && e.data === '!') e.preventDefault();
            });
            ed.addEventListener('input', e => {
                ev.push('i:' + e.inputType + ':' + (e.data === null ? 'null' : e.data) + ':' + e.isTrusted + ':' + (e instanceof InputEvent));
            });
            window.changes = 0;
            document.addEventListener('selectionchange', () => window.changes++);
        </script></body>"#,
    );
    p.eval("ed.focus()");
    p.type_text("ab!c");
    assert_eq!(p.eval("ed.textContent"), "abc");
    assert_eq!(
        p.eval("ev.join('\\n')"),
        [
            "b:insertText:a:true:true",
            "i:insertText:a:true:true",
            "b:insertText:b:true:true",
            "i:insertText:b:true:true",
            "b:insertText:!:true:true",
            "b:insertText:c:true:true",
            "i:insertText:c:true:true",
        ]
        .join("\n")
    );
    let changes = p.eval("changes");
    assert!(changes.parse::<u32>().unwrap() > 0, "selectionchange count {changes}");
    assert_eq!(
        p.eval("window.getSelection().anchorNode === ed.firstChild"),
        "true"
    );
    assert_eq!(p.eval("window.getSelection().anchorOffset"), "3");

    p.eval("ev.length = 0");
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("ed.textContent"), "ab");
    assert_eq!(
        p.eval("ev.join('\\n')"),
        "b:deleteContentBackward:null:true:true\ni:deleteContentBackward:null:true:true"
    );
    assert_eq!(p.eval("window.getSelection().anchorOffset"), "2");

    // Forward Delete at the end is a no-op and emits no input event.
    p.eval("ev.length = 0");
    p.key(Key::Delete, 46, Modifiers::default(), None);
    assert_eq!(p.eval("ed.textContent"), "ab");
    assert_eq!(p.eval("ev.join('\\n')"), "b:deleteContentForward:null:true:true");
    p.key(Key::Left, 37, Modifiers::default(), None);
    p.key(Key::Delete, 46, Modifiers::default(), None);
    assert_eq!(p.eval("ed.textContent"), "a");

    // Enter inserts a barrier and splits the text node; caret lands after the
    // break in the right-hand text node.
    p.eval("ev.length = 0");
    p.eval("ed.firstChild.data = 'ac'; window.getSelection().collapse(ed.firstChild, 1)");
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("ed.innerHTML"), "a<br>c");
    assert_eq!(
        p.eval("var s = window.getSelection(); s.anchorNode.data + ':' + s.anchorOffset"),
        "c:0"
    );
    assert_eq!(
        p.eval("ev.join('\\n')"),
        "b:insertParagraph:null:true:true\ni:insertParagraph:null:true:true"
    );
    p.type_text("X");
    assert_eq!(p.eval("ed.innerHTML"), "a<br>Xc");
    // Shift+Enter uses insertLineBreak.
    p.eval("ev.length = 0");
    p.key(Key::Enter, 13, Modifiers { shift: true, ..Default::default() }, None);
    assert_eq!(p.eval("ed.innerHTML"), "a<br>X<br>c");
    assert_eq!(
        p.eval("ev[0] + '|' + ev[1]"),
        "b:insertLineBreak:null:true:true|i:insertLineBreak:null:true:true"
    );

    // Replacing a selected range replaces it in place and moves the caret.
    p.eval(
        "var t = ed.firstChild; window.getSelection().setBaseAndExtent(t, 0, t, 1)",
    );
    p.type_text("Z");
    assert_eq!(p.eval("ed.innerHTML"), "Z<br>X<br>c");
    assert_eq!(
        p.eval("var s = window.getSelection(); String(s.anchorNode === ed.firstChild) + ':' + s.anchorOffset"),
        "true:1"
    );
}

#[test]
fn contenteditable_utf16_multinode_and_keyboard_navigation() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:420px;height:80px;font-size:16px">😀a</div>
        <script></script></body>"#,
    );
    p.eval("document.getElementById('ed').focus()");
    assert_eq!(
        p.eval("var s = window.getSelection(); s.anchorNode.data + ':' + s.anchorOffset"),
        "😀a:0"
    );
    // Move after the emoji (UTF-16 offset 2), insert x, then delete it.
    p.eval("var ed = document.getElementById('ed'); window.getSelection().collapse(ed.firstChild, 2)");
    p.type_text("x");
    assert_eq!(p.eval("document.getElementById('ed').textContent"), "😀xa");
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("document.getElementById('ed').textContent"), "😀a");
    // Backspace after the emoji deletes both UTF-16 code units.
    p.eval("var ed = document.getElementById('ed'); window.getSelection().collapse(ed.firstChild, 2)");
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("document.getElementById('ed').textContent"), "a");
    assert_eq!(p.eval("window.getSelection().anchorOffset"), "0");

    // Keyboard caret navigation and shift selection.
    p.eval("var ed = document.getElementById('ed'); ed.innerHTML = 'abc'; window.getSelection().collapse(ed.firstChild, 0)");
    p.key(Key::Right, 39, Modifiers::default(), None);
    p.key(Key::Right, 39, Modifiers { shift: true, ..Default::default() }, None);
    assert_eq!(
        p.eval("var s = window.getSelection(); [s.anchorOffset, s.focusOffset, s.isCollapsed, s.toString()].join(':')"),
        "1:2:false:b"
    );
    p.key(Key::End, 35, Modifiers::default(), None);
    assert_eq!(p.eval("window.getSelection().anchorOffset"), "3");
    p.eval("var ed = document.getElementById('ed'); ed.innerHTML = '<span>AB</span><i>CD</i>'");
    p.eval(
        "var ed = document.getElementById('ed'); window.getSelection().setBaseAndExtent(ed.querySelector('span').firstChild, 1, ed.querySelector('i').firstChild, 1)",
    );
    p.type_text("X");
    assert_eq!(p.eval("document.getElementById('ed').innerHTML"), "<span>AX</span><i>D</i>");
    assert_eq!(p.eval("window.getSelection().toString()"), "");
    assert_eq!(
        p.eval("var s = window.getSelection(); String(s.anchorNode === document.querySelector('#ed span').firstChild) + ':' + s.anchorOffset"),
        "true:2"
    );
}

#[test]
fn contenteditable_inheritance_nested_hosts_and_design_mode() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="outer" contenteditable="true" style="width:500px;font-size:16px">abc <span id="inner">def</span> <span id="no" contenteditable="false">ghi</span></div>
        <button id="btn">B</button>
        <script></script></body>"#,
    );
    assert_eq!(
        p.eval(
            "[outer.isContentEditable, inner.isContentEditable, no.isContentEditable].join(',')"
        ),
        "true,true,false"
    );
    // Tab order includes the outer editing host only (inline descendants and
    // contenteditable=false islands are not separate tab stops).
    p.eval("document.activeElement.blur()");
    p.key(Key::Tab, 9, Modifiers::default(), None);
    assert_eq!(p.eval("document.activeElement.id"), "outer");
    p.key(Key::Tab, 9, Modifiers::default(), None);
    assert_eq!(p.eval("document.activeElement.id"), "btn");

    // A selection placed inside a contenteditable=false island is not edited;
    // typing falls back to editable host content instead.
    p.eval("outer.focus()");
    p.eval(
        "var n = document.getElementById('no').firstChild; window.getSelection().collapse(n, 1)",
    );
    p.type_text("Z");
    assert_eq!(p.eval("document.getElementById('no').textContent"), "ghi");
    assert_eq!(p.eval("document.getElementById('outer').firstChild.data"), "Zabc ");

    // Design mode makes the body an editing host and routes input from its text.
    let mut dm = Page::new(
        r#"<!doctype html><body style="margin:0"><p id="p" style="font-size:20px">hello</p>
        <script>
            window.ev = [];
            document.addEventListener('beforeinput', e => ev.push(e.inputType + ':' + e.data + ':' + e.isTrusted));
        </script></body>"#,
    );
    dm.eval("document.designMode = 'on'");
    dm.click_node("p", 0.98, 0.5);
    assert_eq!(dm.eval("document.activeElement.tagName"), "BODY");
    dm.type_text("!");
    assert_eq!(dm.eval("document.getElementById('p').textContent"), "hello!");
    assert_eq!(dm.eval("ev.join('|')"), "insertText:!:true");
    dm.eval("document.designMode = 'off'");
    dm.eval("document.activeElement.blur()");
    dm.click_node("p", 0.5, 0.5);
    dm.type_text("x");
    assert_eq!(dm.eval("document.getElementById('p').textContent"), "hello!");
}

#[test]
fn design_mode_click_in_shadow_editor_edits_the_shadow_tree() {
    // Chrome 159: with designMode on, a click on the text of an explicit
    // editor inside a shadow root places the caret in that editor and typing
    // edits the shadow tree; the body stays the editing host of the light DOM.
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="host"><span id="light">light</span></div>
        <p id="after" style="font-size:20px;margin:0">after</p>
        <script>
            const root = document.getElementById('host').attachShadow({mode: 'open'});
            root.innerHTML = '<div id="ed" contenteditable="true" style="font-size:20px">shadow</div>';
            document.designMode = 'on';
        </script></body>"#,
    );
    let editor = "document.getElementById('host').shadowRoot.getElementById('ed')";
    let editor_text = || format!("{editor}.textContent");
    let number = |p: &mut Page, name: &str| -> f32 {
        p.eval(&format!("{editor}.getBoundingClientRect().{name}"))
            .parse()
            .unwrap()
    };
    let vp = p.app.chrome_layout.webpage_viewport;
    let left = number(&mut p, "left");
    let top = number(&mut p, "top");
    let height = number(&mut p, "height");
    let width = number(&mut p, "width");
    p.click(vp.x + left + width * 0.98, vp.y + top + height / 2.0);
    assert_eq!(p.eval("document.activeElement.id"), "host");
    p.type_text("!");
    assert_eq!(p.eval(&editor_text()), "shadow!");
    assert_eq!(p.eval("document.getElementById('light').textContent"), "light");
    assert_eq!(p.eval("document.getElementById('after').textContent"), "after");

    // Select-all and deletion with the caret in the shadow editor only touch
    // the editor's own content.
    p.key(
        Key::Char('a'),
        65,
        Modifiers {
            ctrl: true,
            ..Default::default()
        },
        None,
    );
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval(&editor_text()), "");
    assert_eq!(p.eval("document.getElementById('light').textContent"), "light");
    assert_eq!(p.eval("document.getElementById('after').textContent"), "after");

    // The light DOM is still edited through the body host.
    p.click_node("after", 0.98, 0.5);
    p.type_text("?");
    assert_eq!(p.eval("document.getElementById('after').textContent"), "after?");
}

#[test]
fn shadow_tree_editor_caret_uses_the_editor_color() {
    // The tab focus is retargeted to the light-tree host, so the caret colour
    // must be resolved from the real focused editor inside the shadow root,
    // not from its non-editable host.
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0;background:#fff;color:#000">
        <div id="host"><span>light</span></div>
        <script>
            const root = document.getElementById('host').attachShadow({mode:'open'});
            root.innerHTML = '<div id="ed" contenteditable="true" style="color:#ff0000;font-size:20px;width:200px">shadow text</div>';
        </script></body>"#,
    );
    let editor = "document.getElementById('host').shadowRoot.getElementById('ed')";
    let rect = |p: &mut Page, name: &str| -> f32 {
        p.eval(&format!("{editor}.getBoundingClientRect().{name}"))
            .parse()
            .unwrap()
    };
    let vp = p.app.chrome_layout.webpage_viewport;
    let (left, top) = (rect(&mut p, "left"), rect(&mut p, "top"));
    let (width, height) = (rect(&mut p, "width"), rect(&mut p, "height"));
    p.click(vp.x + left + width * 0.5, vp.y + top + height / 2.0);
    assert_eq!(p.eval("document.activeElement.id"), "host");

    // Only the caret differs between the two frames; every changed pixel
    // must carry the editor's text colour.
    let w = p.app.painter.width.max(1);
    let h = p.app.painter.height.max(1);
    let mut without = ferrum_render::Painter::new(w, h);
    let mut with = ferrum_render::Painter::new(w, h);
    let active = p.app.active_tab;
    let app = &mut p.app;
    let (tabs, fonts) = (&mut app.tabs, &mut app.fonts);
    let tab = &mut tabs[active];
    tab.paint(&mut without, &mut *fonts, vp, false);
    tab.paint(&mut with, &mut *fonts, vp, true);
    let changed: Vec<usize> = (0..without.pixels.len())
        .filter(|&i| without.pixels[i] != with.pixels[i])
        .collect();
    assert!(!changed.is_empty(), "the caret must be painted");
    for i in changed {
        assert_eq!(
            with.pixels[i] & 0xffffff,
            0xff0000,
            "the caret must take the editor's colour, not the host's"
        );
    }
}

#[test]
fn form_controls_still_edit_and_contenteditable_tab_order_interleaves() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <input id="field" style="width:200px;height:30px">
        <div id="ed" contenteditable="true" style="width:300px;height:40px;font-size:16px">mid</div>
        <textarea id="area" style="width:200px;height:50px"></textarea>
        <script></script></body>"#,
    );
    p.eval("document.getElementById('field').focus()");
    p.type_text("abc");
    assert_eq!(p.eval("document.getElementById('field').value"), "abc");
    p.key(Key::Tab, 9, Modifiers::default(), None);
    assert_eq!(p.eval("document.activeElement.id"), "ed");
    p.type_text("X");
    assert_eq!(p.eval("document.getElementById('ed').textContent"), "Xmid");
    p.key(Key::Tab, 9, Modifiers::default(), None);
    assert_eq!(p.eval("document.activeElement.id"), "area");
    p.type_text("first");
    p.key(Key::Enter, 13, Modifiers::default(), None);
    p.type_text("second");
    assert_eq!(p.eval("document.getElementById('area').value"), "first\nsecond");
    assert_eq!(p.eval("document.getElementById('field').value"), "abc");
    assert_eq!(p.eval("document.getElementById('ed').textContent"), "Xmid");
}

#[test]
fn form_control_inside_contenteditable_keeps_its_own_editing() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:300px;height:40px;font-size:16px">before <input id="in" style="width:80px"> after</div>
        <script></script></body>"#,
    );
    let before = p.eval("document.getElementById('ed').textContent");
    p.eval("document.getElementById('in').focus()");
    assert_eq!(p.eval("document.activeElement.id"), "in");
    p.type_text("xy");
    assert_eq!(p.eval("document.getElementById('in').value"), "xy");
    assert_eq!(p.eval("document.getElementById('ed').textContent"), before);
    p.eval("document.getElementById('ed').focus(); window.getSelection().collapse(document.getElementById('ed').firstChild, 7)");
    p.type_text("X");
    assert_eq!(p.eval("document.getElementById('ed').firstChild.data"), "before X");
    assert_eq!(p.eval("document.getElementById('in').value"), "xy");
}

#[test]
fn contenteditable_live_range_and_mutation_observer_follow_native_edits() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:300px;height:40px;font-size:16px">abc</div>
        <script>
            window.ed = document.getElementById('ed');
            window.recs = [];
            window.r = document.createRange();
            r.setStart(ed.firstChild, 1);
            r.setEnd(ed.firstChild, 2);
            window.mo = new MutationObserver(rs => recs.push(rs.map(x => x.type).join('+')));
            mo.observe(ed, {subtree: true, childList: true, characterData: true});
        </script></body>"#,
    );
    p.eval("ed.focus(); window.getSelection().collapse(ed.firstChild, 0)");
    p.type_text("X");
    assert_eq!(p.eval("ed.textContent"), "Xabc");
    assert_eq!(
        p.eval("[r.startOffset, r.endOffset, r.startContainer === ed.firstChild].join(':')"),
        "2:3:true"
    );
    p.eval("1");
    assert!(p.eval("recs.join('|')").contains("characterData"));
    // Backspace over a selection removes the whole selected range.
    p.eval("window.getSelection().setBaseAndExtent(ed.firstChild, 0, ed.firstChild, 2)");
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("ed.textContent"), "bc");
    assert_eq!(p.eval("window.getSelection().anchorOffset"), "0");
    // Typing over a selection replaces it.
    p.eval("window.getSelection().setBaseAndExtent(ed.firstChild, 0, ed.firstChild, 2)");
    p.type_text("Z");
    assert_eq!(p.eval("ed.textContent"), "Z");
}

#[test]
fn shadow_tree_editor_in_mirrored_iframe_extends_selection_with_shift() {
    use common::{response, server};
    // Selections live per composed document: a shadow-tree editor inside an
    // in-heap mirrored iframe resolves its selection root to the iframe
    // document, so repeated Shift+Up/Down keep extending from the real anchor.
    let (base, _root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:320px;height:140px;border:0"></iframe>
            <script>
              const f = document.getElementById('f');
              f.srcdoc = '<!doctype html><body style="margin:0"><div id="host"></div>' +
                '<script>' +
                'const r = document.getElementById("host").attachShadow({mode:"open"});' +
                'const ed = document.createElement("div"); ed.id = "ed"; ed.setAttribute("contenteditable", "true");' +
                'ed.style.cssText = "width:300px;font-size:20px;line-height:24px;margin:0;padding:0";' +
                'ed.innerHTML = "aa<br>aaaaaaaaaa<br>aa"; r.appendChild(ed);' +
                '<\/script></body>';
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut p = Page::new_url(&base);
    let ready = "(() => { const d = document.getElementById('f').contentDocument; const h = d && d.getElementById('host'); return !!(h && h.shadowRoot && h.shadowRoot.getElementById('ed')); })()";
    let start = Instant::now();
    while p.eval(ready) != "true" {
        assert!(start.elapsed() < Duration::from_secs(8), "iframe srcdoc did not load");
        p.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    p.tick();
    // "line-of-anchor@offset -> line-of-focus@offset": a text node is identified
    // by its index among the editor's children (0 = line 1, 2 = line 2, 4 = line 3).
    let selection = "(() => { const w = document.getElementById('f').contentWindow, s = w.getSelection(); const ed = document.getElementById('f').contentDocument.getElementById('host').shadowRoot.getElementById('ed'); const line = (n) => n ? (n.nodeType === 3 ? 'text#' + Array.from(ed.childNodes).indexOf(n) : n.nodeName) : 'null'; return [line(s.anchorNode) + '@' + s.anchorOffset, line(s.focusNode) + '@' + s.focusOffset].join(' -> '); })()";
    let editor_line_point = |p: &mut Page, line: usize| -> (f32, f32) {
        let (fx, fy) = p.frame_point("f", 0.0, 0.0);
        let rect = |p: &mut Page, name: &str| -> f32 {
            p.eval(&format!(
                "document.getElementById('f').contentDocument.getElementById('host').shadowRoot.getElementById('ed').getBoundingClientRect().{name}"
            ))
            .parse()
            .unwrap()
        };
        let left = rect(p, "left");
        let top = rect(p, "top");
        let height = rect(p, "height");
        let line_height = height / 3.0;
        (fx + left + 2.0, fy + top + line_height * (line as f32 + 0.5))
    };
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };

    // From the start of line 1, Shift+Down extends to line 2, then to line 3
    // while the anchor stays on line 1.
    let (x, y) = editor_line_point(&mut p, 0);
    p.click(x, y);
    p.tick();
    assert_eq!(p.eval(selection), "text#0@0 -> text#0@0", "caret at the start of line 1");
    p.key(Key::Down, 40, shift, None);
    p.tick();
    assert_eq!(
        p.eval(selection),
        "text#0@0 -> text#2@0",
        "first Shift+Down must extend to line 2"
    );
    p.key(Key::Down, 40, shift, None);
    p.tick();
    assert_eq!(
        p.eval(selection),
        "text#0@0 -> text#4@0",
        "second Shift+Down must keep the line 1 anchor and reach line 3"
    );

    // From inside line 3, Shift+Up extends to line 2, then to line 1 while the
    // anchor stays on line 3.
    let (x, y) = editor_line_point(&mut p, 2);
    p.click(x + 18.0, y);
    p.tick();
    let caret = p.eval(selection);
    let mut parts = caret.split(" -> ");
    assert!(
        parts.next() == Some("text#4@2") && parts.next() == Some("text#4@2"),
        "caret at the end of line 3, got {caret}"
    );
    p.key(Key::Up, 38, shift, None);
    p.tick();
    assert_eq!(
        p.eval(selection),
        "text#4@2 -> text#2@2",
        "first Shift+Up must extend to line 2"
    );
    p.key(Key::Up, 38, shift, None);
    p.tick();
    assert_eq!(
        p.eval(selection),
        "text#4@2 -> text#0@2",
        "second Shift+Up must keep the line 3 anchor and reach line 1"
    );
}

#[test]
fn contenteditable_caret_is_painted_and_moves() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0;background:#fff">
        <div id="ed" contenteditable="true" style="width:300px;height:60px;font-size:24px;color:#112233;background:#fff">ab</div>
        <script></script></body>"#,
    );
    p.key(Key::Tab, 9, Modifiers::default(), None);
    assert_eq!(p.eval("document.activeElement.id"), "ed");
    p.app.render_and_present(&mut p.window);
    let vp = p.app.chrome_layout.webpage_viewport;
    let rect = {
        let tab = p.app.cur_tab();
        let id = tab.doc().unwrap().get_element_by_id("ed").unwrap();
        tab.layout.as_ref().unwrap().node_bounds[&id]
    };
    let scan = |p: &Page| -> Option<usize> {
        let w = p.app.painter.width as usize;
        let h = p.app.painter.height as usize;
        let left = (vp.x + rect.x).floor().max(0.0) as usize;
        let right = (vp.x + rect.x + rect.width).ceil().max(0.0) as usize;
        let top = (vp.y + rect.y).floor().max(0.0) as usize;
        let bottom = (vp.y + rect.y + rect.height).ceil().max(0.0) as usize;
        let mut found = None;
        for y in top..bottom.min(h) {
            for x in left..right.min(w) {
                if p.app.painter.pixels[y * w + x] & 0x00ff_ffff == 0x0011_2233 {
                    found = Some(x);
                }
            }
        }
        found
    };
    let x_start = scan(&p).expect("caret should be painted at the start of the editing host");
    p.key(Key::End, 35, Modifiers::default(), None);
    assert_eq!(p.eval("window.getSelection().anchorOffset"), "2");
    p.app.render_and_present(&mut p.window);
    let x_end = scan(&p).expect("caret should be painted at the new selection position");
    assert!(
        x_end > x_start,
        "caret should move right after End: {x_start} -> {x_end}"
    );
}

#[test]
fn contenteditable_caret_paints_with_text_transform_and_multibyte_text() {
    // Regression for the review critical: a fallback run window in the second
    // word used to slice through a UTF-8 character and panic in paint.
    // Checks both the computed caret geometry (offset/height) and that the
    // caret actually paints at that X, isolated by comparing the frame with
    // and without the caret (glyphs have the same color, so a plain pixel
    // scan could match a glyph stroke).
    struct CaretGeometry {
        caret: ferrum_layout::Rect,
        host: ferrum_layout::Rect,
        zoom: f32,
        scroll_x: f32,
        scroll_y: f32,
    }
    fn caret_geometry(p: &mut Page) -> Option<CaretGeometry> {
        let tab = p.app.cur_tab_mut();
        let layout = std::rc::Rc::clone(tab.layout.as_ref()?);
        let zoom = tab.zoom;
        let scroll_x = tab.scroll_x;
        let scroll_y = tab.scroll_y;
        let id = tab.doc()?.get_element_by_id("ed")?;
        let host = layout.node_bounds[&id];
        let caret =
            ferrum_js::content_editable::focused_caret_rect(tab.js.as_mut()?, &layout, zoom)?;
        Some(CaretGeometry {
            caret,
            host,
            zoom,
            scroll_x,
            scroll_y,
        })
    }
    // Paints the active tab twice (caret hidden/shown) on clean painters and
    // returns the changed pixels (x, y) — only the caret differs.
    fn caret_pixels(p: &mut Page, vp: ferrum_layout::Rect) -> Vec<(i32, i32)> {
        let w = p.app.painter.width.max(1);
        let h = p.app.painter.height.max(1);
        let mut without = ferrum_render::Painter::new(w, h);
        let mut with = ferrum_render::Painter::new(w, h);
        let active = p.app.active_tab;
        let app = &mut p.app;
        let (tabs, fonts) = (&mut app.tabs, &mut app.fonts);
        let tab = &mut tabs[active];
        tab.paint(&mut without, &mut *fonts, vp, false);
        tab.paint(&mut with, &mut *fonts, vp, true);
        let mut changed = Vec::new();
        for i in 0..without.pixels.len() {
            if without.pixels[i] != with.pixels[i] {
                changed.push((i as i32 % w as i32, i as i32 / w as i32));
            }
        }
        changed
    }
    // Longest vertical run of changed pixels in a narrow column around
    // `screen_x`, limited to the editing host's vertical span.
    fn caret_column_run(
        changed: &[(i32, i32)],
        screen_x: f32,
        top: f32,
        bottom: f32,
    ) -> (i32, usize) {
        let top = top.floor().max(0.0) as i32;
        let bottom = bottom.ceil().max(0.0) as i32;
        let cx = screen_x.round() as i32;
        let mut best = (cx, 0usize);
        for x in (cx - 2)..=(cx + 2) {
            let mut ys: Vec<i32> = changed
                .iter()
                .filter(|&&(px, py)| px == x && py >= top && py < bottom)
                .map(|&(_, py)| py)
                .collect();
            ys.sort_unstable();
            let mut run = 0usize;
            let mut max_run = 0usize;
            let mut prev: Option<i32> = None;
            for y in ys {
                if prev.is_some_and(|p| y == p + 1) {
                    run += 1;
                } else {
                    run = 1;
                }
                prev = Some(y);
                max_run = max_run.max(run);
            }
            if max_run > best.1 {
                best = (x, max_run);
            }
        }
        best
    }
    fn check_caret_painted(
        p: &mut Page,
        g: &CaretGeometry,
        vp: ferrum_layout::Rect,
        label: &str,
    ) {
        let screen_top = vp.y + g.host.y * g.zoom - g.scroll_y;
        let screen_bottom = screen_top + g.host.height * g.zoom;
        let screen_x = vp.x + g.caret.x * g.zoom - g.scroll_x;
        let changed = caret_pixels(p, vp);
        let (column, painted_run) =
            caret_column_run(&changed, screen_x, screen_top, screen_bottom);
        let expected_run = (g.caret.height * g.zoom * 0.85).floor().max(1.0) as usize;
        assert!(
            painted_run >= expected_run,
            "{label}: caret column at x={column} (sx={screen_x}) should span ~line height: \
             {painted_run}px < {expected_run}px (caret {:?})",
            g.caret
        );
    }

    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0;background:#fff">
        <div id="ed" contenteditable="true" style="width:420px;height:60px;font-size:24px;line-height:32px;color:#112233;background:#fff;text-transform:uppercase">привет мир</div>
        </body>"#,
    );
    p.eval("var ed = document.getElementById('ed'); ed.focus(); window.getSelection().collapse(ed.firstChild, 9)");
    let g_start = caret_geometry(&mut p).expect("caret geometry for uppercased Cyrillic text");
    assert!(g_start.caret.width > 0.0 && g_start.caret.height > 0.0);
    assert!(
        g_start.caret.x >= g_start.host.x - 1.0
            && g_start.caret.x <= g_start.host.x + g_start.host.width + 1.0,
        "caret {:?} outside host {:?}",
        g_start.caret,
        g_start.host
    );
    // Second word ("мир" at DOM offset 7) must map to the second word, not to
    // the first one: its start/end X must clear the first word end.
    p.eval("window.getSelection().collapse(ed.firstChild, 7)");
    let g_word2_start = caret_geometry(&mut p).expect("caret at second word start");
    p.eval("window.getSelection().collapse(ed.firstChild, 6)");
    let g_word1_end = caret_geometry(&mut p).expect("caret at first word end");
    assert!(
        g_word2_start.caret.x > g_word1_end.caret.x + 2.0,
        "second word start must sit right of the first word end: {} -> {}",
        g_word1_end.caret.x,
        g_word2_start.caret.x
    );
    assert!(
        g_start.caret.x > g_word2_start.caret.x + 2.0,
        "offset 9 must sit inside the second word: {} -> {}",
        g_word2_start.caret.x,
        g_start.caret.x
    );
    p.eval("window.getSelection().collapse(ed.firstChild, 9)");
    let vp = p.app.chrome_layout.webpage_viewport;
    check_caret_painted(&mut p, &g_start, vp, "uppercased Cyrillic start");

    p.key(Key::End, 35, Modifiers::default(), None);
    let g_end = caret_geometry(&mut p).expect("caret geometry at end of text");
    assert!(
        g_end.caret.x > g_start.caret.x + 1.0,
        "caret should move right after End: {} -> {}",
        g_start.caret.x,
        g_end.caret.x
    );
    check_caret_painted(&mut p, &g_end, vp, "uppercased Cyrillic end");

    // Lowercase, capitalize and emoji text must also lay out a caret without
    // panicking or mapping to a non-boundary offset.
    for (transform, text, offset, second_word_start) in [
        ("lowercase", "ПРИВЕТ МИР", 9, Some(7)),
        ("capitalize", "привет мир", 9, Some(7)),
        ("none", "😀 мир", 5, Some(3)),
    ] {
        let mut q = Page::new(&format!(
            r#"<!doctype html><body style="margin:0;background:#fff"><div id="ed" contenteditable="true" style="width:420px;height:60px;font-size:24px;line-height:32px;color:#112233;background:#fff;text-transform:{transform}">{text}</div></body>"#
        ));
        q.eval(&format!(
            "var ed = document.getElementById('ed'); ed.focus(); window.getSelection().collapse(ed.firstChild, {offset})"
        ));
        let g = caret_geometry(&mut q)
            .unwrap_or_else(|| panic!("caret geometry for text-transform:{transform}"));
        assert!(
            g.caret.x.is_finite() && g.caret.y.is_finite() && g.caret.height > 0.0,
            "invalid caret {transform}"
        );
        assert!(
            g.caret.x >= g.host.x - 1.0 && g.caret.x <= g.host.x + g.host.width + 1.0,
            "caret {:?} outside host {:?} for text-transform:{transform}",
            g.caret,
            g.host
        );
        if let Some(start) = second_word_start {
            q.eval(&format!(
                "window.getSelection().collapse(ed.firstChild, {start})"
            ));
            let gs = caret_geometry(&mut q).expect("second word start caret");
            assert!(
                g.caret.x > gs.caret.x + 2.0,
                "text-transform:{transform}: offset {offset} must map into the second word: {} vs {}",
                g.caret.x,
                gs.caret.x
            );
            // Restore the selection offset the caret geometry was computed
            // for before painting the caret.
            q.eval(&format!(
                "window.getSelection().collapse(ed.firstChild, {offset})"
            ));
        }
        let vp = q.app.chrome_layout.webpage_viewport;
        check_caret_painted(&mut q, &g, vp, &format!("text-transform:{transform}"));
    }
}

#[test]
fn contenteditable_bidi_override_caret_and_hit_test_round_trip() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0;background:#fff">
        <div id="ed" contenteditable="true" style="width:300px;height:40px;font-size:20px;line-height:28px;font-family:monospace;color:#112233;unicode-bidi:bidi-override;direction:rtl">abc</div>
        </body>"#,
    );
    p.eval("var ed = document.getElementById('ed'); ed.focus(); window.getSelection().collapse(ed.firstChild, 0)");
    let caret_x_at = |p: &mut Page, offset: usize| -> f32 {
        p.eval(&format!(
            "window.getSelection().collapse(ed.firstChild, {offset})"
        ));
        let tab = p.app.cur_tab_mut();
        let layout = std::rc::Rc::clone(tab.layout.as_ref().expect("layout"));
        let zoom = tab.zoom;
        let caret = ferrum_js::content_editable::focused_caret_rect(
            tab.js.as_mut().expect("js"),
            &layout,
            zoom,
        )
        .unwrap_or_else(|| panic!("override caret at {offset}"));
        caret.x
    };
    let xs: Vec<f32> = (0..=3).map(|o| caret_x_at(&mut p, o)).collect();
    // RTL override paints "cba": logical 0 sits at the right edge, logical 3
    // at the left edge, so X decreases with the logical offset.
    assert!(
        xs.iter().all(|x| x.is_finite()) && xs[0] > xs[1] && xs[1] > xs[2] && xs[2] > xs[3],
        "override caret X must decrease with logical offset: {xs:?}"
    );

    // Clicking near the left edge (visual start = logical end) and near the
    // right edge (visual end = logical start) round-trips through hit testing.
    let host_rect = {
        let tab = p.app.cur_tab();
        let id = tab.doc().unwrap().get_element_by_id("ed").unwrap();
        tab.layout.as_ref().unwrap().node_bounds[&id]
    };
    let vp = p.app.chrome_layout.webpage_viewport;
    p.click(vp.x + host_rect.x + 2.0, vp.y + host_rect.y + host_rect.height * 0.5);
    assert_eq!(
        p.eval("var s = window.getSelection(); s.anchorNode === ed.firstChild ? s.anchorOffset : -1"),
        "3",
        "clicking the visual left edge of an RTL override must place the caret at its logical end"
    );
    p.click(
        vp.x + host_rect.x + host_rect.width - 2.0,
        vp.y + host_rect.y + host_rect.height * 0.5,
    );
    assert_eq!(
        p.eval("var s = window.getSelection(); s.anchorNode === ed.firstChild ? s.anchorOffset : -1"),
        "0",
        "clicking the visual right edge of an RTL override must place the caret at its logical start"
    );
}

#[test]
fn contenteditable_up_down_preserves_goal_x_and_shift_selection() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:320px;height:140px;font:20px monospace;line-height:24px;margin:0">aa<br>aaaaaaaaaa<br>aa</div>
        </body>"#,
    );
    p.eval(
        "var ed = document.getElementById('ed'); ed.focus(); window.getSelection().collapse(ed.childNodes[2], 5)",
    );
    assert_eq!(
        p.eval("var s = window.getSelection(); (s.anchorNode === ed.childNodes[2]) + ':' + s.anchorOffset"),
        "true:5"
    );
    // Up clamps on the short first line, Down returns to the remembered X goal.
    p.key(Key::Up, 38, Modifiers::default(), None);
    assert_eq!(
        p.eval("var s = window.getSelection(); (s.anchorNode === ed.childNodes[0]) + ':' + s.anchorOffset"),
        "true:2"
    );
    p.key(Key::Down, 40, Modifiers::default(), None);
    assert_eq!(
        p.eval("var s = window.getSelection(); (s.anchorNode === ed.childNodes[2]) + ':' + s.anchorOffset"),
        "true:5"
    );
    p.key(Key::Down, 40, Modifiers::default(), None);
    assert_eq!(
        p.eval("var s = window.getSelection(); (s.anchorNode === ed.childNodes[4]) + ':' + s.anchorOffset"),
        "true:2"
    );
    p.key(Key::Up, 38, Modifiers::default(), None);
    assert_eq!(
        p.eval("var s = window.getSelection(); (s.anchorNode === ed.childNodes[2]) + ':' + s.anchorOffset"),
        "true:5"
    );

    // Shift+Up extends the selection while anchor stays put.
    p.eval("window.getSelection().collapse(ed.childNodes[2], 5)");
    p.key(
        Key::Up,
        38,
        Modifiers {
            shift: true,
            ..Default::default()
        },
        None,
    );
    assert_eq!(
        p.eval(
            "var s = window.getSelection(); [s.anchorNode === ed.childNodes[2], s.anchorOffset, s.focusNode === ed.childNodes[0], s.focusOffset, s.isCollapsed].join(':')"
        ),
        "true:5:true:2:false"
    );

    // Home/End and Shift+End keep working along with vertical navigation.
    p.eval("window.getSelection().collapse(ed.childNodes[2], 2)");
    p.key(
        Key::End,
        35,
        Modifiers {
            shift: true,
            ..Default::default()
        },
        None,
    );
    assert_eq!(
        p.eval(
            "var s = window.getSelection(); [s.anchorNode === ed.childNodes[2], s.anchorOffset, s.focusOffset, s.isCollapsed].join(':')"
        ),
        "true:2:10:false"
    );
    p.key(Key::Home, 36, Modifiers::default(), None);
    assert_eq!(p.eval("var s = window.getSelection(); (s.anchorNode === ed.childNodes[2]) + ':' + s.anchorOffset"), "true:0");
}

#[test]
fn contenteditable_enter_splits_blocks_and_shift_enter_inserts_break() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:360px;height:140px;font-size:16px"><div id="b1">abcd</div></div>
        <script>
            window.ev = [];
            var ed = document.getElementById('ed');
            ed.addEventListener('beforeinput', e => ev.push('b:' + e.inputType + ':' + e.data));
            ed.addEventListener('input', e => ev.push('i:' + e.inputType + ':' + e.data));
        </script></body>"#,
    );
    p.eval(
        "ed.focus(); window.getSelection().collapse(document.getElementById('b1').firstChild, 2)",
    );
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("ed.innerHTML"), "<div id=\"b1\">ab</div><div>cd</div>");
    assert_eq!(
        p.eval("var s = window.getSelection(); [s.anchorNode.data, s.anchorOffset, s.anchorNode.parentNode === ed.childNodes[1]].join(':')"),
        "cd:0:true"
    );
    assert_eq!(p.eval("ev.join('|')"), "b:insertParagraph:null|i:insertParagraph:null");

    // Up/Down also navigate between block children and keep the X goal.
    p.eval("window.getSelection().collapse(ed.childNodes[1].firstChild, 2)");
    p.key(Key::Up, 38, Modifiers::default(), None);
    assert_eq!(
        p.eval("var s = window.getSelection(); [s.anchorNode === ed.childNodes[0].firstChild, s.anchorOffset].join(':')"),
        "true:2"
    );
    p.key(Key::Down, 40, Modifiers::default(), None);
    assert_eq!(
        p.eval("var s = window.getSelection(); [s.anchorNode === ed.childNodes[1].firstChild, s.anchorOffset].join(':')"),
        "true:2"
    );

    // Shift+Enter stays an inline line break inside the current block.
    p.eval("ev.length = 0; window.getSelection().collapse(ed.childNodes[1].firstChild, 1)");
    p.key(
        Key::Enter,
        13,
        Modifiers {
            shift: true,
            ..Default::default()
        },
        None,
    );
    assert_eq!(p.eval("ed.innerHTML"), "<div id=\"b1\">ab</div><div>c<br>d</div>");
    assert_eq!(p.eval("ev.join('|')"), "b:insertLineBreak:null|i:insertLineBreak:null");

    // Enter at the end of a block appends a new empty block with a placeholder break.
    p.key(Key::End, 35, Modifiers::default(), None);
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("ed.childNodes.length"), "3");
    assert_eq!(
        p.eval("var n = ed.childNodes[2]; n.tagName + ':' + n.innerHTML"),
        "DIV:<br>"
    );
    assert_eq!(
        p.eval("var s = window.getSelection(); [s.anchorNode === ed.childNodes[2], s.anchorOffset].join(':')"),
        "true:0"
    );
    p.type_text("Z");
    assert_eq!(p.eval("ed.childNodes[2].innerHTML"), "Z<br>");
}

#[test]
fn contenteditable_delete_merges_adjacent_text_and_keeps_live_ranges() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:320px;height:60px;font-size:16px"></div>
        <script>
            window.ed = document.getElementById('ed');
            ed.focus();
            var a = document.createTextNode('ab');
            var b = document.createTextNode('cd');
            ed.append(a, b);
            window.a = a;
            window.b = b;
            window.r = document.createRange();
            r.setStart(b, 1);
            r.setEnd(b, 2);
            window.recs = [];
            window.mo = new MutationObserver(rs => rs.forEach(x => recs.push(x.type)));
            mo.observe(ed, {subtree: true, childList: true, characterData: true});
            window.getSelection().collapse(b, 0);
        </script></body>"#,
    );
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    p.eval("1");
    assert_eq!(p.eval("ed.textContent"), "acd");
    assert_eq!(p.eval("ed.childNodes.length"), "1");
    assert_eq!(p.eval("ed.firstChild === a"), "true");
    assert_eq!(
        p.eval("var s = window.getSelection(); [s.anchorNode === ed.firstChild, s.anchorOffset].join(':')"),
        "true:1"
    );
    // Live range that was inside the merged-away node follows its text data.
    assert_eq!(
        p.eval("var rr = r; [rr.startContainer === ed.firstChild, rr.startOffset, rr.endContainer === ed.firstChild, rr.endOffset, rr.toString()].join(':')"),
        "true:2:true:3:d"
    );
    let recs = p.eval("recs.join('|')");
    assert!(recs.contains("characterData"), "mutation records: {recs}");
    assert!(recs.contains("childList"), "mutation records: {recs}");

    // Forward Delete at the end of the first text node also normalizes siblings.
    p.eval(
        "ed.textContent = ''; var x = document.createTextNode('xy'); var y2 = document.createTextNode('z'); ed.append(x, y2); window.getSelection().collapse(x, 2)",
    );
    p.key(Key::Delete, 46, Modifiers::default(), None);
    assert_eq!(p.eval("ed.textContent"), "xy");
    assert_eq!(p.eval("ed.childNodes.length"), "1");
    assert_eq!(
        p.eval("var s = window.getSelection(); [s.anchorNode === ed.firstChild, s.anchorOffset].join(':')"),
        "true:2"
    );
}

#[test]
fn contenteditable_composition_events_and_commit_text() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:360px;height:80px;font-size:18px">X</div>
        <script>
            window.log = [];
            var ed = document.getElementById('ed');
            ed.addEventListener('compositionstart', e => log.push(['cs', e.data, e.isTrusted, e instanceof CompositionEvent, e.bubbles, e.cancelable].join(':')));
            ed.addEventListener('compositionupdate', e => log.push(['cu', e.data, e.isTrusted, e instanceof CompositionEvent, e.cancelable].join(':')));
            ed.addEventListener('compositionend', e => log.push(['ce', e.data, e.isTrusted, e instanceof CompositionEvent, e.cancelable].join(':')));
            ed.addEventListener('beforeinput', e => log.push(['b', e.inputType, e.data === null ? 'null' : e.data, e.isComposing, e.isTrusted, e instanceof InputEvent, e.cancelable].join(':')));
            ed.addEventListener('input', e => log.push(['i', e.inputType, e.data === null ? 'null' : e.data, e.isComposing, e.isTrusted, e.cancelable].join(':')));
        </script></body>"#,
    );
    // The CompositionEvent constructor and UIEvent inheritance are exposed.
    assert_eq!(
        p.eval("var ce = new CompositionEvent('compositionstart', {data: 'x', bubbles: true}); [ce.data, ce instanceof CompositionEvent, ce instanceof UIEvent, ce.bubbles, window.CompositionEvent === CompositionEvent].join(':')"),
        "x:true:true:true:true"
    );
    p.eval("ed.focus(); window.getSelection().collapse(ed.firstChild, 1)");
    p.tick();
    assert!(p.app.cur_tab_mut().composition_start(""));
    p.tick();
    assert!(p.app.cur_tab_mut().composition_update("に"));
    p.tick();
    assert_eq!(p.eval("ed.textContent"), "Xに");
    assert_eq!(
        p.eval("var s = window.getSelection(); [s.anchorNode.data, s.anchorOffset].join(':')"),
        "Xに:2"
    );
    assert!(p.app.cur_tab_mut().composition_update("日本"));
    p.tick();
    assert_eq!(p.eval("ed.textContent"), "X日本");
    assert_eq!(p.eval("window.getSelection().anchorOffset"), "3");
    assert!(p.app.cur_tab_mut().composition_end("日本!"));
    p.tick();
    assert_eq!(p.eval("ed.textContent"), "X日本!");
    assert_eq!(p.eval("window.getSelection().anchorOffset"), "4");
    assert_eq!(
        p.eval("log.join('|')"),
        [
            "cs::true:true:true:true",
            "b:insertCompositionText:に:true:true:true:false",
            "cu:に:true:true:false",
            "i:insertCompositionText:に:true:true:false",
            "b:insertCompositionText:日本:true:true:true:false",
            "cu:日本:true:true:false",
            "i:insertCompositionText:日本:true:true:false",
            "b:insertFromComposition:日本!:true:true:true:false",
            "i:insertFromComposition:日本!:true:true:false",
            "ce:日本!:true:true:false",
        ]
        .join("|")
    );
    let log = p.eval("log.join('|')");
    assert!(
        !log.contains("replaceCompositionText") && !log.contains("commitCompositionText"),
        "non-standard composition inputTypes leaked: {log}"
    );
}

#[test]
fn contenteditable_caret_paints_in_empty_line_and_moves_after_enter() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0;background:#fff">
        <div id="ed" contenteditable="true" style="width:300px;height:100px;font-size:24px;line-height:32px;color:#224466;background:#fff;padding:4px;margin:0"></div>
        </body>"#,
    );
    p.key(Key::Tab, 9, Modifiers::default(), None);
    assert_eq!(p.eval("document.activeElement.id"), "ed");
    p.app.render_and_present(&mut p.window);
    let rect = {
        let tab = p.app.cur_tab();
        let id = tab.doc().unwrap().get_element_by_id("ed").unwrap();
        tab.layout.as_ref().unwrap().node_bounds[&id]
    };
    let vp = p.app.chrome_layout.webpage_viewport;
    let scan = |p: &Page| -> Option<usize> {
        let w = p.app.painter.width as usize;
        let h = p.app.painter.height as usize;
        let left = (vp.x + rect.x).floor().max(0.0) as usize;
        let right = (vp.x + rect.x + rect.width).ceil().max(0.0) as usize;
        let top = (vp.y + rect.y).floor().max(0.0) as usize;
        let bottom = (vp.y + rect.y + rect.height).ceil().max(0.0) as usize;
        let mut rows = Vec::new();
        for y in top..bottom.min(h) {
            for x in left..right.min(w) {
                if p.app.painter.pixels[y * w + x] & 0x00ff_ffff == 0x0022_4466 {
                    rows.push(y);
                    break;
                }
            }
        }
        rows.first().copied()
    };
    let y0 = scan(&p).expect("caret must paint in an empty editing host");
    // Enter creates a fresh empty line; the caret is still painted and moves down.
    p.key(Key::Enter, 13, Modifiers::default(), None);
    p.app.render_and_present(&mut p.window);
    let y1 = scan(&p).expect("caret must paint on the empty line after Enter");
    assert!(y1 > y0, "caret should move to the new empty line: {y0} -> {y1}");
    assert_eq!(
        p.eval("var s = window.getSelection(); [s.anchorNode.nodeType, s.anchorOffset].join(':')"),
        "3:0"
    );
    p.type_text("A");
    assert_eq!(p.eval("document.getElementById('ed').textContent"), "A");
    p.app.render_and_present(&mut p.window);
    assert!(
        scan(&p).is_some(),
        "caret must stay painted after typing on the new line"
    );
}

#[test]
fn contenteditable_in_mirrored_iframe_focuses_and_edits_live_realm() {
    use common::{response, server};
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:320px;height:140px;border:0"></iframe>
            <script>
              const f = document.getElementById('f');
              f.srcdoc = '<!doctype html><body style="margin:0">' +
                '<div id="ed" contenteditable="true" style="width:300px;height:90px;font-size:20px;margin:0;padding:0">hello world</div>' +
                '<script>' +
                'window.log=[]; window.ed=document.getElementById("ed");' +
                'ed.addEventListener("focusin", () => log.push("focus"));' +
                'ed.addEventListener("beforeinput", e => log.push("b:" + e.inputType + ":" + e.data + ":" + e.isTrusted));' +
                'ed.addEventListener("input", e => log.push("i:" + e.inputType + ":" + e.data + ":" + e.isTrusted));' +
                'document.addEventListener("selectionchange", () => log.push("sel:" + window.getSelection().anchorOffset));' +
                'ed.addEventListener("compositionend", e => log.push("ce:" + e.data));' +
                '<\/script></body>';
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut p = Page::new_url(&base);
    let start = Instant::now();
    loop {
        assert!(start.elapsed() < Duration::from_secs(8), "iframe srcdoc did not load");
        if p.eval("!!(document.getElementById('f').contentDocument && document.getElementById('f').contentDocument.getElementById('ed'))") == "true" {
            break;
        }
        p.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    p.tick();

    let (x, y) = p.frame_point("f", 290.0, 20.0);
    p.click(x, y);
    p.tick();
    assert_eq!(
        p.eval(
            "(() => { const f=document.getElementById('f'), d=f.contentDocument, s=f.contentWindow.getSelection(); return [d.activeElement.id, s.anchorNode === d.getElementById('ed').firstChild, s.anchorOffset].join(':'); })()"
        ),
        "ed:true:11",
        "clicking inside mirrored contenteditable must focus it and place the live selection"
    );
    p.type_text("!");
    p.tick();
    assert_eq!(
        p.eval("document.getElementById('f').contentDocument.getElementById('ed').textContent"),
        "hello world!"
    );
    assert_eq!(
        p.eval("document.getElementById('f').contentWindow.getSelection().anchorOffset"),
        "12"
    );
    let log = p.eval("document.getElementById('f').contentWindow.log.join('|')");
    assert!(log.contains("focus"), "focusin missing: {log}");
    assert!(log.contains("b:insertText:!:true"), "beforeinput missing: {log}");
    assert!(log.contains("i:insertText:!:true"), "input missing: {log}");
    assert!(log.contains("sel:12"), "selectionchange missing: {log}");

    // Clicking near the start repositions the live caret inside the mirror.
    let (x0, y0) = p.frame_point("f", 2.0, 20.0);
    p.click(x0, y0);
    p.tick();
    assert_eq!(
        p.eval("document.getElementById('f').contentWindow.getSelection().anchorOffset"),
        "0"
    );
    p.type_text(">");
    p.tick();
    assert_eq!(
        p.eval("document.getElementById('f').contentDocument.getElementById('ed').textContent"),
        ">hello world!"
    );

    // Up/Down use the mirrored layout geometry instead of jumping to the
    // beginning/end of the editing host.
    p.eval(
        "(() => { const w=document.getElementById('f').contentWindow, d=w.document, ed=d.getElementById('ed'); ed.innerHTML='aa<br>aaaaaaaaaa<br>aa'; w.getSelection().collapse(ed.childNodes[2], 5); })()",
    );
    p.tick();
    p.key(Key::Up, 38, Modifiers::default(), None);
    p.tick();
    assert_eq!(
        p.eval("(() => { const s=document.getElementById('f').contentWindow.getSelection(); return [s.anchorNode === document.getElementById('f').contentDocument.getElementById('ed').childNodes[0], s.anchorOffset].join(':'); })()"),
        "true:2"
    );
    p.key(Key::Down, 40, Modifiers::default(), None);
    p.tick();
    assert_eq!(
        p.eval("(() => { const s=document.getElementById('f').contentWindow.getSelection(); return [s.anchorNode === document.getElementById('f').contentDocument.getElementById('ed').childNodes[2], s.anchorOffset].join(':'); })()"),
        "true:5"
    );

    // Up/Down in the mirrored realm reset an active composition; the later
    // Down restores the remembered X goal instead of collapsing it to zero.
    // The composition inserts one 'a' at offset 4, so the caret sits at offset
    // 5; Up must remember that post-insertion X goal for Down to return to 5.
    p.eval(
        "(() => { const w=document.getElementById('f').contentWindow, d=w.document, ed=d.getElementById('ed'); ed.innerHTML='aa<br>aaaaaaaaaa<br>aa'; w.getSelection().collapse(ed.childNodes[2], 4); w.log.length=0; })()",
    );
    p.tick();
    assert!(p.app.cur_tab_mut().composition_start(""));
    p.tick();
    assert!(p.app.cur_tab_mut().composition_update("a"));
    p.tick();
    assert_eq!(
        p.eval("document.getElementById('f').contentWindow.getSelection().anchorOffset"),
        "5"
    );
    p.key(Key::Up, 38, Modifiers::default(), None);
    p.tick();
    let mlog = p.eval("document.getElementById('f').contentWindow.log.join('|')");
    assert!(mlog.contains("ce:a"), "mirror Up must emit compositionend: {mlog}");
    assert!(!p.app.cur_tab_mut().composition_update("b"));
    p.key(Key::Down, 40, Modifiers::default(), None);
    p.tick();
    assert_eq!(
        p.eval("(() => { const s=document.getElementById('f').contentWindow.getSelection(); return [s.anchorNode === document.getElementById('f').contentDocument.getElementById('ed').childNodes[2], s.anchorOffset].join(':'); })()"),
        "true:5"
    );
    // Down from the short last line clamps at offset 2; a further Down/Up
    // round-trip still restores the original X goal (5) rather than the
    // clamped position, confirming goal_x was not overwritten by zero.
    p.key(Key::Down, 40, Modifiers::default(), None);
    p.tick();
    assert_eq!(
        p.eval("(() => { const s=document.getElementById('f').contentWindow.getSelection(); return [s.anchorNode === document.getElementById('f').contentDocument.getElementById('ed').childNodes[4], s.anchorOffset].join(':'); })()"),
        "true:2"
    );
    p.key(Key::Up, 38, Modifiers::default(), None);
    p.tick();
    assert_eq!(
        p.eval("(() => { const s=document.getElementById('f').contentWindow.getSelection(); return [s.anchorNode === document.getElementById('f').contentDocument.getElementById('ed').childNodes[2], s.anchorOffset].join(':'); })()"),
        "true:5"
    );
    drop(root_srv);
}

#[test]
fn contenteditable_pre_click_at_indented_line_start_places_caret_before_space() {
    let mut p = Page::new(
        "<!doctype html><body style=\"margin:0;background:#fff\">\
         <pre id=\"ed\" contenteditable=\"true\" style=\"width:300px;height:80px;font-size:20px;font-family:monospace;line-height:28px;margin:0;padding:0\">a\n b</pre>\
         </body>",
    );
    p.eval("var ed = document.getElementById('ed'); ed.focus(); window.getSelection().collapse(ed.firstChild, 2)");
    let caret_at = |p: &mut Page, offset: usize| -> ferrum_layout::Rect {
        p.eval(&format!(
            "window.getSelection().collapse(ed.firstChild, {offset})"
        ));
        let tab = p.app.cur_tab_mut();
        let layout = std::rc::Rc::clone(tab.layout.as_ref().expect("layout"));
        let zoom = tab.zoom;
        ferrum_js::content_editable::focused_caret_rect(tab.js.as_mut().expect("js"), &layout, zoom)
            .unwrap_or_else(|| panic!("caret at pre offset {offset}"))
    };
    let line_start = caret_at(&mut p, 2);
    let after_space = caret_at(&mut p, 3);
    let line_end = caret_at(&mut p, 4);
    assert!(
        (line_start.y - after_space.y).abs() < 0.01
            && (line_start.y - line_end.y).abs() < 0.01,
        "offsets 2..4 must share the indented line: {line_start:?} {after_space:?} {line_end:?}"
    );
    assert!(
        line_start.x < after_space.x - 1.0 && after_space.x < line_end.x - 1.0,
        "offset 2 must sit left of the indentation: {line_start:?} {after_space:?} {line_end:?}"
    );

    // Click near the start of the indented second line: the caret must land
    // at DOM offset 2 (before the leading space), not offset 3.
    let vp = p.app.chrome_layout.webpage_viewport;
    p.click(
        vp.x + line_start.x + 0.5,
        vp.y + line_start.y + line_start.height * 0.5,
    );
    assert_eq!(
        p.eval("var s = window.getSelection(); s.anchorNode === ed.firstChild ? s.anchorOffset : -1"),
        "2",
        "clicking the start of the indented line must place the caret before the leading space"
    );
    p.type_text("X");
    assert_eq!(
        p.eval("ed.textContent"),
        "a\nX b",
        "typing must insert at the line start, before the indentation"
    );
}

#[test]
fn contenteditable_enter_respects_block_types_and_list_exit() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:420px;height:220px;font-size:16px"></div>
        <script>window.ed = document.getElementById('ed');</script></body>"#,
    );

    // Headings and default blocks split into a default paragraph, not another heading.
    p.eval(
        "ed.innerHTML='<h1 id=h>abcd</h1>'; ed.focus(); window.getSelection().collapse(document.getElementById('h').firstChild,2)",
    );
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("ed.children.length"), "2");
    assert_eq!(p.eval("ed.children[0].tagName + ':' + ed.children[0].textContent"), "H1:ab");
    assert_eq!(p.eval("ed.children[1].tagName + ':' + ed.children[1].textContent"), "DIV:cd");
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode.data, s.anchorOffset, s.anchorNode.parentNode===ed.children[1]].join(':')"),
        "cd:0:true"
    );

    // Heading at the end appends an empty default paragraph.
    p.eval(
        "ed.innerHTML='<h2>title</h2>'; ed.focus(); window.getSelection().collapse(ed.firstChild.firstChild,5)",
    );
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("ed.children.length"), "2");
    assert_eq!(p.eval("ed.children[0].tagName + ':' + ed.children[0].textContent"), "H2:title");
    assert_eq!(
        p.eval("ed.children[1].tagName + ':' + ed.children[1].innerHTML"),
        "DIV:<br>"
    );
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode===ed.children[1], s.anchorOffset].join(':')"),
        "true:0"
    );

    // Table cells do not clone themselves or create new cells: line break inside.
    p.eval(
        "ed.innerHTML='<table><tbody><tr><td id=c>abcd</td><td>cd</td></tr></tbody></table>'; ed.focus(); window.getSelection().collapse(document.getElementById('c').firstChild,2)",
    );
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("ed.querySelectorAll('td').length"), "2");
    assert_eq!(p.eval("document.getElementById('c').innerHTML"), "ab<br>cd");
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode.data, s.anchorOffset].join(':')"),
        "cd:0"
    );

    // Captions and preformatted blocks are containers, not cloned paragraphs.
    p.eval(
        "ed.innerHTML='<table><caption id=cap>abcd</caption><tbody><tr><td>x</td></tr></tbody></table>'; ed.focus(); window.getSelection().collapse(document.getElementById('cap').firstChild,2)",
    );
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("ed.querySelectorAll('caption').length"), "1");
    assert_eq!(p.eval("ed.querySelectorAll('td').length"), "1");
    assert_eq!(p.eval("document.getElementById('cap').innerHTML"), "ab<br>cd");

    p.eval(
        "ed.innerHTML='<pre id=p>abcd</pre>'; ed.focus(); window.getSelection().collapse(document.getElementById('p').firstChild,2)",
    );
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("ed.querySelectorAll('pre').length"), "1");
    assert_eq!(p.eval("ed.children.length"), "1");
    assert_eq!(p.eval("document.getElementById('p').innerHTML"), "ab<br>cd");
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode.data, s.anchorOffset].join(':')"),
        "cd:0"
    );

    // Structural containers (tr/table) are never given a blind `<br>` child
    // and are not cloned; Enter is a no-op when the caret sits directly there.
    p.eval(
        "ed.innerHTML='<table><tbody><tr id=r><td>x</td></tr></tbody></table>'; ed.focus(); window.getSelection().collapse(document.getElementById('r'),0)",
    );
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("ed.querySelectorAll('table').length"), "1");
    assert_eq!(p.eval("ed.querySelectorAll('tr').length"), "1");
    assert_eq!(p.eval("document.getElementById('r').children.length"), "1");
    assert_eq!(p.eval("document.getElementById('r').children[0].tagName"), "TD");

    // Non-empty list items split into list items; empty list items exit the list.
    p.eval(
        "ed.innerHTML='<ul><li id=l>abcd</li></ul>'; ed.focus(); window.getSelection().collapse(document.getElementById('l').firstChild,2)",
    );
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("ed.querySelectorAll('li').length"), "2");
    assert_eq!(p.eval("ed.querySelector('li').textContent"), "ab");
    assert_eq!(p.eval("ed.querySelectorAll('li')[1].textContent"), "cd");
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode.data, s.anchorOffset].join(':')"),
        "cd:0"
    );

    // Empty middle item splits the list into two lists with a paragraph between.
    p.eval(
        "ed.innerHTML='<ul id=u><li id=a>a</li><li id=e><br></li><li id=b>b</li></ul>'; ed.focus(); window.getSelection().collapse(document.getElementById('e'),0)",
    );
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("ed.querySelectorAll('ul').length"), "2");
    assert_eq!(p.eval("ed.querySelectorAll('li').length"), "2");
    assert_eq!(p.eval("ed.children.length"), "3");
    assert_eq!(
        p.eval("ed.children[0].tagName + ':' + ed.children[0].querySelector('li').textContent + '|' + ed.children[1].tagName + '|' + ed.children[2].tagName + ':' + ed.children[2].querySelector('li').textContent"),
        "UL:a|DIV|UL:b"
    );
    assert_eq!(p.eval("ed.children[1].innerHTML"), "<br>");
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode===ed.children[1], s.anchorOffset].join(':')"),
        "true:0"
    );

    // Empty first item before remaining items: list keeps its place after the paragraph.
    p.eval(
        "ed.innerHTML='<ul id=u><li id=e><br></li><li id=b>b</li></ul>'; ed.focus(); window.getSelection().collapse(document.getElementById('e'),0)",
    );
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("ed.children.length"), "2");
    assert_eq!(
        p.eval("ed.children[0].tagName + ':' + ed.children[0].innerHTML + '|' + ed.children[1].tagName + ':' + ed.children[1].querySelector('li').textContent"),
        "DIV:<br>|UL:b"
    );
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode===ed.children[0], s.anchorOffset].join(':')"),
        "true:0"
    );

    p.eval(
        "ed.innerHTML='<ul id=u><li id=one>a</li><li id=two><br></li></ul>'; ed.focus(); window.getSelection().collapse(document.getElementById('two'),0)",
    );
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("ed.querySelectorAll('li').length"), "1");
    assert_eq!(p.eval("document.getElementById('one').textContent"), "a");
    assert_eq!(p.eval("ed.children.length"), "2");
    assert_eq!(
        p.eval("ed.children[0].tagName + ':' + ed.children[1].tagName"),
        "UL:DIV"
    );
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode===ed.children[1], s.anchorOffset].join(':')"),
        "true:0"
    );

    p.eval(
        "ed.innerHTML='<ul><li><br></li></ul>'; ed.focus(); window.getSelection().collapse(ed.querySelector('li'),0)",
    );
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("ed.querySelectorAll('ul').length"), "0");
    assert_eq!(p.eval("ed.children.length"), "1");
    assert_eq!(
        p.eval("ed.children[0].tagName + ':' + ed.children[0].innerHTML"),
        "DIV:<br>"
    );
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode===ed.children[0], s.anchorOffset].join(':')"),
        "true:0"
    );
}

#[test]
fn contenteditable_slotted_host_click_second_word_places_caret_at_offset_three() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0;background:#fff">
        <div id="host" style="width:320px;margin:0;padding:0"></div>
        <script>
            window.host = document.getElementById('host');
            window.ed = document.createElement('span');
            ed.id = 'ed';
            ed.setAttribute('contenteditable', 'true');
            ed.style.cssText = 'display:inline-block;font-size:20px;font-family:monospace;line-height:28px;white-space:pre';
            ed.textContent = 'ab cd';
            host.appendChild(ed);
            window.root = host.attachShadow({mode: 'open'});
            root.innerHTML = '<section style="display:block;width:300px;font-size:20px;font-family:monospace;line-height:28px"><slot></slot></section>';
            window.slot = root.querySelector('slot');
        </script>
        </body>"#,
    );
    // The light-DOM editor is distributed into the slot beneath a plain
    // block wrapper in the component's shadow tree.
    assert_eq!(
        p.eval("[ed.assignedSlot === slot, ed.isContentEditable].join(',')"),
        "true,true",
        "fixture must distribute the editor into the slot"
    );
    p.eval("ed.focus(); window.getSelection().collapse(ed.firstChild, 3)");
    let caret_word2 = {
        let tab = p.app.cur_tab_mut();
        let layout = std::rc::Rc::clone(tab.layout.as_ref().expect("layout"));
        let zoom = tab.zoom;
        ferrum_js::content_editable::focused_caret_rect(tab.js.as_mut().expect("js"), &layout, zoom)
            .expect("caret at the second word of the slotted editor")
    };
    let vp = p.app.chrome_layout.webpage_viewport;
    p.click(
        vp.x + caret_word2.x,
        vp.y + caret_word2.y + caret_word2.height * 0.5,
    );
    assert_eq!(
        p.eval("var s = window.getSelection(); s.anchorNode === ed.firstChild ? s.anchorOffset : -1"),
        "3",
        "clicking the second word of a slotted editor must place the caret at offset 3"
    );
    p.type_text("Z");
    assert_eq!(
        p.eval("ed.textContent"),
        "ab Zcd",
        "typing must insert at the clicked position inside the slotted editor"
    );
}

#[test]
fn contenteditable_slotted_light_editor_select_all_backspace_keeps_shadow_structure() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0;background:#fff">
        <div id="host" style="width:320px;margin:0;padding:0"></div>
        <script>
            window.host = document.getElementById('host');
            window.light = document.createElement('span');
            light.id = 'light';
            light.setAttribute('contenteditable', 'true');
            light.style.cssText = 'display:inline-block;font-size:20px;font-family:monospace;line-height:28px;white-space:pre';
            light.textContent = 'hello';
            host.appendChild(light);
            window.root = host.attachShadow({mode: 'open'});
            root.innerHTML = '<div contenteditable="true" style="display:block;width:300px;font-size:20px;font-family:monospace;line-height:28px"><slot></slot></div>';
            window.slot = root.querySelector('slot');
            window.shadowBefore = root.innerHTML;
        </script>
        </body>"#,
    );
    assert_eq!(
        p.eval("[light.assignedSlot === slot, light.isContentEditable, root.firstChild.contains(slot)].join(',')"),
        "true,true,true",
        "fixture must distribute the light editor into an editable shadow wrapper"
    );
    // Click inside the slotted light-DOM editor: the caret must stay in its
    // text, and the light editor must become the active/focused node.
    p.eval("light.focus(); window.getSelection().collapse(light.firstChild, 2)");
    let caret = {
        let tab = p.app.cur_tab_mut();
        let layout = std::rc::Rc::clone(tab.layout.as_ref().expect("layout"));
        let zoom = tab.zoom;
        ferrum_js::content_editable::focused_caret_rect(tab.js.as_mut().expect("js"), &layout, zoom)
            .expect("caret inside the slotted light editor")
    };
    let vp = p.app.chrome_layout.webpage_viewport;
    p.click(vp.x + caret.x, vp.y + caret.y + caret.height * 0.5);
    assert_eq!(p.eval("document.activeElement.id"), "light");
    assert_eq!(
        p.eval("var s = window.getSelection(); s.anchorNode === light.firstChild ? s.anchorOffset : -1"),
        "2",
        "clicking the slotted light editor must place the caret inside its text"
    );
    // Ctrl+A selects the light editor's own DOM children (its text), never the
    // shadow slot; Backspace then deletes only that text.
    p.key(Key::Char('a'), 65, Modifiers { ctrl: true, ..Default::default() }, None);
    assert_eq!(
        p.eval("var s = window.getSelection(); [s.anchorNode === light, s.anchorOffset, s.focusNode === light, s.focusOffset].join(':')"),
        "true:0:true:1",
        "Ctrl+A in the slotted light editor must select its real DOM children"
    );
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("light.textContent"), "");
    assert_eq!(
        p.eval("[slot.parentNode === root.firstChild, light.parentNode === host, document.activeElement.id].join(',')"),
        "true,true,light",
        "the light editor and its shadow wrapper/slot must stay in place"
    );
    assert_eq!(
        p.eval("root.innerHTML === shadowBefore"),
        "true",
        "select-all + Backspace must not modify the component's shadow tree"
    );
}

#[test]
fn contenteditable_block_backspace_delete_and_empty_block_removal() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:360px;height:120px;font-size:16px"></div>
        <script>window.ed = document.getElementById('ed');</script></body>"#,
    );

    // Backspace at the start of a block merges it into the previous block
    // instead of deleting a character from that neighbour.
    p.eval(
        "ed.innerHTML='<div id=a>ab</div><div id=b>cd</div>'; ed.focus(); window.getSelection().collapse(document.getElementById('b').firstChild,0)",
    );
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("ed.children.length"), "1");
    assert_eq!(p.eval("ed.children[0].id + ':' + ed.children[0].textContent"), "a:abcd");
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode===ed.children[0].firstChild, s.anchorOffset].join(':')"),
        "true:2"
    );

    // Forward Delete at the end of a block merges the next block.
    p.eval(
        "ed.innerHTML='<div id=a>ab</div><div id=b>cd</div>'; ed.focus(); window.getSelection().collapse(document.getElementById('a').firstChild,2)",
    );
    p.key(Key::Delete, 46, Modifiers::default(), None);
    assert_eq!(p.eval("ed.children.length"), "1");
    assert_eq!(p.eval("ed.children[0].id + ':' + ed.children[0].textContent"), "a:abcd");
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode===ed.children[0].firstChild, s.anchorOffset].join(':')"),
        "true:2"
    );

    // Backspace removes the empty block created by Enter at the end of a block.
    p.eval(
        "ed.innerHTML='<div id=a>ab</div>'; ed.focus(); window.getSelection().collapse(document.getElementById('a').firstChild,2)",
    );
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("ed.children.length"), "2");
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode===ed.children[1], s.anchorOffset].join(':')"),
        "true:0"
    );
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("ed.children.length"), "1");
    assert_eq!(p.eval("ed.children[0].id + ':' + ed.children[0].textContent"), "a:ab");
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode===ed.children[0].firstChild, s.anchorOffset].join(':')"),
        "true:2"
    );

    // Delete removes a following empty block without touching the previous one.
    p.eval(
        "ed.innerHTML='<div id=a>ab</div><div id=b><br></div>'; ed.focus(); window.getSelection().collapse(document.getElementById('a').firstChild,2)",
    );
    p.key(Key::Delete, 46, Modifiers::default(), None);
    assert_eq!(p.eval("ed.children.length"), "1");
    assert_eq!(p.eval("ed.children[0].id + ':' + ed.children[0].textContent"), "a:ab");

    // Repeated Enter creates empty lines; Backspace removes the latest one and
    // leaves the caret in the previous empty line at offset 0.
    p.eval(
        "ed.innerHTML='<div id=a>ab</div>'; ed.focus(); window.getSelection().collapse(document.getElementById('a').firstChild,2)",
    );
    p.key(Key::Enter, 13, Modifiers::default(), None);
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("ed.children.length"), "3");
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("ed.children.length"), "2");
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode===ed.children[1], s.anchorOffset].join(':')"),
        "true:0"
    );
    p.type_text("Z");
    assert_eq!(p.eval("ed.children[1].innerHTML"), "Z<br>");
}

#[test]
fn contenteditable_islands_void_elements_and_nbsp_spaces() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:360px;height:100px;font-size:16px"></div>
        <script>window.ed = document.getElementById('ed');</script></body>"#,
    );

    // A contenteditable=false island is deleted as one atomic unit.
    p.eval(
        "ed.innerHTML='<span contenteditable=false>island</span>after'; ed.focus(); window.getSelection().collapse(ed.lastChild,0)",
    );
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("ed.querySelectorAll('span').length"), "0");
    assert_eq!(p.eval("ed.textContent"), "after");
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode===ed.lastChild, s.anchorOffset].join(':')"),
        "true:0"
    );

    // Void/replaced elements (img/input) are deleted atomically by Delete and
    // adjacent text nodes around the caret merge locally.
    p.eval(
        "ed.innerHTML='a<img id=pic><input id=inp>b'; ed.focus(); window.getSelection().collapse(ed.firstChild,1)",
    );
    p.key(Key::Delete, 46, Modifiers::default(), None);
    assert_eq!(p.eval("ed.querySelectorAll('img').length"), "0");
    assert_eq!(p.eval("ed.querySelectorAll('input').length"), "1");
    assert_eq!(p.eval("ed.textContent"), "ab");
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode===ed.firstChild, s.anchorOffset].join(':')"),
        "true:1"
    );
    p.key(Key::Delete, 46, Modifiers::default(), None);
    assert_eq!(p.eval("ed.querySelectorAll('input').length"), "0");
    assert_eq!(p.eval("ed.childNodes.length"), "1");
    assert_eq!(p.eval("ed.firstChild.data"), "ab");
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode===ed.firstChild, s.anchorOffset].join(':')"),
        "true:1"
    );

    // Spaces that would collapse become U+00A0 at leading/trailing/double
    // positions; an interior single space stays U+0020.
    p.eval("ed.innerHTML='a'; ed.focus(); window.getSelection().collapse(ed.firstChild,1)");
    p.type_text(" ");
    assert_eq!(p.eval("ed.textContent"), "a\u{00A0}");
    p.type_text(" ");
    assert_eq!(p.eval("ed.textContent"), "a\u{00A0}\u{00A0}");
    p.eval("ed.innerHTML='ab'; ed.focus(); window.getSelection().collapse(ed.firstChild,1)");
    p.type_text(" ");
    assert_eq!(p.eval("ed.textContent"), "a b");
    p.eval("ed.innerHTML=''; ed.focus(); window.getSelection().collapse(ed,0)");
    p.type_text(" ");
    assert_eq!(p.eval("ed.textContent"), "\u{00A0}");
}

#[test]
fn contenteditable_local_normalization_preserves_anchors_and_unrelated_text() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:360px;height:100px;font-size:16px"></div>
        <script>window.ed = document.getElementById('ed');</script></body>"#,
    );

    // Normalize only the caret's parent: adjacent text nodes elsewhere in the
    // host are left untouched even during an edit inside a child block.
    p.eval(
        "ed.innerHTML=''; var a=document.createTextNode('one'), b=document.createTextNode('two'), d=document.createElement('div'); var t=document.createTextNode('xy'); d.appendChild(t); ed.append(a,b,d); window.a=a; window.b=b; window.t=t; ed.focus(); window.getSelection().collapse(t,1)",
    );
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("ed.childNodes.length"), "3");
    assert_eq!(p.eval("a.data + '|' + b.data + '|' + d.textContent"), "one|two|y");
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode===t, s.anchorOffset].join(':')"),
        "true:0"
    );

    // A foreign empty Text node (framework anchor) is never removed and blocks
    // merging across it; text nodes on the other side stay separate.
    p.eval(
        "ed.innerHTML=''; var a=document.createTextNode('ab'), anchor=document.createTextNode(''), c=document.createTextNode('cd'); ed.append(a,anchor,c); window.a=a; window.anchor=anchor; window.c=c; ed.focus(); window.getSelection().collapse(a,2)",
    );
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("a.data"), "a");
    assert_eq!(p.eval("ed.childNodes.length"), "3");
    assert_eq!(p.eval("ed.childNodes[1]===anchor && anchor.data===''"), "true");
    assert_eq!(p.eval("c.data"), "cd");
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode===a, s.anchorOffset].join(':')"),
        "true:1"
    );

    // Removing a Text node emptied by this edit moves live ranges off it.
    p.eval(
        "ed.innerHTML=''; var x=document.createTextNode('x'), y=document.createTextNode('y'); ed.append(x,y); window.x=x; window.y=y; window.r2=document.createRange(); r2.setStart(y,0); r2.setEnd(y,1); ed.focus(); window.getSelection().collapse(x,1)",
    );
    p.key(Key::Delete, 46, Modifiers::default(), None);
    assert_eq!(p.eval("ed.textContent"), "x");
    assert_eq!(p.eval("ed.childNodes.length"), "1");
    assert_eq!(
        p.eval("[r2.startContainer===x, r2.startOffset, r2.endContainer===x, r2.endOffset].join(':')"),
        "true:1:true:1"
    );
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode===x, s.anchorOffset].join(':')"),
        "true:1"
    );
}

#[test]
fn contenteditable_beforeinput_host_validation_and_tabindex_wrapper_focus() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="wrap" tabindex="0" style="width:360px;height:70px">
            <div id="ed" contenteditable="true" style="width:340px;height:60px;font-size:18px">hello</div>
        </div>
        <div id="emptyattr" contenteditable="" style="width:300px;height:40px;font-size:18px">x</div>
        <script>window.ed = document.getElementById('ed');</script></body>"#,
    );

    // Clicking editable content inside a tabindex wrapper focuses the editing
    // host (so a caret is placed), not the wrapper.
    p.click_node("ed", 0.9, 0.5);
    assert_eq!(p.eval("document.activeElement.id"), "ed");
    assert_eq!(p.eval("document.activeElement===document.getElementById('wrap')"), "false");
    p.type_text("!");
    assert_eq!(p.eval("ed.textContent"), "hello!");

    // Empty contenteditable attribute is true in JS and opens an editing host.
    assert_eq!(p.eval("document.getElementById('emptyattr').isContentEditable"), "true");
    p.eval(
        "var e=document.getElementById('emptyattr'); e.focus(); window.getSelection().collapse(e.firstChild,1)",
    );
    p.type_text("!");
    assert_eq!(p.eval("document.getElementById('emptyattr').textContent"), "x!");

    // A beforeinput listener that detaches the host or makes it non-editable
    // prevents the DOM edit and the input event.
    let mut v = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:300px;height:40px;font-size:16px">abc</div>
        <script>
            window.ed = document.getElementById('ed');
            window.ev = [];
            window.mode = 0;
            ed.addEventListener('beforeinput', e => {
                ev.push('b:' + e.inputType);
                if (mode === 1) ed.remove();
                else if (mode === 2) ed.setAttribute('contenteditable', 'false');
            });
            ed.addEventListener('input', e => ev.push('i:' + e.inputType));
        </script></body>"#,
    );
    v.eval("ed.focus(); window.getSelection().collapse(ed.firstChild,3); mode=1");
    v.type_text("x");
    assert_eq!(v.eval("ev.join('|')"), "b:insertText");
    assert_eq!(v.eval("ed.textContent"), "abc");

    v.eval(
        "document.body.appendChild(ed); ed.setAttribute('contenteditable', 'true'); ed.focus(); window.getSelection().collapse(ed.firstChild,3); ev.length=0; mode=2",
    );
    v.type_text("y");
    assert_eq!(v.eval("ev.join('|')"), "b:insertText");
    assert_eq!(v.eval("ed.textContent"), "abc");
}

#[test]
fn contenteditable_composition_cancel_repeat_reset_and_cancelable() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:360px;height:80px;font-size:18px">X</div>
        <button id="btn" style="width:60px;height:30px">B</button>
        <script>
            window.log = [];
            window.ed = document.getElementById('ed');
            ed.addEventListener('compositionstart', e => log.push('cs:' + e.data + ':' + e.cancelable));
            ed.addEventListener('compositionupdate', e => log.push('cu:' + e.data + ':' + e.cancelable));
            ed.addEventListener('compositionend', e => log.push('ce:' + e.data + ':' + e.cancelable));
            ed.addEventListener('beforeinput', e => {
                log.push('b:' + e.inputType + ':' + e.cancelable + ':' + e.isComposing);
                if (e.inputType === 'insertCompositionText' || e.inputType === 'insertFromComposition' || e.inputType === 'deleteCompositionText') {
                    e.preventDefault();
                }
            });
            ed.addEventListener('input', e => log.push('i:' + e.inputType + ':' + e.cancelable + ':' + e.isComposing));
        </script></body>"#,
    );

    p.eval("ed.focus(); window.getSelection().collapse(ed.firstChild,1); log.length=0");
    p.tick();
    assert!(p.app.cur_tab_mut().composition_start(""));
    p.tick();
    assert!(p.app.cur_tab_mut().composition_update("あ"));
    p.tick();
    // Composition input events are non-cancelable, so preventDefault has no effect.
    assert_eq!(p.eval("ed.textContent"), "Xあ");
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode.data, s.anchorOffset].join(':')"),
        "Xあ:2"
    );

    // A repeated compositionstart ends the previous session first.
    assert!(p.app.cur_tab_mut().composition_start(""));
    p.tick();
    let log = p.eval("log.join('|')");
    assert!(log.contains("cs::true"), "{log}");
    assert_eq!(log.matches("cs::true").count(), 2, "{log}");
    assert!(log.contains("cu:あ:false"), "{log}");
    assert!(log.contains("b:insertCompositionText:false:true"), "{log}");
    assert!(log.contains("i:insertCompositionText:false:true"), "{log}");
    assert!(log.contains("ce:あ:false"), "{log}");

    assert!(p.app.cur_tab_mut().composition_update("い"));
    p.tick();
    assert_eq!(p.eval("ed.textContent"), "Xあい");
    assert!(p.app.cur_tab_mut().composition_cancel());
    p.tick();
    assert_eq!(p.eval("ed.textContent"), "Xあ");
    let log = p.eval("log.join('|')");
    assert!(log.contains("b:deleteCompositionText:false:true"), "{log}");
    assert!(log.contains("i:deleteCompositionText:false:true"), "{log}");
    assert!(log.contains("ce::false"), "{log}");

    // Emptying the composition uses deleteCompositionText; ending it emits no
    // extra insert input event.
    p.eval(
        "ed.innerHTML='X'; ed.focus(); window.getSelection().collapse(ed.firstChild,1); log.length=0",
    );
    p.tick();
    assert!(p.app.cur_tab_mut().composition_start(""));
    p.tick();
    assert!(p.app.cur_tab_mut().composition_update("あ"));
    p.tick();
    assert!(p.app.cur_tab_mut().composition_update(""));
    p.tick();
    assert_eq!(p.eval("ed.textContent"), "X");
    let log = p.eval("log.join('|')");
    assert!(log.contains("b:deleteCompositionText:false:true"), "{log}");
    assert!(log.contains("i:deleteCompositionText:false:true"), "{log}");
    assert!(p.app.cur_tab_mut().composition_end(""));
    p.tick();
    assert_eq!(p.eval("ed.textContent"), "X");

    // Ordinary input clears the active composition state.
    p.eval(
        "ed.innerHTML='X'; ed.focus(); window.getSelection().collapse(ed.firstChild,1); log.length=0",
    );
    p.tick();
    assert!(p.app.cur_tab_mut().composition_start(""));
    p.tick();
    assert!(p.app.cur_tab_mut().composition_update("あ"));
    p.tick();
    p.type_text("z");
    assert_eq!(p.eval("ed.textContent"), "Xあz");
    assert!(!p.app.cur_tab_mut().composition_update("い"));
    p.tick();
    assert_eq!(p.eval("ed.textContent"), "Xあz");

    // Clicking within the same host (place_caret) clears the composition too.
    p.eval(
        "ed.innerHTML='X'; ed.focus(); window.getSelection().collapse(ed.firstChild,1); log.length=0",
    );
    p.tick();
    assert!(p.app.cur_tab_mut().composition_start(""));
    p.tick();
    assert!(p.app.cur_tab_mut().composition_update("あ"));
    p.tick();
    p.click_node("ed", 0.05, 0.5);
    p.tick();
    assert!(!p.app.cur_tab_mut().composition_update("い"));
    p.tick();
    assert_eq!(p.eval("ed.textContent"), "Xあ");

    // Blur clears the composition state.
    p.eval(
        "ed.innerHTML='X'; ed.focus(); window.getSelection().collapse(ed.firstChild,1); log.length=0",
    );
    p.tick();
    assert!(p.app.cur_tab_mut().composition_start(""));
    p.tick();
    assert!(p.app.cur_tab_mut().composition_update("か"));
    p.tick();
    p.eval("ed.blur()");
    p.tick();
    assert!(!p.app.cur_tab_mut().composition_update("き"));
    p.tick();
    assert_eq!(p.eval("ed.textContent"), "Xか");

    // Replacing the DOM node that holds the composition invalidates the state
    // instead of deleting unrelated text on the next update.
    p.eval(
        "ed.innerHTML='X'; ed.focus(); window.getSelection().collapse(ed.firstChild,1); log.length=0",
    );
    p.tick();
    assert!(p.app.cur_tab_mut().composition_start(""));
    p.tick();
    assert!(p.app.cur_tab_mut().composition_update("あ"));
    p.tick();
    p.eval("ed.innerHTML='<span id=foreign>keep</span>'; 1");
    p.tick();
    assert!(!p.app.cur_tab_mut().composition_update("い"));
    p.tick();
    assert_eq!(p.eval("ed.textContent"), "keep");
}

#[test]
fn contenteditable_enter_path_splits_inline_descendants() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:420px;height:220px;font-size:16px"></div>
        <script>window.ed = document.getElementById('ed');</script></body>"#,
    );

    // Text boundary before an inline sibling.
    p.eval(
        "ed.innerHTML='<p id=p>hello <b>world</b></p>'; ed.focus(); window.getSelection().collapse(document.getElementById('p').firstChild,6)",
    );
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("ed.children.length"), "2");
    assert_eq!(p.eval("ed.children[0].tagName + ':' + ed.children[0].innerHTML"), "P:hello ");
    assert_eq!(p.eval("ed.children[1].tagName + ':' + ed.children[1].innerHTML"), "P:<b>world</b>");

    // Caret strictly inside nested bold: split the text and clone inline wrapper.
    p.eval(
        "ed.innerHTML='<p id=p><b>abcd</b></p>'; ed.focus(); window.getSelection().collapse(document.querySelector('#p b').firstChild,2)",
    );
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("ed.children[0].innerHTML"), "<b>ab</b>");
    assert_eq!(p.eval("ed.children[1].tagName + ':' + ed.children[1].innerHTML"), "P:<b>cd</b>");
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode.data, s.anchorOffset, s.anchorNode.parentNode.tagName].join(':')"),
        "cd:0:B"
    );

    // Heading split keeps the heading on the left and uses a default div on the right.
    p.eval(
        "ed.innerHTML='<h1><b>ab</b></h1>'; ed.focus(); window.getSelection().collapse(document.querySelector('h1 b').firstChild,1)",
    );
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("ed.children[0].tagName + ':' + ed.children[0].innerHTML"), "H1:<b>a</b>");
    assert_eq!(p.eval("ed.children[1].tagName + ':' + ed.children[1].innerHTML"), "DIV:<b>b</b>");

    // Inline boundary before bold: following sibling moves to the new paragraph.
    p.eval(
        "ed.innerHTML='<p>a<b>b</b></p>'; ed.focus(); window.getSelection().collapse(ed.firstChild.firstChild,1)",
    );
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("ed.children[0].innerHTML"), "a");
    assert_eq!(p.eval("ed.children[1].innerHTML"), "<b>b</b>");
}

#[test]
fn contenteditable_enter_other_blocks_and_structural_noop() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:420px;height:220px;font-size:16px"></div>
        <script>window.ed = document.getElementById('ed');</script></body>"#,
    );

    // Chrome-like: other block wrappers keep their tag when split.
    p.eval(
        "ed.innerHTML='<blockquote id=bq>ab</blockquote>'; ed.focus(); window.getSelection().collapse(document.getElementById('bq').firstChild,1)",
    );
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("ed.children.length"), "2");
    assert_eq!(
        p.eval("ed.children[0].tagName + ':' + ed.children[0].textContent + '|' + ed.children[1].tagName + ':' + ed.children[1].textContent"),
        "BLOCKQUOTE:a|BLOCKQUOTE:b"
    );

    p.eval(
        "ed.innerHTML='<section id=s>ab</section>'; ed.focus(); window.getSelection().collapse(document.getElementById('s').firstChild,1)",
    );
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("ed.children[0].tagName + ':' + ed.children[1].tagName"), "SECTION:SECTION");

    p.eval(
        "ed.innerHTML='<figure id=f>ab</figure>'; ed.focus(); window.getSelection().collapse(document.getElementById('f').firstChild,1)",
    );
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("ed.children[0].tagName + ':' + ed.children[1].tagName"), "FIGURE:FIGURE");

    // dt/dd stay definition-list items inside dl (never become bare divs).
    p.eval(
        "ed.innerHTML='<dl><dt id=t>ab</dt><dd>entry</dd></dl>'; ed.focus(); window.getSelection().collapse(document.getElementById('t').firstChild,1)",
    );
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("ed.querySelectorAll('dl').length"), "1");
    assert_eq!(p.eval("ed.querySelectorAll('div').length"), "0");
    assert_eq!(p.eval("ed.querySelectorAll('dt').length"), "2");
    assert_eq!(p.eval("ed.querySelectorAll('dd').length"), "1");

    // Structural containers directly under the caret do not get invalid text/br children.
    p.eval(
        "ed.innerHTML='<ul id=u><li>a</li></ul>'; ed.focus(); window.getSelection().collapse(document.getElementById('u'),1)",
    );
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("document.getElementById('u').children.length"), "1");
    assert_eq!(p.eval("document.getElementById('u').children[0].tagName"), "LI");
}

#[test]
fn contenteditable_block_boundary_atoms_and_mixed_inline_blocks() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:420px;height:160px;font-size:16px"></div>
        <script>window.ed = document.getElementById('ed');</script></body>"#,
    );

    // Host-level inline text after a block: Backspace must not eat the previous block.
    p.eval(
        "ed.innerHTML='<div id=a>ab</div>cd'; ed.focus(); window.getSelection().collapse(ed.lastChild,0)",
    );
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("ed.querySelector('div').textContent"), "ab");
    assert_eq!(p.eval("ed.lastChild.data"), "cd");
    assert_eq!(p.eval("ed.lastChild === ed.childNodes[1]"), "true");

    // Backspace at a block start with an inline atomic sibling deletes the atom.
    p.eval(
        "ed.innerHTML='<img id=pic><div id=b>cd</div>'; ed.focus(); window.getSelection().collapse(document.getElementById('b').firstChild,0)",
    );
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("ed.querySelectorAll('img').length"), "0");
    assert_eq!(p.eval("document.getElementById('b').textContent"), "cd");

    // Delete at block end with an inline input sibling deletes that boundary leaf.
    p.eval(
        "ed.innerHTML='<div id=a>ab</div><input id=inp>'; ed.focus(); window.getSelection().collapse(document.getElementById('a').firstChild,2)",
    );
    p.key(Key::Delete, 46, Modifiers::default(), None);
    assert_eq!(p.eval("ed.querySelectorAll('input').length"), "0");
    assert_eq!(p.eval("document.getElementById('a').textContent"), "ab");

    p.eval(
        "ed.innerHTML='<div id=a>ab</div><br><div id=b>cd</div>'; ed.focus(); window.getSelection().collapse(document.getElementById('b').firstChild,0)",
    );
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("ed.querySelectorAll('br').length"), "0");
    assert_eq!(p.eval("document.getElementById('b').textContent"), "cd");

    p.eval(
        "ed.innerHTML='<div id=a>ab</div><span contenteditable=false>island</span><div id=b>cd</div>'; ed.focus(); window.getSelection().collapse(document.getElementById('b').firstChild,0)",
    );
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("ed.querySelectorAll('span').length"), "0");
    assert_eq!(p.eval("document.getElementById('a').textContent"), "ab");
    assert_eq!(p.eval("document.getElementById('b').textContent"), "cd");

    // Delete at end of a block followed by inline host text does not cross into the block.
    p.eval(
        "ed.innerHTML='<div id=a>ab</div>cd'; ed.focus(); window.getSelection().collapse(document.getElementById('a').firstChild,2)",
    );
    p.key(Key::Delete, 46, Modifiers::default(), None);
    assert_eq!(p.eval("document.getElementById('a').textContent"), "ab");
    assert_eq!(p.eval("ed.lastChild.data"), "cd");
}

#[test]
fn contenteditable_nbsp_rebalances_when_typing_continues() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:360px;height:100px;font-size:16px"></div>
        <script>window.ed = document.getElementById('ed');</script></body>"#,
    );

    // Typing left-to-right: temporary trailing NBSP becomes a normal interior
    // space once the next non-space character follows.
    p.eval("ed.innerHTML=''; ed.focus(); window.getSelection().collapse(ed,0)");
    p.type_text("a ");
    assert_eq!(p.eval("ed.textContent"), "a\u{00A0}");
    p.type_text("b");
    assert_eq!(p.eval("ed.textContent"), "a b");
    assert_eq!(p.eval("ed.firstChild.data.charCodeAt(1)"), "32");

    // Two spaces stay two NBSPs so the collapse does not lose the second space.
    p.eval("ed.innerHTML=''; ed.focus(); window.getSelection().collapse(ed,0)");
    p.type_text("a  b");
    assert_eq!(p.eval("ed.textContent"), "a\u{00A0}\u{00A0}b");

    // Leading/trailing single spaces remain NBSP at line boundaries.
    p.eval("ed.innerHTML=''; ed.focus(); window.getSelection().collapse(ed,0)");
    p.type_text(" a");
    assert_eq!(p.eval("ed.textContent"), "\u{00A0}a");
    p.eval("ed.innerHTML=''; ed.focus(); window.getSelection().collapse(ed,0)");
    p.type_text("a ");
    assert_eq!(p.eval("ed.textContent"), "a\u{00A0}");
}

#[test]
fn contenteditable_exec_command_insert_paragraph_parity() {
    let html = r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:420px;height:200px;font-size:16px"></div>
        <script>window.ed = document.getElementById('ed');</script></body>"#;
    let mut native = Page::new(html);
    let mut exec = Page::new(html);

    let cases = [
        ("<p><b>abcd</b></p>", "document.querySelector('p b').firstChild", 2),
        ("<h1>abcd</h1>", "document.querySelector('h1').firstChild", 2),
        ("<ul><li>abcd</li></ul>", "document.querySelector('li').firstChild", 2),
        ("<table><tbody><tr><td>abcd</td><td>e</td></tr></tbody></table>", "document.querySelector('td').firstChild", 2),
    ];
    for (markup, node_expr, offset) in cases {
        let setup = format!(
            "ed.innerHTML='{markup}'; ed.focus(); var n={node_expr}; window.getSelection().collapse(n,{offset});"
        );
        native.eval(&setup);
        exec.eval(&setup);
        native.key(Key::Enter, 13, Modifiers::default(), None);
        let ok = exec.eval("document.execCommand('insertParagraph')");
        assert_eq!(ok, "true", "execCommand failed for {markup}");
        native.tick();
        exec.tick();
        assert_eq!(
            exec.eval("ed.innerHTML"),
            native.eval("ed.innerHTML"),
            "DOM mismatch for {markup}"
        );
        assert_eq!(
            exec.eval("var s=window.getSelection(); [s.anchorNode.nodeName, s.anchorOffset].join(':')"),
            native.eval("var s=window.getSelection(); [s.anchorNode.nodeName, s.anchorOffset].join(':')"),
            "selection mismatch for {markup}"
        );
    }

    // execCommand insertText shares NBSP rebalancing/local normalization.
    let mut n2 = Page::new(html);
    let mut e2 = Page::new(html);
    n2.eval("ed.innerHTML=''; ed.focus(); window.getSelection().collapse(ed,0)");
    e2.eval("ed.innerHTML=''; ed.focus(); window.getSelection().collapse(ed,0)");
    n2.type_text("a b");
    e2.eval("document.execCommand('insertText', false, 'a b')");
    assert_eq!(e2.eval("ed.textContent"), n2.eval("ed.textContent"));
    assert_eq!(e2.eval("ed.textContent"), "a b");
}

#[test]
fn contenteditable_empty_text_anchors_and_island_normalization() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:360px;height:120px;font-size:16px"></div>
        <script>window.ed = document.getElementById('ed');</script></body>"#,
    );

    // Focus/caret never selects an empty Text anchor as first/last text.
    p.eval(
        "ed.innerHTML=''; var anchor=document.createTextNode(''); var t=document.createTextNode('hello'); ed.append(anchor,t); window.anchor=anchor; window.t=t; ed.focus()",
    );
    p.eval("ed.focus()");
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode===t, s.anchorOffset].join(':')"),
        "true:0"
    );
    p.type_text("X");
    assert_eq!(p.eval("t.data"), "Xhello");
    assert_eq!(p.eval("anchor.data"), "");
    assert_eq!(p.eval("ed.childNodes.length"), "2");

    // Caret explicitly inside an empty anchor, type then delete: the foreign
    // anchor stays intact and the inserted character is removed.
    p.eval(
        "ed.innerHTML=''; var anchor=document.createTextNode(''); ed.append(anchor); window.anchor=anchor; ed.focus(); window.getSelection().collapse(anchor,0)",
    );
    p.type_text("a");
    assert_eq!(p.eval("ed.textContent"), "a");
    assert_eq!(p.eval("anchor.parentNode===ed && anchor.data===''"), "true");
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("ed.textContent"), "");
    assert_eq!(p.eval("anchor.parentNode===ed && anchor.data===''"), "true");
    assert_eq!(p.eval("ed.childNodes.length"), "1");

    // Backspace after a non-editable island turns an element-point caret into
    // the boundary between the two surrounding editable texts, which merge.
    p.eval(
        "ed.innerHTML='a<span contenteditable=false>x</span>b'; ed.focus(); window.getSelection().collapse(ed,2)",
    );
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("ed.textContent"), "ab");
    assert_eq!(p.eval("ed.querySelectorAll('span').length"), "0");
    assert_eq!(p.eval("ed.childNodes.length"), "1");
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode===ed.firstChild, s.anchorOffset].join(':')"),
        "true:1"
    );

    // Foreign empty Text anchors survive edits and are never merged across.
    p.eval(
        "ed.innerHTML=''; var a=document.createTextNode('ab'), anchor=document.createTextNode(''), c=document.createTextNode('cd'); ed.append(a,anchor,c); window.anchor=anchor; window.c=c; ed.focus(); window.getSelection().collapse(a,2)",
    );
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("ed.childNodes.length"), "3");
    assert_eq!(p.eval("anchor.data==='' && anchor.parentNode===ed"), "true");
    assert_eq!(p.eval("ed.firstChild.data + '|' + ed.lastChild.data"), "a|cd");
}

#[test]
fn contenteditable_focus_island_inside_tabindex_wrapper_and_plaintext_enter() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="wrap" tabindex="0" style="width:380px;height:80px">
            <div id="ed" contenteditable="true" style="width:360px;height:70px;font-size:18px">a<span id="island" contenteditable="false" style="display:inline-block;width:80px;height:30px">X</span>b</div>
        </div>
        <script>window.ed = document.getElementById('ed');</script></body>"#,
    );

    // A contenteditable=false island inside a host inside a tabindex wrapper
    // focuses the outer editing host, not the wrapper.
    p.click_node("island", 0.5, 0.5);
    assert_eq!(p.eval("document.activeElement.id"), "ed");
    assert_eq!(p.eval("document.activeElement===document.getElementById('wrap')"), "false");
    assert_eq!(p.eval("document.getElementById('island').isContentEditable"), "false");

    // plaintext-only Enter still reports insertParagraph (not insertLineBreak).
    let mut q = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="plaintext-only" style="width:300px;height:40px;font-size:16px"></div>
        <script>
            window.ed = document.getElementById('ed');
            window.types = [];
            ed.addEventListener('beforeinput', e => types.push(e.inputType));
            ed.addEventListener('input', e => types.push(e.inputType));
        </script></body>"#,
    );
    q.eval("ed.focus(); ed.textContent='ac'; window.getSelection().collapse(ed.firstChild,1)");
    q.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(q.eval("types.join('|')"), "insertParagraph|insertParagraph");
    assert_eq!(q.eval("ed.innerHTML"), "a<br>c");
}

#[test]
fn contenteditable_enter_split_preserves_live_range() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:420px;height:200px;font-size:16px"></div>
        <script>window.ed = document.getElementById('ed');</script></body>"#,
    );

    // Heading split with nested bold and live Range after split offset.
    p.eval(
        "ed.innerHTML='<p id=p><b>abcd</b></p>'; ed.focus(); var t=document.querySelector('#p b').firstChild; window.r=document.createRange(); r.setStart(t,3); r.setEnd(t,4); window.getSelection().collapse(t,2)",
    );
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("ed.children[0].innerHTML"), "<b>ab</b>");
    assert_eq!(p.eval("ed.children[1].innerHTML"), "<b>cd</b>");
    assert_eq!(
        p.eval("var rt=r; [rt.startContainer === ed.children[1].querySelector('b').firstChild, rt.startOffset, rt.endOffset, rt.toString()].join(':')"),
        "true:1:2:d"
    );
}

#[test]
fn contenteditable_composition_selection_cancel_start_and_stale_handlers() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:360px;height:100px;font-size:18px">abcd</div>
        <script>
            window.ed = document.getElementById('ed');
            window.log = [];
            window.cancelStart = false;
            window.redirectSelection = false;
            window.mutateBeforeInput = false;
            ed.addEventListener('compositionstart', e => {
                log.push('cs:' + e.data + ':' + e.cancelable);
                if (cancelStart) e.preventDefault();
            });
            ed.addEventListener('compositionupdate', e => log.push('cu:' + e.data + ':' + e.cancelable));
            ed.addEventListener('compositionend', e => log.push('ce:' + e.data + ':' + e.cancelable));
            ed.addEventListener('beforeinput', e => {
                log.push('b:' + e.inputType + ':' + e.cancelable + ':' + e.isComposing);
                if (e.inputType === 'insertCompositionText' && redirectSelection) {
                    window.getSelection().collapse(ed.firstChild, 0);
                }
                if (e.inputType === 'insertCompositionText' && mutateBeforeInput) {
                    mutateBeforeInput = false;
                    ed.firstChild.data = 'Xい';
                }
            });
            ed.addEventListener('input', e => log.push('i:' + e.inputType + ':' + e.cancelable + ':' + e.isComposing));
        </script></body>"#,
    );

    // Selection at composition start is replaced by the first update (end is preserved).
    p.eval("ed.focus(); var t=ed.firstChild; window.getSelection().setBaseAndExtent(t,1,t,3); log.length=0");
    p.tick();
    assert!(p.app.cur_tab_mut().composition_start(""));
    p.tick();
    assert!(p.app.cur_tab_mut().composition_update("あ"));
    p.tick();
    assert_eq!(p.eval("ed.textContent"), "aあd");
    assert_eq!(p.eval("window.getSelection().anchorOffset"), "2");
    assert!(p.app.cur_tab_mut().composition_cancel());
    p.tick();
    assert_eq!(p.eval("ed.textContent"), "ad");

    // beforeinput changing selection only: the recorded composition range is used.
    p.eval("ed.innerHTML='abcd'; ed.focus(); window.getSelection().collapse(ed.firstChild,2); window.redirectSelection=true; log.length=0");
    p.tick();
    assert!(p.app.cur_tab_mut().composition_start(""));
    p.tick();
    assert!(p.app.cur_tab_mut().composition_update("あ"));
    p.tick();
    p.eval("redirectSelection=false");
    assert_eq!(p.eval("ed.textContent"), "abあcd");
    assert!(p.app.cur_tab_mut().composition_cancel());
    p.tick();
    assert_eq!(p.eval("ed.textContent"), "abcd");

    // compositionstart preventDefault does not start a session and emits no compositionend.
    p.eval("ed.innerHTML='X'; ed.focus(); window.getSelection().collapse(ed.firstChild,1); cancelStart=true; log.length=0");
    p.tick();
    assert!(!p.app.cur_tab_mut().composition_start(""));
    p.tick();
    let log = p.eval("log.join('|')");
    assert!(log.contains("cs::true"), "{log}");
    assert!(!log.contains("ce:"), "{log}");
    assert!(!p.app.cur_tab_mut().composition_update("あ"));
    assert_eq!(p.eval("ed.textContent"), "X");
    p.eval("cancelStart=false");

    // Stale DOM changed in beforeinput: update returns false, emits compositionend,
    // and does not delete/replace the foreign text.
    p.eval("ed.innerHTML='X'; ed.focus(); window.getSelection().collapse(ed.firstChild,1); log.length=0");
    p.tick();
    assert!(p.app.cur_tab_mut().composition_start(""));
    p.tick();
    assert!(p.app.cur_tab_mut().composition_update("あ"));
    p.tick();
    assert_eq!(p.eval("ed.textContent"), "Xあ");
    p.eval("mutateBeforeInput=true");
    assert!(!p.app.cur_tab_mut().composition_update("う"));
    p.tick();
    assert_eq!(p.eval("ed.textContent"), "Xい");
    let log = p.eval("log.join('|')");
    assert!(log.contains("ce:あ:false"), "{log}");

    // Blur reset emits compositionend via the unified completion helper.
    p.eval("ed.innerHTML='X'; ed.focus(); window.getSelection().collapse(ed.firstChild,1); log.length=0");
    p.tick();
    assert!(p.app.cur_tab_mut().composition_start(""));
    p.tick();
    assert!(p.app.cur_tab_mut().composition_update("か"));
    p.tick();
    p.eval("ed.blur()");
    p.tick();
    let log = p.eval("log.join('|')");
    assert!(log.contains("ce:か:false"), "{log}");
    assert!(!p.app.cur_tab_mut().composition_update("き"));
}

#[test]
fn contenteditable_up_down_resets_composition() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:320px;height:120px;font-size:18px;line-height:24px"><div id=a>aaa</div><div id=b>bbb</div></div>
        <script>
            window.ed = document.getElementById('ed');
            window.log = [];
            ed.addEventListener('compositionend', e => log.push('ce:' + e.data));
        </script></body>"#,
    );
    p.eval("ed.focus(); window.getSelection().collapse(document.getElementById('a').firstChild,1); log.length=0");
    p.tick();
    assert!(p.app.cur_tab_mut().composition_start(""));
    p.tick();
    assert!(p.app.cur_tab_mut().composition_update("あ"));
    p.tick();
    p.key(Key::Down, 40, Modifiers::default(), None);
    p.tick();
    assert!(p.eval("log.join('|')").contains("ce:あ"));
    assert!(!p.app.cur_tab_mut().composition_update("い"));
}

#[test]
fn contenteditable_list_merge_and_non_merge_and_empty_blocks() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:420px;height:180px;font-size:16px"></div>
        <script>window.ed = document.getElementById('ed');</script></body>"#,
    );

    // Adjacent li items merge within one list (documented behavior).
    p.eval(
        "ed.innerHTML='<ul><li id=a>ab</li><li id=b>cd</li></ul>'; ed.focus(); window.getSelection().collapse(document.getElementById('b').firstChild,0)",
    );
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("ed.querySelectorAll('li').length"), "1");
    assert_eq!(p.eval("ed.querySelector('li').textContent"), "abcd");
    assert_eq!(p.eval("window.getSelection().anchorOffset"), "2");

    // Separate lists and table cells/definition items do not merge.
    p.eval(
        "ed.innerHTML='<ul><li id=a>ab</li></ul><ul><li id=b>cd</li></ul>'; ed.focus(); window.getSelection().collapse(document.getElementById('b').firstChild,0)",
    );
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("ed.querySelectorAll('ul').length"), "2");
    assert_eq!(p.eval("document.getElementById('a').textContent + document.getElementById('b').textContent"), "abcd");

    p.eval(
        "ed.innerHTML='<table><tbody><tr><td id=a>ab</td><td id=b>cd</td></tr></tbody></table>'; ed.focus(); window.getSelection().collapse(document.getElementById('b').firstChild,0)",
    );
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("ed.querySelectorAll('td').length"), "2");
    assert_eq!(p.eval("document.getElementById('a').textContent + document.getElementById('b').textContent"), "abcd");

    p.eval(
        "ed.innerHTML='<dl><dt id=a>ab</dt><dt id=b>cd</dt></dl>'; ed.focus(); window.getSelection().collapse(document.getElementById('b').firstChild,0)",
    );
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("ed.querySelectorAll('dt').length"), "2");
    assert_eq!(p.eval("document.getElementById('a').textContent + document.getElementById('b').textContent"), "abcd");

    // A previous block that only holds an invisible script subtree is empty.
    p.eval(
        "ed.innerHTML='<div id=a><script></script></div><div id=b>cd</div>'; ed.focus(); window.getSelection().collapse(document.getElementById('b').firstChild,0)",
    );
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("ed.children.length"), "1");
    assert_eq!(p.eval("ed.children[0].id + ':' + ed.children[0].textContent"), "b:cd");

    // Two placeholder breaks mean a real blank line: previous block is not empty.
    p.eval(
        "ed.innerHTML='<div id=a><br><br></div><div id=b>cd</div>'; ed.focus(); window.getSelection().collapse(document.getElementById('b').firstChild,0)",
    );
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("ed.children.length"), "1");
    assert_eq!(p.eval("ed.children[0].id"), "a");
    assert_eq!(p.eval("ed.children[0].querySelectorAll('br').length"), "2");
    assert_eq!(p.eval("ed.children[0].textContent"), "cd");
}

#[test]
fn contenteditable_regressions_shift_enter_nbsp_range_and_floor() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:420px;height:180px;font-size:16px"></div>
        <script>window.ed = document.getElementById('ed');</script></body>"#,
    );

    // Shift+Enter at the end of text before an inline element must place the
    // caret/placeholder directly after <br>, not at the end of the parent.
    p.eval(
        "ed.innerHTML='<p id=p>a<b>b</b></p>'; ed.focus(); window.getSelection().collapse(document.getElementById('p').firstChild,1)",
    );
    p.key(
        Key::Enter,
        13,
        Modifiers { shift: true, ..Default::default() },
        None,
    );
    assert_eq!(p.eval("document.getElementById('p').innerHTML"), "a<br><b>b</b>");
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode.parentNode===document.getElementById('p'), s.anchorOffset].join(':')"),
        "true:0"
    );
    p.type_text("X");
    assert_eq!(p.eval("document.getElementById('p').innerHTML"), "a<br>X<b>b</b>");
    assert!(p.eval("var s=window.getSelection(); s.anchorNode.textContent").starts_with("X"));

    // Element-point caret between text and inline element.
    p.eval(
        "ed.innerHTML='<p id=p>a<b>b</b></p>'; ed.focus(); window.getSelection().collapse(document.getElementById('p'),1)",
    );
    p.key(
        Key::Enter,
        13,
        Modifiers { shift: true, ..Default::default() },
        None,
    );
    assert_eq!(p.eval("document.getElementById('p').innerHTML"), "a<br><b>b</b>");
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode.parentNode===document.getElementById('p'), s.anchorOffset].join(':')"),
        "true:0"
    );
    p.type_text("Y");
    assert_eq!(p.eval("document.getElementById('p').innerHTML"), "a<br>Y<b>b</b>");

    // NBSP-only block is visible content: Backspace merges the next block into
    // it instead of treating it as an empty block and discarding the NBSP.
    p.eval(
        "ed.innerHTML='<div id=a>&nbsp;</div><div id=b>cd</div>'; ed.focus(); window.getSelection().collapse(document.getElementById('b').firstChild,0)",
    );
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("ed.children.length"), "1");
    assert_eq!(p.eval("document.getElementById('a').textContent.charCodeAt(0)"), "160");
    assert_eq!(p.eval("document.getElementById('a').textContent.length"), "3");
    assert_eq!(p.eval("document.getElementById('a').textContent.slice(1)"), "cd");

    // A Range whose endpoints cross the moved subtree boundary must not become
    // inverted after splitting <b> inside a paragraph.
    p.eval(
        "ed.innerHTML='<p id=p><b>abcd</b>ef</p>'; ed.focus(); var b=document.querySelector('#p b').firstChild; var p=document.getElementById('p'); window.r=document.createRange(); r.setStart(b,3); r.setEnd(p,2); window.getSelection().collapse(b,2)",
    );
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("ed.children.length"), "2");
    assert_eq!(p.eval("ed.children[0].innerHTML"), "<b>ab</b>");
    assert_eq!(p.eval("ed.children[1].innerHTML"), "<b>cd</b>ef");
    assert_eq!(p.eval("r.collapsed"), "true");
    assert_eq!(
        p.eval("var rt=r; [rt.comparePoint(rt.startContainer, rt.startOffset), rt.comparePoint(rt.endContainer, rt.endOffset), rt.toString()].join(':')"),
        "0:0:"
    );

    // A foreign empty Text anchor after a user <br> survives typing intact.
    p.eval(
        "ed.innerHTML='<div id=d>x<br></div>'; var d=document.getElementById('d'); var foreign=document.createTextNode(''); d.appendChild(foreign); window.foreign=foreign; ed.focus(); window.getSelection().collapse(foreign,0)",
    );
    p.type_text("Q");
    assert_eq!(p.eval("foreign.data"), "");
    assert_eq!(p.eval("foreign.parentNode===document.getElementById('d')"), "true");
    assert_eq!(p.eval("document.getElementById('d').innerHTML"), "x<br>Q");
}

#[test]
fn contenteditable_p2_review_regressions() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:420px;height:200px;font-size:16px"></div>
        <script>window.ed = document.getElementById('ed');</script></body>"#,
    );

    // Emptying the final Text after ab<br>x must leave the caret at the
    // parent/index boundary, not jump back across <br> into ab.
    p.eval(
        "ed.innerHTML='ab<br>x'; ed.focus(); window.getSelection().collapse(ed.lastChild,1)",
    );
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("ed.innerHTML"), "ab<br>");
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode===ed, s.anchorOffset].join(':')"),
        "true:2"
    );
    p.type_text("Z");
    assert_eq!(p.eval("ed.innerHTML"), "ab<br>Z");

    // Adjacent Text around an image merges the text side normally.
    p.eval(
        "ed.innerHTML='a<img id=pic>b'; ed.focus(); window.getSelection().collapse(ed.lastChild,0)",
    );
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("ed.querySelectorAll('img').length"), "0");
    assert_eq!(p.eval("ed.textContent"), "ab");

    // Composition over a selection that is cancelled before the first update
    // must not delete the original selected content.
    p.eval(
        "ed.innerHTML='abcd'; ed.focus(); var t=ed.firstChild; window.getSelection().setBaseAndExtent(t,1,t,3); window.log=[]",
    );
    p.tick();
    assert!(p.app.cur_tab_mut().composition_start(""));
    p.tick();
    assert!(p.app.cur_tab_mut().composition_cancel());
    p.tick();
    assert_eq!(p.eval("ed.textContent"), "abcd");
    // Ending without an update and empty data likewise preserves content.
    p.eval("window.getSelection().setBaseAndExtent(ed.firstChild,1,ed.firstChild,3)");
    assert!(p.app.cur_tab_mut().composition_start(""));
    p.tick();
    assert!(p.app.cur_tab_mut().composition_end(""));
    p.tick();
    assert_eq!(p.eval("ed.textContent"), "abcd");

    // A preformatted block with spaces is visible content: Backspace at the
    // next block start merges instead of dropping the whitespace block.
    p.eval(
        "ed.innerHTML='<div id=a style=\"white-space:pre\">  </div><p id=b>x</p>'; ed.focus(); window.getSelection().collapse(document.getElementById('b').firstChild,0)",
    );
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("ed.children.length"), "1");
    assert_eq!(p.eval("document.getElementById('a').textContent"), "  x");
    assert_eq!(p.eval("ed.querySelectorAll('p').length"), "0");

    // Document-authored NBSP is never rebalanced when typing after it.
    p.eval(
        "ed.innerHTML='a\u{00A0}b'; ed.focus(); window.getSelection().collapse(ed.firstChild,2)",
    );
    p.type_text("x");
    assert_eq!(p.eval("ed.textContent"), "a\u{00A0}xb");
    assert_eq!(p.eval("ed.firstChild.data.charCodeAt(1)"), "160");

    // Editor-created leading NBSP still becomes a normal space once interior.
    p.eval("ed.innerHTML=''; ed.focus(); window.getSelection().collapse(ed,0)");
    p.type_text("a b");
    assert_eq!(p.eval("ed.textContent"), "a b");
    assert_eq!(p.eval("ed.firstChild.data.charCodeAt(1)"), "32");
}

#[test]
fn contenteditable_p2_review_followups() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:420px;height:220px;font-size:16px"></div>
        <script>
            window.ed = document.getElementById('ed');
            window.mutateComposition = false;
        </script></body>"#,
    );

    // 1. Before the first compositionupdate a beforeinput handler that edits
    // Text before the caret moves the live caret; the insert uses the live
    // range instead of stale saved coordinates.
    p.eval(
        "ed.innerHTML='abcd'; ed.focus(); window.getSelection().collapse(ed.firstChild,2); ed.addEventListener('beforeinput', e => { if (e.inputType === 'insertCompositionText' && mutateComposition) { mutateComposition = false; ed.firstChild.insertData(0, 'X'); } }); mutateComposition = true",
    );
    p.tick();
    assert!(p.app.cur_tab_mut().composition_start(""));
    p.tick();
    assert!(p.app.cur_tab_mut().composition_update("あ"));
    p.tick();
    assert_eq!(p.eval("ed.textContent"), "Xabあcd");
    assert_eq!(p.eval("window.getSelection().anchorOffset"), "4");
    assert!(p.app.cur_tab_mut().composition_end("あ"));
    p.tick();
    assert_eq!(p.eval("ed.textContent"), "Xabあcd");

    // 2. In whitespace-preserving content a typed space stays U+0020 instead of
    // being replaced by U+00A0.
    p.eval("ed.innerHTML='<pre>a</pre>'; ed.focus(); window.getSelection().collapse(ed.firstChild.firstChild,1)");
    p.type_text(" ");
    assert_eq!(p.eval("ed.textContent"), "a ");
    assert_eq!(p.eval("ed.textContent.charCodeAt(1)"), "32");
    p.eval(
        "ed.innerHTML='<p id=p style=\"white-space:pre-wrap\">a</p>'; ed.focus(); window.getSelection().collapse(document.getElementById('p').firstChild,1)",
    );
    p.type_text(" ");
    assert_eq!(p.eval("ed.textContent"), "a ");
    assert_eq!(p.eval("ed.textContent.charCodeAt(1)"), "32");

    // 3. Enter after text followed only by a comment creates a visually empty
    // block with a placeholder break and the caret at that block's start.
    p.eval(
        "ed.innerHTML='<p id=p>a<!--anchor--></p>'; ed.focus(); window.getSelection().collapse(document.getElementById('p').firstChild,1)",
    );
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("ed.children.length"), "2");
    assert_eq!(p.eval("ed.children[0].innerHTML"), "a");
    assert_eq!(p.eval("ed.children[1].innerHTML"), "<br><!--anchor-->");
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode===ed.children[1], s.anchorOffset].join(':')"),
        "true:0"
    );
    p.type_text("Z");
    assert_eq!(p.eval("ed.children[1].innerHTML"), "Z<br><!--anchor-->");

    // 4. Moving a Text node with an editor NBSP mark during Enter keeps that
    // mark, so typing after the space still rebalances it to U+0020.
    p.eval("ed.innerHTML='<p>abc</p>'; ed.focus(); window.getSelection().collapse(ed.firstChild.firstChild,3)");
    p.type_text(" ");
    assert_eq!(p.eval("ed.textContent"), "abc\u{00A0}");
    p.eval("window.getSelection().collapse(ed.firstChild.firstChild,1)");
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("ed.children.length"), "2");
    assert_eq!(p.eval("ed.children[0].textContent"), "a");
    assert_eq!(p.eval("ed.children[1].textContent"), "bc\u{00A0}");
    p.eval(
        "var t=ed.children[1].firstChild; window.getSelection().collapse(t, t.data.length)",
    );
    p.type_text("x");
    assert_eq!(p.eval("ed.children[1].textContent"), "bc x");
    assert_eq!(p.eval("ed.children[1].textContent.charCodeAt(2)"), "32");

    // 5. Delete at the end of a paragraph whose next block wraps its own
    // paragraph merges the inner text without creating invalid nesting.
    p.eval(
        "ed.innerHTML='<p id=a>a</p><div id=b><p id=c>b</p></div>'; ed.focus(); window.getSelection().collapse(document.getElementById('a').firstChild,1)",
    );
    p.key(Key::Delete, 46, Modifiers::default(), None);
    assert_eq!(p.eval("ed.innerHTML"), "<p id=\"a\">ab</p>");
    assert_eq!(p.eval("ed.querySelectorAll('p').length"), "1");
    assert_eq!(p.eval("ed.querySelector('p').textContent"), "ab");
    assert_eq!(
        p.eval("var s=window.getSelection(); [s.anchorNode.data, s.anchorOffset].join(':')"),
        "ab:1"
    );

    // 6. Only U+00A0 substituted for an ordinary typed space is tracked as a
    // temporary NBSP. An explicit NBSP (execCommand insertText or native
    // CharInput) stays U+00A0 when typing continues right after it.
    p.eval("ed.innerHTML='a'; ed.focus(); window.getSelection().collapse(ed.firstChild,1)");
    assert_eq!(
        p.eval("document.execCommand('insertText', false, '\\u00A0')"),
        "true"
    );
    p.type_text("x");
    assert_eq!(p.eval("ed.textContent"), "a\u{00A0}x");
    assert_eq!(p.eval("ed.firstChild.data.charCodeAt(1)"), "160");

    p.eval("ed.innerHTML='a'; ed.focus(); window.getSelection().collapse(ed.firstChild,1)");
    p.type_text("\u{00A0}");
    p.type_text("x");
    assert_eq!(p.eval("ed.textContent"), "a\u{00A0}x");
    assert_eq!(p.eval("ed.firstChild.data.charCodeAt(1)"), "160");

    // 7. Splitting a block with the same tag copies its attributes except
    // `id`, so `white-space: pre-wrap` and classes survive the Enter.
    p.eval(
        "ed.innerHTML='<p style=\"white-space:pre-wrap\" class=\"c\" id=\"p1\">a  b</p>'; ed.focus(); window.getSelection().collapse(document.getElementById('p1').firstChild,1)",
    );
    assert_eq!(p.eval("document.execCommand('insertParagraph')"), "true");
    assert_eq!(p.eval("ed.children.length"), "2");
    assert_eq!(p.eval("ed.children[1].tagName"), "P");
    assert_eq!(p.eval("ed.children[1].className"), "c");
    assert_eq!(
        p.eval("ed.children[1].getAttribute('style')"),
        "white-space:pre-wrap"
    );
    assert_eq!(p.eval("ed.children[1].hasAttribute('id')"), "false");
    assert_eq!(p.eval("ed.children[1].textContent"), "  b");
    assert_eq!(p.eval("ed.children[0].textContent"), "a");
    assert_eq!(p.eval("ed.children[0].className"), "c");
    assert_eq!(p.eval("ed.children[0].id"), "p1");
}

#[test]
fn contenteditable_p2_review_nested_merge_order_and_islands() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="ed" contenteditable="true" style="width:420px;height:220px;font-size:16px"></div>
        <script>window.ed = document.getElementById('ed');</script></body>"#,
    );

    // 1. Recursive nested merges emit sibling blocks before the anchor; the
    // outer level must switch following content to that sibling position too
    // so text order stays `abcx` instead of appending `x` to the paragraph.
    p.eval(
        "ed.innerHTML='<p id=a>a</p><div><div><p id=b>b</p><p id=c>c</p></div>x</div>'; ed.focus(); window.getSelection().collapse(document.getElementById('a').firstChild,1)",
    );
    p.key(Key::Delete, 46, Modifiers::default(), None);
    assert_eq!(p.eval("ed.innerHTML"), "<p id=\"a\">ab</p><p id=\"c\">c</p>x");
    assert_eq!(p.eval("ed.textContent"), "abcx");
    assert_eq!(p.eval("ed.children.length"), "2");
    assert_eq!(
        p.eval("ed.children[1].id + ':' + ed.children[1].textContent"),
        "c:c"
    );
    assert_eq!(p.eval("ed.lastChild.data"), "x");

    // Same propagation at depth three.
    p.eval(
        "ed.innerHTML='<p id=a>a</p><div><div><div><p id=b>b</p><p id=c>c</p></div>x</div></div>'; ed.focus(); window.getSelection().collapse(document.getElementById('a').firstChild,1)",
    );
    p.key(Key::Delete, 46, Modifiers::default(), None);
    assert_eq!(p.eval("ed.innerHTML"), "<p id=\"a\">ab</p><p id=\"c\">c</p>x");
    assert_eq!(p.eval("ed.textContent"), "abcx");

    // 2. A non-editable block child is never unwrapped into the editable
    // paragraph; it is moved out as one atomic sibling block.
    p.eval(
        "ed.innerHTML='<p id=a>a</p><div><p contenteditable=\"false\">LOCK</p></div>'; ed.focus(); window.getSelection().collapse(document.getElementById('a').firstChild,1)",
    );
    p.key(Key::Delete, 46, Modifiers::default(), None);
    assert_eq!(
        p.eval("ed.innerHTML"),
        "<p id=\"a\">a</p><p contenteditable=\"false\">LOCK</p>"
    );
    assert_eq!(p.eval("ed.children.length"), "2");
    assert_eq!(
        p.eval("ed.children[1].tagName + ':' + ed.children[1].getAttribute('contenteditable') + ':' + ed.children[1].textContent"),
        "P:false:LOCK"
    );
    p.type_text("X");
    assert_eq!(p.eval("document.getElementById('a').textContent"), "aX");
    assert_eq!(p.eval("ed.children[1].textContent"), "LOCK");

    // Nested editable wrappers around the island must not unwrap it either.
    p.eval(
        "ed.innerHTML='<p id=a>a</p><div><div><p contenteditable=\"false\">LOCK</p></div></div>'; ed.focus(); window.getSelection().collapse(document.getElementById('a').firstChild,1)",
    );
    p.key(Key::Delete, 46, Modifiers::default(), None);
    assert_eq!(
        p.eval("ed.innerHTML"),
        "<p id=\"a\">a</p><p contenteditable=\"false\">LOCK</p>"
    );

    // 3. Backspace at the start of a block after a non-editable island block
    // keeps the island intact and non-editable.
    p.eval(
        "ed.innerHTML='<div><p contenteditable=\"false\">LOCK</p></div><p id=b>b</p>'; ed.focus(); window.getSelection().collapse(document.getElementById('b').firstChild,0)",
    );
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(
        p.eval("ed.innerHTML"),
        "<div><p contenteditable=\"false\">LOCK</p>b</div>"
    );
    assert_eq!(
        p.eval("ed.querySelector('p').getAttribute('contenteditable')"),
        "false"
    );
    p.type_text("Z");
    assert_eq!(p.eval("ed.querySelector('p').textContent"), "LOCK");
    assert_eq!(p.eval("ed.textContent"), "LOCKZb");

    // Backspace merging a block whose nested editable wrapper contains the
    // island keeps the island atomic instead of folding LOCK into the prev p.
    p.eval(
        "ed.innerHTML='<p id=a>ab</p><div id=b>x<div><p contenteditable=\"false\">LOCK</p></div></div>'; ed.focus(); window.getSelection().collapse(document.getElementById('b').firstChild,0)",
    );
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(
        p.eval("ed.innerHTML"),
        "<p id=\"a\">abx</p><p contenteditable=\"false\">LOCK</p>"
    );
    assert_eq!(p.eval("ed.textContent"), "abxLOCK");

    // 4. An editable block before the island still merges; the island and the
    // following host text keep their source order and stay intact.
    p.eval(
        "ed.innerHTML='<p id=a>a</p><div><p id=b>b</p><p contenteditable=\"false\">LOCK</p></div>x'; ed.focus(); window.getSelection().collapse(document.getElementById('a').firstChild,1)",
    );
    p.key(Key::Delete, 46, Modifiers::default(), None);
    assert_eq!(
        p.eval("ed.innerHTML"),
        "<p id=\"a\">ab</p><p contenteditable=\"false\">LOCK</p>x"
    );
    assert_eq!(p.eval("ed.textContent"), "abLOCKx");
    assert_eq!(p.eval("ed.childNodes.length"), "3");
    assert_eq!(p.eval("ed.lastChild.data"), "x");
}

