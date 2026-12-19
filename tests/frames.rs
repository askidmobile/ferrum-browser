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
fn a_frame_without_a_surface_keeps_running_without_repainting_the_parent() {
    let (url, root) = parent(
        r#"<!doctype html>
        <iframe id="frame" style="display:none;border:0;width:120px;height:100px"
          srcdoc="<body style='margin:0;background:#158b6e'><script>
            onmessage = () => {document.body.style.backgroundColor='#db6421'; parent.postMessage('changed','*')};
          </script>"></iframe>
        <script>var f=document.getElementById('frame'), changed=false;
        onmessage = e => {if (e.data==='changed') changed=true};</script>"#.to_owned(),
    );
    let mut page = Page::open(&url);
    root.join().unwrap();
    page.eval("f.contentWindow.postMessage('go','*')");
    page.tick();
    assert_eq!(page.eval("changed"), "true", "hidden child lost its tasks");
    for style in [
        "display:none",
        "display:block;border:0;width:0;height:0",
        "display:block;border:0;width:4500px;height:5px",
    ] {
        page.eval(&format!("f.setAttribute('style','{style}')"));
        page.tick();
        page.app.tick(&mut page.win);
        assert!(!page.app.cur_tab().needs_repaint, "permanent repaint for {style}");
    }
    page.eval("f.setAttribute('style','display:block;border:0;width:120px;height:100px')");
    page.tick();
    let (x, y) = page.point(50., 40.);
    let paint = &page.app.painter;
    let pixel = paint.pixels[(y as usize) * (paint.width as usize) + (x as usize)] & 0xffffff;
    assert_eq!(pixel, 0xdb6421, "showing the frame must paint its current document");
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
      var privateValue = 7, blocked = false;
      try { if(typeof parent.receiveValue==='function') parent.receiveValue(1); } catch(e) { blocked = (e.name === 'SecurityError'); }
      document.getElementById('inside').oninput=function(){parent.postMessage({typed:this.value},'*');};
      window.onmessage=e=>{parent.postMessage({reply:e.data.q},e.origin);};
      parent.postMessage({ready:true, blocked:blocked},'*');
    </script>"#,
        )
    });
    let (base, root) = parent(format!(
        r#"<!doctype html><iframe style="width:320px;height:150px;border:0" id="frame" src="{other}/child"></iframe>
        <script>
           function receiveValue(data) {{ received += data; }}
           let frame=document.getElementById('frame'), ready=false, blocked=false, typed='', reply='', received=0;
           window.addEventListener('message',e=>{{
              if(e.origin!=='{other}'||e.source!==frame.contentWindow)return;
              received++;
              if(e.data.ready) {{ ready=true; blocked=!!e.data.blocked; }}
              if(e.data.typed) typed=e.data.typed;
              if(e.data.reply) reply=e.data.reply;
           }});
        </script>"#
    ));
    let mut p = Page::open(&base);
    root.join().unwrap();
    child.join().unwrap();
    assert_eq!(p.app.cur_tab().embedded_tabs().count(), 0);
    assert_eq!(p.eval("ready && blocked && typeof privateValue==='undefined' && frame.contentDocument===null && (()=>{try{void frame.contentWindow.document;return false}catch(e){return e.name==='SecurityError'}})()"),"true");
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
    p.eval("requestAnimationFrame(()=>{const a=document.getElementById('frame').contentDocument.querySelector('a'); a.click(); a.dispatchEvent(new Event('click'))})");
    p.tick();
    assert_eq!(p.eval("called"), "0");
}

#[test]
fn same_origin_controls_dispatch_in_the_child_and_keep_live_node_identity() {
    let (url, server) = server(3, |request| {
        let html = match request.split_whitespace().nth(1).unwrap() {
            "/" => r#"<!doctype html><iframe id="frame" src="/form"></iframe>
            <script>
            var audit=[], calls=0, element, doc, oldNodes;
            function record(n){ calls+=n; return calls }
            const frame=document.getElementById('frame');
            frame.onload=()=>{
              doc=frame.contentDocument;
              element=doc.getElementById('entry');
              element.focus();
              audit.push(doc.defaultView===frame.contentWindow, doc.activeElement===element,
                         document.activeElement===frame);
              requestAnimationFrame(()=>{
                for (let i=0;i<100;i++) {
                  element.value='row '+i;
                  element.dispatchEvent(new Event('change',{bubbles:true}));
                  const ev=new KeyboardEvent('keypress',{key:'Enter',which:13,keyCode:13,bubbles:true,cancelable:true});
                  if(element.dispatchEvent(ev) || !ev.defaultPrevented || ev.target!==element) audit.push('bad-event');
                }
                oldNodes=doc.querySelectorAll('button.row');
                audit.push(oldNodes.length, element.value, doc.getElementById('changes').textContent);
                requestAnimationFrame(()=>{
                  const first=oldNodes[0], last=oldNodes[99];
                  for (const button of oldNodes) button.click();
                  audit.push(doc.querySelectorAll('.complete').length, first===doc.querySelector('button'),
                    last===doc.querySelectorAll('.complete')[99], last.textContent, calls);
                  for(let i=oldNodes.length-1;i>=0;--i) oldNodes[i].click();
                  audit.push(doc.querySelectorAll('button').length, oldNodes.length, element===doc.querySelector('input'));
                });
              });
            };
            </script>"#,
            "/form" => r#"<!doctype html><input id="entry"><span id="changes"></span><main></main>
            <script>
            const input=document.getElementById('entry');
            let changes=0;
            document.body.addEventListener('change',()=>document.getElementById('changes').textContent=String(++changes));
            input.addEventListener('keypress',e=>{
              if(!(e instanceof KeyboardEvent) || e.isTrusted || e.key!=='Enter' || e.which!==13 || e.keyCode!==13)return;
              e.preventDefault();
              const button=document.createElement('button');
              button.className='row'; button.textContent=input.value; input.value='';
              button.addEventListener('click',()=>{
                if(button.className==='complete') button.remove();
                else { button.className='complete'; parent.record(1); }
              });
              document.querySelector('main').appendChild(button);
            });
            </script>"#,
            _ => return response("204 No Content", "", ""),
        };
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });
    let mut p = Page::open(&url);
    server.join().unwrap();
    p.tick();
    assert_eq!(p.app.cur_tab().embedded_tabs().count(), 1);
    assert_eq!(
        p.eval("audit.join('|')"),
        "true|true|true|100||100|100|true|true|row 99|100|0|100|true"
    );
    p.app.cur_tab_mut().js.as_mut().unwrap().collect_garbage();
    p.eval("requestAnimationFrame(()=>{element.value='again';element.dispatchEvent(new Event('change',{bubbles:true}))})");
    p.tick();
    assert_eq!(
        p.eval("[element===doc.getElementById('entry'),doc.getElementById('changes').textContent,oldNodes[99].textContent].join('|')"),
        "true|101|row 99"
    );
}

