//! Integration tests for spec-compliant isolated same-origin browsing contexts
//! and ECMAScript Realms on blank and `srcdoc` `<iframe>` elements.
mod common;
use common::{response, server};
use ferrum_browser::app::BrowserApp;
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, Url};
use ferrum_platform::{Key, Modifiers, MouseButton, PlatformWindow, WindowConfig, WindowEvent};
use std::time::{Duration, Instant};

fn runtime(html: &str) -> JsRuntime {
    let mut rt = JsRuntime::new(
        parse_html(html),
        Url::parse("https://example.test/page.html").unwrap(),
        HttpClient::new(),
    );
    rt.connect_initial_blank_iframes();
    rt
}

fn eval(rt: &mut JsRuntime, src: &str) -> String {
    let v = rt.eval_script(src).unwrap_or_else(|e| panic!("JS error: {e}\nSource:\n{src}"));
    rt.val_to_string(&v)
}

fn tick_rt(rt: &mut JsRuntime, steps: usize) {
    for _ in 0..steps {
        rt.tick_timers_and_raf();
    }
}

struct Page {
    app: BrowserApp,
    win: PlatformWindow,
}

impl Page {
    fn open(url: &str) -> Self {
        let mut p = Self {
            app: BrowserApp::new_isolated(800, 600, Some(url)),
            win: PlatformWindow::new_headless(WindowConfig {
                width: 800,
                height: 600,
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
        let v = rt.eval_script(src).unwrap_or_else(|e| panic!("JS error: {e}"));
        rt.val_to_string(&v)
    }
    fn frame_point(&self, id: &str, dx: f32, dy: f32) -> (f32, f32) {
        let tab = self.app.cur_tab();
        let nid = tab.doc().unwrap().get_element_by_id(id).unwrap();
        let rect = tab.layout.as_ref().unwrap().node_bounds[&nid];
        let vp = self.app.chrome_layout.webpage_viewport;
        (vp.x + rect.x + dx, vp.y + rect.y + dy)
    }
    fn frame_pixel(&self, id: &str, dx: f32, dy: f32) -> u32 {
        let (x, y) = self.frame_point(id, dx, dy);
        self.app.painter.pixels[(y as usize) * (self.app.painter.width as usize) + (x as usize)]
            & 0xffffff
    }
    fn click_at(&mut self, x: f32, y: f32) {
        let modifiers = Modifiers::default();
        let button = MouseButton::Left;
        for e in [
            WindowEvent::MouseMove { x, y, modifiers },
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
        ] {
            self.app.handle_event(e, &mut self.win);
        }
        self.tick();
    }
    fn type_char(&mut self, ch: char) {
        let modifiers = Modifiers::default();
        let upper = ch.to_ascii_uppercase();
        let code = format!("Key{upper}");
        let key_code = upper as u32;
        for e in [
            WindowEvent::KeyDown {
                key: Key::Char(ch),
                code: code.clone(),
                key_code,
                repeat: false,
                modifiers,
            },
            WindowEvent::CharInput(ch),
            WindowEvent::KeyUp {
                key: Key::Char(ch),
                code,
                key_code,
                modifiers,
            },
        ] {
            self.app.handle_event(e, &mut self.win);
        }
    }
    fn press_key(&mut self, key: Key, code: &str, key_code: u32) {
        let modifiers = Modifiers::default();
        for e in [
            WindowEvent::KeyDown {
                key,
                code: code.to_owned(),
                key_code,
                repeat: false,
                modifiers,
            },
            WindowEvent::KeyUp {
                key,
                code: code.to_owned(),
                key_code,
                modifiers,
            },
        ] {
            self.app.handle_event(e, &mut self.win);
        }
    }
    fn wheel_at(&mut self, x: f32, y: f32, dx: f32, dy: f32) {
        let vp = self.app.chrome_layout.webpage_viewport;
        self.app.cur_tab_mut().scroll_at(vp, x, y, dx, dy);
        self.tick();
    }
}

#[test]
fn dynamic_and_parser_blank_iframes_expose_independent_realms_and_window_links() {
    let mut rt = runtime(
        r#"<!doctype html><body>
            <iframe id="p_none"></iframe>
            <iframe id="p_empty" src=""></iframe>
            <iframe id="p_blank" src="about:blank"></iframe>
        </body>"#,
    );

    let res = eval(
        &mut rt,
        r#"
        const out = [];
        // Disconnected iframe has null browsing context.
        const detached = document.createElement('iframe');
        out.push(detached.contentWindow === null, detached.contentDocument === null);

        // Initial parser-inserted iframes are reflected synchronously in window.frames / length.
        out.push(window.length === 3, window.frames === window, window.frames.length === 3);

        // Dynamically append 3 variants: no src, src="", src="about:blank".
        const dNone = document.createElement('iframe');
        const dEmpty = document.createElement('iframe');
        dEmpty.setAttribute('src', '');
        const dBlank = document.createElement('iframe');
        dBlank.src = 'about:blank';
        document.body.appendChild(dNone);
        document.body.appendChild(dEmpty);
        document.body.appendChild(dBlank);

        out.push(window.length === 6);

        const all = [
            document.getElementById('p_none'),
            document.getElementById('p_empty'),
            document.getElementById('p_blank'),
            dNone,
            dEmpty,
            dBlank,
        ];

        const ctors = [
            'Object', 'Array', 'Function', 'Error', 'TypeError', 'Promise',
            'RegExp', 'Date', 'Map', 'Set', 'Uint8Array', 'Blob', 'Response',
            'Event', 'DOMException', 'Node', 'Element', 'Document', 'Window',
        ];

        let allIsolated = true;
        for (let i = 0; i < all.length; i++) {
            const f = all[i];
            const w = f.contentWindow;
            const d = f.contentDocument;
            if (!w || !d) allIsolated = false;
            if (w === window || d === document) allIsolated = false;
            if (w.window !== w || w.self !== w || w.globalThis !== w || w.frames !== w) allIsolated = false;
            if (w.document !== d || d.defaultView !== w) allIsolated = false;
            if (w.parent !== window || w.top !== window.top || w.frameElement !== f) allIsolated = false;
            if (window.frames[i] !== w || window[i] !== w) allIsolated = false;
            if (w.closed !== false) allIsolated = false;
            if (w.location === window.location || w.location.href !== 'about:blank') allIsolated = false;
            if (d.URL !== 'about:blank' || d.documentURI !== 'about:blank') allIsolated = false;
            if (w.navigator === window.navigator || w.performance === window.performance) allIsolated = false;
            if (w.screen.orientation === window.screen.orientation) allIsolated = false;
            if (typeof window.screen.orientation.type !== 'string' || typeof w.screen.orientation.type !== 'string') allIsolated = false;
            for (const name of ctors) {
                if (typeof w[name] !== 'function' || w[name] === window[name]) {
                    allIsolated = false;
                }
            }
            // Sibling iframes also have distinct realms from each other.
            if (i > 0 && w.Object === all[i - 1].contentWindow.Object) {
                allIsolated = false;
            }
        }
        out.push(allIsolated);
        out.join('|');
        "#,
    );
    assert_eq!(res, "true|true|true|true|true|true|true");
    assert_eq!(rt.active_child_realm_count(), 6);
}

#[test]
fn browser_created_collections_keep_the_child_realms_prototypes() {
    let mut rt = runtime("<!doctype html><iframe id=f></iframe>");
    assert_eq!(eval(&mut rt, r#"
        const child = document.getElementById('f').contentWindow;
        const cols = child.eval(`(() => {
            const U = URL, P = URLSearchParams, F = FormData, H = Headers;
            window.URLSearchParams = function Replacement(){};
            window.URL = function Replacement(){};
            window.FormData = undefined;
            window.Headers = undefined;
            const address = new U('https://example.org/?x=1&x=2');
            const form = new F();
            form.append('a', 'b');
            const headers = new H([['x-test', 'yes']]);
            const params = new P('n=3');
            return [address, address.searchParams, params, form, headers,
                    U.prototype, P.prototype, F.prototype, H.prototype];
        })()`);
        [0,1,2,3,4].every((i)=>Object.getPrototypeOf(cols[i])===cols[[5,6,6,7,8][i]])
            && cols[6]!==URLSearchParams.prototype && cols[0] instanceof child.Object
    "#),"true");
    rt.collect_garbage();
    assert_eq!(eval(&mut rt, r#"
        const entries = [];
        for (const list of cols.slice(1,5)) {
            list.forEach((v,k,owner)=>entries.push((list===owner ? k : 'bad')+'='+v));
        }
        cols[1].append('y', '3');
        entries.join(',') + '|' + cols[0].search
    "#), "x=1,x=2,n=3,a=b,x-test=yes|?x=1&x=2&y=3");
}

#[test]
fn eval_function_script_and_dom_objects_preserve_child_realm_prototypes() {
    let mut rt = runtime("<!doctype html><body></body>");
    let res = eval(
        &mut rt,
        r#"
        const f = document.createElement('iframe');
        document.body.appendChild(f);
        const w = f.contentWindow;
        const d = f.contentDocument;

        // 1. iframe.contentWindow.eval(...) runs in child realm.
        const evalArr = w.eval('[1, 2, 3]');
        const evalObj = w.eval('({ a: 1 })');
        let evalErr = null;
        try { w.eval('throw new TypeError("boom")'); } catch (e) { evalErr = e; }

        // Indirect eval reference stored in parent still executes in child realm.
        const foreignEval = w.eval;
        const indirectArr = foreignEval('[4, 5]');

        // 2. new iframe.contentWindow.Function(...) executes in child realm.
        const childFn = new w.Function('x', 'return [x, { ok: true }];');
        const [fnArr, fnObj] = [childFn(7), childFn(7)[1]];

        // 3. <script> appended into iframe.contentDocument.body runs in child realm.
        const s = d.createElement('script');
        s.textContent = 'var fromScript = [10, 20]; window.scriptErr = new Error("child");';
        d.body.appendChild(s);

        // 4. DOM nodes created by iframe.contentDocument inherit child DOM prototypes.
        const div = d.createElement('div');
        d.body.appendChild(div);

        // 5. Parent global is completely untouched by child var declarations.
        const checks = [
            evalArr instanceof w.Array,
            !(evalArr instanceof window.Array),
            Array.isArray(evalArr),
            evalObj instanceof w.Object,
            !(evalObj instanceof window.Object),
            evalErr instanceof w.TypeError,
            !(evalErr instanceof window.TypeError),
            indirectArr instanceof w.Array,
            !(indirectArr instanceof window.Array),
            childFn instanceof w.Function,
            !(childFn instanceof window.Function),
            fnArr instanceof w.Array,
            !(fnArr instanceof window.Array),
            fnObj instanceof w.Object,
            !(fnObj instanceof window.Object),
            w.fromScript instanceof w.Array,
            !(w.fromScript instanceof window.Array),
            w.fromScript[0] === 10 && w.fromScript[1] === 20,
            w.scriptErr instanceof w.Error,
            !(w.scriptErr instanceof window.Error),
            typeof window.fromScript === 'undefined',
            div instanceof w.HTMLDivElement,
            !(div instanceof window.HTMLDivElement),
            div.ownerDocument === d,
            d instanceof w.Document,
            !(d instanceof window.Document),
        ];
        checks.every(Boolean) + ':' + checks.length;
        "#,
    );
    assert_eq!(res, "true:26");
}

#[test]
fn response_bytes_blob_and_srcdoc_realm_semantics() {
    let mut rt = runtime("<!doctype html><body></body>");
    eval(
        &mut rt,
        r#"
        window.__done = false;
        window.__result = '';
        (async () => {
            const iframe = document.createElement('iframe');
            document.body.appendChild(iframe);
            iframe.srcdoc = '<!doctype html><script>window.tag = [42];</script>';
            await new Promise(resolve => { iframe.onload = resolve; });

            const other = iframe.contentWindow;
            const bytes = await window.Response.prototype.bytes.call(new other.Response('hello'));
            const buf = await window.Response.prototype.arrayBuffer.call(new other.Response('hi'));
            const blob = await window.Response.prototype.blob.call(new other.Response('yo'));
            const blobBytes = await window.Blob.prototype.bytes.call(new other.Blob(['ok']));
            const cloned = window.Response.prototype.clone.call(new other.Response('cl'));

            const checks = [
                other.location.href === 'about:srcdoc',
                other.tag instanceof other.Array && !(other.tag instanceof Array),
                other.tag[0] === 42,
                bytes instanceof other.Uint8Array,
                !(bytes instanceof Uint8Array),
                bytes.length === 5,
                buf instanceof other.ArrayBuffer,
                !(buf instanceof ArrayBuffer),
                blob instanceof other.Blob,
                !(blob instanceof Blob),
                blobBytes instanceof other.Uint8Array,
                !(blobBytes instanceof Uint8Array),
                cloned instanceof other.Response,
                !(cloned instanceof Response),
            ];
            window.__result = checks.every(Boolean) + ':' + checks.length;
            window.__done = true;
        })();
        "#,
    );
    tick_rt(&mut rt, 10);
    assert_eq!(eval(&mut rt, "window.__done + '|' + window.__result"), "true|true:14");
}

#[test]
fn document_open_write_close_and_post_message_preserve_realm_isolation() {
    let mut rt = runtime("<!doctype html><body></body>");
    eval(
        &mut rt,
        r#"
        window.__log = [];
        window.addEventListener('message', e => {
            window.__log.push(
                'parent:' + e.data.reply +
                ':' + (e.source === window.__f.contentWindow) +
                ':' + (e.origin === window.origin) +
                ':' + (e.data instanceof Object) +
                ':' + !(e.data instanceof window.__f.contentWindow.Object)
            );
        });

        const f = document.createElement('iframe');
        window.__f = f;
        document.body.appendChild(f);
        const w = f.contentWindow;
        const d = f.contentDocument;

        d.open();
        d.write('<!doctype html><body><p id="msg">written</p><script>');
        d.write('window.writtenArr = [1, 2];');
        d.write('window.addEventListener("message", e => {');
        d.write('  window.__childSaw = (e.source === parent) + ":" + (e.data instanceof Object) + ":" + !(e.data instanceof parent.Object) + ":" + e.data.q;');
        d.write('  parent.postMessage({ reply: e.data.q + "!" }, "*");');
        d.write('});');
        d.write('</script></body>');
        d.close();

        window.__sync = [
            f.contentWindow === w,
            d.getElementById('msg').textContent === 'written',
            d.getElementById('msg') instanceof w.HTMLParagraphElement,
            w.writtenArr instanceof w.Array,
            !(w.writtenArr instanceof window.Array),
        ].join('|');

        // Wrong targetOrigin must be dropped; matching origin delivered.
        w.postMessage({ q: 'wrong' }, 'https://wrong.test');
        w.postMessage({ q: 'ping' }, window.origin);
        "#,
    );
    tick_rt(&mut rt, 10);
    assert_eq!(eval(&mut rt, "window.__sync"), "true|true|true|true|true");
    assert_eq!(
        eval(&mut rt, "window.__f.contentWindow.__childSaw"),
        "true:true:true:ping"
    );
    assert_eq!(
        eval(&mut rt, "window.__log.join(',')"),
        "parent:ping!:true:true:true:true"
    );
}

#[test]
fn removing_iframes_tears_down_browsing_context_and_gc_reclaims_realms_without_leaks() {
    let mut rt = runtime("<!doctype html><body></body>");
    let res = eval(
        &mut rt,
        r#"
        window.__timerFired = false;
        (() => {
            const f = document.createElement('iframe');
            document.body.appendChild(f);
            const oldWin = f.contentWindow;
            const oldDoc = f.contentDocument;
            oldWin.setTimeout(() => { window.__timerFired = true; }, 0);
            const retainedFn = oldWin.eval('() => [99]');
            const retainedResp = new oldWin.Response('kept');

            f.remove();
            const afterRemove = [
                f.contentWindow === null,
                f.contentDocument === null,
                oldWin.closed === true,
                oldDoc.defaultView === null,
                window.length === 0,
            ].every(Boolean);

            // Re-inserting creates a fresh browsing context.
            document.body.appendChild(f);
            const newWin = f.contentWindow;
            const fresh = newWin !== null && newWin !== oldWin && newWin.closed === false && window.length === 1;
            f.remove();

            window.__retained = { fn: retainedFn, resp: retainedResp };
            return afterRemove + '|' + fresh;
        })();
        "#,
    );
    assert_eq!(res, "true|true");
    tick_rt(&mut rt, 5);
    assert_eq!(eval(&mut rt, "window.__timerFired"), "false");

    // GC while parent still retains objects from the first detached realm must keep
    // that realm alive safely, while reclaiming the second unreferenced detached realm.
    rt.collect_garbage();
    assert_eq!(rt.active_child_realm_count(), 0);
    assert_eq!(rt.live_realm_count(), 2); // main (0) + retained detached realm

    // Retained cross-realm function still executes safely in its detached realm.
    let kept_ok = eval(
        &mut rt,
        r#"
        (() => {
            const a = window.__retained.fn();
            return Array.isArray(a) && !(a instanceof Array) && a[0] === 99;
        })();
        "#,
    );
    assert_eq!(kept_ok, "true");

    // Dropping the retained references and creating/removing 40 transient iframes
    // must reclaim ALL detached realms back down to 1 (main realm only).
    eval(
        &mut rt,
        r#"
        window.__retained = null;
        for (let i = 0; i < 40; i++) {
            const tmp = document.createElement('iframe');
            document.body.appendChild(tmp);
            tmp.contentWindow.eval('var x = [1, 2, 3];');
            tmp.remove();
        }
        "#,
    );
    rt.collect_garbage();
    assert_eq!(rt.active_child_realm_count(), 0);
    assert_eq!(rt.live_realm_count(), 1, "all detached unreferenced realms must be GC-reclaimed");
}

#[test]
fn nested_iframe_depth_cap_and_sandbox_sop_isolation_are_enforced() {
    let mut rt = runtime("<!doctype html><body></body>");
    let res = eval(
        &mut rt,
        r#"
        // 1. Nested blank iframes work cleanly up to MAX_REALM_DEPTH and cap safely beyond it.
        let doc = document;
        let win = window;
        let depth = 0;
        let parentLinksOk = true;
        for (let i = 0; i < 16; i++) {
            const f = doc.createElement('iframe');
            doc.body.appendChild(f);
            if (f.contentWindow === null) {
                if (f.contentDocument !== null) parentLinksOk = false;
                break;
            }
            if (f.contentWindow.parent !== win || f.contentWindow.top !== window) {
                parentLinksOk = false;
            }
            if (f.contentWindow.Object === win.Object) {
                parentLinksOk = false;
            }
            depth++;
            win = f.contentWindow;
            doc = f.contentDocument;
        }
        // Clean up nested tree.
        document.body.innerHTML = '';

        // 2. Opaque sandboxed iframe has NO same-origin realm or contentDocument.
        const sb = document.createElement('iframe');
        sb.setAttribute('sandbox', 'allow-scripts');
        document.body.appendChild(sb);
        const sbIsolated = sb.contentDocument === null && (() => {
            try { void sb.contentWindow.document; return false; } catch (e) { return e.name === 'SecurityError'; }
        })();

        // 3. sandbox="allow-same-origin" (without allow-scripts) blocks script execution.
        const noJs = document.createElement('iframe');
        noJs.setAttribute('sandbox', 'allow-same-origin');
        document.body.appendChild(noJs);
        const sc = noJs.contentDocument.createElement('script');
        sc.textContent = 'window.__pwned = true;';
        noJs.contentDocument.body.appendChild(sc);
        noJs.contentDocument.open();
        noJs.contentDocument.write('<script>window.__pwned2 = true;</script><p>ok</p>');
        noJs.contentDocument.close();
        const noJsBlocked = !noJs.contentWindow.__pwned && !noJs.contentWindow.__pwned2;

        // 4. Cross-origin iframe has null contentDocument and no access to document.
        const xo = document.createElement('iframe');
        xo.src = 'https://other.example/secret';
        document.body.appendChild(xo);
        const xoIsolated = xo.contentDocument === null && (() => {
            try { void xo.contentWindow.document; return false; } catch (e) { return e.name === 'SecurityError'; }
        })();

        // 5. Downgrading a blank iframe to opaque sandbox tears down its in-heap realm.
        const downgrade = document.createElement('iframe');
        document.body.appendChild(downgrade);
        const beforeWin = downgrade.contentWindow;
        downgrade.setAttribute('sandbox', '');
        const downgraded = beforeWin.closed === true && downgrade.contentDocument === null;

        [depth === 8, parentLinksOk, sbIsolated, noJsBlocked, xoIsolated, downgraded].join('|');
        "#,
    );
    assert_eq!(res, "true|true|true|true|true|true");
}

#[test]
fn tab_blank_iframe_realms_and_document_write_visual_rendering_work_end_to_end() {
    let (other, other_srv) = server(1, |_| {
        response(
            "200 OK",
            "Content-Type: text/html\r\n",
            "<!doctype html><script>var secret = 1;</script><p>cross</p>",
        )
    });
    let (base, root_srv) = server(2, move |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = format!(
            r#"<!doctype html><body style="margin:0">
            <iframe id="blank" style="display:block;width:160px;height:120px;border:0"></iframe>
            <iframe id="xo" src="{other}/child" style="display:none"></iframe>
            <script>
              const f = document.getElementById('blank');
              window.__initOk = (
                f.contentWindow !== window &&
                f.contentWindow.Object !== window.Object &&
                f.contentWindow.Array !== window.Array &&
                f.contentWindow.frameElement === f &&
                f.contentDocument.defaultView === f.contentWindow
              );
              f.contentDocument.open();
              f.contentDocument.write('<!doctype html><body style="margin:0;background:#22aa55"><script>window.childArr = [1, 2];<\/script></body>');
              f.contentDocument.close();
              window.__writeOk = (
                f.contentWindow.childArr instanceof f.contentWindow.Array &&
                !(f.contentWindow.childArr instanceof window.Array)
              );
            </script></body>"#
        );
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", &html)
    });

    let mut page = Page::open(&base);
    root_srv.join().unwrap();
    other_srv.join().unwrap();

    assert_eq!(page.eval("window.__initOk + '|' + window.__writeOk"), "true|true");
    // Cross-origin sibling remains strictly isolated.
    assert_eq!(
        page.eval("const x = document.getElementById('xo'); x.contentDocument === null && (()=>{try{void x.contentWindow.document;return false}catch(e){return e.name==='SecurityError'}})()"),
        "true"
    );

    // Visual mirror surface must paint the written background (#22aa55) inside the iframe.
    let tab = page.app.cur_tab();
    let id = tab.doc().unwrap().get_element_by_id("blank").unwrap();
    let rect = tab.layout.as_ref().unwrap().node_bounds[&id];
    let vp = page.app.chrome_layout.webpage_viewport;
    let x = (vp.x + rect.x + 50.0) as usize;
    let y = (vp.y + rect.y + 50.0) as usize;
    let pixel = page.app.painter.pixels[y * (page.app.painter.width as usize) + x] & 0xffffff;
    assert_eq!(pixel, 0x22aa55, "written blank iframe must render visually via scriptless mirror");

    // Dynamic srcdoc + Response.prototype.bytes.call works in a full BrowserApp Tab too.
    page.eval(
        r#"
        window.__wptDone = false;
        window.__wptPass = false;
        (async () => {
            const fr = document.createElement('iframe');
            document.body.appendChild(fr);
            fr.srcdoc = '<!doctype html>';
            await new Promise(resolve => { fr.onload = resolve; });
            const otherRealm = fr.contentWindow;
            const ab = await window.Response.prototype.bytes.call(new otherRealm.Response(''));
            window.__wptPass = (ab instanceof otherRealm.Uint8Array) && !(ab instanceof Uint8Array);
            window.__wptDone = true;
        })();
        "#,
    );
    page.tick();
    assert_eq!(page.eval("window.__wptDone + '|' + window.__wptPass"), "true|true");
}

#[test]
fn visual_mirror_reflects_script_mutations_and_subsequent_dom_updates() {
    let (base, root_srv) = server(1, move |_| {
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="blank" style="display:block;width:160px;height:120px;border:0"></iframe>
            <script>
              const f = document.getElementById('blank');
              f.contentDocument.open();
              f.contentDocument.write('<!doctype html><body style="margin:0;background:#112233"><script>document.body.style.background = "#22cc66";<\/script></body>');
              f.contentDocument.close();
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    root_srv.join().unwrap();

    let sample_iframe_pixel = |page: &Page| -> u32 {
        let tab = page.app.cur_tab();
        let id = tab.doc().unwrap().get_element_by_id("blank").unwrap();
        let rect = tab.layout.as_ref().unwrap().node_bounds[&id];
        let vp = page.app.chrome_layout.webpage_viewport;
        let x = (vp.x + rect.x + 50.0) as usize;
        let y = (vp.y + rect.y + 50.0) as usize;
        page.app.painter.pixels[y * (page.app.painter.width as usize) + x] & 0xffffff
    };

    // Script-generated DOM change during document.write() must be painted (#22cc66, not #112233).
    assert_eq!(
        sample_iframe_pixel(&page),
        0x22cc66,
        "inline script background update inside document.write must render in visual mirror"
    );

    // Subsequent DOM/style mutation after load must also synchronize into the visual mirror.
    page.eval(r##"document.getElementById('blank').contentDocument.body.style.background = '#dd3344';"##);
    page.tick();
    assert_eq!(
        sample_iframe_pixel(&page),
        0xdd3344,
        "subsequent DOM mutation to in-heap contentDocument must update visual mirror surface"
    );

    // Dynamic srcdoc inline script DOM mutation must also render live.
    page.eval(
        r##"
        (() => {
            const f = document.getElementById('blank');
            f.srcdoc = '<!doctype html><body style="margin:0;background:#000000"><script>document.body.style.background = "#3366ee";<\/script></body>';
        })();
        "##,
    );
    page.tick();
    assert_eq!(
        sample_iframe_pixel(&page),
        0x3366ee,
        "dynamic srcdoc inline script DOM mutation must render in visual mirror"
    );
}

#[test]
fn child_location_navigation_handoff_reload_hash_and_errors() {
    let (other, other_srv) = server(1, |_| {
        response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            "<!doctype html><p>cross-origin-dest</p>",
        )
    });
    let (base, root_srv) = server(3, move |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        if req.starts_with("GET /dest ") {
            return response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                "<!doctype html><p id=\"d\">loaded-from-assign</p><script>window.fromAssign = 'yes';</script>",
            );
        }
        let html = format!(
            r#"<!doctype html><body>
            <iframe id="f1"></iframe>
            <iframe id="f2"></iframe>
            <iframe id="f3"></iframe>
            <script>
              window.__otherOrigin = "{other}/x";
            </script></body>"#
        );
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", &html)
    });

    let mut page = Page::open(&base);

    // 1. Fragment navigation + hashchange + invalid URL SyntaxError on blank iframe.
    page.eval(
        r#"
        (() => {
            const f3 = document.getElementById('f3');
            window.__hashLog = [];
            f3.contentWindow.addEventListener('hashchange', e => {
                window.__hashLog.push(e.oldURL + '->' + e.newURL);
            });
            f3.contentWindow.location.assign('#part1');
            f3.contentWindow.location.hash = 'part2';
            try {
                f3.contentWindow.location.assign('http://[::invalid');
                window.__badUrlErr = 'none';
            } catch (e) {
                window.__badUrlErr = e.name;
            }
            window.__f3Href = f3.contentWindow.location.href;
            window.__f3Hash = f3.contentWindow.location.hash;
            window.__syncHashCount = window.__hashLog.length;
        })();
        "#,
    );
    assert_eq!(
        page.eval("window.__f3Href + '|' + window.__f3Hash + '|' + window.__badUrlErr + '|' + window.__syncHashCount"),
        "about:blank#part2|#part2|SyntaxError|0",
        "location.assign/hash must update Location synchronously while queuing hashchange for a later task"
    );
    page.tick();
    assert_eq!(
        page.eval("window.__hashLog.join(',')"),
        "about:blank->about:blank#part1,about:blank#part1->about:blank#part2"
    );

    // 2. location.reload() on srcdoc replaces realm and re-runs inline script.
    page.eval(
        r#"
        (() => {
            window.__reloads = 0;
            const f3 = document.getElementById('f3');
            f3.srcdoc = '<!doctype html><script>parent.__reloads++; window.marker = parent.__reloads;<\/script>';
        })();
        "#,
    );
    page.tick();
    page.eval(
        r#"
        (() => {
            const f3 = document.getElementById('f3');
            window.__beforeReloadWin = f3.contentWindow;
            window.__beforeReloadMarker = f3.contentWindow.marker;
            f3.contentWindow.location.reload();
        })();
        "#,
    );
    page.tick();
    assert_eq!(
        page.eval(
            r#"
            (() => {
                const f3 = document.getElementById('f3');
                return [
                    window.__beforeReloadMarker,
                    window.__reloads,
                    f3.contentWindow !== window.__beforeReloadWin,
                    window.__beforeReloadWin.closed,
                    f3.contentWindow.marker
                ].join('|');
            })()
            "#
        ),
        "1|2|true|true|2"
    );

    // 3. location.assign(sameOriginUrl) hands off to Tab and actually loads /dest without mutating src attr.
    page.eval(
        r#"
        (() => {
            window.__f1Result = '';
            const f1 = document.getElementById('f1');
            f1.addEventListener('load', () => {
                window.__f1Result = [
                    true,
                    f1.getAttribute('src') === null,
                    f1.contentDocument && f1.contentDocument.getElementById('d') && f1.contentDocument.getElementById('d').textContent,
                    f1.contentWindow && f1.contentWindow.fromAssign
                ].join('|');
            });
            f1.contentWindow.location.assign('/dest');
        })();
        "#,
    );
    page.tick();
    assert_eq!(
        page.eval("window.__f1Result"),
        "true|true|loaded-from-assign|yes"
    );

    // 4. location.replace(crossOriginUrl) hands off and enforces SOP.
    page.eval(
        r#"
        (() => {
            const f2 = document.getElementById('f2');
            f2.contentWindow.location.replace(window.__otherOrigin);
        })();
        "#,
    );
    page.tick();
    assert_eq!(
        page.eval(
            r#"
            (() => {
                const f2 = document.getElementById('f2');
                const docBlocked = (() => {
                    try { void f2.contentWindow.document; return false; } catch (e) { return e.name === 'SecurityError'; }
                })();
                return (f2.contentDocument === null) + '|' + docBlocked;
            })()
            "#
        ),
        "true|true"
    );

    root_srv.join().unwrap();
    other_srv.join().unwrap();
}

#[test]
fn removing_srcdoc_resets_to_fresh_blank_realm_and_cancels_timers() {
    let mut rt = runtime("<!doctype html><body></body>");
    rt.eval_script(
        r#"
        window.loadCount = 0;
        window.timerTicks = 0;
        const f = document.createElement('iframe');
        document.body.appendChild(f);
        f.srcdoc = '<!doctype html><p id="old">legacy</p><script>window.oldGlobal = 123; setInterval(() => { parent.timerTicks++; }, 0);<\/script>';
        f.addEventListener('load', () => { window.loadCount++; });
        window.__f = f;
        "#,
    )
    .unwrap();
    tick_rt(&mut rt, 8);

    rt.eval_script(
        r#"
        window.__oldWin = window.__f.contentWindow;
        window.__oldDoc = window.__f.contentDocument;
        window.__beforeUrl = window.__oldWin.location.href;
        window.__beforeGlobal = window.__oldWin.oldGlobal;
        window.__f.removeAttribute('srcdoc');
        "#,
    )
    .unwrap();
    tick_rt(&mut rt, 8);
    let ticks_after_reset = eval(&mut rt, "window.timerTicks");
    tick_rt(&mut rt, 8);

    let res = eval(
        &mut rt,
        r#"
        (() => {
            const f = window.__f;
            const w = f.contentWindow;
            const d = f.contentDocument;
            return [
                window.__beforeUrl,
                window.__beforeGlobal,
                window.loadCount >= 2,
                w !== window.__oldWin,
                d !== window.__oldDoc,
                window.__oldWin.closed,
                window.__oldDoc.defaultView === null,
                w.oldGlobal === undefined,
                w.location.href,
                d.URL,
                d.getElementById('old') === null,
                d.body.textContent
            ].join('|');
        })()
        "#,
    );
    assert_eq!(
        res,
        "about:srcdoc|123|true|true|true|true|true|true|about:blank|about:blank|true|"
    );
    assert_eq!(
        eval(&mut rt, "window.timerTicks"),
        ticks_after_reset,
        "timers from the discarded srcdoc realm must stop firing after srcdoc removal"
    );
}

#[test]
fn child_history_is_isolated_from_parent_and_tab_url() {
    let (base, root_srv) = server(1, |_| {
        let html = r#"<!doctype html><body><script>
            history.pushState({ p: 1 }, '', '/parent-step');
            window.__parentLenBefore = history.length;
            const f = document.createElement('iframe');
            document.body.appendChild(f);
            window.__parentLenAfterAttach = history.length;
            window.__f = f;
            const cw = f.contentWindow;
            window.__childPop = [];
            cw.addEventListener('popstate', e => window.__childPop.push(JSON.stringify(e.state) + '@' + cw.location.href));
            window.__parentPop = 0;
            window.addEventListener('popstate', () => { window.__parentPop++; });
            cw.history.pushState({ c: 1 }, '', '#step1');
            cw.history.replaceState({ c: 2 }, '', '#step2');
            try {
                cw.history.pushState({ bad: true }, '', 'https://example.com/cross');
                window.__childBadErr = 'none';
            } catch (e) {
                window.__childBadErr = e.name;
            }
            window.__childStateAfterPush = cw.history.length + ':' + cw.history.state.c + ':' + cw.location.href;
            cw.history.back();
        </script></body>"#;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    root_srv.join().unwrap();
    page.tick();

    assert_eq!(
        page.eval(
            r#"
            (() => {
                const cw = window.__f.contentWindow;
                return [
                    window.__parentLenBefore,
                    window.__parentLenAfterAttach,
                    history.length,
                    history.state.p,
                    location.pathname,
                    window.__parentPop,
                    window.__childBadErr,
                    window.__childStateAfterPush,
                    cw.history.length,
                    cw.history.state === null,
                    cw.location.href,
                    window.__childPop.join(',')
                ].join('|');
            })()
            "#
        ),
        "2|2|2|1|/parent-step|0|SecurityError|2:2:about:blank#step2|2|true|about:blank|null@about:blank"
    );
    assert!(
        page.app.cur_tab().url.path == "/parent-step",
        "child history.pushState/replaceState/back must not alter top-level Tab URL, got {}",
        page.app.cur_tab().url
    );
}

#[test]
fn child_timer_receiver_and_in_heap_storage_events_work_across_windows() {
    use ferrum_js::StorageNamespace;

    let profile = StorageNamespace::default();
    let tab_store = StorageNamespace::default();
    let url = Url::parse("https://example.test/page.html").unwrap();

    let mut rt = runtime("<!doctype html><body></body>");
    rt.connect_storage(&profile, &tab_store, &url);

    let mut external = runtime("<!doctype html><body></body>");
    external.connect_storage(&profile, &tab_store, &url);

    // 1. Timer callback receiver (`this`) in child realm (no extra args AND string code).
    rt.eval_script(
        r#"
        const f = document.createElement('iframe');
        document.body.appendChild(f);
        window.__f = f;
        const cw = f.contentWindow;
        cw.eval(`
            setTimeout(function() {
                window.__thisIsSelf = (this === window);
                window.__thisNotParent = (this !== parent);
                this.__writtenViaThis = 42;
            }, 0);
            setTimeout("window.__strTimerThis = (this === window);", 0);
        `);
        "#,
    )
    .unwrap();
    tick_rt(&mut rt, 8);

    assert_eq!(
        eval(
            &mut rt,
            r#"
            (() => {
                const cw = window.__f.contentWindow;
                return [
                    cw.__thisIsSelf,
                    cw.__thisNotParent,
                    cw.__writtenViaThis,
                    window.__writtenViaThis === undefined,
                    cw.__strTimerThis
                ].join('|');
            })()
            "#
        ),
        "true|true|42|true|true"
    );

    // 2. StorageEvent delivery between parent <-> in-heap iframe and from external runtime.
    rt.eval_script(
        r#"
        (() => {
            window.__pEvents = [];
            window.addEventListener('storage', e => {
                window.__pEvents.push([
                    e instanceof window.StorageEvent,
                    e.storageArea === window.localStorage,
                    e.key,
                    e.oldValue,
                    e.newValue,
                    e.url
                ].join(':'));
            });
            const cw = window.__f.contentWindow;
            cw.__cEvents = [];
            cw.addEventListener('storage', e => {
                cw.__cEvents.push([
                    e instanceof cw.StorageEvent,
                    e.storageArea === cw.localStorage,
                    e.key,
                    e.oldValue,
                    e.newValue,
                    e.url
                ].join(':'));
            });
            // Write from parent -> only child receives StorageEvent.
            localStorage.setItem('fromParent', 'v1');
        })();
        "#,
    )
    .unwrap();
    tick_rt(&mut rt, 8);
    assert_eq!(eval(&mut rt, "window.__pEvents.length"), "0");
    assert_eq!(
        eval(&mut rt, "window.__f.contentWindow.__cEvents.join('|')"),
        "true:true:fromParent::v1:https://example.test/page.html"
    );

    // Write from child -> only parent receives StorageEvent.
    rt.eval_script(r#"window.__f.contentWindow.localStorage.setItem('fromChild', 'v2');"#)
        .unwrap();
    tick_rt(&mut rt, 8);
    assert_eq!(eval(&mut rt, "window.__f.contentWindow.__cEvents.length"), "1");
    assert_eq!(
        eval(&mut rt, "window.__pEvents.join('|')"),
        "true:true:fromChild::v2:about:blank"
    );

    // Write from external runtime -> BOTH parent and child receive StorageEvent.
    external
        .eval_script(r#"localStorage.setItem('fromExt', 'v3');"#)
        .unwrap();
    tick_rt(&mut rt, 8);
    assert_eq!(eval(&mut rt, "window.__pEvents.length"), "2");
    assert_eq!(eval(&mut rt, "window.__f.contentWindow.__cEvents.length"), "2");
    assert!(eval(&mut rt, "window.__pEvents[1]").contains(":fromExt::v3:"));
    assert!(eval(&mut rt, "window.__f.contentWindow.__cEvents[1]").contains(":fromExt::v3:"));
}

#[test]
fn nested_srcdoc_and_child_lifecycle_events_run_before_iframe_load() {
    let (base, root_srv) = server(1, |_| {
        let html = r#"<!doctype html><body><script>
            window.__order = [];
            window.__nestedResult = '';
            window.__done = false;
            const outer = document.createElement('iframe');
            outer.addEventListener('load', () => {
                window.__order.push('iframe-load');
                const inner = outer.contentDocument.getElementById('inner');
                window.__nestedResult = [
                    inner !== null,
                    inner && inner.contentWindow !== null,
                    inner && inner.contentWindow && inner.contentWindow.innerVal,
                    inner && inner.contentDocument && inner.contentDocument.getElementById('m') && inner.contentDocument.getElementById('m').textContent,
                    inner && inner.contentWindow && inner.contentWindow.location.href
                ].join('|');
                window.__done = true;
            });
            document.body.appendChild(outer);
            outer.srcdoc =
                '<!doctype html><body onload="parent.__order.push(\'body-onload:\' + document.readyState)">' +
                '<script>' +
                'parent.__order.push("inline:" + document.readyState);' +
                'document.addEventListener("DOMContentLoaded", () => parent.__order.push("child-dcl:" + document.readyState));' +
                'window.addEventListener("load", () => parent.__order.push("child-load:" + document.readyState));' +
                '<\/script>' +
                '<iframe id="inner" srcdoc="<!doctype html><p id=m>nested-ok</p><script>window.innerVal = 77;<\/script>"></iframe>' +
                '</body>';
            window.__outer = outer;
        </script></body>"#;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    root_srv.join().unwrap();
    page.tick();

    assert_eq!(page.eval("window.__done"), "true");
    assert_eq!(
        page.eval("window.__order.join(',')"),
        "inline:loading,child-dcl:interactive,body-onload:complete,child-load:complete,iframe-load"
    );
    assert_eq!(
        page.eval("window.__nestedResult"),
        "true|true|77|nested-ok|about:srcdoc"
    );

    // Also verify nested srcdoc inside document.open()/write()/close() in Tab.
    page.eval(
        r#"
        const f = document.createElement('iframe');
        document.body.appendChild(f);
        f.contentDocument.open();
        f.contentDocument.write('<!doctype html><body><iframe id="in2" srcdoc="<!doctype html><script>window.v = 99;<\/script>"></iframe></body>');
        f.contentDocument.close();
        window.__f2 = f;
        "#,
    );
    page.tick();
    assert_eq!(
        page.eval("window.__f2.contentDocument.getElementById('in2').contentWindow.v"),
        "99"
    );
}

#[test]
fn unicode_location_assign_never_panics_on_multibyte_boundaries() {
    let mut rt = runtime("<!doctype html><body></body>");
    let res = eval(
        &mut rt,
        r#"
        (() => {
            let ok = true;
            // Byte offset 11 falls inside a multibyte UTF-8 character in each string.
            for (const u of ['https://éé.com/', 'about:bléé', 'javascrïpt:1']) {
                const f = document.createElement('iframe');
                document.body.appendChild(f);
                try {
                    f.contentWindow.location.assign(u);
                } catch (e) {
                    if (e.name !== 'SyntaxError') ok = false;
                }
            }
            return String(ok);
        })()
        "#,
    );
    assert_eq!(res, "true");
}

#[test]
fn external_scripts_load_and_execute_in_order_inside_child_realms() {
    let (base, root_srv) = server(5, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        if req.starts_with("GET /lib.js ") {
            return response(
                "200 OK",
                "Content-Type: application/javascript; charset=utf-8\r\n",
                "window.fromLib = 'lib-ok'; window.libArr = [1, 2]; if (window.seq) window.seq.push('lib');",
            );
        }
        if req.starts_with("GET /dyn.js ") {
            return response(
                "200 OK",
                "Content-Type: application/javascript; charset=utf-8\r\n",
                "window.fromDyn = 'dyn-ok'; window.dynArr = [3];",
            );
        }
        let html = r#"<!doctype html><body><script>
            window.__order = [];
            window.__done = false;
            const fr = document.createElement('iframe');
            fr.addEventListener('load', () => {
                window.__order.push('iframe-load');
                window.__done = true;
            });
            document.body.appendChild(fr);
            window.__fr = fr;
            fr.srcdoc =
                '<!doctype html><body>' +
                '<script>window.seq = ["inline1"]; parent.__order.push("inline1");' +
                'document.addEventListener("DOMContentLoaded", () => parent.__order.push("dcl"));' +
                'window.addEventListener("load", () => parent.__order.push("win-load"));<\/script>' +
                '<script src="/lib.js"><\/script>' +
                '<script>window.seq.push("inline2:" + window.fromLib); parent.__order.push("inline2:" + window.fromLib);<\/script>' +
                '</body>';
        </script></body>"#;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    assert_eq!(page.eval("window.__done"), "true");
    assert_eq!(
        page.eval("window.__order.join(',')"),
        "inline1,inline2:lib-ok,dcl,win-load,iframe-load"
    );
    assert_eq!(
        page.eval(
            r#"
            (() => {
                const cw = window.__fr.contentWindow;
                return [
                    cw.seq.join(','),
                    cw.fromLib,
                    window.fromLib === undefined,
                    cw.libArr instanceof cw.Array,
                    !(cw.libArr instanceof window.Array)
                ].join('|');
            })()
            "#
        ),
        "inline1,lib,inline2:lib-ok|lib-ok|true|true|true"
    );

    // Dynamically appended external <script src="/dyn.js"> inside a blank iframe.
    page.eval(
        r#"
        (() => {
            window.__dynLoaded = false;
            const b = document.createElement('iframe');
            document.body.appendChild(b);
            window.__b = b;
            const s = b.contentDocument.createElement('script');
            s.src = '/dyn.js';
            s.addEventListener('load', () => { window.__dynLoaded = true; });
            b.contentDocument.body.appendChild(s);
        })();
        "#,
    );
    page.tick();
    assert_eq!(
        page.eval(
            r#"
            (() => {
                const cw = window.__b.contentWindow;
                return [
                    window.__dynLoaded,
                    cw.fromDyn,
                    window.fromDyn === undefined,
                    cw.dynArr instanceof cw.Array,
                    !(cw.dynArr instanceof window.Array)
                ].join('|');
            })()
            "#
        ),
        "true|dyn-ok|true|true|true"
    );

    // Also verify external <script src="/lib.js"> inside document.open()/write()/close().
    page.eval(
        r#"
        (() => {
            const w = document.createElement('iframe');
            document.body.appendChild(w);
            window.__w = w;
            w.contentDocument.open();
            w.contentDocument.write('<!doctype html><script src="/lib.js"><\/script><script>window.afterWrite = window.fromLib;<\/script>');
            w.contentDocument.close();
        })();
        "#,
    );
    page.tick();
    assert_eq!(
        page.eval("window.__w.contentWindow.afterWrite"),
        "lib-ok"
    );

    root_srv.join().unwrap();
}

#[test]
fn child_form_submission_navigates_owning_iframe_not_parent_tab() {
    let (base, root_srv) = server(3, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        if req.starts_with("POST /submit ") {
            let body = req.split("\r\n\r\n").nth(1).unwrap_or("");
            return response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                &format!("<!doctype html><p id=\"echo\">{body}</p>"),
            );
        }
        let html = r#"<!doctype html><body>
            <p id="top">parent-still-here</p>
            <iframe id="sandboxed" sandbox="allow-same-origin allow-scripts"></iframe>
            <script>
              window.__frameEcho = '';
              const f = document.createElement('iframe');
              document.body.appendChild(f);
              window.__f = f;
              f.srcdoc =
                '<!doctype html><body>' +
                '<form id="fm" method="POST" action="/submit"><input name="msg" value="hello"></form>' +
                '</body>';
              let stage = 0;
              f.addEventListener('load', () => {
                stage++;
                if (stage === 1) {
                  f.contentDocument.getElementById('fm').submit();
                } else if (stage === 2) {
                  window.__frameEcho = f.contentDocument.getElementById('echo').textContent;
                }
              });
              // Sandboxed iframe without allow-forms must not submit a form.
              const sb = document.getElementById('sandboxed');
              sb.contentDocument.open();
              sb.contentDocument.write('<!doctype html><form id="sbf" method="POST" action="/submit"><input name="x" value="1"></form>');
              sb.contentDocument.close();
              sb.contentDocument.getElementById('sbf').submit();
            </script></body>"#;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();
    root_srv.join().unwrap();

    // Top-level Tab must NOT have navigated to /submit.
    assert_eq!(page.app.cur_tab().url.path, "/");
    assert_eq!(page.eval("document.getElementById('top').textContent"), "parent-still-here");
    // Owning iframe received the POST response.
    assert_eq!(page.eval("window.__frameEcho"), "msg=hello");
}

#[test]
fn performance_trusted_types_and_custom_elements_are_isolated_per_realm() {
    use ferrum_net::CspPolicy;

    let mut rt = runtime("<!doctype html><body></body>");
    rt.csp = Some(CspPolicy::parse("trusted-types view"));

    // 1. Performance timeline + PerformanceObserver isolation.
    rt.eval_script(
        r#"
        (() => {
            window.__pObs = [];
            new PerformanceObserver(list => {
                for (const e of list.getEntries()) window.__pObs.push(e.name);
            }).observe({ type: 'mark' });
            performance.mark('parent-start');

            const f = document.createElement('iframe');
            document.body.appendChild(f);
            window.__f = f;
            const cw = f.contentWindow;
            cw.__cObs = [];
            new cw.PerformanceObserver(list => {
                for (const e of list.getEntries()) cw.__cObs.push(e.name);
            }).observe({ type: 'mark' });
            cw.performance.mark('child-mark');
            cw.performance.clearMarks();
            cw.performance.mark('child-after-clear');
            cw.performance.setResourceTimingBufferSize(5);

            // Parent mark must survive child clearMarks() so parent measure() works.
            performance.measure('p-meas', 'parent-start');
        })();
        "#,
    )
    .unwrap();
    tick_rt(&mut rt, 6);
    assert_eq!(
        eval(
            &mut rt,
            r#"
            (() => {
                const cw = window.__f.contentWindow;
                return [
                    performance.getEntriesByName('parent-start').length,
                    performance.getEntriesByName('child-after-clear').length,
                    cw.performance.getEntriesByName('parent-start').length,
                    cw.performance.getEntriesByName('child-after-clear').length,
                    window.__pObs.join(','),
                    cw.__cObs.join(',')
                ].join('|');
            })()
            "#
        ),
        "1|0|0|1|parent-start|child-mark,child-after-clear"
    );

    // 2. Trusted Types policy names scoped per factory (with CSP `trusted-types view`, no allow-duplicates).
    let tt_res = eval(
        &mut rt,
        r#"
        (() => {
            const p1 = trustedTypes.createPolicy('view', { createHTML: s => s });
            let pDupErr = false;
            try { trustedTypes.createPolicy('view', { createHTML: s => s }); } catch (e) { pDupErr = e instanceof TypeError; }

            const cw = window.__f.contentWindow;
            const c1 = cw.trustedTypes.createPolicy('view', { createHTML: s => s });
            let cDupErr = false;
            try { cw.trustedTypes.createPolicy('view', { createHTML: s => s }); } catch (e) { cDupErr = e instanceof cw.TypeError; }
            return [p1.name, pDupErr, c1.name, cDupErr].join('|');
        })()
        "#,
    );
    assert_eq!(tt_res, "view|true|view|true");

    // Replacing child via srcdoc resets child factory names so 'view' can be created again.
    rt.eval_script(
        r#"
        window.__f.srcdoc = '<!doctype html><script>window.recreated = trustedTypes.createPolicy("view", { createHTML: s => s }).name;<\/script>';
        "#,
    )
    .unwrap();
    tick_rt(&mut rt, 6);
    assert_eq!(eval(&mut rt, "window.__f.contentWindow.recreated"), "view");

    // 3. Independent CustomElementRegistry per window.
    rt.eval_script(
        r#"
        (() => {
            window.__parentConnected = 0;
            window.__parentSharedResolved = false;
            class ParentCard extends HTMLElement {
                connectedCallback() { window.__parentConnected++; }
            }
            customElements.define('x-card', ParentCard);
            customElements.whenDefined('x-shared').then(() => { window.__parentSharedResolved = true; });
            window.__ParentCard = ParentCard;

            const f2 = document.createElement('iframe');
            document.body.appendChild(f2);
            window.__f2 = f2;
            const cw = f2.contentWindow;
            cw.__childConnected = 0;
            cw.eval(`
                class ChildCard extends HTMLElement {
                    connectedCallback() { window.__childConnected++; }
                }
                class ChildShared extends HTMLElement {}
                customElements.define('x-card', ChildCard);
                customElements.define('x-shared', ChildShared);
                window.ChildCard = ChildCard;
                const el = document.createElement('x-card');
                document.body.appendChild(el);
                window.elIsChild = el instanceof ChildCard;
            `);
            const pel = document.createElement('x-card');
            document.body.appendChild(pel);
            window.__pelIsParent = pel instanceof ParentCard;
        })();
        "#,
    )
    .unwrap();
    tick_rt(&mut rt, 6);
    assert_eq!(
        eval(
            &mut rt,
            r#"
            (() => {
                const cw = window.__f2.contentWindow;
                return [
                    customElements.get('x-card') === window.__ParentCard,
                    cw.customElements.get('x-card') === cw.ChildCard,
                    customElements.get('x-card') !== cw.customElements.get('x-card'),
                    customElements.get('x-shared') === undefined,
                    window.__parentSharedResolved,
                    window.__parentConnected,
                    cw.__childConnected,
                    window.__pelIsParent,
                    cw.elIsChild
                ].join('|');
            })()
            "#
        ),
        "true|true|true|true|false|1|1|true|true"
    );
}

#[test]
fn ancestor_sandbox_restrictions_inherit_into_nested_in_heap_realms() {
    let mut rt = runtime("<!doctype html><body></body>");
    rt.eval_script(
        r#"
        (() => {
            window.__escaped = false;
            const outer = document.createElement('iframe');
            outer.setAttribute('sandbox', 'allow-same-origin');
            document.body.appendChild(outer);
            window.__outer = outer;
            outer.srcdoc =
                '<!doctype html><body>' +
                '<script>top.__escaped = true;<\/script>' +
                '<iframe id="nested" srcdoc="<!doctype html><script>top.__escaped = true;<\/script><p id=n>safe</p>"></iframe>' +
                '</body>';
        })();
        "#,
    )
    .unwrap();
    tick_rt(&mut rt, 10);

    // Also try re-navigating the nested iframe to a new srcdoc and executing inline handlers.
    rt.eval_script(
        r#"
        (() => {
            const nested = window.__outer.contentDocument.getElementById('nested');
            nested.srcdoc = '<!doctype html><body onload="top.__escaped = true"><script>top.__escaped = true;<\/script><p id="n2">still-safe</p></body>';
        })();
        "#,
    )
    .unwrap();
    tick_rt(&mut rt, 10);

    let res = eval(
        &mut rt,
        r#"
        (() => {
            const nested = window.__outer.contentDocument.getElementById('nested');
            return [
                window.__escaped,
                nested !== null,
                nested.contentDocument.getElementById('n2').textContent
            ].join('|');
        })()
        "#,
    );
    assert_eq!(res, "false|true|still-safe");
}

#[test]
fn async_external_child_scripts_delay_window_and_iframe_load_not_dcl() {
    let (base, root_srv) = server(3, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        if req.starts_with("GET /async-init.js ") {
            std::thread::sleep(Duration::from_millis(40));
            return response(
                "200 OK",
                "Content-Type: application/javascript; charset=utf-8\r\n",
                "window.asyncReady = true; parent.__events.push('async-script'); window.addEventListener('load', () => parent.__events.push('async-installed-load'));",
            );
        }
        let html = r#"<!doctype html><body><script>
            window.__events = [];
            window.__done = false;
            window.__readyAtIframeLoad = false;
            const fr = document.createElement('iframe');
            fr.addEventListener('load', () => {
                window.__readyAtIframeLoad = !!fr.contentWindow.asyncReady;
                window.__events.push('iframe-load');
                window.__done = true;
            });
            document.body.appendChild(fr);
            fr.srcdoc =
                '<!doctype html><body>' +
                '<script>document.addEventListener("DOMContentLoaded", () => parent.__events.push("child-dcl"));<\/script>' +
                '<script async src="/async-init.js"><\/script>' +
                '</body>';
        </script></body>"#;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();
    root_srv.join().unwrap();

    assert_eq!(page.eval("window.__done + '|' + window.__readyAtIframeLoad"), "true|true");
    assert_eq!(
        page.eval("window.__events.join(',')"),
        "child-dcl,async-script,async-installed-load,iframe-load"
    );
}

#[test]
fn child_realm_resolves_viewport_dimensions_and_match_media_from_iframe_layout() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r#"<!doctype html><body style="margin:0">
            <iframe id="narrow" style="display:block;width:240px;height:180px;border:0"></iframe>
            <script>
              const f = document.getElementById('narrow');
              window.__parentMatch = window.matchMedia('(max-width: 300px)').matches;
              window.__childFromParent = f.contentWindow.innerWidth + 'x' + f.contentWindow.innerHeight;
              window.__childEval = f.contentWindow.eval(
                'innerWidth + "x" + innerHeight + ":" + matchMedia("(max-width: 300px)").matches + ":" + (parent.innerWidth === top.innerWidth && parent.innerWidth > 300)'
              );
            </script></body>"#;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    root_srv.join().unwrap();

    assert_eq!(page.eval("window.__parentMatch"), "false");
    assert_eq!(page.eval("window.__childFromParent"), "240x180");
    assert_eq!(page.eval("window.__childEval"), "240x180:true:true");

    // Resizing the iframe updates the child realm's viewport and matchMedia evaluation.
    page.eval("document.getElementById('narrow').style.width = '360px';");
    page.tick();
    assert_eq!(
        page.eval(
            r#"
            (() => {
                const cw = document.getElementById('narrow').contentWindow;
                return cw.innerWidth + 'x' + cw.innerHeight + ':' + cw.matchMedia('(max-width: 300px)').matches;
            })()
            "#
        ),
        "360x180:false"
    );
}

#[test]
fn reflect_construct_maps_all_intrinsic_fallback_prototypes_to_new_target_realm() {
    let mut rt = runtime("<!doctype html><body><iframe id=\"f\"></iframe></body>");
    let res = eval(
        &mut rt,
        r#"
        (() => {
            const cw = document.getElementById('f').contentWindow;
            const Target = cw.eval('function T() {} T.prototype = null; T');
            const cases = [
                ['Map', Reflect.construct(Map, [], Target)],
                ['Set', Reflect.construct(Set, [], Target)],
                ['Promise', Reflect.construct(Promise, [() => {}], Target)],
                ['RegExp', Reflect.construct(RegExp, ['a'], Target)],
                ['ArrayBuffer', Reflect.construct(ArrayBuffer, [8], Target)],
                ['DataView', Reflect.construct(DataView, [new ArrayBuffer(8)], Target)],
                ['Date', Reflect.construct(Date, [0], Target)],
                ['Uint8Array', Reflect.construct(Uint8Array, [4], Target)],
                ['TypeError', Reflect.construct(TypeError, ['boom'], Target)],
                ['Error', Reflect.construct(Error, ['err'], Target)],
                ['WeakMap', Reflect.construct(WeakMap, [], Target)],
                ['WeakSet', Reflect.construct(WeakSet, [], Target)],
                ['Array', Reflect.construct(Array, [1], Target)],
                ['Object', Reflect.construct(Object, [], Target)]
            ];
            const bad = [];
            for (const [name, inst] of cases) {
                if (Object.getPrototypeOf(inst) !== cw[name].prototype) {
                    bad.push(name + ':proto');
                }
                if (!(inst instanceof cw[name]) || (inst instanceof window[name])) {
                    bad.push(name + ':instanceof');
                }
            }
            return bad.length === 0 ? 'all-ok' : bad.join(',');
        })()
        "#,
    );
    assert_eq!(res, "all-ok");
}

#[test]
fn module_scripts_execute_in_owning_child_realm() {
    let (base, root_srv) = server(8, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        if req.starts_with("GET /dep.js ") {
            return response(
                "200 OK",
                "Content-Type: text/javascript; charset=utf-8\r\n",
                "export const label = 'dep-ok'; export const makeArr = () => [10, 20];",
            );
        }
        if req.starts_with("GET /mod.js ") {
            return response(
                "200 OK",
                "Content-Type: text/javascript; charset=utf-8\r\n",
                "import { label, makeArr } from 'my-dep'; window.fromMod = label; window.modArr = makeArr(); parent.__order.push('ext-mod');",
            );
        }
        if req.starts_with("GET /dyn-mod.js ") {
            return response(
                "200 OK",
                "Content-Type: text/javascript; charset=utf-8\r\n",
                "window.fromDynMod = 'dyn-mod-ok'; window.dynModArr = [99];",
            );
        }
        let html = r#"<!doctype html><body><script>
            window.__order = [];
            window.__done = false;
            const fr = document.createElement('iframe');
            fr.addEventListener('load', () => {
                window.__order.push('iframe-load');
                window.__done = true;
            });
            document.body.appendChild(fr);
            window.__fr = fr;
            fr.srcdoc =
                '<!doctype html><body>' +
                '<script type="importmap">{"imports":{"my-dep":"/dep.js"}}<\/script>' +
                '<script>parent.__order.push("classic"); document.addEventListener("DOMContentLoaded", () => parent.__order.push("child-dcl"));<\/script>' +
                '<script type="module" src="/mod.js"><\/script>' +
                '<script type="module">window.inlineMod = [1, 2]; parent.__order.push("inline-mod:" + window.fromMod);<\/script>' +
                '</body>';
        </script></body>"#;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    assert_eq!(page.eval("window.__done"), "true");
    assert_eq!(
        page.eval("window.__order.join(',')"),
        "classic,ext-mod,inline-mod:dep-ok,child-dcl,iframe-load"
    );
    assert_eq!(
        page.eval(
            r#"
            (() => {
                const cw = window.__fr.contentWindow;
                return [
                    cw.fromMod,
                    window.fromMod === undefined,
                    cw.modArr instanceof cw.Array,
                    !(cw.modArr instanceof window.Array),
                    cw.inlineMod instanceof cw.Array,
                    !(cw.inlineMod instanceof window.Array)
                ].join('|');
            })()
            "#
        ),
        "dep-ok|true|true|true|true|true"
    );

    // Dynamically appended inline & external <script type="module"> inside a blank iframe.
    page.eval(
        r#"
        (() => {
            window.__dynModLoaded = false;
            const b = document.createElement('iframe');
            document.body.appendChild(b);
            window.__b = b;
            const s1 = b.contentDocument.createElement('script');
            s1.type = 'module';
            s1.textContent = 'window.dynInline = [7];';
            b.contentDocument.body.appendChild(s1);
            const s2 = b.contentDocument.createElement('script');
            s2.type = 'module';
            s2.src = '/dyn-mod.js';
            s2.addEventListener('load', () => { window.__dynModLoaded = true; });
            b.contentDocument.body.appendChild(s2);
        })();
        "#,
    );
    page.tick();
    assert_eq!(
        page.eval(
            r#"
            (() => {
                const cw = window.__b.contentWindow;
                return [
                    window.__dynModLoaded,
                    cw.fromDynMod,
                    window.fromDynMod === undefined,
                    cw.dynInline instanceof cw.Array,
                    !(cw.dynInline instanceof window.Array),
                    cw.dynModArr instanceof cw.Array,
                    !(cw.dynModArr instanceof window.Array)
                ].join('|');
            })()
            "#
        ),
        "true|dyn-mod-ok|true|true|true|true|true"
    );
    drop(root_srv);
}

#[test]
fn remote_http_descendant_of_in_heap_frame_runs_scripts_and_honors_sandbox() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let app_hits = Arc::new(AtomicUsize::new(0));
    let app_hits_srv = Arc::clone(&app_hits);
    let (base, root_srv) = server(8, move |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        if req.starts_with("GET /remote-app.html ") {
            app_hits_srv.fetch_add(1, Ordering::SeqCst);
            let html = r#"<!doctype html><body><p id="msg">initial</p><script>
                document.getElementById('msg').textContent = 'remote-js-ran';
                window.parent.postMessage('hello-from-remote', '*');
            </script></body>"#;
            return response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html);
        }
        if req.starts_with("GET /sandboxed-app.html ") {
            let html = r#"<!doctype html><body><p id="smsg">no-js</p><script>
                document.getElementById('smsg').textContent = 'ESCAPED';
            </script></body>"#;
            return response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html);
        }
        let html = r#"<!doctype html><body><script>
            window.__outerLoaded = false;
            window.__fromRemote = '';
            const outer = document.createElement('iframe');
            outer.addEventListener('load', () => { window.__outerLoaded = true; });
            document.body.appendChild(outer);
            window.__outer = outer;
            outer.srcdoc =
                '<!doctype html><body>' +
                '<script>window.addEventListener("message", e => { parent.__fromRemote = e.data; });<\/script>' +
                '<iframe id="remote" src="/remote-app.html"></iframe>' +
                '</body>';

            const blocked = document.createElement('iframe');
            blocked.setAttribute('sandbox', 'allow-same-origin');
            document.body.appendChild(blocked);
            window.__blocked = blocked;
            blocked.srcdoc =
                '<!doctype html><body><iframe id="sremote" src="/sandboxed-app.html"></iframe></body>';
        </script></body>"#;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();
    // Tick once more so postMessage from remote child to in-heap parent is delivered.
    page.tick();

    assert_eq!(
        app_hits.load(Ordering::SeqCst),
        1,
        "remote descendant inside in-heap srcdoc must be fetched once (never duplicated by VisualMirror)"
    );
    assert_eq!(
        page.eval(
            r#"
            (() => {
                const remote = window.__outer.contentDocument.getElementById('remote');
                const sremote = window.__blocked.contentDocument.getElementById('sremote');
                return [
                    window.__outerLoaded,
                    window.__fromRemote,
                    remote !== null,
                    remote.contentWindow !== null,
                    remote.contentDocument !== null,
                    remote.contentDocument && remote.contentDocument.getElementById('msg').textContent,
                    sremote !== null,
                    sremote.contentDocument && sremote.contentDocument.getElementById('smsg').textContent
                ].join('|');
            })()
            "#
        ),
        "true|hello-from-remote|true|true|true|remote-js-ran|true|no-js"
    );
    drop(root_srv);
}

#[test]
fn child_srcdoc_and_written_document_apply_base_element_and_csp() {
    let (base, root_srv) = server(6, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        if req.starts_with("GET /assets/app.js ") {
            return response(
                "200 OK",
                "Content-Type: application/javascript; charset=utf-8\r\n",
                "window.loadedFrom = 'assets';",
            );
        }
        if req.starts_with("GET /app.js ") {
            return response(
                "200 OK",
                "Content-Type: application/javascript; charset=utf-8\r\n",
                "window.loadedFrom = 'root-WRONG';",
            );
        }
        let html = r#"<!doctype html><body><script>
            window.__done = false;
            const f = document.createElement('iframe');
            f.addEventListener('load', () => { window.__done = true; });
            document.body.appendChild(f);
            window.__f = f;
            f.srcdoc =
                '<!doctype html><head><base href="/assets/"></head><body>' +
                '<a id="lnk" href="item.html">go</a>' +
                '<script src="app.js"><\/script>' +
                '<script>window.innerBase = document.baseURI;<\/script>' +
                '</body>';

            const w = document.createElement('iframe');
            document.body.appendChild(w);
            window.__w = w;
            w.contentDocument.open();
            w.contentDocument.write('<!doctype html><head><base href="/written/"></head><body><a id="wl" href="x.html"></a></body>');
            w.contentDocument.close();

            const blocked = document.createElement('iframe');
            document.body.appendChild(blocked);
            window.__cspBlocked = blocked;
            blocked.srcdoc = '<!doctype html><head><base href="https://evil.example/hijack/"></head><body></body>';
        </script></body>"#;
        response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\nContent-Security-Policy: base-uri 'self'\r\n",
            html,
        )
    });

    let mut page = Page::open(&base);
    page.tick();

    let expected_assets = format!("{base}/assets/");
    let expected_link = format!("{base}/assets/item.html");
    let expected_written = format!("{base}/written/x.html");
    let expected_root = format!("{base}/");
    assert_eq!(page.eval("window.__done"), "true");
    assert_eq!(
        page.eval(
            r#"
            (() => {
                const f = window.__f;
                const w = window.__w;
                const b = window.__cspBlocked;
                return [
                    f.contentWindow.loadedFrom,
                    f.contentWindow.innerBase,
                    f.contentDocument.baseURI,
                    f.contentDocument.getElementById('lnk').href,
                    w.contentDocument.getElementById('wl').href,
                    b.contentDocument.baseURI
                ].join('|');
            })()
            "#
        ),
        format!("assets|{expected_assets}|{expected_assets}|{expected_link}|{expected_written}|{expected_root}")
    );
    drop(root_srv);
}

#[test]
fn child_fetch_resolves_response_headers_body_and_errors_in_child_realm() {
    let (base, root_srv) = server(5, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        if req.starts_with("GET /data.txt ") {
            return response(
                "200 OK",
                "Content-Type: text/plain; charset=utf-8\r\nX-Test: child-ok\r\n",
                "hello-child-fetch",
            );
        }
        let html = r#"<!doctype html><body><script>
            window.__fetchDone = false;
            window.__fetchResult = 'pending';
            const f = document.createElement('iframe');
            document.body.appendChild(f);
            const cw = f.contentWindow;
            (async () => {
                const resp = await cw.fetch('/data.txt');
                const respOk = (resp instanceof cw.Response) && !(resp instanceof window.Response);
                const hdrsOk = (resp.headers instanceof cw.Headers) && !(resp.headers instanceof window.Headers);
                const streamOk = (resp.body instanceof cw.ReadableStream) && !(resp.body instanceof window.ReadableStream);
                const bytes = await resp.bytes();
                const bytesOk = (bytes instanceof cw.Uint8Array) && !(bytes instanceof window.Uint8Array);
                const text = new TextDecoder().decode(bytes);
                let errOk = false;
                try {
                    await cw.fetch('http://127.0.0.1:1/unreachable');
                } catch (e) {
                    errOk = (e instanceof cw.TypeError) && !(e instanceof window.TypeError);
                }
                window.__fetchResult = [respOk, hdrsOk, streamOk, bytesOk, text, resp.headers.get('x-test'), errOk].join('|');
                window.__fetchDone = true;
            })();
        </script></body>"#;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    let start = Instant::now();
    while page.eval("window.__fetchDone") != "true" && start.elapsed() < Duration::from_secs(5) {
        page.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        page.eval("window.__fetchResult"),
        "true|true|true|true|hello-child-fetch|child-ok|true"
    );
    drop(root_srv);
}

#[test]
fn all_dom_removal_paths_tear_down_iframe_realms_immediately() {
    let mut rt = runtime("<!doctype html><body></body>");
    let res = eval(
        &mut rt,
        r#"
        (() => {
            function makeTrackedFrame() {
                const f = document.createElement('iframe');
                return f;
            }
            function arm(f) {
                const w = f.contentWindow;
                const d = f.contentDocument;
                w.setInterval(() => { window.__leakedTicks = (window.__leakedTicks || 0) + 1; }, 0);
                return { w, d };
            }
            window.__leakedTicks = 0;

            // 1. table.deleteRow(0)
            const t1 = document.createElement('table');
            const r1 = t1.insertRow(0);
            const c1 = r1.insertCell(0);
            const f1 = makeTrackedFrame();
            c1.appendChild(f1);
            document.body.appendChild(t1);
            const s1 = arm(f1);
            t1.deleteRow(0);
            const okDeleteRow = s1.w.closed && s1.d.defaultView === null && f1.contentWindow === null;

            // 2. row.deleteCell(0)
            const r2 = t1.insertRow(0);
            const c2 = r2.insertCell(0);
            const f2 = makeTrackedFrame();
            c2.appendChild(f2);
            const s2 = arm(f2);
            r2.deleteCell(0);
            const okDeleteCell = s2.w.closed && s2.d.defaultView === null && f2.contentWindow === null;

            // 3. table.deleteCaption / deleteTHead / deleteTFoot
            const cap = t1.createCaption();
            const f3 = makeTrackedFrame();
            cap.appendChild(f3);
            const s3 = arm(f3);
            t1.deleteCaption();
            const okDeleteCap = s3.w.closed && s3.d.defaultView === null;

            // 4. Range.extractContents()
            const box4 = document.createElement('div');
            const f4 = makeTrackedFrame();
            box4.appendChild(f4);
            document.body.appendChild(box4);
            const s4 = arm(f4);
            const rng4 = document.createRange();
            rng4.selectNode(f4);
            const extracted = rng4.extractContents();
            const okExtract = s4.w.closed && s4.d.defaultView === null && extracted.firstChild === f4;

            // 5. Range.deleteContents()
            const box5 = document.createElement('div');
            const f5 = makeTrackedFrame();
            box5.appendChild(f5);
            document.body.appendChild(box5);
            const s5 = arm(f5);
            const rng5 = document.createRange();
            rng5.selectNode(f5);
            rng5.deleteContents();
            const okDeleteContents = s5.w.closed && s5.d.defaultView === null;

            // 6. document.adoptNode(iframe)
            const box6 = document.createElement('div');
            const f6 = makeTrackedFrame();
            box6.appendChild(f6);
            document.body.appendChild(box6);
            const s6 = arm(f6);
            document.adoptNode(f6);
            const okAdopt = s6.w.closed && s6.d.defaultView === null;

            // 7. Element.setHTMLUnsafe('')
            const box7 = document.createElement('div');
            const f7 = makeTrackedFrame();
            box7.appendChild(f7);
            document.body.appendChild(box7);
            const s7 = arm(f7);
            box7.setHTMLUnsafe('');
            const okSetHtmlUnsafe = s7.w.closed && s7.d.defaultView === null;

            // 8. Stress > MAX_ACTIVE_REALMS (40 iterations) via deleteRow + extractContents
            let allCreated = true;
            for (let i = 0; i < 40; i++) {
                const tr = t1.insertRow(0);
                const td = tr.insertCell(0);
                const fr = document.createElement('iframe');
                td.appendChild(fr);
                if (!fr.contentWindow) {
                    allCreated = false;
                    break;
                }
                if (i % 2 === 0) {
                    t1.deleteRow(0);
                } else {
                    const rg = document.createRange();
                    rg.selectNode(tr);
                    rg.extractContents();
                }
            }
            return [okDeleteRow, okDeleteCell, okDeleteCap, okExtract, okDeleteContents, okAdopt, okSetHtmlUnsafe, allCreated].join('|');
        })()
        "#,
    );
    assert_eq!(res, "true|true|true|true|true|true|true|true");

    // Verify no timers from any removed iframe fire after teardown, and GC reclaims all detached realms.
    tick_rt(&mut rt, 5);
    assert_eq!(eval(&mut rt, "window.__leakedTicks"), "0");
    rt.collect_garbage();
    assert_eq!(
        rt.live_realm_count(),
        1,
        "all detached realms removed via table/Range/adoptNode/setHTMLUnsafe must be reclaimed by GC"
    );
}

#[test]
fn visual_mirror_routes_mouse_clicks_and_keyboard_typing_to_live_child_realm() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:300px;height:200px;border:0"></iframe>
            <script>
              const f = document.getElementById('f');
              f.srcdoc = `<!doctype html><body style="margin:0">
                <button id="btn" style="display:block;width:120px;height:40px;margin:0;padding:0;border:0;background:#2266aa">Go</button>
                <input id="inp" type="text" style="display:block;width:180px;height:36px;margin:0;padding:0;border:0">
                <script>
                  window.clicks = 0;
                  window.clickRealmOk = false;
                  window.keys = [];
                  window.inputs = [];
                  const btn = document.getElementById('btn');
                  const inp = document.getElementById('inp');
                  btn.addEventListener('click', e => {
                    window.clicks++;
                    window.clickRealmOk = (e instanceof window.MouseEvent) && !(e instanceof parent.MouseEvent);
                    btn.style.background = '#22aa66';
                  });
                  inp.addEventListener('keydown', e => {
                    window.keys.push(e.key + ':' + (e instanceof window.KeyboardEvent) + ':' + !(e instanceof parent.KeyboardEvent));
                  });
                  inp.addEventListener('input', () => {
                    window.inputs.push(inp.value);
                  });
                <\/script>
              </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    // 1. Click the button inside the VisualMirror -> live child click listener must fire and repaint.
    let (bx, by) = page.frame_point("f", 60.0, 20.0);
    page.click_at(bx, by);
    assert_eq!(
        page.eval("(() => { const w = document.getElementById('f').contentWindow; return w.clicks + '|' + w.clickRealmOk; })()"),
        "1|true",
        "clicking a visual mirror button must dispatch to the live child realm"
    );
    assert_eq!(
        // Sample near the right edge, away from the centered "Go" label glyphs.
        page.frame_pixel("f", 100.0, 20.0),
        0x22aa66,
        "live child DOM mutation from click handler must repaint into visual mirror"
    );

    // 2. Focus the text input and type 'a', 'b', Backspace, 'c' -> live child input state & events must update.
    let (ix, iy) = page.frame_point("f", 60.0, 56.0);
    page.click_at(ix, iy);
    page.type_char('a');
    page.type_char('b');
    page.press_key(Key::Backspace, "Backspace", 8);
    page.type_char('c');
    page.tick();

    assert_eq!(
        page.eval(
            r#"
            (() => {
                const f = document.getElementById('f');
                const w = f.contentWindow;
                const d = f.contentDocument;
                const inp = d.getElementById('inp');
                return [
                    inp.value,
                    d.activeElement === inp,
                    w.inputs.join(','),
                    w.keys.length === 4 && w.keys.every(k => k.endsWith(':true:true')),
                ].join('|');
            })()
            "#
        ),
        "ac|true|a,ab,a,ac|true",
        "typing inside a focused visual mirror control must edit the live child DOM in its realm"
    );
    drop(root_srv);
}

#[test]
fn visual_mirror_preserves_and_updates_child_canvas_pixels() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:140px;height:140px;border:0"></iframe>
            <script>
              const f = document.getElementById('f');
              f.srcdoc = `<!doctype html><body style="margin:0">
                <canvas id="c" width="100" height="100" style="display:block"></canvas>
                <script>
                  const ctx = document.getElementById('c').getContext('2d');
                  ctx.fillStyle = '#18ae72';
                  ctx.fillRect(0, 0, 100, 100);
                <\/script>
              </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();
    assert_eq!(
        page.frame_pixel("f", 50.0, 50.0),
        0x18ae72,
        "initial 2D canvas drawing in child realm must be preserved in visual mirror"
    );

    // Repaint canvas with NO DOM mutations; visual mirror must detect canvas version bump and update.
    page.eval(
        r##"
        (() => {
            const ctx = document.getElementById('f').contentDocument.getElementById('c').getContext('2d');
            ctx.fillStyle = '#db6421';
            ctx.fillRect(0, 0, 100, 100);
        })()
        "##,
    );
    page.tick();
    assert_eq!(
        page.frame_pixel("f", 50.0, 50.0),
        0xdb6421,
        "subsequent canvas redraw without DOM mutations must update visual mirror pixels"
    );
    drop(root_srv);
}

#[test]
fn nested_in_heap_srcdoc_composites_remote_http_iframe_surface() {
    let (base, root_srv) = server(4, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        if req.starts_with("GET /color.html ") {
            return response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r##"<!doctype html><body style="margin:0;background:#cc2288">
                    <script>parent.postMessage('from-deep-remote', '*');</script>
                </body>"##,
            );
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="outer" style="display:block;width:240px;height:180px;border:0"></iframe>
            <script>
              window.__deepMsg = '';
              window.addEventListener('message', e => { window.__deepMsg = String(e.data); });
              const outer = document.getElementById('outer');
              outer.srcdoc = `<!doctype html><body style="margin:0;background:#111111">
                <iframe id="inner" style="display:block;width:200px;height:140px;border:0"
                  srcdoc='<!doctype html><body style="margin:0;background:#333333"><iframe id="remote" style="display:block;width:140px;height:100px;border:0" src="/color.html"></iframe><script>window.addEventListener("message", e => top.postMessage(e.data, "*"));<\/script></body>'>
                </iframe>
              </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    let start = Instant::now();
    while page.eval("window.__deepMsg") != "from-deep-remote"
        && start.elapsed() < Duration::from_secs(5)
    {
        page.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    // Let nested mirror layout & remote surface compositing settle.
    page.tick();
    page.tick();

    assert_eq!(page.eval("window.__deepMsg"), "from-deep-remote");
    assert_eq!(
        page.frame_pixel("outer", 60.0, 50.0),
        0xcc2288,
        "remote HTTP iframe hosted inside nested in-heap srcdoc must composite its rendered pixels"
    );
    drop(root_srv);
}

#[test]
fn child_meta_csp_restricts_child_scripts_without_weakening_or_leaking_to_parent() {
    let (base, root_srv) = server(4, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        if req.starts_with("GET /remote.html ") {
            return response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                "<!doctype html><script>top.postMessage('remote-loaded', '*');</script>",
            );
        }
        let html = r#"<!doctype html><body>
            <iframe id="f"></iframe>
            <script>
              window.__remoteLoaded = false;
              window.addEventListener('message', e => {
                if (e.data === 'remote-loaded') window.__remoteLoaded = true;
              });
              const f = document.getElementById('f');
              f.srcdoc = `<!doctype html><head>
                <meta http-equiv="Content-Security-Policy" content="script-src 'nonce-good'; base-uri 'self'; frame-src 'none'">
                <base href="https://evil.example/hijack/">
                <script>window.blockedInline = true;<\/script>
                <script nonce="good">
                  window.allowedNonce = true;
                  try {
                    eval('window.evalRan = true');
                    window.evalBlocked = false;
                  } catch (e) {
                    window.evalBlocked = true;
                  }
                <\/script>
              </head><body>
                <a id="lnk" href="rel.html">link</a>
                <iframe id="blockedRemote" src="/remote.html"></iframe>
              </body>`;
            </script></body>"#;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();
    page.tick();

    let res = page.eval(
        r#"
        (() => {
            const cw = document.getElementById('f').contentWindow;
            const cd = document.getElementById('f').contentDocument;
            const href = cd.getElementById('lnk').href;
            // Parent realm must remain unrestricted by the child's <meta> CSP.
            const parentEvalOk = eval('2 + 3') === 5;
            const ps = document.createElement('script');
            ps.textContent = 'window.__parentInlineOk = true;';
            document.body.appendChild(ps);
            return [
                cw.blockedInline === undefined,
                cw.allowedNonce === true,
                cw.evalRan === undefined,
                cw.evalBlocked === true,
                !href.startsWith('https://evil.example/'),
                href.endsWith('/rel.html'),
                window.__remoteLoaded === false,
                parentEvalOk,
                window.__parentInlineOk === true,
            ].join('|');
        })()
        "#,
    );
    assert_eq!(
        res,
        "true|true|true|true|true|true|true|true|true",
        "child <meta> CSP must restrict child inline scripts, eval, base-uri, and frame-src without leaking to parent"
    );
    drop(root_srv);
}

#[test]
fn detaching_child_realm_terminates_owned_workers_and_releases_slots() {
    let (base, root_srv) = server(40, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        if req.starts_with("GET /worker.js ") {
            return response(
                "200 OK",
                "Content-Type: application/javascript; charset=utf-8\r\n",
                "self.onmessage = e => self.postMessage({ echo: e.data }); self.postMessage({ ready: true });",
            );
        }
        let html = r#"<!doctype html><body><script>
            window.__stepDone = false;
            window.__realmOk = false;
            window.__afterDetach = 0;
            window.__startOnce = () => {
                window.__stepDone = false;
                const f = document.createElement('iframe');
                document.body.appendChild(f);
                window.__cur = f;
                const cw = f.contentWindow;
                const w = new cw.Worker('/worker.js');
                window.__curWorker = w;
                w.onmessage = e => {
                    if (!window.__stepDone) {
                        window.__realmOk = (e instanceof cw.MessageEvent)
                            && !(e instanceof window.MessageEvent)
                            && (e.data instanceof cw.Object)
                            && !(e.data instanceof window.Object)
                            && e.data.ready === true;
                        window.__stepDone = true;
                    } else {
                        window.__afterDetach++;
                    }
                };
            };
        </script></body>"#;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    // Run 20 sequential child-realm worker lifecycles (> MAX_WORKERS = 16)
    // WITHOUT calling worker.terminate(), relying solely on iframe removal teardown.
    for i in 0..20 {
        page.eval("window.__startOnce()");
        let start = Instant::now();
        while page.eval("window.__stepDone") != "true"
            && start.elapsed() < Duration::from_secs(5)
        {
            page.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            page.eval("window.__stepDone + '|' + window.__realmOk"),
            "true|true",
            "iteration {i}: child worker must deliver MessageEvent in child realm and not exhaust MAX_WORKERS"
        );
        // Remove the iframe without terminating the worker manually, then post to the stale handle.
        page.eval("window.__cur.remove(); window.__curWorker.postMessage('late');");
        page.tick();
    }
    assert_eq!(
        page.eval("window.__afterDetach"),
        "0",
        "detached child realm workers must never deliver messages after iframe removal"
    );
    drop(root_srv);
}

#[test]
fn child_indexeddb_results_and_databases_use_child_realm_prototypes() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r#"<!doctype html><body><script>
            window.__idbDone = false;
            window.__idbResult = 'pending';
            const f = document.createElement('iframe');
            document.body.appendChild(f);
            const cw = f.contentWindow;
            const req = cw.indexedDB.open('realm_test_db', 1);
            let upgradeOk = false;
            req.onupgradeneeded = e => {
                const db = req.result;
                const tx = req.transaction;
                upgradeOk = (e instanceof cw.IDBVersionChangeEvent)
                    && !(e instanceof window.IDBVersionChangeEvent)
                    && (db instanceof cw.IDBDatabase)
                    && !(db instanceof window.IDBDatabase)
                    && (tx instanceof cw.IDBTransaction)
                    && !(tx instanceof window.IDBTransaction);
                const store = db.createObjectStore('items', { keyPath: 'id' });
                store.put({ id: 1, nums: [10, 20] });
            };
            req.onsuccess = async () => {
                const db = req.result;
                const dbOk = (db instanceof cw.IDBDatabase) && !(db instanceof window.IDBDatabase);
                const tx = db.transaction('items', 'readonly');
                const txOk = (tx instanceof cw.IDBTransaction) && !(tx instanceof window.IDBTransaction);
                const getReq = tx.objectStore('items').get(1);
                const val = await new Promise((resolve, reject) => {
                    getReq.onsuccess = () => resolve(getReq.result);
                    getReq.onerror = () => reject(getReq.error);
                });
                const valOk = (val instanceof cw.Object)
                    && !(val instanceof window.Object)
                    && (val.nums instanceof cw.Array)
                    && !(val.nums instanceof window.Array)
                    && val.nums[0] === 10
                    && val.nums[1] === 20;
                const dbs = await cw.indexedDB.databases();
                const dbsOk = (dbs instanceof cw.Array)
                    && !(dbs instanceof window.Array)
                    && dbs.some(d => d && d.name === 'realm_test_db');
                db.close();
                window.__idbResult = [upgradeOk, dbOk, txOk, valOk, dbsOk].join('|');
                window.__idbDone = true;
            };
            req.onerror = () => {
                window.__idbResult = 'error:' + req.error;
                window.__idbDone = true;
            };
        </script></body>"#;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    let start = Instant::now();
    while page.eval("window.__idbDone") != "true" && start.elapsed() < Duration::from_secs(5) {
        page.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        page.eval("window.__idbResult"),
        "true|true|true|true|true",
        "IndexedDB open/upgrade/transaction/get/databases must construct results in the owning child realm"
    );
    drop(root_srv);
}

#[test]
fn child_layout_metrics_work_synchronously_and_after_paint() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:320px;height:180px;border:0"></iframe>
            <script>
              const f = document.getElementById('f');
              f.srcdoc = `<!doctype html><body style="margin:0">
                <div id="box" style="width:140px;height:64px;padding:10px;border:5px solid #000"></div>
                <script>
                  const b = document.getElementById('box');
                  const r = b.getBoundingClientRect();
                  window.__syncMetrics = [
                    b.offsetWidth,
                    b.offsetHeight,
                    b.clientWidth,
                    b.clientHeight,
                    Math.round(r.width),
                    Math.round(r.height),
                  ].join('|');
                <\/script>
              </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    // 1. Synchronous metrics read inside child inline script before first paint.
    assert_eq!(
        page.eval("document.getElementById('f').contentWindow.__syncMetrics"),
        "170|94|160|84|170|94",
        "child layout metrics must work synchronously before first paint"
    );

    // 2. Post-paint metrics published from visual mirror + dynamic style resize.
    assert_eq!(
        page.eval(
            r#"
            (() => {
                const b = document.getElementById('f').contentDocument.getElementById('box');
                const afterPaint = [b.offsetWidth, b.offsetHeight, b.clientWidth, b.clientHeight].join(',');
                b.style.width = '200px';
                const afterResize = [b.offsetWidth, b.clientWidth, Math.round(b.getBoundingClientRect().width)].join(',');
                return afterPaint + '|' + afterResize;
            })()
            "#
        ),
        "170,94,160,84|230,220,230",
        "child layout metrics must remain published after paint and update synchronously on resize"
    );
    drop(root_srv);
}

#[test]
fn programmatic_form_state_changes_invalidate_visual_mirror() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:240px;height:140px;border:0"></iframe>
            <script>
              const f = document.getElementById('f');
              f.srcdoc = `<!doctype html><body style="margin:0;background:#ffffff">
                <input id="inp" type="text" style="display:block;width:180px;height:36px;margin:0;padding:4px;border:1px solid #444;color:#000;background:#fff">
                <input id="cb" type="checkbox" style="display:block;width:28px;height:28px;margin:8px">
              </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    let snapshot_region = |page: &Page, y0: usize, y1: usize| -> Vec<u32> {
        let (x0, base_y) = page.frame_point("f", 0.0, 0.0);
        let x0 = x0 as usize;
        let base_y = base_y as usize;
        let stride = page.app.painter.width as usize;
        let mut out = Vec::new();
        for dy in y0..y1 {
            let row = (base_y + dy) * stride;
            for dx in 0..180 {
                out.push(page.app.painter.pixels[row + x0 + dx] & 0xffffff);
            }
        }
        out
    };

    let before_inp = snapshot_region(&page, 4, 34);
    let before_cb = snapshot_region(&page, 44, 82);

    // Assign .value and .checked programmatically WITHOUT mutating attributes or text nodes.
    page.eval(
        r#"
        (() => {
            const d = document.getElementById('f').contentDocument;
            d.getElementById('inp').value = 'MMMMMMMM';
            d.getElementById('cb').checked = true;
        })()
        "#,
    );
    page.tick();

    let after_inp = snapshot_region(&page, 4, 34);
    let after_cb = snapshot_region(&page, 44, 82);
    assert_ne!(
        before_inp, after_inp,
        "programmatic input.value assignment must invalidate and repaint visual mirror"
    );
    assert_ne!(
        before_cb, after_cb,
        "programmatic checkbox.checked assignment must invalidate and repaint visual mirror"
    );
    drop(root_srv);
}

#[test]
fn live_mirror_default_value_writes_reach_child_document_like_chrome_159() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:240px;height:140px;border:0"></iframe>
            <script>
              const f = document.getElementById('f');
              f.srcdoc = '<!doctype html><body><input id="inp"><textarea id="ta"></textarea></body>';
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });
    let mut page = Page::open(&base);
    page.tick();
    page.eval(
        r#"
        (() => {
            const d = document.getElementById('f').contentDocument;
            d.getElementById('inp').defaultValue = 'x';
            d.getElementById('ta').defaultValue = 'y';
        })()
        "#,
    );
    page.tick();
    assert_eq!(
        page.eval(
            "(() => { const d = document.getElementById('f').contentDocument; const i = d.getElementById('inp'); const t = d.getElementById('ta'); return [i.defaultValue, i.value, i.getAttribute('value'), t.defaultValue, t.value, t.textContent].join('|'); })()"
        ),
        "x|x|x|y|y|y"
    );
    drop(root_srv);
}

#[test]
fn child_adopted_stylesheets_render_and_update_in_visual_mirror() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:200px;height:160px;border:0"></iframe>
            <script>
              const f = document.getElementById('f');
              f.srcdoc = `<!doctype html><body style="margin:0">
                <div id="host"></div>
                <script>
                  const docSheet = new CSSStyleSheet();
                  docSheet.replaceSync('body { margin: 0; background: #1488cc; }');
                  document.adoptedStyleSheets = [docSheet];
                  window.__docSheet = docSheet;

                  const host = document.getElementById('host');
                  const sr = host.attachShadow({ mode: 'open' });
                  sr.innerHTML = '<div class="box"></div>';
                  const shadowSheet = new CSSStyleSheet();
                  shadowSheet.replaceSync('.box { width: 80px; height: 80px; background: #ee6622; }');
                  sr.adoptedStyleSheets = [shadowSheet];
                  window.__shadowSheet = shadowSheet;
                <\/script>
              </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    assert_eq!(
        page.frame_pixel("f", 150.0, 100.0),
        0x1488cc,
        "document.adoptedStyleSheets in child realm must render in visual mirror"
    );
    assert_eq!(
        page.frame_pixel("f", 40.0, 40.0),
        0xee6622,
        "shadowRoot.adoptedStyleSheets in child realm must render in visual mirror"
    );

    // Mutate constructed sheets in place without any DOM tree edits.
    page.eval(
        r##"
        (() => {
            const cw = document.getElementById('f').contentWindow;
            cw.__docSheet.replaceSync('body { margin: 0; background: #22aa55; }');
            cw.__shadowSheet.replaceSync('.box { width: 80px; height: 80px; background: #9933cc; }');
        })()
        "##,
    );
    page.tick();

    assert_eq!(
        page.frame_pixel("f", 150.0, 100.0),
        0x22aa55,
        "replaceSync on child document adopted stylesheet must invalidate and repaint visual mirror"
    );
    assert_eq!(
        page.frame_pixel("f", 40.0, 40.0),
        0x9933cc,
        "replaceSync on child shadowRoot adopted stylesheet must invalidate and repaint visual mirror"
    );
    drop(root_srv);
}

#[test]
fn child_window_scroll_routes_to_child_mirror_without_scrolling_parent() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0;height:2400px">
            <iframe id="f" style="display:block;width:200px;height:120px;border:0"></iframe>
            <script>
              const f = document.getElementById('f');
              f.srcdoc = `<!doctype html><body style="margin:0">
                <div style="height:200px;background:#cc2233"></div>
                <div style="height:200px;background:#22bb55"></div>
                <div style="height:200px;background:#3355dd"></div>
              </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();
    assert_eq!(page.frame_pixel("f", 50.0, 50.0), 0xcc2233);

    // 1. Child scrollTo must scroll ONLY the child iframe surface, NOT the scrollable parent page.
    page.eval("document.getElementById('f').contentWindow.scrollTo(0, 220);");
    page.tick();
    assert_eq!(
        page.eval(
            r#"
            (() => {
                const f = document.getElementById('f');
                return [
                    Math.round(window.scrollY),
                    Math.round(f.contentWindow.scrollY),
                    Math.round(f.contentDocument.documentElement.scrollTop),
                ].join('|');
            })()
            "#
        ),
        "0|220|220",
        "child window.scrollTo must update child scrollY/scrollTop while keeping parent scrollY at 0"
    );
    assert_eq!(page.app.cur_tab().scroll_y, 0.0);
    assert_eq!(
        page.frame_pixel("f", 50.0, 50.0),
        0x22bb55,
        "child window.scrollTo must repaint visual mirror at the child's new scroll offset"
    );

    // 2. Child scrollBy must advance the child scroll further without moving the parent.
    page.eval("document.getElementById('f').contentWindow.scrollBy(0, 200);");
    page.tick();
    assert_eq!(
        page.eval("Math.round(window.scrollY) + '|' + Math.round(document.getElementById('f').contentWindow.scrollY)"),
        "0|420"
    );
    assert_eq!(page.app.cur_tab().scroll_y, 0.0);
    assert_eq!(
        page.frame_pixel("f", 50.0, 50.0),
        0x3355dd,
        "child window.scrollBy must advance visual mirror to the third band"
    );
    drop(root_srv);
}

#[test]
fn child_document_cookie_assignment_updates_shared_cookie_jar_and_requests() {
    let (base, root_srv) = server(4, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        if req.starts_with("GET /echo-cookie ") {
            let cookie_hdr = req
                .lines()
                .find(|l| l.to_ascii_lowercase().starts_with("cookie:"))
                .map(|l| l[7..].trim())
                .unwrap_or("");
            return response(
                "200 OK",
                "Content-Type: text/plain; charset=utf-8\r\n",
                cookie_hdr,
            );
        }
        let html = r#"<!doctype html><body>
            <iframe id="blank"></iframe>
            <iframe id="sd"></iframe>
            <script>
              window.__cookieDone = false;
              window.__cookieRes = 'pending';
              const fBlank = document.getElementById('blank');
              const fSd = document.getElementById('sd');
              fSd.srcdoc = '<!doctype html><script>document.cookie = "from_srcdoc=xyz789; path=/";<\/script>';
              fBlank.contentDocument.cookie = 'from_blank=abc123; path=/';

              // Detached iframe document must neither read nor write cookies.
              const tmp = document.createElement('iframe');
              document.body.appendChild(tmp);
              const deadDoc = tmp.contentDocument;
              tmp.remove();
              deadDoc.cookie = 'ghost=bad; path=/';
              window.__deadCookie = deadDoc.cookie;

              fSd.addEventListener('load', async () => {
                  const hasBoth = s => s.includes('from_blank=abc123') && s.includes('from_srcdoc=xyz789') && !s.includes('ghost=bad');
                  const resp = await fBlank.contentWindow.fetch('/echo-cookie');
                  const wire = await resp.text();
                  window.__cookieRes = [
                      hasBoth(document.cookie),
                      hasBoth(fBlank.contentDocument.cookie),
                      hasBoth(fSd.contentDocument.cookie),
                      hasBoth(wire),
                      window.__deadCookie === '',
                  ].join('|');
                  window.__cookieDone = true;
              });
            </script></body>"#;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    let start = Instant::now();
    while page.eval("window.__cookieDone") != "true" && start.elapsed() < Duration::from_secs(5) {
        page.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        page.eval("window.__cookieRes"),
        "true|true|true|true|true",
        "in-heap child document.cookie assignments must update the shared same-origin cookie jar and wire requests"
    );
    drop(root_srv);
}

#[test]
fn nested_in_heap_srcdoc_with_external_script_delays_outer_load() {
    let (base, root_srv) = server(4, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        if req.starts_with("GET /inner-script.js ") {
            std::thread::sleep(Duration::from_millis(25));
            return response(
                "200 OK",
                "Content-Type: application/javascript; charset=utf-8\r\n",
                "window.__innerReady = true; top.__events.push('inner-script');",
            );
        }
        let html = r#"<!doctype html><body>
            <iframe id="outer"></iframe>
            <script>
              window.__events = [];
              const outer = document.getElementById('outer');
              outer.addEventListener('load', () => {
                  window.__events.push('outer-iframe-load');
              });
              outer.srcdoc = `<!doctype html><body>
                <iframe id="inner" srcdoc='<!doctype html><script src="/inner-script.js"><\/script><script>window.addEventListener("load", () => top.__events.push("inner-window-load"));<\/script>'></iframe>
                <script>
                  window.addEventListener('load', () => {
                      const inner = document.getElementById('inner');
                      top.__events.push('outer-window-load:' + !!(inner && inner.contentWindow && inner.contentWindow.__innerReady));
                  });
                <\/script>
              </body>`;
            </script></body>"#;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    let start = Instant::now();
    while !page.eval("window.__events.includes('outer-iframe-load')").eq("true")
        && start.elapsed() < Duration::from_secs(5)
    {
        page.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        page.eval("window.__events.join(',')"),
        "inner-script,inner-window-load,outer-window-load:true,outer-iframe-load",
        "outer in-heap window.load and iframe.load must wait for nested in-heap documents to finish loading"
    );
    drop(root_srv);
}

#[test]
fn adopted_custom_element_preserves_original_definition_and_callbacks() {
    let mut rt = runtime("<!doctype html><body></body>");
    let res = eval(
        &mut rt,
        r#"
        (() => {
            const log = [];
            let childCalls = 0;

            class ParentBadge extends HTMLElement {
                static get observedAttributes() { return ['label']; }
                connectedCallback() { log.push('parent:connected'); }
                disconnectedCallback() { log.push('parent:disconnected'); }
                adoptedCallback(oldDoc, newDoc) {
                    log.push('parent:adopted:' + (oldDoc === document) + ':' + (newDoc === f.contentDocument));
                }
                attributeChangedCallback(name, oldVal, newVal) {
                    log.push('parent:attr:' + name + ':' + oldVal + '->' + newVal);
                }
            }
            customElements.define('x-badge', ParentBadge);

            const f = document.createElement('iframe');
            document.body.appendChild(f);
            const cw = f.contentWindow;
            const cd = f.contentDocument;

            // Define a distinct <x-badge> in the child realm's registry.
            cw.__onChild = () => { childCalls++; };
            cw.eval(`
                class ChildBadge extends HTMLElement {
                    static get observedAttributes() { return ['label']; }
                    constructor() { super(); window.__onChild(); }
                    connectedCallback() { window.__onChild(); }
                    disconnectedCallback() { window.__onChild(); }
                    attributeChangedCallback() { window.__onChild(); }
                }
                customElements.define('x-badge', ChildBadge);
                window.ChildBadge = ChildBadge;
            `);

            // Create and connect in parent -> upgraded with ParentBadge.
            const el = document.createElement('x-badge');
            document.body.appendChild(el);

            // Adopt & move into child document -> must keep ParentBadge definition & callbacks!
            cd.body.appendChild(el);
            el.setAttribute('label', 'v2');
            el.remove();

            return [
                el instanceof ParentBadge,
                !(el instanceof cw.ChildBadge),
                childCalls === 0,
                log.join(','),
            ].join('|');
        })()
        "#,
    );
    assert_eq!(
        res,
        "true|true|true|parent:connected,parent:disconnected,parent:adopted:true:true,parent:connected,parent:attr:label:null->v2,parent:disconnected",
        "already-upgraded custom element adopted into an in-heap iframe must retain its original definition and callbacks"
    );
}

#[test]
fn child_synchronous_layout_retains_loaded_external_stylesheets() {
    let (base, root_srv) = server(4, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        if req.starts_with("GET /child.css ") {
            return response(
                "200 OK",
                "Content-Type: text/css; charset=utf-8\r\n",
                ".box { width: 184px; height: 72px; padding: 8px; background: #2288aa; }",
            );
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:320px;height:200px;border:0"></iframe>
            <script>
              const f = document.getElementById('f');
              f.srcdoc = '<!doctype html><head><link rel="stylesheet" href="/child.css"></head><body style="margin:0"><div id="box" class="box"></div><div id="sib"></div></body>';
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    let start = Instant::now();
    while page.eval("document.getElementById('f').contentDocument.getElementById('box').offsetWidth")
        != "200"
        && start.elapsed() < Duration::from_secs(5)
    {
        page.tick();
        std::thread::sleep(Duration::from_millis(5));
    }

    // Mutate child DOM (invalidating layout cache) and synchronously read geometry BEFORE next paint.
    let sync_after_mutation = page.eval(
        r#"
        (() => {
            const cd = document.getElementById('f').contentDocument;
            cd.getElementById('sib').textContent = 'mutated-before-paint';
            const b = cd.getElementById('box');
            const r = b.getBoundingClientRect();
            return [b.offsetWidth, b.offsetHeight, b.clientWidth, Math.round(r.width)].join('|');
        })()
        "#,
    );
    assert_eq!(
        sync_after_mutation,
        "200|88|200|200",
        "synchronous child reflow after DOM mutation must preserve loaded external stylesheets"
    );
    drop(root_srv);
}

#[test]
fn child_web_animations_render_and_persist_forwards_in_visual_mirror() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:160px;height:160px;border:0"></iframe>
            <script>
              const f = document.getElementById('f');
              f.srcdoc = '<!doctype html><body style="margin:0"><div id="box" style="width:120px;height:120px;background:#cc2222"></div></body>';
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();
    assert_eq!(page.frame_pixel("f", 60.0, 60.0), 0xcc2222);

    page.eval(
        r##"
        (() => {
            const cw = document.getElementById('f').contentWindow;
            const box = document.getElementById('f').contentDocument.getElementById('box');
            cw.__anim = box.animate(
                [{ backgroundColor: '#cc2222' }, { backgroundColor: '#22aa55' }],
                { duration: 25, fill: 'forwards' }
            );
        })()
        "##,
    );
    let start = Instant::now();
    while page.eval("document.getElementById('f').contentWindow.__anim.playState") != "finished"
        && start.elapsed() < Duration::from_secs(5)
    {
        page.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    page.tick();
    assert_eq!(
        page.eval("document.getElementById('f').contentWindow.__anim.playState"),
        "finished"
    );
    assert_eq!(
        page.frame_pixel("f", 60.0, 60.0),
        0x22aa55,
        "finished fill:forwards Web Animation in child realm must paint in visual mirror"
    );
    drop(root_srv);
}

#[test]
fn gc_reclaims_discarded_child_realms_even_with_dom_listeners_canvas_and_animations() {
    let mut rt = runtime("<!doctype html><body></body>");
    eval(
        &mut rt,
        r#"
        for (let i = 0; i < 20; i++) {
            const f = document.createElement('iframe');
            document.body.appendChild(f);
            const cw = f.contentWindow;
            const cd = f.contentDocument;
            cw.eval(`
                document.addEventListener('DOMContentLoaded', () => {});
                document.body.addEventListener('click', () => {});
                window.addEventListener('message', () => {});
                const c = document.createElement('canvas');
                c.width = 16; c.height = 16;
                document.body.appendChild(c);
                const ctx = c.getContext('2d');
                ctx.fillRect(0, 0, 10, 10);
                const sh = new CSSStyleSheet();
                sh.replaceSync('body { color: red; }');
                document.adoptedStyleSheets = [sh];
                document.body.animate([{ opacity: 1 }, { opacity: 0.5 }], { duration: 5000, fill: 'forwards' });
            `);
            f.remove();
        }
        "#,
    );
    rt.collect_garbage();
    assert_eq!(rt.active_child_realm_count(), 0);
    assert_eq!(
        rt.live_realm_count(),
        1,
        "discarded child realms with DOM listeners, canvas contexts, adopted stylesheets, and animations must be GC-reclaimed"
    );

    // Verify a genuinely retained detached child element still keeps its listener alive across GC,
    // and releasing that reference lets GC reclaim the realm cleanly.
    eval(
        &mut rt,
        r#"
        window.__detachedClicks = 0;
        (() => {
            const f = document.createElement('iframe');
            document.body.appendChild(f);
            const btn = f.contentDocument.createElement('button');
            f.contentDocument.body.appendChild(btn);
            btn.addEventListener('click', () => { window.__detachedClicks++; });
            window.__keptBtn = btn;
            f.remove();
        })();
        "#,
    );
    rt.collect_garbage();
    assert_eq!(rt.live_realm_count(), 2);
    assert_eq!(
        eval(&mut rt, "window.__keptBtn.dispatchEvent(new Event('click')); window.__detachedClicks"),
        "1"
    );
    eval(&mut rt, "window.__keptBtn = null;");
    rt.collect_garbage();
    assert_eq!(rt.live_realm_count(), 1);
}

#[test]
fn child_media_query_changes_track_child_viewport_independently_of_parent() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r#"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:200px;height:150px;border:0"></iframe>
            <script>
              const f = document.getElementById('f');
              f.srcdoc = `<!doctype html><script>
                window.__mqChanges = [];
                window.__mql = matchMedia('(max-width: 300px)');
                window.__mql.addEventListener('change', e => {
                    window.__mqChanges.push(
                        e.matches + ':' +
                        (e instanceof window.MediaQueryListEvent) + ':' +
                        !(e instanceof parent.MediaQueryListEvent)
                    );
                });
              <\/script>`;
            </script></body>"#;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();
    page.tick();

    // Child is 200px inside an 800px parent: must match (max-width: 300px) with zero spurious change events.
    assert_eq!(
        page.eval("(() => { const cw = document.getElementById('f').contentWindow; return cw.__mql.matches + '|' + cw.__mqChanges.join(','); })()"),
        "true|",
        "child matchMedia must evaluate against child viewport and not fire spurious changes from parent width"
    );

    // Resize ONLY the iframe wider than 300px -> change event must fire in child realm.
    page.eval("document.getElementById('f').style.width = '400px';");
    page.tick();
    page.tick();
    assert_eq!(
        page.eval("(() => { const cw = document.getElementById('f').contentWindow; return cw.__mql.matches + '|' + cw.__mqChanges.join(','); })()"),
        "false|false:true:true",
        "widening only the iframe must fire MediaQueryList change event in child realm"
    );

    // Shrink iframe back below 300px -> change event must fire again with matches=true.
    page.eval("document.getElementById('f').style.width = '220px';");
    page.tick();
    page.tick();
    assert_eq!(
        page.eval("(() => { const cw = document.getElementById('f').contentWindow; return cw.__mql.matches + '|' + cw.__mqChanges.join(','); })()"),
        "true|false:true:true,true:true:true"
    );
    drop(root_srv);
}

#[test]
fn child_resize_and_intersection_observers_receive_live_child_geometry() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r#"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:240px;height:120px;border:0"></iframe>
            <script>
              const f = document.getElementById('f');
              f.srcdoc = `<!doctype html><body style="margin:0">
                <div id="box" style="width:150px;height:60px"></div>
                <div style="height:300px"></div>
                <div id="below" style="width:100px;height:50px"></div>
                <script>
                  window.__roLog = [];
                  window.__ioMap = {};
                  window.__realmOk = true;
                  const box = document.getElementById('box');
                  const below = document.getElementById('below');
                  const ro = new ResizeObserver(entries => {
                      for (const e of entries) {
                          if (!(e instanceof window.ResizeObserverEntry) || (e instanceof parent.ResizeObserverEntry)) {
                              window.__realmOk = false;
                          }
                          window.__roLog.push(Math.round(e.contentRect.width) + 'x' + Math.round(e.contentRect.height));
                      }
                  });
                  ro.observe(box);
                  const io = new IntersectionObserver(entries => {
                      for (const e of entries) {
                          if (!(e instanceof window.IntersectionObserverEntry) || (e instanceof parent.IntersectionObserverEntry)) {
                              window.__realmOk = false;
                          }
                          window.__ioMap[e.target.id] = e.isIntersecting;
                      }
                  });
                  io.observe(box);
                  io.observe(below);
                <\/script>
              </body>`;
            </script></body>"#;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();
    page.tick();

    assert_eq!(
        page.eval(
            r#"
            (() => {
                const cw = document.getElementById('f').contentWindow;
                return [cw.__realmOk, cw.__roLog.join(','), cw.__ioMap.box, cw.__ioMap.below].join('|');
            })()
            "#
        ),
        "true|150x60|true|false",
        "child ResizeObserver and IntersectionObserver must see live child geometry and child viewport"
    );

    // Resize #box and scroll child viewport down to #below.
    page.eval(
        r#"
        (() => {
            const f = document.getElementById('f');
            f.contentDocument.getElementById('box').style.width = '190px';
            f.contentWindow.scrollTo(0, 320);
        })()
        "#,
    );
    page.tick();
    page.tick();

    assert_eq!(
        page.eval(
            r#"
            (() => {
                const cw = document.getElementById('f').contentWindow;
                return [cw.__realmOk, cw.__roLog.join(','), cw.__ioMap.box, cw.__ioMap.below].join('|');
            })()
            "#
        ),
        "true|150x60,190x60|false|true",
        "child ResizeObserver and IntersectionObserver must reflect child element resize and child scroll"
    );
    drop(root_srv);
}

#[test]
fn child_fragment_navigations_record_session_history_and_support_back_forward() {
    let mut rt = runtime("<!doctype html><body></body>");
    eval(
        &mut rt,
        r#"
        const f = document.createElement('iframe');
        document.body.appendChild(f);
        window.__f = f;
        const cw = f.contentWindow;
        cw.__hashes = [];
        cw.__pops = 0;
        cw.addEventListener('hashchange', e => cw.__hashes.push(e.oldURL + '->' + e.newURL));
        cw.addEventListener('popstate', () => cw.__pops++);
        cw.location.hash = '#one';
        cw.location.assign('#two');
        cw.location.replace('#two-r');
        "#,
    );
    assert_eq!(
        eval(
            &mut rt,
            "window.__f.contentWindow.history.length + '|' + window.__f.contentWindow.location.hash + '|' + window.location.hash"
        ),
        "3|#two-r|"
    );

    eval(&mut rt, "window.__f.contentWindow.history.back();");
    tick_rt(&mut rt, 5);
    assert_eq!(eval(&mut rt, "window.__f.contentWindow.location.hash"), "#one");

    eval(&mut rt, "window.__f.contentWindow.history.back();");
    tick_rt(&mut rt, 5);
    assert_eq!(eval(&mut rt, "window.__f.contentWindow.location.hash"), "");

    eval(&mut rt, "window.__f.contentWindow.history.forward();");
    tick_rt(&mut rt, 5);
    assert_eq!(
        eval(&mut rt, "window.__f.contentWindow.location.hash + '|' + window.__f.contentWindow.__pops + '|' + window.__f.contentWindow.__hashes.length"),
        "#one|3|6",
        "child fragment navigations must record session history entries and replay hashchange/popstate on back/forward"
    );
}

#[test]
fn visual_mirror_preserves_inert_script_nodes_for_structural_css_selectors() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:200px;height:140px;border:0"></iframe>
            <script>
              const f = document.getElementById('f');
              f.srcdoc = `<!doctype html><style>
                body { margin: 0; }
                p { width: 100px; height: 80px; margin: 0; background: #cc2222; }
                p:nth-child(2) { width: 140px; background: #22aa55; }
                div:has(> script) > p { height: 110px; }
              </style><body><div><script type="application/json">{"k":1}<\/script><p id="p">Text</p></div></body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    assert_eq!(
        page.frame_pixel("f", 50.0, 50.0),
        0x22aa55,
        "visual mirror must preserve inert <script> nodes so structural selectors like p:nth-child(2) match"
    );
    assert_eq!(
        page.eval("(() => { const p = document.getElementById('f').contentDocument.getElementById('p'); return p.offsetWidth + '|' + p.offsetHeight; })()"),
        "140|110",
        "child layout must preserve inert <script> nodes for :nth-child and :has(> script) selectors"
    );
    drop(root_srv);
}

#[test]
fn inline_event_handler_checks_csp_in_target_node_realm() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        // Parent document has NO CSP; child declares restrictive <meta> CSP blocking inline handlers.
        let html = r#"<!doctype html><body>
            <button id="parentBtn" onclick="window.__parentRan = true">P</button>
            <iframe id="f"></iframe>
            <script>
              const f = document.getElementById('f');
              f.srcdoc = `<!doctype html><head>
                <meta http-equiv="Content-Security-Policy" content="script-src 'nonce-ok'">
              </head><body>
                <button id="childBtn" onclick="window.__childRan = true">C</button>
              </body>`;
            </script></body>"#;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    // Dispatch click on the child button FROM the unrestricted parent realm:
    // child's meta CSP MUST still block its inline `onclick` attribute!
    let res = page.eval(
        r#"
        (() => {
            const pBtn = document.getElementById('parentBtn');
            const f = document.getElementById('f');
            const cBtn = f.contentDocument.getElementById('childBtn');
            pBtn.click();
            cBtn.click();
            cBtn.dispatchEvent(new Event('click', { bubbles: true }));
            return [
                window.__parentRan === true,
                f.contentWindow.__childRan === undefined,
            ].join('|');
        })()
        "#,
    );
    assert_eq!(
        res,
        "true|true",
        "inline event handler CSP must be evaluated in the target node's own realm"
    );
    drop(root_srv);
}

#[test]
fn visual_mirror_publishes_image_completion_natural_size_and_load_event() {
    let (base, root_srv) = server(4, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        if req.starts_with("GET /dot.svg ") {
            return response(
                "200 OK",
                "Content-Type: image/svg+xml\r\n",
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="12"><rect width="16" height="12" fill="#22aa55"/></svg>"##,
            );
        }
        let html = r#"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:160px;height:120px;border:0"></iframe>
            <script>
              const f = document.getElementById('f');
              f.srcdoc = `<!doctype html><body style="margin:0">
                <img id="im" src="/dot.svg" style="display:block">
                <script>
                  window.__imgLoads = 0;
                  window.__imgEvRealmOk = false;
                  const im = document.getElementById('im');
                  im.addEventListener('load', e => {
                      window.__imgLoads++;
                      window.__imgEvRealmOk = (e instanceof window.Event) && !(e instanceof parent.Event);
                  });
                <\/script>
              </body>`;
            </script></body>"#;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    let start = Instant::now();
    while page.eval("document.getElementById('f').contentDocument.getElementById('im').complete")
        != "true"
        && start.elapsed() < Duration::from_secs(5)
    {
        page.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    page.tick();

    assert_eq!(
        page.eval(
            r#"
            (() => {
                const f = document.getElementById('f');
                const im = f.contentDocument.getElementById('im');
                const cw = f.contentWindow;
                return [
                    im.complete,
                    im.naturalWidth,
                    im.naturalHeight,
                    im.currentSrc.endsWith('/dot.svg'),
                    cw.__imgLoads,
                    cw.__imgEvRealmOk,
                ].join('|');
            })()
            "#
        ),
        "true|16|12|true|1|true",
        "visual mirror must publish image selection, natural dimensions, complete state, and load event back to live child <img>"
    );
    drop(root_srv);
}

#[test]
fn child_element_scroll_offsets_sync_bidirectionally_with_visual_mirror() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:200px;height:160px;border:0"></iframe>
            <script>
              const f = document.getElementById('f');
              f.srcdoc = `<!doctype html><body style="margin:0">
                <div id="sc" style="width:160px;height:100px;overflow-y:auto">
                  <div style="height:120px;background:#cc2233"></div>
                  <div style="height:120px;background:#22bb55"></div>
                </div>
              </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();
    assert_eq!(page.frame_pixel("f", 50.0, 50.0), 0xcc2233);

    // 1. Programmatic element scrollTop in child realm must repaint visual mirror at scrolled offset.
    page.eval("document.getElementById('f').contentDocument.getElementById('sc').scrollTop = 130;");
    page.tick();
    assert_eq!(
        page.eval("Math.round(document.getElementById('f').contentDocument.getElementById('sc').scrollTop)"),
        "130"
    );
    assert_eq!(
        page.frame_pixel("f", 50.0, 50.0),
        0x22bb55,
        "child element scrollTop must route into visual mirror elem_scroll_y"
    );

    // 2. Mouse wheel over the scrolled child container in the visual mirror must sync back to live scrollTop.
    let (wx, wy) = page.frame_point("f", 50.0, 50.0);
    page.app.handle_event(
        WindowEvent::MouseWheel {
            delta_x: 0.0,
            delta_y: 120.0,
            x: wx,
            y: wy,
            modifiers: Modifiers::default(),
        },
        &mut page.win,
    );
    page.tick();
    let after_wheel: i32 = page
        .eval("Math.round(document.getElementById('f').contentDocument.getElementById('sc').scrollTop)")
        .parse()
        .unwrap();
    assert!(
        after_wheel < 130,
        "wheel scroll on child overflow container in visual mirror must sync back to live scrollTop (got {after_wheel})"
    );
    drop(root_srv);
}

#[test]
fn child_range_and_select_controls_preserve_native_keyboard_actions() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r#"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:240px;height:160px;border:0"></iframe>
            <script>
              const f = document.getElementById('f');
              f.srcdoc = `<!doctype html><body style="margin:0">
                <input id="rng" type="range" min="0" max="100" step="10" value="50" style="display:block;width:180px;height:36px;margin:0">
                <select id="sel" style="display:block;width:180px;height:36px;margin:0">
                  <option value="a">A</option>
                  <option value="b">B</option>
                  <option value="c">C</option>
                </select>
                <script>
                  window.__rngLog = [];
                  window.__selLog = [];
                  const rng = document.getElementById('rng');
                  const sel = document.getElementById('sel');
                  rng.addEventListener('input', () => window.__rngLog.push('i:' + rng.value));
                  rng.addEventListener('change', () => window.__rngLog.push('c:' + rng.value));
                  sel.addEventListener('input', () => window.__selLog.push('i:' + sel.value));
                  sel.addEventListener('change', () => window.__selLog.push('c:' + sel.value));
                <\/script>
              </body>`;
            </script></body>"#;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    // 1. Focus child <input type="range"> and step with ArrowRight, End, Home.
    let (rx, ry) = page.frame_point("f", 90.0, 18.0);
    page.click_at(rx, ry);
    // Reset value explicitly after click (click may have dragged thumb) so keyboard stepping is deterministic.
    page.eval("(() => { const r = document.getElementById('f').contentDocument.getElementById('rng'); r.value = '50'; document.getElementById('f').contentWindow.__rngLog = []; })()");
    page.press_key(Key::Right, "ArrowRight", 39);
    page.press_key(Key::End, "End", 35);
    page.press_key(Key::Home, "Home", 36);
    page.tick();

    assert_eq!(
        page.eval("(() => { const f = document.getElementById('f'); return f.contentDocument.getElementById('rng').value + '|' + f.contentWindow.__rngLog.join(','); })()"),
        "0|i:60,c:60,i:100,c:100,i:0,c:0",
        "focused child range input must support native arrow/Home/End stepping and input/change events"
    );

    // 2. Focus child <select>, dismiss its native popup with Escape, and navigate options with ArrowDown, End, Home.
    let (sx, sy) = page.frame_point("f", 90.0, 54.0);
    page.click_at(sx, sy);
    assert!(page.app.cur_tab().select_popup.is_some());
    page.press_key(Key::Escape, "Escape", 27);
    assert!(page.app.cur_tab().select_popup.is_none());
    page.press_key(Key::Down, "ArrowDown", 40);
    page.press_key(Key::End, "End", 35);
    page.press_key(Key::Home, "Home", 36);
    page.tick();

    assert_eq!(
        page.eval("(() => { const f = document.getElementById('f'); return f.contentDocument.getElementById('sel').value + '|' + f.contentWindow.__selLog.join(','); })()"),
        "a|i:b,c:b,i:c,c:c,i:a,c:a",
        "focused child select must support native arrow/Home/End option navigation and input/change events"
    );
    drop(root_srv);
}

#[test]
fn sandboxed_in_heap_iframe_blocks_top_navigation_link_click() {
    let (base, root_srv) = server(4, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        if req.starts_with("GET /allowed-top ") {
            return response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                "<!doctype html><body><div id='dest'>reached-top</div></body>",
            );
        }
        if req.starts_with("GET /hijacked ") {
            return response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                "<!doctype html><body><div id='dest'>hijacked</div></body>",
            );
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="blocked" sandbox="allow-same-origin" style="display:block;width:160px;height:60px;border:0"></iframe>
            <iframe id="nestedOuter" sandbox="allow-same-origin" style="display:block;width:160px;height:60px;border:0"></iframe>
            <iframe id="scriptBlocked" sandbox="allow-same-origin allow-scripts" style="display:block;width:160px;height:20px;border:0"></iframe>
            <iframe id="allowed" sandbox="allow-same-origin allow-top-navigation-by-user-activation" style="display:block;width:160px;height:60px;border:0"></iframe>
            <script>
              document.getElementById('blocked').srcdoc =
                '<!doctype html><body style="margin:0"><a target="_top" href="/hijacked" style="display:block;width:160px;height:60px;background:#cc2222">B</a></body>';
              document.getElementById('nestedOuter').srcdoc =
                '<!doctype html><body style="margin:0"><iframe sandbox="allow-same-origin allow-top-navigation" style="display:block;width:160px;height:60px;border:0" srcdoc=\'<!doctype html><body style="margin:0"><a target="_top" href="/hijacked" style="display:block;width:160px;height:60px;background:#cc6622">N</a></body>\'></iframe></body>';
              document.getElementById('scriptBlocked').srcdoc =
                '<!doctype html><script>try { top.location.href = "/hijacked"; top.__scriptTopNav = "allowed"; } catch (e) { top.__scriptTopNav = e.name || "err"; }<\/script>';
              document.getElementById('allowed').srcdoc =
                '<!doctype html><body style="margin:0"><a target="_top" href="/allowed-top" style="display:block;width:160px;height:60px;background:#22aa55">A</a></body>';
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();
    assert_eq!(
        page.eval("window.__scriptTopNav"),
        "SecurityError",
        "sandboxed child without allow-top-navigation must not navigate top via script"
    );

    // 1. Click <a target="_top"> in sandbox="allow-same-origin" (scripts disabled): must be blocked.
    let (bx, by) = page.frame_point("blocked", 40.0, 30.0);
    page.click_at(bx, by);
    for _ in 0..8 {
        page.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        page.app.cur_tab().url.path == "/" || page.app.cur_tab().url.path.is_empty(),
        "sandboxed iframe without allow-top-navigation must block <a target=_top> (url={})",
        page.app.cur_tab().url
    );

    // 2. Click <a target="_top"> in nested iframe whose outer ancestor denies top navigation: must be blocked.
    let (nx, ny) = page.frame_point("nestedOuter", 40.0, 30.0);
    page.click_at(nx, ny);
    for _ in 0..8 {
        page.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        page.app.cur_tab().url.path == "/" || page.app.cur_tab().url.path.is_empty(),
        "ancestor sandbox without allow-top-navigation must block nested <a target=_top> (url={})",
        page.app.cur_tab().url
    );

    // 3. Click <a target="_top"> with allow-top-navigation-by-user-activation: must succeed.
    let (ax, ay) = page.frame_point("allowed", 40.0, 30.0);
    page.click_at(ax, ay);
    let start = Instant::now();
    while page.app.cur_tab().url.path != "/allowed-top" && start.elapsed() < Duration::from_secs(5)
    {
        page.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(page.app.cur_tab().url.path, "/allowed-top");
    drop(root_srv);
}

#[test]
fn child_srcdoc_waits_for_load_blocking_images_and_stylesheets_before_load() {
    let (base, root_srv) = server(6, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        if req.starts_with("GET /slow.css ") {
            std::thread::sleep(Duration::from_millis(30));
            return response(
                "200 OK",
                "Content-Type: text/css; charset=utf-8\r\n",
                "#box { width: 175px; height: 40px; background: #11aa55; }",
            );
        }
        if req.starts_with("GET /slow.svg ") {
            std::thread::sleep(Duration::from_millis(30));
            return response(
                "200 OK",
                "Content-Type: image/svg+xml\r\n",
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="18"><rect width="24" height="18" fill="#3366cc"/></svg>"##,
            );
        }
        let html = r#"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:240px;height:140px;border:0"></iframe>
            <script>
              window.__log = [];
              window.__done = false;
              const f = document.getElementById('f');
              f.addEventListener('load', () => {
                  const cd = f.contentDocument;
                  const im = cd.getElementById('im');
                  const box = cd.getElementById('box');
                  window.__log.push(
                      'iframe-load:' + im.complete + ':' + im.naturalWidth + 'x' + im.naturalHeight + ':' + box.offsetWidth
                  );
                  window.__done = true;
              });
              f.srcdoc = `<!doctype html><head>
                <link rel="stylesheet" href="/slow.css">
                <script>
                  document.addEventListener('DOMContentLoaded', () => top.__log.push('dcl'));
                  window.addEventListener('load', () => {
                      const im = document.getElementById('im');
                      const box = document.getElementById('box');
                      const w = getComputedStyle(box).width;
                      top.__log.push(
                          'win-load:' + im.complete + ':' + im.naturalWidth + 'x' + im.naturalHeight + ':' + w + ':' + box.offsetWidth
                      );
                  });
                <\/script>
              </head><body style="margin:0">
                <div id="box"></div>
                <img id="im" src="/slow.svg">
              </body>`;
            </script></body>"#;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    let start = Instant::now();
    while page.eval("window.__done") != "true" && start.elapsed() < Duration::from_secs(5) {
        page.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        page.eval("window.__log.join('|')"),
        "dcl|win-load:true:24x18:175px:175|iframe-load:true:24x18:175",
        "child window.load and iframe.load must wait for parser-inserted images and external stylesheets to finish loading"
    );
    drop(root_srv);
}

#[test]
fn visual_mirror_transfers_and_updates_live_video_surfaces() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:120px;height:90px;border:0"></iframe>
            <script>
              const f = document.getElementById('f');
              f.srcdoc = '<!doctype html><body style="margin:0"><video id="v" style="display:block;width:100px;height:80px"></video></body>';
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    // Locate the live `<video id="v">` node inside the in-heap child document and
    // publish an advancing video frame directly into `doc.media_surfaces` (as `play()` does).
    let (frame_nid, video_nid) = {
        let js = page.app.cur_tab().js.as_ref().unwrap();
        let frame_nid = js
            .doc
            .nodes
            .iter()
            .find_map(|n| {
                js.doc
                    .as_element(n.id)
                    .filter(|e| e.tag_name == "iframe" && e.get_attr("id") == Some("f"))
                    .map(|_| n.id)
            })
            .unwrap();
        let video_nid = js
            .doc
            .nodes
            .iter()
            .find_map(|n| {
                js.doc
                    .as_element(n.id)
                    .filter(|e| e.tag_name == "video" && e.get_attr("id") == Some("v"))
                    .map(|_| n.id)
            })
            .unwrap();
        (frame_nid, video_nid)
    };

    let solid_rgba = |r: u8, g: u8, b: u8| -> std::sync::Arc<[u8]> {
        let mut buf = Vec::with_capacity(16 * 16 * 4);
        for _ in 0..(16 * 16) {
            buf.extend_from_slice(&[r, g, b, 255]);
        }
        std::sync::Arc::from(buf)
    };

    let ver_before = page
        .app
        .cur_tab()
        .js
        .as_ref()
        .unwrap()
        .in_heap_frame_live_version(frame_nid)
        .unwrap()
        .1;
    {
        let js = page.app.cur_tab_mut().js.as_mut().unwrap();
        js.doc.media_surfaces.insert(
            video_nid,
            ferrum_html::dom::MediaSurface {
                width: 16,
                height: 16,
                rgba: Some(solid_rgba(0x22, 0xbb, 0x44)),
                gpu_overlay: true,
                duration: 10.0,
                time: 0.5,
                buffered: 5.0,
                playing: true,
                muted: false,
                failed: false,
                tainted: false,
            },
        );
    }
    let ver_after_frame1 = page
        .app
        .cur_tab()
        .js
        .as_ref()
        .unwrap()
        .in_heap_frame_live_version(frame_nid)
        .unwrap()
        .1;
    assert_ne!(
        ver_before, ver_after_frame1,
        "live_subdoc_version must invalidate when a child video's MediaSurface updates"
    );
    let snap = page
        .app
        .cur_tab()
        .js
        .as_ref()
        .unwrap()
        .clone_in_heap_frame_doc(frame_nid)
        .unwrap();
    assert_eq!(snap.doc.media_surfaces.len(), 1);
    assert!(
        !snap.doc.media_surfaces.values().next().unwrap().gpu_overlay,
        "cloned mirror MediaSurface must clear gpu_overlay for CPU surface painting"
    );

    page.tick();
    assert_eq!(
        page.frame_pixel("f", 50.0, 40.0),
        0x22bb44,
        "visual mirror must display live child video frames"
    );

    // Advance to a second video frame WITHOUT any DOM mutation and verify mirror updates.
    {
        let js = page.app.cur_tab_mut().js.as_mut().unwrap();
        js.doc.media_surfaces.insert(
            video_nid,
            ferrum_html::dom::MediaSurface {
                width: 16,
                height: 16,
                rgba: Some(solid_rgba(0x22, 0x66, 0xdd)),
                gpu_overlay: false,
                duration: 10.0,
                time: 1.5,
                buffered: 5.0,
                playing: true,
                muted: false,
                failed: false,
                tainted: false,
            },
        );
    }
    let ver_after_frame2 = page
        .app
        .cur_tab()
        .js
        .as_ref()
        .unwrap()
        .in_heap_frame_live_version(frame_nid)
        .unwrap()
        .1;
    assert_ne!(ver_after_frame1, ver_after_frame2);
    page.tick();
    assert_eq!(
        page.frame_pixel("f", 50.0, 40.0),
        0x2266dd,
        "visual mirror must repaint subsequent live child video frames"
    );
    drop(root_srv);
}

#[test]
fn clicking_inside_in_heap_iframe_focuses_embedding_iframe_in_parent_document() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r#"<!doctype html><body style="margin:0">
            <input id="pin" style="display:block;width:120px;height:30px;margin:0">
            <iframe id="outer" style="display:block;width:200px;height:120px;border:0"></iframe>
            <script>
              const outer = document.getElementById('outer');
              outer.srcdoc = `<!doctype html><body style="margin:0">
                <iframe id="inner" style="display:block;width:180px;height:100px;border:0"
                  srcdoc='<!doctype html><body style="margin:0"><input id="cin" style="display:block;width:140px;height:36px;margin:0"></body>'></iframe>
              </body>`;
            </script></body>"#;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    // Click the nested child <input id="cin"> inside outer -> inner.
    let (cx, cy) = page.frame_point("outer", 60.0, 18.0);
    page.click_at(cx, cy);
    page.tick();

    assert_eq!(
        page.eval(
            r#"
            (() => {
                const outer = document.getElementById('outer');
                const inner = outer.contentDocument.getElementById('inner');
                const cin = inner.contentDocument.getElementById('cin');
                return [
                    inner.contentDocument.activeElement === cin,
                    outer.contentDocument.activeElement === inner,
                    document.activeElement === outer,
                    document.querySelector('iframe:focus') === outer,
                    outer.contentDocument.querySelector('iframe:focus') === inner,
                    inner.contentDocument.querySelector('input:focus') === cin,
                ].join('|');
            })()
            "#
        ),
        "true|true|true|true|true|true",
        "focusing an input inside nested in-heap iframes must expose each enclosing iframe as activeElement and :focus"
    );

    // Click parent <input id="pin"> to move focus out of the iframe chain.
    let (px, py) = page.frame_point("pin", 40.0, 15.0);
    page.click_at(px, py);
    page.tick();
    assert_eq!(
        page.eval(
            r#"
            (() => {
                const pin = document.getElementById('pin');
                const outer = document.getElementById('outer');
                const inner = outer.contentDocument.getElementById('inner');
                return [
                    document.activeElement === pin,
                    outer.contentDocument.activeElement === outer.contentDocument.body,
                    inner.contentDocument.activeElement === inner.contentDocument.body,
                ].join('|');
            })()
            "#
        ),
        "true|true|true",
        "moving focus to the parent document must clear descendant iframe focus"
    );
    drop(root_srv);
}

#[test]
fn document_open_erases_previous_document_and_window_event_listeners() {
    let mut rt = runtime("<!doctype html><body></body>");
    let res = eval(
        &mut rt,
        r#"
        (() => {
            const f = document.createElement('iframe');
            document.body.appendChild(f);
            const cw = f.contentWindow;
            const cd = f.contentDocument;

            let oldDcl = 0;
            let oldWinLoad = 0;
            let oldOnLoad = 0;
            let oldDocClick = 0;
            cd.addEventListener('DOMContentLoaded', () => { oldDcl++; });
            cw.addEventListener('load', () => { oldWinLoad++; });
            cw.onload = () => { oldOnLoad++; };
            cd.onclick = () => { oldDocClick++; };

            // Explicit document.open() must erase all prior document & window listeners/handlers.
            cd.open();
            let newDcl = 0;
            let newWinLoad = 0;
            cd.addEventListener('DOMContentLoaded', () => { newDcl++; });
            cw.addEventListener('load', () => { newWinLoad++; });
            cd.write('<p id="v1">first</p>');
            cd.close();
            cd.dispatchEvent(new cw.Event('click'));

            // Implicit document.open() via write() on a closed document must erase those too.
            cd.write('<p id="v2">second</p>');
            cd.close();

            return [
                oldDcl,
                oldWinLoad,
                oldOnLoad,
                oldDocClick,
                newDcl,
                newWinLoad,
                cd.getElementById('v2') !== null,
            ].join('|');
        })()
        "#,
    );
    assert_eq!(
        res,
        "0|0|0|0|1|1|true",
        "document.open() must clear previous document and window event listeners and on* handlers"
    );
}

#[test]
fn child_mutation_observer_delivers_records_with_child_realm_prototypes() {
    let mut rt = runtime("<!doctype html><body></body>");
    let _ = eval(
        &mut rt,
        r#"
        const f = document.createElement('iframe');
        document.body.appendChild(f);
        const cw = f.contentWindow;
        const cd = f.contentDocument;
        window.__moResult = 'pending';

        const obs = new cw.MutationObserver((records, observer) => {
            window.__moResult = [
                records instanceof cw.Array,
                !(records instanceof window.Array),
                records.length === 1,
                records[0] instanceof cw.MutationRecord,
                !(records[0] instanceof window.MutationRecord),
                records[0].addedNodes instanceof cw.NodeList,
                !(records[0].addedNodes instanceof window.NodeList),
                records[0].removedNodes instanceof cw.NodeList,
                observer === obs,
                observer instanceof cw.MutationObserver,
            ].join('|');
        });
        obs.observe(cd.body, { childList: true });
        cd.body.appendChild(cd.createElement('span'));
        "#,
    );
    rt.drain_microtasks();
    assert_eq!(
        eval(&mut rt, "window.__moResult"),
        "true|true|true|true|true|true|true|true|true|true",
        "MutationObserver delivery must allocate records, MutationRecord, and NodeList in the observer's realm"
    );
}

#[test]
fn child_modal_dialog_stack_is_preserved_in_visual_mirror_and_paints_top_layer() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:200px;height:160px;border:0"></iframe>
            <script>
              const f = document.getElementById('f');
              f.srcdoc = `<!doctype html><head><style>
                body { margin: 0; background: #eeeeee; }
                .clip { width: 20px; height: 20px; overflow: hidden; }
                dialog { width: 160px; height: 120px; background: #cc2222; border: 0; padding: 0; margin: 0; }
                dialog:modal { background: #22aa44; }
              </style></head><body>
                <div class="clip"><dialog id="dlg">hi</dialog></div>
              </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();
    assert_eq!(page.frame_pixel("f", 100.0, 80.0), 0xeeeeee);

    // Open modal dialog in child realm -> mirror must preserve `modal_dialogs` stack,
    // match `:modal`, and paint in the top layer unclipped by `.clip`.
    page.eval("document.getElementById('f').contentDocument.getElementById('dlg').showModal()");
    let frame_nid = {
        let js = page.app.cur_tab().js.as_ref().unwrap();
        js.doc
            .nodes
            .iter()
            .find_map(|n| {
                js.doc
                    .as_element(n.id)
                    .filter(|e| e.tag_name == "iframe" && e.get_attr("id") == Some("f"))
                    .map(|_| n.id)
            })
            .unwrap()
    };
    let snap = page
        .app
        .cur_tab()
        .js
        .as_ref()
        .unwrap()
        .clone_in_heap_frame_doc(frame_nid)
        .unwrap();
    assert_eq!(
        snap.doc.modal_dialogs.len(),
        1,
        "visual mirror snapshot must copy and remap the child's modal_dialogs stack"
    );

    page.tick();
    assert_eq!(
        page.frame_pixel("f", 100.0, 80.0),
        0x22aa44,
        "child showModal() dialog must match :modal and escape ancestor overflow:hidden in visual mirror"
    );

    // Close modal dialog -> mirror must remove it from modal_dialogs and repaint background.
    page.eval("document.getElementById('f').contentDocument.getElementById('dlg').close()");
    let snap_closed = page
        .app
        .cur_tab()
        .js
        .as_ref()
        .unwrap()
        .clone_in_heap_frame_doc(frame_nid)
        .unwrap();
    assert!(snap_closed.doc.modal_dialogs.is_empty());
    page.tick();
    assert_eq!(page.frame_pixel("f", 100.0, 80.0), 0xeeeeee);
    drop(root_srv);
}

#[test]
fn slow_child_external_script_does_not_block_unrelated_parent_ordered_scripts() {
    use std::sync::{Arc, Condvar, Mutex};

    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let srv_gate = Arc::clone(&gate);
    let (base, root_srv) = server(5, move |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        if req.starts_with("GET /slow-child.js ") {
            let (lock, cvar) = &*srv_gate;
            let open = lock.lock().unwrap();
            let _ = cvar.wait_timeout_while(open, Duration::from_secs(4), |flag| !*flag);
            return response(
                "200 OK",
                "Content-Type: application/javascript; charset=utf-8\r\n",
                "top.__order.push('slow-child');",
            );
        }
        if req.starts_with("GET /fast-parent.js ") {
            return response(
                "200 OK",
                "Content-Type: application/javascript; charset=utf-8\r\n",
                "window.__order.push('fast-parent');",
            );
        }
        if req.starts_with("GET /fast-sib.js ") {
            return response(
                "200 OK",
                "Content-Type: application/javascript; charset=utf-8\r\n",
                "top.__order.push('fast-sib');",
            );
        }
        let html = r#"<!doctype html><body>
            <iframe id="slow"></iframe>
            <iframe id="sib"></iframe>
            <script>window.__order = [];</script>
            </body>"#;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.eval(
        r#"
        (() => {
            document.getElementById('slow').srcdoc =
                '<!doctype html><script src="/slow-child.js"><\/script>';
            document.getElementById('sib').srcdoc =
                '<!doctype html><script src="/fast-sib.js"><\/script>';
            const ps = document.createElement('script');
            ps.async = false;
            ps.src = '/fast-parent.js';
            document.body.appendChild(ps);
        })()
        "#,
    );
    // Tick one step at a time (without waiting for overall `is_loading()` to settle)
    // so we observe parent & sibling ordered scripts running while `/slow-child.js` is still blocked.
    let start = Instant::now();
    while page.eval("window.__order.includes('fast-parent') && window.__order.includes('fast-sib')")
        != "true"
        && start.elapsed() < Duration::from_secs(2)
    {
        page.app.tick(&mut page.win);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        page.eval("window.__order.includes('fast-parent') + '|' + window.__order.includes('fast-sib') + '|' + window.__order.includes('slow-child')"),
        "true|true|false",
        "a slow child external script must not head-of-line block ordered scripts in parent or sibling documents"
    );

    // Release slow-child.js and confirm it still finishes cleanly.
    {
        let (lock, cvar) = &*gate;
        *lock.lock().unwrap() = true;
        cvar.notify_all();
    }
    page.tick();
    assert_eq!(page.eval("window.__order.includes('slow-child')"), "true");
    drop(root_srv);
}

#[test]
fn child_document_has_focus_tracks_active_browsing_context_chain() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r#"<!doctype html><body style="margin:0">
            <input id="pin" style="display:block;width:120px;height:30px;margin:0">
            <iframe id="a" style="display:block;width:200px;height:90px;border:0"></iframe>
            <iframe id="b" style="display:block;width:200px;height:60px;border:0"></iframe>
            <script>
              document.getElementById('a').srcdoc = `<!doctype html><body style="margin:0">
                <iframe id="a2" style="display:block;width:180px;height:70px;border:0"
                  srcdoc='<!doctype html><body style="margin:0"><input id="a2in" style="display:block;width:140px;height:36px;margin:0"></body>'></iframe>
              </body>`;
              document.getElementById('b').srcdoc =
                '<!doctype html><body style="margin:0"><input id="bin" style="display:block;width:140px;height:36px;margin:0"></body>';
            </script></body>"#;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    let state = |page: &mut Page| {
        page.eval(
            r#"
            (() => {
                const a = document.getElementById('a');
                const a2 = a.contentDocument.getElementById('a2');
                const b = document.getElementById('b');
                return [
                    document.hasFocus(),
                    a.contentDocument.hasFocus(),
                    a2.contentDocument.hasFocus(),
                    b.contentDocument.hasFocus(),
                ].join('|');
            })()
            "#,
        )
    };

    // Initial state: top-level document has focus, none of the iframes do.
    assert_eq!(
        state(&mut page),
        "true|false|false|false",
        "unfocused child iframes must report document.hasFocus() === false"
    );

    // Click inside nested grandchild a -> a2: main, a, and a2 have focus; sibling b does not.
    let (ax, ay) = page.frame_point("a", 50.0, 18.0);
    page.click_at(ax, ay);
    page.tick();
    assert_eq!(
        state(&mut page),
        "true|true|true|false",
        "focusing a grandchild iframe must grant hasFocus() along its ancestor chain only"
    );

    // Click inside sibling b: main and b have focus; a and a2 lose focus.
    let (bx, by) = page.frame_point("b", 50.0, 18.0);
    page.click_at(bx, by);
    page.tick();
    assert_eq!(
        state(&mut page),
        "true|false|false|true",
        "moving focus to a sibling iframe must clear hasFocus() on the previous iframe chain"
    );

    // Click parent input: only main has focus.
    let (px, py) = page.frame_point("pin", 40.0, 15.0);
    page.click_at(px, py);
    page.tick();
    assert_eq!(state(&mut page), "true|false|false|false");
    drop(root_srv);
}

#[test]
fn child_element_request_fullscreen_and_exit_work_with_host_and_mirror() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:200px;height:140px;border:0"></iframe>
            <iframe id="denied" allow="fullscreen 'none'" style="display:block;width:40px;height:20px;border:0"></iframe>
            <script>
              const f = document.getElementById('f');
              f.srcdoc = `<!doctype html><head><style>
                body { margin: 0; background: #eeeeee; }
                #fsbox { width: 140px; height: 90px; background: #cc2222; }
                #fsbox:fullscreen { background: #22aa55; }
              </style></head><body>
                <div id="fsbox"></div>
                <script>
                  window.__fsStatus = 'init';
                  window.__fsEvents = 0;
                  document.addEventListener('fullscreenchange', () => { window.__fsEvents++; });
                  document.getElementById('fsbox').addEventListener('click', () => {
                      document.getElementById('fsbox').requestFullscreen()
                          .then(() => { window.__fsStatus = 'ok'; })
                          .catch(e => { window.__fsStatus = 'err:' + e; });
                  });
                <\/script>
              </body>`;
              document.getElementById('denied').srcdoc = '<!doctype html><body></body>';
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    assert_eq!(
        page.eval("document.getElementById('f').contentDocument.fullscreenEnabled + '|' + document.getElementById('denied').contentDocument.fullscreenEnabled"),
        "true|false",
        "fullscreenEnabled must recognize active child documents and honor allow=\"fullscreen 'none'\""
    );

    // Trusted click on `#fsbox` inside the visual mirror triggers `requestFullscreen()`.
    let (fx, fy) = page.frame_point("f", 50.0, 40.0);
    page.click_at(fx, fy);
    page.tick();

    assert_eq!(
        page.eval(
            r#"
            (() => {
                const f = document.getElementById('f');
                const cd = f.contentDocument;
                const box = cd.getElementById('fsbox');
                return [
                    f.contentWindow.__fsStatus,
                    cd.fullscreenElement === box,
                    cd.fullscreen,
                    document.fullscreenElement === f,
                    document.fullscreen,
                    f.contentWindow.__fsEvents >= 1,
                ].join('|');
            })()
            "#
        ),
        "ok|true|true|true|true|true",
        "child requestFullscreen() must resolve, populate child & parent fullscreenElement, and fire fullscreenchange"
    );
    assert!(
        page.app
            .cur_tab()
            .js
            .as_ref()
            .unwrap()
            .fullscreen_element()
            .is_some(),
        "host Tab runtime must see the embedding iframe as fullscreen_element()"
    );
    assert_eq!(
        page.eval("document.getElementById('f').contentDocument.getElementById('fsbox').matches(':fullscreen') + '|' + document.getElementById('f').matches(':fullscreen')"),
        "true|true",
        ":fullscreen selector must match both the fullscreen child element and its embedding iframe"
    );
    assert_eq!(
        page.eval("getComputedStyle(document.getElementById('f').contentDocument.getElementById('fsbox')).backgroundColor"),
        "rgb(34, 170, 85)"
    );
    assert_eq!(
        page.frame_pixel("f", 50.0, 40.0),
        0x22aa55,
        "visual mirror must preserve child fullscreen state and match :fullscreen CSS"
    );

    // Exit fullscreen from the child document.
    page.eval(
        "window.__exitStatus = 'pending'; document.getElementById('f').contentDocument.exitFullscreen().then(() => { window.__exitStatus = 'ok'; });",
    );
    page.tick();
    assert_eq!(
        page.eval(
            r#"
            (() => {
                const f = document.getElementById('f');
                return [
                    window.__exitStatus,
                    f.contentDocument.fullscreenElement === null,
                    document.fullscreenElement === null,
                ].join('|');
            })()
            "#
        ),
        "ok|true|true"
    );
    assert!(
        page.app
            .cur_tab()
            .js
            .as_ref()
            .unwrap()
            .fullscreen_element()
            .is_none()
    );
    drop(root_srv);
}

#[test]
fn child_pointer_capture_routes_moves_and_release_outside_iframe() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:160px;height:120px;border:0"></iframe>
            <div id="outside" style="width:400px;height:200px;background:#dddddd"></div>
            <script>
              const f = document.getElementById('f');
              f.srcdoc = `<!doctype html><body style="margin:0">
                <div id="drag" style="width:120px;height:90px;background:#4477cc"></div>
                <script>
                  window.__pcLog = [];
                  const drag = document.getElementById('drag');
                  drag.addEventListener('pointerdown', e => {
                      try {
                          drag.setPointerCapture(e.pointerId);
                          window.__pcLog.push('down:' + e.pointerId + ':' + drag.hasPointerCapture(e.pointerId));
                      } catch (err) {
                          window.__pcLog.push('err:' + (err.name || err));
                      }
                  });
                  drag.addEventListener('gotpointercapture', e => {
                      window.__pcLog.push('got:' + e.pointerId + ':' + (e instanceof window.Event));
                  });
                  drag.addEventListener('pointermove', e => {
                      if (e.clientX > 160) {
                          window.__pcLog.push('move-out:' + Math.round(e.clientX));
                      }
                  });
                  drag.addEventListener('pointerup', e => {
                      window.__pcLog.push('up:' + Math.round(e.clientX));
                  });
                  drag.addEventListener('lostpointercapture', e => {
                      window.__pcLog.push('lost:' + e.pointerId + ':' + drag.hasPointerCapture(e.pointerId));
                  });
                <\/script>
              </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    let (dx, dy) = page.frame_point("f", 50.0, 40.0);
    let (ox, oy) = page.frame_point("f", 260.0, 180.0);
    let modifiers = Modifiers::default();
    for ev in [
        WindowEvent::MouseMove { x: dx, y: dy, modifiers },
        WindowEvent::MouseDown { button: MouseButton::Left, x: dx, y: dy, modifiers },
        WindowEvent::MouseMove { x: ox, y: oy, modifiers },
        WindowEvent::MouseUp { button: MouseButton::Left, x: ox, y: oy, modifiers },
    ] {
        page.app.handle_event(ev, &mut page.win);
    }
    page.tick();

    assert_eq!(
        page.eval("document.getElementById('f').contentWindow.__pcLog.join('|')"),
        "down:1:true|got:1:true|move-out:260|up:260|lost:1:false",
        "child setPointerCapture must succeed on pointerdown and route outside moves & release back to the capturing child element"
    );
    drop(root_srv);
}

#[test]
fn child_custom_element_defined_state_preserved_and_invalidated_in_visual_mirror() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <x-widget id="parentW"></x-widget>
            <iframe id="f" style="display:block;width:160px;height:120px;border:0"></iframe>
            <script>
              const f = document.getElementById('f');
              f.srcdoc = `<!doctype html><head><style>
                body { margin: 0; background: #eeeeee; }
                x-widget { display: block; width: 120px; height: 80px; background: #22aa55; }
                x-widget:not(:defined) { display: none; }
              </style></head><body>
                <x-widget id="w"></x-widget>
              </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    // Before customElements.define: x-widget matches `:not(:defined)` and is hidden.
    assert_eq!(
        page.frame_pixel("f", 40.0, 40.0),
        0xeeeeee,
        "undefined child custom element must remain hidden under :not(:defined)"
    );

    // Define <x-widget> inside the child realm -> visual mirror must invalidate & match :defined!
    page.eval(
        "(() => { const cw = document.getElementById('f').contentWindow; cw.customElements.define('x-widget', class extends cw.HTMLElement {}); })()",
    );
    let frame_nid = {
        let js = page.app.cur_tab().js.as_ref().unwrap();
        js.doc
            .nodes
            .iter()
            .find_map(|n| {
                js.doc
                    .as_element(n.id)
                    .filter(|e| e.tag_name == "iframe" && e.get_attr("id") == Some("f"))
                    .map(|_| n.id)
            })
            .unwrap()
    };
    let snap = page
        .app
        .cur_tab()
        .js
        .as_ref()
        .unwrap()
        .clone_in_heap_frame_doc(frame_nid)
        .unwrap();
    let mirror_w = snap.doc.get_element_by_id("w").unwrap();
    assert!(
        snap.doc.is_defined_element(mirror_w),
        "cloned mirror snapshot must preserve :defined state of upgraded child custom elements"
    );

    page.tick();
    assert_eq!(
        page.frame_pixel("f", 40.0, 40.0),
        0x22aa55,
        "defining a custom element in a child realm must invalidate the visual mirror and show :defined styling"
    );

    // Parent's own <x-widget> must remain undefined since parent never defined it.
    assert_eq!(
        page.eval("document.getElementById('parentW').matches(':defined')"),
        "false",
        "child customElements.define must not mark parent custom elements as :defined"
    );
    drop(root_srv);
}

#[test]
fn child_keyboard_space_enter_activates_checkbox_submit_and_summary() {
    let submitted = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let submitted_srv = std::sync::Arc::clone(&submitted);
    let (base, root_srv) = server(6, move |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let line = req.lines().next().unwrap_or("");
        if line.starts_with("GET /child-act?") {
            let path = line.split_whitespace().nth(1).unwrap_or("").to_owned();
            submitted_srv.lock().unwrap().push(path);
            return response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                "<!doctype html><body><p id='done'>SUBMITTED</p></body>",
            );
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:300px;height:220px;border:0"></iframe>
            <script>
              const f = document.getElementById('f');
              f.srcdoc = `<!doctype html><body style="margin:0">
                <input id="cb" type="checkbox" style="display:block;width:24px;height:24px">
                <details id="det">
                  <summary id="sum" style="display:block;height:24px">Toggle</summary>
                  <div>Expanded</div>
                </details>
                <form id="frm" action="/child-act" method="get">
                  <input type="hidden" name="k" value="v">
                  <button id="sub" type="submit" style="display:block;width:80px;height:28px">Go</button>
                </form>
                <script>
                  window.__cbChanges = 0;
                  window.__detToggles = 0;
                  document.getElementById('cb').addEventListener('change', () => window.__cbChanges++);
                  document.getElementById('det').addEventListener('toggle', () => window.__detToggles++);
                <\/script>
              </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    // Focus checkbox via script and press Space -> toggles checked and fires change.
    page.eval("document.getElementById('f').contentDocument.getElementById('cb').focus()");
    page.press_key(Key::Space, "Space", 32);
    page.tick();
    assert_eq!(
        page.eval("(() => { const f = document.getElementById('f'); return f.contentDocument.getElementById('cb').checked + '|' + f.contentWindow.__cbChanges; })()"),
        "true|1",
        "Space on focused child checkbox must toggle checked and fire change"
    );

    // Focus <summary> and press Enter -> opens <details> and fires toggle.
    page.eval("document.getElementById('f').contentDocument.getElementById('sum').focus()");
    page.press_key(Key::Enter, "Enter", 13);
    page.tick();
    assert_eq!(
        page.eval("(() => { const f = document.getElementById('f'); return f.contentDocument.getElementById('det').hasAttribute('open') + '|' + f.contentWindow.__detToggles; })()"),
        "true|1",
        "Enter on focused child <summary> must toggle <details open>"
    );

    // Programmatic click() from parent toggles checkbox back off.
    page.eval("document.getElementById('f').contentDocument.getElementById('cb').click()");
    assert_eq!(
        page.eval("document.getElementById('f').contentDocument.getElementById('cb').checked"),
        "false",
        "programmatic click() on live in-heap child checkbox must perform native activation"
    );

    // Focus submit button and press Enter -> submits form inside the child iframe.
    page.eval("document.getElementById('f').contentDocument.getElementById('sub').focus()");
    page.press_key(Key::Enter, "Enter", 13);
    page.tick();
    assert_eq!(
        submitted.lock().unwrap().as_slice(),
        &[String::from("/child-act?k=v")],
        "Enter on focused child submit button must submit the child form"
    );
    assert!(
        page.app.cur_tab().url.to_string().starts_with(&base),
        "parent tab URL must remain unchanged when child form submits"
    );
    drop(root_srv);
}

#[test]
fn child_mirror_tab_and_shift_tab_navigate_focus_order() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <input id="p1" style="display:block;width:120px;height:24px">
            <iframe id="f" style="display:block;width:240px;height:160px;border:0"></iframe>
            <input id="p2" style="display:block;width:120px;height:24px">
            <script>
              const f = document.getElementById('f');
              f.srcdoc = `<!doctype html><body style="margin:0">
                <input id="c1" style="display:block;width:120px;height:24px">
                <button id="c2" style="display:block;width:80px;height:24px">B</button>
                <input id="c3" disabled style="display:block;width:120px;height:24px">
                <input id="c4" tabindex="1" style="display:block;width:120px;height:24px">
              </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    // Click c4 (tabindex="1" -> first in child sequential focus order).
    let (cx, cy) = page.frame_point("f", 30.0, 84.0);
    page.click_at(cx, cy);
    assert_eq!(
        page.eval("document.getElementById('f').contentDocument.activeElement.id"),
        "c4"
    );

    // Tab forward: c4 -> c1 -> c2 (skipping disabled c3) -> exits to parent p2.
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    let send_tab = |p: &mut Page, mods: Modifiers| {
        for e in [
            WindowEvent::KeyDown {
                key: Key::Tab,
                code: "Tab".into(),
                key_code: 9,
                repeat: false,
                modifiers: mods,
            },
            WindowEvent::KeyUp {
                key: Key::Tab,
                code: "Tab".into(),
                key_code: 9,
                modifiers: mods,
            },
        ] {
            p.app.handle_event(e, &mut p.win);
        }
    };

    send_tab(&mut page, Modifiers::default());
    assert_eq!(
        page.eval("document.getElementById('f').contentDocument.activeElement.id"),
        "c1",
        "Tab from tabindex=1 control must move to next focusable child control"
    );
    send_tab(&mut page, Modifiers::default());
    assert_eq!(
        page.eval("document.getElementById('f').contentDocument.activeElement.id"),
        "c2",
        "Tab must advance to button c2"
    );
    send_tab(&mut page, shift);
    assert_eq!(
        page.eval("document.getElementById('f').contentDocument.activeElement.id"),
        "c1",
        "Shift+Tab must reverse focus back to c1"
    );
    send_tab(&mut page, shift);
    assert_eq!(
        page.eval("document.getElementById('f').contentDocument.activeElement.id"),
        "c4",
        "Shift+Tab must reverse back to tabindex=1 control c4"
    );
    // Shift+Tab from first control in child exits to parent control before iframe (p1).
    send_tab(&mut page, shift);
    assert_eq!(
        page.eval("document.activeElement.id"),
        "p1",
        "Shift+Tab from start of child document must step out to preceding parent control"
    );

    // Focus last child control c2 and press Tab -> exits to parent control after iframe (p2).
    page.eval("document.getElementById('f').contentDocument.getElementById('c2').focus()");
    send_tab(&mut page, Modifiers::default());
    assert_eq!(
        page.eval("document.activeElement.id"),
        "p2",
        "Tab from end of child document must step out to following parent control"
    );
    drop(root_srv);
}

#[test]
fn scripted_child_focus_and_sibling_switch_route_keyboard_input() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <input id="p" style="display:block;width:120px;height:24px">
            <iframe id="f1" style="display:block;width:200px;height:60px;border:0"></iframe>
            <iframe id="f2" style="display:block;width:200px;height:60px;border:0"></iframe>
            <script>
              document.getElementById('f1').srcdoc = '<!doctype html><body style="margin:0"><input id="a" style="width:140px;height:24px"></body>';
              document.getElementById('f2').srcdoc = '<!doctype html><body style="margin:0"><input id="b" style="width:140px;height:24px"></body>';
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    // Programmatically focus f1's input without clicking, then type directly.
    page.eval("document.getElementById('f1').contentDocument.getElementById('a').focus()");
    page.tick();
    page.type_char('h');
    page.type_char('i');
    page.tick();
    assert_eq!(
        page.eval("document.getElementById('f1').contentDocument.getElementById('a').value"),
        "hi",
        "programmatically focused child input must receive keyboard typing without a prior click"
    );

    // Click inside f1, then move focus via script to sibling f2 -> typing must go to f2!
    let (x1, y1) = page.frame_point("f1", 30.0, 12.0);
    page.click_at(x1, y1);
    page.eval("document.getElementById('f2').contentDocument.getElementById('b').focus()");
    page.tick();
    page.type_char('o');
    page.type_char('k');
    page.tick();
    assert_eq!(
        page.eval("document.getElementById('f1').contentDocument.getElementById('a').value + '|' + document.getElementById('f2').contentDocument.getElementById('b').value"),
        "hi|ok",
        "scripted focus transfer to a sibling iframe must reroute keyboard input to the new realm"
    );

    // Move focus via script back to parent input -> typing must go to parent!
    page.eval("document.getElementById('p').focus()");
    page.type_char('z');
    assert_eq!(
        page.eval("document.getElementById('p').value + '|' + document.getElementById('f2').contentDocument.getElementById('b').value"),
        "z|ok",
        "scripted focus transfer back to parent input must clear child keyboard routing"
    );
    drop(root_srv);
}

#[test]
fn child_form_resolves_external_form_attribute_in_owning_document() {
    let submitted = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let submitted_srv = std::sync::Arc::clone(&submitted);
    let (base, root_srv) = server(5, move |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let line = req.lines().next().unwrap_or("");
        if line.starts_with("GET /child-ext-form?") {
            let path = line.split_whitespace().nth(1).unwrap_or("").to_owned();
            submitted_srv.lock().unwrap().push(path);
            return response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                "<!doctype html><body>OK</body>",
            );
        }
        let html = r##"<!doctype html><body style="margin:0">
            <form id="shared"><input name="parent_only" value="bad"></form>
            <input id="extcb" type="checkbox">
            <iframe id="f" style="display:block;width:240px;height:120px;border:0"></iframe>
            <script>
              document.getElementById('f').srcdoc = `<!doctype html><body>
                <form id="shared" action="/child-ext-form" method="get">
                  <input form="shared" name="inside" value="ok">
                </form>
                <input id="ext" form="shared" name="external" value="yes">
                <label id="lbl" for="extcb">L</label>
                <input id="extcb" type="checkbox">
              </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    assert_eq!(
        page.eval(
            r#"
            (() => {
                const f = document.getElementById('f');
                const cd = f.contentDocument;
                const form = cd.getElementById('shared');
                const ext = cd.getElementById('ext');
                const fd = new f.contentWindow.FormData(form);
                cd.getElementById('lbl').click();
                return [
                    ext.form === form,
                    form.elements.length,
                    fd.get('inside'),
                    fd.get('external'),
                    fd.get('parent_only') === null,
                    cd.getElementById('extcb').checked,
                    document.getElementById('extcb').checked,
                ].join('|');
            })()
            "#
        ),
        "true|2|ok|yes|true|true|false",
        "child form owner, form.elements, FormData, and label[for] must resolve within the child document"
    );

    page.eval("document.getElementById('f').contentDocument.getElementById('shared').submit()");
    page.tick();
    assert_eq!(
        submitted.lock().unwrap().as_slice(),
        &[String::from("/child-ext-form?inside=ok&external=yes")],
        "submitting child form must include controls linked via form=\"id\" in the child document"
    );
    drop(root_srv);
}

#[test]
fn nested_in_heap_iframe_viewport_syncs_from_parent_realm_layout() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="outer" style="display:block;width:420px;height:300px;border:0"></iframe>
            <script>
              const outer = document.getElementById('outer');
              outer.srcdoc = `<!doctype html><head><style>
                body { margin: 0; }
                iframe.inner { display: block; width: 200px; height: 110px; border: 0; }
              </style></head><body>
                <iframe id="inner" class="inner"></iframe>
                <script>
                  document.getElementById('inner').srcdoc = '<!doctype html><head><style>' +
                    'body { margin: 0; } #box { width: 50px; height: 20px; } ' +
                    '@media (max-width: 220px) { #box { width: 180px; } }' +
                    '</style></head><body><div id="box"></div></body>';
                <\/script>
              </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    assert_eq!(
        page.eval(
            r#"
            (() => {
                const inner = document.getElementById('outer').contentDocument.getElementById('inner');
                const iw = inner.contentWindow;
                const box = inner.contentDocument.getElementById('box');
                return [
                    iw.innerWidth,
                    iw.innerHeight,
                    iw.matchMedia('(max-width: 220px)').matches,
                    iw.getComputedStyle(box).width,
                ].join('|');
            })()
            "#
        ),
        "200|110|true|180px",
        "nested in-heap iframe must inherit its laid-out CSS dimensions from its parent realm layout"
    );

    // Resize the nested iframe via CSS in the outer child realm and confirm live sync.
    assert_eq!(
        page.eval(
            r#"
            (() => {
                const inner = document.getElementById('outer').contentDocument.getElementById('inner');
                inner.style.width = '260px';
                const iw = inner.contentWindow;
                const box = inner.contentDocument.getElementById('box');
                return [
                    iw.innerWidth,
                    iw.matchMedia('(max-width: 220px)').matches,
                    iw.getComputedStyle(box).width,
                ].join('|');
            })()
            "#
        ),
        "260|false|50px",
        "resizing a nested in-heap iframe must immediately update its viewport, matchMedia, and layout"
    );
    drop(root_srv);
}

#[test]
fn child_css_animation_progress_and_completion_survive_unrelated_dom_mutations() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:240px;height:140px;border:0"></iframe>
            <script>
              document.getElementById('f').srcdoc = `<!doctype html><head><style>
                body { margin: 0; background: #ffffff; }
                @keyframes enter { from { background-color: rgb(255, 0, 0); } to { background-color: rgb(0, 200, 0); } }
                @keyframes drift { from { background-color: rgb(0, 0, 255); } to { background-color: rgb(255, 0, 0); } }
                #entrance { width: 80px; height: 60px; background: rgb(0, 0, 200); animation: enter 80ms linear 1 forwards; }
                #ongoing { width: 80px; height: 60px; background: rgb(0, 0, 255); animation: drift 900ms linear 1 forwards; }
              </style></head><body>
                <div id="entrance"></div>
                <div id="ongoing"></div>
                <span id="clock">0</span>
              </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    // Advance time while triggering repeated unrelated DOM mutations in the child
    // (each of which rebuilds the visual mirror snapshot via discover_frames()).
    let mut red_samples = Vec::new();
    for i in 1..=6 {
        std::thread::sleep(Duration::from_millis(65));
        page.eval(&format!(
            "document.getElementById('f').contentDocument.getElementById('clock').textContent = '{i}';"
        ));
        page.app.tick(&mut page.win);
        page.app.render_and_present(&mut page.win);
        let px = page.frame_pixel("f", 20.0, 80.0);
        red_samples.push((px >> 16) & 0xff);
    }

    // By now (~390ms), the 80ms entrance animation must have completed and MUST NOT
    // have restarted back to red on the latest clock DOM mutation.
    let entrance_px = page.frame_pixel("f", 20.0, 20.0);
    let entrance_r = (entrance_px >> 16) & 0xff;
    let entrance_g = (entrance_px >> 8) & 0xff;
    assert!(
        entrance_g >= 180 && entrance_r <= 20,
        "completed 80ms CSS entrance animation must not restart on unrelated DOM mutations (got {entrance_px:#06x})"
    );

    // The 900ms drift animation must have progressed monotonically past start without resetting.
    assert!(
        *red_samples.last().unwrap() > red_samples[0] + 30 && *red_samples.last().unwrap() >= 60,
        "ongoing CSS animation must advance monotonically across mirror snapshot updates (red samples: {red_samples:?})"
    );
    for pair in red_samples.windows(2) {
        assert!(
            pair[1] + 2 >= pair[0],
            "ongoing CSS animation must never reset backward on DOM mutation (red samples: {red_samples:?})"
        );
    }
    drop(root_srv);
}

#[test]
fn child_css_animation_and_transition_lifecycle_events_fire_on_live_nodes() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:200px;height:120px;border:0"></iframe>
            <script>
              document.getElementById('f').srcdoc = `<!doctype html><head><style>
                body { margin: 0; }
                @keyframes pulse { from { opacity: 0.2; } to { opacity: 1; } }
                #anim { width: 60px; height: 40px; background: #22aa55; animation: pulse 60ms linear 1 forwards; }
                #tr { width: 60px; height: 40px; background: #2266cc; opacity: 1; transition: opacity 60ms linear; }
                #tr.fade { opacity: 0.25; }
              </style></head><body>
                <div id="anim"></div>
                <div id="tr"></div>
                <script>
                  window.__events = [];
                  const anim = document.getElementById('anim');
                  anim.addEventListener('animationstart', e => window.__events.push('as:' + e.animationName));
                  anim.addEventListener('animationend', e => window.__events.push('ae:' + e.animationName));
                  const tr = document.getElementById('tr');
                  tr.addEventListener('transitionend', e => window.__events.push('te:' + e.propertyName));
                <\/script>
              </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    // Trigger CSS transition on #tr after initial paint has established baseline style.
    page.eval("document.getElementById('f').contentDocument.getElementById('tr').classList.add('fade')");
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        page.app.tick(&mut page.win);
        page.app.render_and_present(&mut page.win);
        let log = page.eval("document.getElementById('f').contentWindow.__events.join(',')");
        if log.contains("as:pulse") && log.contains("ae:pulse") && log.contains("te:opacity") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "CSS animationstart/animationend/transitionend must forward to live child nodes (got: {log})"
        );
        std::thread::sleep(Duration::from_millis(15));
    }
    drop(root_srv);
}

#[test]
fn child_fragment_navigation_and_location_hash_scroll_child_viewport() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:240px;height:120px;border:0"></iframe>
            <script>
              document.getElementById('f').srcdoc = `<!doctype html><body style="margin:0;background:#ffffff">
                <a id="jump" href="#target" style="display:block;height:30px">Jump</a>
                <div style="height:400px;background:#eeeeee"></div>
                <div id="target" style="height:160px;background:#22aa55">Target</div>
              </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    // Before navigation, top of iframe shows white/light-gray spacer, scrollY == 0.
    assert_eq!(
        page.eval("document.getElementById('f').contentWindow.scrollY"),
        "0"
    );

    // Click fragment link inside child -> must update hash and scroll both live realm and mirror.
    page.eval("document.getElementById('f').contentDocument.getElementById('jump').click()");
    page.tick();
    assert_eq!(
        page.eval("(() => { const w = document.getElementById('f').contentWindow; return w.location.hash + '|' + (w.scrollY >= 400); })()"),
        "#target|true",
        "clicking #fragment link in child must scroll child viewport to #target"
    );
    assert_eq!(
        page.frame_pixel("f", 40.0, 40.0),
        0x22aa55,
        "visual mirror must scroll #target into view after child fragment navigation"
    );

    // Clearing location.hash scrolls back to top (scrollY == 0).
    page.eval("document.getElementById('f').contentWindow.location.hash = ''");
    page.tick();
    assert_eq!(
        page.eval("document.getElementById('f').contentWindow.scrollY"),
        "0",
        "clearing location.hash in child must scroll back to top"
    );

    // Setting location.hash = '#target' scrolls down again, and history.back() returns to top.
    page.eval("document.getElementById('f').contentWindow.location.hash = '#target'");
    page.tick();
    assert_eq!(
        page.eval("document.getElementById('f').contentWindow.scrollY >= 400"),
        "true",
        "setting location.hash in child must scroll child viewport to #target"
    );
    page.eval("document.getElementById('f').contentWindow.history.back()");
    page.tick();
    assert_eq!(
        page.eval("document.getElementById('f').contentWindow.scrollY"),
        "0",
        "history.back() across child fragment entries must restore top scroll position"
    );
    drop(root_srv);
}

#[test]
fn child_window_receives_resize_event_when_iframe_viewport_changes() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:200px;height:120px;border:0"></iframe>
            <script>
              document.getElementById('f').srcdoc = `<!doctype html><body style="margin:0">
                <iframe id="nested" style="display:block;width:50%;height:60px;border:0"></iframe>
                <script>
                  window.__resizes = [];
                  window.addEventListener('resize', () => {
                    window.__resizes.push(window.innerWidth + 'x' + window.innerHeight);
                  });
                  const nested = document.getElementById('nested');
                  nested.srcdoc = '<!doctype html><body><script>' +
                    'window.__nResizes = [];' +
                    'window.addEventListener("resize", () => window.__nResizes.push(window.innerWidth));' +
                    '<' + '/script></body>';
                <\/script>
              </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    // Clear any initial layout sync notifications, then resize outer iframe via CSS.
    page.eval(
        "(() => { const f = document.getElementById('f'); f.contentWindow.__resizes = []; f.contentDocument.getElementById('nested').contentWindow.__nResizes = []; f.style.width = '340px'; f.style.height = '180px'; })()",
    );
    page.tick();

    assert_eq!(
        page.eval(
            r#"
            (() => {
                const f = document.getElementById('f');
                const nw = f.contentDocument.getElementById('nested').contentWindow;
                return [
                    f.contentWindow.__resizes.join(','),
                    nw.innerWidth,
                    nw.__nResizes.includes(170),
                ].join('|');
            })()
            "#
        ),
        "340x180|170|true",
        "resizing an in-heap iframe must fire resize events on both the child window and %-sized nested child windows"
    );
    drop(root_srv);
}

#[test]
fn shadow_hosted_iframes_inside_child_realms_render_in_visual_mirror() {
    let (base, root_srv) = server(4, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        if req.starts_with("GET /shadow-remote ") {
            return response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                "<!doctype html><body style='margin:0;background:#2266dd'><div style='width:100px;height:60px;background:#2266dd'></div></body>",
            );
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="outer" style="display:block;width:240px;height:160px;border:0"></iframe>
            <script>
              document.getElementById('outer').srcdoc = `<!doctype html><body style="margin:0;background:#eeeeee">
                <div id="host"></div>
                <script>
                  const sr = document.getElementById('host').attachShadow({ mode: 'open' });
                  const f1 = document.createElement('iframe');
                  f1.id = 's_inheap';
                  f1.style.cssText = 'display:block;width:120px;height:60px;border:0';
                  f1.srcdoc = '<!doctype html><body style="margin:0;background:#22aa55"></body>';
                  sr.appendChild(f1);

                  const f2 = document.createElement('iframe');
                  f2.id = 's_remote';
                  f2.style.cssText = 'display:block;width:120px;height:60px;border:0';
                  f2.src = '/shadow-remote';
                  sr.appendChild(f2);
                <\/script>
              </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    assert_eq!(
        page.eval("document.getElementById('outer').contentWindow.length"),
        "2",
        "window.length must count connected iframes hosted inside shadow roots"
    );
    assert_eq!(
        page.frame_pixel("outer", 40.0, 25.0),
        0x22aa55,
        "in-heap iframe inside a child shadow root must render its visual mirror"
    );
    assert_eq!(
        page.frame_pixel("outer", 40.0, 85.0),
        0x2266dd,
        "remote iframe inside a child shadow root must receive a remote rendering slot and composite"
    );
    drop(root_srv);
}

#[test]
fn child_geometry_projects_transforms_ancestors_and_sticky_through_child_layout() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:300px;height:200px;border:0"></iframe>
            <script>
              document.getElementById('f').srcdoc = `<!doctype html>
                <style>
                  body { margin: 0; height: 900px; }
                  #moved { width: 40px; height: 20px; transform: translate(100px, 25px); }
                  #anc { transform: translate(80px, 30px); }
                  #nested { width: 20px; height: 20px; }
                  #scroller { width: 120px; height: 60px; overflow: auto; }
                  #in_scroll { margin-top: 50px; width: 30px; height: 20px; transform: translateX(45px); }
                  #sticky { position: sticky; top: 12px; width: 50px; height: 20px; }
                </style>
                <body>
                  <div id="moved"></div>
                  <div id="anc"><div id="nested"></div></div>
                  <div id="scroller">
                    <div id="in_scroll"></div>
                    <div style="height: 200px"></div>
                  </div>
                  <div style="height: 80px"></div>
                  <div id="sticky"></div>
                  <div style="height: 600px"></div>
                </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    assert_eq!(
        page.eval(
            r#"
            (() => {
                const d = document.getElementById('f').contentDocument;
                const w = document.getElementById('f').contentWindow;
                const mr = d.getElementById('moved').getBoundingClientRect();
                const nr = d.getElementById('nested').getBoundingClientRect();
                const sc = d.getElementById('scroller');
                const beforeScrollTop = d.getElementById('in_scroll').getBoundingClientRect().top;
                sc.scrollTop = 40;
                const afterScrollRect = d.getElementById('in_scroll').getBoundingClientRect();
                const stickyBefore = d.getElementById('sticky').getBoundingClientRect().top;
                w.scrollTo(0, 300);
                const stickyAfter = d.getElementById('sticky').getBoundingClientRect().top;
                return [
                    Math.round(mr.left),
                    Math.round(mr.top),
                    Math.round(nr.left),
                    Math.round(nr.top),
                    Math.round(afterScrollRect.left),
                    Math.round(beforeScrollTop - afterScrollRect.top),
                    stickyBefore > 50,
                    Math.round(stickyAfter),
                ].join('|');
            })()
            "#
        ),
        "100|25|80|50|45|40|true|12",
        "child getBoundingClientRect must project transforms, transformed ancestors, sticky elements, and child scroll offsets through the child layout tree"
    );
    drop(root_srv);
}

#[test]
fn child_document_element_and_elements_from_point_hit_test_child_layout() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <div id="parent_banner" style="width:300px;height:40px;background:#ccc"></div>
            <iframe id="f" style="display:block;width:240px;height:160px;border:0"></iframe>
            <script>
              document.getElementById('f').srcdoc = `<!doctype html>
                <style>
                  body { margin: 0; height: 600px; }
                  #under { position: absolute; left: 10px; top: 10px; width: 60px; height: 40px; }
                  #top_box { position: absolute; left: 10px; top: 10px; width: 60px; height: 40px; }
                  #far { position: absolute; left: 10px; top: 240px; width: 60px; height: 40px; }
                  #pic { position: absolute; left: 100px; top: 10px; width: 50px; height: 50px; display: block; }
                </style>
                <body>
                  <div id="under"></div>
                  <div id="top_box"></div>
                  <div id="far"></div>
                  <svg id="pic" viewBox="0 0 50 50"><rect id="svg_r" x="0" y="0" width="50" height="50" fill="red"></rect></svg>
                </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    assert_eq!(
        page.eval(
            r#"
            (() => {
                const f = document.getElementById('f');
                const d = f.contentDocument;
                const w = f.contentWindow;
                const hit1 = d.elementFromPoint(25, 25);
                const stack = d.elementsFromPoint(25, 25).map(e => e.id || e.tagName.toLowerCase());
                const svgHit = d.elementFromPoint(120, 30);
                w.scrollTo(0, 200);
                const scrolledHit = d.elementFromPoint(25, 55);
                const oob = d.elementFromPoint(500, 500);
                const sameEl = hit1 === d.getElementById('top_box');
                const realmEl = hit1 instanceof w.Element;
                f.remove();
                const detachedOne = d.elementFromPoint(25, 25);
                const detachedAll = d.elementsFromPoint(25, 25).length;
                return [
                    hit1 && hit1.id,
                    sameEl,
                    realmEl,
                    stack.slice(0, 2).join(','),
                    svgHit && svgHit.id,
                    scrolledHit && scrolledHit.id,
                    oob === null,
                    detachedOne === null,
                    detachedAll,
                ].join('|');
            })()
            "#
        ),
        "top_box|true|true|top_box,under|svg_r|far|true|true|0",
        "child document elementFromPoint/elementsFromPoint must hit-test child layout with child scroll state and remap to live child nodes"
    );
    drop(root_srv);
}

#[test]
fn wheel_events_dispatch_to_live_child_realm_before_mirror_scroll_and_honor_prevent_default() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0;height:2400px">
            <iframe id="f" style="display:block;width:240px;height:140px;border:0"></iframe>
            <script>
              window.__parentWheel = 0;
              window.addEventListener('wheel', () => { window.__parentWheel++; });
              document.getElementById('f').srcdoc = `<!doctype html>
                <body style="margin:0;height:400px">
                  <div id="pad" style="width:200px;height:120px;background:#eee"></div>
                  <script>
                    window.__log = [];
                    window.__scrolls = 0;
                    window.__block = true;
                    window.__winBlock = false;
                    document.getElementById('pad').addEventListener('wheel', (e) => {
                      window.__log.push(e.target.id + ':' + Math.round(e.deltaY) + ':' + e.cancelable);
                      if (window.__block) e.preventDefault();
                    });
                    window.addEventListener('wheel', (e) => {
                      if (window.__winBlock) e.preventDefault();
                    }, { passive: false });
                    window.addEventListener('scroll', () => { window.__scrolls++; });
                  <\/script>
                </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();
    let (fx, fy) = page.frame_point("f", 40.0, 40.0);

    // 1. Canceled wheel listener on element blocks BOTH child scroll AND parent scroll chaining.
    page.wheel_at(fx, fy, 0.0, 80.0);
    assert_eq!(
        page.eval(
            "(() => { const w = document.getElementById('f').contentWindow; return [w.__log.join(','), w.scrollY, window.scrollY, window.__parentWheel].join('|'); })()"
        ),
        "pad:80:true|0|0|0",
        "canceled wheel event in child realm must block native mirror scroll and parent scroll chaining"
    );

    // 2. Non-canceled wheel event allows child mirror to scroll and syncs scrollY + scroll event.
    page.eval("document.getElementById('f').contentWindow.__block = false");
    page.wheel_at(fx, fy, 0.0, 80.0);
    assert_eq!(
        page.eval(
            "(() => { const w = document.getElementById('f').contentWindow; return [w.__log.length, Math.round(w.scrollY), w.__scrolls > 0, window.scrollY].join('|'); })()"
        ),
        "2|80|true|0",
        "uncanceled wheel event must scroll child mirror, sync child scrollY, and fire child scroll event without moving parent"
    );

    // 3. At scroll boundary, child window-level preventDefault({passive:false}) blocks scroll chaining.
    page.eval(
        "(() => { const w = document.getElementById('f').contentWindow; w.scrollTo(0, 1000); w.__winBlock = true; })()"
    );
    page.tick();
    page.wheel_at(fx, fy, 0.0, 120.0);
    assert_eq!(
        page.eval("window.scrollY"),
        "0",
        "preventDefault on child window wheel listener at scroll boundary must suppress scroll chaining to parent"
    );

    // 4. Without preventDefault at scroll boundary, native scroll chains to parent without duplicate parent wheel event.
    page.eval("document.getElementById('f').contentWindow.__winBlock = false");
    page.wheel_at(fx, fy, 0.0, 120.0);
    assert_eq!(
        page.eval(
            "(() => [window.scrollY > 0, window.__parentWheel].join('|'))()"
        ),
        "true|0",
        "uncanceled wheel at child scroll boundary must chain native scroll to parent without firing a duplicate parent wheel event"
    );
    drop(root_srv);
}

#[test]
fn srcdoc_with_nested_blank_and_sibling_srcdoc_completes_load_lifecycle() {
    let (base, root_srv) = server(4, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        if req.starts_with("GET /slow.js ") {
            std::thread::sleep(Duration::from_millis(80));
            return response(
                "200 OK",
                "Content-Type: application/javascript; charset=utf-8\r\n",
                "window.__slowRan = true;",
            );
        }
        let html = r##"<!doctype html><body>
            <iframe id="outer1"></iframe>
            <iframe id="outer2"></iframe>
            <script>
              window.__o1 = false;
              window.__o2 = false;
              const o1 = document.getElementById('outer1');
              o1.onload = () => { window.__o1 = true; };
              o1.srcdoc = `<!doctype html><body>
                <iframe id="blank1" onload="window.__b1 = true"></iframe>
                <iframe id="sub1" onload="window.__s1 = true" srcdoc="<p>fast</p>"></iframe>
                <script>window.addEventListener('load', () => { window.__w1 = true; });<\/script>
              </body>`;

              const o2 = document.getElementById('outer2');
              o2.onload = () => { window.__o2 = true; };
              o2.srcdoc = `<!doctype html><body>
                <iframe id="blank2" onload="window.__b2 = true"></iframe>
                <iframe id="sub2" onload="window.__s2 = true" srcdoc="<script src='/slow.js'><` + `/script>"></iframe>
                <script>window.addEventListener('load', () => { window.__w2 = true; });<\/script>
              </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    let start = Instant::now();
    while (page.eval("window.__o1 && window.__o2") != "true" || page.app.cur_tab().is_loading())
        && start.elapsed() < Duration::from_secs(5)
    {
        page.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        !page.app.cur_tab().is_loading(),
        "tab must finish loading when srcdoc contains both a nested blank iframe and a sibling srcdoc iframe"
    );
    assert_eq!(
        page.eval(
            r#"
            (() => {
                const w1 = document.getElementById('outer1').contentWindow;
                const w2 = document.getElementById('outer2').contentWindow;
                return [
                    window.__o1,
                    w1.document.readyState,
                    w1.__b1,
                    w1.__s1,
                    w1.__w1,
                    window.__o2,
                    w2.document.readyState,
                    w2.__b2,
                    w2.__s2,
                    w2.__w2,
                    w2.document.getElementById('sub2').contentWindow.__slowRan,
                ].join('|');
            })()
            "#
        ),
        "true|complete|true|true|true|true|complete|true|true|true|true",
        "nested blank iframes alongside sibling srcdoc iframes must complete lifecycle so outer readyState, window.load, and iframe.load all fire"
    );
    drop(root_srv);
}

#[test]
fn child_range_get_client_rects_and_bounding_rect_measure_child_layout() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:300px;height:180px;border:0"></iframe>
            <script>
              document.getElementById('f').srcdoc = `<!doctype html>
                <style>
                  body { margin: 0; height: 600px; font-size: 16px; }
                  #box { width: 100px; height: 40px; }
                  #shifted { width: 50px; height: 20px; transform: translateX(60px); }
                  #para { margin: 0; }
                </style>
                <body>
                  <div id="box"></div>
                  <div id="shifted"></div>
                  <p id="para">Hello World</p>
                </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    assert_eq!(
        page.eval(
            r#"
            (() => {
                const f = document.getElementById('f');
                const d = f.contentDocument;
                const w = f.contentWindow;
                const r1 = d.createRange();
                r1.selectNode(d.getElementById('box'));
                const list1 = r1.getClientRects();
                const b1 = r1.getBoundingClientRect();

                const r2 = d.createRange();
                r2.selectNode(d.getElementById('shifted'));
                const b2 = r2.getBoundingClientRect();

                const textNode = d.getElementById('para').firstChild;
                const rPart = d.createRange();
                rPart.setStart(textNode, 0);
                rPart.setEnd(textNode, 5);
                const partRect = rPart.getBoundingClientRect();

                const rFull = d.createRange();
                rFull.setStart(textNode, 0);
                rFull.setEnd(textNode, 11);
                const fullRect = rFull.getBoundingClientRect();

                const topBefore = b1.top;
                w.scrollTo(0, 50);
                const topAfter = r1.getBoundingClientRect().top;

                return [
                    list1 instanceof w.DOMRectList,
                    b1 instanceof w.DOMRect,
                    list1.length > 0,
                    Math.round(b1.width),
                    Math.round(b1.height),
                    Math.round(b2.left),
                    rPart.getClientRects().length > 0,
                    partRect.width > 0 && partRect.height > 0,
                    partRect.width < fullRect.width,
                    Math.round(topBefore - topAfter),
                ].join('|');
            })()
            "#
        ),
        "true|true|true|100|40|60|true|true|true|50",
        "ranges inside in-heap child documents must measure element, transformed, scrolled, and text-slice geometry through the child layout tree"
    );
    drop(root_srv);
}

#[test]
fn tab_visibility_changes_deliver_visibilitychange_to_active_child_documents() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body>
            <iframe id="f"></iframe>
            <script>
              window.__pLog = [];
              document.addEventListener('visibilitychange', () => {
                window.__pLog.push(document.visibilityState + ':' + document.hidden);
              });
              document.getElementById('f').srcdoc = `<!doctype html><body>
                <iframe id="nested" srcdoc="<script>
                  window.__nLog = [];
                  document.addEventListener('visibilitychange', (e) => {
                    window.__nLog.push(document.visibilityState + ':' + document.hidden + ':' + (e instanceof window.Event));
                  });
                <` + `/script>"></iframe>
                <script>
                  window.__cLog = [];
                  document.addEventListener('visibilitychange', (e) => {
                    window.__cLog.push(document.visibilityState + ':' + document.hidden + ':' + (e instanceof window.Event));
                  });
                <\/script>
              </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    page.app
        .handle_event(WindowEvent::VisibilityChanged(false), &mut page.win);
    page.tick();
    page.app
        .handle_event(WindowEvent::VisibilityChanged(true), &mut page.win);
    page.tick();

    assert_eq!(
        page.eval(
            r#"
            (() => {
                const cw = document.getElementById('f').contentWindow;
                const nw = cw.document.getElementById('nested').contentWindow;
                return [
                    window.__pLog.join(','),
                    cw.__cLog.join(','),
                    nw.__nLog.join(','),
                ].join('|');
            })()
            "#
        ),
        "hidden:true,visible:false|hidden:true:true,visible:false:true|hidden:true:true,visible:false:true",
        "tab hide/restore transitions must dispatch visibilitychange to active live child and nested child documents in their owning realms"
    );
    drop(root_srv);
}

#[test]
fn child_autoplay_muted_audio_discovers_source_and_starts_playback_in_child_realm() {
    let mut wav = b"RIFF\x24\x7d\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\0\x7d\0\0".to_vec();
    wav.resize(32044, 0);
    let wav_b64 = ferrum_net::base64::encode(&wav);

    let (base, root_srv) = server(2, move |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = format!(
            r##"<!doctype html><body>
            <iframe id="f"></iframe>
            <script>
              document.getElementById('f').srcdoc = `<!doctype html><body>
                <audio id="a" autoplay muted src="data:audio/wav;base64,{wav_b64}"></audio>
                <script>
                  window.__events = [];
                  window.__realmOk = true;
                  const a = document.getElementById('a');
                  for (const ty of ['loadstart', 'play', 'loadedmetadata', 'playing']) {{
                    a.addEventListener(ty, (e) => {{
                      window.__events.push(ty);
                      if (!(e instanceof window.Event)) window.__realmOk = false;
                    }});
                  }}
                <\/script>
              </body>`;
            </script></body>"##
        );
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", &html)
    });

    let mut page = Page::open(&base);
    let start = Instant::now();
    while page.eval(
        "(() => { const a = document.getElementById('f').contentDocument.getElementById('a'); return a && !a.paused && a.currentSrc.startsWith('data:audio/wav') && a.readyState >= 1; })()",
    ) != "true"
        && start.elapsed() < Duration::from_secs(5)
    {
        page.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        page.eval(
            r#"
            (() => {
                const w = document.getElementById('f').contentWindow;
                const a = w.document.getElementById('a');
                const started = !a.paused && a.currentSrc.startsWith('data:audio/wav') && a.readyState >= 1;
                const hadLoadAndPlay = w.__events.includes('loadstart') && w.__events.includes('play');
                const realmOk = w.__realmOk;
                window.__savedAudio = a;
                document.getElementById('f').remove();
                return [started, hadLoadAndPlay, realmOk].join('|');
            })()
            "#
        ),
        "true|true|true",
        "autoplay muted media inside an in-heap child iframe must discover its source, start playback, and dispatch events in the child realm"
    );
    page.tick();
    assert_eq!(
        page.eval("window.__savedAudio.paused"),
        "true",
        "removing the hosting iframe must detach and pause child media playback"
    );
    drop(root_srv);
}

#[test]
fn child_custom_element_clone_node_upgrades_with_child_registry() {
    let mut rt = runtime("<!doctype html><body><iframe id='f'></iframe></body>");
    rt.eval_script(
        r#"
        const f = document.getElementById('f');
        f.srcdoc = `<!doctype html><body>
          <child-widget id="orig"></child-widget>
          <div id="wrap"><child-widget></child-widget></div>
          <script>
            class ChildWidget extends HTMLElement {
              constructor() {
                super();
                this.upgraded = 'yes';
              }
            }
            window.ChildWidget = ChildWidget;
            customElements.define('child-widget', ChildWidget);
          <\/script>
        </body>`;
        "#,
    )
    .unwrap();
    tick_rt(&mut rt, 8);

    assert_eq!(
        eval(
            &mut rt,
            r#"
            (() => {
                const f = document.getElementById('f');
                const w = f.contentWindow;
                const d = f.contentDocument;
                const orig = d.getElementById('orig');
                const shallow = orig.cloneNode(false);
                const deep = orig.cloneNode(true);
                const wrapClone = d.getElementById('wrap').cloneNode(true);
                const inner = wrapClone.firstElementChild;
                const crossClone = Node.prototype.cloneNode.call(orig, true);
                return [
                    orig instanceof w.ChildWidget && orig.upgraded === 'yes',
                    shallow instanceof w.ChildWidget && shallow.upgraded === 'yes',
                    deep instanceof w.ChildWidget && deep.upgraded === 'yes',
                    inner instanceof w.ChildWidget && inner.upgraded === 'yes',
                    crossClone instanceof w.ChildWidget && crossClone.upgraded === 'yes',
                ].join('|');
            })()
            "#
        ),
        "true|true|true|true|true",
        "cloneNode on child custom elements and their ancestors must synchronously upgrade clones using the child realm's CustomElementRegistry"
    );
}

#[test]
fn child_keyboard_scrolling_scrolls_viewport_from_focused_button_and_honors_prevent_default() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0;height:2000px">
            <iframe id="f" style="display:block;width:240px;height:140px;border:0"></iframe>
            <script>
              document.getElementById('f').srcdoc = `<!doctype html>
                <body style="margin:0;height:1200px">
                  <button id="btn" style="width:120px;height:32px">Focus</button>
                  <script>
                    window.__scrolls = 0;
                    window.__blockKeys = false;
                    window.addEventListener('scroll', () => { window.__scrolls++; });
                    window.addEventListener('keydown', (e) => {
                      if (window.__blockKeys) e.preventDefault();
                    });
                  <\/script>
                </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();
    let (bx, by) = page.frame_point("f", 30.0, 16.0);
    page.click_at(bx, by);

    page.press_key(Key::PageDown, "PageDown", 34);
    page.tick();
    let after_pgdn: f64 = page
        .eval("document.getElementById('f').contentWindow.scrollY")
        .parse()
        .unwrap();
    assert!(
        after_pgdn > 50.0,
        "PageDown on a focused button inside an in-heap iframe must scroll the child viewport, got {after_pgdn}"
    );
    assert_eq!(page.eval("window.scrollY"), "0");

    page.press_key(Key::End, "End", 35);
    page.tick();
    let after_end: f64 = page
        .eval("document.getElementById('f').contentWindow.scrollY")
        .parse()
        .unwrap();
    assert!(
        after_end > after_pgdn + 200.0,
        "End must scroll child viewport to the bottom, got {after_end}"
    );

    page.press_key(Key::Home, "Home", 36);
    page.tick();
    assert_eq!(
        page.eval("document.getElementById('f').contentWindow.scrollY"),
        "0",
        "Home must scroll child viewport back to the top"
    );

    page.press_key(Key::Down, "ArrowDown", 40);
    page.tick();
    let after_down: f64 = page
        .eval("document.getElementById('f').contentWindow.scrollY")
        .parse()
        .unwrap();
    assert!(
        after_down > 0.0,
        "ArrowDown on a focused button inside an in-heap iframe must scroll the child viewport, got {after_down}"
    );

    // preventDefault() on keydown must suppress native keyboard scrolling.
    page.eval("document.getElementById('f').contentWindow.__blockKeys = true");
    page.press_key(Key::PageDown, "PageDown", 34);
    page.tick();
    let after_blocked: f64 = page
        .eval("document.getElementById('f').contentWindow.scrollY")
        .parse()
        .unwrap();
    assert_eq!(
        after_blocked, after_down,
        "canceled keydown must not scroll the child viewport"
    );
    assert_eq!(
        page.eval("document.getElementById('f').contentWindow.__scrolls > 0"),
        "true"
    );
    drop(root_srv);
}

#[test]
fn child_select_click_opens_native_popup_and_commits_option_in_child_realm() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:240px;height:140px;border:0"></iframe>
            <script>
              document.getElementById('f').srcdoc = `<!doctype html>
                <body style="margin:10px">
                  <select id="sel" style="width:140px;height:28px">
                    <option value="a">Alpha</option>
                    <option value="b">Beta</option>
                    <option value="c">Gamma</option>
                  </select>
                  <script>
                    window.__events = [];
                    const sel = document.getElementById('sel');
                    for (const ty of ['input', 'change']) {
                      sel.addEventListener(ty, (e) => {
                        window.__events.push(ty + ':' + sel.value + ':' + (e instanceof window.Event));
                      });
                    }
                  <\/script>
                </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();
    let (sx, sy) = page.frame_point("f", 50.0, 22.0);

    // 1. Clicking the <select> inside the child iframe must open the native select popup.
    page.click_at(sx, sy);
    assert!(
        page.app.cur_tab().select_popup.is_some(),
        "clicking an enabled <select> inside an in-heap iframe must open its native select popup"
    );

    // 2. Clicking the second option ("Beta") in the open popup commits the choice in the child realm.
    let (opt_x, opt_y) = {
        let vp = page.app.chrome_layout.webpage_viewport;
        let (fx, fy) = page.frame_point("f", 50.0, 42.0);
        // Popup opens immediately below the <select> (anchor bottom ~ y=38+2px, pad=4, row ~28px):
        // row 0 ("Alpha") is ~44..72, row 1 ("Beta") center is ~86px below iframe top.
        let _ = vp;
        (fx, fy + 44.0)
    };
    page.click_at(opt_x, opt_y);
    assert!(
        page.app.cur_tab().select_popup.is_none(),
        "choosing an option from the native select popup must close the popup"
    );
    assert_eq!(
        page.eval(
            "(() => { const w = document.getElementById('f').contentWindow; return [w.document.getElementById('sel').value, w.__events.join(',')].join('|'); })()"
        ),
        "b|input:b:true,change:b:true",
        "clicking an option in the child select popup must update value and dispatch input/change in the child realm"
    );

    // 3. Pressing Space opens the popup again, Down+Enter selects "Gamma".
    page.press_key(Key::Space, "Space", 32);
    page.tick();
    assert!(
        page.app.cur_tab().select_popup.is_some(),
        "Space on a focused child <select> must open the native select popup"
    );
    page.press_key(Key::Down, "ArrowDown", 40);
    page.press_key(Key::Enter, "Enter", 13);
    page.tick();
    assert!(page.app.cur_tab().select_popup.is_none());
    assert_eq!(
        page.eval("document.getElementById('f').contentDocument.getElementById('sel').value"),
        "c",
        "keyboard navigation inside an open child select popup must commit the highlighted option"
    );

    // 4. Clicking the open <select> a second time toggles the popup closed cleanly.
    page.click_at(sx, sy);
    assert!(page.app.cur_tab().select_popup.is_some());
    page.click_at(sx, sy);
    assert!(
        page.app.cur_tab().select_popup.is_none(),
        "clicking the anchor <select> while its popup is open must toggle it closed"
    );
    drop(root_srv);
}

#[test]
fn dom_inline_cache_keys_by_receiver_prototype_across_realms() {
    let mut rt = runtime("<!doctype html><body><div id='p'></div><iframe id='f'></iframe></body>");
    let res = eval(
        &mut rt,
        r#"
        (() => {
            const p = document.getElementById('p');
            const f = document.getElementById('f');
            const cw = f.contentWindow;
            const c = f.contentDocument.createElement('div');
            c.id = 'c';

            function getClone(n) { return n.cloneNode; }
            function callClone(n) { return n.cloneNode(false); }
            function getId(n) { return n.id; }

            const pFn1 = getClone(p);
            const cFn1 = getClone(c);
            const distinct = pFn1 === Node.prototype.cloneNode
                && cFn1 === cw.Node.prototype.cloneNode
                && pFn1 !== cFn1;

            // Warm IC on parent element first, then verify child Element.prototype method override is respected.
            const parentClone = callClone(p);
            cw.Element.prototype.cloneNode = function() { return 'child-override'; };
            const childOverride = callClone(c);

            // Warm getter IC on parent element, then verify child Element.prototype getter override is respected.
            const pId = getId(p);
            const cIdBefore = getId(c);
            Object.defineProperty(cw.Element.prototype, 'id', {
                get() { return 'child-getter-override'; },
                configurable: true,
            });
            const pIdAfter = getId(p);
            const cIdAfter = getId(c);

            return [
                distinct,
                parentClone instanceof Node,
                childOverride,
                pId,
                cIdBefore,
                pIdAfter,
                cIdAfter,
            ].join('|');
        })()
        "#,
    );
    assert_eq!(
        res,
        "true|true|child-override|p|c|p|child-getter-override",
        "DOM inline caches must key by receiver prototype and honor child realm prototype methods and overrides"
    );
}

#[test]
fn removing_shadow_host_synchronously_tears_down_shadow_hosted_iframe_realm() {
    let mut rt = runtime("<!doctype html><body></body>");
    rt.eval_script(
        r#"
        window.__oldTicks = 0;
        const host = document.createElement('div');
        const sr = host.attachShadow({ mode: 'open' });
        const sf = document.createElement('iframe');
        sr.appendChild(sf);
        document.body.appendChild(host);

        const oldWin = sf.contentWindow;
        const oldDoc = sf.contentDocument;
        oldWin.marker = 42;
        oldWin.setInterval(() => { window.__oldTicks++; }, 0);

        // Remove and immediately reinsert the shadow host in the same JS task.
        host.remove();
        window.__duringDetach = [
            oldWin.closed,
            oldDoc.defaultView === null,
            sf.contentWindow === null,
            sf.contentDocument === null,
        ].join(',');

        document.body.appendChild(host);
        const newWin = sf.contentWindow;
        window.__afterReattach = [
            oldWin.closed,
            newWin !== null,
            newWin !== oldWin,
            newWin.closed === false,
            newWin.marker === undefined,
        ].join(',');
        "#,
    )
    .unwrap();
    tick_rt(&mut rt, 8);
    assert_eq!(
        eval(&mut rt, "window.__duringDetach"),
        "true,true,true,true",
        "removing a shadow host must synchronously tear down shadow-hosted iframe realms"
    );
    assert_eq!(
        eval(&mut rt, "window.__afterReattach"),
        "true,true,true,true,true",
        "reinserting a shadow host in the same JS task must create a fresh blank realm instead of retaining the old one"
    );
    assert_eq!(
        eval(&mut rt, "window.__oldTicks"),
        "0",
        "timers belonging to the discarded shadow-hosted iframe realm must be canceled"
    );
}

#[test]
fn child_iframe_dispatches_pointer_and_mouse_boundary_events_including_exit() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html>
        <body style="margin:0;padding:0">
            <div id="outside" style="width:400px;height:40px">outside</div>
            <iframe id="f" style="display:block;width:300px;height:160px;border:0;margin:0;padding:0"></iframe>
            <script>
              document.getElementById('f').srcdoc = `<!doctype html>
                <body style="margin:0;padding:0">
                  <div id="wrap" style="width:240px;height:120px;margin:0;padding:0">
                    <div id="a" style="width:240px;height:50px">A</div>
                    <div id="b" style="width:240px;height:50px">B</div>
                  </div>
                  <script>
                    window.__events = [];
                    window.__winCap = 0;
                    window.addEventListener('pointerenter', () => { window.__winCap++; }, true);
                    for (const id of ['wrap', 'a', 'b']) {
                      const el = document.getElementById(id);
                      for (const ty of ['pointerover', 'pointerenter', 'pointerout', 'pointerleave', 'mouseover', 'mouseenter', 'mouseout', 'mouseleave']) {
                        el.addEventListener(ty, (e) => {
                          const isPtr = ty.startsWith('pointer');
                          const okProto = isPtr ? (e instanceof PointerEvent) : (e instanceof MouseEvent);
                          const rel = e.relatedTarget ? e.relatedTarget.id : 'null';
                          window.__events.push(id + ':' + ty + ':' + (e.target ? e.target.id : 'null') + ':' + rel + ':' + okProto);
                        });
                      }
                    }
                  <\/script>
                </body>`;
            </script>
        </body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();
    let mods = Modifiers::default();
    let (ax, ay) = page.frame_point("f", 50.0, 25.0);
    let (bx, by) = page.frame_point("f", 50.0, 75.0);
    let (ox, oy) = page.frame_point("f", 50.0, -20.0);

    // 1. Enter child element #a.
    page.app.handle_event(
        WindowEvent::MouseMove {
            x: ax,
            y: ay,
            modifiers: mods,
        },
        &mut page.win,
    );
    page.tick();
    let step1 = page.eval("document.getElementById('f').contentWindow.__events.join('|')");
    let win_cap = page.eval("String(document.getElementById('f').contentWindow.__winCap)");
    assert!(
        step1.contains("a:pointerover:a:null:true")
            && step1.contains("wrap:pointerenter:wrap:null:true")
            && step1.contains("a:pointerenter:a:null:true")
            && step1.contains("a:mouseover:a:null:true")
            && step1.contains("wrap:mouseenter:wrap:null:true")
            && step1.contains("a:mouseenter:a:null:true"),
        "entering a child element must fire pointerover/pointerenter and mouseover/mouseenter across its ancestor path, got: {step1}"
    );
    assert!(
        win_cap.parse::<usize>().unwrap_or(0) >= 2,
        "child window capturing listener must observe pointerenter events, got: {win_cap}"
    );

    // 2. Move from #a to sibling #b inside #wrap: #wrap must NOT leave or re-enter.
    page.eval("document.getElementById('f').contentWindow.__events.length = 0");
    page.app.handle_event(
        WindowEvent::MouseMove {
            x: bx,
            y: by,
            modifiers: mods,
        },
        &mut page.win,
    );
    page.tick();
    let step2 = page.eval("document.getElementById('f').contentWindow.__events.join('|')");
    assert!(
        step2.contains("a:pointerout:a:b:true")
            && step2.contains("a:pointerleave:a:b:true")
            && step2.contains("b:pointerover:b:a:true")
            && step2.contains("b:pointerenter:b:a:true")
            && step2.contains("a:mouseout:a:b:true")
            && step2.contains("a:mouseleave:a:b:true")
            && step2.contains("b:mouseover:b:a:true")
            && step2.contains("b:mouseenter:b:a:true"),
        "moving between siblings in a child iframe must deliver boundary events with relatedTarget, got: {step2}"
    );
    assert!(
        !step2.contains("wrap:pointerleave:")
            && !step2.contains("wrap:mouseleave:")
            && !step2.contains("wrap:pointerenter:")
            && !step2.contains("wrap:mouseenter:"),
        "moving between siblings must not fire leave/enter on their shared container #wrap, got: {step2}"
    );

    // 3. Move out of the iframe onto parent #outside: both #b and #wrap must receive out/leave.
    page.eval("document.getElementById('f').contentWindow.__events.length = 0");
    page.app.handle_event(
        WindowEvent::MouseMove {
            x: ox,
            y: oy,
            modifiers: mods,
        },
        &mut page.win,
    );
    page.tick();
    let step3 = page.eval("document.getElementById('f').contentWindow.__events.join('|')");
    assert!(
        step3.contains("b:pointerout:b:null:true")
            && step3.contains("b:pointerleave:b:null:true")
            && step3.contains("wrap:pointerleave:wrap:null:true")
            && step3.contains("b:mouseout:b:null:true")
            && step3.contains("b:mouseleave:b:null:true")
            && step3.contains("wrap:mouseleave:wrap:null:true"),
        "exiting the iframe into the parent document must fire pointerout/pointerleave and mouseout/mouseleave on the child path, got: {step3}"
    );

    // 4. Re-enter #a, then move into the browser chrome area (outside webpage_viewport).
    page.app.handle_event(
        WindowEvent::MouseMove {
            x: ax,
            y: ay,
            modifiers: mods,
        },
        &mut page.win,
    );
    page.eval("document.getElementById('f').contentWindow.__events.length = 0");
    page.app.handle_event(
        WindowEvent::MouseMove {
            x: 5.0,
            y: 5.0,
            modifiers: mods,
        },
        &mut page.win,
    );
    page.tick();
    let step4 = page.eval("document.getElementById('f').contentWindow.__events.join('|')");
    assert!(
        step4.contains("a:pointerleave:a:null:true")
            && step4.contains("wrap:pointerleave:wrap:null:true")
            && step4.contains("a:mouseleave:a:null:true")
            && step4.contains("wrap:mouseleave:wrap:null:true"),
        "leaving the webpage viewport directly from a child iframe must dispatch leave events on the child path, got: {step4}"
    );
    drop(root_srv);
}

#[test]
fn child_range_slider_supports_track_click_and_thumb_drag_with_input_and_change() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html>
        <body style="margin:0;padding:0">
            <iframe id="f" style="display:block;width:300px;height:120px;border:0;margin:20px 0 0 20px;padding:0"></iframe>
            <script>
              document.getElementById('f').srcdoc = `<!doctype html>
                <body style="margin:0;padding:0">
                  <input id="r" type="range" min="0" max="100" value="20" style="display:block;width:200px;height:24px;margin:10px;padding:0;border:0">
                  <input id="canceled" type="range" min="0" max="100" value="50" style="display:block;width:200px;height:24px;margin:10px;padding:0;border:0">
                  <script>
                    window.__log = [];
                    const r = document.getElementById('r');
                    r.addEventListener('input', (e) => window.__log.push('input:' + r.value + ':' + (e instanceof Event)));
                    r.addEventListener('change', (e) => window.__log.push('change:' + r.value + ':' + (e instanceof Event)));
                    const c = document.getElementById('canceled');
                    c.addEventListener('mousedown', (e) => e.preventDefault());
                  <\/script>
                </body>`;
            </script>
        </body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();
    let mods = Modifiers::default();

    // Child range #r is at iframe-local (10..210, 10..34), center y = 22.
    // 1. Click track near right side (~80% -> iframe-local x = 10 + 160 = 170, y = 22).
    let (x80, y_r) = page.frame_point("f", 170.0, 22.0);
    let (x35, _) = page.frame_point("f", 80.0, 22.0);
    let (x_out, _) = page.frame_point("f", -15.0, 22.0);

    page.app.handle_event(
        WindowEvent::MouseMove {
            x: x80,
            y: y_r,
            modifiers: mods,
        },
        &mut page.win,
    );
    page.app.handle_event(
        WindowEvent::MouseDown {
            button: MouseButton::Left,
            x: x80,
            y: y_r,
            modifiers: mods,
        },
        &mut page.win,
    );
    page.tick();
    let after_down: i32 = page
        .eval("document.getElementById('f').contentDocument.getElementById('r').value")
        .parse()
        .unwrap();
    assert!(
        (70..=90).contains(&after_down),
        "clicking track on a child range input must update its value on mousedown, got {after_down}"
    );
    let log_down = page.eval("document.getElementById('f').contentWindow.__log.join('|')");
    assert!(
        log_down.contains(&format!("input:{after_down}:true")) && !log_down.contains("change:"),
        "track press must fire child-realm input event without premature change, got: {log_down}"
    );

    // 2. Drag leftward to ~35%, then past the iframe left edge and release outside the iframe.
    page.app.handle_event(
        WindowEvent::MouseMove {
            x: x35,
            y: y_r,
            modifiers: mods,
        },
        &mut page.win,
    );
    page.tick();
    let mid_val: i32 = page
        .eval("document.getElementById('f').contentDocument.getElementById('r').value")
        .parse()
        .unwrap();
    assert!(
        (25..=45).contains(&mid_val),
        "dragging a child range slider must continuously update its value, got {mid_val}"
    );
    page.app.handle_event(
        WindowEvent::MouseMove {
            x: x_out,
            y: y_r,
            modifiers: mods,
        },
        &mut page.win,
    );
    page.app.handle_event(
        WindowEvent::MouseUp {
            button: MouseButton::Left,
            x: x_out,
            y: y_r,
            modifiers: mods,
        },
        &mut page.win,
    );
    page.tick();
    assert_eq!(
        page.eval("document.getElementById('f').contentDocument.getElementById('r').value"),
        "0",
        "dragging past the iframe edge and releasing outside must clamp the child range slider to min"
    );
    let final_log = page.eval("document.getElementById('f').contentWindow.__log.join('|')");
    assert!(
        final_log.contains("input:0:true") && final_log.ends_with("change:0:true"),
        "releasing a dragged child range slider outside the iframe must fire child-realm change event, got: {final_log}"
    );

    // 2b. Grab thumb at min (0 -> left thumb center x ~ 18), verify no jump on mousedown, drag to center inside iframe, and release inside iframe.
    page.eval("document.getElementById('f').contentWindow.__log.length = 0");
    let (x_thumb0, _) = page.frame_point("f", 18.0, 22.0);
    let (x_mid, _) = page.frame_point("f", 110.0, 22.0);
    page.app.handle_event(
        WindowEvent::MouseMove {
            x: x_thumb0,
            y: y_r,
            modifiers: mods,
        },
        &mut page.win,
    );
    page.app.handle_event(
        WindowEvent::MouseDown {
            button: MouseButton::Left,
            x: x_thumb0,
            y: y_r,
            modifiers: mods,
        },
        &mut page.win,
    );
    page.tick();
    assert_eq!(
        page.eval("document.getElementById('f').contentDocument.getElementById('r').value"),
        "0",
        "pressing directly on the child range thumb must preserve its current value without jumping"
    );
    page.app.handle_event(
        WindowEvent::MouseMove {
            x: x_mid,
            y: y_r,
            modifiers: mods,
        },
        &mut page.win,
    );
    page.app.handle_event(
        WindowEvent::MouseUp {
            button: MouseButton::Left,
            x: x_mid,
            y: y_r,
            modifiers: mods,
        },
        &mut page.win,
    );
    page.tick();
    let released_inside: i32 = page
        .eval("document.getElementById('f').contentDocument.getElementById('r').value")
        .parse()
        .unwrap();
    assert!(
        (40..=60).contains(&released_inside),
        "dragging thumb and releasing inside iframe must commit updated value, got {released_inside}"
    );
    let inside_log = page.eval("document.getElementById('f').contentWindow.__log.join('|')");
    assert!(
        inside_log.contains(&format!("input:{released_inside}:true"))
            && inside_log.ends_with(&format!("change:{released_inside}:true")),
        "releasing thumb drag inside iframe must fire input followed by change in child realm, got: {inside_log}"
    );

    // 3. Canceled mousedown on #canceled must NOT start dragging or change its value.
    // #canceled is below #r: margin 10 + height 24 + collapsed margin 10 = 44 -> center y = 56.
    let (cx1, cy) = page.frame_point("f", 170.0, 56.0);
    let (cx2, _) = page.frame_point("f", 40.0, 56.0);
    page.app.handle_event(
        WindowEvent::MouseMove {
            x: cx1,
            y: cy,
            modifiers: mods,
        },
        &mut page.win,
    );
    page.app.handle_event(
        WindowEvent::MouseDown {
            button: MouseButton::Left,
            x: cx1,
            y: cy,
            modifiers: mods,
        },
        &mut page.win,
    );
    page.app.handle_event(
        WindowEvent::MouseMove {
            x: cx2,
            y: cy,
            modifiers: mods,
        },
        &mut page.win,
    );
    page.app.handle_event(
        WindowEvent::MouseUp {
            button: MouseButton::Left,
            x: cx2,
            y: cy,
            modifiers: mods,
        },
        &mut page.win,
    );
    page.tick();
    assert_eq!(
        page.eval("document.getElementById('f').contentDocument.getElementById('canceled').value"),
        "50",
        "preventDefault() on mousedown must prevent native child range dragging"
    );
    drop(root_srv);
}

#[test]
fn child_srcdoc_and_document_open_close_dispatch_readystatechange_in_order() {
    let mut rt = runtime("<!doctype html><body></body>");
    rt.eval_script(
        r#"
        window.__seq = [];
        window.__blankRs = 0;

        // 1. Initial about:blank starts complete and must not fire spurious readystatechange.
        const blank = document.createElement('iframe');
        document.body.appendChild(blank);
        window.__blankInitialState = blank.contentDocument.readyState;
        blank.contentDocument.addEventListener('readystatechange', () => { window.__blankRs++; });

        // 2. srcdoc iframe must dispatch readystatechange on loading->interactive->complete before DCL and load.
        const f = document.createElement('iframe');
        f.addEventListener('load', () => window.__seq.push('iframe-load:' + f.contentDocument.readyState));
        f.srcdoc =
            '<!doctype html><body><script>' +
            'parent.__seq.push("inline:" + document.readyState);' +
            'document.addEventListener("readystatechange", (e) => {' +
            '  parent.__seq.push("rs:" + document.readyState + ":" + (e.target === document) + ":" + e.bubbles + ":" + (e instanceof Event));' +
            '});' +
            'document.onreadystatechange = () => parent.__seq.push("onrs:" + document.readyState);' +
            'document.addEventListener("DOMContentLoaded", () => parent.__seq.push("dcl:" + document.readyState));' +
            'window.addEventListener("load", () => parent.__seq.push("win-load:" + document.readyState));' +
            '<\/script></body>';
        document.body.appendChild(f);
        "#,
    )
    .unwrap();
    tick_rt(&mut rt, 12);

    assert_eq!(eval(&mut rt, "window.__blankInitialState"), "complete");
    assert_eq!(
        eval(&mut rt, "String(window.__blankRs)"),
        "0",
        "initial about:blank must not downgrade from complete or emit spurious readystatechange"
    );
    assert_eq!(
        eval(&mut rt, "window.__seq.join('|')"),
        "inline:loading|rs:interactive:true:false:true|onrs:interactive|dcl:interactive|rs:complete:true:false:true|onrs:complete|win-load:complete|iframe-load:complete",
        "srcdoc child document must dispatch readystatechange after interactive and complete transitions before DOMContentLoaded and load"
    );

    // 3. document.open()/write()/close() on a child document must also fire readystatechange transitions.
    rt.eval_script(
        r#"
        window.__openSeq = [];
        const b = document.createElement('iframe');
        document.body.appendChild(b);
        const cd = b.contentDocument;
        cd.open();
        window.__openState = cd.readyState;
        cd.addEventListener('readystatechange', () => window.__openSeq.push('rs:' + cd.readyState));
        cd.addEventListener('DOMContentLoaded', () => window.__openSeq.push('dcl:' + cd.readyState));
        b.contentWindow.addEventListener('load', () => window.__openSeq.push('load:' + cd.readyState));
        cd.write('<p>hello</p>');
        cd.close();
        "#,
    )
    .unwrap();
    tick_rt(&mut rt, 6);
    assert_eq!(eval(&mut rt, "window.__openState"), "loading");
    assert_eq!(
        eval(&mut rt, "window.__openSeq.join('|')"),
        "rs:interactive|dcl:interactive|rs:complete|load:complete",
        "document.open()/close() in a child realm must dispatch readystatechange before DOMContentLoaded and load"
    );
}

#[test]
fn child_document_get_animations_enumerates_descendants_scoped_to_own_document() {
    let mut rt = runtime(
        r#"<!doctype html><body>
            <div id="p"></div>
            <iframe id="f" srcdoc="<!doctype html><body><div id='c'></div><div id='host'></div><iframe id='nested' srcdoc='<!doctype html><body><div id=g></div></body>'></iframe></body>"></iframe>
        </body>"#,
    );
    tick_rt(&mut rt, 12);

    let res = eval(
        &mut rt,
        r#"
        (() => {
            const p = document.getElementById('p');
            const f = document.getElementById('f');
            const cd = f.contentDocument;
            const c = cd.getElementById('c');
            const host = cd.getElementById('host');
            const sr = host.attachShadow({ mode: 'open' });
            const se = cd.createElement('span');
            sr.appendChild(se);
            const detached = cd.createElement('div');
            const gd = cd.getElementById('nested').contentDocument;
            const g = gd.getElementById('g');

            const pa = p.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 1000, id: 'parent' });
            const ca = c.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 1000, id: 'child' });
            const sa = se.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 1000, id: 'shadow' });
            const da = detached.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 1000, id: 'detached' });
            const ga = g.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 1000, id: 'grandchild' });

            const ids = (arr) => arr.map((a) => a.id).sort().join(',');
            const pIds = ids(document.getAnimations());
            const cIds = ids(cd.getAnimations());
            const sIds = ids(sr.getAnimations());
            const gIds = ids(gd.getAnimations());
            const sameRef = cd.getAnimations().includes(ca) && c.getAnimations()[0] === ca;

            for (const a of cd.getAnimations()) { a.cancel(); }
            const afterCancel = [
                ids(document.getAnimations()),
                ids(cd.getAnimations()),
                ids(gd.getAnimations()),
                da.playState,
            ].join('/');

            return [pIds, cIds, sIds, gIds, sameRef, afterCancel].join('|');
        })()
        "#,
    );
    assert_eq!(
        res,
        "parent|child,shadow|shadow|grandchild|true|parent//grandchild/running",
        "Document.getAnimations() and ShadowRoot.getAnimations() must enumerate connected descendants strictly scoped to the receiver document/shadow tree"
    );
}

#[test]
fn child_mirror_contextmenu_dispatches_and_opens_or_cancels_browser_menu() {
    use ferrum_browser::ui::ContextMenuAction;

    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:300px;height:160px;border:0"></iframe>
            <script>
              window.__ctxLog = [];
              const f = document.getElementById('f');
              f.srcdoc = `<!doctype html><body style="margin:0">
                <a id="lnk" href="/target-link" style="display:block;width:200px;height:40px">Link</a>
                <div id="block" style="display:block;width:200px;height:40px">Blocked</div>
                <script>
                  document.getElementById('lnk').addEventListener('contextmenu', (e) => {
                    parent.__ctxLog.push('lnk:' + e.button + ':' + e.isTrusted + ':' + (e instanceof Event));
                  });
                  document.getElementById('block').addEventListener('contextmenu', (e) => {
                    e.preventDefault();
                    parent.__ctxLog.push('block:' + e.defaultPrevented);
                  });
                <\/script>
              </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    let right_click = |p: &mut Page, x: f32, y: f32| {
        let mods = Modifiers::default();
        p.app.handle_event(
            WindowEvent::MouseDown {
                button: MouseButton::Right,
                x,
                y,
                modifiers: mods,
            },
            &mut p.win,
        );
        p.app.handle_event(
            WindowEvent::MouseUp {
                button: MouseButton::Right,
                x,
                y,
                modifiers: mods,
            },
            &mut p.win,
        );
        p.app.tick(&mut p.win);
    };

    // 1. Uncanceled right-click on a link inside the child mirror opens the browser
    // context menu with the resolved link URL.
    let (lx, ly) = page.frame_point("f", 40.0, 20.0);
    right_click(&mut page, lx, ly);
    assert_eq!(page.eval("window.__ctxLog.join('|')"), "lnk:2:true:true");
    let menu = page
        .app
        .context_menu
        .as_ref()
        .expect("uncanceled right-click inside visual mirror must open browser context menu");
    let expected_url = format!("{base}/target-link");
    assert!(
        menu.items.iter().any(|(_, act)| matches!(
            act,
            ContextMenuAction::OpenLinkNewTab(u) if u == &expected_url
        )),
        "context menu must expose the child link target {expected_url}"
    );

    // 2. Dismiss menu and right-click the canceled target -> browser context menu stays closed.
    page.app.context_menu = None;
    let (bx, by) = page.frame_point("f", 40.0, 60.0);
    right_click(&mut page, bx, by);
    assert_eq!(
        page.eval("window.__ctxLog.join('|')"),
        "lnk:2:true:true|block:true"
    );
    assert!(
        page.app.context_menu.is_none(),
        "preventDefault() on child contextmenu must suppress the browser context menu"
    );
    drop(root_srv);
}

#[test]
fn child_mirror_ctrl_and_middle_click_open_new_tab_and_honor_link_referrer_policy() {
    use std::sync::{Arc, Mutex};

    let referers: Arc<Mutex<Vec<(String, Option<String>)>>> = Arc::new(Mutex::new(Vec::new()));
    let referers_srv = Arc::clone(&referers);
    let (base, root_srv) = server(12, move |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let path = req
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .unwrap_or("/")
            .to_owned();
        let referer = req.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("referer")
                .then(|| v.trim().to_owned())
        });
        if path != "/" {
            referers_srv.lock().unwrap().push((path.clone(), referer));
            return response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                &format!("<!doctype html><body>dest:{path}</body>"),
            );
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:300px;height:180px;border:0"></iframe>
            <script>
              const f = document.getElementById('f');
              f.srcdoc = `<!doctype html><body style="margin:0">
                <a id="a1" href="/open-ctrl" style="display:block;width:200px;height:40px">Ctrl</a>
                <a id="a2" href="/open-mid" style="display:block;width:200px;height:40px">Mid</a>
                <a id="a3" href="/dest-noref" referrerpolicy="no-referrer" style="display:block;width:200px;height:40px">NoRef</a>
              </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();
    assert_eq!(page.app.tabs.len(), 1);

    let click_btn = |p: &mut Page, button: MouseButton, x: f32, y: f32, mods: Modifiers| {
        p.app.handle_event(
            WindowEvent::MouseDown {
                button,
                x,
                y,
                modifiers: mods,
            },
            &mut p.win,
        );
        p.app.handle_event(
            WindowEvent::MouseUp {
                button,
                x,
                y,
                modifiers: mods,
            },
            &mut p.win,
        );
        p.tick();
    };

    // 1. Ctrl+left-click opens a new tab without navigating the child iframe.
    let (x1, y1) = page.frame_point("f", 40.0, 20.0);
    click_btn(
        &mut page,
        MouseButton::Left,
        x1,
        y1,
        Modifiers {
            ctrl: true,
            ..Default::default()
        },
    );
    assert_eq!(page.app.tabs.len(), 2, "Ctrl+click on child link must open a new tab");
    assert!(
        page.app.tabs[1].url.to_string().ends_with("/open-ctrl"),
        "Ctrl+click new tab URL mismatch: {}",
        page.app.tabs[1].url
    );
    // Switch back to tab 0 (original page) and confirm iframe stayed on srcdoc.
    page.app.active_tab = 0;
    assert_eq!(
        page.eval("document.getElementById('f').contentWindow.location.href"),
        "about:srcdoc"
    );

    // 2. Middle-click opens a new tab without navigating the child iframe.
    let (x2, y2) = page.frame_point("f", 40.0, 60.0);
    click_btn(&mut page, MouseButton::Middle, x2, y2, Modifiers::default());
    assert_eq!(page.app.tabs.len(), 3, "Middle-click on child link must open a new tab");
    assert!(
        page.app.tabs[2].url.to_string().ends_with("/open-mid"),
        "Middle-click new tab URL mismatch: {}",
        page.app.tabs[2].url
    );
    page.app.active_tab = 0;
    assert_eq!(
        page.eval("document.getElementById('f').contentWindow.location.href"),
        "about:srcdoc"
    );

    // 3. Plain left-click on referrerpolicy="no-referrer" navigates child iframe with no Referer.
    let (x3, y3) = page.frame_point("f", 40.0, 100.0);
    click_btn(&mut page, MouseButton::Left, x3, y3, Modifiers::default());
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        page.app.tick(&mut page.win);
        if referers.lock().unwrap().iter().any(|(p, _)| p == "/dest-noref") {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let noref_seen = referers
        .lock()
        .unwrap()
        .iter()
        .find(|(p, _)| p == "/dest-noref")
        .cloned();
    assert_eq!(
        noref_seen,
        Some(("/dest-noref".to_owned(), None)),
        "per-link referrerpolicy='no-referrer' in child iframe must omit Referer header"
    );
    drop(root_srv);
}

#[test]
fn child_srcdoc_applies_initial_autofocus_once_without_clobbering_script_focus() {
    let (base, root_srv) = server(4, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f1" style="display:block;width:240px;height:60px;border:0"></iframe>
            <script>
              document.getElementById('f1').srcdoc =
                '<!doctype html><body style="margin:0"><input id="af" autofocus style="width:160px;height:28px"></body>';
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    assert_eq!(
        page.eval(
            "document.getElementById('f1').contentDocument.activeElement.id + '|' + (document.activeElement === document.getElementById('f1'))"
        ),
        "af|true",
        "initial [autofocus] in child srcdoc must focus the control and sync parent activeElement"
    );

    // Typing directly without clicking must route to the autofocused child input.
    for ch in ['x', 'y'] {
        page.app.handle_event(WindowEvent::CharInput(ch), &mut page.win);
    }
    page.tick();
    assert_eq!(
        page.eval("document.getElementById('f1').contentDocument.getElementById('af').value"),
        "xy",
        "keyboard typing must immediately reach an autofocused child input without prior clicking"
    );

    // Explicit script .focus() during parsing must NOT be clobbered by [autofocus].
    let mut rt = runtime("<!doctype html><body></body>");
    rt.eval_script(
        r#"
        const f2 = document.createElement('iframe');
        f2.srcdoc = '<!doctype html><body><input id="first" autofocus><input id="explicit"><script>document.getElementById("explicit").focus();<\/script></body>';
        document.body.appendChild(f2);
        window.__f2 = f2;
        "#,
    )
    .unwrap();
    tick_rt(&mut rt, 10);
    assert_eq!(
        eval(&mut rt, "window.__f2.contentDocument.activeElement.id"),
        "explicit",
        "initial [autofocus] must not override an element already focused by script"
    );
    drop(root_srv);
}

#[test]
fn child_images_with_distinct_base_hrefs_do_not_collide_and_inherit_parent_base() {
    let svg_a = r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="#ff0000"/></svg>"##;
    let svg_b = r##"<svg xmlns="http://www.w3.org/2000/svg" width="30" height="20"><rect width="30" height="20" fill="#0000ff"/></svg>"##;
    let svg_p = r##"<svg xmlns="http://www.w3.org/2000/svg" width="44" height="12"><rect width="44" height="12" fill="#00ff00"/></svg>"##;

    let (base, root_srv) = server(12, move |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        if req.starts_with("GET /a/pic.svg ") {
            return response("200 OK", "Content-Type: image/svg+xml\r\n", svg_a);
        }
        if req.starts_with("GET /b/pic.svg ") {
            return response("200 OK", "Content-Type: image/svg+xml\r\n", svg_b);
        }
        if req.starts_with("GET /parent-dir/pic.svg ") {
            return response("200 OK", "Content-Type: image/svg+xml\r\n", svg_p);
        }
        let html = r##"<!doctype html><head><base href="/parent-dir/"></head><body style="margin:0">
            <iframe id="fa" style="display:block;width:120px;height:60px;border:0"></iframe>
            <iframe id="fb" style="display:block;width:120px;height:60px;border:0"></iframe>
            <iframe id="fc" style="display:block;width:120px;height:60px;border:0"></iframe>
            <script>
              document.getElementById('fa').srcdoc =
                '<!doctype html><head><base href="/a/"></head><body style="margin:0"><img id="i" src="pic.svg"></body>';
              document.getElementById('fb').srcdoc =
                '<!doctype html><head><base href="/b/"></head><body style="margin:0"><img id="i" src="pic.svg"></body>';
              document.getElementById('fc').srcdoc =
                '<!doctype html><body style="margin:0"><img id="i" src="pic.svg"></body>';
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        page.app.tick(&mut page.win);
        let ready = page.eval(
            r#"
            (() => {
                const ia = document.getElementById('fa').contentDocument.getElementById('i');
                const ib = document.getElementById('fb').contentDocument.getElementById('i');
                const ic = document.getElementById('fc').contentDocument.getElementById('i');
                return String(Boolean(ia && ib && ic && ia.naturalWidth > 0 && ib.naturalWidth > 0 && ic.naturalWidth > 0));
            })()
            "#,
        );
        if ready == "true" {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let summary = page.eval(
        r#"
        (() => {
            const sample = (img) => {
                const c = document.createElement('canvas');
                c.width = 4; c.height = 4;
                const ctx = c.getContext('2d');
                ctx.drawImage(img, 0, 0);
                const d = ctx.getImageData(1, 1, 1, 1).data;
                return `${img.naturalWidth}x${img.naturalHeight}:${img.offsetWidth}:${d[0]},${d[1]},${d[2]}:${img.currentSrc.split('/').slice(-2).join('/')}`;
            };
            return [
                sample(document.getElementById('fa').contentDocument.getElementById('i')),
                sample(document.getElementById('fb').contentDocument.getElementById('i')),
                sample(document.getElementById('fc').contentDocument.getElementById('i')),
            ].join('|');
        })()
        "#,
    );
    assert_eq!(
        summary,
        "10x10:10:255,0,0:a/pic.svg|30x20:30:0,0,255:b/pic.svg|44x12:44:0,255,0:parent-dir/pic.svg",
        "child iframes with distinct <base href> (or inherited parent <base>) must resolve and store image resources independently without collision"
    );
    drop(root_srv);
}

#[test]
fn child_mirror_pointer_cancel_suppress_mouse_active_and_shadow_click_lca() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:300px;height:200px;border:0"></iframe>
            <script>
              window.__log = [];
              const f = document.getElementById('f');
              f.srcdoc = `<!doctype html><body style="margin:0">
                <div id="sup" style="width:200px;height:40px">Suppress</div>
                <div id="cap" style="width:200px;height:40px">Cap</div>
                <div id="host" style="width:200px;height:60px"></div>
                <script>
                  const sup = document.getElementById('sup');
                  sup.addEventListener('pointerdown', (e) => { e.preventDefault(); parent.__log.push('pd'); });
                  sup.addEventListener('mousedown', () => parent.__log.push('md'));
                  sup.addEventListener('mousemove', () => parent.__log.push('mm'));
                  sup.addEventListener('mouseup', () => parent.__log.push('mu'));

                  const cap = document.getElementById('cap');
                  cap.addEventListener('pointerdown', (e) => { cap.setPointerCapture(e.pointerId); parent.__log.push('cap-down'); });
                  cap.addEventListener('pointercancel', () => parent.__log.push('cap-cancel'));

                  const host = document.getElementById('host');
                  const sr = host.attachShadow({ mode: 'open' });
                  sr.innerHTML = '<div id="wrap" style="display:flex;width:200px;height:60px"><span id="s1" style="display:inline-block;width:100px;height:60px">1</span><span id="s2" style="display:inline-block;width:100px;height:60px">2</span></div>';
                  sr.getElementById('wrap').addEventListener('click', (e) => parent.__log.push('shadow-click:' + e.currentTarget.id));
                  document.addEventListener('pointerenter', () => parent.__log.push('doc-pe'), true);
                <\/script>
              </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();
    let mods = Modifiers::default();

    // 1. Canceled pointerdown suppresses mousedown, mousemove, and mouseup.
    let (sx, sy) = page.frame_point("f", 30.0, 20.0);
    page.app.handle_event(WindowEvent::MouseDown { button: MouseButton::Left, x: sx, y: sy, modifiers: mods }, &mut page.win);
    page.app.handle_event(WindowEvent::MouseMove { x: sx + 10.0, y: sy, modifiers: mods }, &mut page.win);
    page.app.handle_event(WindowEvent::MouseUp { button: MouseButton::Left, x: sx + 10.0, y: sy, modifiers: mods }, &mut page.win);
    page.tick();
    let log1 = page.eval("window.__log.filter(x => x !== 'doc-pe').join(',')");
    assert_eq!(
        log1, "pd",
        "preventDefault() on child pointerdown must suppress mousedown, mousemove, and mouseup"
    );

    // 2. Window blur mid-drag with pointer capture dispatches pointercancel in child realm and clears mask.
    page.eval("window.__log = []");
    let (cx, cy) = page.frame_point("f", 30.0, 60.0);
    page.app.handle_event(WindowEvent::MouseDown { button: MouseButton::Left, x: cx, y: cy, modifiers: mods }, &mut page.win);
    page.app.handle_event(WindowEvent::FocusChanged(false), &mut page.win);
    page.app.handle_event(WindowEvent::FocusChanged(true), &mut page.win);
    page.tick();
    assert_eq!(page.app.cur_tab().mouse_buttons_mask, 0);
    assert_eq!(
        page.eval("window.__log.filter(x => x !== 'doc-pe').join(',')"),
        "cap-down,cap-cancel",
        "window blur mid-capture in child realm must dispatch pointercancel in the child realm"
    );

    // 3. Mousedown on s1 and mouseup on sibling s2 inside Shadow DOM dispatches click on shared parent #wrap,
    // and non-bubbling capture pointerenter on child document fires.
    page.eval("window.__log = []");
    let (x1, y1) = page.frame_point("f", 30.0, 110.0);
    let (x2, y2) = page.frame_point("f", 150.0, 110.0);
    page.app.handle_event(WindowEvent::MouseDown { button: MouseButton::Left, x: x1, y: y1, modifiers: mods }, &mut page.win);
    page.app.handle_event(WindowEvent::MouseMove { x: x2, y: y2, modifiers: mods }, &mut page.win);
    page.app.handle_event(WindowEvent::MouseUp { button: MouseButton::Left, x: x2, y: y2, modifiers: mods }, &mut page.win);
    page.tick();
    let log3 = page.eval("window.__log.join(',')");
    assert!(
        log3.contains("shadow-click:wrap"),
        "mousedown->mouseup across shadow siblings must dispatch click on their shadow LCA, got: {log3}"
    );
    assert!(
        log3.contains("doc-pe"),
        "capture pointerenter listener on child document must fire across shadow boundaries, got: {log3}"
    );
    drop(root_srv);
}

#[test]
fn tab_navigation_enters_in_heap_iframe_and_shadow_dom_with_window_focus_blur_and_scroll() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <input id="p1" style="display:block;width:120px;height:24px">
            <div id="shost" style="display:block;width:120px;height:30px"></div>
            <iframe id="f" style="display:block;width:240px;height:120px;border:0"></iframe>
            <input id="p2" style="display:block;width:120px;height:24px">
            <script>
              window.__winEv = [];
              const sr = document.getElementById('shost').attachShadow({ mode: 'open' });
              sr.innerHTML = '<button id="sbtn" style="display:block;width:100px;height:24px">S</button>';
              const f = document.getElementById('f');
              f.srcdoc = `<!doctype html><body style="margin:0">
                <input id="c1" style="display:block;width:120px;height:24px">
                <div style="height:360px"></div>
                <input id="c2" style="display:block;width:120px;height:24px">
                <script>
                  window.addEventListener('focus', () => parent.__winEv.push('win-focus'));
                  window.addEventListener('blur', () => parent.__winEv.push('win-blur'));
                <\/script>
              </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    let send_tab = |p: &mut Page, shift: bool| {
        let mods = Modifiers { shift, ..Default::default() };
        for e in [
            WindowEvent::KeyDown { key: Key::Tab, code: "Tab".into(), key_code: 9, repeat: false, modifiers: mods },
            WindowEvent::KeyUp { key: Key::Tab, code: "Tab".into(), key_code: 9, modifiers: mods },
        ] {
            p.app.handle_event(e, &mut p.win);
        }
        p.tick();
    };

    // Focus p1 -> Tab -> Shadow button sbtn -> Tab -> enters iframe c1 (+ child window focus)
    // -> Tab -> c2 (+ scrolls child viewport, no extra window blur/focus) -> Tab -> exits to p2 (+ child window blur).
    page.eval("document.getElementById('p1').focus()");
    page.tick();
    send_tab(&mut page, false);
    assert_eq!(
        page.eval("document.getElementById('shost').shadowRoot.activeElement.id"),
        "sbtn",
        "Tab must enter Shadow DOM focusable controls"
    );
    send_tab(&mut page, false);
    assert_eq!(
        page.eval("document.getElementById('f').contentDocument.activeElement.id"),
        "c1",
        "Tab from main document must enter in-heap child iframe controls"
    );
    assert_eq!(page.eval("window.__winEv.join(',')"), "win-focus");

    send_tab(&mut page, false);
    assert_eq!(
        page.eval("document.getElementById('f').contentDocument.activeElement.id"),
        "c2"
    );
    assert_eq!(
        page.eval("window.__winEv.join(',')"),
        "win-focus",
        "moving focus within the same child realm must not refire window focus/blur"
    );
    let scroll_y: f64 = page
        .eval("String(document.getElementById('f').contentWindow.scrollY)")
        .parse()
        .unwrap();
    assert!(
        scroll_y > 100.0,
        "Tabbing to off-screen child control c2 must scroll child viewport, got scrollY={scroll_y}"
    );

    send_tab(&mut page, false);
    assert_eq!(page.eval("document.activeElement.id"), "p2");
    assert_eq!(
        page.eval("window.__winEv.join(',')"),
        "win-focus,win-blur",
        "exiting child iframe via Tab must fire child window blur"
    );

    // Shift+Tab from p2 re-enters child iframe at c2 and fires child window focus again.
    send_tab(&mut page, true);
    assert_eq!(
        page.eval("document.getElementById('f').contentDocument.activeElement.id"),
        "c2"
    );
    assert_eq!(page.eval("window.__winEv.join(',')"), "win-focus,win-blur,win-focus");
    drop(root_srv);
}

#[test]
fn child_form_target_top_and_blank_enforce_sandbox_activation_and_popups() {
    let (base, root_srv) = server(10, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        if req.starts_with("GET /popup-ok") {
            return response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", "<!doctype html><body>popup</body>");
        }
        if req.starts_with("GET /top-ok") {
            return response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", "<!doctype html><body>top-nav-ok</body>");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f_blocked" sandbox="allow-same-origin allow-scripts allow-forms" style="display:block;width:200px;height:40px;border:0"></iframe>
            <iframe id="f_pop" sandbox="allow-same-origin allow-scripts allow-forms allow-popups" style="display:block;width:200px;height:40px;border:0"></iframe>
            <iframe id="f_top" sandbox="allow-same-origin allow-scripts allow-forms allow-top-navigation-by-user-activation" style="display:block;width:200px;height:40px;border:0"></iframe>
            <script>
              document.getElementById('f_blocked').srcdoc =
                '<!doctype html><body style="margin:0"><form id="fm" action="/popup-ok" target="_blank"><button id="b" type="submit" style="width:160px;height:30px">Go</button></form></body>';
              document.getElementById('f_pop').srcdoc =
                '<!doctype html><body style="margin:0"><form id="fm" action="/popup-ok" target="_blank"><button id="b" type="submit" style="width:160px;height:30px">Go</button></form></body>';
              document.getElementById('f_top').srcdoc =
                '<!doctype html><body style="margin:0"><form id="fm" action="/top-ok" target="_top"><button id="b" type="submit" style="width:160px;height:30px">Top</button></form><script>document.getElementById("fm").submit();<\/script></body>';
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    // 1. Unactivated script form.submit() with target="_top" must be blocked under allow-top-navigation-by-user-activation.
    assert!(
        !page.app.cur_tab().url.to_string().contains("/top-ok"),
        "scripted target=_top form.submit() without user activation must be blocked"
    );

    // 2. target="_blank" form without allow-popups must NOT open a new tab.
    let (bx, by) = page.frame_point("f_blocked", 40.0, 15.0);
    page.click_at(bx, by);
    page.tick();
    assert_eq!(
        page.app.tabs.len(),
        1,
        "target=_blank form in sandboxed iframe without allow-popups must not open a new tab"
    );

    // 3. target="_blank" form WITH allow-popups opens a new tab.
    let (px, py) = page.frame_point("f_pop", 40.0, 15.0);
    page.click_at(px, py);
    page.tick();
    assert_eq!(
        page.app.tabs.len(),
        2,
        "target=_blank form with allow-popups must open a new tab"
    );
    assert!(page.app.tabs[1].url.to_string().contains("/popup-ok"));
    page.app.active_tab = 0;

    // 4. User-activated submit click on target="_top" WITH allow-top-navigation-by-user-activation navigates top!
    let (tx, ty) = page.frame_point("f_top", 40.0, 15.0);
    page.click_at(tx, ty);
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        page.app.tick(&mut page.win);
        if page.app.cur_tab().url.to_string().contains("/top-ok") {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        page.app.cur_tab().url.to_string().contains("/top-ok"),
        "user-activated target=_top form submit must navigate top under allow-top-navigation-by-user-activation"
    );
    drop(root_srv);
}

#[test]
fn child_mirror_preserves_cached_stylesheets_across_mutations_and_propagates_dark_mode() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let css_hits = Arc::new(AtomicUsize::new(0));
    let css_hits_srv = Arc::clone(&css_hits);
    let (base, root_srv) = server(10, move |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        if req.starts_with("GET /child-style.css ") {
            css_hits_srv.fetch_add(1, Ordering::SeqCst);
            return response(
                "200 OK",
                "Content-Type: text/css\r\n",
                "#box { width: 123px; height: 24px; } @media (prefers-color-scheme: dark) { #box { width: 211px; } }",
            );
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:300px;height:100px;border:0"></iframe>
            <script>
              document.getElementById('f').srcdoc =
                '<!doctype html><head><link rel="stylesheet" href="/child-style.css"></head><body style="margin:0"><div id="box"></div><span id="m">a</span></body>';
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    let initial_dark = page.app.cur_tab().dark_mode;
    let initial_expected = if initial_dark { "211" } else { "123" };
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(4) {
        page.app.tick(&mut page.win);
        if page.eval("String(document.getElementById('f').contentDocument.getElementById('box').offsetWidth)") == initial_expected {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        page.eval("String(document.getElementById('f').contentDocument.getElementById('box').offsetWidth)"),
        initial_expected
    );
    let hits_before = css_hits.load(Ordering::SeqCst);
    assert_eq!(hits_before, 1, "external child stylesheet must be fetched once initially");

    // Mutate unrelated child DOM node and tick: cached stylesheet must be preserved without refetching!
    page.eval("document.getElementById('f').contentDocument.getElementById('m').textContent = 'updated'");
    page.tick();
    assert_eq!(
        css_hits.load(Ordering::SeqCst),
        hits_before,
        "mutating child DOM must reuse preserved mirror stylesheets without refetching"
    );
    assert_eq!(
        page.eval("String(document.getElementById('f').contentDocument.getElementById('box').offsetWidth)"),
        initial_expected
    );

    // Toggle dark mode on the tab (both light and dark): child matchMedia & mirror CSS @media(prefers-color-scheme: dark) must update!
    let (vw, vh) = {
        let t = page.app.cur_tab();
        (t.viewport_w, t.viewport_h)
    };
    let toggled = !initial_dark;
    let toggled_expected = format!("{}|{}", toggled, if toggled { "211" } else { "123" });
    page.app.cur_tab_mut().set_viewport(vw, vh, toggled);
    page.tick();
    assert_eq!(
        page.eval(
            "String(document.getElementById('f').contentWindow.matchMedia('(prefers-color-scheme: dark)').matches) + '|' + document.getElementById('f').contentDocument.getElementById('box').offsetWidth"
        ),
        toggled_expected,
        "toggling tab dark_mode must propagate to child realms and visual mirrors"
    );
    drop(root_srv);
}

#[test]
fn child_manual_slot_container_queries_inline_write_import_node_and_teardown_gc() {
    let mut rt = runtime("<!doctype html><body></body>");
    rt.eval_script(
        r#"
        // 1. Manual slot assignment + @container query in synchronous child layout + inline document.write('<script>').
        const f = document.createElement('iframe');
        f.style.cssText = 'display:block;width:240px;height:140px;border:0';
        f.srcdoc = `<!doctype html><head><style>
          #cq { container-type: inline-size; width: 200px; }
          #inner { width: 40px; height: 20px; }
          @container (min-width: 150px) { #inner { width: 175px; } }
        </style></head><body style="margin:0">
          <div id="cq"><div id="inner"></div></div>
          <div id="mhost"><span id="slotted" style="display:block;height:33px">Hi</span></div>
          <script>
            const host = document.getElementById('mhost');
            const sr = host.attachShadow({ mode: 'open', slotAssignment: 'manual' });
            const slot = document.createElement('slot');
            sr.appendChild(slot);
            slot.assign(document.getElementById('slotted'));
            document.write('<div id="wdiv">written</div><script>window.__inlineWriteRan = 42;</scr' + 'ipt>');
          <\/script>
        </body>`;
        document.body.appendChild(f);
        window.__f = f;
        "#,
    )
    .unwrap();
    tick_rt(&mut rt, 12);

    assert_eq!(
        eval(
            &mut rt,
            r#"
            (() => {
                const cd = window.__f.contentDocument;
                const cw = window.__f.contentWindow;
                return [
                    cw.getComputedStyle(cd.getElementById('inner')).width,
                    Math.round(cd.getElementById('slotted').getBoundingClientRect().height),
                    cd.getElementById('wdiv').textContent,
                    cw.__inlineWriteRan,
                ].join('|');
            })()
            "#
        ),
        "175px|33|written|42",
        "child realm must support @container queries, manual slot.assign() in mirrors, and inline document.write('<script>')"
    );

    // 2. importNode(script, true) preserves script executability when appended to child document.
    rt.eval_script(
        r#"
        const pScript = document.createElement('script');
        pScript.textContent = 'window.__importedRan = (window === parent.__f.contentWindow);';
        const cloned = window.__f.contentDocument.importNode(pScript, true);
        window.__f.contentDocument.body.appendChild(cloned);
        "#,
    )
    .unwrap();
    tick_rt(&mut rt, 4);
    assert_eq!(
        eval(&mut rt, "String(window.__f.contentWindow.__importedRan)"),
        "true",
        "document.importNode(script, true) must remain executable when inserted into a child document"
    );

    // 3. Detaching an iframe with a pending ReadableStream reader releases stream roots so GC reclaims the realm.
    let before_active = rt.active_child_realm_count();
    rt.eval_script(
        r#"
        const f2 = document.createElement('iframe');
        document.body.appendChild(f2);
        f2.contentWindow.eval(`
          const rs = new ReadableStream({ start() {} });
          window.__reader = rs.getReader();
          window.__pendingRead = window.__reader.read();
        `);
        f2.remove();
        "#,
    )
    .unwrap();
    rt.collect_garbage();
    assert_eq!(
        rt.active_child_realm_count(),
        before_active,
        "detaching a child iframe with pending stream readers must drop realm task roots cleanly"
    );
}

#[test]
fn child_geometry_query_reflows_parent_in_realm_zero_preserving_vw_layout() {
    let mut rt = runtime(
        r#"<!doctype html><body style="margin:0">
            <div id="pbox" style="width:50vw;height:20px"></div>
            <iframe id="f" style="display:block;width:200px;height:100px;border:0"></iframe>
        </body>"#,
    );
    rt.viewport_size = (800.0, 600.0);
    rt.eval_script(
        r#"
        const f = document.getElementById('f');
        f.srcdoc = '<!doctype html><body style="margin:0"><div id="cbox" style="width:50vw;height:20px"></div></body>';
        "#,
    )
    .unwrap();
    tick_rt(&mut rt, 10);

    // Baseline: parent 50vw is 400px on an 800px viewport.
    assert_eq!(eval(&mut rt, "String(document.getElementById('pbox').offsetWidth)"), "400");

    // Mutate parent DOM so parent layout is dirty, then force layout from INSIDE
    // the child realm (where viewport_size is 200x100). Parent 50vw MUST stay 400px!
    let res = eval(
        &mut rt,
        r#"
        (() => {
            const marker = document.createElement('div');
            document.body.appendChild(marker);
            const f = document.getElementById('f');
            const childW = f.contentWindow.eval("document.getElementById('cbox').offsetWidth");
            const parentW = document.getElementById('pbox').offsetWidth;
            return `${childW}|${parentW}`;
        })()
        "#,
    );
    assert_eq!(
        res, "100|400",
        "child geometry read forcing a dirty parent reflow must run parent reflow in realm 0 (800px viewport), not child realm (200px)"
    );
}

#[test]
fn child_scripted_window_scroll_to_and_scroll_top_dispatch_scroll_event() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:240px;height:120px;border:0"></iframe>
            <script>
              window.__scrolls = [];
              const f = document.getElementById('f');
              f.srcdoc = `<!doctype html><body style="margin:0">
                <div style="height:800px"></div>
                <script>
                  window.addEventListener('scroll', () => parent.__scrolls.push(Math.round(window.scrollY)));
                <\/script>
              </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();
    assert_eq!(page.eval("window.__scrolls.join(',')"), "");

    // 1. window.scrollTo(0, 200) moves child mirror AND fires window scroll listener once.
    page.eval("document.getElementById('f').contentWindow.scrollTo(0, 200)");
    page.tick();
    assert_eq!(
        page.eval("Math.round(document.getElementById('f').contentWindow.scrollY) + '|' + window.__scrolls.join(',')"),
        "200|200",
        "scripted child window.scrollTo() must notify child scroll listeners once mirror moves"
    );

    // 2. documentElement.scrollTop = 320 moves child mirror AND fires scroll listener again.
    page.eval("document.getElementById('f').contentDocument.documentElement.scrollTop = 320");
    page.tick();
    assert_eq!(
        page.eval("Math.round(document.getElementById('f').contentWindow.scrollY) + '|' + window.__scrolls.join(',')"),
        "320|200,320",
        "scripted child documentElement.scrollTop must notify child scroll listeners"
    );

    // 3. Re-scrolling to the same offset must NOT dispatch a duplicate scroll event.
    page.eval("document.getElementById('f').contentWindow.scrollTo(0, 320)");
    page.tick();
    assert_eq!(page.eval("window.__scrolls.join(',')"), "200,320");
    drop(root_srv);
}

#[test]
fn cross_realm_global_delete_removes_child_environment_binding() {
    let mut rt = runtime("<!doctype html><body></body>");
    let res = eval(
        &mut rt,
        r#"
        (() => {
            const f = document.createElement('iframe');
            document.body.appendChild(f);
            const cw = f.contentWindow;
            cw.x = 23;
            const before = cw.eval('typeof x');
            const deleted = delete cw.x;
            const after = cw.eval('typeof x');
            const hasProp = 'x' in cw;

            // Non-configurable global var binding declared by <script> must not be deleted across realms,
            // while eval-declared var bindings are configurable per ECMAScript spec.
            const s = f.contentDocument.createElement('script');
            s.textContent = 'var y = 7;';
            f.contentDocument.body.appendChild(s);
            const delVar = delete cw.y;
            const afterVar = cw.eval('typeof y');
            cw.eval('var z = 9;');
            const delEvalVar = delete cw.z;
            const afterEvalVar = cw.eval('typeof z');

            // Cross-realm Window and Location must not be structuredCloneable.
            let winCloneErr = '';
            try { structuredClone(cw); } catch (e) { winCloneErr = e.name; }
            let locCloneErr = '';
            try { structuredClone(cw.location); } catch (e) { locCloneErr = e.name; }

            return [before, deleted, after, hasProp, delVar, afterVar, delEvalVar, afterEvalVar, winCloneErr, locCloneErr].join('|');
        })()
        "#,
    );
    assert_eq!(
        res, "number|true|undefined|false|false|number|true|undefined|DataCloneError|DataCloneError",
        "deleting a cross-realm global property must remove its binding from the owning global environment"
    );
}

#[test]
fn child_parser_scripts_wait_for_preceding_blocking_stylesheets() {
    let (base, root_srv) = server(10, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        if req.starts_with("GET /slow-style.css ") {
            std::thread::sleep(Duration::from_millis(120));
            return response(
                "200 OK",
                "Content-Type: text/css\r\n",
                "#box { width: 321px; height: 24px; }",
            );
        }
        if req.starts_with("GET /missing.css ") {
            return response("404 Not Found", "Content-Type: text/plain\r\n", "missing");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:400px;height:120px;border:0"></iframe>
            <iframe id="f404" style="display:block;width:200px;height:60px;border:0"></iframe>
            <script>
              window.__seq = [];
              const f = document.getElementById('f');
              f.addEventListener('load', () => window.__seq.push('iframe-load'));
              f.srcdoc = `<!doctype html><head>
                <script>parent.__seq.push('pre:' + document.readyState);<\/script>
                <link rel="stylesheet" href="/slow-style.css">
              </head><body style="margin:0">
                <div id="box"></div>
                <script>
                  const b = document.getElementById('box');
                  parent.__duringWidth = b.offsetWidth;
                  parent.__duringComputed = getComputedStyle(b).width;
                  parent.__seq.push('post:' + b.offsetWidth);
                <\/script>
              </body>`;

              const f404 = document.getElementById('f404');
              f404.srcdoc = `<!doctype html><head>
                <link rel="stylesheet" href="/missing.css">
              </head><body>
                <script>parent.__after404 = 'ran';<\/script>
              </body>`;
            </script></body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    assert_eq!(
        page.eval("String(window.__duringWidth) + '|' + window.__duringComputed + '|' + window.__seq.join(',')"),
        "321|321px|pre:loading,post:321,iframe-load",
        "classic parser scripts following a blocking <link rel=stylesheet> in child srcdoc must wait until the stylesheet loads"
    );
    assert_eq!(
        page.eval("String(window.__after404)"),
        "ran",
        "a 404 blocking stylesheet in child srcdoc must settle and unblock following parser scripts without deadlocking"
    );
    drop(root_srv);
}

#[test]
fn child_html_factory_constructors_and_cross_realm_url_strings_use_child_realm() {
    let mut rt = runtime("<!doctype html><body><iframe id=\"f\"></iframe></body>");

    let res = eval(
        &mut rt,
        r#"
        (() => {
            const f = document.getElementById('f');
            const cw = f.contentWindow;
            const cd = f.contentDocument;

            const base = cd.createElement('base');
            base.setAttribute('href', 'https://example.test/assets/');
            cd.head.appendChild(base);

            // Construct via child constructors from BOTH child eval and parent directly.
            const imgChild = cw.eval('new Image(10, 20)');
            const imgParent = new cw.Image(30, 40);
            imgChild.setAttribute('src', 'pic.svg');
            imgParent.setAttribute('src', 'logo.png');

            const aud = new cw.Audio('sound.ogg');
            const opt = new cw.Option('Label', 'val');

            // Verify Image/Audio/Option prototypes, ownerDocument, and child base URL resolution.
            const imgOk =
                imgChild.ownerDocument === cd &&
                imgParent.ownerDocument === cd &&
                imgChild instanceof cw.HTMLImageElement &&
                imgChild instanceof cw.Image &&
                !(imgChild instanceof window.HTMLImageElement) &&
                imgParent instanceof cw.HTMLImageElement &&
                imgParent instanceof cw.Image &&
                imgChild.src === 'https://example.test/assets/pic.svg' &&
                imgParent.src === 'https://example.test/assets/logo.png';

            const audOk =
                aud.ownerDocument === cd &&
                aud instanceof cw.HTMLAudioElement &&
                aud instanceof cw.Audio &&
                !(aud instanceof window.HTMLAudioElement);

            const optOk =
                opt.ownerDocument === cd &&
                opt.firstChild !== null &&
                opt.firstChild.ownerDocument === cd &&
                opt instanceof cw.HTMLOptionElement &&
                opt instanceof cw.Option &&
                !(opt instanceof window.HTMLOptionElement) &&
                opt.textContent === 'Label' &&
                opt.value === 'val';

            // Anchor stringifiers from parent must resolve against child base URL.
            const a = cd.createElement('a');
            a.setAttribute('href', 'doc.html');
            const anchorOk =
                a.toString() === 'https://example.test/assets/doc.html' &&
                String(a) === 'https://example.test/assets/doc.html';

            // String(cw.location) and location.href/protocol from BOTH parent and child must
            // return the child doc URL (`about:blank`), while parent.location.href returns parent URL.
            const locOk =
                String(cw.location) === 'about:blank' &&
                cw.eval('String(location)') === 'about:blank' &&
                cw.eval('location.href') === 'about:blank' &&
                cw.eval('location.protocol') === 'about:' &&
                cw.eval('parent.location.href') === 'https://example.test/page.html';

            // Calling child EventTarget without `new` from parent must throw TypeError.
            let etErr = '';
            try { cw.EventTarget(); } catch (e) { etErr = e.name; }

            // insertAdjacentHTML / outerHTML in child must keep child ownerDocument.
            const host = cd.createElement('div');
            cd.body.appendChild(host);
            host.insertAdjacentHTML('beforeend', '<span id="ins">ok</span>');
            const ins = cd.getElementById('ins');
            const insOk = ins !== null && ins.ownerDocument === cd && ins instanceof cw.HTMLSpanElement;
            ins.outerHTML = '<b id="rep">ok</b>';
            const rep = cd.getElementById('rep');
            const repOk = rep !== null && rep.ownerDocument === cd && rep instanceof cw.HTMLElement;

            // Constructed CSSStyleSheet in child works cleanly.
            const sheet = new cw.CSSStyleSheet();
            sheet.replaceSync('body { color: rgb(1, 2, 3); }');
            cd.adoptedStyleSheets = [sheet];
            const sheetOk = sheet instanceof cw.CSSStyleSheet && cd.adoptedStyleSheets.length === 1;

            return [imgOk, audOk, optOk, anchorOk, locOk, etErr, insOk, repOk, sheetOk].join('|');
        })()
        "#,
    );
    assert_eq!(
        res, "true|true|true|true|true|TypeError|true|true|true",
        "child Image/Audio/Option constructors, hyperlink/location stringifiers, EventTarget, markup fragments, and constructed sheets must stay bound to the child realm"
    );
}

#[test]
fn child_file_reader_and_abort_signal_timeout_run_in_owning_realm_and_cancel_on_detach() {
    let mut rt = runtime("<!doctype html><body><iframe id=\"f\"></iframe><iframe id=\"f2\"></iframe></body>");

    rt.eval_script(
        r#"
        const f = document.getElementById('f');
        const cw = f.contentWindow;

        window.__fr = 'pending';
        cw.eval(`
            const fr = new FileReader();
            fr.onload = (ev) => {
                parent.__fr = [
                    fr.result instanceof ArrayBuffer,
                    !(fr.result instanceof parent.ArrayBuffer),
                    ev instanceof ProgressEvent,
                    !(ev instanceof parent.ProgressEvent),
                    new Uint8Array(fr.result).length,
                ].join(',');
            };
            fr.readAsArrayBuffer(new Blob(['hello']));
        `);

        // Synchronous abort() called from parent via parent's FileReader.prototype must still fire child ProgressEvent.
        const frAbort = new cw.FileReader();
        window.__frAbort = 'pending';
        frAbort.onabort = (ev) => {
            window.__frAbort = (ev instanceof cw.ProgressEvent) + ',' + !(ev instanceof window.ProgressEvent);
        };
        frAbort.readAsArrayBuffer(new cw.Blob(['abc']));
        FileReader.prototype.abort.call(frAbort);

        // Child AbortSignal.timeout() must create TimeoutError and abort Event in child realm.
        window.__timeout = 'pending';
        cw.eval(`
            const sig = AbortSignal.timeout(10);
            sig.addEventListener('abort', (ev) => {
                parent.__timeout = [
                    sig.reason instanceof DOMException,
                    !(sig.reason instanceof parent.DOMException),
                    sig.reason.name,
                    ev instanceof Event,
                    !(ev instanceof parent.Event),
                ].join(',');
            });
        `);

        // Child AbortSignal.any([parentCtrl.signal]) must dispatch child Event when parent aborts.
        const parentCtrl = new AbortController();
        const linked = cw.AbortSignal.any([parentCtrl.signal]);
        window.__linked = 'pending';
        linked.addEventListener('abort', (ev) => {
            window.__linked = (ev instanceof cw.Event) + ',' + !(ev instanceof window.Event);
        });
        parentCtrl.abort('stop');

        // Detaching f2 before FileReader and AbortSignal.timeout fire must cancel both cleanly.
        const f2 = document.getElementById('f2');
        const cw2 = f2.contentWindow;
        window.__detachedFired = 0;
        const fr2 = new cw2.FileReader();
        fr2.onload = () => { window.__detachedFired++; };
        fr2.onloadend = () => { window.__detachedFired++; };
        fr2.readAsArrayBuffer(new cw2.Blob(['drop']));
        const sig2 = cw2.AbortSignal.timeout(10);
        sig2.addEventListener('abort', () => { window.__detachedFired++; });
        f2.remove();
        "#,
    )
    .unwrap();

    // Advance virtual/wall clock past the 10ms timeout and pump FileReader + events ticks.
    std::thread::sleep(Duration::from_millis(25));
    tick_rt(&mut rt, 10);

    assert_eq!(
        eval(&mut rt, "window.__fr"),
        "true,true,true,true,5",
        "FileReader.readAsArrayBuffer() in a child iframe must allocate its ArrayBuffer and ProgressEvent in the child realm"
    );
    assert_eq!(
        eval(&mut rt, "window.__frAbort"),
        "true,true",
        "FileReader.abort() must dispatch ProgressEvent from the reader's owning realm"
    );
    assert_eq!(
        eval(&mut rt, "window.__timeout"),
        "true,true,TimeoutError,true,true",
        "AbortSignal.timeout() in a child iframe must create TimeoutError and abort Event in the child realm"
    );
    assert_eq!(
        eval(&mut rt, "window.__linked"),
        "true,true",
        "AbortSignal.any() dependent signal in a child iframe must receive abort Event from the child realm"
    );
    assert_eq!(
        eval(&mut rt, "String(window.__detachedFired)"),
        "0",
        "pending FileReader reads and AbortSignal.timeout deadlines in a removed iframe must be discarded"
    );
}

#[test]
fn cross_realm_deferred_function_prototype_materializes_in_function_realm() {
    let mut rt = runtime("<!doctype html><body><iframe id=\"f\"></iframe></body>");

    let res = eval(
        &mut rt,
        r#"
        (() => {
            const f = document.getElementById('f');
            const cw = f.contentWindow;

            cw.eval(`
                function F() {}
                function* G() { yield 1; }
                async function* AG() { yield 2; }
                function DetachedFn() {}
                window.F = F;
                window.G = G;
                window.AG = AG;
                window.DetachedFn = DetachedFn;
            `);

            // Touch .prototype from the PARENT realm FIRST (before child constructs/calls them).
            const fProto = cw.F.prototype;
            const gProto = cw.G.prototype;
            const agProto = cw.AG.prototype;

            const fInstChild = cw.eval('new F()');
            const fInstParent = new cw.F();

            const childGenIterProto = Object.getPrototypeOf(cw.eval('(function*(){}).prototype'));
            const childAsyncGenIterProto = Object.getPrototypeOf(cw.eval('(async function*(){}).prototype'));

            const fOk =
                fProto instanceof cw.Object &&
                !(fProto instanceof window.Object) &&
                fProto.constructor === cw.F &&
                fInstChild instanceof cw.Object &&
                !(fInstChild instanceof window.Object) &&
                fInstParent instanceof cw.Object &&
                !(fInstParent instanceof window.Object);

            const gOk =
                Object.getPrototypeOf(gProto) === childGenIterProto &&
                Object.getPrototypeOf(gProto) !== Object.getPrototypeOf((function*(){}).prototype);

            const agOk =
                Object.getPrototypeOf(agProto) === childAsyncGenIterProto &&
                Object.getPrototypeOf(agProto) !== Object.getPrototypeOf((async function*(){}).prototype);

            // Even after detaching the iframe, reading an unmaterialized child function's prototype
            // must still materialize using its owning realm's Object.prototype.
            const childObj = cw.Object;
            const detachedFn = cw.DetachedFn;
            f.remove();
            const dProto = detachedFn.prototype;
            const dOk =
                dProto instanceof childObj &&
                !(dProto instanceof window.Object) &&
                new detachedFn() instanceof childObj;

            return [fOk, gOk, agOk, dOk].join('|');
        })()
        "#,
    );
    assert_eq!(
        res, "true|true|true|true",
        "deferred function/generator prototypes accessed from another realm must materialize in the function's own realm"
    );
}

#[test]
fn child_scroll_into_view_and_get_animations_flush_child_layout_without_prior_rect() {
    let mut rt = runtime(
        "<!doctype html><body style=\"margin:0\"><iframe id=\"f\" style=\"display:block;width:300px;height:200px;border:0\"></iframe></body>",
    );

    let res = eval(
        &mut rt,
        r#"
        (() => {
            const f = document.getElementById('f');
            const cw = f.contentWindow;
            const cd = f.contentDocument;

            cd.body.style.margin = '0';
            const spacer = cd.createElement('div');
            spacer.id = 'spacer';
            spacer.style.height = '1500px';
            const target = cd.createElement('div');
            target.id = 'target';
            target.style.height = '60px';
            const tail = cd.createElement('div');
            tail.style.height = '400px';
            cd.body.appendChild(spacer);
            cd.body.appendChild(target);
            cd.body.appendChild(tail);

            // Call scrollIntoView() directly with NO prior getBoundingClientRect().
            target.scrollIntoView();
            const y1 = Math.round(cw.scrollY);

            // Calling child document.getAnimations() must not wipe child layout bounds.
            const animsLen = cd.getAnimations().length;

            // Resize spacer and call scrollIntoView() again — must flush fresh child layout.
            spacer.style.height = '2000px';
            target.scrollIntoView();
            const y2 = Math.round(cw.scrollY);

            return [y1, animsLen, y2].join('|');
        })()
        "#,
    );
    assert_eq!(
        res, "1500|0|2000",
        "Element.scrollIntoView() inside a child iframe must flush child layout immediately and after mutations"
    );
}

#[test]
fn child_focused_media_controls_handle_keyboard_shortcuts_in_child_realm() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <iframe id="f" style="display:block;width:360px;height:200px;border:0"></iframe>
            <script>
              document.getElementById('f').srcdoc = `<!doctype html><body style="margin:0">
                <video id="v" controls style="width:240px;height:120px"></video>
                <div style="height:1200px"></div>
                <script>
                  window.__volEvents = 0;
                  window.__volRealmOk = true;
                  const v = document.getElementById('v');
                  v.addEventListener('volumechange', (e) => {
                    window.__volEvents++;
                    if (!(e instanceof Event) || (e instanceof parent.Event)) {
                      window.__volRealmOk = false;
                    }
                  });
                  v.focus();
                <\/script>
              </body>`;
            </script>
        </body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();

    // Ensure child video has focus, then press M (mute), ArrowDown (volume -0.05), ArrowUp (volume +0.05).
    page.eval("document.getElementById('f').contentDocument.getElementById('v').focus()");
    page.tick();
    let mods = Modifiers::default();
    for (key, code, key_code) in [
        (Key::Char('m'), "KeyM", 77u32),
        (Key::Down, "ArrowDown", 40u32),
        (Key::Down, "ArrowDown", 40u32),
        (Key::Up, "ArrowUp", 38u32),
    ] {
        page.app.handle_event(
            WindowEvent::KeyDown {
                key,
                code: code.to_owned(),
                key_code,
                modifiers: mods,
                repeat: false,
            },
            &mut page.win,
        );
        page.tick();
    }

    let state = page.eval(
        r#"(() => {
            const cw = document.getElementById('f').contentWindow;
            const v = cw.document.getElementById('v');
            return [
                v.muted,
                Math.round(v.volume * 100),
                cw.scrollY,
                cw.__volEvents >= 4,
                cw.__volRealmOk,
            ].join('|');
        })()"#,
    );
    assert_eq!(
        state, "true|95|0|true|true",
        "focused <video controls> in a child iframe must handle M/Arrow keys via media_key in child realm without scrolling"
    );

    // preventDefault() on keydown must cancel media_key.
    page.eval(
        r#"
        const cw = document.getElementById('f').contentWindow;
        cw.document.getElementById('v').addEventListener('keydown', e => e.preventDefault());
        "#,
    );
    page.app.handle_event(
        WindowEvent::KeyDown {
            key: Key::Char('m'),
            code: "KeyM".to_owned(),
            key_code: 77,
            modifiers: mods,
            repeat: false,
        },
        &mut page.win,
    );
    page.tick();
    assert_eq!(
        page.eval("String(document.getElementById('f').contentDocument.getElementById('v').muted)"),
        "true",
        "preventDefault() on keydown must prevent native media_key toggle"
    );
    drop(root_srv);
}

#[test]
fn child_visual_mirror_supports_ordinary_text_selection_highlight_and_copy() {
    let (base, root_srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r##"<!doctype html><body style="margin:0">
            <div id="outer" style="height:24px">outer</div>
            <iframe id="f" style="display:block;width:400px;height:140px;border:0"></iframe>
            <script>
              document.getElementById('f').srcdoc = `<!doctype html><body style="margin:0;padding:8px;font:16px sans-serif">
                <p id="p" style="margin:0;line-height:24px">Hello selectable child text</p>
                <script>
                  window.__clicks = 0;
                  document.getElementById('p').addEventListener('click', () => { window.__clicks++; });
                <\/script>
              </body>`;
            </script>
        </body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });

    let mut page = Page::open(&base);
    page.tick();
    let mods = Modifiers::default();
    let (x0, y0) = page.frame_point("f", 10.0, 18.0);
    let (x1, y1) = page.frame_point("f", 260.0, 18.0);

    page.app.handle_event(
        WindowEvent::MouseDown {
            button: MouseButton::Left,
            x: x0,
            y: y0,
            modifiers: mods,
        },
        &mut page.win,
    );
    page.tick();
    page.app.handle_event(
        WindowEvent::MouseMove {
            x: x1,
            y: y1,
            modifiers: mods,
        },
        &mut page.win,
    );
    page.tick();
    page.app.handle_event(
        WindowEvent::MouseUp {
            button: MouseButton::Left,
            x: x1,
            y: y1,
            modifiers: mods,
        },
        &mut page.win,
    );
    page.tick();

    let tab = &page.app.tabs[page.app.active_tab];
    let selected = tab.active_selected_text().to_owned();
    let rect_count = tab.active_selection_rect_count();
    let has_sel = tab.has_selection();
    assert!(
        has_sel && rect_count > 0 && selected.contains("Hello") && selected.contains("selectable"),
        "dragging across ordinary text inside an in-heap visual mirror must select text and produce highlight rects, got has_sel={has_sel} rects={rect_count} text={selected:?}"
    );
    assert_eq!(
        page.eval("String(document.getElementById('f').contentWindow.__clicks)"),
        "0",
        "releasing a text-selection drag in a child visual mirror must not fire a spurious click"
    );

    // Clicking outside the iframe clears the child visual mirror selection.
    let (ox, oy) = page.frame_point("f", 10.0, -12.0);
    page.app.handle_event(
        WindowEvent::MouseDown {
            button: MouseButton::Left,
            x: ox,
            y: oy,
            modifiers: mods,
        },
        &mut page.win,
    );
    page.app.handle_event(
        WindowEvent::MouseUp {
            button: MouseButton::Left,
            x: ox,
            y: oy,
            modifiers: mods,
        },
        &mut page.win,
    );
    page.tick();
    let tab = &page.app.tabs[page.app.active_tab];
    assert!(
        !tab.has_selection() && tab.active_selected_text().is_empty(),
        "clicking outside the iframe must clear the child mirror selection"
    );
    drop(root_srv);
}

#[test]
fn child_web_fonts_synchronize_to_owning_realm_canvas_without_leaking_to_parent() {
    fn words(values: &[u16]) -> Vec<u8> {
        values.iter().flat_map(|n| n.to_be_bytes()).collect()
    }
    fn triangle_woff2() -> Vec<u8> {
        let mut head = vec![0; 54];
        head[18..20].copy_from_slice(&1000u16.to_be_bytes());
        let mut hhea = vec![0; 36];
        hhea[4..8].copy_from_slice(&words(&[800, (-200i16) as u16]));
        hhea[34..36].copy_from_slice(&2u16.to_be_bytes());
        let maxp = words(&[1, 0, 2]);
        let cmap = words(&[
            0, 1, 3, 10, 0, 12, 12, 0, 0, 28, 0, 0, 0, 1, 0, 65, 0, 65, 0, 1,
        ]);
        let hmtx = vec![3, 1, 244, 1, 244];
        let mut glyf = words(&[0, 0, 2, 0]);
        for len in [4u32, 1, 3, 5, 0, 4, 0] {
            glyf.extend(len.to_be_bytes());
        }
        glyf.extend(words(&[0, 1]));
        glyf.extend([3, 0, 13, 94, 0, 144, 199, 187, 0, 0, 0, 0, 0]);
        let mut fvar = words(&[1, 0, 16, 2, 1, 20, 0, 8]);
        fvar.extend(b"wght");
        fvar.extend(words(&[400, 0, 400, 0, 800, 0, 0, 256]));
        let mut gvar = words(&[1, 0, 1, 0, 0, 26, 2, 0, 0, 26, 0, 0, 10]);
        gvar.extend(words(&[1, 10, 9, 0x8000, 0x4000]));
        gvar.extend([6, 0, 100, 50, 0, 100, 0, 0, 0x86, 0]);

        let mut bytes = vec![0; 48];
        bytes[..4].copy_from_slice(b"wOF2");
        bytes[4..8].copy_from_slice(&65536u32.to_be_bytes());
        bytes[12..14].copy_from_slice(&9u16.to_be_bytes());
        let mut raw = Vec::new();
        let mut total = 12 + 16 * 9;
        for (code, table, transformed) in [
            (0, cmap, None),
            (1, head, None),
            (2, hhea, None),
            (67, hmtx, Some(8)),
            (4, maxp, None),
            (10, glyf, Some(22)),
            (11, vec![], Some(6)),
            (47, fvar, None),
            (48, gvar, None),
        ] {
            let len = transformed.unwrap_or(table.len());
            total += len.next_multiple_of(4);
            bytes.extend([code, len as u8]);
            if transformed.is_some() {
                bytes.push(table.len() as u8);
            }
            raw.extend(table);
        }
        let block = (((raw.len() as u32 - 1) << 4) | (1 << 20)).to_le_bytes();
        bytes[16..20].copy_from_slice(&(total as u32).to_be_bytes());
        bytes[20..24].copy_from_slice(&(raw.len() as u32 + 4).to_be_bytes());
        bytes.extend_from_slice(&block[..3]);
        bytes.extend(raw);
        bytes.push(3);
        bytes.resize(bytes.len().next_multiple_of(4), 0);
        let size = bytes.len() as u32;
        bytes[8..12].copy_from_slice(&size.to_be_bytes());
        bytes
    }

    let font_bytes = triangle_woff2();
    let (base, root_srv) = common::server_bytes(4, move |req, _| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "").into_bytes();
        }
        if req.starts_with("GET /child-tri.woff2 ") {
            let mut out = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: font/woff2\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                font_bytes.len()
            )
            .into_bytes();
            out.extend_from_slice(&font_bytes);
            return out;
        }
        let html = r##"<!doctype html><body style="margin:0">
            <canvas id="pc" width="120" height="40"></canvas>
            <iframe id="f" style="display:block;width:300px;height:120px;border:0"></iframe>
            <script>
              document.getElementById('f').srcdoc = `<!doctype html><head><style>
                @font-face { font-family: "ChildTri"; font-weight: 400 800; src: url("/child-tri.woff2"); }
                #s { display: inline-block; font: 400 20px "ChildTri"; }
              </style></head><body style="margin:0">
                <span id="s">AAA</span>
                <canvas id="cc" width="120" height="40"></canvas>
              </body>`;
            </script>
        </body>"##;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html).into_bytes()
    });

    let mut page = Page::open(&base);
    let start = Instant::now();
    loop {
        page.tick();
        let w = page.eval(
            r#"(() => {
                const cd = document.getElementById('f').contentDocument;
                const c = cd && cd.getElementById('cc');
                if (!c) return '0';
                const ctx = c.getContext('2d');
                ctx.font = '400 20px "ChildTri"';
                return String(Math.round(ctx.measureText('AAA').width * 100) / 100);
            })()"#,
        );
        if w == "30" || start.elapsed() > Duration::from_secs(5) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    let res = page.eval(
        r#"(() => {
            const cw = document.getElementById('f').contentWindow;
            const cd = cw.document;
            const domW = Math.round(cd.getElementById('s').getBoundingClientRect().width * 100) / 100;

            const cctx = cd.getElementById('cc').getContext('2d');
            cctx.font = '400 20px "ChildTri"';
            const childCanvasW = Math.round(cctx.measureText('AAA').width * 100) / 100;
            // Cross-realm method invocation via parent prototype must still use child canvas realm fonts.
            const crossCanvasW = Math.round(CanvasRenderingContext2D.prototype.measureText.call(cctx, 'AAA').width * 100) / 100;
            cctx.fillStyle = '#000';
            cctx.fillText('AAA', 0, 20);
            const ink = cctx.getImageData(0, 0, 40, 25).data.some((v, i) => i % 4 === 3 && v > 0);

            const pctx = document.getElementById('pc').getContext('2d');
            pctx.font = '400 20px "ChildTri"';
            const parentCanvasW = Math.round(pctx.measureText('AAA').width * 100) / 100;

            return [domW === 30, childCanvasW === 30, crossCanvasW === 30, ink, parentCanvasW !== 30].join('|');
        })()"#,
    );
    assert_eq!(
        res, "true|true|true|true|true",
        "child @font-face must synchronize to the child realm's canvas/text metrics without leaking to the parent realm"
    );
    drop(root_srv);
}

#[test]
fn window_focus_blur_activity_events_notify_only_focused_child_chain() {
    let mut rt = runtime(
        r#"<!doctype html><body>
            <input id="main-in">
            <iframe id="f1"></iframe>
            <iframe id="f2"></iframe>
        </body>"#,
    );
    rt.initialize_visibility(true, true);

    rt.eval_script(
        r#"
        window.__log = [];
        const record = (tag, win) => {
            win.addEventListener('blur', () => window.__log.push(tag + ':blur:' + win.document.hasFocus()));
            win.addEventListener('focus', () => window.__log.push(tag + ':focus:' + win.document.hasFocus()));
        };
        record('main', window);

        const f1 = document.getElementById('f1');
        const f2 = document.getElementById('f2');
        record('f1', f1.contentWindow);
        record('f2', f2.contentWindow);

        const c1In = f1.contentDocument.createElement('input');
        c1In.id = 'c1-in';
        f1.contentDocument.body.appendChild(c1In);

        const nested = f1.contentDocument.createElement('iframe');
        nested.id = 'nested';
        f1.contentDocument.body.appendChild(nested);
        record('nested', nested.contentWindow);

        const nIn = nested.contentDocument.createElement('input');
        nIn.id = 'n-in';
        nested.contentDocument.body.appendChild(nIn);

        // 1. Focus an input in the main document: children must NOT receive blur/focus.
        document.getElementById('main-in').focus();
        "#,
    )
    .unwrap();

    rt.update_visibility(true, false);
    rt.update_visibility(true, true);
    assert_eq!(
        eval(&mut rt, "window.__log.join(',')"),
        "main:blur:false,main:focus:true",
        "browser focus loss/gain while main document has focus must not broadcast blur/focus to unfocused child windows"
    );

    // 2. Focus an input inside nested iframe (main -> f1 -> nested); sibling f2 remains unfocused.
    rt.eval_script(
        r#"
        document.getElementById('f1').contentDocument.getElementById('nested').contentDocument.getElementById('n-in').focus();
        window.__log.length = 0;
        "#,
    )
    .unwrap();
    rt.update_visibility(true, false);
    rt.update_visibility(true, true);
    assert_eq!(
        eval(&mut rt, "window.__log.join(',')"),
        "main:blur:false,nested:blur:false,f1:blur:false,main:focus:true,f1:focus:true,nested:focus:true",
        "browser focus loss/gain while a nested child has focus must notify only the focused child-realm chain, not unfocused sibling iframes"
    );
}

#[test]
fn discarding_child_iframe_revokes_child_created_blob_urls_and_reclaims_realm() {
    let mut rt = runtime("<!doctype html><body><iframe id=\"f1\"></iframe><iframe id=\"f2\"></iframe></body>");

    rt.eval_script(
        r#"
        (() => {
            const parentBlob = new Blob(['from-parent']);

            // f1: child creates two Blob URLs (one from child Blob, one from parent Blob).
            const f1 = document.getElementById('f1');
            const cw1 = f1.contentWindow;
            window.__uChildBlob = cw1.URL.createObjectURL(new cw1.Blob(['from-child']));
            window.__uParentBlobByChild = cw1.URL.createObjectURL(parentBlob);

            // f2: parent creates a Blob URL from a child Blob — owned by parent document!
            const f2 = document.getElementById('f2');
            const cw2 = f2.contentWindow;
            window.__uChildBlobByParent = URL.createObjectURL(new cw2.Blob(['held-by-parent']));

            window.__before = '';
            Promise.all([
                fetch(window.__uChildBlob).then(r => r.text()),
                fetch(window.__uParentBlobByChild).then(r => r.text()),
                fetch(window.__uChildBlobByParent).then(r => r.text()),
            ]).then(vals => { window.__before = vals.join('|'); });
        })();
        "#,
    )
    .unwrap();
    tick_rt(&mut rt, 8);
    assert_eq!(
        eval(&mut rt, "window.__before"),
        "from-child|from-parent|held-by-parent",
        "blob URLs must resolve before iframe teardown"
    );

    // Detach f1 with zero retained references to cw1/f1: both URLs created by f1 must be revoked and f1's realm reclaimed!
    rt.eval_script("document.getElementById('f1').remove();").unwrap();
    rt.collect_garbage();
    assert_eq!(
        rt.active_child_realm_count(),
        1,
        "only f2 should remain active after removing f1"
    );
    assert_eq!(
        rt.live_realm_count(),
        2,
        "discarded f1 realm must be reclaimed by GC once its child-created Blob URLs are revoked (main + f2 only)"
    );

    // Detach f2: parent-created URL referencing f2's Blob must STILL resolve!
    rt.eval_script(
        r#"
        document.getElementById('f2').remove();
        window.__after = ['', '', ''];
        fetch(window.__uChildBlob).then(() => { window.__after[0] = 'ok'; }, () => { window.__after[0] = 'revoked'; });
        fetch(window.__uParentBlobByChild).then(() => { window.__after[1] = 'ok'; }, () => { window.__after[1] = 'revoked'; });
        fetch(window.__uChildBlobByParent).then(r => r.text()).then(t => { window.__after[2] = t; }, () => { window.__after[2] = 'revoked'; });
        "#,
    )
    .unwrap();
    tick_rt(&mut rt, 8);
    assert_eq!(
        eval(&mut rt, "window.__after.join('|')"),
        "revoked|revoked|held-by-parent",
        "tearing down a child iframe must revoke URLs created by that child (even for parent Blobs) while preserving parent-created URLs"
    );

    // Explicitly revoking parent's URL releases f2's Blob and allows GC to reclaim f2's realm too.
    rt.eval_script("URL.revokeObjectURL(window.__uChildBlobByParent);").unwrap();
    rt.collect_garbage();
    assert_eq!(
        rt.live_realm_count(),
        1,
        "revoking the remaining parent-owned Blob URL must allow GC to reclaim f2's realm"
    );
}

#[test]
fn child_readable_stream_internal_reactions_use_child_realm_prototypes() {
    let mut rt = runtime("<!doctype html><body><iframe id=\"f\"></iframe></body>");

    rt.eval_script(
        r#"
        const f = document.getElementById('f');
        const cw = f.contentWindow;
        window.__fromRes = 'pending';
        window.__iterRes = 'pending';
        window.__pullRes = 'pending';
        window.__crossRes = 'pending';

        // 1. ReadableStream.from([1]).getReader().read() entirely inside child realm.
        cw.eval(`
            ReadableStream.from([1, 2]).getReader().read().then(r => {
                parent.__fromRes = [
                    r.value,
                    r.done,
                    r instanceof Object,
                    !(r instanceof parent.Object),
                ].join(',');
            });
        `);

        // 2. Async iterator values().next() inside child realm.
        cw.eval(`
            ReadableStream.from([42]).values().next().then(r => {
                parent.__iterRes = [
                    r.value,
                    r.done,
                    r instanceof Object,
                    !(r instanceof parent.Object),
                ].join(',');
            });
        `);

        // 3. Underlying source async pull() inside child realm.
        cw.eval(`
            new ReadableStream({
                pull(c) {
                    return Promise.resolve().then(() => {
                        c.enqueue('ok');
                        c.close();
                    });
                }
            }).getReader().read().then(r => {
                parent.__pullRes = [
                    r.value,
                    r.done,
                    r instanceof Object,
                    !(r instanceof parent.Object),
                ].join(',');
            });
        `);

        // 4. Child reader reading from a parent stream must still construct { value, done } in reader's realm.
        const parentStream = ReadableStream.from([7]);
        new cw.ReadableStreamDefaultReader(parentStream).read().then(r => {
            window.__crossRes = [
                r.value,
                r.done,
                r instanceof cw.Object,
                !(r instanceof window.Object),
            ].join(',');
        });
        "#,
    )
    .unwrap();
    tick_rt(&mut rt, 8);

    assert_eq!(
        eval(&mut rt, "window.__fromRes"),
        "1,false,true,true",
        "ReadableStream.from().getReader().read() in a child iframe must allocate {{ value, done }} in the child realm"
    );
    assert_eq!(
        eval(&mut rt, "window.__iterRes"),
        "42,false,true,true",
        "ReadableStream.values().next() in a child iframe must allocate its result in the child realm"
    );
    assert_eq!(
        eval(&mut rt, "window.__pullRes"),
        "ok,false,true,true",
        "async pull() stream reactions in a child iframe must execute in the stream's realm"
    );
    assert_eq!(
        eval(&mut rt, "window.__crossRes"),
        "7,false,true,true",
        "cross-realm ReadableStreamDefaultReader.read() must allocate {{ value, done }} in the reader's realm"
    );
}

#[test]
fn child_location_hash_and_assign_queue_hashchange_asynchronously() {
    let mut rt = runtime("<!doctype html><body><iframe id=\"f\"></iframe><iframe id=\"f2\"></iframe></body>");

    rt.eval_script(
        r#"
        const f = document.getElementById('f');
        const cw = f.contentWindow;
        cw.__events = [];
        cw.addEventListener('hashchange', (e) => {
            cw.__events.push(
                'hash:' + e.oldURL + '->' + e.newURL + ':' + (e instanceof cw.Event) + ':' + !(e instanceof window.Event)
            );
        });

        // 1. location.hash assignment updates Location synchronously and queues hashchange asynchronously.
        cw.__events.push('before:' + cw.location.hash);
        cw.location.hash = '#alpha';
        cw.__events.push('after-hash:' + cw.location.hash);
        cw.location.assign('#beta');
        cw.__events.push('after-assign:' + cw.location.hash);
        cw.location.replace('about:blank#gamma');
        cw.__events.push('after-replace:' + cw.location.hash);
        window.__syncLog = cw.__events.join('|');

        // 2. Removing an iframe before its queued hashchange task runs cancels delivery cleanly.
        const f2 = document.getElementById('f2');
        const cw2 = f2.contentWindow;
        window.__detachedHash = 0;
        cw2.addEventListener('hashchange', () => { window.__detachedHash++; });
        cw2.location.hash = '#drop';
        f2.remove();
        "#,
    )
    .unwrap();

    assert_eq!(
        eval(&mut rt, "window.__syncLog"),
        "before:|after-hash:#alpha|after-assign:#beta|after-replace:#gamma",
        "child location.hash, assign(#...), and replace(about:blank#...) must NOT dispatch hashchange synchronously"
    );

    tick_rt(&mut rt, 5);
    assert_eq!(
        eval(&mut rt, "document.getElementById('f').contentWindow.__events.join('|')"),
        "before:|after-hash:#alpha|after-assign:#beta|after-replace:#gamma|hash:about:blank->about:blank#alpha:true:true|hash:about:blank#alpha->about:blank#beta:true:true|hash:about:blank#beta->about:blank#gamma:true:true",
        "queued child hashchange events must fire in order on the next task with child Event prototype"
    );
    assert_eq!(
        eval(&mut rt, "String(window.__detachedHash)"),
        "0",
        "queued hashchange for a removed iframe must not fire after teardown"
    );
}

#[test]
fn discarding_child_iframe_cancels_pending_indexeddb_opens_and_blocks_inactive_work() {
    let mut rt = runtime("<!doctype html><body><iframe id=\"f1\"></iframe><iframe id=\"f2\"></iframe></body>");

    rt.eval_script(
        r#"
        window.__cbLog = [];

        // f1 opens a database and is removed BEFORE the open job runs on the next tick.
        (() => {
            const f1 = document.getElementById('f1');
            const cw1 = f1.contentWindow;
            const req = cw1.indexedDB.open('discarded_before_open_db', 1);
            req.onupgradeneeded = () => window.__cbLog.push('f1-upgrade');
            req.onsuccess = () => window.__cbLog.push('f1-success');
            req.onerror = () => window.__cbLog.push('f1-error');
            f1.remove();
        })();

        // Retain f2's IDBFactory across removal to verify inactive realms cannot start new DB work.
        const f2 = document.getElementById('f2');
        window.__detachedIdb = f2.contentWindow.indexedDB;
        f2.remove();

        window.__openErr = 'none';
        try {
            window.__detachedIdb.open('after_detach_db', 1);
        } catch (e) {
            window.__openErr = e.name;
        }
        window.__delErr = 'none';
        try {
            window.__detachedIdb.deleteDatabase('after_detach_db');
        } catch (e) {
            window.__delErr = e.name;
        }
        window.__listErr = 'pending';
        window.__detachedIdb.databases().then(
            () => { window.__listErr = 'resolved'; },
            (e) => { window.__listErr = e.name; }
        );
        "#,
    )
    .unwrap();

    tick_rt(&mut rt, 12);
    rt.collect_garbage();

    assert_eq!(
        eval(&mut rt, "window.__cbLog.join(',')"),
        "",
        "pending indexedDB.open() in a removed iframe must be canceled and must not fire upgradeneeded/success"
    );
    assert_eq!(
        eval(&mut rt, "window.__openErr + '|' + window.__delErr + '|' + window.__listErr"),
        "InvalidStateError|InvalidStateError|InvalidStateError",
        "detached child IDBFactory must reject new open/deleteDatabase/databases calls with InvalidStateError"
    );

    // Confirm neither discarded database was created in the shared origin catalog.
    rt.eval_script(
        r#"
        window.__parentDbs = 'pending';
        indexedDB.databases().then(list => {
            window.__parentDbs = list.map(d => d.name).sort().join(',');
        });
        "#,
    )
    .unwrap();
    tick_rt(&mut rt, 8);
    assert_eq!(
        eval(&mut rt, "window.__parentDbs"),
        "",
        "canceled child indexedDB.open() must not create a database visible in the parent catalog"
    );
}

#[test]
fn compat_mode_is_computed_from_child_document_content_not_parent_mode() {
    for parent_html in ["<!doctype html><body></body>", "<body></body>"] {
        let mut rt = runtime(parent_html);
        let res = eval(
            &mut rt,
            r#"
            (() => {
                const mkFrame = (src, srcdoc) => {
                    const f = document.createElement('iframe');
                    if (src !== undefined) f.src = src;
                    if (srcdoc !== undefined) f.srcdoc = srcdoc;
                    document.body.appendChild(f);
                    return f;
                };
                const blank = mkFrame(undefined, undefined);
                const blankSrc = mkFrame('about:blank', undefined);
                const blankQuery = mkFrame('about:blank?x=1', undefined);
                window.__cmFrames = {
                    blank,
                    blankSrc,
                    blankQuery,
                    srcdocDoctype: mkFrame(undefined, '<!doctype html><p>x</p>'),
                    srcdocNoDoctype: mkFrame(undefined, '<p>x</p>'),
                    srcdocEmpty: mkFrame(undefined, ''),
                    srcdocComment: mkFrame(undefined, '<!-- c -->\n<p>x</p>'),
                };
                return [
                    blank.contentDocument.compatMode,
                    blankSrc.contentDocument.compatMode,
                    blankQuery.contentDocument.compatMode,
                ].join('|');
            })()
            "#,
        );
        assert_eq!(
            res, "BackCompat|BackCompat|BackCompat",
            "initial and navigated about:blank are BackCompat"
        );
        tick_rt(&mut rt, 12);

        let res = eval(
            &mut rt,
            r#"
            (() => {
                const f = window.__cmFrames;
                return [
                    f.srcdocDoctype.contentDocument.compatMode,
                    f.srcdocNoDoctype.contentDocument.compatMode,
                    f.srcdocEmpty.contentDocument.compatMode,
                    f.srcdocComment.contentDocument.compatMode,
                ].join('|');
            })()
            "#,
        );
        assert_eq!(
            res, "CSS1Compat|CSS1Compat|CSS1Compat|CSS1Compat",
            "srcdoc is always CSS1Compat"
        );

        // srcdoc after open()/write()/close() without DOCTYPE stays CSS1Compat.
        let res = eval(
            &mut rt,
            r#"
            (() => {
                const d = window.__cmFrames.srcdocNoDoctype.contentDocument;
                d.open();
                d.write('<p>q</p>');
                d.close();
                return d.compatMode;
            })()
            "#,
        );
        assert_eq!(res, "CSS1Compat");

        // about:blank open() -> CSS1Compat immediately; close() without DOCTYPE
        // returns to BackCompat; write('<!doctype html>...') -> CSS1Compat.
        let res = eval(
            &mut rt,
            r#"
            (() => {
                const f = document.createElement('iframe');
                document.body.appendChild(f);
                const d = f.contentDocument;
                d.open();
                const openMode = d.compatMode;
                d.write('<p>y</p>');
                const writeMode = d.compatMode;
                d.close();
                const closedMode = d.compatMode;
                d.open();
                d.write('<!doctype html><p>z</p>');
                const doctypeWrittenMode = d.compatMode;
                d.close();
                return [openMode, writeMode, closedMode, doctypeWrittenMode, d.compatMode].join('|');
            })()
            "#,
        );
        assert_eq!(
            res,
            "CSS1Compat|BackCompat|BackCompat|CSS1Compat|CSS1Compat",
            "about:blank open/write/close mode transitions"
        );

        // Nested initial about:blank inside a srcdoc document is BackCompat.
        let res = eval(
            &mut rt,
            r#"
            (() => {
                const f = document.createElement('iframe');
                f.srcdoc = '<iframe id="n"></iframe>';
                document.body.appendChild(f);
                window.__cmOuter = f;
                return f.contentDocument.compatMode + '|' + f.contentWindow.location.href;
            })()
            "#,
        );
        // Right after insertion the frame still shows its initial `about:blank`
        // document; the `srcdoc` navigation is asynchronous (Chrome 159).
        assert_eq!(res, "BackCompat|about:blank");
        tick_rt(&mut rt, 12);
        let res = eval(
            &mut rt,
            r#"
            (() => {
                const outer = window.__cmOuter;
                const inner = outer.contentDocument.getElementById('n');
                return outer.contentDocument.compatMode + '|' + inner.contentDocument.compatMode;
            })()
            "#,
        );
        assert_eq!(res, "CSS1Compat|BackCompat");
    }
}

#[test]
fn quirks_parent_srcdoc_table_css_uses_child_own_mode() {
    let mut rt = runtime("<body></body>");
    let res = eval(
        &mut rt,
        r#"
        (() => {
            const f = document.createElement('iframe');
            f.srcdoc = '<body style="text-align:center"><table id="t"><tr><td id="c">x</td></tr></table></body>';
            document.body.appendChild(f);
            window.__cssFrame = f;
            return '';
        })()
        "#,
    );
    assert_eq!(res, "");
    tick_rt(&mut rt, 12);
    assert_eq!(
        eval(
            &mut rt,
            r#"
            (() => {
                const cd = window.__cssFrame.contentDocument;
                return [cd.compatMode, getComputedStyle(cd.getElementById('c')).textAlign].join('|');
            })()
            "#,
        ),
        "CSS1Compat|center",
        "srcdoc without DOCTYPE in quirks parent must not apply quirks table text-align reset"
    );

    // The same table markup in the quirks parent document itself does apply it.
    let res = eval(
        &mut rt,
        r#"
        (() => {
            const t = document.createElement('table');
            const tr = document.createElement('tr');
            const td = document.createElement('td');
            td.id = 'c';
            document.body.style.textAlign = 'center';
            tr.appendChild(td);
            t.appendChild(tr);
            document.body.appendChild(t);
            return document.compatMode + '|' + getComputedStyle(td).textAlign;
        })()
        "#,
    );
    assert_eq!(res, "BackCompat|start");
}

#[test]
fn written_doctype_is_honoured_only_before_parsing_has_content() {
    // Chrome 159 (`doctypes_write_probe.py`, `out-doctypes-write.txt`): on an
    // initial document a written DOCTYPE counts, even after a comment; once
    // the document has content, or after an earlier unclosed write, it is
    // ignored. `close()` starts a new stream, as does `open()`.
    let mut rt = runtime("");
    assert_eq!(
        eval(
            &mut rt,
            "document.write('<!-- c --><!doctype html><p>b</p>'); document.compatMode"
        ),
        "CSS1Compat"
    );
    let mut rt = runtime("");
    assert_eq!(
        eval(
            &mut rt,
            "document.write('x<!doctype html><p>b</p>'); document.compatMode"
        ),
        "BackCompat"
    );
    let mut rt = runtime("");
    assert_eq!(
        eval(
            &mut rt,
            "document.write('<p>first</p>'); document.write('<!doctype html><p>b</p>'); document.compatMode"
        ),
        "BackCompat"
    );
    let mut rt = runtime("");
    assert_eq!(
        eval(
            &mut rt,
            "document.write('<p>first</p>'); document.close(); document.write('<!doctype html><p>b</p>'); document.compatMode"
        ),
        "CSS1Compat"
    );
    let mut rt = runtime("");
    assert_eq!(
        eval(
            &mut rt,
            "document.open(); document.write('<!-- c --><!doctype html><p>b</p>'); document.close(); document.compatMode"
        ),
        "CSS1Compat"
    );
}

#[test]
fn reopened_root_document_runs_written_scripts() {
    // Three requests: the page, its favicon and the written external script.
    let (base, root_srv) = server(3, move |req| {
        if req.contains("GET /app.js") {
            return response(
                "200 OK",
                "Content-Type: application/javascript\r\n",
                "window.externalRan = [document.readyState, document.compatMode, !!document.getElementById('nw')].join('/'); window.externalDcl = 0; document.addEventListener('DOMContentLoaded', () => { window.externalDcl = 1; });",
            );
        }
        response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            r#"<!doctype html><body><p id="old">old</p></body>"#,
        )
    });

    let mut page = Page::open(&base);

    // The markup written after `document.open()` is parsed at `close()` and
    // its scripts are connected there: the external one is queued for the
    // host, the inline one waits behind it (parser order) and runs after it.
    assert_eq!(
        page.eval(
            r##"
        (() => {
            document.open();
            document.write('<script src="app.js"></script><p id="nw">new</p><script>window.inlineRan = [!!document.getElementById("nw"), document.readyState, document.compatMode].join("/");<\/script>');
            document.close();
            return [document.readyState, document.compatMode, document.getElementById('old') === null, !!document.getElementById('nw'), window.inlineRan].join('|');
        })()"##
        ),
        "loading|BackCompat|true|false|"
    );
    page.tick();
    assert_eq!(
        page.eval("[window.externalRan, window.inlineRan, window.externalDcl].join('|')"),
        "loading/BackCompat/false|true/loading/BackCompat|1"
    );
    root_srv.join().unwrap();
}

#[test]
fn written_external_script_writes_at_its_stream_position_like_chrome_159() {
    let (base, root_srv) = server(3, move |req| {
        if req.contains("GET /app.js") {
            return response(
                "200 OK",
                "Content-Type: application/javascript\r\n",
                r#"window.appLog = { before: document.body ? document.body.innerHTML : null, tail: !!document.getElementById('tail'), rs: document.readyState }; document.write('<p id="injected">injected</p>'); window.appLog.after = document.body ? document.body.innerHTML : null; window.appLog.tailAfter = !!document.getElementById('tail');"#,
            );
        }
        response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            r#"<!doctype html><body><p id="old">old</p></body>"#,
        )
    });
    let mut page = Page::open(&base);
    assert_eq!(
        page.eval(
            r##"(function(){ document.open(); document.write('<script src="app.js"></script><p id="tail">tail</p>'); document.close(); return [document.readyState, document.body === null, !!document.getElementById('tail'), String(window.appLog)].join('|'); })()"##
        ),
        "loading|true|false|undefined"
    );
    page.tick();
    assert_eq!(
        page.eval("[window.appLog.before === null, window.appLog.tail, window.appLog.rs, window.appLog.after, window.appLog.tailAfter, document.body.innerHTML, document.readyState].join('|')"),
        "true|false|loading|<p id=\"injected\">injected</p>|false|<p id=\"injected\">injected</p><p id=\"tail\">tail</p>|complete"
    );
    root_srv.join().unwrap();
}

#[test]
fn document_open_in_parser_blocking_inline_script_is_noop_like_chrome_159() {
    // Chrome 159: open() from the active parser-blocking script returns the
    // document without clearing it; document.write() inserts at the parser
    // insertion point as usual.
    let (base, root_srv) = server(2, move |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("404 Not Found", "Content-Type: text/plain\r\n", "");
        }
        response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            r#"<!doctype html><body><p id="keep">old</p><script>
window.__open = {};
window.__open.retDoc = document.open() === document;
window.__open.keepAfterOpen = !!document.getElementById('keep');
window.__open.rsAfterOpen = document.readyState;
document.write('<p id="written">w</p>');
window.__open.written = !!document.getElementById('written');
window.__open.keepAfterWrite = !!document.getElementById('keep');
</script><p id="tail">tail</p><script>
window.__open.finalKeep = !!document.getElementById('keep');
window.__open.readyFinal = document.readyState;
</script>"#,
        )
    });
    let mut page = Page::open(&base);
    assert_eq!(
        page.eval("[window.__open.retDoc, window.__open.keepAfterOpen, window.__open.rsAfterOpen, window.__open.written, window.__open.keepAfterWrite, window.__open.finalKeep, window.__open.readyFinal, document.readyState].join('|')"),
        "true|true|loading|true|true|true|loading|complete"
    );
    assert_eq!(
        page.eval("Array.from(document.body.children).map(e => e.id || e.tagName.toLowerCase()).join(',')"),
        "keep,script,written,tail,script"
    );
    root_srv.join().unwrap();
}

#[test]
fn document_open_in_parser_blocking_external_script_is_noop_like_chrome_159() {
    let (base, root_srv) = server(3, move |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("404 Not Found", "Content-Type: text/plain\r\n", "");
        }
        if req.contains("GET /open.js") {
            return response(
                "200 OK",
                "Content-Type: application/javascript\r\n",
                r#"window.__open = {};
window.__open.retDoc = document.open() === document;
window.__open.keepAfterOpen = !!document.getElementById('keep');
window.__open.rsAfterOpen = document.readyState;
document.write('<p id="written">w</p>');
window.__open.written = !!document.getElementById('written');"#,
            );
        }
        response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            r#"<!doctype html><body><p id="keep">old</p><script src="/open.js"></script><p id="tail">tail</p>"#,
        )
    });
    let mut page = Page::open(&base);
    assert_eq!(
        page.eval("[window.__open.retDoc, window.__open.keepAfterOpen, window.__open.rsAfterOpen, window.__open.written, document.readyState].join('|')"),
        "true|true|loading|true|complete"
    );
    assert_eq!(
        page.eval("Array.from(document.body.children).map(e => e.id || e.tagName.toLowerCase()).join(',')"),
        "keep,script,written,tail"
    );
    root_srv.join().unwrap();
}

#[test]
fn reopening_document_while_stream_paused_cancels_old_script_like_chrome_159() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let requested = Arc::new(AtomicBool::new(false));
    let requested_srv = requested.clone();
    let finished = Arc::new(AtomicBool::new(false));
    let finished_srv = finished.clone();
    let (base, root_srv) = server(3, move |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("404 Not Found", "Content-Type: text/plain\r\n", "");
        }
        if req.contains("GET /slow.js") {
            requested_srv.store(true, Ordering::Release);
            std::thread::sleep(Duration::from_millis(300));
            finished_srv.store(true, Ordering::Release);
            return response(
                "200 OK",
                "Content-Type: application/javascript\r\n",
                "window.__oldRan = true; if (document.body) document.body.setAttribute('data-old', '1');",
            );
        }
        response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            r#"<!doctype html><body><p id="init">init</p></body>"#,
        )
    });
    let mut page = Page::open(&base);
    assert_eq!(
        page.eval(
            r#"(function(){
                window.__log = [];
                document.open();
                document.write('<script src="slow.js"><\/script><p id="old">old</p>');
                document.close();
                window.__log.push('first:' + document.readyState + ':' + (document.body ? document.body.innerHTML : 'null'));
                return window.__log.join('|');
            })()"#
        ),
        "first:loading:null"
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    page.app.tick(&mut page.win);
    while !requested.load(Ordering::Acquire) {
        page.app.tick(&mut page.win);
        assert!(Instant::now() < deadline, "slow script was never requested");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        page.eval(
            r#"(function(){
                document.open();
                document.write('<p id="new">new</p>');
                document.close();
                window.__log.push('second:' + document.readyState + ':' + (document.body ? document.body.innerHTML : 'null'));
                return window.__log.join('|');
            })()"#
        ),
        "first:loading:null|second:complete:<p id=\"new\">new</p>"
    );
    while !finished.load(Ordering::Acquire) {
        page.app.tick(&mut page.win);
        assert!(Instant::now() < deadline, "slow script response never finished");
        std::thread::sleep(Duration::from_millis(2));
    }
    for _ in 0..30 {
        page.app.tick(&mut page.win);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        page.eval("[String(window.__oldRan), document.body.innerHTML, String(document.body.getAttribute('data-old')), document.readyState].join('|')"),
        "undefined|<p id=\"new\">new</p>|null|complete"
    );
    root_srv.join().unwrap();
}

#[test]
fn doctype_only_write_keeps_before_html_stream_like_chrome_159() {
    let (base, root_srv) = server(2, move |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("404 Not Found", "Content-Type: text/plain\r\n", "");
        }
        response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            r#"<!doctype html><body></body>"#,
        )
    });
    let mut page = Page::open(&base);
    let frame = page.eval(
        r#"(function(){
            const f = document.createElement('iframe');
            document.body.appendChild(f);
            const d = f.contentDocument;
            const out = [];
            d.open();
            d.write('<!doctype html>');
            out.push('w1:' + (d.documentElement ? d.documentElement.tagName : 'null') + ':' + (d.head ? 'head' : 'nohead') + ':' + (d.body ? 'body' : 'nobody') + ':' + d.readyState);
            d.write('<!--x--><p id=p>x</p>');
            out.push('w2:' + (d.getElementById('p') ? 'p' : 'nop') + ':' + (d.body ? 'body' : 'nobody') + ':' + d.readyState);
            d.close();
            out.push('close:' + (d.getElementById('p') ? 'p' : 'nop') + ':' + (d.body ? d.body.innerHTML : 'nobody') + ':' + (d.documentElement ? d.documentElement.outerHTML : 'null') + ':' + d.readyState);
            return out.join('|');
        })()"#,
    );
    assert_eq!(
        frame,
        "w1:null:nohead:nobody:loading|w2:p:body:loading|close:p:<p id=\"p\">x</p>:<html><head></head><body><p id=\"p\">x</p></body></html>:complete"
    );
    let root = page.eval(
        r#"(function(){
            const out = [];
            document.open();
            document.write('<!doctype html>');
            out.push('w1:' + (document.documentElement ? document.documentElement.tagName : 'null') + ':' + (document.head ? 'head' : 'nohead') + ':' + (document.body ? 'body' : 'nobody') + ':' + document.readyState);
            document.write('<!--x--><p id=p>x</p>');
            out.push('w2:' + (document.getElementById('p') ? 'p' : 'nop') + ':' + (document.body ? 'body' : 'nobody') + ':' + document.readyState);
            document.close();
            out.push('close:' + (document.getElementById('p') ? 'p' : 'nop') + ':' + (document.body ? document.body.innerHTML : 'nobody') + ':' + (document.documentElement ? document.documentElement.outerHTML : 'null') + ':' + document.readyState);
            return out.join('|');
        })()"#,
    );
    assert_eq!(
        root,
        "w1:null:nohead:nobody:loading|w2:p:body:loading|close:p:<p id=\"p\">x</p>:<html><head></head><body><p id=\"p\">x</p></body></html>:complete"
    );
    root_srv.join().unwrap();
}

#[test]
fn close_events_from_reopened_stream_allow_open_from_dcl_like_chrome_159() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let finished = Arc::new(AtomicBool::new(false));
    let finished_srv = finished.clone();
    let (base, root_srv) = server(3, move |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("404 Not Found", "Content-Type: text/plain\r\n", "");
        }
        if req.contains("GET /slow-dcl.js") {
            std::thread::sleep(Duration::from_millis(150));
            finished_srv.store(true, Ordering::Release);
            return response(
                "200 OK",
                "Content-Type: application/javascript\r\n",
                r#"window.__log = window.__log || [];
document.addEventListener('DOMContentLoaded', () => {
    window.__log.push('dcl:' + document.readyState);
    document.open();
    document.write('<p id="repl">repl</p>');
    document.close();
    window.__log.push('dcl-after:' + document.readyState + ':' + (document.body ? document.body.innerHTML : 'null'));
});
window.addEventListener('load', () => window.__log.push('load:' + (document.body ? document.body.innerHTML : 'null')));"#,
            );
        }
        response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            r#"<!doctype html><body><p id="init">init</p></body>"#,
        )
    });
    let mut page = Page::open(&base);
    assert_eq!(
        page.eval(
            r#"(function(){
                document.open();
                window.__log = [];
                document.write('<script src="slow-dcl.js"><\/script><p id="old">old</p>');
                document.close();
                window.__log.push('after-close:' + document.readyState + ':' + (document.body ? document.body.innerHTML : 'null'));
                return window.__log.join('|');
            })()"#
        ),
        "after-close:loading:null"
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while !finished.load(Ordering::Acquire) {
        page.app.tick(&mut page.win);
        assert!(Instant::now() < deadline, "slow script response never finished");
        std::thread::sleep(Duration::from_millis(2));
    }
    for _ in 0..30 {
        page.app.tick(&mut page.win);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        page.eval(
            "[window.__log.join('|'), document.readyState, document.body.innerHTML].join(';')"
        ),
        "after-close:loading:null|dcl:interactive|dcl-after:complete:<p id=\"repl\">repl</p>;complete;<p id=\"repl\">repl</p>"
    );
    root_srv.join().unwrap();
}

#[test]
fn reentrant_open_in_dcl_aborts_outer_close_events_like_chrome_159() {
    let (base, root_srv) = server(2, move |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("404 Not Found", "Content-Type: text/plain\r\n", "");
        }
        response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            r#"<!doctype html><body><p id="init">init</p></body>"#,
        )
    });
    let mut page = Page::open(&base);
    let result = page.eval(
        r#"(function(){
            window.__loads = 0;
            window.__log = [];
            window.addEventListener('load', () => { window.__loads++; window.__log.push('outerwinload'); });
            document.open();
            document.addEventListener('DOMContentLoaded', () => {
                window.__log.push('dcl1:' + document.readyState);
                document.open();
                document.write('<p id="new">new</p>');
                window.addEventListener('load', () => { window.__loads++; window.__log.push('repl-load'); });
                document.close();
                window.__log.push('dcl1-after:' + document.readyState + ':' + (document.body ? document.body.innerHTML : 'null'));
            });
            document.write('<p id="old">old</p>');
            document.close();
            return window.__log.join('|') + '|after:' + document.readyState + '|loads=' + window.__loads;
        })()"#,
    );
    assert_eq!(
        result,
        "dcl1:interactive|repl-load|dcl1-after:complete:<p id=\"new\">new</p>|after:complete|loads=1"
    );
    root_srv.join().unwrap();
}

#[test]
fn nested_written_script_pause_survives_parent_script_like_chrome_159() {
    let (base, root_srv) = server(4, move |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("404 Not Found", "Content-Type: text/plain\r\n", "");
        }
        if req.contains("GET /b.js") {
            std::thread::sleep(Duration::from_millis(200));
            return response(
                "200 OK",
                "Content-Type: application/javascript\r\n",
                r#"window.__log.push('b:start:' + !!document.getElementById('tail') + ':' + !!document.getElementById('mid') + ':' + document.readyState);
document.write('<p id="binject">binject</p>');
window.__log.push('b:after:' + (document.body ? document.body.innerHTML : 'null'));"#,
            );
        }
        if req.contains("GET /a.js") {
            return response(
                "200 OK",
                "Content-Type: application/javascript\r\n",
                r#"window.__log = window.__log || [];
window.__log.push('a:start:' + !!document.getElementById('tail') + ':' + !!document.getElementById('mid') + ':' + document.readyState);
document.write('<script src="b.js"><\/script><p id="mid">mid</p>');
window.__log.push('a:after:' + !!document.getElementById('tail') + ':' + !!document.getElementById('mid') + ':' + document.readyState);"#,
            );
        }
        response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            r#"<!doctype html><body><p id="init">init</p></body>"#,
        )
    });
    let mut page = Page::open(&base);
    assert_eq!(
        page.eval(
            r#"(function(){
                window.__log = [];
                document.open();
                document.write('<script src="a.js"><\/script><p id="tail">tail</p>');
                document.close();
                window.__log.push('eval:' + (document.body ? document.body.innerHTML : 'null') + ':' + document.readyState);
                return window.__log.join('|');
            })()"#
        ),
        "eval:null:loading"
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        page.app.tick(&mut page.win);
        let log = page.eval("window.__log.join('|')");
        if log.contains("b:after:") && page.eval("document.readyState") == "complete" {
            break;
        }
        assert!(Instant::now() < deadline, "log={log:?}");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        page.eval("window.__log.join('|')"),
        "eval:null:loading|a:start:false:false:loading|a:after:false:false:loading|b:start:false:false:loading|b:after:<p id=\"binject\">binject</p>"
    );
    assert_eq!(
        page.eval("[document.readyState, document.body.innerHTML].join('|')"),
        "complete|<p id=\"binject\">binject</p><p id=\"mid\">mid</p><p id=\"tail\">tail</p>"
    );
    root_srv.join().unwrap();
}

#[test]
fn parser_script_cannot_change_compat_mode_with_a_written_doctype() {
    // Chrome 159: a DOCTYPE token is ignored once the parser left its
    // "initial" state, so a script in `<body>` cannot switch a no-doctype
    // page to standards.
    let (base, root_srv) = server(1, move |_| {
        response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            r#"<html><body><script>document.write('<!doctype html>');</script><p>x</p></body></html>"#,
        )
    });

    let mut page = Page::open(&base);
    root_srv.join().unwrap();

    assert_eq!(
        page.eval("document.compatMode + '|' + (document.doctype === null)"),
        "BackCompat|true"
    );

    let mut blank = Page::open("about:blank");
    assert_eq!(
        blank.eval("document.write('<!doctype html><p>a</p>'); document.compatMode"),
        "CSS1Compat"
    );
}

#[test]
fn document_open_inside_stream_script_is_noop() {
    let mut rt = runtime("");
    let res = eval(
        &mut rt,
        r#"
        (() => {
            const out = [];
            document.open();
            window.__openLog = [];
            document.write('<p id=c1>one</p><script>window.__openLog.push("before:" + !!document.getElementById("c1") + "," + document.readyState); const ret = document.open(); window.__openLog.push("openRet:" + (ret === document) + ",c1=" + !!document.getElementById("c1") + ",rs=" + document.readyState + ",cm=" + document.compatMode); document.write("<p id=c2>two</p>"); window.__openLog.push("afterWrite:c1=" + !!document.getElementById("c1") + ",c2=" + !!document.getElementById("c2")); document.open();<\/script><p id=c3>three</p>');
            out.push(window.__openLog.join('|'));
            out.push(Array.from(document.body.children).map(e => e.id || e.tagName.toLowerCase()).join(','));
            out.push(document.readyState + ':' + document.compatMode);
            document.close();
            out.push(Array.from(document.body.children).map(e => e.id || e.tagName.toLowerCase()).join(',') + '@' + document.readyState);

            document.open();
            window.__doubleOpen = 0;
            document.write('<script>document.open(); document.open(); window.__doubleOpen = 1;<\/script>');
            out.push(String(window.__doubleOpen));
            out.push(Array.from(document.head.children).map(e => e.tagName.toLowerCase()).join(','));
            return out.join(';');
        })()
        "#,
    );
    assert_eq!(
        res,
        "before:true,loading|openRet:true,c1=true,rs=loading,cm=BackCompat|afterWrite:c1=true,c2=true;c1,script,c2,c3;loading:BackCompat;c1,script,c2,c3@complete;1;script"
    );
}

#[test]
fn nested_stream_write_is_visible_immediately() {
    let mut rt = runtime("");
    let res = eval(
        &mut rt,
        r#"
        (() => {
            const out = [];

            // D2: nested write from a script in an otherwise empty stream
            // inserts into the implicit body before the nested write returns.
            document.open();
            document.write('<script>document.write("<i id=ni>i</i>"); window.__d2 = [!!document.getElementById("ni"), document.body.childNodes.length].join(":");<\/script>');
            out.push(window.__d2 + '|' + !!document.getElementById('ni'));
            document.close();
            out.push(document.body.children.length + ':' + document.querySelectorAll('i').length);

            // F1: second write with a script appending inline after itself.
            document.open();
            document.write('<p id=x>x</p>');
            window.__f = -1;
            document.write('<script>document.write("<i id=y>y</i>"); window.__f = document.getElementById("y") ? 1 : 0;<\/script>');
            out.push(window.__f + '|' + Array.from(document.body.children).map(e => e.tagName.toLowerCase() + (e.id ? '#' + e.id : '')).join(','));
            document.close();
            out.push(document.body.children.length + ':' + document.querySelectorAll('#y').length);
            return out.join(';');
        })()
        "#,
    );
    assert_eq!(res, "true:1|true;1:1;1|p#x,script,i#y;3:1");
}

#[test]
fn streamed_document_write_exposes_split_markup_and_nested_scripts() {
    let mut rt = runtime("");
    let res = eval(
        &mut rt,
        r#"
        (() => {
            const out = [];

            // Chrome 159: content written after document.open() is visible
            // immediately, even before close().
            document.open();
            document.write('<div');
            out.push(document.getElementById('target') === null);
            document.write(' id="target"></div>');
            out.push(!!document.getElementById('target'));
            out.push(document.readyState);

            // Split text across writes shares one text node.
            document.open();
            document.write('a');
            document.write('b');
            const body = document.body;
            out.push(body.childNodes.length + ':' + body.firstChild.data);

            // A script split across writes executes once when its end tag arrives.
            document.open();
            window.__splitRuns = 0;
            document.write('<script>window.__splitRuns++;');
            out.push(String(window.__splitRuns));
            document.write('<\/script>');
            out.push(String(window.__splitRuns));
            document.close();
            out.push(String(window.__splitRuns));

            // A write() issued by a just-written script stays at the parser
            // insertion point (after the script, before the following sibling).
            document.open();
            document.write('<div id="before">B</div><script>window.__nested = []; document.write("<b id=n>n</b>"); window.__nested.push("s");<\/script><div id="after">A</div>');
            out.push(Array.from(document.body.children).map(e => e.id || e.tagName.toLowerCase()).join(','));
            out.push(window.__nested.join(','));
            document.close();
            out.push(document.body.children.length + '@' + document.readyState);
            return out.join('|');
        })()
        "#,
    );
    assert_eq!(
        res,
        "true|true|loading|1:ab|0|1|1|before,script,n,after|s|4@complete"
    );
}

#[test]
fn streamed_document_write_close_fires_lifecycle_events() {
    let mut rt = runtime("");
    let res = eval(
        &mut rt,
        r#"
        (() => {
            const log = [];
            document.open();
            document.addEventListener('readystatechange', () => log.push('rs:' + document.readyState));
            document.addEventListener('DOMContentLoaded', () => log.push('dcl:' + document.readyState));
            document.addEventListener('load', () => log.push('doc-load'));
            window.addEventListener('load', () => log.push('win-load:' + document.readyState));
            const before = document.readyState;
            document.write('<p id="f">f</p>');
            const afterWrite = document.readyState + ':' + !!document.getElementById('f');
            document.close();
            const afterClose = document.readyState;
            return [before, afterWrite, afterClose, log.join(',')].join('|');
        })()
        "#,
    );
    assert_eq!(
        res,
        "loading|loading:true|complete|rs:interactive,dcl:interactive,rs:complete,win-load:complete"
    );
}

#[test]
fn write_without_open_reopens_loaded_document() {
    let (base, srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            r#"<!doctype html><body><p id="old">old</p></body>"#,
        )
    });
    let mut page = Page::open(&format!("{base}/"));
    srv.join().unwrap();
    let res = page.eval(
        r#"
        (() => {
            document.write('<!doctype html><p id="w">w</p>');
            const state = [
                document.readyState,
                document.getElementById('old') === null,
                document.getElementById('w') ? document.getElementById('w').textContent : 'missing',
                document.compatMode
            ].join('|');
            document.close();
            return state + '|' + document.readyState;
        })()
        "#,
    );
    assert_eq!(res, "loading|true|w|CSS1Compat|complete");
}

#[test]
fn child_document_open_write_streams_into_live_document() {
    let mut rt = runtime("<!doctype html><body><iframe id='f'></iframe></body>");
    let res = eval(
        &mut rt,
        r#"
        (() => {
            const cd = document.getElementById('f').contentDocument;
            cd.open();
            cd.write('<div id="c1">1</div>');
            const first = cd.getElementById('c1') !== null && cd.getElementById('c1').textContent === '1';
            cd.write('<div id="c2">2</div>');
            const second = cd.getElementById('c2') !== null;
            const beforeClose = cd.readyState;
            cd.close();
            return [first, second, beforeClose, cd.readyState].join('|');
        })()
        "#,
    );
    assert_eq!(res, "true|true|loading|complete");
}
