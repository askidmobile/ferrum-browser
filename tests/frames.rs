//! Isolated loopback pages exercising composition and input across origins.
mod common;
use common::{response, server};
use ferrum_browser::app::BrowserApp;
use ferrum_platform::{Key, Modifiers, MouseButton, PlatformWindow, WindowConfig, WindowEvent};
use std::time::{Duration, Instant};

struct Page {
    app: BrowserApp,
    win: PlatformWindow,
}
impl Page {
    fn open(url: &str) -> Self {
        let mut p = Self {
            app: BrowserApp::new_isolated(1000, 760, Some(url)),
            win: PlatformWindow::new_headless(WindowConfig {
                width: 1000,
                height: 760,
                ..Default::default()
            }),
        };
        p.tick();
        p
    }
    fn tick(&mut self) {
        let start = Instant::now();
        let mut settled = 0;
        while settled < 5 {
            self.app.tick(&mut self.win);
            self.app.render_and_present(&mut self.win);
            if self.app.cur_tab().is_loading() {
                settled = 0;
            } else {
                settled += 1;
            }
            assert!(start.elapsed() < Duration::from_secs(6), "load stalled");
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    fn eval(&mut self, src: &str) -> String {
        let rt = self.app.cur_tab_mut().js.as_mut().unwrap();
        let value = rt.eval_script(src).unwrap();
        rt.val_to_string(&value)
    }
    fn point(&self, dx: f32, dy: f32) -> (f32, f32) {
        let tab = self.app.cur_tab();
        let id = tab.doc().unwrap().get_element_by_id("frame").unwrap();
        let rect = tab.layout.as_ref().unwrap().node_bounds[&id];
        let vp = self.app.chrome_layout.webpage_viewport;
        (vp.x + rect.x + dx, vp.y + rect.y + dy)
    }
    fn click_and_type(&mut self) {
        let (x, y) = self.point(30., 13.);
        let modifiers = Modifiers::default();
        let button = MouseButton::Left;
        for e in [
            WindowEvent::MouseDown {
                button,
                x,
                y,
                modifiers,
            },
            WindowEvent::MouseUp {
                button,
                x,
                y,
                modifiers,
            },
            WindowEvent::KeyDown {
                key: Key::Char('g'),
                code: "KeyG".into(),
                key_code: 71,
                repeat: false,
                modifiers,
            },
            WindowEvent::CharInput('g'),
            WindowEvent::KeyUp {
                key: Key::Char('g'),
                code: "KeyG".into(),
                key_code: 71,
                modifiers,
            },
        ] {
            self.app.handle_event(e, &mut self.win);
        }
        self.tick();
    }
}
fn parent(html: String) -> (String, std::thread::JoinHandle<()>) {
    server(2, move |req| {
        if req.starts_with("GET /favicon.ico ") {
            response("204 No Content", "", "")
        } else {
            response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                &html,
            )
        }
    })
}

#[test]
fn cross_origin_frame_has_its_own_pixels_input_messages_and_no_dom_access() {
    let (other, child) = server(1, |_| {
        response(
            "200 OK",
            "Content-Type: text/html\r\n",
            r#"<!doctype html>
    <body style="margin:0;background:#18ae72"><input id="inside" style="width:160px;height:30px">
    <script>
      var privateValue = 7;
      if(typeof parent.receiveValue==='function') parent.receiveValue(1);
      document.getElementById('inside').oninput=function(){parent.postMessage({typed:this.value},'*');};
      window.onmessage=e=>{parent.postMessage({reply:e.data.q},e.origin);};
      parent.postMessage({ready:true},'*');
    </script>"#,
        )
    });
    let (base, root) = parent(format!(
        r#"<!doctype html><iframe style="width:320px;height:150px;border:0" id="frame" src="{other}/child"></iframe>
        <script>
           function receiveValue(data) {{ received += data; }}
           let frame=document.getElementById('frame'), ready=false, typed='', reply='', received=0;
           window.addEventListener('message',e=>{{
              if(e.origin!=='{other}'||e.source!==frame.contentWindow)return;
              received++;
              if(e.data.ready) ready=true;
              if(e.data.typed) typed=e.data.typed;
              if(e.data.reply) reply=e.data.reply;
           }});
        </script>"#
    ));
    let mut p = Page::open(&base);
    root.join().unwrap();
    child.join().unwrap();
    assert_eq!(p.eval("ready && typeof privateValue==='undefined' && frame.contentDocument===null && !frame.contentWindow.document"),"true");
    assert_eq!(p.app.storage.history.len(), 1);
    let (x, y) = p.point(80., 75.);
    let pixels = &p.app.painter.pixels;
    let pixel = pixels[(y as usize) * (p.app.painter.width as usize) + (x as usize)] & 0xffffff;
    assert_eq!(pixel, 0x18ae72, "frame content must be painted");
    p.eval(&format!("frame.contentWindow.postMessage({{q:'wrong'}},'https://wrong.test');frame.contentWindow.postMessage({{q:'right'}},'{other}');"));
    p.tick();
    assert_eq!(p.eval("reply+':'+received"), "right:2");
    p.click_and_type();
    assert_eq!(p.eval("typed"), "g");
}

#[test]
fn embedding_restrictions_prevent_execution_and_replace_old_document() {
    let (other, server) = server(2, |req| {
        let header = if req.starts_with("GET /restricted ") {
            "X-Frame-Options: SAMEORIGIN\r\n"
        } else {
            "Content-Security-Policy: frame-ancestors 'none'\r\n"
        };
        response(
            "200 OK",
            header,
            "<script>parent.postMessage('blocked','*');</script>",
        )
    });
    let (base, root) = parent(format!(
        r#"<!doctype html>
      <iframe id="frame" srcdoc="&lt;strong id='ok'&gt;frame text&lt;/strong&gt;"></iframe>
      <iframe src="{other}/restricted"></iframe>
      <iframe src="{other}/csp"></iframe>
      <iframe sandbox srcdoc="&lt;script&gt;parent.postMessage('blocked','*')&lt;/script&gt;"></iframe>
      <script>var called=0;window.onmessage=e=>called++;var a=document.getElementById('frame');</script>"#
    ));
    let mut p = Page::open(&base);
    root.join().unwrap();
    server.join().unwrap();
    assert_eq!(p.eval("called"), "0");
    assert_eq!(
        p.eval("a.contentDocument.getElementById('ok').textContent"),
        "frame text"
    );
    assert_eq!(
        p.eval("a.contentWindow.document===a.contentDocument"),
        "true"
    );
    p.eval("a.setAttribute('srcdoc','<span>changed</span>')");
    p.tick();
    assert_eq!(p.eval("a.contentDocument.body.textContent"), "changed");
}

#[test]
fn text_plain_is_inert_and_not_parsed_as_page_markup() {
    let (url, root) = server(2, |_| {
        response(
            "200 OK",
            "Content-Type: text/plain; charset=utf-8\r\n",
            "<script>window.bad=7;</script>",
        )
    });
    let mut p = Page::open(&url);
    root.join().unwrap();
    assert_eq!(p.eval("typeof bad==='undefined' && document.querySelector('pre').textContent.includes('<script>')"),"true");
}

#[test]
fn same_origin_xml_frames_retain_namespaces_and_call_parent_with_separate_globals() {
    let (url, root) = server(6, |req| {
        let (mime, text) = match req.split_whitespace().nth(1).unwrap() {
            "/" => (
                "text/html",
                r#"<!doctype html>
            <script>
                var received=0;
                function sum(data){ received++;return {count:data.a+data.b}; }
            </script>
            <iframe id="x" src="/page"></iframe>
            <iframe id="v" src="/image"></iframe>
            <iframe id="bad" src="/bad"></iframe>
            <iframe id="other" src="/other"></iframe>"#,
            ),
            "/page" => (
                "application/xhtml+xml",
                r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><p id="value"/><script>
                var isolated=parent.sum({a:2,b:3});
                document.getElementById("value").textContent=isolated.count;
            </script></body></html>"#,
            ),
            "/image" => (
                "image/svg+xml",
                r#"<svg xmlns="http://www.w3.org/2000/svg"><text>vector</text></svg>"#,
            ),
            "/bad" => (
                "text/xml",
                r#"<html xmlns="http://www.w3.org/1999/xhtml"><script>parent.sum({});</script></body>"#,
            ),
            "/other" => (
                "text/xml",
                r#"<html xmlns="urn:example"><script>parent.sum({});</script></html>"#,
            ),
            "/favicon.ico" => return response("204 No Content", "", ""),
            path => panic!("Unexpected request for {path}"),
        };
        response("200 OK", &format!("Content-Type: {mime}\r\n"), text)
    });
    let mut p = Page::open(&url);
    root.join().unwrap();
    assert_eq!(p.eval("received+':'+typeof isolated"), "1:undefined");
    assert_eq!(p.eval("document.getElementById('v').getSVGDocument().getElementsByTagName('text')[0].textContent"),"vector");
    assert_eq!(
        p.eval("document.getElementById('x').contentDocument.getElementById('value').textContent"),
        "5"
    );
    assert_eq!(p.eval("document.getElementById('bad').contentDocument.getElementsByTagName('parsererror').length"),"1");
}

#[test]
fn sandboxed_handlers_and_javascript_urls_cannot_call_the_host() {
    let (url,root)=parent(r#"<!doctype html>
        <script>var called=0;function record(){called++}</script>
        <iframe id="frame" sandbox="allow-same-origin" srcdoc="&lt;body style='margin:0'&gt;&lt;a style='display:block;height:50px' onclick='parent.record()' href='javascript:parent.record()'&gt;click&lt;/a&gt;"></iframe>"#.into());
    let mut p = Page::open(&url);
    root.join().unwrap();
    p.click_and_type();
    assert_eq!(p.eval("called"), "0");
}
