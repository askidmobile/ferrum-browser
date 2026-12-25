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
fn contenteditable_caret_is_painted_and_moves() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0;background:#fff">
        <div id="ed" contenteditable="true" style="width:300px;height:60px;font-size:24px;color:#fff;background:#fff">ab</div>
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
                if p.app.painter.pixels[y * w + x] & 0x00ff_ffff == 0x001e_1e1e {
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
