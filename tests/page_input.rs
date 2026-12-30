//! Exercise the actual application event loop, native defaults and DOM together.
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
}
#[test]
fn context_menu_uses_scrolled_zoomed_release_and_keeps_selection() {
    use ferrum_browser::ui::ContextMenuAction;
    use ferrum_platform::MouseButton;
    let mut p = Page::new(r#"<!doctype html><body style="margin:0;height:1600px">
      <div id="pad" style="position:absolute;left:40px;top:120px;width:160px;height:80px;background:blue"></div>
      <script>
        document.getElementById('pad').oncontextmenu = e => {
          document.title=[e.clientX,e.clientY,e.pageX,e.pageY,e.offsetX,e.offsetY,e.button,e.buttons].join(',');
          return false;
        };
      </script>"#);
    p.app.cur_tab_mut().set_zoom(1.5);
    p.load();
    p.app.cur_tab_mut().scroll_by(0., 120.);
    p.load();
    let vp = p.app.chrome_layout.webpage_viewport;
    let right = |p: &mut Page, x: f32| {
        let (x, y) = (vp.x + x, vp.y + 90.);
        let button = MouseButton::Right;
        let modifiers = Modifiers::default();
        p.app.handle_event(WindowEvent::MouseDown { button, x: x-2., y, modifiers }, &mut p.window);
        assert_eq!(p.app.cur_tab().mouse_buttons_mask, 2);
        assert!(p.app.context_menu.is_none());
        p.app.handle_event(WindowEvent::MouseUp { button, x, y, modifiers }, &mut p.window);
        assert_eq!(p.app.cur_tab().mouse_buttons_mask, 0);
    };
    right(&mut p, 150.);
    p.app.tick(&mut p.window);
    assert_eq!(p.app.cur_tab().title, "100,60,100,140,60,20,2,0");
    assert!(p.app.context_menu.is_none());

    p.app.cur_tab_mut().selected_text = "selection".into();
    right(&mut p, 420.);
    let menu = p.app.context_menu.as_ref().unwrap();
    assert_eq!((menu.x, menu.y), (vp.x + 420., vp.y + 90.));
    assert!(menu.items.iter().any(|(_, act)| matches!(act, ContextMenuAction::CopySelection)));
    assert_eq!(p.app.cur_tab().selected_text, "selection");
}

#[test]
fn context_menu_on_blank_viewport_bubbles_and_has_an_independent_default() {
    use ferrum_platform::MouseButton;
    let mut p = Page::new(r#"<!doctype html><title>empty</title><body>
      <script>
        document.addEventListener('mousedown', e => e.preventDefault());
        document.addEventListener('contextmenu', e => {
          document.title = [e.isTrusted, e.bubbles, e.defaultPrevented].join('/');
        });
      </script>"#);
    let vp = p.app.chrome_layout.webpage_viewport;
    let (x, y) = (vp.x + 120., vp.y + 315.);
    let button = MouseButton::Right;
    let modifiers = Modifiers::default();
    p.app.handle_event(WindowEvent::MouseDown { button, x, y, modifiers }, &mut p.window);
    p.app.handle_event(WindowEvent::MouseUp { button, x, y, modifiers }, &mut p.window);
    p.app.tick(&mut p.window);
    assert_eq!(p.app.cur_tab().title, "true/true/false");
    assert!(p.app.context_menu.is_some());
}

#[test]
fn context_menu_in_iframe_is_canceled_by_the_child_and_blur_drops_a_press() {
    use ferrum_platform::MouseButton;
    let mut p = Page::new(r#"<!doctype html><title>ready</title><body style="margin:0">
      <iframe style="width:320px;height:160px;border:0" srcdoc="<body style='margin:0;height:160px'>
        <script>document.addEventListener('contextmenu',e=>{
          e.preventDefault();parent.postMessage('child:'+e.clientX+','+e.clientY,'*')
        })</script>"></iframe>
      <script>addEventListener('message',e=>document.title=e.data)</script>"#);
    let vp = p.app.chrome_layout.webpage_viewport;
    let (x, y) = (vp.x + 72., vp.y + 34.);
    let button = MouseButton::Right;
    let modifiers = Modifiers::default();
    p.app.handle_event(WindowEvent::MouseDown { button, x, y, modifiers }, &mut p.window);
    p.app.handle_event(WindowEvent::MouseUp { button, x, y, modifiers }, &mut p.window);
    let start = Instant::now();
    while p.app.cur_tab().title == "ready" && start.elapsed() < Duration::from_secs(2) {
        p.app.tick(&mut p.window);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(p.app.cur_tab().title, "child:72,34");
    assert!(p.app.context_menu.is_none());

    let x = vp.x + 500.;
    p.app.handle_event(WindowEvent::MouseDown { button, x, y, modifiers }, &mut p.window);
    p.app.handle_event(WindowEvent::FocusChanged(false), &mut p.window);
    assert_eq!(p.app.cur_tab().mouse_buttons_mask, 0);
    p.app.handle_event(WindowEvent::FocusChanged(true), &mut p.window);
    p.app.handle_event(WindowEvent::MouseUp { button, x, y, modifiers }, &mut p.window);
    assert!(p.app.context_menu.is_none());
}

#[test]
fn script_lifecycle_dynamic_script_and_inert_markup() {
    let mut p = Page::new(
        r#"<!doctype html><html><body><div id="out"></div>
    <script>
        var states=[document.readyState];
        document.addEventListener('readystatechange',()=>states.push(document.readyState));
        document.addEventListener('DOMContentLoaded',()=>states.push('dom'));
        window.addEventListener('load',()=>states.push('load'));
        let script=document.createElement('script');
        script.text="states.push('exec');";
        document.body.appendChild(script);
        script.remove();
        document.head.appendChild(script);
        document.getElementById('out').innerHTML='<script>states.push("inert")<\/script>';
    </script></body></html>"#,
    );
    assert_eq!(
        p.eval("states.join('|')"),
        "loading|exec|interactive|dom|complete|load"
    );
}
#[test]
fn parsed_template_scripts_start_on_connection_and_keep_csp_and_clone_state() {
    let mut page = Page::new(
        r#"<!doctype html><meta http-equiv="Content-Security-Policy" content="script-src 'nonce-ok'">
        <body><script nonce="ok">var log = [];</script>
        <template id="cards"><section>
            <script nonce="ok">log.push('first')</script>
            <script>log.push('blocked')</script>
            <template><script nonce="ok">log.push('nested')</script></template>
            <script nonce="ok">log.push('second')</script>
        </section></template>"#,
    );
    assert_eq!(page.eval("log.join()"), "");
    assert_eq!(
        page.eval(
            r#"const cards = document.getElementById('cards').content;
               const panel = document.createElement('div');
               panel.appendChild(cards.cloneNode(true));
               log.join()"#,
        ),
        ""
    );
    assert_eq!(
        page.eval("document.body.appendChild(panel); log.join()"),
        "first,second"
    );
    assert_eq!(
        page.eval(
            r#"panel.remove();
               document.body.appendChild(panel);
               document.body.appendChild(panel.cloneNode(true));
               const copy = document.importNode(panel.querySelector('template'), true);
               document.body.appendChild(copy.content);
               document.body.appendChild(panel.querySelector('template').content);
               document.body.appendChild(cards);
               log.join()"#,
        ),
        "first,second,nested,nested,first,second"
    );
}


#[test]
fn text_clipboard_is_scoped_to_the_authorized_shortcut_and_keeps_native_defaults() {
    use ferrum_net::HttpClient;
    use ferrum_platform::ipc::{Peer, Service, Wire};
    use std::sync::{Arc, Mutex};

    let (base, server) = common::server(1, |_| common::response(
        "200 OK", "Content-Type: text/html; charset=utf-8\r\n",
        "<!doctype html><input id=field value=original><iframe id=child src=about:blank></iframe>",
    ));
    let mut page = Page::open(&base);
    server.join().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();
    // Both native editing and the page contact this test peer only.
    let mut client = HttpClient::for_renderer(Peer::new(move |kind, bytes| {
        assert!(matches!(kind, Service::Clipboard));
        let (document, text) = <(u64, Option<String>)>::decode(&bytes)?;
        assert_eq!(document, 71);
        let answer = match text.as_deref() {
            Some("denied") => None,
            Some(_) => Some(String::new()),
            None => Some("проверка".to_owned()),
        };
        recorded.lock().unwrap().push(text);
        answer.encode()
    }));
    client.renderer.as_mut().unwrap().document = 71;
    let tab = page.app.cur_tab_mut();
    tab.http.renderer = client.renderer.clone();
    tab.js.as_mut().unwrap().http_client.renderer = client.renderer;
    assert_eq!(page.eval(r#"
        var field=document.getElementById("field"), custom=false, text="copied", result=[];
        field.focus();
        field.setSelectionRange(0,8);
        function record(tag,p) { p.then(v=>result.push(tag+"="+v), e=>result.push(tag+"="+e.name)); }
        var cb=navigator.clipboard, frame=document.getElementById("child").contentWindow;
        field.addEventListener("nested",()=>record("synthetic",cb.writeText("nested")));
        field.addEventListener("keydown",e=>{
            if(custom) e.preventDefault();
            if(e.key==="v") { record("read",cb.readText()); return; }
            field.dispatchEvent(new Event("nested"));
            record("frame",frame.navigator.clipboard.writeText("frame"));
            record("direction",cb.readText());
            record("copy",cb.writeText(text));
            record("again",cb.writeText("again"));
        });
        record("outside",cb.writeText("outside"));
        [typeof MediaRecorder,!!document.pictureInPictureEnabled,typeof cb.write,typeof cb.read].join()
    "#), "undefined,false,undefined,undefined");
    let ctrl = Modifiers { ctrl: true, ..Default::default() };
    page.key(Key::Char('c'), 67, ctrl, None);
    page.key(Key::Char('v'), 86, ctrl, None);
    assert_eq!(page.eval("field.value"), "проверка");
    assert_eq!(page.eval("result.every(s=>s.endsWith('=NotAllowedError')) && result.length"), "7");
    page.eval("result=[];custom=true");
    page.key(Key::Char('c'), 67, ctrl, None);
    page.key(Key::Char('v'), 86, ctrl, None);
    assert_eq!(page.eval("result.sort().join()"),
        "again=NotAllowedError,copy=undefined,direction=NotAllowedError,frame=NotAllowedError,read=проверка,synthetic=NotAllowedError");
    page.eval("text='denied';result=[]");
    page.key(Key::Char('x'), 88, ctrl, None);
    assert_eq!(page.eval("result.includes('copy=NotAllowedError')"), "true");
    assert_eq!(*requests.lock().unwrap(), [
        Some("original".to_string()), None, Some("copied".to_string()), None, Some("denied".to_string()),
    ]);
}

#[test]
fn clipboard_shortcut_obeys_document_permissions_policy() {
    let (base, server) = common::server(1, |_| common::response(
        "200 OK",
        "Content-Type: text/html\r\nPermissions-Policy: clipboard-read=(), clipboard-write=()\r\n",
        "<!doctype html><input id=field>",
    ));
    let mut page = Page::open(&base);
    server.join().unwrap();
    let peer = ferrum_platform::ipc::Peer::new(|_, _| panic!("Policy denied clipboard IPC"));
    let tab = page.app.cur_tab_mut();
    tab.http.renderer = ferrum_net::HttpClient::for_renderer(peer).renderer;
    tab.js.as_mut().unwrap().http_client.renderer = tab.http.renderer.clone();
    page.eval(r#"
        var errors = [], field = document.getElementById('field');
        field.focus();
        field.onkeydown = e => {
            e.preventDefault();
            const op = e.key === 'v' ? navigator.clipboard.readText() : navigator.clipboard.writeText('text');
            op.catch(err => errors.push(err.name));
        };
    "#);
    let ctrl = Modifiers { ctrl: true, ..Default::default() };
    page.key(Key::Char('c'), 67, ctrl, None);
    page.key(Key::Char('v'), 86, ctrl, None);
    assert_eq!(page.eval("errors.join()"), "NotAllowedError,NotAllowedError");
}

#[test]
fn native_clipboard_shortcuts_are_not_blocked_by_permissions_policy() {
    // Native browser Ctrl+C/V/X defaults are browser-level user actions and
    // are intentionally not gated by Permissions-Policy clipboard-read/write
    // (that policy only governs the page-visible clipboard API).
    let (base, server) = common::server(1, |_| common::response(
        "200 OK",
        "Content-Type: text/html\r\nPermissions-Policy: clipboard-read=(), clipboard-write=()\r\n",
        "<!doctype html><input id=field value=abcdef>",
    ));
    let mut page = Page::open(&base);
    server.join().unwrap();
    use ferrum_platform::ipc::{Peer, Service, Wire};
    use std::sync::{Arc, Mutex};
    let log = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
    let log2 = log.clone();
    let mut client = ferrum_net::HttpClient::for_renderer(Peer::new(move |kind, bytes| {
        assert!(matches!(kind, Service::Clipboard));
        let (document, text) = <(u64, Option<String>)>::decode(&bytes)?;
        assert_eq!(document, 71);
        log2.lock().unwrap().push(text.clone());
        let answer = match text {
            Some(_) => Some(String::new()),
            None => Some(String::from("PASTED")),
        };
        answer.encode()
    }));
    client.renderer.as_mut().unwrap().document = 71;
    let tab = page.app.cur_tab_mut();
    tab.http.renderer = client.renderer.clone();
    tab.js.as_mut().unwrap().http_client.renderer = client.renderer;
    let ctrl = Modifiers { ctrl: true, ..Default::default() };
    page.eval("var field = document.getElementById('field'); field.focus(); field.setSelectionRange(0, 3);");
    page.key(Key::Char('c'), 67, ctrl, None);
    assert_eq!(page.eval("field.value"), "abcdef");
    assert_eq!(*log.lock().unwrap(), vec![Some("abc".to_owned())]);
    page.eval("field.setSelectionRange(3, 3);");
    page.key(Key::Char('v'), 86, ctrl, None);
    assert_eq!(page.eval("field.value"), "abcPASTEDdef");
    assert_eq!(
        *log.lock().unwrap(),
        vec![Some("abc".to_owned()), None]
    );
    page.eval("field.value = 'abcdef'; field.focus(); field.setSelectionRange(0, 3);");
    page.key(Key::Char('x'), 88, ctrl, None);
    assert_eq!(page.eval("field.value"), "def");
    assert_eq!(
        log.lock().unwrap().last().unwrap().as_deref(),
        Some("abc")
    );
}

#[test]
fn keyboard_defaults_are_cancellable_and_spaces_do_not_scroll() {
    let mut p = Page::new(
        r#"<!doctype html><form action="https://example.test/search"><textarea role="combobox" id="q" name="q" autofocus></textarea></form>
    <div style="height:2400px"></div>
    <script>
        var q=document.getElementById('q'), events=[];
        q.addEventListener('keydown',function(e){events.push('d'+e.key);if(e.key==='Enter'||e.key==='x')e.preventDefault();});
        q.addEventListener('keyup',function(e){events.push('u'+e.key);});
        q.addEventListener('beforeinput',function(e){events.push('b'+e.data);if(e.data==='z')e.preventDefault();});
        q.addEventListener('input',function(e){events.push('i'+e.data);});
    </script>"#,
    );
    p.eval("q.focus()");
    p.type_text("axz");
    p.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(p.eval("q.value"), "a");
    assert_eq!(
        p.eval("events.join(',')"),
        "da,ba,ia,ua,dx,ux,dz,bz,uz,dEnter,uEnter"
    );
    p.type_text(" b");
    assert_eq!(p.eval("q.value"), "a b");
    assert_eq!(p.app.cur_tab().scroll_y, 0.);
}
#[test]
fn text_selection_utf16_maxlength_focus_and_readonly() {
    let mut p = Page::new(
        r#"<!doctype html><body><input id="one" maxlength="5"><input id="disabled" disabled><input readonly value="fixed" id="two"><textarea id="last"></textarea></body>"#,
    );
    p.eval("var field=document.getElementById('one');field.focus()");
    p.type_text("я😀abX");
    assert_eq!(p.eval("field.value"), "я😀ab");
    assert_eq!(p.eval("field.selectionEnd"), "5");
    p.eval("field.setSelectionRange(1,3)");
    p.type_text("ы");
    assert_eq!(p.eval("field.value"), "яыab");
    p.key(Key::Left, 37, Modifiers::default(), None);
    p.key(Key::Delete, 46, Modifiers::default(), None);
    assert_eq!(p.eval("field.value"), "яab");
    p.key(
        Key::Char('a'),
        65,
        Modifiers {
            ctrl: true,
            ..Default::default()
        },
        None,
    );
    p.type_text("new");
    assert_eq!(p.eval("field.value"), "new");
    p.key(Key::Tab, 9, Modifiers::default(), None);
    assert_eq!(p.eval("document.activeElement.id"), "two");
    p.type_text("write");
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval("document.activeElement.value"), "fixed");
    p.key(Key::Tab, 9, Modifiers::default(), None);
    p.type_text("first");
    p.key(Key::Enter, 13, Modifiers::default(), None);
    p.type_text("second");
    assert_eq!(p.eval("document.activeElement.value"), "first\nsecond");
}

#[test]
fn pointer_selects_existing_text_and_draws_selection() {
    use ferrum_platform::MouseButton;
    let mut p = Page::new(
        r#"<!doctype html><body><input value="abcdefgh" id="q" style="width:300px;font-size:20px"></body>"#,
    );
    let tab = p.app.cur_tab();
    let id = tab.doc().unwrap().get_element_by_id("q").unwrap();
    let rect = tab.layout.as_ref().unwrap().node_bounds[&id];
    let vp = p.app.chrome_layout.webpage_viewport;
    let (x, y) = (vp.x + rect.x + 1., vp.y + rect.y + rect.height * 0.5);
    let modifiers = Modifiers::default();
    let button = MouseButton::Left;
    p.app.handle_event(
        WindowEvent::MouseDown {
            button,
            x,
            y,
            modifiers,
        },
        &mut p.window,
    );
    p.app.handle_event(
        WindowEvent::MouseMove {
            x: x + 50.,
            y,
            modifiers,
        },
        &mut p.window,
    );
    p.app.handle_event(
        WindowEvent::MouseUp {
            button,
            x: x + 50.,
            y,
            modifiers,
        },
        &mut p.window,
    );
    p.app.render_and_present(&mut p.window);
    let range = p
        .app
        .cur_tab()
        .doc()
        .unwrap()
        .as_element(id)
        .unwrap()
        .selection_range();
    assert_eq!(range.start, 0);
    assert!((1..8).contains(&range.end), "{range:?}");
    p.type_text("Ю");
    assert_eq!(
        p.eval("document.activeElement.value"),
        format!("Ю{}", &"abcdefgh"[range.end..])
    );
}

#[test]
fn absolute_popup_keeps_its_static_position_before_later_buttons() {
    let page = Page::new(
        r#"<!doctype html><style>
        #container{width:530px;position:relative;padding:12px}
        #search{height:48px}
        #popup{position:absolute;width:400px;background:white;z-index:3}
        .option{height:36px}
        #buttons{height:96px}
    </style><div id="container"><div id="search"></div>
        <div id="popup"><div class="option">One</div><div class="option">Two</div></div>
        <div id="buttons"></div></div>"#,
    );
    let tab = page.app.cur_tab();
    let dom = tab.doc().unwrap();
    let get = |name: &str| {
        tab.layout.as_ref().unwrap().node_bounds[&dom.get_element_by_id(name).unwrap()]
    };
    let search = get("search");
    let popup = get("popup");
    assert!(
        (popup.y - search.bottom()).abs() < 0.5,
        "popup {popup:?}, search {search:?}"
    );
    assert!((popup.x - search.x).abs() < 0.5);
    assert!((get("buttons").y - popup.y).abs() < 0.5);
}

#[test]
fn floated_icons_reserve_only_overlapping_lines() {
    let mut page = Page::new(
        r#"<!doctype html>
    <style>body{margin:0}section{line-height:32px;width:340px;}i{width:32px;height:32px;float:left;margin-right:4px;}
    b{width:38px;height:32px;float:right;margin-left:3px;}</style>
    <section><i></i><b></b><span id="first">rust</span><br><span id="next">language</span></section>
    <section style="text-align:right"><b id="right"></b><span id="last">search</span></section>"#,
    );
    assert_eq!(
        page.eval(
            r#"
        var rect = id => document.getElementById(id).getBoundingClientRect();
        [rect("first").x,rect("next").x,rect("last").right<=rect("right").left-2].join()
    "#
        ),
        "36,0,true"
    );
}

#[test]
fn element_scroll_before_first_paint_and_after_resize_uses_current_tracks() {
    let mut page = Page::new(r#"<!doctype html>
        <div id="port" style="display:grid;width:100px;height:100px;overflow:scroll;
             padding:10px;border:4px solid;grid-template-columns:120px 20px;
             grid-template-rows:110px 10px"></div>
        <script>
          var port = document.getElementById("port");
          port.scrollBy(0, 100);
          var firstTop = port.scrollTop;
        </script>"#);
    assert_eq!(
        page.eval("[firstTop,port.scrollTop,port.clientHeight,port.scrollHeight,port.scrollWidth].join()"),
        "20,20,120,140,160"
    );
    assert_eq!(
        page.eval("port.style.height='80px'; port.scrollTop=1000; [port.scrollTop,port.clientHeight].join()"),
        "40,100"
    );
    assert_eq!(
        page.eval("port.style.height='120px'; port.scrollTo(0,100); port.scrollTop"),
        "0"
    );
}

#[test]
fn horizontal_scroll_matches_cssom_paint_pointer_and_dynamic_bounds() {
    let mut p = Page::new(r#"<!doctype html><style>
        body{margin:0;background:#222233}
        #port{width:100px;height:60px;border:2px solid;overflow:auto}
        #lane{position:relative;width:300px;height:180px;background:#111133}
        #tile{position:absolute;left:170px;top:50px;width:30px;height:30px;background:#00aa77}
        </style><div id=port><div id=lane><div id=tile></div></div></div>
        <script>
          var port=document.getElementById('port'),tile=document.getElementById('tile');
          port.scrollTo({left:140,top:30});
          var initial=[port.scrollLeft,port.scrollTop].join();
        </script>"#);
    assert_eq!(p.eval(r#"
        var r=tile.getBoundingClientRect();
        [initial,port.scrollWidth,port.scrollHeight,r.x,r.y,tile.offsetLeft,
         document.elementFromPoint(40,30).id,window.scrollX].join()
    "#), "140,30,300,180,32,22,170,tile,0");
    assert_front(&mut p, 40., 30., "tile", 0x00aa77);
    assert_front(&mut p, 75., 30., "lane", 0x111133);
    assert_eq!(p.eval("port.scrollBy({left:10}); [port.scrollLeft,port.scrollTop].join()"), "150,30");
    assert_front(&mut p, 25., 30., "tile", 0x00aa77);
    assert_eq!(p.eval("port.scrollLeft=999; [port.scrollLeft,port.scrollTop].join()"), "200,30");
    assert_eq!(p.eval("port.style.width='180px'; port.scrollLeft"), "120");
    assert_eq!(p.eval("port.style.overflow='clip'; port.scrollTo(100,100); [port.scrollLeft,port.scrollTop].join()"), "0,0");
    assert_eq!(p.eval("port.style.overflow='hidden'; port.scrollBy(50,20); [port.scrollLeft,port.scrollTop].join()"), "50,20");
    assert_eq!(p.eval("port.style.overflow='visible'; [port.scrollLeft,port.scrollTop].join()"), "0,0");
}

#[test]
fn horizontal_and_vertical_scrollbars_share_the_padding_box_without_overlap() {
    let mut p = Page::new(r#"<!doctype html><body style="margin:0">
        <div id=port style="width:100px;height:80px;overflow:auto;border:solid;border-width:1px 12px 6px 6px">
          <div id=lane style="width:260px;height:180px;background:#003344"></div>
        </div>"#);
    p.eval("document.getElementById('port').scrollTo(999,999)");
    assert_front(&mut p, 100., 75., "lane", 0x003344);
    let vp = p.app.chrome_layout.webpage_viewport;
    let pixel = |x: usize, y: usize| {
        p.app.painter.pixels[(vp.y as usize + y) * p.app.painter.width as usize + vp.x as usize + x]
            & 0xffffff
    };
    assert_ne!(pixel(100, 60), 0x003344, "vertical thumb hidden by border");
    assert_eq!(pixel(86, 75), pixel(100, 60), "horizontal thumb not painted");
}

#[test]
fn hidden_scrollbars_preserve_wheel_input_and_respond_to_viewport_changes() {
    let mut p = Page::new(r#"<!doctype html><style>
        body{margin:0}
        #port{display:flex;overflow:auto;width:100%;height:80px;background:white}
        #lane{flex:none;width:1200px;height:200px;background:#003344}
        @media (max-width:1000px){#port{scrollbar-width:var(--bars, none)}}
        </style><div id=port><div id=lane></div></div>"#);
    assert_eq!(p.eval(r#"
        var port=document.getElementById('port'), lane=port.firstElementChild;
        var metrics=()=>[port.clientWidth,port.scrollWidth,getComputedStyle(port).scrollbarWidth,
            getComputedStyle(lane).scrollbarWidth].join();
        metrics()
    "#), "988,1200,none,auto");
    assert_front(&mut p, 25., 75., "lane", 0x003344);
    assert_front(&mut p, 983., 15., "lane", 0x003344);
    let tab = p.app.cur_tab();
    let id = tab.doc().unwrap().get_element_by_id("port").unwrap();
    let spec = tab.layout.as_ref().unwrap().inner_scroll_blit_spec(id, 0., 0., None).unwrap();
    assert!(!spec.has_horizontal_scrollbar && !spec.has_vertical_scrollbar);
    let vp = p.app.chrome_layout.webpage_viewport;
    p.app.handle_event(WindowEvent::MouseWheel {
        delta_x: 1., delta_y: -1., x: vp.x + 20., y: vp.y + 20.,
        modifiers: Modifiers::default(),
    }, &mut p.window);
    p.frame();
    assert_eq!(p.eval("[port.scrollLeft,port.scrollTop].join()"), "48,64");
    assert_eq!(p.eval("port.scrollTo(999,999);[port.scrollLeft,port.scrollTop].join()"), "212,120");
    let resize = |p: &mut Page, width| {
        p.window = PlatformWindow::new_headless(WindowConfig { width, height: 760, ..Default::default() });
        p.app.handle_event(WindowEvent::Resized { width, height: 760, dpi_scale: 1. }, &mut p.window);
        p.frame();
        p.eval("metrics()+','+port.scrollLeft")
    };
    assert_eq!(resize(&mut p, 1300), "1288,1288,auto,auto,0");
    assert_eq!(resize(&mut p, 800), "788,1200,none,auto,0");
    assert_front(&mut p, 25., 75., "lane", 0x003344);
}

#[test]
fn scrollbar_pseudo_has_its_own_cascade_and_controls_each_axis() {
    let mut p = Page::new(r#"<!doctype html><style>
        body{margin:0}
        #port{width:100px;height:80px;overflow:auto;background:white}
        #lane{width:240px;height:200px;background:#003344}
        .off::-webkit-scrollbar{--show:none;display:var(--show)!important}
        #port::-webkit-scrollbar{display:block}
        .vertical::-webkit-scrollbar{height:0}
        .horizontal::-webkit-scrollbar{width:0px}
        #port:hover::-webkit-scrollbar{display:none}
        </style><div id=port class=off><div id=lane></div></div>"#);
    assert_eq!(p.eval(r#"
        var port=document.getElementById('port');
        [CSS.supports('scrollbar-width','thin'),CSS.supports('scrollbar-width','0px'),
         getComputedStyle(port).display,port.scrollWidth,port.scrollHeight].join()
    "#), "true,false,block,240,200");
    let thumbs = |p: &mut Page, update| {
        p.eval(update);
        p.frame();
        let vp = p.app.chrome_layout.webpage_viewport;
        let painted = |x: usize, y: usize| {
            p.app.painter.pixels[(vp.y as usize + y) * p.app.painter.width as usize + x]
                & 0xffffff != 0x003344
        };
        (painted(15, 75), painted(95, 15), painted(93, 15))
    };
    assert_eq!(thumbs(&mut p, "port.className='off'"), (false, false, false));
    assert_eq!(thumbs(&mut p, "port.style.scrollbarWidth='thin'"), (true, true, false));
    assert_eq!(thumbs(&mut p, "port.style.scrollbarWidth='auto';port.className='vertical'"), (false, true, true));
    assert_eq!(thumbs(&mut p, "port.className='horizontal'"), (true, false, false));
    assert_eq!(thumbs(&mut p, "port.className=''"), (true, true, true));
    let vp = p.app.chrome_layout.webpage_viewport;
    p.app.handle_event(WindowEvent::MouseMove {
        x: vp.x + 20., y: vp.y + 20., modifiers: Modifiers::default(),
    }, &mut p.window);
    p.app.tick(&mut p.window);
    assert_eq!(thumbs(&mut p, "0"), (false, false, false));
    p.app.handle_event(WindowEvent::MouseMove {
        x: vp.x + 120., y: vp.y + 20., modifiers: Modifiers::default(),
    }, &mut p.window);
    p.app.tick(&mut p.window);
    assert_eq!(thumbs(&mut p, "0"), (true, true, true));
    assert_eq!(thumbs(&mut p, "port.style.scrollbarWidth='none'"), (false, false, false));
    assert_eq!(p.eval(r#"
        port.firstElementChild.style.scrollbarWidth='inherit';
        getComputedStyle(port.firstElementChild).scrollbarWidth
    "#), "none");
}

#[test]
fn horizontal_scroll_padding_follows_in_flow_content_but_not_absolute_overlays() {
    let mut p = Page::new(r#"<!doctype html><body style="margin:0">
        <div id=port style="width:100px;height:60px;padding:10px;position:relative;overflow:auto">
            <div style="position:absolute;inset:0"></div>
            <div id=row style="height:20px"></div>
        </div>"#);
    assert_eq!(p.eval(r#"
        var port=document.getElementById('port'),row=document.getElementById('row');
        port.scrollLeft=999;
        [port.clientWidth,port.scrollWidth,port.scrollLeft].join()
    "#), "120,120,0");
    assert_eq!(p.eval("row.style.width='260px';port.scrollLeft=999;[port.scrollWidth,port.scrollLeft,row.getBoundingClientRect().right].join()"), "280,160,110");
    assert_eq!(p.eval("row.style.width='80px';[port.scrollLeft,port.scrollWidth].join()"), "0,120");
}

#[test]
fn scroll_into_view_aligns_both_axes_and_stops_at_the_nearest_port() {
    let mut p = Page::new(r#"<!doctype html><body style="margin:0">
        <div style="height:1100px"></div>
        <div id=port style="width:100px;height:60px;border:2px solid;overflow:auto">
          <div style="position:relative;width:300px;height:180px">
            <div id=tile style="position:absolute;left:170px;top:50px;width:30px;height:30px"></div>
          </div>
        </div>"#);
    assert_eq!(p.eval(r#"
        var port=document.getElementById('port'),tile=document.getElementById('tile');
        tile.scrollIntoView({block:'nearest',container:'nearest'});
        [port.scrollLeft,port.scrollTop,window.scrollX,window.scrollY].join()
    "#), "100,20,0,0");
    assert_eq!(p.eval("tile.scrollIntoView({inline:'center',block:'center',container:'nearest'}); [port.scrollLeft,port.scrollTop].join()"), "135,35");
    assert_eq!(p.eval("tile.scrollIntoView({inline:'start',block:'end'}); [port.scrollLeft,port.scrollTop,window.scrollY>0].join()"), "170,20,true");
}

#[test]
fn horizontal_wheel_and_shift_scroll_inner_axes_then_bubble_independently() {
    let mut p = Page::new(r#"<!doctype html><body style="margin:0">
        <div id=outer style="width:120px;height:90px;overflow:auto">
            <section style="width:280px"><div id=inner style="width:100px;height:70px;overflow:auto">
                <div style="width:220px;height:150px;background:#112233"></div>
            </div></section>
        </div>"#);
    p.eval("var inner=document.getElementById('inner'),outer=document.getElementById('outer'),events=0; inner.addEventListener('scroll',()=>events++)");
    let wheel = |p: &mut Page, dx, dy, shift| {
        let vp = p.app.chrome_layout.webpage_viewport;
        p.app.handle_event(WindowEvent::MouseWheel {
            delta_x: dx, delta_y: dy, x: vp.x + 20., y: vp.y + 20.,
            modifiers: Modifiers { shift, ..Default::default() },
        }, &mut p.window);
        p.app.tick(&mut p.window);
        p.app.render_and_present(&mut p.window);
        p.eval("[inner.scrollLeft,inner.scrollTop,outer.scrollLeft,window.scrollX,events].join()")
    };
    assert_eq!(wheel(&mut p, 1., 0., false), "48,0,0,0,1");
    assert_eq!(wheel(&mut p, 0., -1., true), "96,0,0,0,2");
    assert_eq!(wheel(&mut p, 0.5, -0.5, false), "120,32,0,0,3");
    assert_eq!(wheel(&mut p, 1., -0.5, false), "120,64,48,0,4");
    assert_eq!(wheel(&mut p, -1., 0., false), "72,64,48,0,5");
}

#[test]
fn horizontal_scroll_rtl_uses_a_signed_range_for_actual_left_overflow() {
    let mut p = Page::new(r#"<!doctype html><body style="margin:0">
        <div id=port dir=rtl style="position:relative;width:120px;height:70px;overflow:auto">
          <div id=tile style="position:absolute;left:-96px;top:5px;width:70px;height:40px;background:#338855"></div>
        </div>"#);
    assert_eq!(p.eval(r#"
        var port=document.getElementById('port'),tile=document.getElementById('tile');
        port.scrollLeft=150;
        [port.scrollWidth,port.clientWidth,port.scrollLeft,tile.getBoundingClientRect().left].join()
    "#), "216,120,0,-96");
    let vp = p.app.chrome_layout.webpage_viewport;
    p.app.handle_event(WindowEvent::MouseWheel {
        delta_x: -1., delta_y: 0., x: vp.x + 40., y: vp.y + 20.,
        modifiers: Modifiers::default(),
    }, &mut p.window);
    p.app.tick(&mut p.window);
    assert_eq!(p.eval("[port.scrollLeft,tile.getBoundingClientRect().left].join()"), "-48,-48");
    assert_front(&mut p, 10., 20., "tile", 0x338855);
    assert_eq!(p.eval("port.scrollBy({left:-500}); [port.scrollLeft,tile.getBoundingClientRect().left].join()"), "-96,0");
    assert_eq!(p.eval("port.scrollTo(0,0); tile.scrollIntoView({inline:'nearest',block:'nearest'}); port.scrollLeft"), "-96");
    assert_eq!(p.eval("tile.style.left='-40px'; [port.scrollLeft,port.scrollWidth].join()"), "-40,160");
    assert_eq!(p.eval("port.style.direction='ltr'; [port.scrollLeft,port.scrollWidth].join()"), "0,120");
}

#[test]
fn horizontal_scroll_reversed_flex_rows_can_reach_the_last_item() {
    let mut p = Page::new(r#"<!doctype html><body style="margin:0">
        <div id=port style="display:flex;flex-direction:row-reverse;width:120px;height:60px;overflow:auto">
          <div style="flex:none;width:100px;height:45px"></div>
          <div id=last style="flex:none;width:100px;height:45px;background:#6644cc"></div>
        </div>"#);
    assert_eq!(p.eval(r#"
        var port=document.getElementById('port'),last=document.getElementById('last');
        port.scrollLeft=-1000;
        [port.scrollWidth,port.scrollLeft,last.getBoundingClientRect().left].join()
    "#), "200,-80,0");
    assert_front(&mut p, 12., 18., "last", 0x6644cc);
}

#[test]
fn horizontal_scroll_does_not_move_an_absolute_box_anchored_outside_the_port() {
    let mut p = Page::new(r#"<!doctype html><body style="margin:0">
        <section style="position:relative;width:400px">
            <div id=port style="width:100px;height:60px;overflow:auto">
                <div id=row style="width:260px;height:50px;background:#333344"></div>
                <div id=overlay style="position:absolute;left:70px;top:0;width:60px;height:30px;background:#4466aa"></div>
            </div>
        </section>"#);
    assert_eq!(p.eval(r#"
        var port=document.getElementById('port'),overlay=document.getElementById('overlay');
        port.scrollLeft=80;
        [document.getElementById('row').getBoundingClientRect().left,
         overlay.getBoundingClientRect().left,document.elementFromPoint(112,15).id].join()
    "#), "-80,70,overlay");
    assert_front(&mut p, 112., 15., "overlay", 0x4466aa);
}

#[test]
fn horizontal_scroll_intersection_observer_uses_the_same_clip_as_hit_testing() {
    let mut p = Page::new(r#"<!doctype html><body style="margin:0">
        <div id=port style="width:100px;height:60px;overflow:auto">
          <section style="width:260px;height:50px;position:relative">
            <div id=tile style="position:absolute;left:130px;width:60px;height:40px;background:#77ccaa"></div>
          </section>
        </div>"#);
    p.eval(r#"
        var port=document.getElementById('port'),tile=document.getElementById('tile'),entries=[];
        var io=new IntersectionObserver(([e])=>{
            entries.push([e.intersectionRatio,e.boundingClientRect.left,e.intersectionRect.width].join());
        },{root:port,threshold:[0,0.5,1]});
        io.observe(tile);
    "#);
    p.frame();
    assert_eq!(p.eval("entries[0]"), "0,130,0");
    p.eval("port.scrollLeft=60");
    p.frame();
    assert_eq!(p.eval("entries[1]"), "0.5,70,30");
    assert_front(&mut p, 80., 16., "tile", 0x77ccaa);
    assert_eq!(p.eval("document.elementFromPoint(105,16)===tile"), "false");
    p.eval("port.scrollLeft=100");
    p.frame();
    assert_eq!(p.eval("entries[2]"), "1,30,60");
}

#[test]
fn horizontal_scroll_paints_transformed_canvas_and_clicks_original_coordinates() {
    let mut p = Page::new(r#"<!doctype html><style>
        body{margin:0;background:#556688}
        #port{width:120px;height:80px;overflow:auto;border:2px solid}
        #lane{position:relative;width:320px;height:60px;background:#224477}
        canvas{position:absolute;left:190px;top:10px;transform:scale(1.5);transform-origin:0 0}
        </style><div id=port><div id=lane><canvas width=40 height=30 id=tile></canvas></div></div>
        <script>
          var port=document.getElementById('port'),tile=document.getElementById('tile');
          var ctx=tile.getContext('2d'),clicked='';
          ctx.fillStyle='#22aa77';ctx.fillRect(0,0,40,30);
          tile.onclick=function(e){clicked=[Math.round(e.offsetX),Math.round(e.offsetY)].join()};
          port.scrollLeft=140;
        </script>"#);
    assert_eq!(p.eval("[tile.getBoundingClientRect().left,document.elementFromPoint(67,27).id].join()"), "52,tile");
    assert_front(&mut p, 67., 27., "tile", 0x22aa77);
    assert_front(&mut p, 32., 27., "lane", 0x224477);
    let vp = p.app.chrome_layout.webpage_viewport;
    let (x, y) = (vp.x + 67., vp.y + 27.);
    let modifiers = Modifiers::default();
    let button = ferrum_platform::MouseButton::Left;
    for event in [
        WindowEvent::MouseMove { x, y, modifiers },
        WindowEvent::MouseDown { x, y, button, modifiers },
        WindowEvent::MouseUp { x, y, button, modifiers },
    ] {
        p.app.handle_event(event, &mut p.window);
        p.app.tick(&mut p.window);
    }
    assert_eq!(p.eval("clicked"), "10,10");
    assert_eq!(p.eval("port.scrollLeft=95; [tile.getBoundingClientRect().left,document.elementFromPoint(130,27).id==='tile'].join()"), "97,false");
    assert_front(&mut p, 105., 27., "tile", 0x22aa77);
}

#[test]
fn horizontal_scroll_moves_direct_text_but_not_sticky_or_viewport_fixed_boxes() {
    let mut p = Page::new(r#"<!doctype html><style>
        body{margin:0} #port{width:100px;height:100px;overflow:auto;white-space:nowrap}
        #lane{width:300px;height:50px} #mark{position:sticky;left:0;width:24px;height:24px;background:#ef6789}
        #fixed{position:fixed;left:150px;top:0;width:30px;height:30px;background:#123abc}
        </style><div id=port><span id=txt>abcdefghijklmnopqrstuvwxyz0123456789</span>
        <div id=lane><div id=mark></div><div id=fixed></div></div></div>"#);
    assert_eq!(p.eval(r#"
        var port=document.getElementById('port'), span=document.getElementById('txt');
        var rg=document.createRange(); rg.selectNodeContents(span);
        var before=rg.getBoundingClientRect().left;
        port.scrollLeft=64;
        [span.getBoundingClientRect().left,rg.getBoundingClientRect().left-before,
         document.getElementById('mark').getBoundingClientRect().left,
         document.getElementById('fixed').getBoundingClientRect().left].join()
    "#), "-64,-64,0,150");
    assert_front(&mut p, 10., 32., "mark", 0xef6789);
    assert_front(&mut p, 160., 12., "fixed", 0x123abc);
}

#[test]
fn cssom_metrics_scroll_into_view_and_offsets_follow_the_painted_page() {
    let mut page = Page::new(
        r#"<!doctype html>
        <style>body{margin:0}#box{width:210px;height:90px;overflow-y:auto;border:2px solid black;position:relative;}
        #upper{height:180px;}#entry{height:24px}#tail{height:120px}footer{height:1400px}
        textarea{height:20px;line-height:22px;padding:5px;font-size:16px;border:0;box-sizing:border-box;}</style>
        <div id="box"><div id="upper"></div><div id="entry">Target</div><div id="tail"></div></div>
        <textarea>one
two</textarea><footer></footer>"#,
    );
    assert_eq!(page.eval(r#"
        var box=document.getElementById("box"),entry=document.getElementById("entry"),input=document.querySelector("textarea");
        var scrolls=0;box.addEventListener("scroll",()=>scrolls++);
        [box.clientHeight,box.offsetHeight,box.scrollHeight,entry.offsetTop,entry.offsetParent===box,
         input.scrollHeight>input.clientHeight,document.scrollingElement===document.documentElement,
         document.documentElement.scrollHeight>window.innerHeight].join()
    "#),"90,94,324,180,true,true,true,true");
    assert_eq!(
        page.eval(
            r#"
        entry.scrollIntoView({block:'nearest'});
        [box.scrollTop,entry.getBoundingClientRect().bottom,window.scrollY].join()
    "#
        ),
        "114,92,0"
    );
    assert_eq!(page.eval("scrolls"), "1");
    assert_eq!(page.eval("box.scrollBy({top:10}); box.scrollTop"), "124");
    assert_eq!(page.eval("box.scrollTop=3000;box.scrollTop"), "234");
    assert_eq!(page.eval("box.scrollTo(0,0);box.scrollTop"), "0");
    assert_eq!(
        page.eval("window.scrollTo({top:230});window.scrollBy(0,20);window.scrollY"),
        "250"
    );
    assert_eq!(page.eval("box.getBoundingClientRect().top"), "-250");
}

#[test]
fn painted_popup_receives_clicks_instead_of_link_behind_it() {
    use ferrum_platform::MouseButton;
    let mut page = Page::new(
        r#"<!doctype html><style>body{margin:0}#bar{position:relative;height:40px}
        #options{position:absolute;top:40px;width:340px;z-index:8}
        #option{height:40px;background:white;}a{display:block;height:90px;position:relative;}
        </style><div id="bar"><div><div id="options"><div id="option"><b>rust</b> lang</div></div></div></div>
        <div><a href='#wrong'>Underneath</a></div>
        <script>var selected=''; document.getElementById('options').onclick=function(){selected='option'}</script>"#,
    );
    let vp = page.app.chrome_layout.webpage_viewport;
    let (x, y) = (vp.x + 120., vp.y + 60.);
    let modifiers = Modifiers::default();
    let button = MouseButton::Left;
    for event in [
        WindowEvent::MouseMove { x, y, modifiers },
        WindowEvent::MouseDown {
            x,
            y,
            button,
            modifiers,
        },
        WindowEvent::MouseUp {
            x,
            y,
            button,
            modifiers,
        },
    ] {
        page.app.handle_event(event, &mut page.window);
        page.app.tick(&mut page.window);
        page.app.render_and_present(&mut page.window);
    }
    assert_eq!(page.eval("selected"), "option");
    assert!(!page.app.cur_tab().url.to_string().ends_with("#wrong"));
}

#[test]
fn find_phrase_across_runs_wrapped_lines_and_unicode() {
    let mut page = Page::new(
        r#"<!doctype html><body>
        <div>Web <b>browser</b></div><p style="width:59px">web browser</p>
        <div>HELLO <span>мир</span> и <b>при</b>вет</div>
        <div style="visibility:hidden">web browser</div></body>"#,
    );
    let ctrl = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    page.key(Key::Char('f'), 70, ctrl, None);
    page.type_text("web browser");
    assert_eq!(page.app.cur_tab().search_matches.len(), 2);
    assert_eq!(page.app.cur_tab().search_matches[1].continuation.len(), 1);
    page.key(Key::Enter, 13, Modifiers::default(), None);
    assert_eq!(page.app.cur_tab().active_match, Some(1));
    page.key(
        Key::Enter,
        13,
        Modifiers {
            shift: true,
            ..Default::default()
        },
        None,
    );
    assert_eq!(page.app.cur_tab().active_match, Some(0));
    page.key(Key::Escape, 27, Modifiers::default(), None);
    assert!(page.app.cur_tab().search_matches.is_empty());
    page.key(Key::Char('f'), 70, ctrl, None);
    assert_eq!(page.app.cur_tab().search_matches.len(), 2);
    let tree = page.app.cur_tab().layout.as_ref().unwrap();
    assert_eq!(tree.find_text_matches("hello  \u{a0}МИР").len(), 1);
    assert_eq!(tree.find_text_matches("привет").len(), 1);
}

#[test]
fn new_tab_selects_address_and_switching_clears_stale_suggestions() {
    use ferrum_browser::ui::ActiveFocus;
    let mut page = Page::new("<title>First</title>");
    let first = page.app.cur_tab().url.to_string();
    let ctrl = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    page.key(Key::Char('t'), 84, ctrl, None);
    page.load();
    assert_eq!(page.app.tabs.len(), 2);
    assert_eq!(page.app.focus, ActiveFocus::Omnibox);
    assert_eq!(page.app.window_title(), "New Tab — Ferrum Browser");
    page.type_text("wiki");
    assert_eq!(page.app.omnibox.text, "wiki");
    assert!(!page.app.suggestions.is_empty());
    page.key(Key::Tab, 9, ctrl, None);
    assert_eq!(page.app.omnibox.text, first);
    assert!(page.app.suggestions.is_empty());
    page.key(Key::Char('l'), 76, ctrl, None);
    page.type_text("draft");
    page.key(Key::Char('w'), 87, ctrl, None);
    assert_eq!(page.app.tabs.len(), 1);
    assert_eq!(page.app.omnibox.text, page.app.cur_tab().url.to_string());
}

#[test]
fn history_navigation_keeps_the_document_state_and_scroll() {
    let (url, task) = common::server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return common::response("404 Not Found", "", "");
        }
        assert!(req.starts_with("GET /page "));
        common::response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            r#"<!doctype html><body><input id="field"><div style="height:1800px"></div><div id="bottom">Bottom</div>
          <script>
            var log=[];
            window.onpopstate=e=>{log.push('pop:'+(e.state?.n??'-')+':'+location.pathname)};
            window.onhashchange=e=>{log.push('hash:'+location.hash)};
          </script>"#,
        )
    });
    let mut p = Page::open(&format!("{url}/page"));
    task.join().unwrap();
    let generation = p.app.cur_tab().nav_generation;
    assert_eq!(
        p.eval(
            r#"
        document.getElementById('field').value='remember me';
        const original={n:1};
        history.replaceState(original,'','/start');
        original.n=42;
        scrollTo(0,300);
        [history.length,history.state.n,location.pathname,document.URL===location.href].join('|')
    "#
        ),
        "1|1|/start|true"
    );
    assert!((p.app.cur_tab().scroll_y - 300.).abs() < 1.);
    assert_eq!(p.eval("history.pushState({n:2},'','/other?q=1');scrollTo(0,700); [location.search,history.length,history.state.n].join()"),"?q=1,2,2");
    assert_eq!(p.app.omnibox.text, format!("{url}/other?q=1"));
    p.app.cur_tab_mut().js.as_mut().unwrap().collect_garbage();
    p.key(
        Key::Left,
        37,
        Modifiers {
            alt: true,
            ..Default::default()
        },
        None,
    );
    assert_eq!(
        p.eval("[log.join(),document.getElementById('field').value,history.state.n].join('|')"),
        "pop:1:/start|remember me|1"
    );
    assert_eq!(p.app.omnibox.text, format!("{url}/start"));
    assert!((p.app.cur_tab().scroll_y - 300.).abs() < 1.);
    p.eval("history.forward()");
    assert!((p.app.cur_tab().scroll_y - 700.).abs() < 1.);
    p.eval("location.hash='bottom'");
    assert!(p.app.cur_tab().scroll_y > 900.);
    assert_eq!(p.eval("history.length"), "3");
    p.eval("history.back()");
    assert_eq!(
        p.eval("[location.pathname,location.hash,history.state.n,log.join('/')].join('|')"),
        "/other||2|pop:1:/start/pop:2:/other/hash:#bottom/pop:2:/other/hash:"
    );
    p.eval("history.pushState(null,'','/new')");
    assert!(!p.app.cur_tab().can_go_forward());
    assert_eq!(p.app.cur_tab().nav_generation, generation);
    assert_eq!(
        p.eval(
            r#"
        var results=[];
        try{history.pushState(null,'','https://other.example/')}catch(e){results.push(e.name)}
        try{history.pushState({bad:()=>1},'','/broken')}catch(e){results.push(e.name)}
        [location.pathname,history.length,results.join()].join('|')
    "#
        ),
        "/new|3|SecurityError,DataCloneError"
    );
}

#[test]
fn grid_centers_intrinsic_content_and_svg_resolves_inherited_paint() {
    let mut page = Page::new(
        r##"<!doctype html>
        <body style="margin:0">
        <div id="grid" style="display:grid;width:400px;justify-items:center">
          <div style="width:70px;color:#229944;fill:currentColor">
            <svg id="icon" width="70" height="36" viewBox="0 0 70 36">
              <path d="M0 0H35V36H0Z"/>
              <path fill="#ab3456" d="M35 0H70V36H35Z"/>
            </svg>
          </div>
        </div></body>"##,
    );
    fn sample(page: &Page) -> [u32; 2] {
        let tab = page.app.cur_tab();
        let layout = tab.layout.as_ref().unwrap();
        let doc = tab.doc().unwrap();
        let grid = layout.node_bounds[&doc.get_element_by_id("grid").unwrap()];
        let icon = layout.node_bounds[&doc.get_element_by_id("icon").unwrap()];
        assert!((icon.x - grid.x - 165.).abs() < 1., "{icon:?} vs {grid:?}");
        let vp = page.app.chrome_layout.webpage_viewport;
        [12., 50.].map(|dx| {
            let x = (icon.x + vp.x + dx) as usize;
            let y = (icon.y + vp.y + 16.) as usize;
            page.app.painter.pixels[y * page.app.painter.width as usize + x] & 0xffffff
        })
    }
    assert_eq!(sample(&page), [0x229944, 0xab3456]);
    page.eval("document.getElementById('icon').style.color='#6644ff'");
    page.app.render_and_present(&mut page.window);
    assert_eq!(sample(&page), [0x6644ff, 0xab3456]);
}

#[test]
fn grid_explicit_placement_shares_a_cell_and_bounds_excessive_track_numbers() {
    let p = Page::new(
        r#"<style>body{margin:0}main{display:grid;width:400px;grid-template-columns:100px 300px}
    section{display:grid;grid-column:2;grid-row:1;height:36px}
    </style><main><section id="a"></section><section id="b"></section></main>
    <div style="display:grid"><div style="grid-row:2000000000;grid-column:2147483647">x</div></div>"#,
    );
    let tab = p.app.cur_tab();
    let rect = |name| {
        tab.layout.as_ref().unwrap().node_bounds
            [&tab.doc().unwrap().get_element_by_id(name).unwrap()]
    };
    let (a, b) = (rect("a"), rect("b"));
    assert!(
        (a.x - 100.).abs() < 1. && (a.x - b.x).abs() < 1. && (a.y - b.y).abs() < 1.,
        "{a:?} {b:?}"
    );
}

fn assert_front(page: &mut Page, x: f32, y: f32, id: &str, color: u32) {
    page.app.render_and_present(&mut page.window);
    let vp = page.app.chrome_layout.webpage_viewport;
    let tab = page.app.cur_tab();
    let hit = tab
        .hit_test(vp, vp.x + x, vp.y + y)
        .expect("pointer target");
    let actual = tab.doc().unwrap().get_attribute(hit.node, "id");
    assert_eq!(actual.as_deref(), Some(id));
    let painted = page.app.painter.pixels
        [(vp.y + y) as usize * page.app.painter.width as usize + (vp.x + x) as usize];
    assert_eq!(painted & 0xffffff, color, "painted color at ({x},{y})");
}

#[test]
fn stacking_respects_group_boundaries_clipping_and_viewport_layers() {
    let mut page = Page::new(
        r#"<!doctype html>
      <style>body{margin:0}
      header {position:relative;height:50px;background:white}
      #popup {position:absolute;top:50px;width:200px;height:120px;z-index:8;background:#33ff33}
      #banner {position:relative;z-index:2;background:#ff2222;width:200px;height:200px}
      #veil {position:fixed;left:0;top:0;z-index:4;width:200px;height:300px;background:#2244cc}
      </style><header><div><div><div><div><div><div><div><div id="popup"></div></div></div></div></div></div></div></div></header>
      <main id="banner"></main><div id="veil"></div>"#,
    );
    assert_front(&mut page, 80., 90., "popup", 0x33ff33);
    page.eval("document.querySelector('header').style.isolation='isolate'");
    assert_front(&mut page, 80., 90., "veil", 0x2244cc);
    page.eval("document.getElementById('veil').remove()");
    assert_front(&mut page, 80., 90., "banner", 0xff2222);
    page.eval("document.querySelector('header').style.zIndex='3'");
    assert_front(&mut page, 80., 90., "popup", 0x33ff33);
    page.eval("document.querySelector('header').style.overflow='hidden'");
    assert_front(&mut page, 80., 90., "banner", 0xff2222);
}

#[test]
fn sticky_header_tracks_scroll_until_the_end_of_its_containing_block() {
    let mut page = Page::new(
        r#"<!doctype html><style>body{margin:0}
      #pin{position:sticky;top:10px;height:40px;z-index:1;background:#cc3333}
      #last{height:1200px;background:#999999}
      </style><div style="height:110px"></div><section style="height:300px"><div id="pin"></div></section><div id="last"></div>"#,
    );
    assert_front(&mut page, 40., 115., "pin", 0xcc3333);
    page.eval("scrollTo(0,180)");
    assert_front(&mut page, 40., 15., "pin", 0xcc3333);
    page.eval("scrollTo(0,420)");
    assert_front(&mut page, 40., 15., "last", 0x999999);
}

impl Page {
    fn frame(&mut self) {
        self.app.render_and_present(&mut self.window);
        self.app.tick(&mut self.window);
    }
}
#[test]
fn resize_observer_reports_real_sizes_and_unobserve_stops_delivery() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0"><div id="item" style="width:200px;height:100px;padding:10px;border:2px solid red"></div></body>"#,
    );
    p.eval(r#"
        var item=document.getElementById("item"), events=[];
        var resize=new ResizeObserver(function([e],owner){
            events.push([this===owner,e.target===item,e instanceof ResizeObserverEntry,
                e.contentRect.width,e.contentBoxSize[0].inlineSize,e.borderBoxSize[0].blockSize].join());
        });
        resize.observe(item,{box:"border-box"}); resize.observe(item,{box:"border-box"});
    "#);
    p.frame();
    assert_eq!(p.eval("events.join('/')"), "true,true,true,200,200,124");
    p.app.cur_tab_mut().js.as_mut().unwrap().collect_garbage();
    p.eval("item.style.width='320px'");
    p.frame();
    assert_eq!(p.eval("events[1]"), "true,true,true,320,320,124");
    p.eval("resize.unobserve(item); item.style.width='450px'");
    p.frame();
    assert_eq!(p.eval("events.length"), "2");
}

#[test]
fn intersection_observer_thresholds_use_clipped_geometry_and_nested_scroll() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="box" style="width:200px;height:100px;overflow:auto">
          <div style="height:150px"></div><div id="item" style="height:100px"></div><div style="height:160px"></div>
        </div></body>"#,
    );
    let value=p.eval(r#"
        var item=document.getElementById('item'),box=document.getElementById('box'), log=[];
        var observer=new IntersectionObserver(([entry])=>{
            log.push([entry.target===item,entry.isIntersecting,entry.intersectionRatio,entry.boundingClientRect.top,entry.intersectionRect.height].join());
        },{root:box,threshold:[1,0.5,0]});
        observer.observe(item);
        [observer.root===box,observer.rootMargin,observer.thresholds.join()].join('|')
    "#);
    assert_eq!(value, "true|0px 0px 0px 0px|0,0.5,1");
    p.frame();
    assert_eq!(p.eval("log[0]"), "true,false,0,150,0");
    p.eval("box.scrollTop=75");
    p.frame();
    assert_eq!(p.eval("log[1]"), "true,true,0.25,75,25");
    p.eval("box.scrollTop=85");
    p.frame();
    assert_eq!(p.eval("log.length"), "2");
    p.eval("box.scrollTop=125");
    p.frame();
    assert_eq!(p.eval("log[2]"), "true,true,0.75,25,75");
    p.eval("observer.disconnect();box.scrollTop=0");
    p.frame();
    assert_eq!(p.eval("log.length"), "3");
}

#[test]
fn elements_from_point_follows_visibility_and_sticky_scroll() {
    let mut p = Page::new(
        r#"<!doctype html><style>body{margin:0}
    #sticky{position:sticky;top:4px;height:60px;background:white;z-index:3}
    #overlay{position:fixed;top:0;left:0;width:400px;height:60px;pointer-events:none;z-index:5}
    #behind{height:1800px;position:relative}</style>
    <div style="height:80px"></div><div id="sticky"></div><div id="overlay"></div><div id="behind"></div>"#,
    );
    p.eval("scrollTo(0,280)");
    p.frame();
    assert_eq!(p.eval(r#"
      var ids=document.elementsFromPoint(60,25).map(e=>e.id);
      [document.elementFromPoint(60,25).id,document.querySelector('#sticky').getBoundingClientRect().y,
      ids.slice(0,2).join(),ids.includes('overlay'),document.elementFromPoint(-3,0)===null].join('|')
    "#),"sticky|4|sticky,behind|false|true");
}

#[test]
fn root_margin_prefetches_before_the_target_enters_the_viewport() {
    let mut p = Page::new(
        r#"<body style="margin:0"><div id="spacer"></div><div id="item" style="height:50px"></div></body>"#,
    );
    p.eval("document.getElementById('spacer').style.height=(innerHeight+10)+'px'");
    p.frame();
    p.eval(r#"
        var records=[];
        var io=new IntersectionObserver(([e])=>records.push([e.isIntersecting,e.intersectionRect.height].join()),{rootMargin:'25px 0px'});
        io.observe(document.getElementById('item'));
    "#);
    p.frame();
    assert_eq!(p.eval("records.join()"), "true,15");
}

#[test]
fn inspector_and_navigation_timing_use_the_actual_http_cache() {
    let html = "<!doctype html><title>timing</title><link rel=icon href='data:,'>";
    let (base, server) = common::server(2, move |req| {
        if req.starts_with("GET /asset ") {
            common::response("200 OK", "Cache-Control: max-age=600\r\n", "abc")
        } else {
            common::response("200 OK", "Content-Type: text/html\r\nCache-Control: max-age=600\r\n", html)
        }
    });
    let mut page = Page::open(&base);
    assert_eq!(
        page.eval("performance.getEntriesByType('navigation')[0].transferSize"),
        (300 + html.len()).to_string()
    );
    for _ in 0..2 {
        page.eval("var x=new XMLHttpRequest();x.open('GET','/asset',false);x.send();x.responseText");
    }
    let logs: Vec<_> = page.app.cur_tab().net_logs.iter()
        .filter(|entry| entry.url.ends_with("/asset"))
        .map(|entry| (entry.from_cache, entry.transfer_size, entry.size_bytes))
        .collect();
    assert_eq!(logs, [(false, 303, 3), (true, 0, 3)]);
    server.join().unwrap();
}

#[test]
fn navigation_timing_exposes_measured_phases_to_inline_scripts() {
    let (base, server) = common::server(2, |req| {
        if req.starts_with("GET / ") {
            return common::response("302 Found", "Location: /final\r\n", "");
        }
        assert!(req.starts_with("GET /final "));
        std::thread::sleep(Duration::from_millis(25));
        common::response("200 OK", "Content-Type: text/html\r\n", r#"<!doctype html>
          <title>timing</title><script>
            var t=performance.timing, n=performance.getEntriesByType('navigation')[0];
            var names=['fetchStart','domainLookupStart','domainLookupEnd','connectStart',
                       'connectEnd','requestStart','responseStart','responseEnd'];
            var valid=true, prev=0;
            for (const k of names) {
              let relative=t[k]-t.navigationStart;
              performance.mark('sample-'+k,{startTime:relative});
              if (!Number.isInteger(t[k]) || relative<prev || Math.abs(relative-n[k])>1) valid=false;
              prev=relative;
            }
            var rejected=false;
            try {performance.mark('negative',{startTime:-1})} catch(e) {rejected=true}
            document.title=[valid,rejected,n.redirectCount,performance.navigation.redirectCount,
              t.redirectStart>=t.navigationStart,t.redirectEnd===t.fetchStart,
              n.secureConnectionStart,t.secureConnectionStart,n.responseStatus,
              t.responseStart-t.requestStart>=20,performance.getEntriesByType('mark').length].join('/');
          </script>"#)
    });
    let page = Page::open(&base);
    assert_eq!(page.app.cur_tab().title, "true/true/1/1/true/true/0/0/200/true/8");
    server.join().unwrap();
}

#[test]
fn anonymous_flex_whitespace_does_not_reserve_space_in_preformatted_rows() {
    let mut page = Page::new(r#"<style>
        .row, .row>span { display:flex; white-space:pre }
        .row>span+span { white-space:pre-wrap }
        .row i { overflow:hidden; display:flex }
    </style>
    <div class="row">
        <span>
              <b hidden>inactive</b>
              <i></i>
        </span>
        <span>   <i></i>   </span>
        <strong>views</strong>
        <span id="preserved">&nbsp;</span>
    </div>"#);
    assert_eq!(page.eval(r#"
        const row=document.querySelector('.row');
        const views=document.querySelector('strong');
        [views.getBoundingClientRect().left-row.getBoundingClientRect().left,
         document.querySelector('#preserved').offsetWidth>0].join('/')
    "#), "0/true");
}

#[test]
fn independent_flex_and_grid_items_contain_their_first_childs_margin() {
    let mut page = Page::new(r#"<style>
        body{margin:0}
        .card{margin-top:12px}
        .card>div{margin:12px;height:20px}
    </style>
    <section style="display:flex"><div class="card"><div></div></div></section>
    <section style="display:flex;flex-direction:column"><div class="card"><div></div></div></section>
    <section style="display:grid"><div class="card"><div></div></div></section>"#);
    assert_eq!(page.eval(r#"
        Array.from(document.querySelectorAll('.card'),item=>{
            const r=item.getBoundingClientRect();
            return [item.firstElementChild.getBoundingClientRect().top-r.top,r.height].join('/')
        }).join('|')
    "#), "12/44|12/44|12/44");
}

#[test]
fn padded_toolbar_buttons_resolve_normal_and_absolute_percentages_separately() {
    let mut page = Page::new(
        r#"<style>
        body{margin:0}
        .toolbar{display:flex;align-items:center;height:56px}
        .icon{position:relative;width:40px;height:40px;padding:8px;box-sizing:border-box}
        button{width:100%;height:100%;padding:0;border:0;vertical-align:top}
        svg{display:block;width:100%;height:100%}
        .logo{position:relative;width:93px;height:20px;padding:18px 16px}
        .target{position:absolute;inset:0}
        .transformed{position:static;transform:translateX(0)}
        </style><div class="toolbar">
        <div class="icon"><button><svg id="menu"></svg></button><div class="target"></div></div>
        <div class="logo"><svg id="brand"></svg></div>
        <div class="icon transformed"><button><svg id="more"></svg></button></div>
        </div>"#,
    );
    assert_eq!(page.eval(r#"
        ['#menu','#brand','#more','.target'].map(selector=>{
            const r=document.querySelector(selector).getBoundingClientRect();
            return [r.width,r.height,r.y+r.height/2].join('/')
        }).join('|')
    "#), "24/24/28|93/20/28|24/24/28|40/40/28");
}

#[test]
fn parser_scripts_observe_preceding_styles_and_resolved_auto_margins() {
    let (url, server) = common::server(4, |request| {
        if request.starts_with("GET /layout.css ") {
            std::thread::sleep(Duration::from_millis(45));
            return common::response("200 OK", "Content-Type: text/css\r\n",
                "#box{display:flex;width:120px;height:100px} #child{width:20px;height:30px;margin:auto}");
        }
        if request.starts_with("GET /missing.css ") {
            return common::response("404 Not Found", "Content-Type: text/css\r\n", "");
        }
        if request.starts_with("GET /defer.js ") {
            return common::response("200 OK", "Content-Type: text/javascript\r\n",
                "seen.push('defer-'+document.readyState+'-'+getComputedStyle(child).marginRight)");
        }
        common::response("200 OK", "Content-Type: text/html\r\n", r#"<!DOCTYPE html>
            <link rel="icon" href="data:,"><script src="/defer.js" defer></script>
            <div id="box"><div id="child"></div></div>
            <script>var seen=[],box=document.getElementById('box'),child=box.firstElementChild;
                seen.push(getComputedStyle(box).display);</script>
            <link rel="stylesheet" href="/layout.css">
            <script>
                const s=getComputedStyle(child);
                seen.push(document.readyState,getComputedStyle(box).display,
                    s.marginLeft,s.marginRight,s.marginTop,s.marginBottom);
            </script>
            <link rel="stylesheet" href="/missing.css">
            <script>seen.push('after-error')</script>"#)
    });
    let mut page = Page::open(&url);
    server.join().unwrap();
    assert_eq!(page.eval("seen.join()"),
        "block,loading,flex,50px,50px,35px,35px,after-error,defer-interactive-50px");
    assert_eq!(page.eval(r#"box.style.flexDirection='column';
        [s.marginLeft,s.marginRight,s.marginTop,s.marginBottom].join()"#),
        "50px,50px,35px,35px");
}

#[test]
fn inactive_link_and_style_media_do_not_apply_to_the_screen() {
    let (url, server) = common::server(2, |request| {
        if request.starts_with("GET /print.css ") {
            return common::response("200 OK", "Content-Type: text/css\r\n", "#a{width:321px}");
        }
        common::response("200 OK", "Content-Type: text/html\r\n", r#"<!DOCTYPE html>
            <link rel="icon" href="data:,">
            <style>#a{width:100px;height:20px}</style>
            <link rel="stylesheet" media="print" href="/print.css">
            <style media="(min-width: 1300px)">#a{height:50px}</style>
            <div id="a"></div>"#)
    });
    let mut page = Page::open(&url);
    server.join().unwrap();
    assert_eq!(page.eval("var a=document.getElementById('a');[a.offsetWidth,a.offsetHeight].join()"), "100,20");
    assert_eq!(page.eval("document.querySelector('link[media]').media='screen';a.offsetWidth"), "321");
}

#[test]
fn navigation_timing_tracks_events_in_order_without_synthetic_values() {
    let mut page = Page::new(r#"<!doctype html><title>Timing</title><body>Test</body>"#);
    page.frame();
    let marks = page.app.cur_tab().js.as_ref().unwrap().document_milestones();
    let event = |key| marks.iter().find(|(name, _)| *name == key).unwrap().1.unwrap();
    assert!(event("firstPaint").is_finite());
    assert!(event("loadEventEnd") >= event("domContentLoadedEventEnd"));
    assert_eq!(page.eval(r#"
        var nav=performance.getEntriesByType('navigation')[0];
        [nav instanceof PerformanceNavigationTiming,nav.domContentLoadedEventStart>=nav.domInteractive,
        nav.domContentLoadedEventEnd>=nav.domContentLoadedEventStart,
        nav.loadEventStart>=nav.domContentLoadedEventEnd,nav.duration===nav.loadEventEnd,
        nav.duration<=performance.now(),Math.floor(performance.timeOrigin)===performance.timing.navigationStart && Number.isInteger(performance.timing.navigationStart),
        performance.getEntriesByType('paint')[0].name].join()
    "#),"true,true,true,true,true,true,true,first-paint");
}

#[test]
fn external_svg_symbols_share_a_fetch_keep_local_ids_and_inherit_color() {
    let (url, server) = common::server(2, |request| {
        if request.starts_with("GET /icons.svg ") {
            return common::response("200 OK", "Content-Type: image/svg+xml; charset=utf-8\r\n",
                r##"<svg xmlns="http://www.w3.org/2000/svg">
                 <script>document.title='unexpected'</script>
                 <symbol id="tag" viewBox="0 0 10 10"><rect width="10" height="10" fill="currentColor"/></symbol>
                 <symbol id="more" viewBox="0 0 10 10"><use href="#tag"/></symbol>
                 <symbol id="cycle"><use href="#cycle"/></symbol>
                </svg>"##);
        }
        assert!(request.starts_with("GET / "));
        common::response("200 OK", "Content-Type: text/html\r\n",
            r##"<!DOCTYPE html><title>host</title><link rel="icon" href="data:,">
            <body style="margin:0;background:#123456">
            <svg width="170" height="40">
              <defs><symbol id="tag" viewBox="0 0 10 10"><rect width="10" height="10" fill="red"/></symbol></defs>
              <use href="/icons.svg#tag" width="40" height="40" color="#bb4488"/>
              <use xlink:href="./icons.svg#more" x="40" width="40" height="40" color="#669911"/>
              <use href="#tag" x="80" width="40" height="40"/>
              <use href="/icons.svg#cycle" x="120" width="40" height="40"/>
            </svg>"##)
    });
    let page = Page::open(&url);
    server.join().unwrap();
    let vp = page.app.chrome_layout.webpage_viewport;
    let p = &page.app.painter;
    let pixel = |x| p.pixels[(vp.y as usize + 20) * p.width as usize + vp.x as usize + x] & 0xffffff;
    assert_eq!(page.app.cur_tab().title, "host");
    assert_eq!(page.app.cur_tab().net_logs.iter().filter(|r| r.url.ends_with("/icons.svg")).count(), 1);
    assert_eq!([pixel(20usize), pixel(60), pixel(100), pixel(140)],
               [0xbb4488, 0x669911, 0xff0000, 0x123456]);
}

#[test]
fn external_use_rejects_non_svg_content_and_obeys_the_image_policy() {
    let (url, server) = common::server(2, |request| {
        if request.starts_with("GET /bad.svg ") {
            return common::response("200 OK", "Content-Type: text/html\r\n",
                r##"<svg><rect id="paint" width="100" height="100" fill="red"/></svg>"##);
        }
        common::response("200 OK", "Content-Type: text/html\r\n",
            r##"<!DOCTYPE html><link rel="icon" href="data:,"><body style="margin:0;background:#123456">
            <svg width="90" height="30"><use href="/bad.svg#paint"/>
              <use href="https://other.invalid/not-requested.svg#paint"/></svg>"##)
    });
    let page = Page::open(&url);
    server.join().unwrap();
    let vp = page.app.chrome_layout.webpage_viewport;
    let p = &page.app.painter;
    assert_eq!(p.pixels[(vp.y as usize+10)*p.width as usize + vp.x as usize+20] & 0xffffff, 0x123456);
    assert!(!page.app.cur_tab().net_logs.iter().any(|r| r.url.contains("other.invalid")));
    let (url, server) = common::server(1, |_| common::response("200 OK",
        "Content-Type: text/html\r\nContent-Security-Policy: img-src 'none'\r\n",
        r##"<!DOCTYPE html><link rel="icon" href="data:,"><svg><use href="/denied.svg#tag"/></svg>"##));
    let page = Page::open(&url);
    server.join().unwrap();
    assert!(!page.app.cur_tab().net_logs.iter().any(|r| r.url.contains("denied.svg")));
}

#[test]
fn vector_presentation_properties_are_live_in_computed_style() {
    let mut page = Page::new(
        r#"<style>
        svg { --alpha:25%; fill-opacity:var(--alpha); stroke-width:5%; text-anchor:end }
        .axis {dominant-baseline:hanging; stroke-opacity:40%; fill-rule:evenodd}
        </style><svg><text id="label" class="axis">ABC</text></svg>"#,
    );
    page.frame();
    assert_eq!(
        page.eval(r#"
            var label=document.getElementById('label'), cs=getComputedStyle(label);
            [cs.fillOpacity,cs.strokeOpacity,cs.strokeWidth,cs.fillRule,
             cs.getPropertyValue('dominant-baseline'),cs.textAnchor].join()
        "#),
        "0.25,0.4,5%,evenodd,hanging,end"
    );
    assert_eq!(
        page.eval(r#"
            label.style.fillOpacity='initial'; label.style.strokeWidth='2';
            [cs.fillOpacity,cs.strokeWidth,cs.textAnchor].join()
        "#),
        "1,2px,end"
    );
}

#[test]
fn inset_descendants_use_the_final_padding_box_through_static_wrappers() {
    let page = Page::new(
        r#"<style>
    #popup{position:relative;margin:32px;width:400px;padding:12px;border:3px solid}
    .item{height:42px}
    #foot{position:absolute;bottom:0;right:15px;height:20px;width:135px}
    #shade{position:absolute;inset:10% 0 0 0}
    #stick{position:fixed;bottom:6px;left:2px;width:15px;height:15px}
    </style>
    <div id="popup">
        <div class="item"></div>
        <div><div id="foot"></div><div id="shade"></div><div id="stick"></div></div>
        <div class="item"></div>
    </div>"#,
    );
    let tab = page.app.cur_tab();
    let layout = tab.layout.as_ref().unwrap();
    let get = |id: &str| layout.node_bounds[&tab.doc().unwrap().get_element_by_id(id).unwrap()];
    assert!((get("foot").bottom() - get("popup").bottom() + 3.).abs() < 0.5);
    assert!((get("foot").right() - get("popup").right() + 18.).abs() < 0.5);
    assert!((get("shade").height - (get("popup").height - 6.) * 0.9).abs() < 0.5);
    assert!((get("stick").bottom() - layout.viewport_height + 6.).abs() < 0.5);
}

#[test]
fn clamped_text_keeps_inline_runs_and_shows_an_ellipsis_on_overflow() {
    let mut page = Page::new(
        r#"<style>
    .caption{display:-webkit-box;-webkit-box-orient:vertical;
        -webkit-line-clamp:2;width:120px;line-height:20px;overflow:hidden}
    #single{width:40px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
    </style>
    <span class="caption" id="query"><b>клав</b>иатура</span>
    <span class="caption" id="long">one two three four five six seven eight nine ten eleven</span>
    <div id="single">Длинный заголовок</div>"#,
    );
    let tab = page.app.cur_tab();
    let layout = tab.layout.as_ref().unwrap();
    let get = |id: &str| layout.node_bounds[&tab.doc().unwrap().get_element_by_id(id).unwrap()];
    assert!((get("query").height - 20.).abs() < 0.5);
    assert!((get("long").height - 40.).abs() < 0.5);
    for name in ["single", "long"] {
        let b = get(name);
        let (text, rects) =
            layout.extract_selected_text((b.x, b.y), (b.right() + 2., b.bottom() - 1.));
        assert!(text.contains('\u{2026}'), "{name}: {text}");
        assert!(
            rects.iter().all(|r| r.right() <= b.right() + 1.),
            "{name}: {rects:?}"
        );
    }
    assert_eq!(
        page.eval("document.getElementById('long').textContent.endsWith('eleven')"),
        "true"
    );
}

#[test]
fn nested_formatting_contexts_stay_within_the_native_stack() {
    for display in ["block", "inline-block", "inline", "flex", "grid"] {
        let html = format!(
            "<style>i{{display:{display}}}</style><div id=\"outer\">{}text{}</div>",
            "<i>".repeat(600),
            "</i>".repeat(600)
        );
        let mut page = Page::new(&html);
        assert_eq!(
            page.eval("document.getElementById('outer').textContent"),
            "text",
            "{display}"
        );
    }
}

#[test]
fn flex_distributes_remaining_space_after_limits_and_keeps_button_text_legible() {
    let page = Page::new(
        r#"<style>
    .row{display:flex;width:300px}
    .row div{flex:1;min-width:0}
    #cap{max-width:80px}
    #button{display:flex;flex-direction:column;align-items:center;justify-content:center;width:52px;padding:0 12px;box-sizing:border-box;height:32px}
    #word{display:-webkit-box;-webkit-line-clamp:1;-webkit-box-orient:vertical;overflow:hidden;text-overflow:ellipsis;font:14px Arial}
    #short{flex:0 0 85px}
    #tail{flex:1 0;margin-left:5px}
    </style>
    <div class="row"><div id="cap">x</div><div id="fill">y</div></div>
    <div class="row"><div id="short">a</div><div id="tail">b</div></div>
    <button id="button"><span id="word">Найти</span></button>"#,
    );
    let tab = page.app.cur_tab();
    let layout = tab.layout.as_ref().unwrap();
    let get = |name: &str| layout.node_bounds[&tab.doc().unwrap().get_element_by_id(name).unwrap()];
    assert!((get("fill").width - 220.).abs() < 0.2, "{:?}", get("fill"));
    assert!((get("tail").width - 210.).abs() < 0.2);
    let w = get("word");
    let b = get("button");
    assert!((w.x + w.width / 2. - b.x - b.width / 2.).abs() < 0.5);
    let (label, _) = layout.extract_selected_text((b.x, b.y), (b.right(), b.bottom() - 1.));
    assert_eq!(label.trim(), "Найти");
}

#[test]
fn styles_and_geometry_follow_synchronous_dom_and_css_edits() {
    let mut p = Page::new(
        r#"
      <style>
        :root{--BrandColor:rgb(9, 70, 60)}
        #wrap{width:400px}
        #thing{display:flex;width:25%;padding:6px;box-sizing:content-box;color:var(--BrandColor)}
        #thing.big{width:50%; color:blue; font-size:20px;align-items:flex-end}
        #thing::after{content:"suffix"}
      </style>
      <div id="wrap"><div id="thing">select</div></div>"#,
    );
    let got=p.eval(r#"
        let thing=document.getElementById('thing'), style=thing.style;
        let css=getComputedStyle(thing);
        let before=[style instanceof CSSStyleDeclaration,css instanceof CSSStyleDeclaration,
          css.display,css.width,thing.offsetWidth,css.color,css.paddingLeft,
          css.getPropertyValue('--BrandColor')].join('|');
        thing.classList.add('big');
        [before,css.width,css.color,css.alignItems,css.fontSize,thing.offsetWidth,thing.getBoundingClientRect().width,getComputedStyle(thing,'::after').content].join('|')
    "#);
    assert_eq!(
        got,
        r#"true|true|flex|100px|112|rgb(9, 70, 60)|6px|rgb(9, 70, 60)|200px|rgb(0, 0, 255)|flex-end|20px|212|212|"suffix""#
    );
    assert_eq!(p.eval(r#"
        style.setProperty('width','75%','important');
        style.setProperty('width','81%','invalid');
        style.marginLeft='12px';
        let result=[style.length,style.item(0),style[1],style.width,style.getPropertyPriority('width'),css.width,css.marginLeft];
        result.push(style.removeProperty('width'),css.width,thing.offsetWidth);result.join('|')
    "#),"2|width|margin-left|75%|important|300px|12px|75%|200px|212");
    assert_eq!(
        p.eval("try{css.width='4px'}catch(e){e.name}"),
        "NoModificationAllowedError"
    );
    assert_eq!(
        p.eval("thing.className='';style.setProperty('--BrandColor','#ff0000');css.color"),
        "rgb(255, 0, 0)"
    );
}

#[test]
fn centered_nonshrinking_group_overflows_evenly_in_a_narrow_row() {
    let p = Page::new(
        "<div id='outer' style='width:200px;display:flex;justify-content:center;margin-left:150px'><div id='child' style='width:280px;flex-shrink:0'>content</div></div>",
    );
    let tab = p.app.cur_tab();
    let layout = tab.layout.as_ref().unwrap();
    let get = |name: &str| layout.node_bounds[&tab.doc().unwrap().get_element_by_id(name).unwrap()];
    assert!((get("outer").x - get("child").x - 40.).abs() < 0.2);
}

#[test]
fn opacity_and_translation_update_paint_and_hit_test_in_place() {
    let mut p = Page::new(
        r#"<!doctype html><style>body{margin:0}</style>
        <div id="chip" style="width:60px;height:40px;background:green"></div>
        <script>
        var chip=document.getElementById('chip');
        var anim=chip.animate([{opacity:0,transform:'translateX(0px)'},{opacity:1,transform:'translateX(200px)'}],{duration:5000,fill:'both'});
        anim.pause();anim.currentTime=0;
        </script>"#,
    );
    p.app.render_and_present(&mut p.window);
    let before = std::rc::Rc::as_ptr(p.app.cur_tab().layout.as_ref().unwrap());
    p.eval("anim.currentTime=2500");
    p.app.render_and_present(&mut p.window);
    let tab = p.app.cur_tab();
    let tree = tab.layout.as_ref().unwrap();
    assert_eq!(before, std::rc::Rc::as_ptr(tree));
    let id = tab
        .js
        .as_ref()
        .unwrap()
        .doc
        .get_element_by_id("chip")
        .unwrap();
    assert!((tree.node_bounds[&id].x - 100.).abs() < 0.1);
    assert!((tab.styles[&id].opacity - 0.5).abs() < 0.01);
    assert_eq!(
        p.eval(
            "document.elementFromPoint(115,20)===chip && document.elementFromPoint(10,20)!==chip"
        ),
        "true"
    );
    p.eval("anim.cancel()");
    p.app.render_and_present(&mut p.window);
    assert_eq!(p.eval("document.elementFromPoint(10,20)===chip"), "true");
}

#[test]
fn floats_keep_their_minimum_and_defer_percentage_caps_until_layout() {
    let mut page = Page::new(
        r#"<style>
          .parent{width:0;clear:both}
          .float{float:left;border-inline:0;border-left:4px solid;border-right:4px solid}
          .item{border-right:5px solid}
          .child{width:80px;height:12px}
        </style>
        <div class="parent"><div class="float" id="raw">
          <div class="item" style="max-width:50%"><div class="child"></div></div></div></div>
        <div class="parent"><div class="float" id="calc">
          <div class="item" style="max-width:calc(40px + 0%)"><div class="child"></div></div></div></div>
        <div class="parent"><div class="float" id="fixed">
          <div class="item" style="max-width:40px"><div class="child"></div></div></div></div>"#,
    );
    assert_eq!(page.eval(r#"
        ['raw','calc','fixed'].map(id=>document.getElementById(id).offsetWidth).join()
    "#), "93,93,53");
}

#[test]
fn empty_anchors_provide_scroll_targets_without_creating_a_phantom_line() {
    let mut page = Page::new(
        r#"<style>
            body{margin:0}
            #port {height:100px;overflow:hidden}
            .item {height:100px;background:#358124}
            .first {background:#fc4b40}
            #decorated {border:1px solid blue}
            #rows {line-height:24px;margin:0}
        </style>
        <div id="port"><div class="item first"></div><span id="anchor"></span><div class="item"></div></div>
        <div id="line"><span id="decorated"></span></div>
        <ul id="rows"><li></li><li></li></ul>
        <script>document.getElementById('anchor').scrollIntoView()</script>"#,
    );
    page.frame();
    assert_eq!(
        page.eval(r#"
            var port=document.getElementById('port');
            [port.scrollHeight,port.scrollTop,document.getElementById('anchor').offsetHeight,
             document.getElementById('line').offsetHeight>0,
             document.getElementById('rows').offsetHeight].join()
        "#),
        "200,100,0,true,48"
    );
}

#[test]
fn hover_repaints_outline_without_changing_the_target_box() {
    let mut page = Page::new(
        r#"<style>body{margin:0}
        #base {background:#123456;width:300px;height:100px}
        #box {position:absolute;left:40px;top:20px;width:70px;height:40px;background:#00bb77}
        #box:hover {outline:3px solid #cc33ff;outline-offset:2px}
        </style><div id="base"><div id="box"></div></div>"#,
    );
    assert_front(&mut page, 36., 36., "base", 0x123456);
    page.hover(55., 32.);
    assert_front(&mut page, 36., 36., "base", 0xcc33ff);
    assert_front(&mut page, 39., 36., "base", 0x123456);
    page.hover(180., 32.);
    assert_front(&mut page, 36., 36., "base", 0x123456);
}

#[test]
fn styled_outlines_paint_outside_the_box_without_affecting_hit_testing() {
    let mut page = Page::new(
        r#"<style>body{margin:0}
        #base {background:#123456;width:300px;height:100px}
        #box {position:absolute;left:40px;top:20px;width:70px;height:40px;
              outline:3px solid currentColor;outline-offset:2px;color:#cc33ff;background:#00bb77}
        </style><div id="base"><div id="box"></div></div>"#,
    );
    assert_front(&mut page, 36., 36., "base", 0xcc33ff);
    assert_front(&mut page, 39., 36., "base", 0x123456);
    assert_front(&mut page, 42., 36., "box", 0x00bb77);
    assert_eq!(page.eval("document.getElementById('box').offsetWidth"), "70");
}

#[test]
fn overflow_clip_on_one_axis_keeps_the_other_visible_and_clickable() {
    let mut page = Page::new(
        r#"<style>body{margin:0}
        #base {width:400px;height:200px;background:#123456}
        .clip {position:absolute;top:50px;left:50px;width:50px;height:50px;overflow-x:clip}
        #vertical {left:220px;overflow-x:visible;overflow-y:clip}
        .child {position:relative;top:-30px;left:-30px;width:110px;height:110px;background:#00bb77}
        </style><div id="base">
        <div class="clip" id="horizontal"><div class="child" id="one"></div></div>
        <div class="clip" id="vertical"><div class="child" id="two"></div></div></div>"#,
    );
    assert_front(&mut page, 75., 30., "one", 0x00bb77);
    assert_front(&mut page, 75., 125., "one", 0x00bb77);
    assert_front(&mut page, 40., 75., "base", 0x123456);
    assert_front(&mut page, 200., 75., "two", 0x00bb77);
    assert_front(&mut page, 290., 75., "two", 0x00bb77);
    assert_front(&mut page, 240., 40., "base", 0x123456);
    assert_eq!(page.eval(r#"
        var clip=document.getElementById('vertical');
        clip.scrollTop=30;clip.scrollTop
    "#), "0");
}

#[test]
fn nested_rounded_overflow_clips_descendants_and_pointer_targets() {
    let mut page = Page::new(
        r#"<style>body{margin:0}
          #back{background:#123456;width:230px;height:200px}
          #outer{width:160px;height:160px;overflow:hidden;border-radius:48px;background:#bb0000}
          #edge{overflow:hidden;width:120px;height:120px;border-radius:0 35px 0 0}
          #picture{position:relative;z-index:8;height:150px;width:160px;background:#00bb77}
        </style><div id=back><div id=outer><div id=edge><div id=picture></div></div></div></div>"#,
    );
    assert_front(&mut page, 3., 4., "back", 0x123456);
    assert_front(&mut page, 116., 3., "outer", 0xbb0000);
    assert_front(&mut page, 57., 12., "picture", 0x00bb77);
    assert_front(&mut page, 145., 80., "outer", 0xbb0000);
    assert_front(&mut page, 185., 80., "back", 0x123456);
    page.eval("document.getElementById('picture').style.cssText='position:fixed;left:0;top:0'");
    assert_front(&mut page, 3., 4., "picture", 0x00bb77);
}

#[test]
fn flex_stretch_resolves_nested_alignment_replaced_boxes_and_intrinsic_columns() {
    let page = Page::new(
        r#"<style>body{margin:0}
          #bar{display:flex;height:72px}
          #logo{display:flex;align-items:center}
          #glyph{width:30px;height:38px}
          #photo{display:flex;flex-direction:column;width:210px;height:280px}
          #image{object-fit:contain;height:100%}
          #overlay{display:flex;justify-content:center}
          #dialog{font:20px/24px Arial;min-width:220px;display:flex;flex-direction:column}
        </style><div id=bar><div id=logo><div id=glyph></div></div></div>
        <div id=photo><img id=image width=300 height=300 style="width:auto"></div>
        <div id=overlay><div id=dialog><span>First label here</span><span>Second label here</span></div></div>"#,
    );
    let tab = page.app.cur_tab();
    let layout = tab.layout.as_ref().unwrap();
    let get = |id: &str| layout.node_bounds[&tab.doc().unwrap().get_element_by_id(id).unwrap()];
    assert!((get("glyph").y - 17.).abs() < 0.1, "{:?}", get("glyph"));
    assert!(
        (get("image").width - 210.).abs() < 0.1,
        "{:?}",
        get("image")
    );
    assert!((get("image").height - 280.).abs() < 0.1);
    assert!(
        (get("dialog").width - 220.).abs() < 0.1,
        "{:?}",
        get("dialog")
    );
}

#[test]
fn responsive_image_decode_tracks_the_selected_source_and_cached_loads() {
    let (site, server) = common::server_bytes(3, |head, _| {
        if head.starts_with("GET / ") {
            return common::response(
                "200 OK",
                "Content-Type: text/html\r\n",
                r#"
            <picture>
              <source media="(min-width: 750px)" srcset="/large.png 2x">
              <img src="/small.png" id="photo">
            </picture>
            <script>
                let img=document.getElementById("photo");
                let other=new Image(), completed=[], events=[];
                other.src="/large.png";
                for(let o of [img,other]) {
                    o.addEventListener('load',()=>events.push(o.naturalWidth));
                    o.decode().then(()=>completed.push(o.naturalHeight));
                }
            </script>"#,
            )
            .into_bytes();
        }
        if head.starts_with("GET /large.png ") {
            let png = ferrum_image::RgbaImage::new(40, 24).encode_png();
            let mut response = format!("HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",png.len()).into_bytes();
            response.extend(png);
            return response;
        }
        assert!(head.starts_with("GET /favicon.ico "), "{head}");
        common::response("404 Not Found", "", "").into_bytes()
    });
    let mut page = Page::open(&site);
    server.join().unwrap();
    assert_eq!(page.eval(r#"[img.complete,img.currentSrc.endsWith('/large.png'),img.naturalWidth,img.naturalHeight,
                other instanceof Image,other instanceof HTMLImageElement,events.sort().join(','),completed.sort().join(',')].join('|')"#),
        "true|true|20|12|true|true|20,40|12,24");
    page.eval(r#"let third = new Image(); third.onload=()=>events.push(3); third.src=other.src;"#);
    page.load();
    page.load();
    assert_eq!(
        page.eval("third.complete+':'+events.length+':'+events[2]"),
        "true:3:3"
    );
}

#[test]
fn lazy_images_wait_until_scrolling_and_invalid_sources_reject_decode() {
    let data = ferrum_net::base64::encode(&ferrum_image::RgbaImage::new(13, 7).encode_png());
    let mut page = Page::new(&format!(
        r#"<div style="height:4000px"></div>
        <img id="late" loading="lazy" width="26" height="14" src="data:image/png;base64,{data}">
        <script>
            const lateImg=document.querySelector('#late');
            const broken=new Image(); var errors=[];
            broken.onerror=()=>errors.push("error");
            broken.src="data:image/png;base64,YWFh";
            broken.decode().catch(e=>errors.push(e.name));
        </script>"#
    ));
    assert_eq!(
        page.eval("lateImg.complete+':'+lateImg.naturalWidth"),
        "false:0"
    );
    assert_eq!(
        page.eval("broken.complete+':'+errors.sort().join('/')"),
        "true:EncodingError/error"
    );
    page.eval("scrollTo(0,4000)");
    page.load();
    assert_eq!(
        page.eval("lateImg.complete+':'+lateImg.naturalWidth+':'+lateImg.width"),
        "true:13:26"
    );
}

#[test]
fn body_overflow_propagates_to_the_viewport_without_clipping_absolute_content() {
    let mut page = Page::new(
        r#"<style>body{margin:0;overflow:hidden}
          #app{position:absolute;left:0;top:0;width:100%;height:1600px;background:#bb0022}
          #dialog{position:fixed;left:70px;top:80px;width:120px;height:100px;background:#00bb77}
        </style><body><div id="app"><div id="dialog"></div></div></body>"#,
    );
    assert_front(&mut page, 20., 15., "app", 0xbb0022);
    assert_front(&mut page, 82., 90., "dialog", 0x00bb77);
    page.app.cur_tab_mut().scroll_by(0., 300.);
    assert_eq!(page.app.cur_tab().scroll_y, 0.);
    assert_eq!(
        page.eval("document.body.style.overflow='hidden visible'; getComputedStyle(document.body).overflowY"),
        "auto"
    );
    page.app.render_and_present(&mut page.window);
    page.app.cur_tab_mut().scroll_by(0., 300.);
    assert!(page.app.cur_tab().scroll_y > 0.);
}

#[test]
fn absolute_descendant_is_clipped_by_its_containing_block() {
    let mut page = Page::new(
        r#"<style>body{margin:0}
          #back{width:280px;height:230px;background:#345678}
          #outer{position:relative;overflow:hidden;width:160px;height:150px}
          #inner{overflow:hidden;height:12px;width:20px}
          #badge{position:absolute;left:0;top:0;width:220px;height:220px;background:#00bb77}
        </style><div id="back"><div id="outer"><div id="inner"><div id="badge"></div></div></div></div>"#,
    );
    assert_front(&mut page, 54., 67., "badge", 0x00bb77);
    assert_front(&mut page, 178., 67., "back", 0x345678);
    assert_front(&mut page, 54., 176., "back", 0x345678);
    page.eval("inner.style.position='relative'");
    // The transparent outer box takes the pointer while revealing the background.
    assert_front(&mut page, 54., 67., "outer", 0x345678);
}

#[test]
fn fixed_dialog_inside_multiple_non_atomic_inline_elements_is_rendered_once() {
    let mut page = Page::new(
        r#"<style>
          body{margin:0}
          #shade{position:fixed;inset:0;background:#222222;z-index:10}
          #dialog{position:fixed;top:10px;left:15px;display:flex;flex-direction:column;
                  width:450px;height:260px;background:#0077cc;z-index:11}
          #host{display:inline;width:0;height:0}
        </style><body><div><span><x-sample id="host"><article id="dialog"></article></x-sample></span></div><div id="shade"></div></body>"#,
    );
    assert_front(&mut page, 60., 52., "dialog", 0x0077cc);
    assert_front(&mut page, 550., 340., "shade", 0x222222);
    assert_eq!(page.eval("dialog.getBoundingClientRect().width"), "450");
}

#[test]
fn max_height_limits_the_scrollable_member_of_a_column_dialog() {
    let mut p = Page::new(
        r#"<style>body{margin:0;overflow:hidden}
      #panel{position:fixed;left:20px;top:30px;display:flex;flex-direction:column;
      box-sizing:border-box;width:400px;max-height:300px;padding:10px}
      #bar{height:40px;flex-shrink:0;background:#153050}
      #pane{overflow-y:auto;background:#ffffff}
      #message{height:500px}
      #action{height:40px;background:#159548}</style>
      <section id="panel"><div id="bar"></div>
      <div id="pane"><div id="message"></div><div id="action"></div></div></section>"#,
    );
    assert_eq!(
        p.eval("[panel.offsetHeight,bar.offsetHeight,pane.clientHeight,pane.scrollHeight].join()"),
        "300,40,240,540"
    );
    let vp = p.app.chrome_layout.webpage_viewport;
    p.app
        .cur_tab_mut()
        .scroll_at(vp, vp.x + 80., vp.y + 150., 0., 1000.);
    p.app.render_and_present(&mut p.window);
    assert_eq!(
        p.eval("[pane.scrollTop, action.getBoundingClientRect().top, window.scrollY].join()"),
        "300,280,0"
    );
    assert_front(&mut p, 80., 300., "action", 0x159548);
    assert_front(&mut p, 80., 60., "bar", 0x153050);
}
#[test]
fn column_shrink_grow_and_auto_margins_resolve_before_child_percentages() {
    let mut p = Page::new(
        r#"<style>
       #stack{display:flex;flex-direction:column;height:300px;row-gap:10px}
       #one,#two{height:200px;min-height:0}
       #two{flex-shrink:2}
       #middle{height:50%}
       </style><main id="stack"><div id="one"></div><div id="two"><div id="middle"></div></div></main>"#,
    );
    assert_eq!(
        p.eval("[one.offsetHeight,two.offsetHeight,middle.offsetHeight].join()"),
        "163,127,63"
    );
    assert_eq!(p.eval("one.style.height='30px';two.style.flex='1 1 0px';[one.offsetHeight,two.offsetHeight,middle.offsetHeight].join()"),"30,260,130");
    assert_eq!(p.eval("two.style.flex='0 0 20px'; two.style.marginTop='auto'; two.getBoundingClientRect().bottom===stack.getBoundingClientRect().bottom"),"true");
}

#[test]
fn inline_intrinsic_width_keeps_collapsed_spaces_across_element_edges() {
    let mut page = Page::new(
        r#"<style>
    .time {display:inline-block;font:16px Arial;white-space:nowrap;overflow:hidden}
    </style><body>
    <div class=time id=one>0:00 / 0:19</div>
    <div class=time id=splitTime><span>0:00</span><span> / </span><span>0:19</span></div>
    <div class=time id=nested>  <span> 0:00 </span> <span><span> / </span></span> <span>0:19  </span></div>
    <div class=time id=separate><span>0:00</span><span> </span>/<span> </span>0:19</div>"#,
    );
    assert_eq!(page.eval(r#"var w=one.getBoundingClientRect().width;
      [w>55,[splitTime,nested,separate].every(e=>Math.abs(e.getBoundingClientRect().width-w)<1)].join(',')"#),"true,true");
}

#[test]
fn absolute_generated_content_is_outside_the_inline_flow() {
    let mut page = Page::new(
        r##"<style>
        body{margin:0}
        .tool{position:relative;display:block;box-sizing:border-box;overflow:hidden;width:40px;height:40px;line-height:40px;padding:0;border:0}
        .tool::before{content:"";position:absolute;display:block;height:32px;width:32px;left:4px;top:4px}
        .tool svg{display:block}
        </style><button class=tool><svg id=icon width=40 height=40><rect width=40 height=40 fill="#22ab63"/></svg></button>"##,
    );
    assert_eq!(page.eval("icon.getBoundingClientRect().y"), "0");
    page.app.render_and_present(&mut page.window);
    let vp = page.app.chrome_layout.webpage_viewport;
    let index = (vp.y as usize + 16) * page.app.painter.width as usize + vp.x as usize + 17;
    assert_eq!(page.app.painter.pixels[index] & 0xffffff, 0x22ab63);
}

#[test]
fn canvas_batches_repaint_at_css_size_and_page_zoom() {
    let mut page = Page::new(
        r#"<style>body{margin:0}canvas{display:block;width:128px;height:64px}</style>
           <canvas id="surface" width="8" height="4"></canvas>
           <script>var pen=document.getElementById('surface').getContext('2d')</script>"#,
    );
    for (i, zoom) in [1.0, 1.5, 0.75, 2.0].into_iter().enumerate() {
        page.app.cur_tab_mut().set_zoom(zoom);
        page.load();
        let (left, right) = if i % 2 == 0 {
            (0xdb2850, 0x18c989)
        } else {
            (0x18c989, 0xdb2850)
        };
        page.eval(&format!(
            "for(var k=0;k<8;k++){{pen.fillStyle=k<4?'#{left:06x}':'#{right:06x}';pen.fillRect(k,0,1,4)}}"
        ));
        assert!(page.app.needs_redraw, "missing canvas invalidation at {zoom}");
        page.app.render_and_present(&mut page.window);
        let vp = page.app.chrome_layout.webpage_viewport;
        let painter = &page.app.painter;
        for (x, color) in [(32., left), (96., right)] {
            let col = (vp.x + x * zoom).round() as usize;
            let row = (vp.y + 32. * zoom).round() as usize;
            assert_eq!(
                painter.pixels[row * painter.width as usize + col] & 0xffffff,
                color,
                "unexpected composited pixel at CSS x={x}, zoom={zoom}"
            );
        }
    }
}

#[test]
fn canvas_cors_taint_propagates_until_a_real_bitmap_reset() {
    use common::{response, server};
    let (images, img_worker) = server(4, |req| {
        let cors = if req.starts_with("GET /private ") {
            ""
        } else {
            "Access-Control-Allow-Origin: *\r\n"
        };
        response(
            "200 OK",
            &format!("Cache-Control: no-store\r\nContent-Type: image/svg+xml\r\n{cors}"),
            r##"<svg width="2" height="2"><rect width="2" height="2" fill="#ff0000"/></svg>"##,
        )
    });
    let (url, worker) = server(3, move |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        if req.starts_with("GET /redirect ") {
            return response("302 Found", &format!("Location: {images}/red\r\n"), "");
        }
        response(
            "200 OK",
            "Content-Type: text/html\r\n",
            &format!(
                r#"<!doctype html>
        <img id="a" src="{images}/red"><img id="b" crossorigin="anonymous" src="{images}/red">
        <img id="denied" crossorigin src="{images}/private"><img id="hop" src="/redirect">
        <canvas width="2" height="2" id="dst"></canvas><canvas width="2" height="2" id="second"></canvas>
        <canvas width="2" height="2" id="gl"></canvas>"#
            ),
        )
    });
    let mut page = Page::open(&url);
    img_worker.join().unwrap();
    worker.join().unwrap();
    page.load();
    assert_eq!(page.eval(r#"
    var find=id=>document.getElementById(id), dst=find('dst'),ctx=dst.getContext('2d'),second=find('second'),
        copy=second.getContext('2d'),gl=find('gl').getContext('webgl');
    var probe=fn=>{try{fn();return 'ok'}catch(e){return e.name+':'+e.code}},pixel=c=>c.getImageData(0,0,1,1).data.join(',');
    ['a','b','denied','hop'].map(n=>find(n).naturalWidth).join('|')"#),"2|2|0|2");
    assert_eq!(
        page.eval("ctx.drawImage(find('b'),0,0);pixel(ctx)"),
        "255,0,0,255"
    );
    assert_eq!(page.eval(r#"
        ctx.drawImage(find('a'),0,0);
        copy.drawImage(dst,0,0);ctx.clearRect(0,0,2,2);
        [()=>pixel(ctx),()=>dst.toDataURL(),()=>dst.toBlob(()=>{}),()=>pixel(copy),
         ()=>gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,gl.RGBA,gl.UNSIGNED_BYTE,find('a')),
         ()=>gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,gl.RGBA,gl.UNSIGNED_BYTE,second)].map(probe).join('|')
    "#),["SecurityError:18";6].join("|"));
    assert_eq!(
        page.eval(
            r#"
        dst.setAttribute('width','2'); second.getAttributeNode('width').value='2';
        [pixel(ctx),pixel(copy),ctx===dst.getContext('2d')].join('|')
    "#
        ),
        "0,0,0,0|0,0,0,0|true"
    );
    assert_eq!(
        page.eval(
            r#"
        ctx.drawImage(find('hop'),0,0);var taint=probe(()=>pixel(ctx));
        dst.removeAttribute('height');
        [taint,dst.height,pixel(ctx)].join('|')
    "#
        ),
        "SecurityError:18|150|0,0,0,0"
    );
}

#[test]
fn canvas_draw_image_resize_and_exports() {
    let mut page = Page::new(r#"<!doctype html><canvas id="c" width="3" height="2"></canvas>"#);
    assert_eq!(page.eval(r#"
      var c=document.getElementById('c'),x=c.getContext('2d'), read=(x0,y)=>x.getImageData(x0,y,1,1).data.join(',');
      [x===c.getContext('2d'),x instanceof CanvasRenderingContext2D,c.getContext('webgl')===null,x.canvas===c,
        typeof document.body.getContext,x.imageSmoothingEnabled].join('|')
    "#),"true|true|true|true|undefined|true");
    assert_eq!(page.eval(r#"
      var a=new Uint8ClampedArray([255,0,0,255,0,255,0,255,0,0,255,255]),src=new ImageData(a,3);
      x.putImageData(src,0,0);
      x.drawImage(c,0,0,2,1,1,0,2,1);
      [src.width,src.height,src instanceof ImageData,src.data===a,x.createImageData(src).data instanceof Uint8ClampedArray,
        read(1,0),read(2,0)].join('|')
    "#),"3|1|true|true|true|255,0,0,255|0,255,0,255");
    assert_eq!(page.eval(r#"
      x.putImageData(src,0,1,3,1,-1,-1);var q=x.getImageData(3,2,-1,-1);
      x.save();x.imageSmoothingEnabled=false;x.translate(0,1);x.drawImage(c,1,0,2,1,2,0,-2,1);x.restore();
      [q.data.join(','),read(0,1),read(1,1),read(2,1),x.imageSmoothingEnabled].join('|')
    "#),"0,0,255,255|255,0,0,255|0,255,0,255|0,0,255,255|true");
    assert_eq!(page.eval(r#"
        var err=fn=>{try{fn();return 'ok'}catch(e){return e.name}},
          tmp=x.getImageData(2147483647,2147483647,2,2);
        [err(()=>x.createImageData(0,2)),err(()=>x.getImageData(0,0,65536,65536)),err(()=>x.putImageData({},0,0)),
        tmp.data[0],c.toDataURL().startsWith('data:image/png;base64,iVBOR')].join('|')
    "#),"IndexSizeError|RangeError|TypeError|0|true");
    assert_eq!(
        page.eval(
            r#"
        var output='pending';c.toBlob(b=>{output=b.type+'|'+(b.size>20)});
        c.width=0;[output,c.width,c.toDataURL()].join('|')
    "#
        ),
        "pending|0|data:,"
    );
    page.app
        .cur_tab_mut()
        .js
        .as_mut()
        .unwrap()
        .collect_garbage();
    page.app.tick(&mut page.window);
    assert_eq!(page.eval("output"), "image/png|true");
    assert_eq!(page.eval("c.width=3; read(0,0)"), "0,0,0,0");
}

#[test]
fn fullscreen_requires_trusted_input_and_keeps_an_exit_strip() {
    let mut p = Page::new(
        r##"<!doctype html>
        <style>body{margin:0}#box{width:150px;height:40px;margin:10px;background:blue}
          #box:fullscreen{background:#157349}#cover{position:fixed;z-index:50;inset:100px 0 0;background:red}</style>
        <div style="height:80px;overflow:hidden"><div id="box"></div></div><div id="cover"></div>
        <script>
        var box=document.getElementById('box'), notices=[],outcomes=[];
        document.addEventListener("fullscreenerror",e=>notices.push("err:"+e.target.id));
        document.addEventListener("fullscreenchange",e=>notices.push(e.target.id+":"+document.fullscreen));
        function start(){box.requestFullscreen().then(()=>outcomes.push('ok')).catch(e=>outcomes.push(e.name))}
        box.onclick=start;
        document.addEventListener("keydown",e=>{if(e.key==="f")start();e.preventDefault()});
        </script>"##,
    );
    assert_eq!(p.eval("box.click();[navigator.userActivation.isActive,document.fullscreenEnabled,document.fullscreenElement===null].join('|')"),"false|true|true");
    p.frame();
    assert!(!p.app.is_fullscreen());
    assert_eq!(p.eval("[outcomes,notices].join('|')"), "TypeError|err:box");
    let y = p.app.chrome_layout.webpage_viewport.y + 20.;
    for down in [true, false] {
        let button = ferrum_platform::MouseButton::Left;
        let modifiers = Modifiers::default();
        p.app.handle_event(
            if down {
                WindowEvent::MouseDown {
                    button,
                    x: 30.,
                    y,
                    modifiers,
                }
            } else {
                WindowEvent::MouseUp {
                    button,
                    x: 30.,
                    y,
                    modifiers,
                }
            },
            &mut p.window,
        );
    }
    p.frame();
    assert!(p.app.is_fullscreen());
    assert_eq!(p.eval("var r=box.getBoundingClientRect();[document.fullscreenElement===box,box.matches(':fullscreen'),r.left,r.top,r.width,r.height,innerWidth,innerHeight].join('|')"),"true|true|0|0|1000|728|1000|728");
    assert_front(&mut p, 870., 519., "box", 0x157349);
    assert_eq!(p.eval("start();[navigator.userActivation.hasBeenActive,navigator.userActivation.isActive].join('|')"),"true|false");
    assert_eq!(p.eval("outcomes.join()"), "TypeError,ok,TypeError");
    p.key(Key::Escape, 27, Modifiers::default(), None);
    p.frame();
    assert!(!p.app.is_fullscreen());
    assert_eq!(p.eval("[notices.join(),document.fullscreenElement===null,box.matches(':fullscreen')].join('|')"),"err:box,box:true,err:box,box:false|true|false");
    assert_front(&mut p, 30., 20., "box", 0x0000ff);
    p.key(Key::Char('f'), 70, Modifiers::default(), None);
    p.frame();
    assert!(p.app.is_fullscreen());
    p.app.handle_event(
        WindowEvent::MouseDown {
            button: ferrum_platform::MouseButton::Left,
            x: 960.,
            y: 14.,
            modifiers: Modifiers::default(),
        },
        &mut p.window,
    );
    p.frame();
    assert!(!p.app.is_fullscreen());
    assert_eq!(p.eval("document.fullscreenElement===null"), "true");
}

#[test]
fn fullscreen_exits_on_disconnect_blur_and_navigation_shortcuts() {
    let mut p = Page::new(
        r#"<body><div id="h"></div><script>
        var h=document.getElementById('h'),s=h.attachShadow({mode:'open'}),f=document.createElement('div');s.appendChild(f);
        window.addEventListener('keydown',e=>{if(e.key==='f')f.requestFullscreen()});
    </script>"#,
    );
    p.key(Key::Char('f'), 70, Modifiers::default(), None);
    p.frame();
    assert!(p.app.is_fullscreen());
    assert_eq!(p.eval("[document.fullscreenElement===h,s.fullscreenElement===f,h.matches(':fullscreen'),f.matches(':fullscreen')].join()"),"true,true,true,true");
    p.eval("f.remove()");
    p.frame();
    assert!(!p.app.is_fullscreen());
    p.eval("s.appendChild(f)");
    p.key(Key::Char('f'), 70, Modifiers::default(), None);
    p.frame();
    assert!(p.app.is_fullscreen());
    p.app
        .handle_event(WindowEvent::FocusChanged(false), &mut p.window);
    p.frame();
    assert!(!p.app.is_fullscreen());
    p.app
        .handle_event(WindowEvent::FocusChanged(true), &mut p.window);
    p.key(Key::F11, 122, Modifiers::default(), None);
    p.frame();
    assert!(p.app.is_fullscreen());
    assert_eq!(p.eval("document.fullscreen"), "false");
    p.key(
        Key::Char('l'),
        76,
        Modifiers {
            ctrl: true,
            ..Default::default()
        },
        None,
    );
    p.frame();
    assert!(!p.app.is_fullscreen());
    assert_eq!(p.app.focus, ferrum_browser::ui::ActiveFocus::Omnibox);
}

#[test]
fn fullscreen_policy_applies_before_the_first_script() {
    let (url, job) = common::server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            common::response("204 No Content", "", "")
        } else {
            common::response(
                "200 OK",
                "Content-Type: text/html\r\nPermissions-Policy: camera=(), fullscreen=()\r\n",
                "<body><script>var supported=document.fullscreenEnabled;document.onkeydown=()=>document.body.requestFullscreen()</script>",
            )
        }
    });
    let mut p = Page::open(&url);
    job.join().unwrap();
    assert_eq!(p.eval("supported"), "false");
    p.key(Key::Char('f'), 70, Modifiers::default(), None);
    p.frame();
    assert!(!p.app.is_fullscreen());
}

#[test]
fn fullscreen_notification_dimensions_are_current_during_callbacks() {
    let mut p = Page::new(
        r##"<!doctype html><style>body{margin:0}#screen{width:80vw;height:50vh}</style>
        <div id="screen"></div><script>
          var s=document.getElementById("screen"),sizes=[];
          function record(k){sizes.push([k,innerWidth,innerHeight,s.offsetWidth,s.offsetHeight].join(':'))}
          window.onresize=()=>record("resize");
          document.onfullscreenchange=()=>record("change");
          document.onkeydown=()=>s.requestFullscreen().then(()=>record("done"));
        </script>"##,
    );
    p.frame();
    assert_eq!(p.eval("s.offsetWidth"), "790");
    p.key(Key::Char('f'), 70, Modifiers::default(), None);
    p.frame();
    assert_eq!(
        p.eval("sizes.join('|')"),
        "resize:1000:728:1000:728|done:1000:728:1000:728|change:1000:728:1000:728"
    );
    p.eval("sizes=[];document.exitFullscreen().then(()=>record('exit'))");
    p.frame();
    assert_eq!(
        p.eval("sizes.join('|')"),
        "resize:988:648:790:324|exit:988:648:790:324|change:988:648:790:324"
    );
}

#[test]
fn resize_observer_uses_current_frame_and_remeasures_descendants() {
    let mut p = Page::new(
        r#"<body style="margin:0">
        <div id="box" style="width:100px;height:100px">
        <div id="child" style="width:50%;height:10px"></div></div>"#,
    );
    p.eval(
        r#"
        var outer=document.querySelector('#box'), inner=document.querySelector('#child');
        var seen=[], sizes=new ResizeObserver(entries=>{
            seen.push(entries.map(e=>e.target.id+'='+e.contentRect.width).join(','));
            if (entries[0].target===outer) inner.style.width='75%';
        });
        requestAnimationFrame(()=>{
            sizes.observe(outer); sizes.observe(inner);
            outer.style.width='240px';
        });
    "#,
    );
    // Read from the same rendering opportunity, without an intervening paint.
    assert_eq!(p.eval("seen.join('/')"), "box=240,child=120/child=180");
    p.frame();
    assert_eq!(p.eval("seen.length"), "2");
}

#[test]
fn resize_observer_defers_same_depth_and_reports_loop() {
    let mut p = Page::new(r#"<div id="box" style="width:100px;height:20px"></div>"#);
    p.eval(
        r#"
        var events=[], item=document.querySelector('#box');
        window.addEventListener("error", e=>{
            if(e instanceof ErrorEvent && e.message.includes("ResizeObserver")) {
                events.push("deferred"); e.preventDefault();
            }
        });
        var sizes=new ResizeObserver(([entry])=>{
            events.push(entry.contentRect.width);
            item.style.width="180px";
        });
        sizes.observe(item);
    "#,
    );
    assert_eq!(p.eval("events.join()"), "100,deferred");
    p.frame();
    assert_eq!(p.eval("events.join()"), "100,deferred,180");
}

#[test]
fn paint_reuses_fresh_geometry_only_until_inputs_change() {
    use std::rc::Rc;
    let mut page = Page::new(
        r#"<style>#chip:hover{height:60px} #chip{height:20px}</style><div id="chip"></div>"#,
    );
    let id = page
        .app
        .cur_tab()
        .doc()
        .unwrap()
        .get_element_by_id("chip")
        .unwrap();
    let mut fonts = ferrum_render::FontSystem::new();
    let tab = page.app.cur_tab_mut();
    let measure = |tab: &mut ferrum_browser::tab::Tab, width: u32| {
        let js = tab.js.as_mut().unwrap();
        let w=js.eval_script(&format!("document.getElementById('chip').style.width='{width}px'; document.getElementById('chip').offsetWidth")).unwrap();
        assert_eq!(w.to_number(), width as f64);
        let tree = js.view.layout.clone().unwrap();
        tab.needs_style_and_layout = true;
        tree
    };
    let fresh = measure(tab, 183);
    tab.ensure_layout(&mut fonts);
    assert!(Rc::ptr_eq(&fresh, tab.layout.as_ref().unwrap()));
    assert_eq!(tab.layout.as_ref().unwrap().node_bounds[&id].width, 183.);
    let prev = measure(tab, 220);
    tab.interaction.hovered.insert(id);
    tab.ensure_layout(&mut fonts);
    assert!(!Rc::ptr_eq(&prev, tab.layout.as_ref().unwrap()));
    assert_eq!(tab.layout.as_ref().unwrap().node_bounds[&id].height, 60.);
    let prev = measure(tab, 205);
    tab.js
        .as_mut()
        .unwrap()
        .doc
        .set_attribute(id, "style", "width:331px");
    tab.ensure_layout(&mut fonts);
    assert!(!Rc::ptr_eq(&prev, tab.layout.as_ref().unwrap()));
    assert_eq!(tab.layout.as_ref().unwrap().node_bounds[&id].width, 331.);
    let prev = measure(tab, 110);
    tab.set_viewport(640., 480., false);
    tab.ensure_layout(&mut fonts);
    assert!(!Rc::ptr_eq(&prev, tab.layout.as_ref().unwrap()));
    assert_eq!(tab.layout.as_ref().unwrap().viewport_width, 640.);
}

#[test]
fn scope_and_relational_selectors_track_live_dom_without_crossing_boundaries() {
    let mut page = Page::new(
        r#"
        <style>.left{width:41px}.left:has(+ .right > .flag){width:88px}</style>
        <main id="base"><div id="left" class="left"></div><div class="right"><b id="child"></b></div></main>"#,
    );
    assert_eq!(
        page.eval(
            r#"
        let base=document.querySelector('main'), x=base.firstElementChild;
        let flags=[base.querySelector(':scope > div:has(+ .right b)')===x,
            x.matches(':scope'),x.closest(':scope#base')===null,
            base.querySelector(':scope > div:has(main b)')===null,x.offsetWidth];
        child.className='flag';
        flags.push(x.offsetWidth);
        child.remove();
        flags.push(x.offsetWidth);
        for(const method of ['querySelector','querySelectorAll','matches','closest']){
            try{x[method](':has(+)')}catch(e){flags.push(e.name)}
        }
        flags.join('|')
    "#
        ),
        "true|true|true|true|41|88|41|SyntaxError|SyntaxError|SyntaxError|SyntaxError"
    );
}

#[test]
fn transformed_hit_bounds_and_layout_sizes_share_reference_box() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="port" style="position:absolute;left:20px;top:10px;overflow:hidden;width:64px;height:64px;border-radius:24px">
            <div id="layer" style="height:32px;width:40px;transform-origin:0 0;scale:2;background:blue">
                <div id="inner" style="position:absolute;top:10px;left:24px;background:red;width:12px;height:8px;transform-origin:0 0;transform:rotate(90deg)"></div>
            </div>
        </div><script>var inner=document.getElementById('inner'), layer=document.getElementById('layer');</script>"#,
    );
    assert_eq!(
        p.eval(
            r#"
        var r=inner.getBoundingClientRect(), css=getComputedStyle(inner);
        [r.left,r.top,r.width,r.height,inner.offsetWidth,inner.offsetHeight,
        css.transform,css.transformOrigin].join('|')
    "#
        ),
        "52|30|16|24|12|8|matrix(0, 1, -1, 0, 0, 0)|0px 0px"
    );
    assert_eq!(p.eval(r#"
        [[60,38],[27,39],[77,38],[21,11],[91,38]].map(p=>document.elementFromPoint(p[0],p[1]).id).join(',')
    "#), "inner,layer,layer,,");
    assert_eq!(
        p.eval(
            r#"
        inner.style.transform='scaleX(0)';
        [inner.getBoundingClientRect().width,document.elementFromPoint(60,38).id].join('/')
    "#
        ),
        "0/layer"
    );
}

#[test]
fn page_edits_move_in_clusters_and_expose_utf16_selection() {
    let mut p = Page::new(r#"<input id="field">"#);
    p.eval("var f=document.getElementById('field');f.focus()");
    p.type_text("ае\u{308}👨‍👩‍👧‍👦🇷🇺👍🏽");
    let normal = Modifiers::default();
    let shift = Modifiers {
        shift: true,
        ..normal
    };
    assert_eq!(p.eval("f.selectionEnd"), "22");
    p.key(Key::Left, 37, normal, None);
    assert_eq!(p.eval("f.selectionEnd"), "18");
    p.key(Key::Backspace, 8, normal, None);
    assert_eq!(p.eval("f.selectionEnd + ':' + f.value"), "14:ае\u{308}👨‍👩‍👧‍👦👍🏽");
    p.key(Key::Left, 37, shift, None);
    assert_eq!(p.eval("f.selectionStart + ':' + f.selectionEnd"), "3:14");
    p.key(Key::Delete, 46, normal, None);
    p.key(Key::Backspace, 8, normal, None);
    assert_eq!(p.eval("f.value + ':' + f.selectionEnd"), "а👍🏽:1");
    p.key(Key::Delete, 46, normal, None);
    assert_eq!(p.eval("f.value"), "а");
    p.type_text(" бета-слово 42");
    let ctrl = Modifiers {
        ctrl: true,
        ..normal
    };
    p.key(Key::Backspace, 8, ctrl, None);
    assert_eq!(p.eval("f.value"), "а бета-слово ");
    p.key(Key::Left, 37, ctrl, None);
    assert_eq!(p.eval("f.selectionStart"), "7");
}

#[test]
fn address_bar_selects_entire_clusters_and_words() {
    let mut bar = ferrum_browser::ui::TextInput::default();
    bar.set_text("поиск: е\u{308}👨‍👩‍👧‍👦");
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    bar.handle_key(Key::Left, shift);
    assert_eq!(bar.selected_text().as_deref(), Some("👨‍👩‍👧‍👦"));
    bar.handle_key(Key::Backspace, Modifiers::default());
    bar.handle_key(Key::Left, shift);
    assert_eq!(bar.selected_text().as_deref(), Some("е\u{308}"));
    bar.insert_str("пример");
    bar.handle_key(
        Key::Left,
        Modifiers {
            ctrl: true,
            ..shift
        },
    );
    assert_eq!(bar.selected_text().as_deref(), Some("пример"));
}

#[test]
fn relative_effects_follow_flex_alignment_without_shifting_the_next_item() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="bar" style="display:flex;width:200px;height:60px;align-items:center">
          <a id="a" style="position:relative;left:5%;top:6px;width:60px;height:20px">
            <b id="b" style="position:absolute;left:3px;top:2px;width:11px;height:9px;background:red"></b>
            <i id="pin" style="position:fixed;left:96px;top:1px;width:10px;height:10px"></i>
          </a>
          <div id="c" style="width:50px;height:20px;transform:translate(4px,-3px)"></div>
          <div id="d" style="width:40px;height:20px"></div>
        </div><div id="below" style="height:10px"></div>"#,
    );
    assert_eq!(p.eval(r#"
        function pos(id){let r=document.getElementById(id).getBoundingClientRect();return [r.left,r.top].join(':')}
        ['a','b','pin','c','d','below'].map(pos).join('/')
    "#),"10:26/13:28/96:1/64:17/110:20/0:60");
    assert_eq!(p.eval("document.elementFromPoint(15,30).id"), "b");
    assert_eq!(p.eval("document.elementFromPoint(15,22).id"), "bar");
}

#[test]
fn relative_inline_offsets_accumulate_on_text_and_atomic_children() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0;font:16px/24px Arial">
    <div><span id="plain">a</span><span id="a" style="position:relative;top:8px;left:10px"><span id="b" style="position:relative;top:-2px">b</span><img id="img" width="12" height="10"></span><span id="tail">c</span></div>
    <div id="next">next</div>"#,
    );
    assert_eq!(p.eval(r#"
        function rect(s){return document.getElementById(s).getBoundingClientRect()}
        const before=rect('img'),tail=rect('tail'),next=rect('next');
        const offset=rect('b').top-rect('plain').top;
        document.getElementById('a').style.position='static';
        [offset, before.x-rect('img').x,before.y-rect('img').y,tail.x-rect('tail').x,next.y-rect('next').y].join('|')
    "#),"6|10|8|0|0");
}

impl Page {
    fn hover(&mut self, x: f32, y: f32) {
        let vp = self.app.chrome_layout.webpage_viewport;
        self.app.handle_event(
            WindowEvent::MouseMove {
                x: vp.x + x,
                y: vp.y + y,
                modifiers: Modifiers::default(),
            },
            &mut self.window,
        );
        self.frame();
    }
}

#[test]
fn pointer_boundaries_preserve_containers_and_update_dom_queries_before_callbacks() {
    let mut page = Page::new(
        r##"<!doctype html>
    <style>body{margin:0}#outer{display:flex;width:240px}#outer>div{width:120px;height:48px}</style>
    <div id="outer"><div id="one"></div><div id="two"></div></div>
    <script>
      var items=[], box=document.getElementById("outer"), inherited=[], hoverState=[];
      box.onmouseenter=function(e){inherited.push("enter:"+e.target.id)};
      box.onmouseleave=function(e){inherited.push("leave:"+e.target.id)};
      for (let name of ["pointerenter","pointerleave","pointerover","pointerout",
                        "mouseenter","mouseleave","mouseover","mouseout","pointermove","mousemove"]) {
         document.addEventListener(name,function(e){
            if(!e.target.id)return;
            items.push([e.type,e.target.id,e.relatedTarget?.id ?? "-",+e.bubbles,+e.composed].join(":"));
            if(name==="mouseover"){
               hoverState.push([document.querySelector("#outer > :hover")?.id,
                 e.target.closest("#outer:hover")===box,box.matches(":hover"),
                 document.querySelectorAll("#outer :hover").length].join(":"));
            }
         },true);
      }
    </script>"##,
    );
    page.hover(55., 20.);
    assert_eq!(page.eval("hoverState.join()"), "one:true:true:1");
    page.eval("items.length=0");
    page.hover(155., 20.);
    assert_eq!(
        page.eval("items.join(',')"),
        concat!(
            "pointerout:one:two:1:1,pointerleave:one:two:0:0,pointerover:two:one:1:1,pointerenter:two:one:0:0,",
            "mouseout:one:two:1:1,mouseleave:one:two:0:0,mouseover:two:one:1:1,mouseenter:two:one:0:0,",
            "pointermove:two:-:1:1,mousemove:two:-:1:1"
        )
    );
    assert_eq!(
        page.eval("hoverState.join()"),
        "one:true:true:1,two:true:true:1"
    );
    page.hover(165., 20.);
    assert_eq!(page.eval("inherited.join()"), "enter:outer");
    // Crossing the address bar and exiting the window must yield one leave.
    page.hover(160., -50.);
    page.hover(-1., -120.);
    assert_eq!(page.eval("inherited.join()"), "enter:outer,leave:outer");
    assert_eq!(page.eval("document.querySelector(':hover')"), "null");
}

#[test]
fn stationary_pointer_retargets_after_scrolling_without_extra_motion() {
    let mut page = Page::new(
        r#"<!doctype html>
    <style>body{margin:0;height:2000px}div{height:100px}</style>
    <div id="a"></div><div id="b"></div>
    <script>var order=[];
        document.onmouseover=e=>order.push(e.target.id);
        document.onmousemove=()=>order.push('move');
    </script>"#,
    );
    page.hover(70., 40.);
    page.app.cur_tab_mut().scroll_by(0., 100.);
    page.frame();
    assert_eq!(page.eval("order.join()"), "a,move,b");
    assert_eq!(page.eval("document.querySelector('div:hover').id"), "b");
}

#[test]
fn canceled_pointerdown_suppresses_compatibility_buttons_but_keeps_click_and_boundaries() {
    use ferrum_platform::MouseButton;
    let mut page = Page::new(
        r#"<!doctype html><style>body{margin:0}div{height:80px}</style>
    <div id="box" tabindex="0"></div>
    <script>
      var result=[], el=document.getElementById('box');
      for (let k of ['pointerdown','mousedown','mousemove','pointermove','mouseup','pointerup','click','mouseout']){
        el.addEventListener(k,e=>{
           if(k==='pointerdown')e.preventDefault();
           result.push([e.type,+el.matches(':active'),e.button,e.buttons,e.pressure].join('/'))
        })
      }
    </script>"#,
    );
    let vp = page.app.chrome_layout.webpage_viewport;
    let (x, y) = (vp.x + 55., vp.y + 24.);
    let modifiers = Modifiers::default();
    let button = MouseButton::Left;
    for event in [
        WindowEvent::MouseDown {
            x,
            y,
            button,
            modifiers,
        },
        WindowEvent::MouseMove {
            x: x + 3.,
            y,
            modifiers,
        },
        WindowEvent::MouseUp {
            x: x + 3.,
            y,
            button,
            modifiers,
        },
    ] {
        page.app.handle_event(event, &mut page.window);
    }
    page.hover(61., 125.);
    assert_eq!(
        page.eval("result.join(',')"),
        "pointerdown/1/0/1/0.5,pointermove/1/-1/1/0.5,pointerup/0/0/0/0,click/0/0/0/0,mouseout/0/0/0/"
    );
}

#[test]
fn querying_dynamic_pseudo_classes_never_exposes_visited_urls() {
    let mut page =
        Page::new(r#"<!doctype html><a href="/private" id="link">link</a><input id="field">"#);
    page.app
        .cur_tab_mut()
        .js
        .as_mut()
        .unwrap()
        .view
        .sources
        .interaction
        .visited_hrefs
        .insert("/private".to_owned());
    assert_eq!(
        page.eval(
            r#"document.getElementById('field').focus();
        [document.querySelector(':visited'),document.querySelector('a:link').id,
         document.querySelector(':focus').id,document.body.matches(':focus-within')].join(',')"#
        ),
        ",link,field,true"
    );
}

#[test]
fn legacy_box_orientation_does_not_override_modern_flex_or_trigger_clamping() {
    let mut p = Page::new(
        r#"<!doctype html>
    <style>
        body {margin:0}
        .rating {display:flex;align-items:center;height:20px;font:14px/16px Arial}
        .rating>span{display:inline-flex;align-items:center;gap:3px;}
        .rating span{-webkit-box-orient:vertical}
        .icon {height:14px;width:14px;background:orange;}
        #modern,#legacy,#plain{width:90px;font:14px/20px Arial;-webkit-box-orient:vertical;-webkit-line-clamp:1}
        #modern{display:-webkit-box;display:flex}
        #legacy{display:-webkit-box}
        #plain{display:inline-flex}
        i{display:block;width:32px;height:18px}
    </style>
    <div class="rating"><span id="score"><span class="icon"></span>4.9</span></div>
    <div id="modern"><i></i><i></i></div>
    <div id="legacy">alpha beta gamma delta</div>
    <span id="plain"><i></i><i></i></span>
    "#,
    );
    assert_eq!(
        p.eval(
            r#"
       function row(id){
          let el=document.getElementById(id);
          let a=el.firstChild.getBoundingClientRect(), b=el.lastChild.getBoundingClientRect();
          return a.y==b.y && a.right<=b.x;
       }
       [row('modern'),row('plain'),document.getElementById('legacy').offsetHeight,
        document.getElementById('score').offsetHeight<=20].join('|')
    "#
        ),
        "true|true|20|true"
    );
}

#[test]
fn cyclic_replaced_width_can_shrink_without_losing_its_max_content_ratio() {
    let mut p = Page::new(
        r#"<!doctype html>
    <style>
      body{margin:0}
      .row {display:flex;width:600px}
      .brand {display:flex;align-items:center;margin-right:20px}
      .rest {width:100%;min-width:0}
      svg {display:block;width:100%;height:40px}
      #constrained svg {min-height:38px}
    </style>
    <div class="row"><div class="brand"><div><svg width="200" height="40"></svg></div></div><div class="rest"></div></div>
    <div id="constrained" class="row"><div class="brand"><div><svg width="200" height="40"></svg></div></div><div class="rest"></div></div>
    "#,
    );
    // 220px + 600px. Shrink weights exclude the 20px non-shrinkable margin.
    assert_eq!(
        p.eval("Array.from(document.querySelectorAll('svg,.rest')).map(el=>el.offsetWidth).join()"),
        "145,435,190,390"
    );
}

#[test]
fn container_queries_use_content_boxes_and_update_on_element_resize() {
    let mut page = Page::new(
        r#"<!doctype html><style>
        #card {container: Product / inline-size; width:264px; padding:16px;
            border: 4px solid; box-sizing:border-box; font-size:14px;}
        #badge{width:10px;height:20px}
        @container product (width>0px){#badge{height:1px}}
        @container Product (15em <= width < 18em) {
            #badge {width:calc(50cqi - 4px)}
        }
        @media (min-width:900px) {
            @container (min-inline-size: 250px) {#badge{width:75cqw}}
        }
    </style><div id="card"><div id="badge"></div></div>"#,
    );
    assert_eq!(
        page.eval(
            r#"
       const card=document.getElementById('card'), badge=document.getElementById('badge');
       function sizes(){return [badge.offsetWidth,badge.offsetHeight].join('/')}
       [getComputedStyle(card).containerName,getComputedStyle(card).containerType,sizes()].join()
    "#
        ),
        "Product,inline-size,108/20"
    );
    assert_eq!(page.eval("card.style.width='360px';sizes()"), "240/20");
    page.frame();
    let tab = page.app.cur_tab();
    let id = tab.doc().unwrap().get_element_by_id("badge").unwrap();
    assert_eq!(tab.layout.as_ref().unwrap().node_bounds[&id].width, 240.);
    assert_eq!(page.eval("card.style.width='180px';sizes()"), "10/20");
}

#[test]
fn nested_containers_choose_independent_axes_and_keep_named_queries_scoped() {
    let mut page = Page::new(
        r#"<!doctype html><style>
        #outer{width:420px;height:240px; container:major / size}
        #inner{width:80px;container-type:inline-size;--variant:large}
        #inner div{width:1px;height:1px}
        @container major (width>400px) and (orientation:landscape) {#inner{width:200px}}
        @container (width>350px){#inner div{width:500px}}
        @container (height:240px) and (width:420px) {
           @container (160px < inline-size) {
               #inner div{width:50cqmin;height:50cqmax}
           }
        }
        @container style(--variant: large) {#inner #extra {width:25cqw}}
        @container (aspect-ratio >= 7 / 4) {#inner #extra {height:25cqb}}
    </style><div id="outer"><div id="inner"><div id="part"></div><div id="extra"></div></div></div>"#,
    );
    assert_eq!(page.eval(r#"
        let list=()=>Array.from(document.querySelectorAll('#inner div')).map(e=>e.offsetWidth+'x'+e.offsetHeight).join();
        list()
    "#),"100x120,50x60");
    assert_eq!(
        page.eval("document.getElementById('inner').style.setProperty('--variant','small');list()"),
        "100x120,100x60"
    );
    assert_eq!(
        page.eval("document.getElementById('outer').style.width='390px';list()"),
        "1x1,1x1"
    );
}

#[test]
fn container_units_fallback_and_invalid_query_rules_do_not_leak() {
    let mut page = Page::new(
        r#"<!doctype html><style>
        #a{container-type:size;width:200px}
        #b{width:30px;height:50px}
        #c{width:25cqi;height:25cqh}
        @container missing not (width < 0px){#b{width:44px}}
        @container not (width > garbage){#b{width:45px}}
        @container (width >= 1px) and (width < 900px) or (height > 0) { #b{width:47px} }
        @container (width>=300px) or ((width = 200px) and (max-height:0px)) { #b{height:66px} }
    </style><div id="a"><div id="b"></div></div><div id="c"></div>"#,
    );
    assert_eq!(page.eval(r#"
        let outer=document.getElementById('a'), child=document.getElementById('b'), other=document.getElementById('c');
        [outer.offsetHeight,child.offsetWidth,child.offsetHeight,other.offsetWidth===Math.round(innerWidth/4),other.offsetHeight===Math.round(innerHeight/4)].join()
    "#),"0,30,66,true,true");
}

#[test]
fn tight_text_fields_keep_descenders_and_match_centered_hit_testing() {
    let page = Page::new(
        r#"<!doctype html><style>
        input,textarea{display:block; width:260px; margin:0; padding:10px 0; border:0;
        background:white; color:black; font:italic bold 24px/24px Arial;
        letter-spacing:2px; text-align:center; box-sizing:content-box}
        textarea{height:24px}input{height:48px}
        </style><textarea id=q>gyp</textarea><input id=t value="gyp">"#,
    );
    let tab = page.app.cur_tab();
    let doc = tab.doc().unwrap();
    let layout = tab.layout.as_ref().unwrap();
    let vp = page.app.chrome_layout.webpage_viewport;
    let mut ink = Vec::new();
    for name in ["q", "t"] {
        let id = doc.get_element_by_id(name).unwrap();
        let r = layout.node_bounds[&id];
        let (mut count, mut left, mut right) = (0usize, usize::MAX, 0);
        for y in 0..r.height as usize {
            for x in 0..r.width as usize {
                let pos = (y + (r.y + vp.y) as usize) * page.app.painter.width as usize
                    + x
                    + (r.x + vp.x) as usize;
                if page.app.painter.pixels[pos] & 0xff < 150 {
                    count += 1;
                    left = left.min(x);
                    right = right.max(x);
                }
            }
        }
        assert!(
            count > 50 && (left + right).abs_diff(r.width as usize) < 14,
            "{name}: {count} {left}..{right} {r:?}"
        );
        let mut fonts = ferrum_render::FontSystem::new();
        for (x, expected) in [
            (left as f32 - 5., 0),
            (r.width / 2., 1),
            (right as f32 + 6., 3),
        ] {
            let actual = ferrum_layout::text_control_offset(
                layout,
                &mut fonts,
                id,
                doc.as_element(id).unwrap(),
                (x, 12.),
                1.,
                false,
            )
            .unwrap();
            if expected == 1 {
                assert!((1..=2).contains(&actual));
            } else {
                assert_eq!(actual, expected);
            }
        }
        ink.push(count);
    }
    assert!(
        ink[0].abs_diff(ink[1]) < 5,
        "ink lost at a tight baseline: {ink:?}"
    );
}

#[test]
fn delayed_positioning_preserves_tree_order_for_paint_and_hit_testing() {
    let mut page = Page::new(
        r#"<!doctype html><style>
      body{margin:0} section{width:300px;height:110px}
      #art{background:#204376;position:fixed;left:0;top:0;order:9}
      #query{background:#e7f2f3;position:relative}
      </style><section id="art"></section><section id="query"></section>"#,
    );
    assert_front(&mut page, 30., 30., "query", 0xe7f2f3);
    page.eval("document.body.appendChild(document.querySelector('#art'))");
    assert_front(&mut page, 30., 30., "art", 0x204376);
    page.eval("document.body.style.display='flex';document.querySelector('#query').style.order=1");
    assert_front(&mut page, 30., 30., "query", 0xe7f2f3);
    page.eval("document.querySelector('#art').style.zIndex=1");
    assert_front(&mut page, 30., 30., "art", 0x204376);
}

fn local_pixel(p: &Page, node_id: &str, x: f32, y: f32) -> u32 {
    let tab = p.app.cur_tab();
    let id = tab.doc().unwrap().get_element_by_id(node_id).unwrap();
    let b = tab.layout.as_ref().unwrap().node_bounds[&id];
    let vp = p.app.chrome_layout.webpage_viewport;
    let offset =
        (b.y + vp.y + y) as usize * p.app.painter.width as usize + (b.x + vp.x + x) as usize;
    p.app.painter.pixels[offset] & 0xffffff
}

#[test]
fn hover_updates_inherited_and_direct_svg_paint_in_the_raster_cache() {
    let mut p = Page::new(
        r##"<style>body{margin:0;background:#000}
        #p{width:160px;height:100px;padding:20px;background:#000}
        #p:hover{fill-opacity:0.5}
        #icon:hover rect{fill-opacity:0}
        </style><div id="p"><svg id="icon" width="80" height="60" viewBox="0 0 80 60">
          <rect x="0" y="0" width="80" height="60" fill="#ffffff"/>
        </svg></div>"##,
    );
    p.hover(300., 200.);
    assert_eq!(local_pixel(&p, "icon", 30., 30.), 0xffffff);
    p.hover(5., 5.);
    assert!(matches!(local_pixel(&p, "icon", 30., 30.), 0x7f7f7f | 0x808080));
    p.hover(50., 50.);
    assert_eq!(local_pixel(&p, "icon", 30., 30.), 0);
    p.hover(300., 200.);
    assert_eq!(local_pixel(&p, "icon", 30., 30.), 0xffffff);
}

#[test]
fn svg_presentation_opacity_participates_in_the_css_cascade() {
    let p = Page::new(
        r##"<style>body{background:#000}#solid {opacity:1}</style>
        <svg width="90" height="32" viewBox="0 0 90 32" id="icon" fill="#fff">
          <path opacity=".5" d="M0 0H30V32H0Z"/>
          <path opacity=".5" id="solid" d="M30 0H60V32H30Z"/>
          <path opacity=".5" style="opacity:25%" d="M60 0H90V32H60Z"/>
        </svg>"##,
    );
    let [half, solid, quarter] = [15., 45., 75.].map(|x| local_pixel(&p, "icon", x, 16.));
    assert!((126..=129).contains(&(half & 255)), "{half:06x}");
    assert_eq!(solid, 0xffffff);
    assert!((62..=65).contains(&(quarter & 255)), "{quarter:06x}");
}

#[test]
fn simple_button_text_centers_when_it_fits_and_stays_top_aligned_when_leading_overflows() {
    let p = Page::new(
        r#"<style>button{display:block;background:black;color:white;border:0;padding:0;
        width:140px;height:44px;font:600 15px/44px 'Segoe UI'}</style>
        <button id="a">Найти</button>
        <button id="b" style="line-height:62px">Найти</button>
        <button id="c" style="line-height:12px">Найти</button>"#,
    );
    for (id, target) in [("a", 43i32), ("c", 43i32), ("b", 62i32)] {
        let ink = (0..44)
            .filter(|y| (16..124).any(|x| local_pixel(&p, id, x as f32, *y as f32) & 255 > 70))
            .collect::<Vec<_>>();
        assert!(ink.len() >= 7, "{id}: {ink:?}");
        assert!(
            (ink[0] + ink[ink.len() - 1] - target).abs() <= 6,
            "{id}: {ink:?}"
        );
    }
}

#[test]
fn placeholder_cascade_and_live_value_state_match_pixels_after_native_editing() {
    let mut p = Page::new(
        r#"<style>
        input {--tint:lime;background:black;color:white;border:none;border-radius:0;padding:0;
        height:40px;width:220px;font:20px Arial}
        input:placeholder-shown {color:blue}
        input::placeholder {color:var(--tint);opacity:50%}
        textarea::-webkit-input-placeholder {--ink:red;color:var(--ink)}
        </style><input id="q" placeholder="HHH"><textarea id="b" placeholder="x"></textarea>"#,
    );
    let state = "q.matches(':placeholder-shown')+'|'+getComputedStyle(q).color";
    p.eval("var q = document.getElementById('q');var hint=getComputedStyle(q,'::placeholder')");
    assert_eq!(p.eval(state), "true|rgb(0, 0, 255)");
    assert_eq!(p.eval("hint.color+'|'+hint.opacity"), "rgb(0, 255, 0)|0.5");
    assert_eq!(
        p.eval("getComputedStyle(document.getElementById('b'),'::placeholder').color"),
        "rgb(255, 0, 0)"
    );
    let max = (6..34)
        .flat_map(|y| (0..130).map(move |x| (x, y)))
        .map(|(x, y)| local_pixel(&p, "q", x as f32, y as f32))
        .max()
        .unwrap();
    assert_eq!(max & 0xff00ff, 0, "{max:06x}");
    assert!((118..=129).contains(&(max >> 8)), "{max:06x}");
    p.eval("var seen=[];q.addEventListener('input',()=>seen.push(getComputedStyle(q).color));q.focus()");
    p.type_text("x");
    assert_eq!(p.eval(state), "false|rgb(255, 255, 255)");
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval(state), "true|rgb(0, 0, 255)");
    assert_eq!(
        p.eval("seen.join('|')"),
        "rgb(255, 255, 255)|rgb(0, 0, 255)"
    );
    assert_eq!(
        p.eval("q.value='a';getComputedStyle(q).color"),
        "rgb(255, 255, 255)"
    );
    assert_eq!(
        p.eval("q.setRangeText('',0,1);getComputedStyle(q).color"),
        "rgb(0, 0, 255)"
    );
    assert_eq!(
        p.eval("q.style.setProperty('--tint','blue');hint.color"),
        "rgb(0, 0, 255)"
    );
}

fn click_node(p: &mut Page, name: &str) {
    let tab = p.app.cur_tab();
    let id = tab.doc().unwrap().get_element_by_id(name).unwrap();
    let b = tab.layout.as_ref().unwrap().node_bounds[&id];
    let vp = p.app.chrome_layout.webpage_viewport;
    let (x, y) = (b.x + b.width / 2. + vp.x, b.y + b.height / 2. + vp.y);
    let modifiers = Modifiers::default();
    let button = ferrum_platform::MouseButton::Left;
    for event in [
        WindowEvent::MouseMove { x, y, modifiers },
        WindowEvent::MouseDown {
            x,
            y,
            button,
            modifiers,
        },
        WindowEvent::MouseUp {
            x,
            y,
            button,
            modifiers,
        },
    ] {
        p.app.handle_event(event, &mut p.window);
        p.app.tick(&mut p.window);
        p.app.render_and_present(&mut p.window);
    }
}

fn with_search(template: &str, scripting: bool) -> Page {
    let mut p = Page::open("about:blank");
    p.app.storage.settings.search_template = template.to_owned();
    p.app.storage.settings.js_enabled = scripting;
    p.app
        .open_new_tab(ferrum_net::Url::parse("about:home").unwrap(), true);
    p.load();
    p
}

#[test]
fn start_page_preserves_ordered_get_fields_and_accepts_native_enter_without_js() {
    for scripting in [false, true] {
        let (base, received) = common::server(1, |req| {
            assert!(
                req.starts_with(
                    "GET /results?lang=ru&q=%D1%91+%2B%26a&src=a%26b&lang=fr HTTP/1.1\r\n"
                ),
                "{req}"
            );
            assert!(!req.to_ascii_lowercase().contains("\r\nreferer:"));
            common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                "<title>Результаты</title>",
            )
        });
        let template = format!("{base}/results?lang=ru&q={{query}}&src=a%26b&lang=fr");
        let mut p = with_search(&template, scripting);
        if !scripting {
            let doc = p.app.cur_tab().doc().unwrap();
            assert!(doc.get_elements_by_tag_name(doc.root(), "script").is_empty());
        }
        click_node(&mut p, "term");
        p.type_text("ё +&a");
        if scripting {
            click_node(&mut p, "go");
        } else {
            p.key(Key::Enter, 13, Modifiers::default(), None);
        }
        p.load();
        assert_eq!(
            p.app.cur_tab().title,
            "Результаты",
            "{}",
            p.app.cur_tab().url
        );
        received.join().unwrap();
    }
}

#[test]
fn path_template_keeps_search_text_in_one_component() {
    let (base, received) = common::server(1, |req| {
        assert!(
            req.starts_with("GET /term/a%2Fb+%23%3F?lang=ru HTTP/1.1\r\n"),
            "{req}"
        );
        common::response(
            "200 OK",
            "Content-Type: text/html\r\n",
            "<title>Results</title>",
        )
    });
    let template = format!("{base}/term/{{query}}?lang=ru");
    let mut p = with_search(&template, true);
    click_node(&mut p, "term");
    p.type_text("a/b #?");
    p.key(Key::Enter, 13, Modifiers::default(), None);
    p.load();
    assert_eq!(p.app.cur_tab().title, "Results", "{}", p.app.cur_tab().url);
    received.join().unwrap();
    let p = with_search(&template, false);
    assert!(
        p.app
            .cur_tab()
            .doc()
            .unwrap()
            .get_element_by_id("term")
            .is_none()
    );
}

#[test]
fn start_and_address_bar_reject_unusable_or_unsafe_search_providers() {
    for template in [
        "javascript:void('{query}')",
        "file:///cache/{query}",
        "https://{query}.test/",
        "https://login:password@search.test/?q={query}",
        "https://search.test/without",
        "https://search.test/?q={query}&q={query}",
        "https://search.test/\n?q={query}",
    ] {
        assert_eq!(
            ferrum_net::Url::from_user_input("my query", template).to_string(),
            "about:invalid-url",
            "{template}"
        );
        let p = with_search(template, true);
        let d = p.app.cur_tab().doc().unwrap();
        assert!(
            d.get_elements_by_tag_name(d.root(), "form").is_empty(),
            "{template}"
        );
        // Only the fixed, provider-independent artwork script may remain.
        let scripts = d.get_elements_by_tag_name(d.root(), "script");
        assert_eq!(scripts.len(), 1, "{template}");
        assert!(d.get_attribute(scripts[0], "src").is_none());
        assert_eq!(
            d.text_content(scripts[0]),
            include_str!("../src/pages/start.js")
        );
    }
}

#[test]
fn keyboard_menu_updates_new_tabs_and_returns_to_custom_search_without_network() {
    use ferrum_browser::ui::MenuPage;
    let custom = "https://lookup.test/find?q={query}";
    let mut p = with_search(custom, true);
    let ctrl = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    let ctrl_shift = Modifiers {
        shift: true,
        ..ctrl
    };
    let none = Modifiers::default();
    fn provider(p: &Page) -> String {
        let doc = p.app.cur_tab().doc().unwrap();
        doc.get_attribute(doc.get_element_by_id("term").unwrap(), "placeholder")
            .unwrap()
    }
    assert_eq!(provider(&p), "Search lookup.test");
    p.key(Key::Char(','), 188, ctrl, None);
    assert_eq!(
        p.app.context_menu.as_ref().unwrap().page,
        Some(MenuPage::Preferences)
    );
    p.key(Key::Right, 39, none, None);
    p.key(Key::Down, 40, none, None);
    p.key(Key::Enter, 13, none, None);
    p.load();
    assert_eq!(provider(&p), "Search Google");
    assert_eq!(
        p.app.storage.settings.search_template,
        "https://www.google.com/search?q={query}"
    );
    p.key(Key::Right, 39, none, None);
    p.key(Key::End, 35, none, None);
    p.key(Key::Enter, 13, none, None);
    p.load();
    assert_eq!(provider(&p), "Search lookup.test");
    p.key(Key::Escape, 27, none, None);
    let h = p.app.chrome_layout.webpage_viewport.height;
    p.key(Key::Char('b'), 66, ctrl_shift, None);
    p.load();
    assert!(!p.app.storage.settings.show_bookmark_bar);
    assert_eq!(p.app.chrome_layout.webpage_viewport.height, h + 30.);
    assert!(p.app.chrome_layout.bookmark_chips.is_empty());
    assert!(p.app.context_menu.is_none());
    p.key(Key::Char('o'), 79, ctrl_shift, None);
    p.load();
    assert_eq!(p.app.cur_tab().url.to_string(), "about:bookmarks");
    p.key(Key::Char(','), 188, ctrl, None);
    for _ in 0..3 {
        p.key(Key::Down, 40, none, None);
    }
    p.key(Key::Enter, 13, none, None);
    assert!(!p.app.storage.settings.js_enabled);
    p.key(Key::Escape, 27, none, None);
    p.key(Key::Char('t'), 84, ctrl, None);
    p.load();
    assert!(!p.app.cur_tab().js_enabled);
    assert_eq!(provider(&p), "Search lookup.test");
}

#[test]
fn menu_owns_keyboard_and_mouse_even_when_actions_close_it() {
    use ferrum_browser::ui::{BrowserCommand, ContextMenuAction, MenuPage};
    let mut p = Page::new(
        r#"<input id="q"><script>
    var received=[];document.getElementById('q').focus();
    for(const ev of ['mouseup','mousedown','click','keydown','keyup','wheel']) {
        document.addEventListener(ev,(e)=>received.push(ev))
    }
    </script>"#,
    );
    let none = Modifiers::default();
    let ctrl = Modifiers { ctrl: true, ..none };
    p.key(Key::Char(','), 188, ctrl, None);
    p.key(Key::Unknown(0x11), 17, ctrl, None);
    assert_eq!(
        p.app.context_menu.as_ref().unwrap().page,
        Some(MenuPage::Preferences)
    );
    p.key(Key::Char(','), 188, ctrl, None);
    assert!(p.app.context_menu.is_none());
    p.key(Key::F10, 121, none, None);
    p.key(Key::Down, 40, none, None);
    p.key(Key::Char('x'), 88, none, Some('x'));
    p.key(Key::Escape, 27, none, None);
    assert!(p.app.context_menu.is_none());
    assert_eq!(
        p.eval("received.join(',')+'|'+document.getElementById('q').value"),
        "|"
    );
    fn click(p: &mut Page, area: ferrum_layout::Rect) {
        let (x, y) = (area.x + area.width / 2., area.y + area.height / 2.);
        let modifiers = Modifiers::default();
        let button = ferrum_platform::MouseButton::Left;
        for event in [
            WindowEvent::MouseMove { x, y, modifiers },
            WindowEvent::MouseDown {
                x,
                y,
                button,
                modifiers,
            },
            WindowEvent::MouseUp {
                x,
                y,
                button,
                modifiers,
            },
        ] {
            p.app.handle_event(event, &mut p.window);
            p.app.tick(&mut p.window);
            p.app.render_and_present(&mut p.window);
        }
    }
    let more = p.app.chrome_layout.menu_btn;
    click(&mut p, more);
    assert_eq!(
        p.app.context_menu.as_ref().unwrap().page,
        Some(MenuPage::Main)
    );
    for target in [
        BrowserCommand::Show(MenuPage::Preferences),
        BrowserCommand::BookmarkBar,
    ] {
        let area = p
            .app
            .chrome_layout
            .context_menu_rows
            .iter()
            .find(|(_, a)| *a == ContextMenuAction::Browser(target))
            .unwrap()
            .0;
        click(&mut p, area);
    }
    assert!(!p.app.storage.settings.show_bookmark_bar);
    click(
        &mut p,
        ferrum_layout::Rect {
            x: 26.,
            y: 290.,
            width: 4.,
            height: 4.,
        },
    );
    assert!(p.app.context_menu.is_none());
    assert_eq!(p.eval("received.join(',')"), "");
    p.key(Key::Char('a'), 65, none, Some('a'));
    assert_eq!(p.eval("document.getElementById('q').value"), "a");
    assert_eq!(p.eval("received.join(',')"), "keydown,keyup");
}

fn home_bounds(page: &Page, class: &str) -> ferrum_layout::Rect {
    let tab = page.app.cur_tab();
    let doc = tab.doc().unwrap();
    let id = *doc
        .get_elements_by_class_name(doc.root(), class)
        .first()
        .unwrap_or_else(|| panic!("missing start page layer {class}"));
    tab.layout.as_ref().unwrap().node_bounds[&id]
}

// Control the document's local Date fields only. Leave the OS clock and the
// renderer's monotonic timer clock alone.
fn home_time(page: &mut Page, hour: u8, minute: u8) {
    page.eval(&format!(
        "Date.prototype.getHours=()=>{hour};Date.prototype.getMinutes=()=>{minute};
         Date.prototype.getSeconds=()=>15;Date.prototype.getMilliseconds=()=>0;"
    ));
    let js = page.app.cur_tab_mut().js.as_mut().unwrap();
    assert_eq!(js.timers.len(), 1);
    js.timers.values_mut().next().unwrap().fire_at_ms = 0.;
    page.load();
}

#[test]
fn start_page_follows_local_clock_across_sunrise_midnight_and_hidden_tabs() {
    use ferrum_browser::storage::ReducedMotionPreference;

    fn sample(page: &mut Page, hour: u8, minute: u8, kind: &str) -> (f32, f32) {
        home_time(page, hour, minute);
        let rect = home_bounds(page, kind);
        assert_eq!(rect, home_bounds(page, "orb"));
        let js = page.app.cur_tab().js.as_ref().unwrap();
        assert_eq!(js.timers.len(), 1);
        assert!(js.raf_queue.is_empty());
        let delay = js.timers.values().next().unwrap().fire_at_ms - js.now_ms();
        assert!((40_000.0..=45_001.0).contains(&delay), "delay={delay}");
        (rect.x + rect.width / 2., rect.y + rect.height / 2.)
    }
    fn center_pixel(page: &Page, (x, y): (f32, f32)) -> u32 {
        let vp = page.app.chrome_layout.webpage_viewport;
        let painter = &page.app.painter;
        painter.pixels[(vp.y + y) as usize * painter.width as usize + (vp.x + x) as usize]
    }

    let mut page = Page::open("about:home");
    page.app.set_reduced_motion(ReducedMotionPreference::Reduce);
    page.load();
    let logo = home_bounds(&page, "logo");
    let dawn = sample(&mut page, 6, 0, "sun");
    let noon = sample(&mut page, 12, 0, "sun");
    let red = center_pixel(&page, noon);
    assert!((red >> 16) & 255 > ((red >> 8) & 255) + 80);
    let dusk = sample(&mut page, 17, 59, "sun");
    assert!(dawn.0 < noon.0 && noon.0 < dusk.0);
    assert!(noon.1 < dawn.1 && noon.1 < dusk.1);
    assert_eq!(sample(&mut page, 18, 0, "moon"), dawn);
    let before = sample(&mut page, 23, 59, "moon");
    let midnight = sample(&mut page, 0, 0, "moon");
    assert_eq!(midnight, noon);
    let silver = center_pixel(&page, midnight);
    assert!(silver & 255 > 170 && (silver >> 8) & 255 > 160);
    assert!(before.0 < midnight.0 && midnight.0 - before.0 < 3.);
    assert_eq!(sample(&mut page, 5, 59, "moon"), dusk);
    assert_eq!(home_bounds(&page, "logo"), logo);

    page.app
        .open_new_tab(ferrum_net::Url::parse("about:blank").unwrap(), true);
    page.load();
    let hidden = page.app.tabs[0].js.as_mut().unwrap();
    assert!(hidden.timers.is_empty());
    hidden
        .eval_script("Date.prototype.getHours=()=>12;Date.prototype.getMinutes=()=>0")
        .unwrap();
    page.app.close_tab(1);
    page.load();
    assert_eq!(home_bounds(&page, "sun"), home_bounds(&page, "orb"));
    assert_eq!(page.app.cur_tab().js.as_ref().unwrap().timers.len(), 1);
}

#[test]
fn start_page_parallax_moves_only_artwork_and_respects_reduced_motion() {
    use ferrum_browser::storage::ReducedMotionPreference;
    use home_bounds as bounds;

    fn pointer(page: &mut Page, x: f32, y: f32) {
        page.app.handle_event(
            WindowEvent::MouseMove {
                x,
                y,
                modifiers: Modifiers::default(),
            },
            &mut page.window,
        );
    }
    fn settle(page: &mut Page) {
        let start = Instant::now();
        loop {
            page.load();
            let frames = &page.app.cur_tab().js.as_ref().unwrap().raf_queue;
            if frames.is_empty() {
                break;
            }
            assert_eq!(frames.len(), 1);
            assert!(
                start.elapsed() < Duration::from_secs(3),
                "parallax did not stop"
            );
            std::thread::sleep(Duration::from_millis(4));
        }
    }

    let mut page = Page::open("about:home");
    page.app.set_reduced_motion(ReducedMotionPreference::Off);
    page.load();
    home_time(&mut page, 9, 30);
    let vp = page.app.chrome_layout.webpage_viewport;
    let sky = bounds(&page, "background");
    let sun = bounds(&page, "sun");
    let mountains = bounds(&page, "mountains");
    let foothills = bounds(&page, "foothills");
    let logo = bounds(&page, "logo");
    let query = bounds(&page, "query");
    let shortcuts = bounds(&page, "shortcuts");

    // Multiple samples before the next frame should use only the last position.
    pointer(&mut page, vp.x + 1., vp.y + 1.);
    pointer(&mut page, vp.right() - 1., vp.bottom() - 1.);
    settle(&mut page);
    let far = bounds(&page, "mountains");
    let near = bounds(&page, "foothills");
    assert!(bounds(&page, "sun").x > sun.x && bounds(&page, "sun").y > sun.y);
    assert!(far.x < mountains.x && far.y < mountains.y);
    assert!(foothills.x - near.x > mountains.x - far.x);
    assert!(foothills.y - near.y > mountains.y - far.y);
    assert!(near.right() >= vp.width && near.bottom() >= vp.height);
    assert_eq!(bounds(&page, "background"), sky);
    assert_eq!(bounds(&page, "logo"), logo);
    assert_eq!(bounds(&page, "query"), query);
    assert_eq!(bounds(&page, "shortcuts"), shortcuts);
    pointer(&mut page, -1., -1.);
    settle(&mut page);
    assert_eq!(bounds(&page, "sun"), sun);
    assert_eq!(bounds(&page, "mountains"), mountains);
    assert_eq!(bounds(&page, "foothills"), foothills);
    assert_eq!(bounds(&page, "logo"), logo);

    pointer(&mut page, vp.x + 1., vp.y + 1.);
    page.app.set_reduced_motion(ReducedMotionPreference::Reduce);
    page.load();
    pointer(&mut page, vp.right() - 1., vp.bottom() - 1.);
    assert!(page.app.cur_tab().js.as_ref().unwrap().raf_queue.is_empty());
    assert_eq!(bounds(&page, "logo"), logo);
    assert_eq!(bounds(&page, "sun"), sun);
    assert_eq!(bounds(&page, "mountains"), mountains);

    // Reproduce Auto on a Windows session requesting reduced motion, even
    // when the test host has system animations enabled. Only artwork opts in.
    page.app.storage.settings.allow_home_motion = true;
    page.app.set_reduced_motion(ReducedMotionPreference::Auto);
    page.load();
    page.app.cur_tab_mut().set_reduced_motion(true);
    page.load();
    home_time(&mut page, 9, 30);
    assert_eq!(
        page.eval("matchMedia('(prefers-reduced-motion: reduce)').matches"),
        "true"
    );
    pointer(&mut page, vp.x + 1., vp.y + 1.);
    settle(&mut page);
    assert_eq!(bounds(&page, "logo"), logo);
    assert!(bounds(&page, "sun").x < sun.x);
    assert!(bounds(&page, "mountains").x > mountains.x);
    assert!(bounds(&page, "foothills").x <= 0.);

    // An explicit Reduce must take precedence over the Auto exception.
    page.app.set_reduced_motion(ReducedMotionPreference::Reduce);
    page.load();
    pointer(&mut page, vp.x + logo.x + 120., vp.y + logo.y + 35.);
    page.load();
    assert_eq!(bounds(&page, "logo"), logo);
    assert!(page.app.cur_tab().js.as_ref().unwrap().raf_queue.is_empty());
}

#[test]
fn new_tab_backdrop_uses_the_whole_viewport_and_normal_tabs_restore_the_gutter() {
    let mut p = Page::open("about:home");
    let cl = &p.app.chrome_layout;
    assert_eq!(cl.webpage_viewport.width, 1000.);
    assert_eq!(cl.scrollbar_track.width, 0.);
    assert_eq!(p.app.cur_tab().viewport_w, 1000.);
    p.app.open_new_tab(ferrum_net::Url::parse("about:demo").unwrap(), true);
    p.load();
    let cl = &p.app.chrome_layout;
    assert_eq!(cl.webpage_viewport.width, 1000. - ferrum_browser::ui::SCROLLBAR_W);
    assert_eq!(cl.scrollbar_track.right(), 1000.);
    p.app.close_tab(1);
    p.load();
    assert_eq!(p.app.chrome_layout.webpage_viewport.width, 1000.);
    p.key(Key::F12, 123, Modifiers::default(), None);
    p.load();
    let cl = &p.app.chrome_layout;
    assert_eq!(cl.webpage_viewport.right(), cl.devtools_rect.x);
}

#[test]
fn toolbar_controls_and_menus_remain_accessible_at_small_window_sizes() {
    for width in [480, 549, 550, 679, 680, 759, 760, 1320] {
        let mut p = Page {
            app: BrowserApp::new_isolated(width, 360, Some("about:home")),
            window: PlatformWindow::new_headless(WindowConfig {
                width,
                height: 360,
                ..Default::default()
            }),
        };
        p.load();
        p.key(Key::F10, 121, Modifiers::default(), None);
        p.load();
        let cl = &p.app.chrome_layout;
        let mut end = 0.;
        for r in [
            cl.back_btn,
            cl.fwd_btn,
            cl.reload_btn,
            cl.home_btn,
            cl.omnibox_rect,
            cl.zoom_out_btn,
            cl.zoom_reset_btn,
            cl.zoom_in_btn,
            cl.find_btn,
            cl.theme_btn,
            cl.devtools_btn,
            cl.menu_btn,
        ] {
            if r.width == 0. {
                continue;
            }
            assert!(
                r.x >= end && r.right() <= width as f32,
                "{width} {end} {r:?}"
            );
            end = r.right();
        }
        assert!(cl.omnibox_rect.width >= 200.);
        assert_eq!(cl.context_menu_rows.len(), 11);
        for (r, _) in &cl.context_menu_rows {
            assert!(
                r.y >= cl.menu_btn.bottom() && r.bottom() <= 360. && r.right() <= width as f32,
                "{r:?}"
            );
        }
    }
}

fn run_named<'a>(page: &'a Page, label: &str) -> &'a ferrum_layout::TextRun {
    fn find<'a>(
        b: &'a ferrum_layout::LayoutNode,
        text: &str,
    ) -> Option<&'a ferrum_layout::TextRun> {
        b.text_runs
            .iter()
            .find(|run| run.text == text)
            .or_else(|| b.children().iter().find_map(|c| find(c, text)))
    }
    find(page.app.cur_tab().layout.as_ref().unwrap().root(), label)
        .unwrap_or_else(|| panic!("no text run {label}"))
}

#[test]
fn inline_block_uses_last_in_flow_baseline_unless_clipped() {
    let p = Page::new(
        r#"<style>
    body{margin:0;font:18px/1.6 'Segoe UI'}
    .label{display:inline-block;width:136px;font-weight:700}
    .label>i{position:absolute;bottom:2px}
    #crop{overflow:hidden;padding:5px;border:1px solid black;margin-bottom:2px}
    #empty{display:inline-block;width:28px;height:30px;margin-bottom:4px}
    </style>
    <div><span class="label">lang</span>ru</div>
    <div><span class="label">first<br>last<i>outside</i></span>after</div>
    <div><span class="label"><div>nested</div><div></div></span>tail</div>
    <div><span class="label" id="crop">inside</span>clip</div>
    <div><span id="empty"></span>end</div>"#,
    );
    let baseline = |label: &str| run_named(&p, label).baseline_y;
    for (a, b) in [("lang", "ru"), ("last", "after"), ("nested", "tail")] {
        assert!(
            (baseline(a) - baseline(b)).abs() < 0.2,
            "{a} {} vs {b} {}",
            baseline(a),
            baseline(b)
        );
    }
    assert!(baseline("last") - baseline("first") > 26.);
    let tab = p.app.cur_tab();
    for (name, label, margin) in [("crop", "clip", 2.), ("empty", "end", 4.)] {
        let id = tab.doc().unwrap().get_element_by_id(name).unwrap();
        let b = tab.layout.as_ref().unwrap().node_bounds[&id];
        assert!(
            (baseline(label) - b.bottom() - margin).abs() < 0.2,
            "{b:?} vs {}",
            baseline(label)
        );
    }
}

#[test]
fn inline_alignment_uses_real_line_height_and_reserves_both_extents() {
    let mut p = Page::new(
        r#"<style>
    body{margin:0;font:16px/20px Arial}
    #up{vertical-align:50%} #down{vertical-align:-9px}
    .badge{display:inline-block;width:14px;height:16px;background:green}
    #mid{vertical-align:middle}
    #above{vertical-align:top}
    #below{vertical-align:bottom}
    </style>
    <div>base <b id="up">raise</b> <span id="down">lower</span></div>
    <div>next</div>
    <div style="line-height:48px">tall<span id="mid" class="badge"></span><span id="above" class="badge"></span><span id="below" class="badge"></span></div>"#,
    );
    let base = run_named(&p, "base").baseline_y;
    assert!((base - run_named(&p, "raise").baseline_y - 10.).abs() < 0.2);
    assert!((base - run_named(&p, "lower").baseline_y + 9.).abs() < 0.2);
    assert!((run_named(&p, "next").rect.y - 39.).abs() < 1.);
    let line = run_named(&p, "tall");
    let tab = p.app.cur_tab();
    let get = |name| {
        tab.layout.as_ref().unwrap().node_bounds
            [&tab.doc().unwrap().get_element_by_id(name).unwrap()]
    };
    assert!((line.rect.y - get("above").y).abs() < 0.2);
    assert!((line.rect.bottom() - get("below").bottom()).abs() < 0.2);
    assert!((line.baseline_y - get("mid").y - 12.).abs() < 1.);
    assert_eq!(
        p.eval("getComputedStyle(document.getElementById('up')).verticalAlign"),
        "50%"
    );
    assert_eq!(
        p.eval("getComputedStyle(document.getElementById('down')).verticalAlign"),
        "-9px"
    );
}

#[test]
fn generated_inline_text_participates_in_flex_width_and_cssom_without_changing_dom() {
    let mut p = Page::new(
        r#"<style>
    .list{display:flex;flex-wrap:wrap;width:105px;font:14px/18px 'Segoe UI'}
    .lead{width:60px;flex-shrink:0}
    .hint{text-wrap:nowrap}
    .hint::before{content:' · ';color:red;font-size:20px}
    .hint::after{content:attr(data-suffix);color:blue}
    .empty::before{content:'Alone';color:red}
    .empty::after{content:'never';display:none}
    </style>
    <div class="list"><span class="lead">Pickup</span><span class="hint" id="label" data-suffix=" today">Free</span></div>
    <div class="empty"></div>"#,
    );
    let first = run_named(&p, "Pickup");
    let bullet = run_named(&p, "·");
    let label = run_named(&p, "Free");
    let suffix = run_named(&p, "today");
    assert!(label.rect.y > first.rect.y + 12.);
    assert!((label.baseline_y - bullet.baseline_y).abs() < 0.1);
    assert!(label.rect.x > bullet.rect.right() + 1.);
    assert!(suffix.rect.x > label.rect.right() + 1.);
    assert_eq!(bullet.style.font_size, 20.);
    assert_eq!(bullet.style.color.to_rgba_array(), [255, 0, 0, 255]);
    assert_eq!(suffix.style.color.to_rgba_array(), [0, 0, 255, 255]);
    assert!(run_named(&p, "Alone").rect.width > 10.);
    assert_eq!(
        p.eval("var el=document.getElementById('label');el.textContent+'|'+el.childNodes.length"),
        "Free|1"
    );
    assert_eq!(
        p.eval("getComputedStyle(el,'::before').color"),
        "rgb(255, 0, 0)"
    );
    assert_eq!(
        p.eval("el.setAttribute('data-suffix',' now');getComputedStyle(el,'::after').content"),
        "\" now\""
    );
}

#[test]
fn generated_text_wraps_once_around_block_children_and_respects_display_none() {
    let p = Page::new(
        r#"<style>
    body {margin:0;font:16px/22px Arial}
    article::before {content:'prefix '}
    article::after {content:' suffix'}
    #empty::before {content:'never';display:none}
    </style><article>start<div>middle</div>end</article><div id="empty"></div>"#,
    );
    let t = |label: &str| run_named(&p, label).rect;
    assert_eq!(t("prefix").y, t("start").y);
    assert!(t("start").x > t("prefix").right());
    assert!(t("middle").y >= t("start").bottom());
    assert!(t("end").y >= t("middle").bottom());
    assert_eq!(t("suffix").y, t("end").y);
    assert!(t("suffix").x > t("end").right());
    let tab = p.app.cur_tab();
    let empty = tab.doc().unwrap().get_element_by_id("empty").unwrap();
    assert_eq!(tab.layout.as_ref().unwrap().node_bounds[&empty].height, 0.);
}

#[test]
fn local_bookmark_filter_tracks_native_input_empty_results_and_clear() {
    let mut p = Page::open("about:bookmarks");
    click_node(&mut p, "filter");
    p.type_text("WiKi");
    let visible = "Array.from(document.querySelectorAll('#items .entry')).filter(e=>e.getBoundingClientRect().height>0).map(e=>e.querySelector('.title').textContent).join('|')";
    let empty = "document.getElementById('no-results').getBoundingClientRect().height>0";
    assert_eq!(p.eval(visible), "Wikipedia Rust");
    assert_eq!(p.eval(empty), "false");
    p.type_text("apple");
    assert_eq!(p.eval(visible), "");
    assert_eq!(p.eval(empty), "true");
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
    assert_eq!(
        p.eval(visible).split('|').count(),
        p.app.storage.bookmarks.len()
    );
    assert_eq!(p.eval(empty), "false");
}

#[test]
fn saved_headings_are_text_and_only_trusted_destinations_are_clickable() {
    let mut p = Page::open("about:blank");
    p.app.storage.bookmarks.clear();
    for (title, url) in [
        (
            "<img src=x onerror='bad=true'>\u{202e}txt",
            "javascript:bad=true",
        ),
        ("bad", "https://user:pass@invalid.test/"),
        ("also bad", "data:text/html,ignored"),
        (
            "valid & safe",
            "https://example.test/doc?q=redacted&k=3#top",
        ),
    ] {
        p.app
            .storage
            .bookmarks
            .push(ferrum_browser::storage::Bookmark {
                title: title.into(),
                url: url.into(),
            });
    }
    p.app
        .open_new_tab(ferrum_net::Url::parse("about:bookmarks").unwrap(), true);
    p.load();
    assert_eq!(
        p.eval("document.querySelectorAll('#items img').length"),
        "0"
    );
    assert_eq!(
        p.eval("document.querySelector('#items .title').textContent"),
        "<img src=x onerror='bad=true'>txt"
    );
    assert_eq!(p.eval("document.querySelectorAll('#items a').length"), "1");
    assert_eq!(
        p.eval("document.querySelector('#items a').getAttribute('href')"),
        "https://example.test/doc?q=redacted&k=3#top"
    );
    let text = p.eval("document.getElementById('items').textContent");
    assert!(!text.contains("redacted") && !text.contains("pass@") && !text.contains("javascript:"));
    p.app.storage.settings.js_enabled = false;
    p.app
        .open_new_tab(ferrum_net::Url::parse("about:bookmarks").unwrap(), true);
    p.load();
    let doc = p.app.cur_tab().doc().unwrap();
    assert!(doc.get_element_by_id("filter").is_none());
    assert!(doc.get_element_by_id("items").is_some());
}

#[test]
fn native_bar_rejects_saved_script_addresses_and_marks_untrusted_text() {
    use ferrum_browser::storage::Bookmark;
    let mut p = Page::open("about:blank");
    p.app.storage.bookmarks = vec![
        Bookmark {
            title: "fox login".into(),
            url: "javascript:void(0)".into(),
        },
        Bookmark {
            title: "fox \u{202e}valid".into(),
            url: "https://example.test/path".into(),
        },
        Bookmark {
            title: "fox inline".into(),
            url: "data:text/plain,fox".into(),
        },
        Bookmark {
            title: "fox auth".into(),
            url: "https://user:pass@example.test/".into(),
        },
    ];
    p.app.render_and_present(&mut p.window);
    let chips = &p.app.chrome_layout.bookmark_chips;
    assert_eq!(chips.len(), 1);
    assert_eq!(chips[0].1, "https://example.test/path");
    p.key(
        Key::Char('l'),
        76,
        Modifiers {
            ctrl: true,
            ..Default::default()
        },
        None,
    );
    p.type_text("fox");
    assert_eq!(
        p.app.suggestions,
        vec![(
            "fox valid".to_owned(),
            "https://example.test/path".to_owned()
        )]
    );
    p.key(
        Key::Char('a'),
        65,
        Modifiers {
            ctrl: true,
            ..Default::default()
        },
        None,
    );
    p.type_text("JaVaScRiPt:void(0)");
    p.key(Key::Enter, 13, Modifiers::default(), None);
    p.load();
    assert_eq!(p.app.cur_tab().url.to_string(), "about:invalid-url");
    p.app.storage.settings.home_url = "javascript:void(0)".into();
    p.key(
        Key::Char('t'),
        84,
        Modifiers {
            ctrl: true,
            ..Default::default()
        },
        None,
    );
    p.load();
    assert_eq!(p.app.cur_tab().url.to_string(), "about:home");
}

#[test]
fn generated_errors_do_not_offer_script_or_credential_retries() {
    use ferrum_browser::i18n::Language;
    use ferrum_browser::pages::generate_error_page;
    for invalid in [
        "javascript:alert(1)",
        "data:text/html,ignored",
        "https://user:password@bad.test/",
    ] {
        let doc = generate_error_page(invalid, "<img>\u{202e}message", false, Language::En);
        assert!(
            !doc.contains("Try again")
                && !doc.contains("<img>")
                && !doc.contains('\u{202e}')
                && !doc.contains("password")
        );
    }
    let doc = generate_error_page(
        "https://example.com/a?one=1&two=2",
        "failed",
        true,
        Language::En,
    );
    assert!(doc.contains(r#"href="https://example.com/a?one=1&amp;two=2""#));
}

#[test]
fn editing_a_long_address_uses_the_painted_scroll_offset() {
    let mut p = Page::open("about:blank");
    p.key(
        Key::Char('l'),
        76,
        Modifiers {
            ctrl: true,
            ..Default::default()
        },
        None,
    );
    let long = format!("https://example.test/path/{}", "w".repeat(198));
    p.app.omnibox.set_text(&long);
    let click_near_end = |p: &mut Page| {
        let r = p.app.chrome_layout.omnibox_rect;
        let x = r.x + r.width - 53.;
        let y = r.y + r.height * 0.5;
        let modifiers = Modifiers::default();
        let button = ferrum_platform::MouseButton::Left;
        for event in [
            WindowEvent::MouseDown {
                x,
                y,
                button,
                modifiers,
            },
            WindowEvent::MouseUp {
                x,
                y,
                button,
                modifiers,
            },
        ] {
            p.app.handle_event(event, &mut p.window);
        }
    };
    p.key(Key::End, 35, Modifiers::default(), None);
    p.app.render_and_present(&mut p.window);
    click_near_end(&mut p);
    let end = p.app.omnibox.cursor;
    assert!((long.len() - 4..long.len()).contains(&end), "{end}");
    p.app.render_and_present(&mut p.window);
    click_near_end(&mut p);
    assert_eq!(p.app.omnibox.cursor, end);
    p.key(
        Key::Char('l'),
        76,
        Modifiers {
            ctrl: true,
            ..Default::default()
        },
        None,
    );
    assert_eq!(
        p.app.omnibox.selected_text().as_deref(),
        Some(long.as_str())
    );
    p.app.render_and_present(&mut p.window);
    click_near_end(&mut p);
    assert!(p.app.omnibox.cursor < 100);
}

#[test]
fn search_autocomplete_race_cancellation_keyboard_unicode_and_back() {
    use ferrum_platform::MouseButton;
    use std::io::{Read, Write};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = stop.clone();

    let server = std::thread::spawn(move || {
        let mut workers = Vec::new();
        while !stop_srv.load(Ordering::Relaxed) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            };
            workers.push(std::thread::spawn(move || {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut req = Vec::new();
                let mut buf = [0u8; 1024];
                loop {
                    match stream.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            req.extend_from_slice(&buf[..n]);
                            if req.windows(4).any(|w| w == b"\r\n\r\n") || req.len() > 16384 {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                let head = String::from_utf8_lossy(&req);
                let target = head
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");

                let (ct, body) = if target == "/" {
                    (
                        "text/html; charset=utf-8",
                        r##"<!doctype html><html><head><meta charset="utf-8"><style>
                        body{margin:0;font-family:sans-serif}
                        #wrap{position:relative;width:360px}
                        #q{width:340px;height:36px;font-size:16px;box-sizing:border-box}
                        #list{display:none;position:absolute;top:40px;left:0;width:340px;background:#fff;border:1px solid #888;z-index:20}
                        .opt{height:34px;line-height:34px;padding:0 8px;cursor:pointer}
                        .opt[aria-selected="true"]{background:#dbeafe}
                        #underneath{display:block;height:140px;background:#f3f4f6}
                        </style></head><body>
                        <div id="wrap">
                          <input id="q" name="q" role="combobox" autocomplete="off" autofocus>
                          <div id="list" role="listbox"></div>
                        </div>
                        <a id="underneath" href="#underneath">Underneath</a>
                        <script>
                        const q = document.getElementById('q');
                        const list = document.getElementById('list');
                        let seq = 0, ac = null, items = [], active = -1;
                        window.__underClicks = 0;
                        document.getElementById('underneath').addEventListener('click', () => { window.__underClicks++; });
                        function render() {
                            list.innerHTML = '';
                            if (!items.length) { list.style.display = 'none'; active = -1; return; }
                            list.style.display = 'block';
                            items.forEach((txt, i) => {
                                const d = document.createElement('div');
                                d.className = 'opt';
                                d.setAttribute('role', 'option');
                                d.setAttribute('aria-selected', i === active ? 'true' : 'false');
                                d.textContent = txt;
                                d.addEventListener('click', (ev) => {
                                    ev.stopPropagation();
                                    location.href = '/search?q=' + encodeURIComponent(txt);
                                });
                                list.appendChild(d);
                            });
                        }
                        function syncSelection() {
                            const els = list.querySelectorAll('.opt');
                            els.forEach((el, i) => el.setAttribute('aria-selected', i === active ? 'true' : 'false'));
                        }
                        q.addEventListener('input', () => {
                            const val = q.value;
                            if (ac) ac.abort();
                            if (!val) { items = []; render(); return; }
                            ac = new AbortController();
                            const id = ++seq;
                            fetch('/suggest?q=' + encodeURIComponent(val), { signal: ac.signal })
                                .then(r => r.json())
                                .then(arr => {
                                    if (id !== seq) return;
                                    items = arr;
                                    active = -1;
                                    render();
                                })
                                .catch(() => {});
                        });
                        q.addEventListener('keydown', (e) => {
                            if (e.key === 'ArrowDown' && items.length) {
                                e.preventDefault();
                                active = (active + 1) % items.length;
                                syncSelection();
                            } else if (e.key === 'ArrowUp' && items.length) {
                                e.preventDefault();
                                active = active <= 0 ? items.length - 1 : active - 1;
                                syncSelection();
                            } else if (e.key === 'Enter') {
                                e.preventDefault();
                                const chosen = (active >= 0 && items[active]) ? items[active] : q.value;
                                location.href = '/search?q=' + encodeURIComponent(chosen);
                            }
                        });
                        </script></body></html>"##.to_string(),
                    )
                } else if let Some(raw_q) = target.strip_prefix("/suggest?q=") {
                    if raw_q == "rus" {
                        std::thread::sleep(Duration::from_millis(140));
                        ("application/json", r#"["stale-rus-1","stale-rus-2"]"#.to_string())
                    } else if raw_q == "rust%20lang" {
                        std::thread::sleep(Duration::from_millis(5));
                        ("application/json", r#"["rust lang book","rust lang tutorial"]"#.to_string())
                    } else if raw_q.contains("c%2B%2B") && raw_q.contains("%26") {
                        ("application/json", r#"["привет c++ & rust ok","запасной вариант"]"#.to_string())
                    } else {
                        ("application/json", r#"["generic"]"#.to_string())
                    }
                } else if let Some(raw_q) = target.strip_prefix("/search?q=") {
                    (
                        "text/html; charset=utf-8",
                        format!("<!doctype html><html><body><h1 id=\"res\">{raw_q}</h1></body></html>"),
                    )
                } else {
                    ("text/plain", "not found".to_string())
                };

                let bytes = body.as_bytes();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                    bytes.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.write_all(bytes);
            }));
        }
        for w in workers {
            let _ = w.join();
        }
    });

    let base_url = format!("http://{addr}/");
    let mut page = Page::open(&base_url);
    let wait_js = |page: &mut Page, expr: &str| {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            page.app.tick(&mut page.window);
            if page.app.needs_redraw {
                page.app.render_and_present(&mut page.window);
            }
            if page.eval(expr) == "true" {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("timeout waiting for {expr}");
    };

    // 1. Out-of-order autocomplete race: slow "rus" (140ms) vs fast "rust lang" (5ms)
    page.type_text("rus");
    std::thread::sleep(Duration::from_millis(15));
    page.app.tick(&mut page.window);
    page.type_text("t lang");
    wait_js(
        &mut page,
        "Array.from(document.querySelectorAll('.opt')).map(e=>e.textContent).join('|') === 'rust lang book|rust lang tutorial'",
    );
    // Wait past the 140ms stale response arrival and verify it did NOT overwrite current suggestions
    let settle = Instant::now() + Duration::from_millis(220);
    while Instant::now() < settle {
        page.app.tick(&mut page.window);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        page.eval("Array.from(document.querySelectorAll('.opt')).map(e=>e.textContent).join('|')"),
        "rust lang book|rust lang tutorial"
    );

    // 2. Keyboard navigation (ArrowDown -> ArrowDown -> ArrowUp -> Enter)
    page.key(Key::Down, 40, Modifiers::default(), None);
    page.key(Key::Down, 40, Modifiers::default(), None);
    page.key(Key::Up, 38, Modifiers::default(), None);
    assert_eq!(
        page.eval("document.querySelector('.opt[aria-selected=\"true\"]')?.textContent || ''"),
        "rust lang book"
    );
    page.key(Key::Enter, 13, Modifiers::default(), None);
    page.load();
    assert_eq!(page.app.cur_tab().url.path, "/search");
    assert_eq!(
        page.eval("document.getElementById('res').textContent"),
        "rust%20lang%20book"
    );

    // 3. Back navigation returns to search page cleanly
    let active = page.app.active_tab;
    page.app.tabs[active].go_back(&mut page.app.storage);
    page.load();
    assert_eq!(page.app.cur_tab().url.path, "/");

    // 4. Cyrillic + special characters ("привет c++ & rust") + mouse click on popup above #underneath
    page.type_text("привет c++ & rust");
    wait_js(
        &mut page,
        "document.querySelector('.opt')?.textContent === 'привет c++ & rust ok'",
    );
    page.app.render_and_present(&mut page.window);
    let vp = page.app.chrome_layout.webpage_viewport;
    let (x, y) = (vp.x + 80.0, vp.y + 56.0);
    let modifiers = Modifiers::default();
    let button = MouseButton::Left;
    for ev in [
        WindowEvent::MouseMove { x, y, modifiers },
        WindowEvent::MouseDown {
            x,
            y,
            button,
            modifiers,
        },
        WindowEvent::MouseUp {
            x,
            y,
            button,
            modifiers,
        },
    ] {
        page.app.handle_event(ev, &mut page.window);
        page.app.tick(&mut page.window);
    }
    page.load();
    assert_eq!(page.app.cur_tab().url.path, "/search");
    let res = page.eval("document.getElementById('res').textContent");
    assert!(
        res.contains("c%2B%2B") && res.contains("%26") && res.contains("%D0%BF"),
        "expected encoded Cyrillic/+/%26, got {res}"
    );
    assert!(!page.app.cur_tab().url.to_string().ends_with("#underneath"));

    // 5. Back + clearing input hides suggestions cleanly
    let active = page.app.active_tab;
    page.app.tabs[active].go_back(&mut page.app.storage);
    page.load();
    page.type_text("rust lang");
    wait_js(&mut page, "document.querySelectorAll('.opt').length === 2");
    page.key(
        Key::Char('a'),
        65,
        Modifiers {
            ctrl: true,
            ..Default::default()
        },
        None,
    );
    page.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(
        page.eval("[document.getElementById('q').value, document.getElementById('list').style.display, document.querySelectorAll('.opt').length].join('|')"),
        "|none|0"
    );

    stop.store(true, Ordering::Relaxed);
    server.join().unwrap();
}

#[test]
fn css_grid_stretched_descendants_and_sprite_background_size_paint_all_nine_tiles() {
    let colors: [[u8; 3]; 9] = [
        [220, 30, 30],
        [30, 190, 40],
        [30, 80, 230],
        [235, 195, 20],
        [190, 40, 210],
        [25, 195, 205],
        [240, 115, 25],
        [120, 75, 220],
        [60, 150, 95],
    ];
    let mut sprite = ferrum_image::RgbaImage::new(30, 30);
    for row in 0..3usize {
        for col in 0..3usize {
            let [r, g, b] = colors[row * 3 + col];
            for y in (row * 10)..((row + 1) * 10) {
                for x in (col * 10)..((col + 1) * 10) {
                    let i = (y * 30 + x) * 4;
                    sprite.data[i] = r;
                    sprite.data[i + 1] = g;
                    sprite.data[i + 2] = b;
                    sprite.data[i + 3] = 255;
                }
            }
        }
    }
    let data_url = format!(
        "data:image/png;base64,{}",
        ferrum_net::base64::encode(&sprite.encode_png())
    );
    let mut tiles_html = String::new();
    for idx in 0..9usize {
        let row = idx / 3;
        let col = idx % 3;
        let style = if idx < 6 {
            let px = col * 50;
            let py = row * 50;
            format!(
                "height:100%;background-image:url('{data_url}');background-size:300% 300%;background-position:{px}% {py}%;background-repeat:no-repeat"
            )
        } else {
            let ox = -(col as i32 * 100);
            let oy = -(row as i32 * 100);
            format!(
                "height:100%;background:url('{data_url}') {ox}px {oy}px / 300px 300px no-repeat"
            )
        };
        tiles_html.push_str(&format!(
            r#"<div class="cell"><div id="t{idx}" style="{style}"></div></div>"#
        ));
    }
    let html = format!(
        r#"<!doctype html><html><head><style>
        body{{margin:0;background:#ffffff}}
        #grid{{display:grid;grid-template-columns:repeat(3,1fr);width:300px;height:300px}}
        #pctgrid{{display:grid;grid-template-columns:1fr;width:100px;height:200px}}
        </style></head><body>
        <div id="grid">{tiles_html}</div>
        <div id="pctgrid"><div id="p0" style="height:100%"></div><div id="p1" style="height:100%"></div></div>
        </body></html>"#
    );
    let mut page = Page::new(&html);
    page.app.render_and_present(&mut page.window);

    let heights = page.eval(
        "[0,1,2,3,4,5,6,7,8].map(i=>Math.round(document.getElementById('t'+i).getBoundingClientRect().height)).join(',')",
    );
    assert_eq!(heights, "100,100,100,100,100,100,100,100,100");
    let pct_h = page.eval(
        "[Math.round(p0.getBoundingClientRect().height),Math.round(p1.getBoundingClientRect().height)].join(',')",
    );
    assert_eq!(pct_h, "100,100");

    let vp = page.app.chrome_layout.webpage_viewport;
    let pw = page.app.painter.width as usize;
    for idx in 0..9usize {
        let row = idx / 3;
        let col = idx % 3;
        let sx = vp.x as usize + col * 100 + 50;
        let sy = vp.y as usize + row * 100 + 50;
        let px = page.app.painter.pixels[sy * pw + sx] & 0xffffff;
        let [r, g, b] = colors[idx];
        let expected = ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
        assert_eq!(
            px, expected,
            "tile {idx} (row={row}, col={col}) rendered #{px:06x}, expected #{expected:06x}"
        );
    }
}

#[test]
fn blob_images_and_external_css_relative_urls_paint_pixels() {
    use common::server_bytes;
    let make_solid_png = |r: u8, g: u8, b: u8| -> Vec<u8> {
        let mut img = ferrum_image::RgbaImage::new(16, 16);
        for px in img.data.chunks_exact_mut(4) {
            px[0] = r;
            px[1] = g;
            px[2] = b;
            px[3] = 255;
        }
        img.encode_png()
    };
    let bin_resp = |ct: &str, body: &[u8]| -> Vec<u8> {
        let mut out = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        out.extend_from_slice(body);
        out
    };
    let orange_png = make_solid_png(0xe8, 0x6a, 0x17);
    let green_png = make_solid_png(0x22, 0xcc, 0x55);
    let green_js_bytes = green_png
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(",");

    let (base, worker) = server_bytes(4, move |req, _| {
        assert!(!req.contains("blob:"), "blob URL must never hit network: {req}");
        if req.starts_with("GET /favicon.ico ") {
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
        } else if req.starts_with("GET /assets/css/ui.css ") {
            bin_resp(
                "text/css",
                b"body{margin:0;background:#fff}#cssbg{width:60px;height:60px;background:url(../img/tile.png) 0 0 / 60px 60px no-repeat}#blobimg{display:block;width:60px;height:60px}#blobbg{width:60px;height:60px;background-size:60px 60px;background-repeat:no-repeat}",
            )
        } else if req.starts_with("GET /assets/img/tile.png ") {
            bin_resp("image/png", &orange_png)
        } else {
            let html = format!(
                r#"<!doctype html><html><head><link rel="stylesheet" href="/assets/css/ui.css"></head>
                <body><div id="cssbg"></div><img id="blobimg"><div id="blobbg"></div>
                <script>
                const bytes = new Uint8Array([{green_js_bytes}]);
                const blobUrl = URL.createObjectURL(new Blob([bytes], {{ type: "image/png" }}));
                document.getElementById("blobimg").src = blobUrl;
                document.getElementById("blobbg").style.backgroundImage = 'url("' + blobUrl + '")';
                </script></body></html>"#
            );
            bin_resp("text/html; charset=utf-8", html.as_bytes())
        }
    });

    let mut page = Page::open(&format!("{base}/search?q=test"));
    let start = Instant::now();
    loop {
        page.app.tick(&mut page.window);
        page.app.render_and_present(&mut page.window);
        if page.eval("blobimg.complete && blobimg.naturalWidth === 16") == "true"
            && page.app.cur_tab().images.len() >= 2
        {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "blob/css images did not load: eval={} images={:?} console={:?}",
            page.eval("[blobimg.src, blobimg.complete, blobimg.naturalWidth].join('|')"),
            page.app.cur_tab().images.keys().collect::<Vec<_>>(),
            page.app.cur_tab().js.as_ref().map(|j| j.console.iter().map(|c| c.text.clone()).collect::<Vec<_>>()),
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    page.app.render_and_present(&mut page.window);

    let vp = page.app.chrome_layout.webpage_viewport;
    let pw = page.app.painter.width as usize;
    let sample = |dx: usize, dy: usize| -> u32 {
        page.app.painter.pixels[(vp.y as usize + dy) * pw + (vp.x as usize + dx)] & 0xffffff
    };
    assert_eq!(sample(30, 30), 0xe86a17, "external CSS relative url(../img/tile.png) failed");
    assert_eq!(sample(30, 90), 0x22cc55, "<img src='blob:...'> failed to paint");
    assert_eq!(sample(30, 150), 0x22cc55, "CSS background-image: url('blob:...') failed to paint");
    worker.join().unwrap();
}

#[test]
fn node_is_equal_node_and_is_same_node_follow_dom_spec() {
    let mut page = Page::new("<!doctype html><html><body></body></html>");
    let res = page.eval(
        r#"(() => {
            const a = document.createElement('div');
            a.setAttribute('data-x', '1');
            a.setAttribute('title', 'hi');
            a.innerHTML = '<span>hello</span><!--c-->';
            const b = a.cloneNode(true);
            const c = document.createElement('div');
            c.setAttribute('title', 'hi');
            c.setAttribute('data-x', '1');
            c.innerHTML = '<span>hello</span><!--c-->';
            const d = a.cloneNode(true);
            d.firstChild.textContent = 'world';
            let threwSame = false, threwEq = false;
            try { a.isSameNode(123); } catch (e) { threwSame = e instanceof TypeError; }
            try { a.isEqualNode({}); } catch (e) { threwEq = e instanceof TypeError; }
            return [
                a.isSameNode(a),
                a.isSameNode(b),
                a.isSameNode(null),
                a.isSameNode(undefined),
                a.isSameNode(),
                a.isEqualNode(a),
                a.isEqualNode(b),
                a.isEqualNode(c),
                a.isEqualNode(d),
                a.isEqualNode(null),
                a.isEqualNode(undefined),
                a.isEqualNode(),
                threwSame,
                threwEq
            ].join(',');
        })()"#,
    );
    assert_eq!(
        res,
        "true,false,false,false,false,true,true,true,false,false,false,false,true,true"
    );
}

#[test]
fn canvas2d_stroke_text_renders_hollow_contour_and_honors_max_width() {
    let mut page = Page::new(
        r#"<!doctype html><html><body>
        <canvas id="cStroke" width="120" height="80"></canvas>
        <canvas id="cFill" width="120" height="80"></canvas>
        <canvas id="cZero" width="120" height="80"></canvas>
        <canvas id="cMax" width="120" height="80"></canvas>
        </body></html>"#,
    );
    let summary = page.eval(
        r#"(() => {
            const cs = cStroke.getContext('2d');
            cs.font = 'bold 56px sans-serif';
            cs.lineWidth = 2;
            cs.strokeStyle = '#ff0000';
            cs.strokeText('I', 20, 62);

            const cf = cFill.getContext('2d');
            cf.font = 'bold 56px sans-serif';
            cf.fillStyle = '#ff0000';
            cf.fillText('I', 20, 62);

            const cz = cZero.getContext('2d');
            cz.font = 'bold 56px sans-serif';
            cz.strokeStyle = '#ff0000';
            cz.strokeText('I', 20, 62, 0);
            cz.strokeText('I', 20, 62, -10);
            cz.strokeText('I', 20, 62, NaN);

            const cm = cMax.getContext('2d');
            cm.font = 'bold 36px sans-serif';
            cm.lineWidth = 1;
            cm.strokeStyle = '#0000ff';
            cm.strokeText('WWWWWW', 4, 52, 40);

            const ds = cs.getImageData(0, 0, 120, 80).data;
            const df = cf.getImageData(0, 0, 120, 80).data;
            const dz = cz.getImageData(0, 0, 120, 80).data;
            const dm = cm.getImageData(0, 0, 120, 80).data;

            let strokeRed = 0, fillInteriorHollow = 0, zeroNonEmpty = 0, maxRightX = 0;
            for (let y = 0; y < 80; y++) {
                for (let x = 0; x < 120; x++) {
                    const i = (y * 120 + x) * 4;
                    if (ds[i] > 180 && ds[i + 1] < 40 && ds[i + 3] > 100) strokeRed++;
                    if (df[i + 3] === 255 && ds[i + 3] < 80) fillInteriorHollow++;
                    if (dz[i + 3] > 0) zeroNonEmpty++;
                    if (dm[i + 3] > 20 && x > maxRightX) maxRightX = x;
                }
            }
            return [strokeRed > 20, fillInteriorHollow > 5, zeroNonEmpty === 0, maxRightX > 10 && maxRightX <= 52, maxRightX].join(',');
        })()"#,
    );
    assert!(
        summary.starts_with("true,true,true,true,"),
        "unexpected strokeText summary: {summary}"
    );
}

#[test]
fn heavy_dom_event_listener_exceeds_old_30m_step_budget_without_error() {
    use ferrum_platform::MouseButton;
    let mut page = Page::new(
        r#"<!doctype html><html><body style="margin:0">
        <button id="go" style="width:120px;height:40px">Go</button>
        <div id="out">idle</div>
        <script>
        go.addEventListener('click', () => {
            const box = { v: 1 };
            for (let i = 0; i < 3200000; i++) {
                box.v = (box.v + i) & 1023;
            }
            out.textContent = 'done:' + box.v;
        });
        </script></body></html>"#,
    );
    page.app.render_and_present(&mut page.window);
    let vp = page.app.chrome_layout.webpage_viewport;
    let (x, y) = (vp.x + 40.0, vp.y + 20.0);
    let modifiers = Modifiers::default();
    let button = MouseButton::Left;
    for ev in [
        WindowEvent::MouseDown { x, y, button, modifiers },
        WindowEvent::MouseUp { x, y, button, modifiers },
    ] {
        page.app.handle_event(ev, &mut page.window);
    }
    let js = page.app.cur_tab().js.as_ref().unwrap();
    let remaining = js.step_budget;
    let errors: Vec<String> = js
        .console
        .iter()
        .filter(|e| matches!(e.level, ferrum_js::LogLevel::Error))
        .map(|e| e.text.clone())
        .collect();
    assert!(errors.is_empty(), "unexpected console errors: {errors:?}");
    let used = ferrum_js::vm::TASK_STEP_BUDGET.saturating_sub(remaining);
    assert!(
        used > 30_000_000,
        "expected listener to consume >30M steps (old limit), consumed only {used}"
    );
    assert!(page.eval("out.textContent").starts_with("done:"));
}

#[test]
fn console_methods_and_image_constructor_prototype_work() {
    let mut page = Page::new("<!doctype html><html><body></body></html>");
    let res = page.eval(
        r#"(() => {
            console.assert(true, 'should-not-log');
            console.assert(false, 'bad', 42);
            console.debug('dbg');
            console.trace('tr');
            console.dir({ a: 1 });
            console.dirxml(document.body);
            console.table([1, 2]);
            console.group('g');
            console.groupCollapsed('gc');
            console.groupEnd();
            console.count('k');
            console.count('k');
            console.countReset('k');
            console.count('k');
            console.time('t');
            console.timeLog('t', 'mid');
            console.timeEnd('t');
            console.timeStamp('ts');
            console.profile('p');
            console.profileEnd('p');
            const img = new Image(10, 20);
            const aud = new Audio();
            const opt = new Option('label', 'val');
            return [
                img instanceof Image,
                img instanceof HTMLImageElement,
                typeof img.decode === 'function',
                aud instanceof Audio,
                aud instanceof HTMLAudioElement,
                opt instanceof Option,
                opt instanceof HTMLOptionElement
            ].join(',');
        })()"#,
    );
    assert_eq!(res, "true,true,true,true,true,true,true");
    let js = page.app.cur_tab().js.as_ref().unwrap();
    let assert_errors: Vec<&str> = js
        .console
        .iter()
        .filter(|e| matches!(e.level, ferrum_js::LogLevel::Error))
        .map(|e| e.text.as_str())
        .collect();
    assert_eq!(assert_errors, vec!["Assertion failed: bad 42"]);
    assert!(js.console.iter().any(|e| e.text == "k: 2"));
    assert!(js.console.iter().any(|e| e.text.starts_with("t: ") && e.text.contains("mid")));
}

#[test]
fn grid_template_and_grid_shorthand_rows_and_calc_background_render_tiles() {
    let mut sprite = ferrum_image::RgbaImage::new(30, 30);
    let cols: [[u8; 3]; 9] = [
        [200, 40, 40],
        [40, 200, 40],
        [40, 40, 200],
        [200, 200, 40],
        [200, 40, 200],
        [40, 200, 200],
        [230, 120, 30],
        [110, 60, 210],
        [50, 140, 90],
    ];
    for r in 0..3usize {
        for c in 0..3usize {
            let [rr, gg, bb] = cols[r * 3 + c];
            for y in (r * 10)..((r + 1) * 10) {
                for x in (c * 10)..((c + 1) * 10) {
                    let i = (y * 30 + x) * 4;
                    sprite.data[i] = rr;
                    sprite.data[i + 1] = gg;
                    sprite.data[i + 2] = bb;
                    sprite.data[i + 3] = 255;
                }
            }
        }
    }
    let url = format!(
        "data:image/png;base64,{}",
        ferrum_net::base64::encode(&sprite.encode_png())
    );
    let html = format!(
        r#"<!doctype html><html><head><style>
        body{{margin:0;background:#fff}}
        #g1{{display:grid;grid-template:repeat(3,100px)/repeat(3,100px);width:300px}}
        #g2{{display:grid;grid:repeat(3,1fr)/repeat(3,1fr);width:300px;height:300px}}
        .t{{background-image:url('{url}');background-size:calc(100% * 3) calc(100% * 3);background-repeat:no-repeat}}
        </style></head><body>
        <div id="g1">
            <div id="a0" class="t" style="background-position:0% 0%"></div>
            <div id="a1" class="t" style="background-position:calc(100% / 2) 0%"></div>
            <div id="a2" class="t" style="background-position:100% 0%"></div>
            <div class="t"></div><div class="t"></div><div class="t"></div>
            <div class="t"></div><div class="t"></div>
            <div id="a8" class="t" style="background-position:100% 100%"></div>
        </div>
        <div id="g2">
            <div id="b0" class="t" style="background-position:0% 0%"></div>
            <div class="t"></div><div class="t"></div>
            <div class="t"></div><div id="b4" class="t" style="background-position:calc(100% / 2) calc(100% / 2)"></div><div class="t"></div>
            <div class="t"></div><div class="t"></div><div class="t"></div>
        </div>
        </body></html>"#
    );
    let mut page = Page::new(&html);
    page.app.render_and_present(&mut page.window);
    assert_eq!(
        page.eval("[Math.round(g1.getBoundingClientRect().height),Math.round(a0.getBoundingClientRect().height),Math.round(b4.getBoundingClientRect().height)].join(',')"),
        "300,100,100"
    );
    let vp = page.app.chrome_layout.webpage_viewport;
    let pw = page.app.painter.width as usize;
    let sample = |dx: usize, dy: usize| -> u32 {
        page.app.painter.pixels[(vp.y as usize + dy) * pw + (vp.x as usize + dx)] & 0xffffff
    };
    assert_eq!(sample(50, 50), 0xc82828);
    assert_eq!(sample(150, 50), 0x28c828);
    assert_eq!(sample(250, 250), 0x328c5a);
    assert_eq!(sample(150, 450), 0xc828c8);
}

#[test]
fn synchronous_location_fragment_updates_sync_tab_history_scroll_and_single_hashchange() {
    let (base, task) = common::server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return common::response("204 No Content", "", "");
        }
        assert!(req.starts_with("GET /doc "));
        common::response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            r#"<!doctype html><body style="margin:0">
              <div style="height:1000px"></div>
              <div id="section-a" style="height:1000px">A</div>
              <div id="section-b" style="height:1000px">B</div>
              <script>
                var events = [], manualSeen = [];
                window.onhashchange = function(e) {
                  if (e) {
                    events.push((e instanceof HashChangeEvent) + ':' + (e.oldURL.split('#')[1] || '') + '->' + (e.newURL.split('#')[1] || ''));
                  } else {
                    manualSeen.push(location.hash);
                  }
                };
              </script>
            </body>"#,
        )
    });
    let mut p = Page::open(&format!("{base}/doc"));
    task.join().unwrap();
    let nav_gen = p.app.cur_tab().nav_generation;

    // 1. `location.hash = 'section-a'` updates synchronously before any tick,
    //    allowing immediate `window.onhashchange()` to see the new hash, while
    //    queuing a single asynchronous HashChangeEvent task.
    let sync_check = {
        let js = p.app.cur_tab_mut().js.as_mut().unwrap();
        let val = js
            .eval_script(
                r#"
                location.hash = 'section-a';
                const immediate = [
                  location.hash,
                  location.href.endsWith('/doc#section-a'),
                  document.URL.endsWith('/doc#section-a'),
                  history.length,
                  history.state === null,
                  events.length
                ].join('|');
                window.onhashchange();
                immediate + '|' + manualSeen.join(',')
                "#,
            )
            .unwrap();
        js.val_to_string(&val)
    };
    assert_eq!(sync_check, "#section-a|true|true|2|true|0|#section-a");
    p.app.tick(&mut p.window);
    assert_eq!(p.app.cur_tab().nav_generation, nav_gen);
    assert_eq!(p.app.omnibox.text, format!("{base}/doc#section-a"));
    assert!(p.app.cur_tab().scroll_y > 900., "scroll_y={}", p.app.cur_tab().scroll_y);
    assert_eq!(p.eval("events.join('|')"), "true:->section-a");

    // 2. `location.replace('#section-b')` replaces the current history entry synchronously.
    let replace_sync = {
        let js = p.app.cur_tab_mut().js.as_mut().unwrap();
        let val = js
            .eval_script("location.replace('#section-b'); location.hash + '|' + history.length + '|' + events.length")
            .unwrap();
        js.val_to_string(&val)
    };
    assert_eq!(replace_sync, "#section-b|2|1");
    p.app.tick(&mut p.window);
    assert_eq!(p.app.cur_tab().nav_generation, nav_gen);
    assert_eq!(p.app.omnibox.text, format!("{base}/doc#section-b"));
    assert!(p.app.cur_tab().scroll_y > 1900., "scroll_y={}", p.app.cur_tab().scroll_y);
    assert_eq!(p.eval("events.join('|')"), "true:->section-a|true:section-a->section-b");

    // 3. `location.assign(sameDoc + '#section-a')` pushes entry 3 synchronously without reloading.
    let assign_sync = {
        let js = p.app.cur_tab_mut().js.as_mut().unwrap();
        let val = js
            .eval_script("location.assign(location.origin + location.pathname + '#section-a'); location.hash + '|' + history.length")
            .unwrap();
        js.val_to_string(&val)
    };
    assert_eq!(assign_sync, "#section-a|3");
    p.app.tick(&mut p.window);
    assert_eq!(p.app.cur_tab().nav_generation, nav_gen);
    assert_eq!(p.eval("events.length"), "3");

    // 4. Clearing `location.hash = ''` updates synchronously, scrolls to top, and queues hashchange once.
    let clear_sync = {
        let js = p.app.cur_tab_mut().js.as_mut().unwrap();
        let val = js
            .eval_script("location.hash = ''; location.hash + '|' + history.length")
            .unwrap();
        js.val_to_string(&val)
    };
    assert_eq!(clear_sync, "|4");
    p.app.tick(&mut p.window);
    assert_eq!(p.app.cur_tab().nav_generation, nav_gen);
    assert_eq!(p.app.cur_tab().scroll_y, 0.0);
    assert_eq!(
        p.eval("events.join('|')"),
        "true:->section-a|true:section-a->section-b|true:section-b->section-a|true:section-a->"
    );

    // 5. `history.back()` cleanly traverses the pushed/replaced entries without duplicates.
    p.eval("history.back()");
    assert_eq!(p.eval("location.hash"), "#section-a");
    p.eval("history.back()");
    assert_eq!(p.eval("location.hash"), "#section-b");
    p.eval("history.back()");
    assert_eq!(p.eval("location.hash"), "");
}

#[test]
fn child_realm_parent_location_hash_updates_realm_zero_and_prelayout_fragment_scrolls() {
    let (base, task) = common::server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return common::response("204 No Content", "", "");
        }
        assert!(req.starts_with("GET /start "));
        common::response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            r#"<!doctype html><body style="margin:0">
              <div style="height:1200px"></div>
              <div id="late-target" style="height:800px">Late</div>
              <iframe id="blank"></iframe>
              <script>
                var topEvents = [];
                window.addEventListener('hashchange', e => {
                  topEvents.push((e.oldURL.split('#')[1] || '') + '->' + (e.newURL.split('#')[1] || ''));
                });
                // Pre-layout fragment jump during initial script parse must scroll once layout builds.
                location.hash = '#late-target';
              </script>
            </body>"#,
        )
    });
    let mut p = Page::open(&format!("{base}/start"));
    task.join().unwrap();
    p.app.tick(&mut p.window);
    p.app.render_and_present(&mut p.window);
    let nav_gen = p.app.cur_tab().nav_generation;
    assert_eq!(p.app.omnibox.text, format!("{base}/start#late-target"));
    assert!(p.app.cur_tab().scroll_y > 1100., "pre-layout scroll_y={}", p.app.cur_tab().scroll_y);
    assert!(
        p.eval("window.scrollY > 1100") == "true",
        "window.scrollY must sync after deferred pending_fragment scroll"
    );

    // Dynamically inserting a target and setting location.hash in the same JS turn must also scroll after reflow.
    p.eval(
        r#"
        const dyn = document.createElement('div');
        dyn.id = 'dyn-target';
        dyn.style.height = '600px';
        dyn.textContent = 'Dynamic';
        document.body.appendChild(dyn);
        location.hash = '#dyn-target';
        "#,
    );
    p.app.render_and_present(&mut p.window);
    assert!(p.app.cur_tab().scroll_y > 1900., "dynamic scroll_y={}", p.app.cur_tab().scroll_y);

    // Push a new top-level path AFTER the blank iframe exists, then navigate `parent.location` / `top.location`
    // fragments from inside the in-heap child realm. Realm 0's history/Tab must update without corrupting child history.
    p.eval("history.pushState({ v: 1 }, '', '/pushed')");
    assert_eq!(p.app.omnibox.text, format!("{base}/pushed"));
    let child_eval_res = p.eval(
        r#"
        const cw = document.getElementById('blank').contentWindow;
        cw.eval(`
          parent.location.hash = '#from-child';
          const h1 = parent.location.hash + ':' + parent.history.length + ':' + history.length + ':' + location.hash;
          top.location.assign('#from-top');
          const h2 = top.location.hash + ':' + top.history.length + ':' + history.length;
          parent.location.replace('#replaced-top');
          const h3 = parent.location.hash + ':' + parent.history.length + ':' + history.length;
          [h1, h2, h3].join('|')
        `)
        "#,
    );
    assert_eq!(child_eval_res, "#from-child:5:1:|#from-top:6:1|#replaced-top:6:1");
    assert_eq!(p.app.cur_tab().nav_generation, nav_gen, "child realm fragment nav must not reload top-level");
    assert_eq!(p.app.omnibox.text, format!("{base}/pushed#replaced-top"));
    assert_eq!(
        p.eval("topEvents.slice(-3).join('|')"),
        "->from-child|from-child->from-top|from-top->replaced-top"
    );
}

#[test]
fn coalesced_history_queue_preserves_push_before_ninety_nine_replaces_and_fragment() {
    let (base, task) = common::server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return common::response("204 No Content", "", "");
        }
        assert!(req.starts_with("GET /start "));
        common::response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            "<!doctype html><body><div id=\"final\">Final</div></body>",
        )
    });
    let mut p = Page::open(&format!("{base}/start"));
    task.join().unwrap();
    let nav_gen = p.app.cur_tab().nav_generation;

    // Execute 1 pushState, 99 replaceState calls, and 1 fragment navigation all
    // in a single JS turn before the host consumes the pending history queue.
    let immediate = p.eval(
        r#"
        history.pushState({ step: 'pushed' }, '', '/pushed');
        for (let i = 0; i < 99; i++) {
          history.replaceState({ step: 'rep-' + i }, '', '/rep-' + i);
        }
        location.hash = '#final';
        [history.length, location.pathname, location.hash].join('|')
        "#,
    );
    assert_eq!(immediate, "3|/rep-98|#final");
    assert_eq!(p.app.cur_tab().nav_generation, nav_gen);
    assert_eq!(p.app.omnibox.text, format!("{base}/rep-98#final"));

    // Back #1 returns to the coalesced pushed+replaced entry `/rep-98`.
    p.eval("history.back()");
    assert_eq!(
        p.eval("[history.length, location.pathname, location.hash, history.state && history.state.step].join('|')"),
        "3|/rep-98||rep-98"
    );
    assert_eq!(p.app.omnibox.text, format!("{base}/rep-98"));

    // Back #2 returns to the original committed `/start` entry.
    p.eval("history.back()");
    assert_eq!(
        p.eval("[history.length, location.pathname, location.hash].join('|')"),
        "3|/start|"
    );
    assert_eq!(p.app.omnibox.text, format!("{base}/start"));
    assert_eq!(p.app.cur_tab().nav_generation, nav_gen);
}

#[test]
fn pseudo_element_stretched_link_and_target_blank_open_product_card_in_new_tab() {
    use ferrum_platform::MouseButton;

    let mut p = Page::new(
        r#"<!doctype html>
        <style>
          body { margin: 0; }
          .card { position: relative; width: 220px; height: 260px; background: #eee; }
          .photo { width: 220px; height: 180px; background: #ccc; }
          .title a { display: inline-block; position: static; }
          .title a::after { content: ""; position: absolute; inset: 0; z-index: 2; }
          .disabled-card { position: relative; width: 220px; height: 80px; }
          .disabled-card a::after { content: ""; position: absolute; inset: 0; pointer-events: none; }
        </style>
        <div class="card" id="card">
          <div class="photo" id="photo"></div>
          <div class="title"><a id="link" href="https://shop.example/product/42" target="_blank">Curtain</a></div>
        </div>
        <div class="disabled-card" id="dcard">
          <div id="under" style="width:220px;height:80px"></div>
          <a id="dlink" href="https://shop.example/ignored" target="_blank">x</a>
        </div>"#,
    );

    // Clicking the photo area (covered by `a::after { position: absolute; inset: 0 }`)
    // must hit-test to `#link` and open the `_blank` URL in a new active tab.
    assert_eq!(
        p.eval("document.elementFromPoint(100, 60)?.id"),
        "link",
        "a::after stretched overlay must resolve to its originating <a> element"
    );
    assert_eq!(
        p.eval("document.elementFromPoint(100, 290)?.id"),
        "under",
        "a::after with pointer-events:none must let clicks pass through"
    );

    let tabs_before = p.app.tabs.len();
    let vp = p.app.chrome_layout.webpage_viewport;
    let (x, y) = (vp.x + 100.0, vp.y + 60.0);
    for ev in [
        WindowEvent::MouseDown {
            x,
            y,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
        },
        WindowEvent::MouseUp {
            x,
            y,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
        },
    ] {
        p.app.handle_event(ev, &mut p.window);
    }
    p.frame();

    assert_eq!(
        p.app.tabs.len(),
        tabs_before + 1,
        "clicking stretched a::after with target=_blank must open a new tab"
    );
    assert_eq!(
        p.app.cur_tab().url.to_string(),
        "https://shop.example/product/42"
    );
}

#[test]
fn canceled_card_click_can_open_a_detached_html_anchor_once() {
    let mut p = Page::new(
        r#"<!doctype html><base href="https://shop.example/catalog/">
        <a id="card" style="display:block;width:160px;height:120px"
           href="fallback" target="_blank"><div id="photo" style="height:100%"></div></a>
        <script>
            function openProduct(doc, path, cancel) {
                const link = doc.createElement('a');
                link.href = path;
                link.target = '_blank';
                link.rel = 'noopener';
                if (cancel) link.addEventListener('click', e => e.preventDefault());
                link.click();
            }
            openProduct(document, 'unsolicited', false);
            document.getElementById('card').addEventListener('click', e => {
                e.preventDefault();
                setTimeout(() => {
                    openProduct(document.implementation.createHTMLDocument(''), 'https://shop.example/inactive', false);
                    openProduct(document, 'canceled', true);
                    openProduct(document, 'product', false);
                    openProduct(document, 'duplicate', false);
                }, 0);
            });
        </script>"#,
    );
    assert_eq!(p.app.tabs.len(), 1);
    click_node(&mut p, "photo");
    let start = Instant::now();
    while p.app.tabs.len() == 1 && start.elapsed() < Duration::from_secs(1) {
        p.frame();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(p.app.tabs.len(), 2);
    assert_eq!(p.app.active_tab, 1);
    assert_eq!(p.app.cur_tab().url.to_string(), "https://shop.example/catalog/product");
}

#[test]
fn window_open_and_programmatic_blank_anchor_respect_user_activation_and_noopener() {
    use ferrum_platform::MouseButton;

    let mut p = Page::new(
        r#"<!doctype html>
        <style>
          body { margin: 0; }
          button { display: block; width: 200px; height: 40px; }
        </style>
        <button id="btn-direct">Direct</button>
        <button id="btn-deferred">Deferred</button>
        <button id="btn-noopener">Noopener</button>
        <a id="hidden-link" href="https://shop.example/card/99" target="_blank" style="display:block;height:20px"><span id="inner-span">Go</span></a>
        <button id="btn-click-span">ClickSpan</button>
        <script>
          window.__blocked = window.open('https://shop.example/spam', '_blank');
          document.getElementById('btn-direct').addEventListener('click', (e) => {
            e.preventDefault();
            const w = window.open('https://shop.example/card/1', '_blank');
            window.__directOk = !!(w && w.closed === false && w.opener === window && w.location.href === 'https://shop.example/card/1');
          });
          document.getElementById('btn-deferred').addEventListener('click', () => {
            const w = window.open('', '_blank');
            w.location.href = 'https://shop.example/card/2';
            window.__deferredOk = !!(w && w.location.href === 'https://shop.example/card/2');
          });
          document.getElementById('btn-noopener').addEventListener('click', () => {
            const w = window.open('https://shop.example/card/3', '_blank', 'noopener,noreferrer');
            window.__noopenerNull = (w === null);
          });
          document.getElementById('btn-click-span').addEventListener('click', () => {
            document.getElementById('inner-span').click();
          });
        </script>"#,
    );

    // Unsolicited popup on load must be blocked.
    assert_eq!(p.eval("String(window.__blocked)"), "null");
    assert_eq!(p.app.tabs.len(), 1);

    let click_at = |p: &mut Page, cx: f32, cy: f32| {
        let vp = p.app.chrome_layout.webpage_viewport;
        let (x, y) = (vp.x + cx, vp.y + cy);
        for ev in [
            WindowEvent::MouseDown {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            WindowEvent::MouseUp {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
        ] {
            p.app.handle_event(ev, &mut p.window);
        }
        p.frame();
    };

    // 1. Direct window.open inside preventDefault() click opens active tab and returns handle.
    click_at(&mut p, 50.0, 20.0);
    assert_eq!(p.app.tabs.len(), 2);
    assert_eq!(p.app.cur_tab().url.to_string(), "https://shop.example/card/1");
    p.app.active_tab = 0;
    assert_eq!(p.eval("String(window.__directOk)"), "true");

    // 2. Deferred window.open('', '_blank') + w.location.href = url opens new tab.
    click_at(&mut p, 50.0, 60.0);
    assert_eq!(p.app.tabs.len(), 3);
    assert_eq!(p.app.cur_tab().url.to_string(), "https://shop.example/card/2");
    p.app.active_tab = 0;
    assert_eq!(p.eval("String(window.__deferredOk)"), "true");

    // 3. window.open with noopener,noreferrer opens new tab and returns null.
    click_at(&mut p, 50.0, 100.0);
    assert_eq!(p.app.tabs.len(), 4);
    assert_eq!(p.app.cur_tab().url.to_string(), "https://shop.example/card/3");
    p.app.active_tab = 0;
    assert_eq!(p.eval("String(window.__noopenerNull)"), "true");

    // 4. Programmatic span.click() inside <a target="_blank"> during click opens new tab.
    click_at(&mut p, 50.0, 160.0);
    assert_eq!(p.app.tabs.len(), 5);
    assert_eq!(p.app.cur_tab().url.to_string(), "https://shop.example/card/99");
}

#[test]
fn popup_handle_controls_real_tab_navigate_postmessage_focus_and_close() {
    use ferrum_platform::MouseButton;

    let (base, task) = common::server(6, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        if path == "/favicon.ico" {
            return common::response("204 No Content", "", "");
        }
        match path {
            "/opener" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body style="margin:0">
                  <button id="open1" style="display:block;width:200px;height:40px">Open1</button>
                  <button id="open2" style="display:block;width:200px;height:40px">Open2</button>
                  <script>
                    window.__replies = [];
                    window.addEventListener('message', (e) => {
                      window.__replies.push((e.source === window.__w) + '|' + e.origin + '|' + e.data.reply);
                    });
                    document.getElementById('open1').addEventListener('click', () => {
                      window.__w = window.open('/popup1', 'cardWin');
                    });
                    document.getElementById('open2').addEventListener('click', () => {
                      window.__w2 = window.open('/popup1', '_blank');
                    });
                  </script>
                </body>"#,
            ),
            "/popup1" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body><script>
                  window.__msgs = [];
                  window.__openerInit = !!(window.opener && window.opener.closed === false);
                  if (window.opener) {
                    window.opener.postMessage({ reply: 'boot' }, '*');
                  }
                  window.addEventListener('message', (e) => {
                    window.__msgs.push((e.source === window.opener) + '|' + e.origin + '|' + e.data.text);
                    if (e.source) {
                      e.source.postMessage({ reply: 'pong:' + e.data.text }, e.origin);
                    }
                  });
                </script>Popup 1</body>"#,
            ),
            "/popup2" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body>Popup 2</body>"#,
            ),
            _ => common::response("404 Not Found", "", ""),
        }
    });

    let mut p = Page::open(&format!("{base}/opener"));
    let click_at = |p: &mut Page, cx: f32, cy: f32| {
        let vp = p.app.chrome_layout.webpage_viewport;
        let (x, y) = (vp.x + cx, vp.y + cy);
        for ev in [
            WindowEvent::MouseDown {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            WindowEvent::MouseUp {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
        ] {
            p.app.handle_event(ev, &mut p.window);
        }
        for _ in 0..8 {
            p.frame();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };

    // 1. Open named popup tab; popup's inline script must already see live `window.opener`
    // and be able to call `window.opener.postMessage(...)` before any message arrives from opener.
    click_at(&mut p, 50.0, 20.0);
    assert_eq!(p.app.tabs.len(), 2);
    assert_eq!(p.app.active_tab, 1);
    assert_eq!(p.app.tabs[1].url.path, "/popup1");
    assert_eq!(p.eval("String(window.__openerInit)"), "true");
    p.app.active_tab = 0;
    assert_eq!(
        p.eval("window.__replies.join(',')"),
        format!("true|{base}|boot")
    );

    // 2. postMessage() delivers real MessageEvent with a reply-capable event.source,
    // rejects unsupported MessagePort transfer with DataCloneError without detaching the port,
    // and routes event.source.postMessage() replies back to the opener with event.source === w.
    p.app.active_tab = 0;
    let port_check = p.eval(
        r#"(() => {
          const ch = new MessageChannel();
          let errName = '';
          try {
            window.__w.postMessage('init', '*', [ch.port2]);
          } catch (e) {
            errName = e.name || String(e);
          }
          let got = '';
          ch.port1.onmessage = (e) => { got = e.data; };
          ch.port2.postMessage('still-alive');
          window.__portGot = () => got;
          return errName;
        })()"#,
    );
    assert_eq!(port_check, "DataCloneError");
    p.frame();
    assert_eq!(p.eval("window.__portGot()"), "still-alive");

    p.eval(&format!("window.__w.postMessage({{text: 'hello'}}, '{base}')"));
    p.eval("window.__w.postMessage({text: 'blocked'}, 'https://wrong.example')");
    for _ in 0..6 {
        p.frame();
    }
    p.app.active_tab = 1;
    assert_eq!(p.eval("window.__msgs.join(',')"), format!("true|{base}|hello"));
    p.app.active_tab = 0;
    assert_eq!(
        p.eval("window.__replies.join(',')"),
        format!("true|{base}|boot,true|{base}|pong:hello")
    );

    // 3. focus() switches active tab back to the popup tab.
    p.app.active_tab = 0;
    p.eval("window.__w.focus()");
    p.frame();
    assert_eq!(p.app.active_tab, 1);

    // 4. Subsequent location.href assignment navigates the existing popup tab (no duplicate tab).
    p.app.active_tab = 0;
    p.eval("window.__w.location.href = '/popup2'");
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs.len(), 2);
    assert_eq!(p.app.tabs[1].url.path, "/popup2");

    // 5. Re-targeting the same open named popup reuses the handle and existing tab.
    assert_eq!(p.eval("String(window.open('/popup1', 'cardWin') === window.__w)"), "true");
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs.len(), 2);
    assert_eq!(p.app.tabs[1].url.path, "/popup1");

    // 6. close() closes the real opened tab and updates `closed`.
    p.eval("window.__w.close()");
    p.frame();
    assert_eq!(p.app.tabs.len(), 1);
    assert_eq!(p.eval("String(window.__w.closed)"), "true");

    // 7. Closing the popup tab from the browser updates `w2.closed === true` in the opener.
    click_at(&mut p, 50.0, 60.0);
    assert_eq!(p.app.tabs.len(), 2);
    p.app.close_tab(1);
    p.frame();
    assert_eq!(p.app.tabs.len(), 1);
    assert_eq!(p.eval("String(window.__w2.closed)"), "true");

    drop(task);
}

#[test]
fn window_open_resolves_named_iframes_and_caller_relative_urls() {
    let (base, task) = common::server(6, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        if path == "/favicon.ico" {
            return common::response("204 No Content", "", "");
        }
        match path {
            "/host/page" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body>
                  <iframe id="pv" name="preview" src="/preview/init"></iframe>
                  <iframe id="sub" src="/embedded/page"></iframe>
                </body>"#,
            ),
            "/preview/init" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body>Preview Init</body>"#,
            ),
            "/preview/updated" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body>Preview Updated</body>"#,
            ),
            "/embedded/page" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body><script>
                  window.addEventListener('message', (e) => {
                    if (e.data === 'go') window.open('next', '_top');
                  });
                </script>Embedded</body>"#,
            ),
            "/embedded/next" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body>Embedded Next</body>"#,
            ),
            _ => common::response("404 Not Found", "", ""),
        }
    });

    let mut p = Page::open(&format!("{base}/host/page"));
    for _ in 0..10 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    // 1. window.open('/preview/updated', 'preview') navigates the existing named iframe
    // without requiring user activation and without creating a new tab.
    let same_win = p.eval("String(window.open('/preview/updated', 'preview') === document.getElementById('pv').contentWindow)");
    assert_eq!(same_win, "true");
    assert_eq!(p.app.tabs.len(), 1);
    for _ in 0..10 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        p.eval("document.getElementById('pv').contentWindow.location.pathname"),
        "/preview/updated"
    );

    // 2. Relative URL passed from an iframe at `/embedded/page` targeting `_top` resolves
    // against `/embedded/page` (`/embedded/next`), not `/host/page` (`/host/next`).
    p.eval("document.getElementById('sub').contentWindow.postMessage('go', '*')");
    for _ in 0..16 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.cur_tab().url.path, "/embedded/next");
    drop(task);
}

#[test]
fn target_blank_preserves_navigation_initiator_and_referrer_policy() {
    use ferrum_platform::MouseButton;
    use std::sync::{Arc, Mutex};

    let seen_headers: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let seen_b = Arc::clone(&seen_headers);
    let (target_base_ip, task_b) = common::server(4, move |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/").to_owned();
        if path == "/favicon.ico" {
            return common::response("204 No Content", "", "");
        }
        seen_b.lock().unwrap().push((path, req.to_owned()));
        common::response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            "<!doctype html><body>Target</body>",
        )
    });
    // Use `localhost` for target while opener is `127.0.0.1` so the navigation is cross-site.
    let target_base = target_base_ip.replacen("127.0.0.1", "localhost", 1);
    let html = format!(
        r#"<!doctype html><body style="margin:0">
          <a id="a1" href="{target_base}/item1" target="_blank" style="display:block;width:200px;height:40px">Item 1</a>
          <a id="a2" href="{target_base}/item2" target="_blank" rel="noreferrer" style="display:block;width:200px;height:40px">Item 2</a>
        </body>"#
    );
    let (opener_base, task_a) = common::server(2, move |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        if path == "/favicon.ico" {
            return common::response("204 No Content", "", "");
        }
        common::response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            &html,
        )
    });

    let mut p = Page::open(&format!("{opener_base}/catalog"));
    let target_url = ferrum_net::Url::parse(&format!("{target_base}/item1")).unwrap();
    assert!(p.app.http.cookies.store_from_header(&target_url, "strict_tok=SECRET; SameSite=Strict; Path=/"));
    assert!(p.app.http.cookies.store_from_header(&target_url, "lax_tok=OK; SameSite=Lax; Path=/"));

    let click_at = |p: &mut Page, cx: f32, cy: f32| {
        let vp = p.app.chrome_layout.webpage_viewport;
        let (x, y) = (vp.x + cx, vp.y + cy);
        for ev in [
            WindowEvent::MouseDown {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            WindowEvent::MouseUp {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
        ] {
            p.app.handle_event(ev, &mut p.window);
        }
        for _ in 0..8 {
            p.frame();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };

    // 1. Cross-site target=_blank preserves cross-site Sec-Fetch-Site, Referer, and SameSite=Strict exclusion.
    click_at(&mut p, 50.0, 20.0);
    assert_eq!(p.app.tabs.len(), 2);

    // 2. Cross-site target=_blank rel="noreferrer" omits Referer while still enforcing cross-site Sec-Fetch-Site / SameSite=Strict.
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 60.0);
    assert_eq!(p.app.tabs.len(), 3);

    let captured = seen_headers.lock().unwrap();
    let req1 = captured.iter().find(|(path, _)| path == "/item1").expect("request for /item1").1.to_ascii_lowercase();
    assert!(req1.contains("sec-fetch-site: cross-site"), "req1 headers:\n{req1}");
    assert!(req1.contains(&format!("referer: {opener_base}/")), "req1 headers:\n{req1}");
    assert!(req1.contains("lax_tok=ok"), "req1 headers:\n{req1}");
    assert!(!req1.contains("strict_tok=secret"), "SameSite=Strict cookie leaked on _blank:\n{req1}");

    let req2 = captured.iter().find(|(path, _)| path == "/item2").expect("request for /item2").1.to_ascii_lowercase();
    assert!(req2.contains("sec-fetch-site: cross-site"), "req2 headers:\n{req2}");
    assert!(!req2.contains("referer:"), "rel=noreferrer leaked Referer:\n{req2}");
    assert!(!req2.contains("strict_tok=secret"), "SameSite=Strict cookie leaked on noreferrer _blank:\n{req2}");

    drop(task_a);
    drop(task_b);
}

#[test]
fn popup_ids_survive_opener_reload_noopener_bypasses_named_iframe_and_anchor_preserves_script_open() {
    use ferrum_platform::MouseButton;

    let (base, task) = common::server(10, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        if path == "/favicon.ico" {
            return common::response("204 No Content", "", "");
        }
        match path {
            "/opener" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body style="margin:0">
                  <button id="open-btn" style="display:block;width:200px;height:40px">Open</button>
                  <button id="noop-btn" style="display:block;width:200px;height:40px">NoopenerNamed</button>
                  <a id="both-link" href="/anchor-dest" target="_blank" style="display:block;width:200px;height:40px">Both</a>
                  <iframe id="pv" name="preview" src="/preview-init" style="width:100px;height:40px"></iframe>
                  <script>
                    document.getElementById('open-btn').addEventListener('click', () => {
                      window.__p = window.open('/pop', '_blank');
                    });
                    document.getElementById('noop-btn').addEventListener('click', () => {
                      window.__noopRet = window.open('/fresh-tab', 'preview', 'noopener');
                    });
                    document.getElementById('both-link').addEventListener('click', () => {
                      window.open('/script-dest', '_blank');
                    });
                  </script>
                </body>"#,
            ),
            "/preview-init" | "/pop" | "/fresh-tab" | "/anchor-dest" | "/script-dest" => {
                common::response(
                    "200 OK",
                    "Content-Type: text/html; charset=utf-8\r\n",
                    &format!("<!doctype html><body>{path}</body>"),
                )
            }
            _ => common::response("404 Not Found", "", ""),
        }
    });

    let mut p = Page::open(&format!("{base}/opener"));
    let click_at = |p: &mut Page, cx: f32, cy: f32| {
        let vp = p.app.chrome_layout.webpage_viewport;
        let (x, y) = (vp.x + cx, vp.y + cy);
        for ev in [
            WindowEvent::MouseDown {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            WindowEvent::MouseUp {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
        ] {
            p.app.handle_event(ev, &mut p.window);
        }
        for _ in 0..8 {
            p.frame();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };

    // 1. Open popup #1, reload opener tab, then open popup #2.
    click_at(&mut p, 50.0, 20.0);
    assert_eq!(p.app.tabs.len(), 2);
    p.app.active_tab = 0;
    p.app.tabs[0].reload(&mut p.app.storage);
    for _ in 0..10 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    click_at(&mut p, 50.0, 20.0);
    assert_eq!(p.app.tabs.len(), 3);
    let old_tab_id = p.app.tabs[1].id;
    let new_tab_id = p.app.tabs[2].id;

    // Closing popup #1 from UI must NOT mark the post-reload popup #2 handle closed.
    p.app.close_tab(1);
    p.frame();
    p.app.active_tab = 0;
    assert_eq!(p.app.tabs.len(), 2);
    assert_eq!(p.app.tabs[1].id, new_tab_id);
    assert_ne!(p.app.tabs[1].id, old_tab_id);
    assert_eq!(p.eval("String(window.__p.closed)"), "false");

    // Closing popup #2 via the new document's handle closes popup #2 cleanly.
    p.eval("window.__p.close()");
    p.frame();
    assert_eq!(p.app.tabs.len(), 1);
    assert_eq!(p.eval("String(window.__p.closed)"), "true");

    // 2. window.open(url, 'preview', 'noopener') opens a new tab instead of overwriting `<iframe name="preview">`.
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 60.0);
    assert_eq!(p.app.tabs.len(), 2);
    assert_eq!(p.app.tabs[1].url.path, "/fresh-tab");
    p.app.active_tab = 0;
    assert_eq!(p.eval("String(window.__noopRet)"), "null");
    assert_eq!(
        p.eval("document.getElementById('pv').contentWindow.location.pathname"),
        "/preview-init"
    );

    // 3. Non-prevented <a target="_blank"> click whose handler also calls window.open() opens BOTH tabs.
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 100.0);
    assert_eq!(p.app.tabs.len(), 4);
    let paths: Vec<&str> = p.app.tabs.iter().map(|t| t.url.path.as_str()).collect();
    assert!(paths.contains(&"/anchor-dest"), "paths={paths:?}");
    assert!(paths.contains(&"/script-dest"), "paths={paths:?}");

    drop(task);
}

#[test]
fn pseudo_element_hit_offsets_and_document_referrer_policy_on_target_blank() {
    use ferrum_platform::MouseButton;
    use std::sync::{Arc, Mutex};

    // 1. Positioned ::after starting at (40, 20) inside its owner reports owner-relative
    // offsetX/offsetY (50, 30), not pseudo-box-relative (10, 10).
    let mut p = Page::new(
        r#"<!doctype html>
        <style>
          body { margin: 0; }
          #owner { position: relative; width: 120px; height: 80px; background: #eee; }
          #owner::after { content: ""; position: absolute; left: 40px; top: 20px; width: 60px; height: 40px; }
        </style>
        <div id="owner"></div>
        <script>
          window.__off = '';
          document.getElementById('owner').addEventListener('click', (e) => {
            window.__off = Math.round(e.offsetX) + ',' + Math.round(e.offsetY);
          });
        </script>"#,
    );
    let vp = p.app.chrome_layout.webpage_viewport;
    for ev in [
        WindowEvent::MouseDown {
            x: vp.x + 50.0,
            y: vp.y + 30.0,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
        },
        WindowEvent::MouseUp {
            x: vp.x + 50.0,
            y: vp.y + 30.0,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
        },
    ] {
        p.app.handle_event(ev, &mut p.window);
    }
    p.frame();
    assert_eq!(p.eval("window.__off"), "50,30");

    // 2. Document `Referrer-Policy: no-referrer` applies to `<a target="_blank">` without
    // per-link rel/referrerpolicy attributes.
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen_b = Arc::clone(&seen);
    let (target_base_ip, task_b) = common::server(2, move |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        if path == "/favicon.ico" {
            return common::response("204 No Content", "", "");
        }
        seen_b.lock().unwrap().push(req.to_owned());
        common::response("200 OK", "Content-Type: text/html\r\n", "<!doctype html>ok")
    });
    let target_base = target_base_ip.replacen("127.0.0.1", "localhost", 1);
    let html = format!(
        r#"<!doctype html><body style="margin:0"><a href="{target_base}/dest" target="_blank" style="display:block;width:200px;height:40px">Go</a></body>"#
    );
    let (opener_base, task_a) = common::server(2, move |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        if path == "/favicon.ico" {
            return common::response("204 No Content", "", "");
        }
        common::response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\nReferrer-Policy: no-referrer\r\n",
            &html,
        )
    });
    let mut p2 = Page::open(&format!("{opener_base}/doc"));
    let vp2 = p2.app.chrome_layout.webpage_viewport;
    for ev in [
        WindowEvent::MouseDown {
            x: vp2.x + 50.0,
            y: vp2.y + 20.0,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
        },
        WindowEvent::MouseUp {
            x: vp2.x + 50.0,
            y: vp2.y + 20.0,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
        },
    ] {
        p2.app.handle_event(ev, &mut p2.window);
    }
    for _ in 0..8 {
        p2.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let req = seen.lock().unwrap().first().expect("request to /dest").to_ascii_lowercase();
    assert!(req.contains("sec-fetch-site: cross-site"), "headers:\n{req}");
    assert!(!req.contains("referer:"), "document Referrer-Policy: no-referrer leaked Referer:\n{req}");

    drop(task_a);
    drop(task_b);
}

#[test]
fn iframe_opened_popup_routes_replies_to_opening_realm_and_self_window_name_navigates_in_place() {
    use ferrum_platform::MouseButton;

    let (base, task) = common::server(6, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        if path == "/favicon.ico" {
            return common::response("204 No Content", "", "");
        }
        match path {
            "/host" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body style="margin:0">
                  <button id="from-iframe" style="display:block;width:200px;height:40px">OpenFromIframe</button>
                  <a id="self-named" href="/same-tab" target="mywin" style="display:block;width:200px;height:40px">SelfNamed</a>
                  <iframe id="child"></iframe>
                  <script>
                    window.name = 'mywin';
                    window.__outerMsgs = [];
                    window.addEventListener('message', (e) => { window.__outerMsgs.push(e.data); });
                    const cw = document.getElementById('child').contentWindow;
                    cw.eval(`
                      window.__childMsgs = [];
                      window.addEventListener('message', (e) => {
                        window.__childMsgs.push((e.source === window.__pw) + ':' + e.data);
                      });
                      window.openPop = () => { window.__pw = window.open('/child-pop', '_blank'); };
                    `);
                    document.getElementById('from-iframe').addEventListener('click', () => {
                      cw.openPop();
                    });
                  </script>
                </body>"#,
            ),
            "/child-pop" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body><script>
                  if (window.opener) window.opener.postMessage('to-iframe', '*');
                </script>Pop</body>"#,
            ),
            "/same-tab" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                "<!doctype html><body>SameTab</body>",
            ),
            _ => common::response("404 Not Found", "", ""),
        }
    });

    let mut p = Page::open(&format!("{base}/host"));
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let click_at = |p: &mut Page, cx: f32, cy: f32| {
        let vp = p.app.chrome_layout.webpage_viewport;
        let (x, y) = (vp.x + cx, vp.y + cy);
        for ev in [
            WindowEvent::MouseDown {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            WindowEvent::MouseUp {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
        ] {
            p.app.handle_event(ev, &mut p.window);
        }
        for _ in 0..10 {
            p.frame();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };

    // 1. Popup opened by in-heap child iframe sends window.opener.postMessage() back to
    // the opening iframe realm (not realm 0).
    click_at(&mut p, 50.0, 20.0);
    assert_eq!(p.app.tabs.len(), 2);
    p.app.active_tab = 0;
    assert_eq!(p.eval("window.__outerMsgs.length"), "0");
    assert_eq!(
        p.eval("document.getElementById('child').contentWindow.__childMsgs.join(',')"),
        "true:to-iframe"
    );

    // 2. Clicking <a target="mywin"> when window.name === "mywin" navigates in place (no new tab).
    let tabs_before = p.app.tabs.len();
    click_at(&mut p, 50.0, 60.0);
    assert_eq!(p.app.tabs.len(), tabs_before);
    assert_eq!(p.app.tabs[0].url.path, "/same-tab");

    drop(task);
}

#[test]
fn popup_inherits_sandbox_initializes_window_name_and_forwards_from_http_iframe() {
    use ferrum_platform::MouseButton;

    let (base, task) = common::server(12, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        if path == "/favicon.ico" {
            return common::response("204 No Content", "", "");
        }
        match path {
            "/host" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body style="margin:0">
                  <iframe id="sb-locked" sandbox="allow-scripts allow-popups" src="/child-sb"
                          style="display:block;border:0;width:200px;height:40px"></iframe>
                  <iframe id="sb-escape" sandbox="allow-scripts allow-popups allow-popups-to-escape-sandbox" src="/child-esc"
                          style="display:block;border:0;width:200px;height:40px"></iframe>
                  <iframe id="http-child" src="/child-http"
                          style="display:block;border:0;width:200px;height:40px"></iframe>
                </body>"#,
            ),
            "/child-sb" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body style="margin:0">
                  <button id="b" style="width:200px;height:40px" onclick="window.open('/sb-pop', 'sbWin')">OpenSB</button>
                </body>"#,
            ),
            "/child-esc" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body style="margin:0">
                  <button id="b" style="width:200px;height:40px" onclick="window.open('/sb-pop', 'escWin')">OpenEsc</button>
                </body>"#,
            ),
            "/sb-pop" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body style="margin:0">
                  <a id="self-link" href="/sb-pop-next" target="escWin" style="display:block;width:200px;height:40px">SelfLink</a>
                  <form id="f" action="/form-submitted"><button type="submit">Go</button></form>
                  <script>
                    window.__initName = window.name;
                    window.__initOrigin = window.origin;
                  </script>
                </body>"#,
            ),
            "/sb-pop-next" | "/form-submitted" | "/http-pop-2" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                &format!("<!doctype html><body>{path}</body>"),
            ),
            "/child-http" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body style="margin:0">
                  <button id="b" style="width:200px;height:40px">OpenHttp</button>
                  <script>
                    window.__childReplies = [];
                    window.addEventListener('message', (e) => { window.__childReplies.push(e.data); });
                    document.getElementById('b').addEventListener('click', () => {
                      window.__hp = window.open('/http-pop-1', 'httpPop');
                    });
                    window.addEventListener('message', (e) => {
                      if (e.data === 'nav') window.__hp.location.href = '/http-pop-2';
                      if (e.data === 'close') window.__hp.close();
                    });
                  </script>
                </body>"#,
            ),
            "/http-pop-1" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body><script>
                  window.__popName = window.name;
                  if (window.opener) window.opener.postMessage('from-http-pop', '*');
                </script>Pop1</body>"#,
            ),
            _ => common::response("404 Not Found", "", ""),
        }
    });

    let mut p = Page::open(&format!("{base}/host"));
    for _ in 0..12 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let click_at = |p: &mut Page, cx: f32, cy: f32| {
        let vp = p.app.chrome_layout.webpage_viewport;
        let (x, y) = (vp.x + cx, vp.y + cy);
        for ev in [
            WindowEvent::MouseDown {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            WindowEvent::MouseUp {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
        ] {
            p.app.handle_event(ev, &mut p.window);
        }
        for _ in 0..12 {
            p.frame();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };

    // 1. Popup from `sandbox="allow-scripts allow-popups"` (without allow-popups-to-escape-sandbox)
    // inherits opaque origin (`window.origin === "null"`) and disabled form submission, and gets `window.name`.
    click_at(&mut p, 50.0, 20.0);
    assert_eq!(p.app.tabs.len(), 2);
    assert_eq!(p.eval("window.__initName"), "sbWin");
    assert_eq!(p.eval("window.__initOrigin"), "null");
    p.eval("document.getElementById('f').submit()");
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        p.app.cur_tab().url.path,
        "/sb-pop",
        "sandboxed popup without allow-forms must block form submission"
    );

    // 2. Popup from `sandbox="allow-scripts allow-popups allow-popups-to-escape-sandbox"` escapes sandbox,
    // gets real origin and `window.name === 'escWin'`, and clicking `<a target="escWin">` navigates in place.
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 60.0);
    assert_eq!(p.app.tabs.len(), 3);
    assert_eq!(p.eval("window.__initName"), "escWin");
    assert_eq!(p.eval("window.__initOrigin"), base);
    click_at(&mut p, 50.0, 20.0);
    assert_eq!(p.app.tabs.len(), 3, "<a target='escWin'> inside popup named 'escWin' must navigate in place");
    assert_eq!(p.app.cur_tab().url.path, "/sb-pop-next");

    // 3. Host-managed HTTP `<iframe>` opens a popup, gets `window.name === 'httpPop'`,
    // receives reply from `window.opener.postMessage`, navigates via `location.href`, and closes the tab.
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 100.0);
    assert_eq!(p.app.tabs.len(), 4);
    assert_eq!(p.app.tabs[3].url.path, "/http-pop-1");
    assert_eq!(p.eval("window.__popName"), "httpPop");
    p.app.active_tab = 0;
    p.eval("document.getElementById('http-child').contentWindow.postMessage('nav', '*')");
    for _ in 0..14 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs.len(), 4);
    assert_eq!(p.app.tabs[3].url.path, "/http-pop-2");
    p.eval("document.getElementById('http-child').contentWindow.postMessage('close', '*')");
    for _ in 0..10 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs.len(), 3);

    drop(task);
}

#[test]
fn anchor_target_reuses_existing_named_popup_and_tracks_window_name_updates() {
    use ferrum_platform::MouseButton;

    let (base, task) = common::server(24, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        if path == "/favicon.ico" {
            return common::response("204 No Content", "", "");
        }
        match path {
            "/host" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body style="margin:0">
                  <button id="open-btn" style="display:block;width:200px;height:30px"
                          onclick="window.__w = window.open('/p1', 'preview')">Open</button>
                  <a id="a-mouse" href="/p2" target="preview"
                     style="display:block;width:200px;height:30px">Mouse</a>
                  <button id="btn-prog" style="display:block;width:200px;height:30px"
                          onclick="document.getElementById('a-prog').click()">Prog</button>
                  <a id="a-prog" href="/p3" target="preview" style="display:none">ProgLink</a>
                  <a id="a-noop" href="/p4" target="preview" rel="noopener"
                     style="display:block;width:200px;height:30px">Noop</a>
                  <a id="a-renamed" href="/p7" target="renamed"
                     style="display:block;width:200px;height:30px">Renamed</a>
                </body>"#,
            ),
            "/p1" | "/p2" | "/p3" | "/p4" | "/p5" | "/p7" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                &format!(
                    "<!doctype html><body><script>window.__seenName = window.name;</script>{path}</body>"
                ),
            ),
            _ => common::response("404 Not Found", "", ""),
        }
    });

    let mut p = Page::open(&format!("{base}/host"));
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let click_at = |p: &mut Page, cx: f32, cy: f32| {
        let vp = p.app.chrome_layout.webpage_viewport;
        let (x, y) = (vp.x + cx, vp.y + cy);
        for ev in [
            WindowEvent::MouseDown {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            WindowEvent::MouseUp {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
        ] {
            p.app.handle_event(ev, &mut p.window);
        }
        for _ in 0..10 {
            p.frame();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };

    // 1. Open named popup `'preview'` via `window.open`.
    click_at(&mut p, 50.0, 15.0);
    assert_eq!(p.app.tabs.len(), 2);
    assert_eq!(p.app.tabs[1].url.path, "/p1");
    assert_eq!(p.eval("window.__seenName"), "preview");

    // 2. Mouse click on `<a target="preview">` reuses tab 1 instead of opening tab 2.
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 45.0);
    assert_eq!(p.app.tabs.len(), 2, "<a target='preview'> must reuse existing popup tab");
    assert_eq!(p.app.active_tab, 1);
    assert_eq!(p.app.tabs[1].url.path, "/p2");

    // 3. Programmatic `anchor.click()` on `<a target="preview">` also reuses tab 1.
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 75.0);
    assert_eq!(p.app.tabs.len(), 2, "programmatic a.click() must reuse existing popup tab");
    assert_eq!(p.app.active_tab, 1);
    assert_eq!(p.app.tabs[1].url.path, "/p3");

    // 4. `<a target="preview" rel="noopener">` opens a fresh tab without reusing tab 1.
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 105.0);
    assert_eq!(p.app.tabs.len(), 3, "rel=noopener must not reuse named popup");
    assert_eq!(p.app.tabs[2].url.path, "/p4");
    assert_eq!(p.eval("window.__seenName"), "");

    // 5. Rename tab 1 to `'renamed'` and navigate same-origin; new name persists
    // and `<a target="renamed">` reuses tab 1 while `<a target="preview">` opens a new tab.
    p.app.active_tab = 1;
    p.eval("window.name = 'renamed'; location.href = '/p5';");
    for _ in 0..10 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs[1].url.path, "/p5");
    assert_eq!(p.eval("window.__seenName"), "renamed");

    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 135.0);
    assert_eq!(p.app.tabs.len(), 3, "<a target='renamed'> must reuse renamed tab 1");
    assert_eq!(p.app.active_tab, 1);
    assert_eq!(p.app.tabs[1].url.path, "/p7");

    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 45.0);
    assert_eq!(p.app.tabs.len(), 4, "old name 'preview' must open a new tab after rename");
    assert_eq!(p.app.tabs[3].url.path, "/p2");

    drop(task);
}

#[test]
fn sibling_popup_alias_handle_and_script_open_after_window_name_change() {
    use ferrum_platform::MouseButton;

    let (base, task) = common::server(24, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        if path == "/favicon.ico" {
            return common::response("204 No Content", "", "");
        }
        match path {
            "/host" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body style="margin:0">
                  <button id="open-a" style="display:block;width:200px;height:30px"
                          onclick="window.__wa = window.open('/pop-a', 'winA')">A</button>
                  <button id="open-b" style="display:block;width:200px;height:30px"
                          onclick="window.__wb = window.open('/pop-b', 'winB')">B</button>
                  <button id="open-preview" style="display:block;width:200px;height:30px"
                          onclick="window.__wp = window.open('/p-first', 'preview')">P1</button>
                  <button id="open-preview-2" style="display:block;width:200px;height:30px"
                          onclick="window.__wp2 = window.open('/p-second', 'preview')">P2</button>
                  <button id="open-renamed" style="display:block;width:200px;height:30px"
                          onclick="window.__wp3 = window.open('/p-third', 'renamed')">P3</button>
                </body>"#,
            ),
            "/pop-a" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body style="margin:0">
                  <button id="reuse-b" style="display:block;width:200px;height:30px"
                          onclick="window.__aliasB = window.open('/pop-b-2', 'winB')">ReuseB</button>
                  <script>
                    window.__replies = [];
                    window.addEventListener('message', (e) => { window.__replies.push(e.data); });
                  </script>
                </body>"#,
            ),
            "/pop-b" | "/pop-b-2" | "/pop-b-3" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                &format!(
                    r#"<!doctype html><body><script>
                      window.__msgs = [];
                      window.addEventListener('message', (e) => {{
                        window.__msgs.push(e.data);
                        if (e.source) e.source.postMessage('ack:' + e.data, '*');
                      }});
                    </script>{path}</body>"#
                ),
            ),
            "/p-first" | "/p-second" | "/p-third" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                &format!("<!doctype html><body><script>window.__n = window.name;</script>{path}</body>"),
            ),
            _ => common::response("404 Not Found", "", ""),
        }
    });

    let mut p = Page::open(&format!("{base}/host"));
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let click_at = |p: &mut Page, cx: f32, cy: f32| {
        let vp = p.app.chrome_layout.webpage_viewport;
        let (x, y) = (vp.x + cx, vp.y + cy);
        for ev in [
            WindowEvent::MouseDown {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            WindowEvent::MouseUp {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
        ] {
            p.app.handle_event(ev, &mut p.window);
        }
        for _ in 0..10 {
            p.frame();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };

    // 1. Host opens sibling popups `winA` (tab 1) and `winB` (tab 2).
    click_at(&mut p, 50.0, 15.0);
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 45.0);
    assert_eq!(p.app.tabs.len(), 3);
    assert_eq!(p.app.tabs[1].url.path, "/pop-a");
    assert_eq!(p.app.tabs[2].url.path, "/pop-b");

    // 2. `winA` calls `window.open('/pop-b-2', 'winB')`: must reuse tab 2 AND bind alias handle!
    p.app.active_tab = 1;
    click_at(&mut p, 50.0, 15.0);
    assert_eq!(p.app.tabs.len(), 3, "sibling window.open('winB') must reuse tab 2");
    assert_eq!(p.app.tabs[2].url.path, "/pop-b-2");

    // Alias handle controls tab 2: postMessage + reply, navigate, and close.
    p.app.active_tab = 1;
    p.eval("window.__aliasB.postMessage('from-A', '*');");
    for _ in 0..10 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.eval("window.__replies.join(',')"), "ack:from-A");
    p.eval("window.__aliasB.location.href = '/pop-b-3';");
    for _ in 0..10 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs[2].url.path, "/pop-b-3");
    p.eval("window.__aliasB.close();");
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs.len(), 2, "alias handle close() must close reused tab 2");
    assert_eq!(p.eval("String(window.__aliasB.closed)"), "true");
    p.app.active_tab = 0;
    assert_eq!(p.eval("String(window.__wb.closed)"), "true", "original opener handle must also see closed=true");

    // 3. Script `window.open` after popup changes `window.name` from `'preview'` to `'renamed'`.
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 75.0);
    assert_eq!(p.app.tabs.len(), 3);
    assert_eq!(p.app.tabs[2].url.path, "/p-first");
    assert_eq!(p.eval("window.__n"), "preview");
    p.eval("window.name = 'renamed';");
    for _ in 0..6 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    // Opening `'preview'` again must create a new tab (tab 3) instead of navigating renamed tab 2.
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 105.0);
    assert_eq!(p.app.tabs.len(), 4, "window.open('preview') must open a new tab after rename");
    assert_eq!(p.app.tabs[2].url.path, "/p-first");
    assert_eq!(p.app.tabs[3].url.path, "/p-second");

    // Opening `'renamed'` reuses tab 2 and returns the original handle.
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 135.0);
    assert_eq!(p.app.tabs.len(), 4, "window.open('renamed') must reuse renamed tab 2");
    assert_eq!(p.app.tabs[2].url.path, "/p-third");
    p.app.active_tab = 0;
    assert_eq!(p.eval("String(window.__wp3 === window.__wp)"), "true");

    drop(task);
}

#[test]
fn non_activated_sibling_lookup_preserves_empty_url_doc_and_opener_messaging_survives_reload() {
    use ferrum_platform::MouseButton;

    let (base, task) = common::server(24, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        if path == "/favicon.ico" {
            return common::response("204 No Content", "", "");
        }
        match path {
            "/host" | "/host-reloaded" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body style="margin:0">
                  <button id="open-a" style="display:block;width:200px;height:30px"
                          onclick="window.__wa = window.open('/sib-a', 'sibA')">A</button>
                  <button id="open-b" style="display:block;width:200px;height:30px"
                          onclick="window.__wb = window.open('/sib-b', 'sibB')">B</button>
                  <script>
                    window.__hostInbox = [];
                    window.__lastSource = null;
                    window.addEventListener('message', (e) => {
                      window.__hostInbox.push(e.origin + '|' + e.data);
                      window.__lastSource = e.source;
                    });
                  </script>
                </body>"#,
            ),
            "/sib-a" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body><script>
                  window.__aInbox = [];
                  window.addEventListener('message', (e) => { window.__aInbox.push(e.data); });
                </script>SibA</body>"#,
            ),
            "/sib-b" | "/sib-b-next" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                &format!(
                    r#"<!doctype html><body><script>
                      window.__marker = 'alive:{path}';
                      window.__bInbox = [];
                      window.addEventListener('message', (e) => {{ window.__bInbox.push(e.data); }});
                    </script>{path}</body>"#
                ),
            ),
            _ => common::response("404 Not Found", "", ""),
        }
    });

    let mut p = Page::open(&format!("{base}/host"));
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let click_at = |p: &mut Page, cx: f32, cy: f32| {
        let vp = p.app.chrome_layout.webpage_viewport;
        let (x, y) = (vp.x + cx, vp.y + cy);
        for ev in [
            WindowEvent::MouseDown {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            WindowEvent::MouseUp {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
        ] {
            p.app.handle_event(ev, &mut p.window);
        }
        for _ in 0..10 {
            p.frame();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };

    // Host opens sibling popups `sibA` (tab 1) and `sibB` (tab 2).
    click_at(&mut p, 50.0, 15.0);
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 45.0);
    assert_eq!(p.app.tabs.len(), 3);
    assert_eq!(p.app.tabs[2].url.path, "/sib-b");

    // 1. Without transient user activation, `sibA` calls `window.open('', 'sibB')`:
    // must return a live handle and PRESERVE `sibB`'s existing document (not navigate to about:blank!).
    p.app.active_tab = 1;
    assert_eq!(
        p.eval("window.__hB = window.open('', 'sibB'); String(window.__hB !== null && !window.__hB.closed)"),
        "true"
    );
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs.len(), 3);
    assert_eq!(p.app.tabs[2].url.path, "/sib-b", "empty URL lookup must preserve sibB's document");
    p.app.active_tab = 2;
    assert_eq!(p.eval("window.__marker"), "alive:/sib-b");

    // Non-activated handle controls `sibB` (postMessage + navigate without creating a new tab).
    p.app.active_tab = 1;
    p.eval("window.__hB.postMessage('ping-sib', '*');");
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    p.app.active_tab = 2;
    assert_eq!(p.eval("window.__bInbox.join(',')"), "ping-sib");

    // Non-activated `window.open('/sib-b-next', 'sibB')` navigates existing `sibB`.
    p.app.active_tab = 1;
    p.eval("window.open('/sib-b-next', 'sibB');");
    for _ in 0..10 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs.len(), 3);
    assert_eq!(p.app.tabs[2].url.path, "/sib-b-next");

    // Non-activated `window.open('/sib-b-next', 'nonexistent')` must still be blocked by popup blocker.
    p.app.active_tab = 1;
    assert_eq!(p.eval("String(window.open('/sib-b-next', 'nonexistent'))"), "null");
    for _ in 0..4 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs.len(), 3);

    // 2. Opener navigates to a replacement same-origin document (`/host-reloaded`);
    // `sibA`'s `window.opener.postMessage` must still reach the replacement document
    // (honoring targetOrigin), and `event.source` on the reloaded opener can reply back!
    p.app.active_tab = 0;
    p.eval("location.href = '/host-reloaded';");
    for _ in 0..10 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs[0].url.path, "/host-reloaded");

    p.app.active_tab = 1;
    assert_eq!(p.eval("String(window.opener.closed)"), "false");
    p.eval(&format!(
        "window.opener.postMessage('wrong-origin', 'https://other.invalid'); window.opener.postMessage('after-reload', '{base}');"
    ));
    for _ in 0..10 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    p.app.active_tab = 0;
    assert_eq!(
        p.eval("window.__hostInbox.join(',')"),
        format!("{base}|after-reload"),
        "reloaded opener must receive postMessage with targetOrigin validation"
    );
    p.eval("window.__lastSource.postMessage('back-from-reloaded', '*');");
    for _ in 0..10 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    p.app.active_tab = 1;
    assert_eq!(p.eval("window.__aInbox.join(',')"), "back-from-reloaded");

    // 3. Reloading `sibA` preserves its `host_named_windows` snapshot so a non-activated
    // `window.open('', 'sibB')` still resolves `sibB` without recreating or erasing it.
    p.app.tabs[1].reload(&mut p.app.storage);
    for _ in 0..10 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    p.app.active_tab = 1;
    assert_eq!(
        p.eval("const h = window.open('', 'sibB'); String(h !== null && !h.closed)"),
        "true",
        "reloaded sibling tab must retain host_named_windows for non-activated lookup"
    );
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs.len(), 3);
    assert_eq!(p.app.tabs[2].url.path, "/sib-b-next");

    // 4. Reloaded opener opens a fresh popup and still receives distinct rebound handle
    // from surviving `sibA` (closing `event.source` closes `sibA`, leaving the new popup open).
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 15.0);
    assert_eq!(p.app.tabs.len(), 3); // reuses `sibA`
    p.app.active_tab = 1;
    p.eval("window.opener.postMessage('again-from-a', '*');");
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    p.app.active_tab = 0;
    assert_eq!(
        p.eval("String(window.__lastSource !== null && window.__lastSource !== window.__wa)"),
        "true"
    );
    p.eval("window.__lastSource.close();");
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs.len(), 2, "rebound handle close() must close surviving sibA cleanly");
    assert_eq!(p.app.tabs[1].url.path, "/sib-b-next");

    drop(task);
}

#[test]
fn popup_consumes_activation_resolves_live_base_and_avoids_opener_cycle() {
    use ferrum_platform::MouseButton;

    let (base, task) = common::server(24, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        if path == "/favicon.ico" {
            return common::response("204 No Content", "", "");
        }
        match path {
            "/old/host" | "/new/dir/index.html" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body style="margin:0">
                  <button id="double-open" style="display:block;width:200px;height:30px"
                          onclick="window.__first = window.open('/pop', 'p1'); window.__second = window.open('/pop2', '_blank');">Open</button>
                  <script>
                    window.name = 'mainHost';
                    window.__hostOpener = String(window.opener);
                  </script>
                </body>"#,
            ),
            "/pop" | "/pop2" | "/new/dir/leaf" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                &format!("<!doctype html><body>{path}</body>"),
            ),
            _ => common::response("404 Not Found", "", ""),
        }
    });

    let mut p = Page::open(&format!("{base}/old/host"));
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let vp = p.app.chrome_layout.webpage_viewport;
    let (x, y) = (vp.x + 50.0, vp.y + 15.0);
    for ev in [
        WindowEvent::MouseDown {
            x,
            y,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
        },
        WindowEvent::MouseUp {
            x,
            y,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
        },
    ] {
        p.app.handle_event(ev, &mut p.window);
    }
    for _ in 0..10 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    // 1. One trusted click creates only the first popup and consumes transient activation.
    assert_eq!(p.app.tabs.len(), 2, "second window.open in same click must be blocked after consuming activation");
    p.app.active_tab = 0;
    assert_eq!(p.eval("String(window.__first !== null && window.__second === null)"), "true");

    // 2. SPA `history.pushState` changes caller base URL; relative `w.location.href` uses live base!
    p.eval("history.pushState({}, '', '/new/dir/index.html'); window.__first.location.href = 'leaf';");
    for _ in 0..10 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs[1].url.path, "/new/dir/leaf");

    // 3. Popup targeting named top-level `'mainHost'` registers an alias without setting `tabs[0].opener`
    // (avoiding an opener cycle and preserving `window.opener === null` across reload).
    p.app.active_tab = 1;
    assert_eq!(
        p.eval("const h = window.open('', 'mainHost'); String(h !== null && !h.closed)"),
        "true"
    );
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs.len(), 2);
    p.app.tabs[0].reload(&mut p.app.storage);
    for _ in 0..10 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    p.app.active_tab = 0;
    assert_eq!(p.eval("window.__hostOpener"), "null", "reloading original top-level tab must not fabricate window.opener");

    drop(task);
}

#[test]
fn blank_popup_initializes_runtime_and_named_link_preserves_opener() {
    use ferrum_platform::MouseButton;

    let (base, task) = common::server(24, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        if path == "/favicon.ico" {
            return common::response("204 No Content", "", "");
        }
        match path {
            "/host" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body style="margin:0">
                  <button id="open-blank" style="display:block;width:200px;height:30px"
                          onclick="window.__b = window.open('about:blank', 'blankWin')">Blank</button>
                  <a id="cb-link" href="/callback" target="cbWin"
                     style="display:block;width:200px;height:30px">Callback</a>
                  <a id="cb-noop" href="/callback" target="cbNoop" rel="noopener"
                     style="display:block;width:200px;height:30px">Noop</a>
                  <script>
                    window.__inbox = [];
                    window.addEventListener('message', (e) => {
                      window.__inbox.push(e.data);
                      if (e.source && e.data === 'oauth-ok') e.source.postMessage('ack-cb', '*');
                    });
                  </script>
                </body>"#,
            ),
            "/callback" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body><script>
                  window.__hasOpener = window.opener !== null;
                  window.__cbInbox = [];
                  window.addEventListener('message', (e) => { window.__cbInbox.push(e.data); });
                  if (window.opener) window.opener.postMessage('oauth-ok', '*');
                </script>Callback</body>"#,
            ),
            _ => common::response("404 Not Found", "", ""),
        }
    });

    let mut p = Page::open(&format!("{base}/host"));
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let click_at = |p: &mut Page, cx: f32, cy: f32| {
        let vp = p.app.chrome_layout.webpage_viewport;
        let (x, y) = (vp.x + cx, vp.y + cy);
        for ev in [
            WindowEvent::MouseDown {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            WindowEvent::MouseUp {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
        ] {
            p.app.handle_event(ev, &mut p.window);
        }
        for _ in 0..10 {
            p.frame();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };

    // 1. `window.open('about:blank', 'blankWin')` from HTTP page initializes a live blank document & JS runtime.
    click_at(&mut p, 50.0, 15.0);
    assert_eq!(p.app.tabs.len(), 2);
    assert_eq!(p.app.tabs[1].url.to_string(), "about:blank");
    assert_eq!(p.eval("window.name"), "blankWin");
    assert_eq!(p.eval("String(window.opener !== null && !window.opener.closed)"), "true");
    p.eval("window.opener.postMessage('from-blank', '*');");
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    p.app.active_tab = 0;
    assert_eq!(p.eval("window.__inbox.join(',')"), "from-blank");

    // 2. `<a href="/callback" target="cbWin">` (without noopener) preserves real `window.opener`
    // and supports bidirectional postMessage via `window.opener` + `event.source`.
    click_at(&mut p, 50.0, 45.0);
    assert_eq!(p.app.tabs.len(), 3);
    assert_eq!(p.app.tabs[2].url.path, "/callback");
    assert_eq!(p.eval("String(window.__hasOpener)"), "true");
    assert_eq!(p.eval("window.__cbInbox.join(',')"), "ack-cb");
    p.app.active_tab = 0;
    assert_eq!(p.eval("window.__inbox.join(',')"), "from-blank,oauth-ok");

    // 3. `<a href="/callback" target="cbNoop" rel="noopener">` still keeps `window.opener === null`.
    click_at(&mut p, 50.0, 75.0);
    assert_eq!(p.app.tabs.len(), 4);
    assert_eq!(p.eval("String(window.__hasOpener)"), "false");

    drop(task);
}

#[test]
fn close_then_reopen_same_name_explicit_blank_reuse_and_blank_creator_origin() {
    use ferrum_platform::MouseButton;

    let (base, task) = common::server(24, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        if path == "/favicon.ico" {
            return common::response("204 No Content", "", "");
        }
        match path {
            "/dir/host" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body style="margin:0">
                  <button id="open-p" style="display:block;width:200px;height:30px"
                          onclick="window.__w = window.open('/dir/first', 'preview')">Open</button>
                  <button id="reopen-p" style="display:block;width:200px;height:30px"
                          onclick="window.__w.close(); window.__w = window.open('/dir/second', 'preview')">Reopen</button>
                  <button id="open-blank" style="display:block;width:200px;height:30px"
                          onclick="window.__b = window.open('', 'blankOrig')">Blank</button>
                  <script>
                    window.__hostMsgs = [];
                    window.addEventListener('message', (e) => { window.__hostMsgs.push(e.origin + '|' + e.data); });
                  </script>
                </body>"#,
            ),
            "/dir/first" | "/dir/second" | "/dir/rel" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                &format!("<!doctype html><body>{path}</body>"),
            ),
            _ => common::response("404 Not Found", "", ""),
        }
    });

    let mut p = Page::open(&format!("{base}/dir/host"));
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let click_at = |p: &mut Page, cx: f32, cy: f32| {
        let vp = p.app.chrome_layout.webpage_viewport;
        let (x, y) = (vp.x + cx, vp.y + cy);
        for ev in [
            WindowEvent::MouseDown {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            WindowEvent::MouseUp {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
        ] {
            p.app.handle_event(ev, &mut p.window);
        }
        for _ in 0..10 {
            p.frame();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };

    // 1. Open `'preview'`, then in one click `w.close(); w = window.open('/dir/second', 'preview')`:
    // replacement tab must stay open at `/dir/second` and handle must remain open!
    click_at(&mut p, 50.0, 15.0);
    assert_eq!(p.app.tabs.len(), 2);
    assert_eq!(p.app.tabs[1].url.path, "/dir/first");

    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 45.0);
    assert_eq!(p.app.tabs.len(), 2, "close()+reopen same name must leave replacement tab open");
    assert_eq!(p.app.tabs[1].url.path, "/dir/second");
    p.app.active_tab = 0;
    assert_eq!(p.eval("String(window.__w !== null && !window.__w.closed)"), "true");

    // 2. Explicit `window.open('about:blank', 'preview')` navigates the reused popup to `about:blank`.
    assert_eq!(p.eval("String(window.open('about:blank', 'preview') === window.__w)"), "true");
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs.len(), 2);
    assert_eq!(p.app.tabs[1].url.to_string(), "about:blank");

    // 3. Initial unsandboxed `about:blank` popup inherits creator origin and fallback base URL.
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 75.0);
    assert_eq!(p.app.tabs.len(), 3);
    assert_eq!(p.app.tabs[2].url.to_string(), "about:blank");
    assert_eq!(p.eval("location.href"), "about:blank");
    assert_eq!(p.eval("window.origin"), base);
    p.eval(&format!(
        "window.__bInbox = []; window.addEventListener('message', (e) => {{ window.__bInbox.push(e.origin + '|' + e.data); }}); window.opener.postMessage('hi-from-blank', '{base}');"
    ));
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    p.app.active_tab = 0;
    assert_eq!(
        p.eval("window.__hostMsgs.join(',')"),
        format!("{base}|hi-from-blank"),
        "blank popup messages must carry inherited creator origin"
    );
    p.eval(&format!("window.__b.postMessage('hi-to-blank', '{base}');"));
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    p.app.active_tab = 2;
    assert_eq!(
        p.eval("window.__bInbox.join(',')"),
        format!("{base}|hi-to-blank"),
        "blank popup must accept messages addressed to creator origin"
    );
    // Relative navigation from blank popup resolves against creator fallback base `/dir/host`.
    p.eval("location.href = 'rel';");
    for _ in 0..10 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs[2].url.path, "/dir/rel");

    drop(task);
}

#[test]
fn blank_popup_inherits_base_href_and_shared_handle_replies_to_sending_realm() {
    use ferrum_platform::MouseButton;

    let (base, task) = common::server(24, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        if path == "/favicon.ico" {
            return common::response("204 No Content", "", "");
        }
        match path {
            "/page" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html>
                <head><base href="/assets/"></head>
                <body style="margin:0">
                  <button id="open-blank" style="display:block;width:200px;height:30px"
                          onclick="window.__b = window.open('', 'blankBase')">Blank</button>
                  <button id="open-echo" style="display:block;width:200px;height:30px"
                          onclick="window.__shared = window.open('/echo', 'sharedPop')">Echo</button>
                  <iframe id="f2" style="width:200px;height:40px"></iframe>
                  <script>
                    window.__topReplies = [];
                    window.addEventListener('message', (e) => { window.__topReplies.push(e.data); });
                  </script>
                </body>"#,
            ),
            "/echo" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body><script>
                  window.addEventListener('message', (e) => {
                    if (e.source) e.source.postMessage('reply:' + e.data, '*');
                  });
                </script>Echo</body>"#,
            ),
            "/assets/next" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                "<!doctype html><body>assets-next</body>",
            ),
            _ => common::response("404 Not Found", "", ""),
        }
    });

    let mut p = Page::open(&format!("{base}/page"));
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let click_at = |p: &mut Page, cx: f32, cy: f32| {
        let vp = p.app.chrome_layout.webpage_viewport;
        let (x, y) = (vp.x + cx, vp.y + cy);
        for ev in [
            WindowEvent::MouseDown {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            WindowEvent::MouseUp {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
        ] {
            p.app.handle_event(ev, &mut p.window);
        }
        for _ in 0..10 {
            p.frame();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };

    // 1. Opener at `/page` with `<base href="/assets/">` opens blank popup:
    // relative `location.href = 'next'` must resolve to `/assets/next`, not `/next`.
    click_at(&mut p, 50.0, 15.0);
    assert_eq!(p.app.tabs.len(), 2);
    assert_eq!(p.app.tabs[1].url.to_string(), "about:blank");
    assert_eq!(p.eval("window.origin"), base);
    p.eval("location.href = 'next';");
    for _ in 0..10 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs[1].url.path, "/assets/next");

    // 2. Top-level opens `/echo` (`sharedPop`), then same-origin in-heap iframe `f2`
    // posts via the shared handle; popup's `e.source.postMessage` reply must arrive in `f2`!
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 45.0);
    assert_eq!(p.app.tabs.len(), 3);
    assert_eq!(p.app.tabs[2].url.path, "/echo");

    p.app.active_tab = 0;
    p.eval(
        "const cw = document.getElementById('f2').contentWindow; \
         cw.eval(\"window.__f2Replies = []; window.addEventListener('message', (e) => { window.__f2Replies.push(e.data); }); const h = window.open('', 'sharedPop'); h.postMessage('from-f2', '*');\");",
    );
    for _ in 0..12 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    p.app.active_tab = 0;
    assert_eq!(
        p.eval("document.getElementById('f2').contentWindow.eval('window.__f2Replies.join(\",\")')"),
        "reply:from-f2",
        "reply to message sent from iframe f2 must be delivered to f2, not opening realm 0"
    );
    assert_eq!(
        p.eval("window.__topReplies.join(',')"),
        "",
        "top-level realm 0 must not receive reply addressed to iframe f2"
    );

    drop(task);
}

#[test]
fn noreferrer_self_nav_reused_blank_creator_and_obsolete_alias_pruning() {
    use ferrum_platform::{Modifiers, MouseButton, WindowEvent};
    use std::sync::{Arc, Mutex};

    let referers: Arc<Mutex<Vec<(String, Option<String>)>>> = Arc::new(Mutex::new(Vec::new()));
    let referers_srv = Arc::clone(&referers);

    let (base, task) = common::server(160, move |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        let referer = req.lines().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.eq_ignore_ascii_case("referer").then(|| v.trim().to_owned())
        });
        let body = if path.starts_with("/dest-") {
            referers_srv.lock().unwrap().push((path.to_owned(), referer));
            format!("<!doctype html><html><body>dest:{path}</body></html>")
        } else {
            match path {
                "/page" => concat!(
                    "<!doctype html><html><head><base href='/assets/'></head>",
                    "<body style='margin:0'>",
                    "<button id='open-preview' style='display:block;width:120px;height:25px' ",
                    "onclick=\"window.__p = window.open('/popup-http', 'preview');\">open</button>",
                    "<button id='reuse-blank' style='display:block;width:120px;height:25px' ",
                    "onclick=\"window.open('about:blank', 'preview');\">blank</button>",
                    "<button id='open-sib-a' style='display:block;width:120px;height:25px' ",
                    "onclick=\"window.open('/sib-a', 'winA');\">a</button>",
                    "<button id='open-sib-b' style='display:block;width:120px;height:25px' ",
                    "onclick=\"window.open('/sib-b', 'winB');\">b</button>",
                    "<iframe id='sub' src='/sub'></iframe>",
                    "</body></html>",
                )
                .to_owned(),
                "/sub" => "<!doctype html><html><body>sub</body></html>".to_owned(),
                "/popup-http" => "<!doctype html><html><body>http-popup</body></html>".to_owned(),
                "/assets/reused-next" => {
                    "<!doctype html><html><body>reused-next</body></html>".to_owned()
                }
                "/sib-a" => concat!(
                    "<!doctype html><html><body>",
                    "<script>",
                    "window.__replies = [];",
                    "window.addEventListener('message', (e) => { window.__replies.push(e.data); });",
                    "</script></body></html>",
                )
                .to_owned(),
                "/sib-b" => concat!(
                    "<!doctype html><html><body>",
                    "<script>",
                    "window.addEventListener('message', (e) => {",
                    "  if (e.source) e.source.postMessage('pong:' + e.data, '*');",
                    "});",
                    "</script></body></html>",
                )
                .to_owned(),
                _ => format!("<!doctype html><html><body>{path}</body></html>"),
            }
        };
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
    });

    let mut p = Page::open(&format!("{base}/page"));
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let click_at = |p: &mut Page, cx: f32, cy: f32| {
        let vp = p.app.chrome_layout.webpage_viewport;
        let (x, y) = (vp.x + cx, vp.y + cy);
        for ev in [
            WindowEvent::MouseDown {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            WindowEvent::MouseUp {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
        ] {
            p.app.handle_event(ev, &mut p.window);
        }
        for _ in 0..8 {
            p.frame();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };

    // 1. Reusing an HTTP popup with `window.open('about:blank', 'preview')` must
    // install creator origin & `<base href>` fallback on the reused blank document.
    click_at(&mut p, 50.0, 12.0);
    assert_eq!(p.app.tabs.len(), 2);
    assert_eq!(p.app.tabs[1].url.path, "/popup-http");

    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 37.0);
    assert_eq!(p.app.tabs.len(), 2);
    assert_eq!(p.app.tabs[1].url.to_string(), "about:blank");
    p.app.active_tab = 1;
    assert_eq!(p.eval("window.origin"), base);
    p.eval("window.__got = ''; window.addEventListener('message', (e) => { window.__got = e.data; });");
    p.app.active_tab = 0;
    p.eval(&format!("window.__p.postMessage('ok-blank', '{base}');"));
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    p.app.active_tab = 1;
    assert_eq!(p.eval("window.__got"), "ok-blank");
    p.eval("location.href = 'reused-next';");
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs[1].url.path, "/assets/reused-next");

    // 2. Sibling A reloading >32 times and re-obtaining B via `window.open('', 'winB')`
    // must prune obsolete aliases so the 35th generation still communicates with B.
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 62.0); // winA -> tabs[2]
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 87.0); // winB -> tabs[3]
    assert_eq!(p.app.tabs.len(), 4);

    for round in 0..35 {
        p.app.active_tab = 2;
        p.app.tabs[2].navigate(
            ferrum_net::Url::parse(&format!("{base}/sib-a")).unwrap(),
            false,
            &mut p.app.storage,
        );
        // Each navigation replaces the JS runtime. The loopback response
        // may still be in flight after a fixed number of rendered frames.
        p.load();
        p.eval(&format!(
            "window.__b = window.open('', 'winB'); window.__b.postMessage('r{round}', '*');"
        ));
        for _ in 0..4 {
            p.frame();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    p.app.active_tab = 2;
    assert_eq!(p.eval("String(window.__b.closed)"), "false");
    assert_eq!(p.eval("window.__replies.join(',')"), "pong:r34");

    // Exhausting the 32-alias cap across 33 live sibling tabs must explicitly
    // close the rejected 33rd handle instead of leaving it silently dead.
    let opener0 = (p.app.tabs[0].id, p.app.tabs[0].nav_generation);
    for i in 0..32 {
        let mut req = ferrum_js::OpenTabRequest::bare(
            ferrum_net::Url::parse("about:blank").unwrap(),
        );
        req.window_name = Some(format!("holder_{i}"));
        p.app.open_new_tab_request(req, false, Some(opener0));
        let idx = p.app.tabs.len() - 1;
        p.app.active_tab = idx;
        p.frame();
        p.eval("window.__cap = window.open('', 'winB');");
        for _ in 0..3 {
            p.frame();
        }
    }
    let last_idx = p.app.tabs.len() - 1;
    p.app.active_tab = last_idx;
    assert_eq!(
        p.eval("String(window.__cap.closed)"),
        "true",
        "handle exceeding the live 32-alias cap (winA + 31 holders already bound) must be explicitly invalidated"
    );

    // 3. `window.open(..., '_self'/'_top'/'_parent', 'noreferrer')` must omit `Referer`.
    p.app.active_tab = 0;
    p.eval("window.open('/dest-self', '_self', 'noreferrer');");
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs[0].url.path, "/dest-self");

    // Re-open `/page` so its child iframe `/sub` can navigate `_top` and `_parent` with `noreferrer`.
    p.app.tabs[0].navigate(
        ferrum_net::Url::parse(&format!("{base}/page")).unwrap(),
        false,
        &mut p.app.storage,
    );
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    p.eval("document.getElementById('sub').contentWindow.open('/dest-top', '_top', 'noreferrer');");
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs[0].url.path, "/dest-top");

    p.app.tabs[0].navigate(
        ferrum_net::Url::parse(&format!("{base}/page")).unwrap(),
        false,
        &mut p.app.storage,
    );
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    p.eval(
        "document.getElementById('sub').contentWindow.open('/dest-parent', '_parent', 'noreferrer');",
    );
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs[0].url.path, "/dest-parent");

    let recorded = referers.lock().unwrap().clone();
    assert_eq!(
        recorded,
        vec![
            (String::from("/dest-self"), None),
            (String::from("/dest-top"), None),
            (String::from("/dest-parent"), None),
        ],
        "noreferrer top-level navigations must not send a Referer header"
    );

    drop(task);
}

#[test]
fn host_iframe_popup_rebinds_across_iframe_nav_and_close_survives_full_op_queue() {
    use ferrum_platform::{Modifiers, MouseButton, WindowEvent};

    // Separate origin for a host-managed cross-origin child iframe.
    let (iframe_base, iframe_task) = common::server(24, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        let body = match path {
            "/frame1" => concat!(
                "<!doctype html><html><body style='margin:0'>",
                "<button id='open-pop' style='display:block;width:180px;height:40px' ",
                "onclick=\"window.open('/popup', 'framePop'); location.href='/frame2';\">open</button>",
                "</body></html>",
            )
            .to_owned(),
            "/frame2" => concat!(
                "<!doctype html><html><body>",
                "<script>",
                "window.__msgs = [];",
                "window.addEventListener('message', (e) => {",
                "  window.__msgs.push(e.data);",
                "  if (e.source) e.source.postMessage('v2-ack:' + e.data, '*');",
                "});",
                "</script>frame2</body></html>",
            )
            .to_owned(),
            "/popup" => concat!(
                "<!doctype html><html><body>",
                "<script>",
                "window.__fromV2 = [];",
                "window.addEventListener('message', (e) => { window.__fromV2.push(e.data); });",
                "</script>popup</body></html>",
            )
            .to_owned(),
            _ => format!("<!doctype html><html><body>{path}</body></html>"),
        };
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
    });

    let iframe_url = format!("{iframe_base}/frame1");
    let (outer_base, outer_task) = common::server(24, move |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        let body = match path {
            "/outer" => format!(
                "<!doctype html><html><body style='margin:0'>\
                 <iframe src='{iframe_url}' style='display:block;width:220px;height:60px;border:0'></iframe>\
                 <button id='flood-close' style='display:block;width:180px;height:40px' \
                 onclick=\"window.__w = window.open('/flood-pop', 'floodPop');\">open-flood</button>\
                 </body></html>"
            ),
            "/flood-pop" => "<!doctype html><html><body>flood-pop</body></html>".to_owned(),
            _ => format!("<!doctype html><html><body>{path}</body></html>"),
        };
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
    });

    let mut p = Page::open(&format!("{outer_base}/outer"));
    for _ in 0..12 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let click_at = |p: &mut Page, cx: f32, cy: f32| {
        let vp = p.app.chrome_layout.webpage_viewport;
        let (x, y) = (vp.x + cx, vp.y + cy);
        for ev in [
            WindowEvent::MouseDown {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            WindowEvent::MouseUp {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
        ] {
            p.app.handle_event(ev, &mut p.window);
        }
        for _ in 0..12 {
            p.frame();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };

    // 1. Click button inside cross-origin host-managed iframe: opens `/popup` AND
    // navigates the iframe from `/frame1` to `/frame2` while outer tab stays on `/outer`.
    click_at(&mut p, 50.0, 20.0);
    assert_eq!(p.app.tabs.len(), 2);
    assert_eq!(p.app.tabs[1].url.path, "/popup");

    // Popup sends a message to `window.opener`; `/frame2` must receive it and reply!
    p.app.active_tab = 1;
    p.eval("window.opener.postMessage('after-iframe-nav', '*');");
    for _ in 0..12 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    p.app.active_tab = 1;
    assert_eq!(
        p.eval("window.__fromV2.join(',')"),
        "v2-ack:after-iframe-nav",
        "reloaded host-managed opening iframe must receive opener postMessage and reply via rebound event.source"
    );

    // 2. Filling `pending_popup_ops` with 64 `postMessage` calls before `w.close()`
    // must still enqueue `Close` and close the real browser tab.
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 80.0);
    assert_eq!(p.app.tabs.len(), 3);
    assert_eq!(p.app.tabs[2].url.path, "/flood-pop");

    p.app.active_tab = 0;
    p.eval(
        "for (let i = 0; i < 64; i++) { window.__w.postMessage('m' + i, '*'); } \
         window.__w.close();",
    );
    assert_eq!(p.eval("String(window.__w.closed)"), "true");
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        p.app.tabs.len(),
        2,
        "w.close() after 64 queued postMessages must still close the popup tab"
    );

    drop(outer_task);
    drop(iframe_task);
}

#[test]
fn self_blank_nav_group_survival_after_intermediate_close_and_timer_close_before_nav() {
    use ferrum_platform::{Modifiers, MouseButton, WindowEvent};

    let (base, task) = common::server(40, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        let body = match path {
            "/root" => concat!(
                "<!doctype html><html><head><base href='/assets/'></head><body style='margin:0'>",
                "<button id='open-a' style='display:block;width:120px;height:25px' ",
                "onclick=\"window.__a = window.open('/tab-a', 'winA');\">a</button>",
                "<button id='open-c' style='display:block;width:120px;height:25px' ",
                "onclick=\"window.__c = window.open('/tab-c', 'winC');\">c</button>",
                "<button id='open-tmp' style='display:block;width:120px;height:25px' ",
                "onclick=\"window.__tmp = window.open('/tmp', 'tmpPop');\">tmp</button>",
                "<iframe id='sub' src='/sub'></iframe>",
                "</body></html>",
            )
            .to_owned(),
            "/sub" => "<!doctype html><html><body>sub</body></html>".to_owned(),
            "/tab-a" => concat!(
                "<!doctype html><html><body style='margin:0'>",
                "<button id='open-b' style='display:block;width:120px;height:25px' ",
                "onclick=\"window.__b = window.open('/tab-b', 'winB');\">b</button>",
                "</body></html>",
            )
            .to_owned(),
            "/tab-b" => concat!(
                "<!doctype html><html><body>",
                "<script>",
                "window.__fromC = [];",
                "window.addEventListener('message', (e) => { window.__fromC.push(e.data); });",
                "</script>tab-b</body></html>",
            )
            .to_owned(),
            "/tab-c" => concat!(
                "<!doctype html><html><body>",
                "<script>",
                "window.addEventListener('message', (e) => {",
                "  if (e.source) e.source.postMessage('c-ack:' + e.data, '*');",
                "});",
                "</script>tab-c</body></html>",
            )
            .to_owned(),
            "/tmp" => "<!doctype html><html><body>tmp</body></html>".to_owned(),
            "/next" => "<!doctype html><html><body>next</body></html>".to_owned(),
            "/assets/after-blank" => "<!doctype html><html><body>after-blank</body></html>".to_owned(),
            _ => format!("<!doctype html><html><body>{path}</body></html>"),
        };
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
    });

    let mut p = Page::open(&format!("{base}/root"));
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let click_at = |p: &mut Page, cx: f32, cy: f32| {
        let vp = p.app.chrome_layout.webpage_viewport;
        let (x, y) = (vp.x + cx, vp.y + cy);
        for ev in [
            WindowEvent::MouseDown {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            WindowEvent::MouseUp {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
        ] {
            p.app.handle_event(ev, &mut p.window);
        }
        for _ in 0..8 {
            p.frame();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };

    // 1. Root opens A (`winA`) and C (`winC`), A opens B (`winB`), then A closes.
    // B must remain in the same browsing-context group as C so non-activated
    // `window.open('', 'winC')` resolves C instead of returning null.
    click_at(&mut p, 50.0, 12.0); // winA -> tabs[1]
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 37.0); // winC -> tabs[2]
    p.app.active_tab = 1;
    click_at(&mut p, 50.0, 12.0); // winB -> tabs[3]
    assert_eq!(p.app.tabs.len(), 4);

    // Close intermediate opener A (index 1); surviving tabs: [root, winC, winB].
    p.app.close_tab(1);
    for _ in 0..6 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs.len(), 3);
    p.app.active_tab = 2; // winB
    p.eval("window.__cRef = window.open('', 'winC'); if (window.__cRef) window.__cRef.postMessage('hi-c', '*');");
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs.len(), 3, "reusing winC from B must not open a duplicate tab");
    p.app.active_tab = 2;
    assert_eq!(
        p.eval("window.__fromC.join(',')"),
        "c-ack:hi-c",
        "closing intermediate opener A must preserve group connectivity between B and C"
    );

    // 2. `window.open('about:blank', '_self')` from HTTP page with `<base href='/assets/'>`
    // must navigate to `about:blank`, preserve origin & base fallback, and resolve relative URLs.
    p.app.active_tab = 0;
    p.eval("window.open('about:blank', '_self');");
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs[0].url.to_string(), "about:blank");
    assert_eq!(p.eval("window.origin"), base);
    p.eval("location.href = 'after-blank';");
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs[0].url.path, "/assets/after-blank");

    // 3. Timer callback running `w.close(); location.href = '/next';` in the same tick
    // must retain the outgoing document's generation on the queued Close so the popup closes.
    p.app.tabs[0].navigate(
        ferrum_net::Url::parse(&format!("{base}/root")).unwrap(),
        false,
        &mut p.app.storage,
    );
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 62.0); // opens `/tmp` -> tabs[3]
    assert_eq!(p.app.tabs.len(), 4);
    assert_eq!(p.app.tabs[3].url.path, "/tmp");

    p.app.active_tab = 0;
    p.eval("setTimeout(() => { window.__tmp.close(); location.href = '/next'; }, 0);");
    for _ in 0..10 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs[0].url.path, "/next");
    assert_eq!(
        p.app.tabs.len(),
        3,
        "w.close() queued right before location.href navigation in a timer must close the popup tab"
    );

    drop(task);
}

#[test]
fn blank_popup_reload_preserves_creator_and_sandboxed_host_iframe_top_nav_by_activation() {
    use ferrum_platform::{Modifiers, MouseButton, WindowEvent};

    // Separate origin so the sandboxed iframe is guaranteed to be host-managed.
    let (frame_base, frame_task) = common::server(16, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        let body = match path {
            "/sb-frame" => concat!(
                "<!doctype html><html><body style='margin:0'>",
                "<script>",
                "// Non-activated top navigation must be blocked by allow-top-navigation-by-user-activation.",
                "window.open('/blocked-top', '_top');",
                "</script>",
                "<button id='go-top' style='display:block;width:180px;height:40px' ",
                "onclick=\"window.open('/allowed-top', '_top');\">go-top</button>",
                "</body></html>",
            )
            .to_owned(),
            _ => format!("<!doctype html><html><body>{path}</body></html>"),
        };
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
    });

    let sb_frame_url = format!("{frame_base}/sb-frame");
    let (base, task) = common::server(24, move |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        let body = match path {
            "/page" => format!(
                "<!doctype html><html><head><base href='/assets/'></head><body style='margin:0'>\
                 <button id='open-blank' style='display:block;width:160px;height:30px' \
                 onclick=\"window.__b = window.open('about:blank', 'blankReload');\">open</button>\
                 <iframe sandbox='allow-scripts allow-top-navigation-by-user-activation' \
                 src='{sb_frame_url}' style='display:block;width:220px;height:60px;border:0'></iframe>\
                 </body></html>"
            ),
            "/assets/after-reload" => {
                "<!doctype html><html><body>after-reload</body></html>".to_owned()
            }
            _ => format!("<!doctype html><html><body>{path}</body></html>"),
        };
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
    });

    let mut p = Page::open(&format!("{base}/page"));
    for _ in 0..12 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let click_at = |p: &mut Page, cx: f32, cy: f32| {
        let vp = p.app.chrome_layout.webpage_viewport;
        let (x, y) = (vp.x + cx, vp.y + cy);
        for ev in [
            WindowEvent::MouseDown {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            WindowEvent::MouseUp {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
        ] {
            p.app.handle_event(ev, &mut p.window);
        }
        for _ in 0..10 {
            p.frame();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };

    // 1. Non-activated top navigation from sandboxed iframe must NOT have navigated `/page`.
    assert_eq!(p.app.tabs[0].url.path, "/page");

    // 2. Open an unsandboxed `about:blank` popup, then reload it via `reload()`,
    // `reload_bypass_cache()`, and `location.reload()`: creator origin & base must persist!
    click_at(&mut p, 50.0, 15.0);
    assert_eq!(p.app.tabs.len(), 2);
    assert_eq!(p.app.tabs[1].url.to_string(), "about:blank");

    p.app.tabs[1].reload(&mut p.app.storage);
    for _ in 0..6 {
        p.frame();
    }
    p.app.active_tab = 1;
    assert_eq!(p.eval("window.origin"), base);

    p.app.tabs[1].reload_bypass_cache(&mut p.app.storage);
    for _ in 0..6 {
        p.frame();
    }
    assert_eq!(p.eval("window.origin"), base);

    p.eval("location.reload();");
    for _ in 0..6 {
        p.frame();
    }
    assert_eq!(p.eval("window.origin"), base);
    p.eval("window.__msg = ''; window.addEventListener('message', (e) => { window.__msg = e.data; });");
    p.app.active_tab = 0;
    p.eval(&format!("window.__b.postMessage('still-same-origin', '{base}');"));
    for _ in 0..6 {
        p.frame();
    }
    p.app.active_tab = 1;
    assert_eq!(p.eval("window.__msg"), "still-same-origin");
    p.eval("location.href = 'after-reload';");
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs[1].url.path, "/assets/after-reload");

    // 3. Trusted click inside sandboxed host-managed iframe (`allow-top-navigation-by-user-activation`)
    // calling `window.open('/allowed-top', '_top')` must navigate the top-level tab!
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 50.0);
    assert_eq!(
        p.app.tabs[0].url.path, "/allowed-top",
        "trusted click in sandboxed host iframe with allow-top-navigation-by-user-activation must navigate _top"
    );

    drop(task);
    drop(frame_task);
}

#[test]
fn chained_blank_origin_remote_frame_blank_top_origin_and_alias_peer_close_notification() {
    use ferrum_platform::{Modifiers, MouseButton, WindowEvent};

    // Separate origin for cross-origin host-managed iframe navigating `_top` to `about:blank`.
    let (frame_base, frame_task) = common::server(16, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        let body = match path {
            "/xo-frame" => concat!(
                "<!doctype html><html><head><base href='/xo-dir/'></head><body style='margin:0'>",
                "<button id='blank-top' style='display:block;width:180px;height:40px' ",
                "onclick=\"window.open('about:blank', '_top');\">blank-top</button>",
                "</body></html>",
            )
            .to_owned(),
            "/xo-dir/rel" => "<!doctype html><html><body>xo-rel</body></html>".to_owned(),
            _ => format!("<!doctype html><html><body>{path}</body></html>"),
        };
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
    });

    let xo_url = format!("{frame_base}/xo-frame");
    let (base, task) = common::server(32, move |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        let body = match path {
            "/page" => format!(
                "<!doctype html><html><head><base href='/assets/'></head><body style='margin:0'>\
                 <button id='open-b1' style='display:block;width:140px;height:25px' \
                 onclick=\"window.__b1 = window.open('about:blank', 'b1');\">b1</button>\
                 <button id='open-a' style='display:block;width:140px;height:25px' \
                 onclick=\"window.__a = window.open('/sib-a', 'sibA');\">a</button>\
                 <button id='open-b' style='display:block;width:140px;height:25px' \
                 onclick=\"window.__b = window.open('/sib-b', 'sibB');\">b</button>\
                 <iframe src='{xo_url}' style='display:block;width:220px;height:50px;border:0'></iframe>\
                 </body></html>"
            ),
            "/assets/nested-next" => {
                "<!doctype html><html><body>nested-next</body></html>".to_owned()
            }
            "/sib-a" => "<!doctype html><html><body>sib-a</body></html>".to_owned(),
            "/sib-b" => concat!(
                "<!doctype html><html><body><script>",
                "window.__peer = null;",
                "window.addEventListener('message', (e) => { window.__peer = e.source; });",
                "</script>sib-b</body></html>",
            )
            .to_owned(),
            _ => format!("<!doctype html><html><body>{path}</body></html>"),
        };
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
    });

    let mut p = Page::open(&format!("{base}/page"));
    for _ in 0..12 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let click_at = |p: &mut Page, cx: f32, cy: f32| {
        let vp = p.app.chrome_layout.webpage_viewport;
        let (x, y) = (vp.x + cx, vp.y + cy);
        for ev in [
            WindowEvent::MouseDown {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            WindowEvent::MouseUp {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
        ] {
            p.app.handle_event(ev, &mut p.window);
        }
        for _ in 0..10 {
            p.frame();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };

    // 1. Blank popup #1 opened from HTTP `/page` opens blank popup #2 via user click:
    // blank popup #2 must preserve creator origin `base` and fallback base `/assets/`.
    click_at(&mut p, 50.0, 12.0); // b1 -> tabs[1]
    assert_eq!(p.app.tabs.len(), 2);
    assert_eq!(p.app.tabs[1].url.to_string(), "about:blank");
    p.app.active_tab = 1;
    assert_eq!(p.eval("window.origin"), base);
    p.eval(
        "document.body.style.margin = '0'; \
         const btn = document.createElement('button'); \
         btn.style.cssText = 'display:block;width:160px;height:40px'; \
         btn.onclick = () => { window.__b2 = window.open('about:blank', 'b2'); }; \
         document.body.appendChild(btn);",
    );
    p.frame();
    click_at(&mut p, 50.0, 20.0); // b2 -> tabs[2]
    assert_eq!(p.app.tabs.len(), 3);
    assert_eq!(p.app.tabs[2].url.to_string(), "about:blank");
    p.app.active_tab = 2;
    assert_eq!(
        p.eval("window.origin"),
        base,
        "second blank popup opened from an inherited-origin blank popup must preserve creator origin"
    );
    p.eval("window.__b2msg = ''; window.addEventListener('message', (e) => { window.__b2msg = e.data; });");
    p.app.active_tab = 1;
    p.eval(&format!("window.__b2.postMessage('chained-ok', '{base}');"));
    for _ in 0..8 {
        p.frame();
    }
    p.app.active_tab = 2;
    assert_eq!(p.eval("window.__b2msg"), "chained-ok");
    p.eval("location.href = 'nested-next';");
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs[2].url.path, "/assets/nested-next");

    // 2. Sibling A obtains alias handle to B, sends message so B retains `event.source` reply proxy;
    // closing A must notify B so `window.__peer.closed` becomes `true`.
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 37.0); // sibA -> tabs[3]
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 62.0); // sibB -> tabs[4]
    assert_eq!(p.app.tabs.len(), 5);

    p.app.active_tab = 3; // sibA
    p.eval("const b = window.open('', 'sibB'); b.postMessage('from-a', '*');");
    for _ in 0..8 {
        p.frame();
    }
    p.app.active_tab = 4; // sibB
    assert_eq!(p.eval("String(Boolean(window.__peer))"), "true");
    assert_eq!(p.eval("String(window.__peer.closed)"), "false");

    p.app.close_tab(3); // close sibA; sibB moves to index 3
    for _ in 0..6 {
        p.frame();
    }
    p.app.active_tab = 3; // sibB
    assert_eq!(
        p.eval("String(window.__peer.closed)"),
        "true",
        "closing alias sender A must mark B's retained event.source reply proxy as closed"
    );
    assert_eq!(
        p.eval("String(Boolean(window.opener) && !window.opener.closed)"),
        "true",
        "closing alias sender A must leave B's primary opener alive"
    );

    // 3. Cross-origin host-managed iframe (`frame_base`) navigating `_top` to `about:blank`
    // must give the top tab `frame_base` as its origin and `/xo-dir/` as its base, NOT `base`.
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 95.0);
    assert_eq!(p.app.tabs[0].url.to_string(), "about:blank");
    assert_eq!(
        p.eval("window.origin"),
        frame_base,
        "remote cross-origin iframe navigating _top to about:blank must inherit iframe's origin, not old top origin"
    );
    p.eval("location.href = 'rel';");
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs[0].url.to_string(), format!("{frame_base}/xo-dir/rel"));

    drop(task);
    drop(frame_task);
}

#[test]
fn popup_batch_order_blank_history_back_session_storage_clone_and_live_location_sync() {
    use ferrum_platform::{Modifiers, MouseButton, WindowEvent};

    // Cross-origin server to verify SOP blocks reading cross-origin popup `location.href`.
    let (xo_base, xo_task) = common::server(8, |_req| {
        let body = "<!doctype html><html><body>xo-secret</body></html>";
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
    });

    let xo_secret_url = format!("{xo_base}/secret");
    let (base, task) = common::server(48, move |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        if path == "/start" {
            return String::from(
                "HTTP/1.1 302 Found\r\nLocation: /callback?code=42#ok\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
        let body = match path {
            "/opener" => format!(
                "<!doctype html><html><head><base href='/assets/'></head><body style='margin:0'>\
                 <script>sessionStorage.setItem('state', 'from-opener');</script>\
                 <button id='open-child' style='display:block;width:140px;height:25px' \
                 onclick=\"window.__c = window.open('/start', 'livePop');\">child</button>\
                 <button id='open-noop' style='display:block;width:140px;height:25px' \
                 onclick=\"window.open('/noop-child', '_blank', 'noopener');\">noop</button>\
                 <button id='open-a' style='display:block;width:140px;height:25px' \
                 onclick=\"window.open('/sib-a', 'sibA');\">a</button>\
                 <button id='open-b' style='display:block;width:140px;height:25px' \
                 onclick=\"window.open('/sib-b', 'sibB');\">b</button>\
                 <button id='open-hist' style='display:block;width:140px;height:25px' \
                 onclick=\"window.__h = window.open('/hist1', 'histPop');\">hist</button>\
                 <button id='go-blank' style='display:block;width:140px;height:25px' \
                 onclick=\"window.open('about:blank', 'histPop');\">go-blank</button>\
                 </body></html>"
            ),
            "/callback?code=42" => concat!(
                "<!doctype html><html><body><script>",
                "window.__initState = sessionStorage.getItem('state');",
                "sessionStorage.setItem('state', 'from-popup');",
                "</script>callback</body></html>",
            )
            .to_owned(),
            "/noop-child" => concat!(
                "<!doctype html><html><body><script>",
                "window.__noopState = String(sessionStorage.getItem('state'));",
                "</script>noop</body></html>",
            )
            .to_owned(),
            "/sib-a" => concat!(
                "<!doctype html><html><body style='margin:0'>",
                "<button id='replace-b' style='display:block;width:180px;height:40px' ",
                "onclick=\"const w = window.open('', 'sibB'); w.close(); window.__repl = window.open('/replacement', 'sibB');\">repl</button>",
                "</body></html>",
            )
            .to_owned(),
            "/sib-b" => "<!doctype html><html><body>old-b</body></html>".to_owned(),
            "/replacement" => "<!doctype html><html><body>new-b</body></html>".to_owned(),
            "/hist1" => "<!doctype html><html><body>hist1</body></html>".to_owned(),
            "/step2" => "<!doctype html><html><body>step2</body></html>".to_owned(),
            "/assets/back-next" => "<!doctype html><html><body>back-next</body></html>".to_owned(),
            _ => format!("<!doctype html><html><body>{path}</body></html>"),
        };
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
    });

    let mut p = Page::open(&format!("{base}/opener"));
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let click_at = |p: &mut Page, cx: f32, cy: f32| {
        let vp = p.app.chrome_layout.webpage_viewport;
        let (x, y) = (vp.x + cx, vp.y + cy);
        for ev in [
            WindowEvent::MouseDown {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            WindowEvent::MouseUp {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
        ] {
            p.app.handle_event(ev, &mut p.window);
        }
        for _ in 0..10 {
            p.frame();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };

    // 1. SessionStorage snapshot + live popup location sync across 302 redirect, pushState, and cross-origin SOP.
    click_at(&mut p, 50.0, 12.0); // open `/start` -> 302 `/callback?code=42#ok` -> tabs[1]
    assert_eq!(p.app.tabs.len(), 2);
    assert_eq!(p.app.tabs[1].url.path, "/callback");

    p.app.active_tab = 1;
    assert_eq!(
        p.eval("window.__initState"),
        "from-opener",
        "same-origin popup without noopener must inherit an independent copy of opener sessionStorage"
    );
    p.app.active_tab = 0;
    assert_eq!(
        p.eval("sessionStorage.getItem('state')"),
        "from-opener",
        "popup mutations to sessionStorage must not mutate opener's sessionStorage"
    );
    p.eval("sessionStorage.setItem('state', 'opener-mutated');");
    p.app.active_tab = 1;
    assert_eq!(
        p.eval("sessionStorage.getItem('state')"),
        "from-popup",
        "opener mutations after window.open must not leak into popup's sessionStorage"
    );

    // Opener sees redirected URL via `w.location.href` / `pathname` / `search` / `hash`!
    p.app.active_tab = 0;
    assert_eq!(p.eval("window.__c.location.href"), format!("{base}/callback?code=42#ok"));
    assert_eq!(p.eval("window.__c.location.pathname"), "/callback");
    assert_eq!(p.eval("window.__c.location.search"), "?code=42");
    assert_eq!(p.eval("window.__c.location.hash"), "#ok");

    // Popup changes URL via `history.pushState`: opener's `w.location.href` updates live!
    p.app.active_tab = 1;
    p.eval("history.pushState({}, '', '/spa-done?step=2');");
    for _ in 0..6 {
        p.frame();
    }
    p.app.active_tab = 0;
    assert_eq!(p.eval("window.__c.location.href"), format!("{base}/spa-done?step=2"));

    // Popup navigates cross-origin: opener reading `w.location.href` must throw SecurityError!
    p.app.active_tab = 1;
    p.eval(&format!("location.href = '{xo_secret_url}';"));
    for _ in 0..10 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    p.app.active_tab = 0;
    assert_eq!(
        p.eval("(() => { try { return window.__c.location.href; } catch (e) { return e.name; } })()"),
        "SecurityError",
        "reading cross-origin popup location.href must throw SecurityError"
    );

    // `noopener` popup must NOT copy opener's sessionStorage!
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 37.0); // tabs[2]
    assert_eq!(p.app.tabs.len(), 3);
    p.app.active_tab = 2;
    assert_eq!(p.eval("window.__noopState"), "null");

    // 2. `const w = window.open('', 'sibB'); w.close(); window.__repl = window.open('/replacement', 'sibB');`
    // must close old sibB FIRST and keep the new `/replacement` tab alive!
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 62.0); // sibA -> tabs[3]
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 87.0); // sibB -> tabs[4]
    assert_eq!(p.app.tabs.len(), 5);
    assert_eq!(p.app.tabs[4].url.path, "/sib-b");

    p.app.active_tab = 3; // sibA
    click_at(&mut p, 50.0, 20.0);
    assert_eq!(p.app.tabs.len(), 5, "old sibB closed and replacement sibB created");
    assert_eq!(
        p.app.tabs[4].url.path, "/replacement",
        "replacement tab opened after close() of newly obtained named handle must survive"
    );
    p.app.active_tab = 3;
    assert_eq!(p.eval("String(window.__repl.closed)"), "false");

    // 3. Blank-document creator metadata saved in session history & restored on Back traversal.
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 112.0); // hist1 -> tabs[5]
    p.app.active_tab = 0;
    click_at(&mut p, 50.0, 137.0); // navigate histPop to about:blank (inherits origin & /assets/)
    assert_eq!(p.app.tabs.len(), 6);
    assert_eq!(p.app.tabs[5].url.to_string(), "about:blank");

    p.app.active_tab = 5;
    p.eval(&format!("location.href = '{base}/step2';"));
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs[5].url.path, "/step2");

    // Traverse Back to `about:blank`: creator origin & `<base href='/assets/'>` must be restored!
    p.app.tabs[5].go_back(&mut p.app.storage);
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs[5].url.to_string(), "about:blank");
    p.app.active_tab = 5;
    assert_eq!(
        p.eval("window.origin"),
        base,
        "Back traversal to about:blank must restore creator origin"
    );
    p.eval("window.__backMsg = ''; window.addEventListener('message', (e) => { window.__backMsg = e.data; });");
    p.app.active_tab = 0;
    p.eval(&format!("window.__h.postMessage('back-ok', '{base}');"));
    for _ in 0..8 {
        p.frame();
    }
    p.app.active_tab = 5;
    assert_eq!(p.eval("window.__backMsg"), "back-ok");
    p.eval("location.href = 'back-next';");
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        p.app.tabs[5].url.path, "/assets/back-next",
        "Back traversal to about:blank must restore fallback base URL"
    );

    drop(task);
    drop(xo_task);
}

#[test]
fn popup_iframe_alias_origin_creation_session_snapshot_and_script_closable() {
    use ferrum_platform::{Modifiers, MouseButton, WindowEvent};
    let (base_b, task_b) = common::server(32, |req| {
        let path = req
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .unwrap_or("/");
        let body = match path {
            "/frame1" => concat!(
                "<!doctype html><html><body style='margin:0'>",
                "<button id='open' style='display:block;width:200px;height:40px' ",
                "onclick=\"window.__p = window.open('/popup1', 'preview');\">open</button>",
                "</body></html>",
            )
            .to_owned(),
            "/frame2" => concat!(
                "<!doctype html><html><body style='margin:0'>",
                "<script>",
                "window.__r = window.open('', 'preview');",
                "window.addEventListener('message', (e) => {",
                "  if (e.data === 'read-href') {",
                "    let out;",
                "    try { out = window.__r.location.href; } catch (err) { out = err.name; }",
                "    window.parent.postMessage('href:' + out, '*');",
                "  }",
                "});",
                "</script>frame2</body></html>",
            )
            .to_owned(),
            "/popup1" => "<!doctype html><html><body>popup1</body></html>".to_owned(),
            "/popup2" => "<!doctype html><html><body>popup2</body></html>".to_owned(),
            _ => format!("<!doctype html><html><body>b:{path}</body></html>"),
        };
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
    });
    let base_b_clone = base_b.clone();
    let (base_a, task_a) = common::server(32, move |req| {
        let path = req
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .unwrap_or("/");
        let body = match path {
            "/r1" => format!(
                concat!(
                    "<!doctype html><html><body style='margin:0'>",
                    "<script>window.__lastHref = ''; window.addEventListener('message', (e) => {{ if (String(e.data).startsWith('href:')) window.__lastHref = String(e.data).slice(5); }});</script>",
                    "<iframe id='f' src='{}/frame1' style='display:block;width:240px;height:60px;border:0'></iframe>",
                    "<button id='snap' style='display:block;width:200px;height:30px' ",
                    "onclick=\"sessionStorage.setItem('k','at-open');window.__c1=window.open('/child1');sessionStorage.setItem('k','mutated');sessionStorage.removeItem('k');\">snap</button>",
                    "<button id='empty-snap' style='display:block;width:200px;height:30px' ",
                    "onclick=\"sessionStorage.clear();window.__c2=window.open('/child2');sessionStorage.setItem('k','after-open');\">empty</button>",
                    "<button id='pop' style='display:block;width:200px;height:30px' ",
                    "onclick=\"window.__pop=window.open('/pop1','scriptPop');\">pop</button>",
                    "</body></html>",
                ),
                base_b_clone,
            ),
            "/r2" => concat!(
                "<!doctype html><html><body style='margin:0'>",
                "<script>window.name = 'rootWin';</script>",
                "<button id='pop' style='display:block;width:200px;height:30px' ",
                "onclick=\"window.__pop=window.open('/pop1','scriptPop');\">pop</button>",
                "</body></html>",
            )
            .to_owned(),
            "/child1" => concat!(
                "<!doctype html><html><body><script>",
                "window.__seen = String(sessionStorage.getItem('k'));",
                "</script>child1</body></html>",
            )
            .to_owned(),
            "/child2" => concat!(
                "<!doctype html><html><body><script>",
                "window.__seen = String(sessionStorage.getItem('k'));",
                "</script>child2</body></html>",
            )
            .to_owned(),
            "/pop1" => "<!doctype html><html><body>pop1</body></html>".to_owned(),
            "/pop2" => "<!doctype html><html><body>pop2</body></html>".to_owned(),
            "/secret" => "<!doctype html><html><body>secret-a</body></html>".to_owned(),
            _ => format!("<!doctype html><html><body>a:{path}</body></html>"),
        };
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
    });

    let mut p = Page::open(&format!("{base_a}/r1"));
    for _ in 0..10 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let click_at = |p: &mut Page, cx: f32, cy: f32| {
        let vp = p.app.chrome_layout.webpage_viewport;
        let (x, y) = (vp.x + cx, vp.y + cy);
        for ev in [
            WindowEvent::MouseDown {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            WindowEvent::MouseUp {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
        ] {
            p.app.handle_event(ev, &mut p.window);
        }
        for _ in 0..12 {
            p.frame();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };
    let read_iframe_href = |p: &mut Page| -> String {
        p.app.active_tab = 0;
        p.eval("window.__lastHref = ''; document.getElementById('f').contentWindow.postMessage('read-href', '*');");
        for _ in 0..10 {
            p.frame();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        p.eval("window.__lastHref")
    };

    // 1. Cross-origin host-managed iframe (origin B inside top-level origin A) opens
    //    B-origin popup `'preview'`, reloads to `/frame2`, recovers `'preview'` via
    //    `window.open('', 'preview')`, and checks SOP against origin B (not outer A).
    click_at(&mut p, 40.0, 20.0); // click button inside iframe B -> tabs[1] (`preview`)
    assert_eq!(p.app.tabs.len(), 2);
    assert_eq!(p.app.tabs[1].url.to_string(), format!("{base_b}/popup1"));

    p.app.active_tab = 0;
    p.eval(&format!("document.getElementById('f').src = '{base_b}/frame2';"));
    for _ in 0..14 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        read_iframe_href(&mut p),
        format!("{base_b}/popup1"),
        "reloaded origin-B iframe alias must be allowed to read same-origin B popup location"
    );

    // Navigate `'preview'` to another origin-B URL -> iframe B alias sees live update.
    p.app.active_tab = 1;
    p.eval(&format!("location.href = '{base_b}/popup2';"));
    for _ in 0..10 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        read_iframe_href(&mut p),
        format!("{base_b}/popup2"),
        "subsequent same-origin B navigation must keep updating origin-B iframe alias location"
    );

    // Navigate `'preview'` to outer tab's origin A -> iframe B alias MUST throw SecurityError!
    p.app.active_tab = 1;
    p.eval(&format!("location.href = '{base_a}/secret';"));
    for _ in 0..10 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        read_iframe_href(&mut p),
        "SecurityError",
        "origin-B iframe alias must NOT read outer tab origin-A URL after cross-origin navigation"
    );
    p.app.close_tab(1);
    assert_eq!(p.app.tabs.len(), 1);

    // 2. `sessionStorage` is snapshotted at `window.open()` request time before later mutations
    //    in the same JS task take effect.
    p.app.active_tab = 0;
    click_at(&mut p, 40.0, 75.0); // snap -> tabs[1] (`/child1`)
    assert_eq!(p.app.tabs.len(), 2);
    p.app.active_tab = 1;
    assert_eq!(
        p.eval("window.__seen"),
        "at-open",
        "popup must receive sessionStorage snapshot from window.open() call time, not post-call removal"
    );
    p.app.active_tab = 0;
    assert_eq!(p.eval("String(sessionStorage.getItem('k'))"), "null");

    click_at(&mut p, 40.0, 105.0); // empty-snap -> tabs[2] (`/child2`)
    assert_eq!(p.app.tabs.len(), 3);
    p.app.active_tab = 2;
    assert_eq!(
        p.eval("window.__seen"),
        "null",
        "writes after window.open() in the same JS task must not leak into an empty creation-time snapshot"
    );
    p.app.close_tab(2);
    p.app.close_tab(1);
    assert_eq!(p.app.tabs.len(), 1);

    // 3. Browser-created root tab with >1 history entries is NOT script-closable via named reuse,
    //    and a rejected `close()` must leave the tab open AND the handle `closed === false`.
    p.app.active_tab = 0;
    p.eval(&format!("location.href = '{base_a}/r2';"));
    for _ in 0..10 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs[0].url.path, "/r2");
    click_at(&mut p, 40.0, 15.0); // open scriptPop -> tabs[1] (`/pop1`)
    assert_eq!(p.app.tabs.len(), 2);

    p.app.active_tab = 1;
    p.eval("window.__root = window.open('', 'rootWin'); window.__root.close();");
    for _ in 0..10 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        p.app.tabs.len(),
        2,
        "non-script-closable browser-created tab with >1 history entries must NOT be closed by named alias"
    );
    assert_eq!(p.app.tabs[0].url.path, "/r2");
    p.app.active_tab = 1;
    assert_eq!(
        p.eval("String(window.__root.closed)"),
        "false",
        "rejected close() on non-script-closable tab must keep handle.closed === false"
    );

    // Script-opened popup WITH >1 history entries MUST still remain script-closable!
    p.app.active_tab = 1;
    p.eval(&format!("location.href = '{base_a}/pop2';"));
    for _ in 0..10 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(p.app.tabs[1].url.path, "/pop2");
    p.app.active_tab = 0;
    p.eval("window.__pop.close();");
    for _ in 0..10 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        p.app.tabs.len(),
        1,
        "script-opened popup with multiple history entries must remain script-closable"
    );

    drop(task_a);
    drop(task_b);
}

#[test]
fn lazy_anchor_popup_event_source_location_and_srcdoc_top_named_target() {
    use ferrum_platform::{Modifiers, MouseButton, WindowEvent};
    let (xo_base, xo_task) = common::server(16, |req| {
        let path = req
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .unwrap_or("/");
        let body = match path {
            "/xo-pop" => concat!(
                "<!doctype html><html><body><script>",
                "if (window.opener) window.opener.postMessage('from-xo-anchor', '*');",
                "</script>xo-pop</body></html>",
            )
            .to_owned(),
            _ => format!("<!doctype html><html><body>xo:{path}</body></html>"),
        };
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
    });
    let xo_pop_url = format!("{xo_base}/xo-pop");
    let (base, task) = common::server(24, move |req| {
        let path = req
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .unwrap_or("/");
        let body = match path {
            "/start" => format!(
                concat!(
                    "<!doctype html><html><body style='margin:0'>",
                    "<script>",
                    "window.name = 'main';",
                    "window.__anchorResults = [];",
                    "window.addEventListener('message', (e) => {{",
                    "  let href;",
                    "  try {{ href = e.source.location.href; }} catch (err) {{ href = err.name; }}",
                    "  window.__anchorResults.push(e.data + '|' + href);",
                    "}});",
                    "</script>",
                    "<a id='same' href='/anchor-pop' target='preview' style='display:block;width:200px;height:30px'>same</a>",
                    "<a id='xo' href='{}' target='xoPreview' style='display:block;width:200px;height:30px'>xo</a>",
                    "<iframe id='sb' sandbox='allow-scripts allow-popups allow-same-origin' style='display:block;width:200px;height:30px;border:0' ",
                    "srcdoc=\"<body style='margin:0'><a href='/blocked-top' target='main' style='display:block;width:200px;height:30px'>sb</a></body>\"></iframe>",
                    "<iframe id='ok' style='display:block;width:200px;height:30px;border:0' ",
                    "srcdoc=\"<body style='margin:0'><a href='/top-dest' target='main' style='display:block;width:200px;height:30px'>ok</a></body>\"></iframe>",
                    "<script>",
                    "const dyn = document.createElement('iframe');",
                    "dyn.id = 'inheap';",
                    "dyn.style.cssText = 'display:block;width:200px;height:30px;border:0';",
                    "dyn.srcdoc = \"<body style='margin:0'><a href='/top-dest-inheap' target='main' style='display:block;width:200px;height:30px'>inheap</a></body>\";",
                    "document.body.appendChild(dyn);",
                    "void dyn.contentWindow;",
                    "</script>",
                    "</body></html>",
                ),
                xo_pop_url,
            ),
            "/anchor-pop" => concat!(
                "<!doctype html><html><body><script>",
                "if (window.opener) window.opener.postMessage('from-anchor', '*');",
                "</script>anchor-pop</body></html>",
            )
            .to_owned(),
            "/top-dest" => "<!doctype html><html><body>top-dest</body></html>".to_owned(),
            "/top-dest-inheap" => concat!(
                "<!doctype html><html><body style='margin:0'>",
                "<script>window.name = 'main';</script>",
                "<iframe id='ok2' style='display:block;width:200px;height:30px;border:0' ",
                "srcdoc=\"<body style='margin:0'><a href='/top-dest' target='main' style='display:block;width:200px;height:30px'>ok2</a></body>\"></iframe>",
                "</body></html>",
            )
            .to_owned(),
            _ => format!("<!doctype html><html><body>{path}</body></html>"),
        };
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
    });

    let mut p = Page::open(&format!("{base}/start"));
    for _ in 0..10 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let click_at = |p: &mut Page, cx: f32, cy: f32| {
        let vp = p.app.chrome_layout.webpage_viewport;
        let (x, y) = (vp.x + cx, vp.y + cy);
        for ev in [
            WindowEvent::MouseDown {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            WindowEvent::MouseUp {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
        ] {
            p.app.handle_event(ev, &mut p.window);
        }
        for _ in 0..12 {
            p.frame();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };

    // 1a. Same-origin `<a target="preview">` popup sends its first message immediately on load:
    //     lazily materialized `event.source.location.href` must report the committed URL, not `about:blank`.
    click_at(&mut p, 40.0, 15.0);
    assert_eq!(p.app.tabs.len(), 2);
    assert_eq!(p.app.tabs[1].url.path, "/anchor-pop");
    p.app.active_tab = 0;
    assert_eq!(
        p.eval("window.__anchorResults.join(',')"),
        format!("from-anchor|{base}/anchor-pop"),
        "lazily created event.source for same-origin anchor popup must expose committed URL"
    );
    p.app.close_tab(1);
    assert_eq!(p.app.tabs.len(), 1);

    // 1b. Cross-origin `<a target="xoPreview">` popup sends its first message:
    //     lazily materialized `event.source.location.href` must throw SecurityError, not return `about:blank`.
    p.app.active_tab = 0;
    click_at(&mut p, 40.0, 45.0);
    assert_eq!(p.app.tabs.len(), 2);
    p.app.active_tab = 0;
    assert_eq!(
        p.eval("window.__anchorResults[1] || ''"),
        "from-xo-anchor|SecurityError",
        "lazily created event.source for cross-origin anchor popup must throw SecurityError"
    );
    p.app.close_tab(1);
    assert_eq!(p.app.tabs.len(), 1);

    // 2a. Sandboxed `srcdoc` iframe (allow-scripts allow-popups, no top-nav) clicking `<a target='main'>`
    //     matches the top window's name `main` and is blocked by top-navigation sandbox rules instead
    //     of opening a duplicate tab.
    p.app.active_tab = 0;
    click_at(&mut p, 40.0, 75.0);
    assert_eq!(
        p.app.tabs.len(),
        1,
        "sandboxed srcdoc iframe clicking target matching top.name must not spawn a duplicate tab"
    );
    assert_eq!(
        p.app.tabs[0].url.path, "/start",
        "sandboxed srcdoc iframe without top-nav permission must not navigate top window"
    );

    // 2b. In-heap (`VisualMirror`) `srcdoc` iframe clicking `<a href='/top-dest-inheap' target='main'>`
    //     must navigate the existing top-level window in-place rather than opening a duplicate tab.
    click_at(&mut p, 40.0, 135.0);
    assert_eq!(
        p.app.tabs.len(),
        1,
        "in-heap srcdoc iframe clicking target matching top.name must reuse top window"
    );
    assert_eq!(
        p.app.tabs[0].url.path, "/top-dest-inheap",
        "in-heap srcdoc iframe clicking target matching top.name must navigate the top window"
    );

    // 2c. Host-managed parser `srcdoc` iframe clicking `<a href='/top-dest' target='main'>`
    //     must likewise navigate the existing top-level window in-place.
    click_at(&mut p, 40.0, 15.0);
    assert_eq!(
        p.app.tabs.len(),
        1,
        "host-managed srcdoc iframe clicking target matching top.name must reuse top window"
    );
    assert_eq!(
        p.app.tabs[0].url.path, "/top-dest",
        "host-managed srcdoc iframe clicking target matching top.name must navigate the top window"
    );

    drop(task);
    drop(xo_task);
}

#[test]
fn alias_redirect_back_blank_popup_storage_and_same_origin_iframe_top_name_open() {
    use ferrum_platform::{Modifiers, MouseButton, WindowEvent};
    let (base, task) = common::server(40, |req| {
        let path = req
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .unwrap_or("/");
        if path == "/redir-callback" {
            return concat!(
                "HTTP/1.1 302 Found\r\n",
                "Location: /callback\r\n",
                "Content-Length: 0\r\n",
                "Connection: close\r\n\r\n",
            )
            .to_owned();
        }
        let body = match path {
            "/main" => concat!(
                "<!doctype html><html><body style='margin:0'>",
                "<script>",
                "window.name = 'main';",
                "sessionStorage.setItem('s', 'from-opener');",
                "localStorage.setItem('l', 'persisted-val');",
                "window.__topMsgs = [];",
                "window.addEventListener('message', (e) => { window.__topMsgs.push(e.data); });",
                "</script>",
                "<iframe id='sf' src='/same-frame' style='display:block;width:220px;height:40px;border:0'></iframe>",
                "<button id='open-cb' style='display:block;width:200px;height:25px' ",
                "onclick=\"window.__p = window.open('/callback', 'preview');\">open-cb</button>",
                "<button id='open-sib' style='display:block;width:200px;height:25px' ",
                "onclick=\"window.__sib = window.open('/sib', 'sibWin');\">open-sib</button>",
                "<button id='open-blank' style='display:block;width:200px;height:25px' ",
                "onclick=\"window.__blank = window.open('about:blank', 'blankPop');\">open-blank</button>",
                "<button id='open-noop-blank' style='display:block;width:200px;height:25px' ",
                "onclick=\"window.open('about:blank', '_blank', 'noopener');\">open-noop-blank</button>",
                "</body></html>",
            )
            .to_owned(),
            "/same-frame" => concat!(
                "<!doctype html><html><body style='margin:0'>",
                "<button id='msg-main' style='display:block;width:200px;height:40px' ",
                "onclick=\"const w = window.open('', 'main'); window.__sameTop = (w === window.top); if (w) w.postMessage('ready-from-frame', '*');\">msg</button>",
                "</body></html>",
            )
            .to_owned(),
            "/callback" => "<!doctype html><html><body>callback</body></html>".to_owned(),
            "/sib" => concat!(
                "<!doctype html><html><body style='margin:0'>",
                "<button id='reuse-redir' style='display:block;width:200px;height:40px' ",
                "onclick=\"window.__alias = window.open('/redir-callback', 'preview');\">reuse</button>",
                "</body></html>",
            )
            .to_owned(),
            _ => format!("<!doctype html><html><body>{path}</body></html>"),
        };
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
    });

    let mut p = Page::open(&format!("{base}/main"));
    for _ in 0..12 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let click_at = |p: &mut Page, cx: f32, cy: f32| {
        let vp = p.app.chrome_layout.webpage_viewport;
        let (x, y) = (vp.x + cx, vp.y + cy);
        for ev in [
            WindowEvent::MouseDown {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            WindowEvent::MouseUp {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
        ] {
            p.app.handle_event(ev, &mut p.window);
        }
        for _ in 0..14 {
            p.frame();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };

    // 1. Same-origin host-managed HTTP(S) iframe clicking `window.open('', 'main')`
    //    must bind to the existing top window (not drop postMessage or spawn a duplicate tab).
    click_at(&mut p, 40.0, 20.0);
    assert_eq!(
        p.app.tabs.len(),
        1,
        "window.open('', 'main') from same-origin iframe must not open a second tab"
    );
    assert_eq!(
        p.eval("window.__topMsgs.join(',')"),
        "ready-from-frame",
        "postMessage on handle returned by window.open('', 'main') in same-origin iframe must reach top"
    );

    // 2. Sibling opens existing named popup `'preview'` (already committed at `/callback`)
    //    with `/redir-callback` which 302-redirects right back to `/callback`:
    //    sibling's alias handle must update from `/redir-callback` to `/callback`!
    click_at(&mut p, 40.0, 52.0); // tabs[1] = preview (`/callback`)
    p.app.active_tab = 0;
    click_at(&mut p, 40.0, 77.0); // tabs[2] = sibWin (`/sib`)
    assert_eq!(p.app.tabs.len(), 3);
    assert_eq!(p.app.tabs[1].url.path, "/callback");

    p.app.active_tab = 2;
    click_at(&mut p, 40.0, 20.0); // sib clicks `window.open('/redir-callback', 'preview')`
    assert_eq!(p.app.tabs.len(), 3);
    assert_eq!(p.app.tabs[1].url.path, "/callback");
    p.app.active_tab = 2;
    assert_eq!(
        p.eval("window.__alias.location.href"),
        format!("{base}/callback"),
        "alias opened with URL redirecting back to unchanged committed URL must still sync to /callback"
    );

    // 3a. Unsandboxed inherited-origin `about:blank` popup must access copied `sessionStorage` and `localStorage`.
    p.app.active_tab = 0;
    click_at(&mut p, 40.0, 102.0); // tabs[3] = about:blank (inherits origin)
    assert_eq!(p.app.tabs.len(), 4);
    assert_eq!(p.app.tabs[3].url.to_string(), "about:blank");
    p.app.active_tab = 3;
    assert_eq!(
        p.eval("sessionStorage.getItem('s') + '|' + localStorage.getItem('l')"),
        "from-opener|persisted-val",
        "inherited-origin about:blank popup must be connected to copied sessionStorage and origin localStorage"
    );
    p.eval("sessionStorage.setItem('s', 'blank-only');");
    p.app.active_tab = 0;
    assert_eq!(
        p.eval("sessionStorage.getItem('s')"),
        "from-opener",
        "sessionStorage edits in inherited-origin about:blank popup must not mutate opener"
    );

    // 3b. Opaque `noopener` `about:blank` popup must STILL throw SecurityError for storage.
    p.app.active_tab = 0;
    click_at(&mut p, 40.0, 127.0); // tabs[4] = opaque about:blank
    assert_eq!(p.app.tabs.len(), 5);
    p.app.active_tab = 4;
    assert_eq!(
        p.eval("(() => { try { return String(sessionStorage.length); } catch (e) { return e.name; } })()"),
        "SecurityError",
        "opaque about:blank popup must still reject sessionStorage with SecurityError"
    );
    assert_eq!(
        p.eval("(() => { try { return String(localStorage.length); } catch (e) { return e.name; } })()"),
        "SecurityError",
        "opaque about:blank popup must still reject localStorage with SecurityError"
    );

    drop(task);
}

#[test]
fn iframe_blank_reset_nested_parent_noreferrer_and_recycled_realm_reply_isolation() {
    use ferrum_platform::{Modifiers, MouseButton, WindowEvent};
    use std::sync::{Arc, Mutex};
    let dest_referers: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let dest_referers_srv = Arc::clone(&dest_referers);
    let (base, task) = common::server(40, move |req| {
        let path = req
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .unwrap_or("/");
        if path == "/dest-noref" {
            let referer = req
                .lines()
                .find(|l| l.to_ascii_lowercase().starts_with("referer:"))
                .map(|l| l.trim().to_owned());
            dest_referers_srv.lock().unwrap().push(referer);
        }
        let body = match path {
            "/host" => concat!(
                "<!doctype html><html><head><base href='/assets/'></head><body style='margin:0'>",
                "<iframe id='prev' name='preview' src='/old' style='display:block;width:160px;height:30px;border:0'></iframe>",
                "<button id='open-pop' style='display:block;width:160px;height:30px' ",
                "onclick=\"window.__pop = window.open('/pop', 'replyPop');\">pop</button>",
                "<script>",
                "const outer = document.createElement('iframe');",
                "outer.id = 'outer-sd';",
                "outer.style.cssText = 'display:block;width:200px;height:50px;border:0';",
                "outer.srcdoc = \"<body style='margin:0'><iframe src='/inner' style='display:block;width:200px;height:50px;border:0'></iframe></body>\";",
                "document.body.appendChild(outer);",
                "void outer.contentWindow;",
                "</script>",
                "</body></html>",
            )
            .to_owned(),
            "/old" => "<!doctype html><html><body>old-remote</body></html>".to_owned(),
            "/inner" => concat!(
                "<!doctype html><html><body style='margin:0'>",
                "<button id='go' style='display:block;width:200px;height:50px' ",
                "onclick=\"window.open('/dest-noref', '_parent', 'noreferrer');\">go</button>",
                "</body></html>",
            )
            .to_owned(),
            "/dest-noref" => "<!doctype html><html><body>dest-noref</body></html>".to_owned(),
            "/pop" => concat!(
                "<!doctype html><html><body><script>",
                "window.__savedSource = null;",
                "window.addEventListener('message', (e) => {",
                "  if (e.data === 'from-f1') window.__savedSource = e.source;",
                "});",
                "</script>pop</body></html>",
            )
            .to_owned(),
            _ => format!("<!doctype html><html><body>{path}</body></html>"),
        };
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
    });

    let mut p = Page::open(&format!("{base}/host"));
    for _ in 0..16 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let click_at = |p: &mut Page, cx: f32, cy: f32| {
        let vp = p.app.chrome_layout.webpage_viewport;
        let (x, y) = (vp.x + cx, vp.y + cy);
        for ev in [
            WindowEvent::MouseDown {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            WindowEvent::MouseUp {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
        ] {
            p.app.handle_event(ev, &mut p.window);
        }
        for _ in 0..16 {
            p.frame();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };

    // 1. `window.open('about:blank', 'preview')` on an already-loaded host-managed `<iframe src='/old'>`
    //    must reset it to a live same-origin `about:blank` document inheriting origin and `<base href>`.
    p.eval("window.__bwin = window.open('about:blank', 'preview');");
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        p.eval("window.__bwin.location.href"),
        "about:blank",
        "navigating loaded remote iframe to about:blank must initialize a blank document"
    );
    assert_eq!(
        p.eval("window.__bwin.origin"),
        base,
        "reset blank iframe must inherit creator origin"
    );
    assert_eq!(
        p.eval("window.__bwin.document.baseURI"),
        format!("{base}/assets/"),
        "reset blank iframe must inherit creator fallback base URL"
    );
    assert_eq!(
        p.eval("window.__bwin.name"),
        "preview",
        "reset blank iframe must preserve browsing context name"
    );

    // 2. Host-managed `/inner` nested inside in-heap `srcdoc` `#outer-sd` calling
    //    `window.open('/dest-noref', '_parent', 'noreferrer')` must omit `Referer`.
    click_at(&mut p, 40.0, 80.0);
    {
        let refs = dest_referers.lock().unwrap();
        assert_eq!(
            refs.len(),
            1,
            "nested host-managed iframe _parent navigation must reach /dest-noref"
        );
        assert_eq!(
            refs[0], None,
            "noreferrer must be forwarded through in-heap parent navigation fallback"
        );
    }

    // 3. Delayed popup reply to a removed in-heap child realm whose slot ID was recycled
    //    by a newly created iframe must NOT be delivered to the unrelated replacement iframe.
    click_at(&mut p, 40.0, 45.0); // open `/pop` -> tabs[1]
    assert_eq!(p.app.tabs.len(), 2);
    p.app.active_tab = 0;
    p.eval(concat!(
        "const f1 = document.createElement('iframe');",
        "f1.id = 'f1';",
        "document.body.appendChild(f1);",
        "f1.contentWindow.eval(\"window.parent.__pop.postMessage('from-f1', '*');\");",
    ));
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    // Remove f1, trigger GC to recycle its realm slot ID, then create unrelated f2.
    p.eval(concat!(
        "document.getElementById('f1').remove();",
        "for (let i = 0; i < 6000; i++) { ({ a: i }); }",
        "window.__f2Got = [];",
        "const f2 = document.createElement('iframe');",
        "f2.id = 'f2';",
        "document.body.appendChild(f2);",
        "f2.contentWindow.addEventListener('message', (e) => { window.__f2Got.push(e.data); });",
    ));
    for _ in 0..6 {
        p.frame();
    }
    // Now popup replies to the saved `event.source` from dead f1!
    p.app.active_tab = 1;
    assert_eq!(p.eval("String(!!window.__savedSource)"), "true");
    p.eval("window.__savedSource.postMessage('late-reply-for-f1', '*');");
    for _ in 0..8 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    p.app.active_tab = 0;
    assert_eq!(
        p.eval("window.__f2Got.join(',')"),
        "",
        "reply addressed to a destroyed child realm must never be delivered to a replacement iframe reusing its slot ID"
    );

    drop(task);
}

#[test]
fn iframe_self_about_blank_navigation_and_inherited_blank_same_origin_fetch() {
    use ferrum_platform::{Modifiers, MouseButton, WindowEvent};
    use std::sync::{Arc, Mutex};
    let api_origins: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let api_origins_srv = Arc::clone(&api_origins);
    let (base, task) = common::server(32, move |req| {
        let path = req
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .unwrap_or("/");
        if path == "/api" {
            let origin_hdr = req
                .lines()
                .find(|l| l.to_ascii_lowercase().starts_with("origin:"))
                .map(|l| l.trim().to_owned());
            api_origins_srv.lock().unwrap().push(origin_hdr);
            let body = "api-ok";
            return format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
        }
        let body = match path {
            "/top" => concat!(
                "<!doctype html><html><body style='margin:0'>",
                "<iframe id='sub' src='/sub' style='display:block;width:200px;height:40px;border:0'></iframe>",
                "<button id='open-blank' style='display:block;width:200px;height:30px' ",
                "onclick=\"window.__b = window.open('about:blank', 'bFetch');\">open-blank</button>",
                "<button id='open-noop' style='display:block;width:200px;height:30px' ",
                "onclick=\"window.open('about:blank', '_blank', 'noopener');\">open-noop</button>",
                "</body></html>",
            )
            .to_owned(),
            "/sub" => concat!(
                "<!doctype html><html><head><base href='/sub-assets/'></head><body style='margin:0'>",
                "<button id='self-blank' style='display:block;width:200px;height:40px' ",
                "onclick=\"window.open('about:blank', '_self');\">self-blank</button>",
                "</body></html>",
            )
            .to_owned(),
            _ => format!("<!doctype html><html><body>{path}</body></html>"),
        };
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
    });

    let mut p = Page::open(&format!("{base}/top"));
    for _ in 0..12 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let click_at = |p: &mut Page, cx: f32, cy: f32| {
        let vp = p.app.chrome_layout.webpage_viewport;
        let (x, y) = (vp.x + cx, vp.y + cy);
        for ev in [
            WindowEvent::MouseDown {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            WindowEvent::MouseUp {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
        ] {
            p.app.handle_event(ev, &mut p.window);
        }
        for _ in 0..14 {
            p.frame();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };

    // 1. Loaded host-managed HTTP(S) iframe calling `window.open('about:blank', '_self')`
    //    must replace its document with `about:blank` while preserving creator origin and base URL.
    click_at(&mut p, 40.0, 20.0);
    assert_eq!(
        p.eval("document.getElementById('sub').contentDocument.URL"),
        "about:blank",
        "host-managed iframe window.open('about:blank', '_self') must commit about:blank"
    );
    assert_eq!(
        p.eval("document.getElementById('sub').contentDocument.baseURI"),
        format!("{base}/sub-assets/"),
        "host-managed iframe self-navigation to about:blank must retain fallback base URL"
    );

    // 2a. Unsandboxed inherited-origin `about:blank` popup must succeed on same-origin `fetch('/api', { mode: 'same-origin' })`
    //     without sending `Origin: null`.
    click_at(&mut p, 40.0, 55.0); // tabs[1] = inherited-origin about:blank
    assert_eq!(p.app.tabs.len(), 2);
    assert_eq!(p.app.tabs[1].url.to_string(), "about:blank");
    p.app.active_tab = 1;
    p.eval(
        "window.__fetchOut = 'pending'; \
         fetch('/api', { mode: 'same-origin' })\
           .then(r => r.text())\
           .then(t => { window.__fetchOut = 'ok:' + t; })\
           .catch(e => { window.__fetchOut = 'err:' + e.name; });",
    );
    for _ in 0..14 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        p.eval("window.__fetchOut"),
        "ok:api-ok",
        "unsandboxed inherited-origin about:blank popup must allow same-origin fetch to creator's origin"
    );
    {
        let origins = api_origins.lock().unwrap();
        assert_eq!(origins.len(), 1);
        assert_ne!(
            origins[0].as_deref(),
            Some("Origin: null"),
            "same-origin fetch from inherited-origin about:blank must not send Origin: null"
        );
    }

    // 2b. Opaque `noopener` `about:blank` popup must still reject `fetch(base + '/api', { mode: 'same-origin' })`.
    p.app.active_tab = 0;
    click_at(&mut p, 40.0, 85.0); // tabs[2] = opaque about:blank
    assert_eq!(p.app.tabs.len(), 3);
    p.app.active_tab = 2;
    p.eval(&format!(
        "window.__opaqueFetch = 'pending'; \
         fetch('{base}/api', {{ mode: 'same-origin' }})\
           .then(() => {{ window.__opaqueFetch = 'ok'; }})\
           .catch(e => {{ window.__opaqueFetch = 'err:' + e.name; }});"
    ));
    for _ in 0..12 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        p.eval("window.__opaqueFetch"),
        "err:TypeError",
        "opaque about:blank popup must still reject same-origin mode fetch"
    );

    drop(task);
}

#[test]
fn target_blank_rel_opener_preserves_opener_for_click_programmatic_and_iframe() {
    use ferrum_platform::{Modifiers, MouseButton, WindowEvent};
    let (base, task) = common::server(24, |req| {
        let path = req
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .unwrap_or("/");
        let body = match path {
            "/start" => concat!(
                "<!doctype html><html><body style='margin:0'>",
                "<script>",
                "window.__topGot = [];",
                "window.__iframeGot = [];",
                "window.addEventListener('message', (e) => { window.__topGot.push(e.data + '|' + e.source.location.pathname); });",
                "</script>",
                "<a id='a-op' href='/cb-top' target='_blank' rel='opener' style='display:block;width:200px;height:25px'>top-op</a>",
                "<a id='a-both' href='/cb-both' target='_blank' rel='opener noopener' style='display:block;width:200px;height:25px'>both</a>",
                "<button id='btn-prog' style='display:block;width:200px;height:25px' ",
                "onclick=\"document.getElementById('a-prog').click();\">prog</button>",
                "<a id='a-prog' href='/cb-prog' target='_blank' rel='opener' style='display:none'>p</a>",
                "<script>",
                "const f = document.createElement('iframe');",
                "f.style.cssText = 'display:block;width:200px;height:30px;border:0';",
                "f.srcdoc = \"<body style='margin:0'><script>window.addEventListener('message', (e) => { window.parent.__iframeGot.push(e.data); });<\\/script><a href='/cb-iframe' target='_blank' rel='opener' style='display:block;width:200px;height:30px'>if-op</a></body>\";",
                "document.body.appendChild(f);",
                "void f.contentWindow;",
                "</script>",
                "</body></html>",
            )
            .to_owned(),
            "/cb-top" => concat!(
                "<!doctype html><html><body><script>",
                "window.__hasOpener = String(!!window.opener);",
                "if (window.opener) window.opener.postMessage('top-cb', '*');",
                "</script>cb-top</body></html>",
            )
            .to_owned(),
            "/cb-both" => concat!(
                "<!doctype html><html><body><script>",
                "window.__hasOpener = String(!!window.opener);",
                "</script>cb-both</body></html>",
            )
            .to_owned(),
            "/cb-prog" => concat!(
                "<!doctype html><html><body><script>",
                "window.__hasOpener = String(!!window.opener);",
                "if (window.opener) window.opener.postMessage('prog-cb', '*');",
                "</script>cb-prog</body></html>",
            )
            .to_owned(),
            "/cb-iframe" => concat!(
                "<!doctype html><html><body><script>",
                "window.__hasOpener = String(!!window.opener);",
                "if (window.opener) window.opener.postMessage('iframe-cb', '*');",
                "</script>cb-iframe</body></html>",
            )
            .to_owned(),
            _ => format!("<!doctype html><html><body>{path}</body></html>"),
        };
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
    });

    let mut p = Page::open(&format!("{base}/start"));
    for _ in 0..12 {
        p.frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let click_at = |p: &mut Page, cx: f32, cy: f32| {
        let vp = p.app.chrome_layout.webpage_viewport;
        let (x, y) = (vp.x + cx, vp.y + cy);
        for ev in [
            WindowEvent::MouseDown {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
            WindowEvent::MouseUp {
                x,
                y,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
        ] {
            p.app.handle_event(ev, &mut p.window);
        }
        for _ in 0..14 {
            p.frame();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };

    // 1. Top-level `<a target="_blank" rel="opener">` preserves opener & routes postMessage.
    click_at(&mut p, 40.0, 12.0);
    assert_eq!(p.app.tabs.len(), 2);
    p.app.active_tab = 1;
    assert_eq!(p.eval("window.__hasOpener"), "true");
    p.app.active_tab = 0;
    assert_eq!(p.eval("window.__topGot.join(',')"), "top-cb|/cb-top");
    p.app.close_tab(1);

    // 2. `<a target="_blank" rel="opener noopener">` lets `noopener` override `opener`.
    p.app.active_tab = 0;
    click_at(&mut p, 40.0, 37.0);
    assert_eq!(p.app.tabs.len(), 2);
    p.app.active_tab = 1;
    assert_eq!(p.eval("window.__hasOpener"), "false");
    p.app.close_tab(1);

    // 3. Programmatic `a.click()` on `<a target="_blank" rel="opener">` preserves opener.
    p.app.active_tab = 0;
    click_at(&mut p, 40.0, 62.0);
    assert_eq!(p.app.tabs.len(), 2);
    p.app.active_tab = 1;
    assert_eq!(p.eval("window.__hasOpener"), "true");
    p.app.active_tab = 0;
    assert_eq!(
        p.eval("window.__topGot.join(',')"),
        "top-cb|/cb-top,prog-cb|/cb-prog"
    );
    p.app.close_tab(1);

    // 4. In-heap iframe `<a target="_blank" rel="opener">` preserves opener & routes reply to iframe.
    p.app.active_tab = 0;
    click_at(&mut p, 40.0, 90.0);
    assert_eq!(p.app.tabs.len(), 2);
    p.app.active_tab = 1;
    assert_eq!(p.eval("window.__hasOpener"), "true");
    p.app.active_tab = 0;
    assert_eq!(p.eval("window.__iframeGot.join(',')"), "iframe-cb");

    drop(task);
}

#[test]
fn shadow_tree_form_control_receives_typing_and_keys() {
    // The tab tracks the real focused control inside the shadow root while
    // document.activeElement stays retargeted to the host (Chrome).
    let mut p = Page::new(
        r#"<!doctype html><body><div id="host"></div><script>
        const r = document.getElementById('host').attachShadow({mode:'open'});
        r.innerHTML = '<input id="in">'; </script></body>"#,
    );
    let value = "document.getElementById('host').shadowRoot.getElementById('in').value";
    p.eval("document.getElementById('host').shadowRoot.getElementById('in').focus()");
    assert_eq!(p.eval("document.activeElement.id"), "host");
    p.type_text("ab");
    assert_eq!(p.eval(value), "ab");
    p.key(Key::Backspace, 8, Modifiers::default(), None);
    assert_eq!(p.eval(value), "a");
}