#[test]
fn child_gc_keeps_a_detached_listener_reachable_only_through_a_parent_snapshot() {
    let (base, server) = parent(
        r#"<!doctype html>
        <iframe id="frame" srcdoc="<button>old</button><script>
          var calls=0;
          document.querySelector('button').stamp=17;
          document.querySelector('button').addEventListener('click',function(){calls+=this.stamp});
          function discard(n) {
            document.querySelector('button').remove();
            const scratch=[];
            for (let i=0;i&lt;n;i++) scratch.push({i});
            return scratch.length;
          }
        </script>"></iframe>
        <script>
          var f=document.getElementById('frame'), old, audit=[];
          f.onload=()=>{
            old=f.contentDocument.querySelectorAll('button');
            audit.push(f.contentWindow.discard(70000));
            // No indexed lookup before the child has dropped its last reference.
            old[0].click();
            audit.push(f.contentWindow.calls,f.contentDocument.querySelectorAll('button').length);
          };
        </script>"#.to_owned(),
    );
    let mut p = Page::open(&base);
    server.join().unwrap();
    assert_eq!(p.eval("audit.join()"), "70000,17,0");
    let child = p.app.cur_tab().embedded_tabs().next().unwrap();
    assert!(child.js.as_ref().unwrap().gc_live_counts().0 < 30_000);
    p.app.cur_tab_mut().js.as_mut().unwrap().collect_garbage();
    p.eval("requestAnimationFrame(()=>{old[0].click();audit.push(f.contentWindow.calls)})");
    p.tick();
    assert_eq!(p.eval("audit.join()"), "70000,17,0,34");
}

