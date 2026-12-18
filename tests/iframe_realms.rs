//! Integration tests for spec-compliant isolated same-origin browsing contexts
//! and ECMAScript Realms on blank and `srcdoc` `<iframe>` elements.
mod common;
use common::{response, server};
use ferrum_browser::app::BrowserApp;
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, Url};
use ferrum_platform::{PlatformWindow, WindowConfig};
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
        const sbIsolated = sb.contentDocument === null && !sb.contentWindow.document;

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
        const xoIsolated = xo.contentDocument === null && !xo.contentWindow.document;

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
        page.eval("const x = document.getElementById('xo'); x.contentDocument === null && !x.contentWindow.document"),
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