#[test]
fn replaced_and_opaque_frames_do_not_reuse_live_references() {
    let (base, server) = parent(r#"<!doctype html>
      <iframe id="frame" srcdoc="&lt;button id='b'&gt;first&lt;/button&gt;&lt;script&gt;document.getElementById('b').onclick=()=>parent.record(1)&lt;/script&gt;"></iframe>
      <script>
        var calls=0, frame=document.getElementById('frame'), oldButton, oldWindow;
        function record(value){calls+=value}
        frame.onload=()=>{
          if(!oldButton) {
            oldWindow=frame.contentWindow;
            oldButton=frame.contentDocument.getElementById('b');
            oldButton.click();
          }
        };
      </script>"#.into());
    let mut p = Page::open(&base);
    server.join().unwrap();
    assert_eq!(p.eval("calls"), "1");
    p.eval(r#"frame.srcdoc="<button id='b'>new</button><script>document.getElementById('b').onclick=()=>parent.record(5)</script>""#);
    p.tick();
    p.eval("requestAnimationFrame(()=>{ oldButton.click();frame.contentDocument.getElementById('b').click() })");
    p.tick();
    assert_eq!(
        p.eval("[calls,oldButton.textContent,frame.contentDocument.getElementById('b').textContent].join()"),
        "6,first,new"
    );
    p.eval("frame.setAttribute('sandbox','allow-scripts')");
    p.tick();
    assert_eq!(p.app.cur_tab().embedded_tabs().count(), 0);
    assert_eq!(
        p.eval("frame.contentDocument===null && (()=>{try{void frame.contentWindow.document;return false}catch(e){return e.name==='SecurityError'}})() && !oldWindow.document && calls===6"),
        "true"
    );
}

#[test]
fn saved_child_functions_keep_identity_across_replacement_and_gc() {
    let (base, server) = parent(r#"<!doctype html>
      <iframe id="frame" srcdoc="<script>
        var foo = (()=>{ const captured = 'original'; return ()=>captured; })();
        var alias = foo;
        function replace() {
          window.foo = ()=>'new';
          delete window.alias;
          window.alias = null;
          for (let k=0;k<70000;k++) ({k});
        }
      </script>"></iframe>
      <script>
        var f=document.getElementById('frame'), saved, audit=[];
        f.onload=()=>{
          if (saved) return;
          const w=f.contentWindow;
          saved=w.foo;
          audit.push(saved===w.foo,saved===w.alias);
          w.replace();
          audit.push(saved===w.foo,saved(),w.foo());
        };
      </script>"#.to_owned());
    let mut p = Page::open(&base);
    server.join().unwrap();
    assert_eq!(p.eval("audit.join()"), "true,true,false,original,new");
    p.app.cur_tab_mut().js.as_mut().unwrap().collect_garbage();
    p.eval("requestAnimationFrame(()=>audit.push(saved()))");
    p.tick();
    assert_eq!(p.eval("audit.pop()"), "original");
    p.eval("f.srcdoc='<script>function foo(){return 23}</script>'");
    p.tick();
    p.eval("requestAnimationFrame(()=>{try{saved()}catch(e){audit.push(e.name)}audit.push(f.contentWindow.foo())})");
    p.tick();
    assert_eq!(p.eval("audit.slice(-2).join()"), "SecurityError,23");
}

#[test]
fn child_window_functions_return_local_wrappers_and_expire_on_navigation() {
    let (base, server) = server(3, |request| {
        let html = match request.split_whitespace().nth(1).unwrap() {
            "/" => r#"<!doctype html>
            <iframe id="frame" src="/child"></iframe>
            <script>
              var f=document.getElementById('frame'), audit=[], saved, executed=0, count=0;
              function watch(){count++}
              f.onload=()=>{
                if(saved) return;
                const win=f.contentWindow, doc=f.contentDocument;
                win.caption='child';
                saved=win.make;
                const result=saved({id:'created'});
                audit.push(typeof saved, 'make' in win, saved===win.make,
                  result===doc.querySelector('#created'), result.textContent);
                result.stamp='keep';
                result.addEventListener('click',watch);
                result.click();
                result.dispatchEvent(new Event('click'));
                audit.push(count,win.executed,executed);
                requestAnimationFrame(()=>{
                  const range=doc.createRange();
                  range.selectNodeContents(result.firstChild);
                  audit.push(result.getBoundingClientRect().width>0,range.getClientRects()[0].width>0);
                });
              };
            </script>"#,
            "/child" => r#"<!doctype html><button onclick="window.executed++">before</button>
            <script>
              var executed=0;
              function make(o) {
                const b=document.querySelector('button');
                b.id=o.id;
                b.textContent=window.caption;
                return b;
              }
            </script>"#,
            _ => return response("204 No Content", "", ""),
        };
        response("200 OK", "Content-Type: text/html\r\n", html)
    });
    let mut p = Page::open(&base);
    server.join().unwrap();
    p.tick();
    assert_eq!(
        p.eval("audit.join('|')"),
        "function|true|true|true|child|2|2|0|true|true"
    );
    p.app.cur_tab_mut().js.as_mut().unwrap().collect_garbage();
    p.eval("requestAnimationFrame(()=>{const b=f.contentDocument.querySelector('button'); b.dispatchEvent(new Event('click'));audit.push(b.stamp,count)})");
    p.tick();
    assert_eq!(p.eval("audit.slice(-2).join()"), "keep,3");
    p.eval("f.srcdoc='<script>function make(){return 55}</script>'");
    p.tick();
    p.eval("requestAnimationFrame(()=>{try{saved({})}catch(e){audit.push(e.name)}audit.push(f.contentWindow.make())})");
    p.tick();
    assert_eq!(p.eval("audit.slice(-2).join()"), "SecurityError,55");
}

#[test]
fn child_event_relay_respects_the_phase_and_target_where_propagation_stops() {
    let (base, server) = parent(r#"<!doctype html>
      <iframe id="f" srcdoc="<div><button>child</button></div><script>
        const b = document.querySelector('button'), d = document.querySelector('div');
        b.addEventListener('halt', e => e.stopPropagation());
        b.addEventListener('now', e => e.stopImmediatePropagation());
        d.addEventListener('early', e => e.stopPropagation(), true);
        d.addEventListener('late', e => e.stopPropagation());
        function send(type) { return b.dispatchEvent(new Event(type,{bubbles:true,cancelable:true})); }
      </script>"></iframe>
      <script>
        var f=document.getElementById('f'), audit=[];
        f.onload=()=>{
          const doc=f.contentDocument, b=doc.querySelector('button'), d=doc.querySelector('div');
          for (const type of ['halt','now','early','late','normal']) {
            doc.addEventListener(type,()=>audit.push('C'),true);
            d.addEventListener(type,()=>audit.push('c'),true);
            b.addEventListener(type,e=>{audit.push('b'); if(e.type==='halt') e.preventDefault()});
            d.addEventListener(type,()=>audit.push('d'));
            doc.addEventListener(type,()=>audit.push('D'));
            audit.push(f.contentWindow.send(type));
          }
          const ev=new Event('halt',{bubbles:true,cancelable:true});
          audit.push(b.dispatchEvent(ev), ev.cancelBubble);
        };
      </script>"#.into());
    let mut p = Page::open(&base);
    server.join().unwrap();
    assert_eq!(
        p.eval("audit.join()"),
        "C,c,b,false,C,c,true,C,c,true,C,c,b,d,true,C,c,b,d,D,true,C,c,b,false,false"
    );
}

#[test]
fn parent_listeners_observe_child_script_and_real_input_once() {
    let (base, server) = parent(
        r#"<!doctype html><iframe id="frame" style="width:320px;height:140px;border:0"
           srcdoc="&lt;body style='margin:0'&gt;&lt;input style='width:160px;height:30px'&gt;
           &lt;script&gt;
             function ask() {
               const ev = new CustomEvent('question', {detail:{n:7},bubbles:true,cancelable:true});
               return document.querySelector('input').dispatchEvent(ev);
             }
           &lt;/script&gt;"></iframe>
        <script>
          var f=document.getElementById('frame'), audit=[];
          f.onload=()=>{
            const doc=f.contentDocument, field=doc.querySelector('input');
            doc.addEventListener('question',e=>{
              audit.push(e.target===field,e.currentTarget===doc,e.detail.n);
              e.preventDefault();
            });
            doc.addEventListener('input',e=>audit.push(e.target.value,e.isTrusted));
            audit.push(f.contentWindow.ask());
            const local=new CustomEvent('question',{detail:{n:8},bubbles:true,cancelable:true});
            audit.push(field.dispatchEvent(local));
          };
        </script>"#.into(),
    );
    let mut p = Page::open(&base);
    server.join().unwrap();
    assert_eq!(p.eval("audit.join()"), "true,true,7,false,true,true,8,false");
    p.app.cur_tab_mut().js.as_mut().unwrap().collect_garbage();
    p.click_and_type();
    assert_eq!(p.eval("audit.slice(8).join()"), "g,true");
}

#[test]
fn cross_frame_microtasks_finish_before_parent_timers_and_raf_even_across_slice_budgets() {
    let (base, srv) = server(3, |req| {
        let html = match req.split_whitespace().nth(1).unwrap() {
            "/" => r#"<!doctype html>
            <iframe id="frame" src="/child"></iframe>
            <script>
              var f = document.getElementById('frame');
              var log = [], done = false;
              f.onload = () => {
                const w = f.contentWindow;
                w.startTest();
                // HTML §8.1.6: child microtasks must not preempt parent sync code mid-stack.
                log.push('parent-sync-after:' + typeof w.onhashchange);
                setTimeout(() => {
                  log.push('parent-timeout:' + typeof w.onhashchange + ':' + w.ready);
                }, 0);
                requestAnimationFrame(() => {
                  log.push('parent-raf-before:' + typeof w.onhashchange);
                  w.openCharts();
                  log.push('parent-raf-after:' + w.location.hash);
                  done = true;
                });
              };
            </script>"#,
            "/child" => r#"<!doctype html>
            <script>
              var ready = false, syncSeen = [], hashEvents = [], steps = 0;
              var startTest;
              function busyWait(ms) {
                const end = performance.now() + ms;
                while (performance.now() < end) {}
              }
              const gate = new Promise(resolve => { startTest = resolve; });
              let chain = gate;
              for (let i = 0; i < 12; i++) {
                chain = chain.then(() => {
                  busyWait(2.5);
                  steps++;
                });
              }
              chain.then(() => {
                ready = true;
                window.onhashchange = () => {
                  syncSeen.push(location.hash);
                };
                window.addEventListener('hashchange', e => {
                  hashEvents.push(e.oldURL.split('#')[1] || '');
                  hashEvents.push(e.newURL.split('#')[1] || '');
                });
              });
              function openCharts() {
                location.hash = '/charts/?pane=4';
                window.onhashchange();
              }
            </script>"#,
            _ => return response("204 No Content", "", ""),
        };
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });
    let mut p = Page::open(&base);
    srv.join().unwrap();
    let start = Instant::now();
    while p.eval("done") != "true" {
        p.app.tick(&mut p.win);
        p.app.render_and_present(&mut p.win);
        assert!(
            start.elapsed() < Duration::from_secs(6),
            "cross-frame microtask test stalled: log={}",
            p.eval("log.join('|')")
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    p.tick();
    assert_eq!(
        p.eval("log.join('|')"),
        "parent-sync-after:object|parent-timeout:function:true|parent-raf-before:function|parent-raf-after:#/charts/?pane=4"
    );
    let child = p.app.cur_tab().embedded_tabs().next().unwrap();
    let child_errors: Vec<_> = child
        .js
        .as_ref()
        .unwrap()
        .console
        .iter()
        .filter(|e| e.level == ferrum_js::LogLevel::Error)
        .map(|e| e.text.clone())
        .collect();
    let parent_errors: Vec<_> = p
        .app
        .cur_tab()
        .js
        .as_ref()
        .unwrap()
        .console
        .iter()
        .filter(|e| e.level == ferrum_js::LogLevel::Error)
        .map(|e| e.text.clone())
        .collect();
    assert!(parent_errors.is_empty(), "parent console errors: {parent_errors:?}");
    assert!(child_errors.is_empty(), "child console errors: {child_errors:?}");
    p.eval("var childSummary = ''; requestAnimationFrame(() => { childSummary = f.contentWindow.steps + '|' + f.contentWindow.syncSeen.join(',') + '|' + f.contentWindow.hashEvents.join('>'); });");
    p.tick();
    assert_eq!(
        p.eval("childSummary"),
        "12|#/charts/?pane=4,#/charts/?pane=4|>/charts/?pane=4"
    );
}

#[test]
fn child_timers_do_not_overtake_parent_multi_slice_microtasks() {
    let (base, srv) = server(3, |req| {
        let html = match req.split_whitespace().nth(1).unwrap() {
            "/" => r#"<!doctype html>
            <iframe id="frame" src="/child"></iframe>
            <script>
              var parentDone = false, parentSteps = 0, childSaw = '';
              function busyWait(ms) {
                const end = performance.now() + ms;
                while (performance.now() < end) {}
              }
              function startParentWork() {
                let p = Promise.resolve();
                for (let i = 0; i < 10; i++) {
                  p = p.then(() => { busyWait(2.5); parentSteps++; });
                }
                p.then(() => { parentDone = true; });
              }
              function report(val) { childSaw = val; }
            </script>"#,
            "/child" => r#"<!doctype html>
            <script>
              parent.startParentWork();
              const syncParentDone = parent.parentDone;
              setTimeout(() => {
                parent.report(syncParentDone + '|' + parent.parentDone + '|' + parent.parentSteps);
              }, 0);
            </script>"#,
            _ => return response("204 No Content", "", ""),
        };
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });
    let mut p = Page::open(&base);
    srv.join().unwrap();
    let start = Instant::now();
    while p.eval("childSaw").is_empty() {
        p.app.tick(&mut p.win);
        p.app.render_and_present(&mut p.win);
        assert!(start.elapsed() < Duration::from_secs(6), "reverse microtask test stalled");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(p.eval("childSaw"), "false|true|10");
}

#[test]
fn same_origin_content_window_location_proxies_child_and_enforces_sop() {
    let (other, other_srv) = server(1, |_| {
        response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            "<!doctype html><p>cross-origin</p>",
        )
    });
    let (base, srv) = server(7, move |req| {
        let html = match req.split_whitespace().nth(1).unwrap() {
            "/" => format!(
                r#"<!doctype html>
                <iframe id="frame" src="/child-page?x=1#init"></iframe>
                <iframe id="other" src="{other}/secret#topsecret"></iframe>
                <iframe id="scriptless" sandbox="allow-same-origin" src="/scriptless-1"></iframe>
                <script>
                  var f = document.getElementById('frame');
                  var o = document.getElementById('other');
                  var s = document.getElementById('scriptless');
                  var audit = [], savedLoc = null, childNavDone = false, otherNavDone = false, scriptlessNavDone = false;
                  o.onload = () => {{
                    if (o.contentDocument && o.contentDocument.body && o.contentDocument.body.textContent === 'cross-dest') {{
                      otherNavDone = true;
                    }}
                  }};
                  s.onload = () => {{
                    if (s.contentDocument && s.contentDocument.body && s.contentDocument.body.textContent === 'scriptless-2') {{
                      scriptlessNavDone = true;
                    }}
                  }};
                  f.onload = () => {{
                    if (!savedLoc) {{
                      const loc = f.contentWindow.location;
                      savedLoc = loc;
                      audit.push(
                        loc === f.contentWindow.location,
                        loc === f.contentDocument.location,
                        loc !== window.location,
                        loc.pathname,
                        loc.search,
                        loc.hash,
                        String(loc).endsWith('/child-page?x=1#init'),
                        Object.keys(loc).includes('href'),
                        Reflect.ownKeys(loc).includes('replace'),
                        Object.getOwnPropertyDescriptor(loc, 'href').value.endsWith('/child-page?x=1#init'),
                        Reflect.defineProperty(loc, 'href', {{ value: 'x', configurable: false, writable: false }}),
                        Reflect.deleteProperty(loc, 'href'),
                        Object.getPrototypeOf(loc) === Object.prototype,
                        Reflect.setPrototypeOf(loc, {{}}),
                        Reflect.preventExtensions(loc)
                      );
                      // Checked ToString must propagate Symbol TypeError and custom throwing toString().
                      const bad = {{ toString() {{ throw new RangeError('boom'); }} }};
                      const convErrs = [];
                      for (const fn of [
                        () => {{ loc.hash = Symbol('s'); }},
                        () => loc.assign(bad),
                        () => loc.replace(Symbol('s')),
                        () => {{ f.contentWindow.location = bad; }},
                      ]) {{
                        try {{ fn(); convErrs.push('ok'); }} catch (e) {{ convErrs.push(e.name); }}
                      }}
                      audit.push(convErrs.join(','));
                      loc.hash = '#updated';
                      audit.push(loc.hash, window.location.hash);
                      loc.assign('/child-page?x=1#assigned');
                      audit.push(loc.hash);
                      loc.replace('/child-page?x=1#replaced');
                      audit.push(loc.hash, f.contentWindow.location.href.endsWith('#replaced'));
                    }} else {{
                      childNavDone = true;
                      audit.push('nav:' + f.contentWindow.location.pathname);
                    }}
                  }};
                </script>"#
            ),
            "/child-page?x=1" => r#"<!doctype html><p>child-1</p>
                <script>
                  var childHashes = [];
                  window.addEventListener('hashchange', e => childHashes.push(e.newURL.split('#')[1] || ''));
                </script>"#
                .to_owned(),
            "/child-next" => "<!doctype html><p>child-2</p>".to_owned(),
            "/scriptless-1" => "<!doctype html><p>scriptless-1</p>".to_owned(),
            "/scriptless-2" => "<!doctype html><p>scriptless-2</p>".to_owned(),
            "/cross-dest" => "<!doctype html><body>cross-dest</body>".to_owned(),
            _ => return response("204 No Content", "", ""),
        };
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", &html)
    });
    let mut p = Page::open(&base);
    p.tick();
    other_srv.join().unwrap();
    assert_eq!(
        p.eval("audit.join('|')"),
        "true|true|true|/child-page|?x=1|#init|true|true|true|true|false|false|true|false|false|TypeError,RangeError,TypeError,RangeError|#updated||#assigned|#replaced|true"
    );
    assert_eq!(p.eval("location.hash"), "");
    p.eval("var childHashSummary = ''; requestAnimationFrame(() => { childHashSummary = f.contentWindow.childHashes.join(','); });");
    p.tick();
    assert_eq!(p.eval("childHashSummary"), "updated,assigned,replaced");

    // HTML §7.7.4 cross-origin Location checks on `other.contentWindow.location`:
    // reads/component writes/reflection/javascript: throw SecurityError, proto is null,
    // while `replace('/cross-dest')` is permitted cross-origin and navigates the iframe!
    assert_eq!(
        p.eval(
            r#"(() => {
            const oloc = o.contentWindow.location;
            const errs = [];
            for (const fn of [
              () => oloc.href,
              () => oloc.hash,
              () => oloc.toString(),
              () => oloc.assign,
              () => oloc.reload,
              () => { oloc.hash = '#nope'; },
              () => Object.keys(oloc),
              () => Reflect.ownKeys(oloc),
              () => Object.getOwnPropertyDescriptor(oloc, 'href'),
              () => Object.defineProperty(oloc, 'x', { value: 1 }),
              () => { delete oloc.href; },
              () => Object.setPrototypeOf(oloc, {}),
              () => Object.preventExtensions(oloc),
              () => { oloc.href = 'javascript:1'; },
              () => oloc.replace('javascript:1'),
            ]) {
              try { fn(); errs.push('ok'); } catch (e) { errs.push(e.name); }
            }
            return errs.every(n => n === 'SecurityError') + '|' + (Object.getPrototypeOf(oloc) === null) + '|' + typeof oloc.replace;
            })()"#
        ),
        "true|true|function"
    );
    p.eval("o.contentWindow.location.replace('/cross-dest')");
    p.eval("s.contentWindow.location.href = '/scriptless-2'");

    // Navigate the child iframe via `contentWindow.location = '/child-next'` (parent stays at '/').
    p.eval("requestAnimationFrame(() => { f.contentWindow.location = '/child-next'; })");
    let start = Instant::now();
    while p.eval("childNavDone && otherNavDone && scriptlessNavDone") != "true" {
        p.app.tick(&mut p.win);
        p.app.render_and_present(&mut p.win);
        assert!(start.elapsed() < Duration::from_secs(6), "child location navigation stalled");
        std::thread::sleep(Duration::from_millis(2));
    }
    srv.join().unwrap();
    assert_eq!(p.eval("location.pathname"), "/");
    assert_eq!(p.eval("f.contentWindow.location.pathname"), "/child-next");
    assert_eq!(p.eval("audit[audit.length - 1]"), "nav:/child-next");
    assert_eq!(p.eval("o.contentWindow.location.pathname"), "/cross-dest");
    assert_eq!(p.eval("s.contentWindow.location.pathname"), "/scriptless-2");

    // Restricting the iframe to an opaque sandbox must immediately revoke retained `Location` reads/reflection.
    p.eval("f.setAttribute('sandbox', 'allow-scripts')");
    p.tick();
    assert_eq!(
        p.eval(
            r#"(() => {
            const errs = [];
            for (const fn of [
              () => savedLoc.href,
              () => { savedLoc.hash = '#nope'; },
              () => savedLoc.assign,
              () => savedLoc.reload,
              () => Object.keys(savedLoc),
              () => Object.getOwnPropertyDescriptor(savedLoc, 'href'),
              () => { savedLoc.href = 'javascript:1'; },
            ]) {
              try { fn(); errs.push('ok'); } catch (e) { errs.push(e.name); }
            }
            return errs.every(n => n === 'SecurityError') + '|' + (Object.getPrototypeOf(savedLoc) === null) + '|' + typeof savedLoc.replace;
            })()"#
        ),
        "true|true|function"
    );

    // Detaching an iframe synchronously (`remove()`) before `discover_frames()` must immediately
    // transition its retained `Location` to `Detached` (returning "" instead of stale `mirror.url`).
    assert_eq!(
        p.eval(
            r#"
            const oSaved = o.contentWindow.location;
            const before = oSaved.pathname;
            o.remove();
            before + '|' + oSaved.href
            "#
        ),
        "/cross-dest|"
    );
}

#[test]
fn sibling_same_origin_iframes_and_interactive_parent_click_respect_microtasks() {
    let (base, srv) = server(4, |req| {
        let html = match req.split_whitespace().nth(1).unwrap() {
            "/" => r#"<!doctype html><body style="margin:0">
            <button id="start" style="display:block;width:160px;height:48px">Start</button>
            <iframe id="frameA" src="/child-a" style="width:120px;height:60px"></iframe>
            <iframe id="frameB" src="/child-b" style="width:120px;height:60px"></iframe>
            <script>
              var aReady = false, aSteps = 0, bSaw = '', clickOk = false;
              function markA(steps) { aSteps = steps; aReady = true; }
              function reportB(val) { bSaw = val; }
              document.getElementById('start').addEventListener('click', () => {
                const a = document.getElementById('frameA').contentWindow;
                const b = document.getElementById('frameB').contentWindow;
                clickOk = typeof a.startChain === 'function' && typeof b.scheduleCheck === 'function';
                a.startChain();
                b.scheduleCheck();
              });
            </script></body>"#,
            "/child-a" => r#"<!doctype html><script>
              function busyWait(ms) {
                const end = performance.now() + ms;
                while (performance.now() < end) {}
              }
              function startChain() {
                let p = Promise.resolve();
                for (let i = 0; i < 10; i++) {
                  p = p.then(() => busyWait(2.5));
                }
                p.then(() => parent.markA(10));
              }
            </script>"#,
            "/child-b" => r#"<!doctype html><script>
              function scheduleCheck() {
                setTimeout(() => {
                  parent.reportB(parent.aReady + ':' + parent.aSteps);
                }, 0);
              }
            </script>"#,
            _ => return response("204 No Content", "", ""),
        };
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });
    let mut p = Page::open(&base);
    srv.join().unwrap();
    p.tick();

    // Perform a real interactive user click on the parent's #start button.
    let (x, y) = {
        let tab = p.app.cur_tab();
        let id = tab.doc().unwrap().get_element_by_id("start").unwrap();
        let rect = tab.layout.as_ref().unwrap().node_bounds[&id];
        let vp = p.app.chrome_layout.webpage_viewport;
        (vp.x + rect.x + 40., vp.y + rect.y + 20.)
    };
    let modifiers = Modifiers::default();
    for ev in [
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
        p.app.handle_event(ev, &mut p.win);
    }

    let start = Instant::now();
    while p.eval("bSaw").is_empty() {
        p.app.tick(&mut p.win);
        p.app.render_and_present(&mut p.win);
        assert!(start.elapsed() < Duration::from_secs(6), "sibling microtask test stalled");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(p.eval("clickOk + '|' + bSaw"), "true|true:10");
}

#[test]
fn content_window_location_resolves_relative_to_initiator_preserves_doc_on_fallback_fragment_and_reloads() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let page_hits = Arc::new(AtomicUsize::new(0));
    let scriptless_hits = Arc::new(AtomicUsize::new(0));
    let page_hits_srv = Arc::clone(&page_hits);
    let scriptless_hits_srv = Arc::clone(&scriptless_hits);
    // Requests: /app/index.html, /favicon.ico, /embedded/page.html (x2),
    // /embedded/scriptless.html (x2), /app/next-linked.html, /app/next-href.html,
    // /app/next-unlinked.html => 9 total.
    let (base, srv) = server(9, move |req| {
        let path = req.split_whitespace().nth(1).unwrap();
        let html = match path {
            "/app/index.html" => r#"<!doctype html><body>
              <iframe id="f" src="/embedded/page.html" onload="window.fLoads = (window.fLoads || 0) + 1"></iframe>
              <iframe id="s" sandbox="allow-same-origin" src="/embedded/scriptless.html" onload="window.sLoads = (window.sLoads || 0) + 1"></iframe>
              <script>window.fLoads = 0; window.sLoads = 0;</script>
            </body>"#,
            "/embedded/page.html" => {
                let n = page_hits_srv.fetch_add(1, Ordering::SeqCst) + 1;
                return response(
                    "200 OK",
                    "Content-Type: text/html; charset=utf-8\r\n",
                    &format!(
                        r#"<!doctype html><body style="margin:0">
                        <div style="height:600px"></div><div id="sec2">S2</div><div id="sec3">S3</div>
                        <script>
                          window.__gen = {n};
                          window.__events = [];
                          window.addEventListener('hashchange', e => {{
                            window.__events.push((e.oldURL.split('#')[1] || '') + '->' + (e.newURL.split('#')[1] || ''));
                          }});
                          window.snapshot = () => window.__gen + '|' + location.hash + '|' + window.__events.join(',');
                        </script></body>"#
                    ),
                );
            }
            "/embedded/scriptless.html" => {
                scriptless_hits_srv.fetch_add(1, Ordering::SeqCst);
                r#"<!doctype html><body style="margin:0"><div style="height:600px"></div><div id="sec">Sec</div></body>"#
            }
            "/app/next-linked.html" => "<!doctype html><p>linked</p>",
            "/app/next-href.html" => "<!doctype html><p>href</p>",
            "/app/next-unlinked.html" => "<!doctype html><p>unlinked</p>",
            _ => return response("204 No Content", "", ""),
        };
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut p = Page::open(&format!("{base}/app/index.html"));
    p.tick();
    assert_eq!(page_hits.load(Ordering::SeqCst), 1);
    assert_eq!(scriptless_hits.load(Ordering::SeqCst), 1);

    // 1. Unlinked fallback fragment updates (`p.eval` runs outside `with_children`)
    // must preserve the existing child document, JS state, and fire `hashchange`.
    assert_eq!(
        p.eval(
            r#"
            const f = document.getElementById('f');
            f.contentWindow.location.hash = '#sec2';
            const h1 = f.contentWindow.location.hash;
            f.contentWindow.location.replace('/embedded/page.html#sec3');
            const h2 = f.contentWindow.location.hash;
            const s = document.getElementById('s');
            s.contentWindow.location.hash = '#sec';
            [h1, h2, s.contentWindow.location.hash].join('|')
            "#
        ),
        "#sec2|#sec3|#sec"
    );
    p.tick();
    assert_eq!(
        page_hits.load(Ordering::SeqCst),
        1,
        "fallback fragment update must not reload scripted child"
    );
    assert_eq!(
        scriptless_hits.load(Ordering::SeqCst),
        1,
        "fallback fragment update must not reload scriptless child"
    );
    // Read child snapshot inside a linked `setTimeout` callback (`with_children`).
    p.eval(
        r#"
        window.__snap = '';
        setTimeout(() => { window.__snap = document.getElementById('f').contentWindow.snapshot(); }, 0);
        "#,
    );
    let start = Instant::now();
    while p.eval("window.__snap").is_empty() {
        p.app.tick(&mut p.win);
        assert!(start.elapsed() < Duration::from_secs(4));
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(p.eval("window.__snap"), "1|#sec3|->sec2,sec2->sec3");

    // 2. `location.reload()` must schedule a real reload for both scriptless
    // `sandbox="allow-same-origin"` frames and unlinked scripted frames.
    p.eval("document.getElementById('s').contentWindow.location.reload();");
    p.eval("document.getElementById('f').contentWindow.location.reload();");
    let start = Instant::now();
    while p.eval("String(window.sLoads) + ':' + String(window.fLoads)") != "2:2" {
        p.app.tick(&mut p.win);
        assert!(
            start.elapsed() < Duration::from_secs(6),
            "reload stalled: {}",
            p.eval("String(window.sLoads) + ':' + String(window.fLoads)")
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(scriptless_hits.load(Ordering::SeqCst), 2);
    assert_eq!(page_hits.load(Ordering::SeqCst), 2);

    // 3. Relative URL navigation on `contentWindow.location` must resolve against
    // the initiating document (`/app/index.html`), both inside `with_children`
    // and outside `with_children`.
    p.eval("setTimeout(() => { document.getElementById('f').contentWindow.location = 'next-linked.html'; }, 0);");
    let start = Instant::now();
    while p.eval("String(window.fLoads)") != "3" {
        p.app.tick(&mut p.win);
        assert!(start.elapsed() < Duration::from_secs(6), "linked relative nav stalled");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        p.eval("document.getElementById('f').contentWindow.location.pathname"),
        "/app/next-linked.html"
    );
    p.eval("setTimeout(() => { document.getElementById('f').contentWindow.location.href = 'next-href.html'; }, 0);");
    let start = Instant::now();
    while p.eval("String(window.fLoads)") != "4" {
        p.app.tick(&mut p.win);
        assert!(start.elapsed() < Duration::from_secs(6), "linked href relative nav stalled");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        p.eval("document.getElementById('f').contentWindow.location.pathname"),
        "/app/next-href.html"
    );
    p.eval("document.getElementById('f').contentWindow.location.replace('next-unlinked.html');");
    let start = Instant::now();
    while p.eval("String(window.fLoads)") != "5" {
        p.app.tick(&mut p.win);
        assert!(start.elapsed() < Duration::from_secs(6), "unlinked replace relative nav stalled");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        p.eval("document.getElementById('f').contentWindow.location.pathname"),
        "/app/next-unlinked.html"
    );
    srv.join().unwrap();
}

#[test]
fn child_timer_parent_promise_runs_with_children_linked_before_child_next_timer() {
    let (base, srv) = server(3, |req| {
        let html = match req.split_whitespace().nth(1).unwrap() {
            "/" => r#"<!doctype html><body>
              <iframe id="f" src="/child"></iframe>
              <script>
                var log = [];
                var savedChildPing = null;
                function onChildTick() {
                  Promise.resolve().then(() => {
                    try {
                      log.push('micro:' + savedChildPing('ok'));
                    } catch (e) {
                      log.push('err:' + e.name);
                    }
                  });
                }
                function onChildSecondTimer() {
                  log.push('timer2');
                }
                window.addEventListener('load', () => {
                  const cw = document.getElementById('f').contentWindow;
                  savedChildPing = cw.ping;
                  cw.scheduleBoth();
                });
              </script></body>"#,
            "/child" => r#"<!doctype html><script>
              function ping(v) { return 'pong:' + v; }
              function scheduleBoth() {
                setTimeout(() => parent.onChildTick(), 0);
                setTimeout(() => parent.onChildSecondTimer(), 0);
              }
            </script>"#,
            _ => return response("204 No Content", "", ""),
        };
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut p = Page::open(&base);
    srv.join().unwrap();
    let start = Instant::now();
    while p.eval("String(log.length)") != "2" {
        p.app.tick(&mut p.win);
        assert!(
            start.elapsed() < Duration::from_secs(6),
            "child-to-parent linked microtask test stalled: {}",
            p.eval("log.join('|')")
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(p.eval("log.join('|')"), "micro:pong:ok|timer2");
}
