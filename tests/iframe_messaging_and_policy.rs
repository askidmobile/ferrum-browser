//! Integration and unit tests for:
//! - Real `MessagePort` & `ArrayBuffer` transfers via `window.postMessage` across
//!   same-runtime in-heap realms and remote `Child` `Tab` iframes (including siblings).
//! - Standard WHATWG `WindowProxy` on `window.parent` / `window.top` / `window.frames`
//!   with indexed/named sibling lookup, strict SOP `SecurityError`, `window.name`,
//!   and same-origin `window.frameElement`.
//! - Immediate exposure of same-origin `iframe.contentDocument` on document commit
//!   (pre-`onload`, covering WPT `moving-between-documents`).
//! - Main-document `document.write()` / `writeln()` script execution, WHATWG §8.1.7.1
//!   inline `on*` handler lexical scope, `Permissions-Policy` RFC 8941 parsing & child
//!   inheritance, `HTMLIFrameElement.prototype.allow` / `allowFullscreen`, and DevTools
//!   Console warnings for failed / CSP-blocked `<script>` loads.
mod common;
use common::{response, server};
use ferrum_browser::app::BrowserApp;
use ferrum_html::parse_html;
use ferrum_js::{JsRuntime, LogLevel};
use ferrum_net::{HttpClient, Url};
use ferrum_platform::{Key, Modifiers, PlatformWindow, WindowConfig, WindowEvent};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

struct Page {
    app: BrowserApp,
    win: PlatformWindow,
}

impl Page {
    fn open(url: &str) -> Self {
        let mut p = Self {
            app: BrowserApp::new_isolated(960, 640, Some(url)),
            win: PlatformWindow::new_headless(WindowConfig {
                width: 960,
                height: 640,
                ..Default::default()
            }),
        };
        p.tick();
        p
    }

    fn open_nowait(url: &str) -> Self {
        Self {
            app: BrowserApp::new_isolated(960, 640, Some(url)),
            win: PlatformWindow::new_headless(WindowConfig {
                width: 960,
                height: 640,
                ..Default::default()
            }),
        }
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
            assert!(start.elapsed() < Duration::from_secs(8), "page tick stalled");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn wait_until(&mut self, expr: &str, expected: &str, timeout: Duration) {
        let start = Instant::now();
        loop {
            self.app.tick(&mut self.win);
            if let Some(rt) = self.app.cur_tab_mut().js.as_mut()
                && let Ok(val) = rt.eval_script(expr)
                && rt.val_to_string(&val) == expected
            {
                return;
            }
            assert!(
                start.elapsed() < timeout,
                "timed out waiting for `{expr}` == `{expected}` (last={:?})",
                self.app
                    .cur_tab_mut()
                    .js
                    .as_mut()
                    .and_then(|rt| rt.eval_script(expr).ok().map(|v| rt.val_to_string(&v)))
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn eval(&mut self, src: &str) -> String {
        let rt = self.app.cur_tab_mut().js.as_mut().unwrap();
        let val = rt
            .eval_script(src)
            .unwrap_or_else(|e| panic!("JS error: {e}\nSource:\n{src}"));
        rt.val_to_string(&val)
    }
}

fn eval_rt(rt: &mut JsRuntime, src: &str) -> String {
    let val = rt
        .eval_script(src)
        .unwrap_or_else(|e| panic!("JS error: {e}\nSource:\n{src}"));
    rt.val_to_string(&val)
}

#[test]
fn message_port_transfer_validation_and_in_heap_realms() {
    let mut rt = JsRuntime::new(
        parse_html("<!doctype html><body><iframe id='f' name='orig-inheap'></iframe></body>"),
        Url::parse("https://example.test/page.html").unwrap(),
        HttpClient::new(),
    );
    rt.connect_initial_blank_iframes();

    let res = eval_rt(
        &mut rt,
        r#"
        const log = [];
        const f = document.getElementById('f');
        const cw = f.contentWindow;
        const cdoc = f.contentDocument;

        // 1. Validation errors: duplicate transfer, non-transferable, port in message without transfer,
        //    non-iterable 3rd arg, self/peer transfer on MessagePort, WebIDL 0/3-arg & primitive options.
        const badCh = new MessageChannel();
        const tryErr = fn => { try { fn(); return 'ok'; } catch (e) { return e.name; } };
        log.push(tryErr(() => cw.postMessage('x', '*', [badCh.port1, badCh.port1])));
        log.push(tryErr(() => cw.postMessage('x', '*', [{}])));
        log.push(tryErr(() => cw.postMessage(badCh.port1, '*')));
        log.push(tryErr(() => cw.postMessage('x', '*', 123)));
        log.push(tryErr(() => badCh.port1.postMessage('self', [badCh.port1])));
        log.push(tryErr(() => badCh.port1.postMessage('peer', [badCh.port2])));
        log.push(tryErr(() => window.postMessage()));
        log.push(tryErr(() => window.postMessage('x', undefined, [])));
        log.push(tryErr(() => badCh.port1.postMessage('x', 123)));
        log.push(tryErr(() => structuredClone('x', 123)));
        log.push(tryErr(() => structuredClone('x', 'str')));

        // 1b. Non-browsing-context subdocuments must have defaultView === null.
        log.push(document.implementation.createHTMLDocument('d').defaultView === null);
        log.push(document.implementation.createDocument(null, 'r', null).defaultView === null);
        log.push(new DOMParser().parseFromString('<p>x</p>', 'text/html').defaultView === null);

        // 1c. Same-origin in-heap iframe window.name update reflects on parent named lookup.
        cw.name = 'renamed-inheap';
        log.push(window['renamed-inheap'] === cw);
        log.push(window['orig-inheap'] === undefined);

        // 1d. postMessage(msg, null) selects dictionary overload ("/"), blob: uses web_origin,
        //     and explicit opaque URLs (data:/about:blank) never match even self.
        window.__selfMsgs = [];
        window.addEventListener('message', e => {
            if (typeof e.data === 'string' && e.data.startsWith('self:')) {
                window.__selfMsgs.push(e.data);
            }
        });
        window.postMessage('self:null-opts', null);
        window.postMessage('self:blob-ok', 'blob:https://example.test/1234');
        window.postMessage('self:data-never', 'data:text/html,x');

        // 2. structuredClone transfers a MessagePort and neuters the source.
        const cloneCh = new MessageChannel();
        const clonedPort = structuredClone(cloneCh.port2, { transfer: [cloneCh.port2] });
        log.push(clonedPort instanceof MessagePort);
        log.push(tryErr(() => structuredClone(cloneCh.port2, { transfer: [cloneCh.port2] })));
        window.__cloneSeen = [];
        clonedPort.onmessage = e => window.__cloneSeen.push(e.data);
        cloneCh.port1.postMessage('via-cloned-port');

        // 3. In-heap realm transfer: 3-arg sequence, WindowPostMessageOptions, ArrayBuffer,
        //    port in both data and e.ports, queueing before start().
        cw.eval(`
            window.__childLog = [];
            window.__heldPort = null;
            window.addEventListener('message', e => {
                if (e.data && e.data.kind === 'init') {
                    const p = e.ports[0];
                    window.__childLog.push(
                        e.ports.length,
                        p instanceof MessagePort,
                        !(p instanceof parent.MessagePort),
                        e.data.samePort === p,
                        new Uint8Array(e.data.buf).join(',')
                    );
                    window.__heldPort = p;
                    p.addEventListener('message', pe => {
                        window.__childLog.push('q:' + pe.data);
                        if (pe.data === 'two') p.postMessage('child-ack');
                    });
                } else if (e.data && e.data.kind === 'opts') {
                    const p = e.ports[0];
                    p.onmessage = pe => p.postMessage('opts:' + pe.data);
                }
            });
        `);

        const ch1 = new MessageChannel();
        const ab = new Uint8Array([7, 8, 9]).buffer;
        cw.postMessage({ kind: 'init', samePort: ch1.port2, buf: ab }, '*', [ch1.port2, ab]);
        // ArrayBuffer and MessagePort must be neutered in sender immediately.
        log.push(ab.byteLength);
        log.push(tryErr(() => cw.postMessage('again', '*', [ch1.port2])));
        // Queue messages BEFORE child calls port.start().
        window.__parentReplies = [];
        ch1.port1.onmessage = e => window.__parentReplies.push(e.data);
        ch1.port1.postMessage('one');
        ch1.port1.postMessage('two');

        // WindowPostMessageOptions form: { targetOrigin, transfer }.
        const ch2 = new MessageChannel();
        cw.postMessage({ kind: 'opts' }, { targetOrigin: '*', transfer: [ch2.port2] });
        ch2.port1.onmessage = e => window.__parentReplies.push(e.data);
        ch2.port1.postMessage('ping');

        window.__savedChildWin = cw;
        window.__savedChildDoc = cdoc;
        log.join('|');
        "#,
    );
    assert_eq!(
        res,
        "DataCloneError|DataCloneError|DataCloneError|TypeError|DataCloneError|DataCloneError|TypeError|SyntaxError|TypeError|TypeError|TypeError|true|true|true|true|true|true|DataCloneError|0|DataCloneError"
    );

    while let Some(m) = rt.frames.outbox.pop_front() {
        ferrum_js::frames::deliver(&mut rt, ferrum_js::frames::Endpoint::Local, m);
    }
    for _ in 0..8 {
        rt.tick_timers_and_raf();
    }
    assert_eq!(
        eval_rt(&mut rt, "window.__selfMsgs.join(',')"),
        "self:null-opts,self:blob-ok"
    );
    // Before child calls __heldPort.start(), queued messages on ch1 must NOT have delivered yet.
    assert_eq!(eval_rt(&mut rt, "window.__cloneSeen.join(',')"), "via-cloned-port");
    assert_eq!(
        eval_rt(&mut rt, "document.getElementById('f').contentWindow.__childLog.join('|')"),
        "1|true|true|true|7,8,9"
    );
    assert_eq!(eval_rt(&mut rt, "window.__parentReplies.join('|')"), "opts:ping");

    // Starting the transferred port in child drains queued 'one' and 'two' in FIFO order!
    eval_rt(&mut rt, "document.getElementById('f').contentWindow.__heldPort.start();");
    for _ in 0..8 {
        rt.tick_timers_and_raf();
    }
    assert_eq!(
        eval_rt(&mut rt, "document.getElementById('f').contentWindow.__childLog.join('|')"),
        "1|true|true|true|7,8,9|q:one|q:two"
    );
    assert_eq!(
        eval_rt(&mut rt, "window.__parentReplies.join('|')"),
        "opts:ping|child-ack"
    );

    // Detaching in-heap iframe clears frameElement and defaultView.
    assert_eq!(
        eval_rt(
            &mut rt,
            "document.getElementById('f').remove(); String(window.__savedChildWin.frameElement === null) + '|' + String(window.__savedChildDoc.defaultView === null)"
        ),
        "true|true"
    );

    // Opaque origin page: "/" matches self, whereas explicit "data:..." / "about:blank" never match.
    let mut opaque_rt = JsRuntime::new(
        parse_html("<!doctype html><body>opaque</body>"),
        Url::parse("data:text/html,opaque").unwrap(),
        HttpClient::new(),
    );
    eval_rt(
        &mut opaque_rt,
        r#"
        window.__seen = [];
        window.addEventListener('message', e => window.__seen.push(e.data));
        window.postMessage('slash-ok', '/');
        window.postMessage('data-no', 'data:text/html,opaque');
        window.postMessage('blank-no', 'about:blank');
        "#,
    );
    while let Some(m) = opaque_rt.frames.outbox.pop_front() {
        ferrum_js::frames::deliver(&mut opaque_rt, ferrum_js::frames::Endpoint::Local, m);
    }
    for _ in 0..4 {
        opaque_rt.tick_timers_and_raf();
    }
    assert_eq!(eval_rt(&mut opaque_rt, "window.__seen.join(',')"), "slash-ok");
}

#[test]
fn remote_cross_origin_and_sibling_iframe_messageport_and_window_proxy() {
    let (widget_origin, widget_srv) = server(2, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        match path {
            "/anchor" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                const report = [];
                report.push('name=' + window.name);
                report.push('fe=' + (window.frameElement === null));
                report.push('selfEq=' + (window.parent.frames === window.parent && window.parent.top === window.top && window.parent.parent === window.parent && window.parent.closed === false));
                report.push('len=' + window.parent.length);
                report.push('selfIdx=' + (window.parent[0] === window && window.parent['a-anchor'] === window && window.parent.frames['a-anchor'] === window));
                report.push('sibEq=' + (window.parent[1] === window.parent['c-bframe'] && window.parent.frames['c-bframe'] === window.parent[1]));

                // Strict SOP on cross-origin parent WindowProxy & Location.
                const sec = fn => { try { fn(); return 'no-throw'; } catch (e) { return e.name; } };
                report.push('doc=' + sec(() => void window.parent.document));
                report.push('loc=' + sec(() => void window.parent.location.href));
                report.push('prop=' + sec(() => void window.parent.hostSecret));
                report.push('then=' + (window.parent.then === undefined));

                // Wait for parent handshake port AND sibling bframe messaging!
                let parentPort = null;
                window.addEventListener('message', e => {
                    if (e.data && e.data.cmd === 'from-parent') {
                        parentPort = e.ports[0];
                        report.push('pPorts=' + e.ports.length + ':' + (parentPort instanceof MessagePort));
                        parentPort.onmessage = pe => {
                            if (pe.data === 'parent-ping') {
                                // Now locate sibling bframe via window.parent.frames['c-bframe'] and transfer a MessagePort!
                                const ch = new MessageChannel();
                                let sibReply = '', directReply = '';
                                const finish = () => {
                                    if (sibReply && directReply) {
                                        parentPort.postMessage({
                                            report: report.join('|'),
                                            sibReply,
                                            directReply
                                        });
                                    }
                                };
                                ch.port1.onmessage = se => { sibReply = se.data; finish(); };
                                window.addEventListener('message', de => {
                                    if (de.data === 'direct-from-bframe' && de.source === window.parent.frames['c-bframe']) {
                                        directReply = de.data;
                                        finish();
                                    }
                                });
                                window.parent.frames['c-bframe'].postMessage({ cmd: 'sib-init', n: 41 }, '*', [ch.port2]);
                            }
                        };
                    }
                });
                parent.postMessage({ ready: 'anchor' }, '*');
                </script>"#,
            ),
            "/bframe" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                window.addEventListener('message', e => {
                    if (e.data && e.data.cmd === 'sib-init') {
                        const srcOk = (e.source === window.parent.frames['a-anchor'] && e.source === window.parent[0]);
                        const p = e.ports[0];
                        p.postMessage('pong:' + (e.data.n + 1) + ':' + window.name + ':' + srcOk);
                        e.source.postMessage('direct-from-bframe', e.origin);
                    }
                });
                parent.postMessage({ ready: 'bframe' }, '*');
                </script>"#,
            ),
            other => panic!("unexpected widget request: {other}"),
        }
    });

    let widget_origin_clone = widget_origin.clone();
    let (base_origin, root_srv) = server(3, move |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                &format!(
                    r#"<!doctype html><body>
                    <iframe id="anc" name="a-anchor" src="{widget_origin_clone}/anchor"></iframe>
                    <iframe id="bf" name="c-bframe" src="{widget_origin_clone}/bframe"></iframe>
                    <iframe id="same" name="same-child" data-role="widget" src="/same"></iframe>
                    <script>
                    var hostSecret = 'top-secret';
                    function hostDouble(n) {{ return n * 2; }}
                    window.__done = '';
                    window.__sameRes = '';
                    window.__namedTopOk = (
                        window['c-bframe'] === document.getElementById('bf').contentWindow &&
                        window.frames['c-bframe'] === document.getElementById('bf').contentWindow
                    );
                    let ancReady = false, bfReady = false;
                    function maybeHandshake() {{
                        if (!ancReady || !bfReady) return;
                        const ch = new MessageChannel();
                        ch.port1.onmessage = e => {{
                            window.__done = e.data.report + '||' + e.data.sibReply + '||' + e.data.directReply;
                        }};
                        document.getElementById('anc').contentWindow.postMessage(
                            {{ cmd: 'from-parent' }},
                            '{widget_origin_clone}',
                            [ch.port2]
                        );
                        ch.port1.postMessage('parent-ping');
                    }}
                    window.addEventListener('message', e => {{
                        if (e.data && e.data.ready === 'anchor') {{ ancReady = true; maybeHandshake(); }}
                        if (e.data && e.data.ready === 'bframe') {{ bfReady = true; maybeHandshake(); }}
                        if (e.data && e.data.sameInfo) {{ window.__sameRes = e.data.sameInfo; }}
                    }});
                    </script></body>"#
                ),
            ),
            "/same" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                const fe = window.frameElement;
                const info = [
                    fe !== null,
                    fe.tagName,
                    fe.id,
                    fe.name,
                    fe.getAttribute('data-role'),
                    fe.contentWindow === window,
                    fe.contentDocument === document,
                    window.parent.hostDouble(21),
                    window.parent.frames['c-bframe'] !== undefined
                ].join('|');
                parent.postMessage({ sameInfo: info }, '*');
                </script>"#,
            ),
            "/favicon.ico" => response("204 No Content", "", ""),
            other => panic!("unexpected root request: {other}"),
        }
    });

    let mut page = Page::open_nowait(&format!("{base_origin}/"));
    page.wait_until("Boolean(window.__done && window.__sameRes)", "true", Duration::from_secs(6));
    widget_srv.join().unwrap();
    root_srv.join().unwrap();

    assert_eq!(page.eval("String(window.__namedTopOk)"), "true");
    assert_eq!(
        page.eval("window.__done"),
        "name=a-anchor|fe=true|selfEq=true|len=3|selfIdx=true|sibEq=true|doc=SecurityError|loc=SecurityError|prop=SecurityError|then=true|pPorts=1:true||pong:42:c-bframe:true||direct-from-bframe"
    );
    assert_eq!(
        page.eval("window.__sameRes"),
        "true|IFRAME|same|same-child|widget|true|true|42|true"
    );
}

#[test]
fn same_origin_iframe_content_document_exposed_immediately_on_commit_before_onload() {
    let css_started = Arc::new(AtomicBool::new(false));
    let css_release = Arc::new(AtomicBool::new(false));
    let css_started_srv = Arc::clone(&css_started);
    let css_release_srv = Arc::clone(&css_release);

    let (cross_origin, cross_srv) = server(1, |_| {
        response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            "<!doctype html><body>cross-origin</body>",
        )
    });

    let (base, root_srv) = server(4, move |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body>
                <iframe id="f" src="/child"></iframe>
                <script>
                window.__iframeLoadFired = false;
                window.__syncCommitCheck = '';
                window.__preLoadCheck = '';
                window.__sameIdentityAfterLoad = false;
                const f = document.getElementById('f');
                function syncCommitCheck() {
                    const doc = f.contentDocument;
                    window.__syncDoc = doc;
                    window.__syncCommitCheck = [
                        doc !== null,
                        doc ? doc.getElementById('probe').textContent : 'missing'
                    ].join('|');
                }
                f.onload = () => {
                    window.__iframeLoadFired = true;
                    window.__sameIdentityAfterLoad = (
                        f.contentDocument === window.__savedDoc &&
                        f.contentDocument === window.__syncDoc
                    );
                };
                window.addEventListener('message', e => {
                    if (e.data === 'fox') {
                        const doc = f.contentDocument;
                        window.__savedDoc = doc;
                        const sub = doc ? doc.implementation.createHTMLDocument('moved') : null;
                        window.__preLoadCheck = [
                            !window.__iframeLoadFired,
                            doc !== null,
                            doc === window.__syncDoc,
                            doc ? doc.getElementById('probe').textContent : 'missing',
                            sub ? sub.title : 'no-sub',
                            sub ? String(sub.defaultView === null) : 'no-sub'
                        ].join('|');
                    }
                });
                </script></body>"#,
            ),
            "/child" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body><div id="probe">committed-early</div>
                <script>parent.syncCommitCheck(); parent.postMessage('fox', '*');</script>
                <link rel="stylesheet" href="/slow.css"></body>"#,
            ),
            "/slow.css" => {
                css_started_srv.store(true, Ordering::Release);
                let deadline = Instant::now() + Duration::from_secs(5);
                while !css_release_srv.load(Ordering::Acquire) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(2));
                }
                response("200 OK", "Content-Type: text/css\r\n", "body { color: green; }")
            }
            "/favicon.ico" => response("204 No Content", "", ""),
            other => panic!("unexpected path: {other}"),
        }
    });

    let mut page = Page::open_nowait(&format!("{base}/"));
    // Wait until the pre-onload message handler ran while /slow.css is still blocked!
    page.wait_until(
        "window.__preLoadCheck",
        "true|true|true|committed-early|moved|true",
        Duration::from_secs(5),
    );
    assert_eq!(page.eval("window.__syncCommitCheck"), "true|committed-early");
    let css_wait = Instant::now();
    while !css_started.load(Ordering::Acquire) {
        assert!(css_wait.elapsed() < Duration::from_secs(5), "/slow.css never started");
        page.app.tick(&mut page.win);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(page.eval("String(window.__iframeLoadFired)"), "false");

    // Release slow stylesheet and verify iframe onload fires with stable contentDocument identity!
    css_release.store(true, Ordering::Release);
    page.wait_until("String(window.__iframeLoadFired)", "true", Duration::from_secs(5));
    assert_eq!(page.eval("String(window.__sameIdentityAfterLoad)"), "true");

    // Write a same-origin expando onto contentWindow BEFORE cross-origin navigation, then
    // verify cross-origin navigation clears target.props, defaultView, and enforces all Proxy traps.
    page.eval("document.getElementById('f').contentWindow.staleSecret = 999;");
    page.eval(&format!("document.getElementById('f').src = '{cross_origin}/x';"));
    page.tick();
    assert_eq!(
        page.eval(r#"(() => {
            const f = document.getElementById('f');
            const w = f.contentWindow;
            const sec = fn => { try { fn(); return 'no-throw'; } catch (e) { return e.name; } };
            const peWin = Reflect.preventExtensions(w);
            const spWinBad = Reflect.setPrototypeOf(w, {});
            const spWinNull = Reflect.setPrototypeOf(w, null);
            const peLoc = sec(() => Reflect.preventExtensions(w.location));
            const spLocBad = sec(() => Reflect.setPrototypeOf(w.location, {}));
            const keys = Reflect.ownKeys(w);
            return [
                f.contentDocument === null,
                window.__savedDoc.defaultView === null,
                sec(() => void w.document),
                sec(() => Object.getOwnPropertyDescriptor(w, 'staleSecret')),
                typeof Object.getOwnPropertyDescriptor(w, 'postMessage').value === 'function',
                Object.getOwnPropertyDescriptor(w, 'self').value === w,
                Object.getOwnPropertyDescriptor(w, 'then') === undefined,
                !keys.includes('staleSecret'),
                keys.includes('postMessage'),
                peWin === false,
                spWinBad === false,
                spWinNull === true,
                peLoc === 'SecurityError',
                spLocBad === 'SecurityError'
            ].join('|');
        })()"#),
        "true|true|SecurityError|SecurityError|true|true|true|true|true|true|true|true|true|true"
    );

    root_srv.join().unwrap();
    cross_srv.join().unwrap();
}

#[test]
fn main_doc_document_write_scripts_inline_scope_and_script_warnings() {
    let (base, srv) = server(4, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\nContent-Security-Policy: script-src 'self' 'unsafe-inline'\r\n",
                r#"<!doctype html><head><title>ScopeTitle</title></head>
                <body onload="window.__bodyScope = title + ':' + globalVal">
                <script>
                    var globalVal = 'from-win';
                    window.__writeSeq = [];
                    document.write('<p class="w">1</p><script>window.__writeSeq.push("inline1");<\/script><script src="/written.js"><\/script>');
                    document.write('<p class="w">2</p><script>document.write(\'<p class="w">2a</p>\'); document.write(\'<p class="w">2b</p>\');<\/script>');
                    document.writeln('<p class="w">3</p><script>window.__writeSeq.push("inline2"); window.__depCalc = window.__fromWritten + 1;<\/script>');
                </script>
                <script>window.__writeSeq.push("after-parser");</script>
                <script src="/missing-404.js"></script>
                <script src="https://blocked.invalid/csp.js"></script>
                <form id="fm">
                    <input id="inp" name="user" value="ferrum"
                           onclick="window.__inpScope = value + '|' + id + '|' + elements.length + '|' + getElementById('inp').name">
                    <button type="button" id="btn"
                            onclick="window.__btnScope = user.value + '|' + globalVal">go</button>
                    <div id="divInForm"
                         onclick="window.__divInForm = typeof elements + '|' + typeof user + '|' + id">inside-form</div>
                </form>
                <div id="plain" title="div-tip" onclick="window.__divScope = globalVal + '|' + title + '|' + body.tagName">box</div>
                </body>"#,
            ),
            "/written.js" => response(
                "200 OK",
                "Content-Type: application/javascript\r\n",
                "window.__fromWritten = 41; window.__writeSeq.push('ext-written');",
            ),
            "/missing-404.js" => response("404 Not Found", "Content-Type: text/plain\r\n", "not found"),
            "/favicon.ico" => response("204 No Content", "", ""),
            other => panic!("unexpected path: {other}"),
        }
    });

    let mut page = Page::open(&format!("{base}/"));
    srv.join().unwrap();

    assert_eq!(
        page.eval("window.__writeSeq.join(',')"),
        "inline1,ext-written,inline2,after-parser"
    );
    assert_eq!(page.eval("String(window.__depCalc)"), "42");
    assert_eq!(
        page.eval("Array.from(document.querySelectorAll('.w')).map(e => e.textContent).join(',')"),
        "1,2,2a,2b,3"
    );
    assert_eq!(page.eval("window.__bodyScope"), "ScopeTitle:from-win");

    page.eval("document.getElementById('inp').click(); document.getElementById('btn').click(); document.getElementById('divInForm').click(); document.getElementById('plain').click();");
    assert_eq!(page.eval("window.__inpScope"), "ferrum|inp|2|user");
    assert_eq!(page.eval("window.__btnScope"), "ferrum|from-win");
    assert_eq!(page.eval("window.__divInForm"), "undefined|undefined|divInForm");
    assert_eq!(page.eval("window.__divScope"), "from-win|div-tip|BODY");

    let warns: Vec<String> = page
        .app
        .cur_tab()
        .js
        .as_ref()
        .unwrap()
        .console
        .iter()
        .filter(|e| e.level == LogLevel::Warn)
        .map(|e| e.text.clone())
        .collect();
    assert!(
        warns.iter().any(|w| w.contains("HTTP 404") && w.contains("missing-404.js")),
        "expected HTTP 404 script console warning, got: {warns:?}"
    );
    assert!(
        warns.iter().any(|w| w.contains("Content-Security-Policy") && w.contains("blocked.invalid")),
        "expected CSP script console warning, got: {warns:?}"
    );
}

#[test]
fn permissions_policy_rfc8941_reflection_and_child_tab_inheritance() {
    // 1. Unit tests for RFC 8941 Permissions-Policy parser edge cases.
    let self_url = Url::parse("https://app.example/index.html").unwrap();
    let other_url = Url::parse("https://partner.example/embed.html").unwrap();
    assert!(ferrum_js::fullscreen::allowed_by_header("fullscreen", &self_url));
    assert!(ferrum_js::fullscreen::allowed_by_header("fullscreen=*;foo=bar", &self_url));
    assert!(ferrum_js::fullscreen::allowed_by_header(
        r#"camera=(), fullscreen=(self "https://partner.example";p="a,b"), geolocation=()"#,
        &self_url
    ));
    assert!(ferrum_js::fullscreen::allowed_by_header(
        r#"fullscreen=("https://partner.example";q="x,y")"#,
        &other_url
    ));
    assert!(!ferrum_js::fullscreen::allowed_by_header(
        r#"fullscreen=("https://partner.example";q="x,y")"#,
        &self_url
    ));
    assert!(!ferrum_js::fullscreen::allowed_by_header("fullscreen=(), camera=*", &self_url));
    // Opaque "null" or non-HTTP(S) origin tokens must never match opaque target origins.
    let opaque_hdr =
        ferrum_js::fullscreen::PermissionsPolicy::from_header(r#"fullscreen=("null" "data:text/html,x")"#);
    assert!(!opaque_hdr.allows_feature("fullscreen", "https://app.example", "null"));
    let opaque_child = ferrum_js::fullscreen::PermissionsPolicy::inherit_for_iframe(
        &ferrum_js::fullscreen::PermissionsPolicy::default(),
        "https://app.example",
        Some("fullscreen null data:text/html,x"),
        false,
        None,
        "null",
        true,
    );
    assert!(!opaque_child.allows_self("fullscreen", "null"));

    // Multi-header Permissions-Policy expressing self in different forms must allow self.
    let mut multi_hdr = ferrum_js::fullscreen::PermissionsPolicy::default();
    multi_hdr.apply_header("fullscreen=(self)");
    multi_hdr.apply_header(r#"fullscreen=("https://app.example")"#);
    assert!(multi_hdr.allows_self("fullscreen", "https://app.example"));
    assert!(multi_hdr.allows_feature(
        "fullscreen",
        "https://app.example",
        "https://app.example"
    ));
    assert!(!multi_hdr.allows_feature(
        "fullscreen",
        "https://app.example",
        "https://partner.example"
    ));

    // 2. End-to-end WebIDL reflection + child Tab Permissions-Policy inheritance.
    let (other_origin, other_srv) = server(3, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        let tag = path.trim_start_matches('/');
        response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            &format!(
                "<!doctype html><script>parent.postMessage('{tag}:' + document.fullscreenEnabled, '*');</script>"
            ),
        )
    });

    let other_clone = other_origin.clone();
    let (base, root_srv) = server(3, move |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                &format!(
                    r#"<!doctype html><body>
                    <iframe id="same_ok" src="/same"></iframe>
                    <iframe id="xo_no" src="{other_clone}/xo_no"></iframe>
                    <iframe id="xo_attr" allowfullscreen src="{other_clone}/xo_attr"></iframe>
                    <iframe id="xo_allow" allow="fullscreen" src="{other_clone}/xo_allow"></iframe>
                    <script>
                    window.__results = {{}};
                    window.addEventListener('message', e => {{
                        if (typeof e.data === 'string' && e.data.includes(':')) {{
                            const [k, v] = e.data.split(':');
                            window.__results[k] = v;
                        }}
                    }});
                    const f = document.createElement('iframe');
                    f.allow = 'fullscreen *; geolocation';
                    f.allowFullscreen = true;
                    const r1 = [
                        'allow' in HTMLIFrameElement.prototype,
                        'allowFullscreen' in HTMLIFrameElement.prototype,
                        f.allow,
                        f.getAttribute('allow'),
                        f.allowFullscreen,
                        f.hasAttribute('allowfullscreen')
                    ];
                    f.allowFullscreen = false;
                    r1.push(f.allowFullscreen, f.hasAttribute('allowfullscreen'));
                    window.__refl = r1.join('|');
                    </script></body>"#
                ),
            ),
            "/same" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                "<!doctype html><script>parent.postMessage('same_ok:' + document.fullscreenEnabled, '*');</script>",
            ),
            "/favicon.ico" => response("204 No Content", "", ""),
            other => panic!("unexpected path: {other}"),
        }
    });

    let mut page = Page::open_nowait(&format!("{base}/"));
    page.wait_until(
        "Object.keys(window.__results).length",
        "4",
        Duration::from_secs(6),
    );
    root_srv.join().unwrap();
    other_srv.join().unwrap();

    assert_eq!(
        page.eval("window.__refl"),
        "true|true|fullscreen *; geolocation|fullscreen *; geolocation|true|true|false|false"
    );
    assert_eq!(
        page.eval("[__results.same_ok, __results.xo_no, __results.xo_attr, __results.xo_allow].join('|')"),
        "true|false|true|true"
    );

    // 3. Parent HTTP `Permissions-Policy: fullscreen=()` must prevent child delegation even with `allowfullscreen`.
    let (denied_base, denied_server) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            response("204 No Content", "", "")
        } else {
            response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\nPermissions-Policy: fullscreen=()\r\n",
                r#"<!doctype html><iframe id="c" allowfullscreen srcdoc="<script>parent.postMessage('child:' + document.fullscreenEnabled, '*');</script>"></iframe>
                <script>window.__deniedChild = ''; window.onmessage = e => { window.__deniedChild = e.data; };</script>"#,
            )
        }
    });
    let mut denied_page = Page::open_nowait(&format!("{denied_base}/"));
    denied_page.wait_until("window.__deniedChild", "child:false", Duration::from_secs(5));
    denied_server.join().unwrap();
}

#[test]
fn cross_origin_window_name_sop_then_fallback_and_worker_messageport_gc_wakeup() {
    // 1. Cross-origin child mutating `window.name` must NOT leak into `Reflect.ownKeys(window.parent)`
    //    or `window.parent[secret]`, and `<iframe name="then">` must NOT turn cross-origin WindowProxy
    //    into a thenable (`get`/`has`/`gopd` must all agree).
    let (other_origin, other_srv) = server(3, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        match path {
            "/mutator" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                window.name = 'secret-cross-name';
                parent.postMessage('mutator-ready', '*');
                </script>"#,
            ),
            "/then-frame" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                "<!doctype html><body>then-frame</body>",
            ),
            "/probe" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                window.addEventListener('message', e => {
                    if (e.data !== 'run-probe') return;
                    const sec = fn => { try { fn(); return 'no-throw'; } catch (err) { return err.name; } };
                    const keys = Reflect.ownKeys(window.parent);
                    const res = [
                        !keys.includes('secret-cross-name'),
                        sec(() => void window.parent['secret-cross-name']),
                        window.parent.then === undefined,
                        !('then' in window.parent),
                        Object.getOwnPropertyDescriptor(window.parent, 'then') === undefined,
                        Reflect.preventExtensions(window.parent) === false,
                        Reflect.setPrototypeOf(window.parent, {}) === false,
                        Reflect.setPrototypeOf(window.parent, null) === true,
                        Reflect.preventExtensions(window.parent.location) === false,
                        Reflect.setPrototypeOf(window.parent.location, {}) === false,
                        Reflect.setPrototypeOf(window.parent.location, null) === true,
                        Reflect.ownKeys(window.parent).includes('postMessage')
                    ].join('|');
                    parent.postMessage({ probeRes: res }, '*');
                });
                parent.postMessage('probe-ready', '*');
                </script>"#,
            ),
            other => panic!("unexpected other path: {other}"),
        }
    });

    let other_clone = other_origin.clone();
    let (base, root_srv) = server(3, move |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                &format!(
                    r#"<!doctype html><body>
                    <iframe name="orig-attr" src="{other_clone}/mutator"></iframe>
                    <iframe name="then" src="{other_clone}/then-frame"></iframe>
                    <iframe id="probe" name="probe" src="{other_clone}/probe"></iframe>
                    <script>
                    let mutReady = false, probeReady = false;
                    window.__probeRes = '';
                    function maybeRun() {{
                        if (mutReady && probeReady) {{
                            document.getElementById('probe').contentWindow.postMessage('run-probe', '*');
                        }}
                    }}
                    window.addEventListener('message', e => {{
                        if (e.data === 'mutator-ready') {{ mutReady = true; maybeRun(); }}
                        if (e.data === 'probe-ready') {{ probeReady = true; maybeRun(); }}
                        if (e.data && e.data.probeRes) {{ window.__probeRes = e.data.probeRes; }}
                    }});
                    </script></body>"#
                ),
            ),
            "/worker.js" => response(
                "200 OK",
                "Content-Type: application/javascript\r\n",
                r#"
                onmessage = e => {
                    const p = e.ports[0];
                    p.onmessage = pe => {
                        p.postMessage('worker-pong:' + pe.data);
                    };
                    p.postMessage('worker-port-ready');
                };
                "#,
            ),
            "/favicon.ico" => response("204 No Content", "", ""),
            other => panic!("unexpected root path: {other}"),
        }
    });

    let mut page = Page::open_nowait(&format!("{base}/"));
    page.wait_until(
        "window.__probeRes",
        "true|SecurityError|true|true|true|true|true|true|true|true|true|true",
        Duration::from_secs(6),
    );
    other_srv.join().unwrap();

    // 2. Worker <-> Window MessagePort wakeup + GC collection after worker termination.
    page.eval(
        r#"
        window.__workerMsgs = [];
        (() => {
            const w = new Worker('/worker.js');
            const ch = new MessageChannel();
            window.__portRef = new WeakRef(ch.port1);
            window.__worker = w;
            ch.port1.onmessage = e => {
                window.__workerMsgs.push(e.data);
                if (e.data === 'worker-port-ready') {
                    e.target.postMessage('hello-worker');
                }
            };
            w.postMessage('init', [ch.port2]);
        })();
        "#,
    );
    page.wait_until(
        "window.__workerMsgs.join('|')",
        "worker-port-ready|worker-pong:hello-worker",
        Duration::from_secs(6),
    );
    root_srv.join().unwrap();

    // Terminate worker so the remote MessagePort drops, then verify GC reclaims the local port.
    page.eval("window.__worker.terminate(); window.__worker = null;");
    let gc_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        page.app.tick(&mut page.win);
        if let Some(rt) = page.app.cur_tab_mut().js.as_mut() {
            rt.collect_garbage();
        }
        if page.eval("String(window.__portRef.deref() === undefined)") == "true" {
            break;
        }
        assert!(
            Instant::now() < gc_deadline,
            "transferred MessagePort leaked after remote worker terminated"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn nested_remote_child_in_in_heap_realm_and_in_heap_sibling_source() {
    let (other_origin, other_srv) = server(2, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        match path {
            "/sib" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                window.addEventListener('message', e => {
                    if (e.data === 'hi-from-inheap') {
                        const srcOk = (e.source === window.parent.frames['inheap'] && e.source !== window.parent);
                        e.source.postMessage('sib-reply:' + srcOk, '*');
                    } else if (e.data === 'from-nested-sib') {
                        window.parent.postMessage({ sibGotNested: true }, '*');
                    }
                });
                window.parent.postMessage('sib-ready', '*');
                </script>"#,
            ),
            "/nested" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                const info = [
                    window.top !== window.parent,
                    window.top.length,
                    document.fullscreenEnabled
                ].join('|');
                window.top.postMessage({ nestedTop: info }, '*');
                window.parent.postMessage({ nestedParent: true }, '*');
                window.top.frames['remote-sib'].postMessage('from-nested-sib', '*');
                </script>"#,
            ),
            other => panic!("unexpected other path: {other}"),
        }
    });

    let other_clone = other_origin.clone();
    let (base, root_srv) = server(2, move |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                &format!(
                    r#"<!doctype html><body>
                    <iframe id="ih" name="inheap" allow="fullscreen 'none'"></iframe>
                    <iframe id="rs" name="remote-sib" src="{other_clone}/sib"></iframe>
                    <script>
                    window.__nestedTop = '';
                    window.__sibGotNested = false;
                    window.__inheapGotParent = false;
                    window.__inheapGotSibReply = '';
                    const ihWin = document.getElementById('ih').contentWindow;
                    ihWin.eval(`
                        window.addEventListener('message', e => {{
                            if (e.data && e.data.nestedParent) window.parent.__inheapGotParent = true;
                            if (typeof e.data === 'string' && e.data.startsWith('sib-reply:')) {{
                                window.parent.__inheapGotSibReply = e.data;
                            }}
                        }});
                    `);
                    window.addEventListener('message', e => {{
                        if (e.data === 'sib-ready') {{
                            ihWin.eval(`
                                const nf = document.createElement('iframe');
                                nf.name = 'nested';
                                nf.allowFullscreen = true;
                                nf.src = '{other_clone}/nested';
                                document.body.appendChild(nf);
                                window.parent.frames['remote-sib'].postMessage('hi-from-inheap', '*');
                            `);
                        }} else if (e.data && e.data.nestedTop) {{
                            window.__nestedTop = e.data.nestedTop;
                        }} else if (e.data && e.data.sibGotNested) {{
                            window.__sibGotNested = true;
                        }}
                    }});
                    </script></body>"#
                ),
            ),
            "/favicon.ico" => response("204 No Content", "", ""),
            other => panic!("unexpected root path: {other}"),
        }
    });

    let mut page = Page::open_nowait(&format!("{base}/"));
    page.wait_until(
        "Boolean(window.__nestedTop && window.__sibGotNested && window.__inheapGotParent && window.__inheapGotSibReply)",
        "true",
        Duration::from_secs(6),
    );
    other_srv.join().unwrap();
    root_srv.join().unwrap();

    assert_eq!(page.eval("window.__nestedTop"), "true|2|false");
    assert_eq!(page.eval("window.__inheapGotSibReply"), "sib-reply:true");
}

#[test]
fn codex_regressions_same_origin_nav_define_delete_broadcast_fairness_and_three_level_top() {
    // 1. BroadcastChannel must NOT be starved by a continuously busy MessagePort scheduler.
    let mut rt = JsRuntime::new(
        parse_html("<!doctype html><body></body>"),
        Url::parse("https://sched.example/index.html").unwrap(),
        HttpClient::new(),
    );
    eval_rt(
        &mut rt,
        r#"
        const ch = new MessageChannel();
        const bc1 = new BroadcastChannel('fair');
        const bc2 = new BroadcastChannel('fair');
        window.__events = [];
        bc2.onmessage = e => window.__events.push('bc:' + e.data);
        ch.port2.onmessage = e => {
            window.__events.push('port:' + e.data);
            if (e.data === 1) bc1.postMessage('mid');
            if (e.data < 4) ch.port1.postMessage(e.data + 1);
        };
        ch.port1.postMessage(1);
        "#,
    );
    for _ in 0..4 {
        rt.tick_timers_and_raf();
    }
    assert_eq!(
        eval_rt(&mut rt, "window.__events.join(',')"),
        "port:1,bc:mid,port:2,port:3,port:4"
    );

    // 2. Same-origin child navigation committing during tab.tick() must preserve contentDocument,
    //    same-origin WindowProxy defineProperty/deleteProperty must perform real mutations,
    //    and a 3-level remote tree top -> A -> B -> C must rebase top.frames['A'] to A (not B).
    let (base, srv) = server(7, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body>
                <iframe id="nav" name="nav" src="/child1"></iframe>
                <iframe id="fa" name="A" src="/a"></iframe>
                <script>
                window.__nav1Ready = false;
                window.__nav2Ready = false;
                window.__aMsgs = [];
                window.__bMsgs = [];
                window.__cCheck = '';
                window.addEventListener('message', e => {
                    if (e.data === 'child1-ready') window.__nav1Ready = true;
                    if (e.data === 'child2-ready') window.__nav2Ready = true;
                    if (e.data && e.data.fromA) window.__aMsgs.push(e.data.fromA);
                    if (e.data && e.data.fromB) window.__bMsgs.push(e.data.fromB);
                    if (e.data && e.data.cCheck) window.__cCheck = e.data.cCheck;
                });
                </script></body>"#,
            ),
            "/child1" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body><div id="p">first</div><script>
                window.addEventListener('message', e => {
                    if (e.data === 'go-child2') location.assign('/child2');
                });
                parent.postMessage('child1-ready', '*');
                </script></body>"#,
            ),
            "/child2" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body><div id="p">second</div><script>
                parent.postMessage('child2-ready', '*');
                </script></body>"#,
            ),
            "/a" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body>
                <iframe id="fb" name="B" src="/b"></iframe>
                <script>
                window.addEventListener('message', e => {
                    if (typeof e.data === 'string' && e.data.startsWith('to-')) {
                        window.top.postMessage({ fromA: e.data }, '*');
                    }
                });
                </script></body>"#,
            ),
            "/b" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body>
                <iframe id="fc" name="C" src="/c"></iframe>
                <script>
                window.addEventListener('message', e => {
                    if (typeof e.data === 'string' && e.data.startsWith('to-')) {
                        window.top.postMessage({ fromB: e.data }, '*');
                    }
                });
                </script></body>"#,
            ),
            "/c" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                const aWin = window.top.frames['A'];
                const distinct = (aWin !== window.parent && aWin !== window.top && aWin !== window);
                window.top.postMessage({ cCheck: String(distinct) }, '*');
                aWin.postMessage('to-A-from-C', '*');
                window.parent.postMessage('to-B-from-C', '*');
                </script>"#,
            ),
            "/favicon.ico" => response("204 No Content", "", ""),
            other => panic!("unexpected path: {other}"),
        }
    });

    let mut page = Page::open_nowait(&format!("{base}/"));
    page.wait_until(
        "Boolean(window.__nav1Ready && window.__cCheck && window.__aMsgs.length > 0 && window.__bMsgs.length > 0)",
        "true",
        Duration::from_secs(6),
    );
    assert_eq!(page.eval("window.__cCheck"), "true");
    assert_eq!(page.eval("window.__aMsgs.join(',')"), "to-A-from-C");
    assert_eq!(page.eval("window.__bMsgs.join(',')"), "to-B-from-C");

    // Verify real defineProperty / deleteProperty mutations on same-origin child WindowProxy.
    assert_eq!(
        page.eval(r#"(() => {
            const w = document.getElementById('nav').contentWindow;
            const gopdSelf = Object.getOwnPropertyDescriptor(w, 'self').value === w;
            const gopdWin = Object.getOwnPropertyDescriptor(w, 'window').value === w;
            const gopdFrames = Object.getOwnPropertyDescriptor(w, 'frames').value === w;
            const gopdDoc = Object.getOwnPropertyDescriptor(w, 'document').value;
            const gopdDocOk = (gopdDoc === w.document && gopdDoc.defaultView === w && w.document.defaultView === w);
            w.foo = 1;
            const d1 = delete w.foo;
            const afterDel = (w.foo === undefined && !('foo' in w));
            Object.defineProperty(w, 'dyn', { value: 77, configurable: true, enumerable: true, writable: false });
            const dynOk = (w.dyn === 77 && Object.getOwnPropertyDescriptor(w, 'dyn').writable === false);
            const d2 = delete w.dyn;
            const afterDel2 = (w.dyn === undefined);
            Object.defineProperty(w, 'acc', { get() { return 'g'; }, configurable: true });
            const accOk = (w.acc === 'g' && delete w.acc && w.acc === undefined);
            Object.defineProperty(w, 'locked', { value: 9, configurable: false });
            const lockOk = (Reflect.deleteProperty(w, 'locked') === false && w.locked === 9);
            return [gopdSelf, gopdWin, gopdFrames, gopdDocOk, d1, afterDel, dynOk, d2, afterDel2, accOk, lockOk].join('|');
        })()"#),
        "true|true|true|true|true|true|true|true|true|true|true"
    );

    // Trigger same-origin navigation from inside child1 -> child2 (commits during child tab.tick()).
    assert_eq!(
        page.eval("document.getElementById('nav').contentDocument.getElementById('p').textContent"),
        "first"
    );
    page.eval("document.getElementById('nav').contentWindow.postMessage('go-child2', '*');");
    page.wait_until("String(window.__nav2Ready)", "true", Duration::from_secs(5));
    assert_eq!(
        page.eval("document.getElementById('nav').contentDocument ? document.getElementById('nav').contentDocument.getElementById('p').textContent : 'null'"),
        "second"
    );
    srv.join().unwrap();
}

#[test]
fn codex_round2_remote_location_nav_bridged_frame_element_and_topchild_reply_path() {
    // 1. Cross-origin remote Location writes (`location.href = ...`, `location.replace(...)`)
    //    must genuinely navigate the child frame.
    // 2. Same-origin `window.frameElement` must bridge to the ACTUAL parent `<iframe>` element
    //    (`setAttribute('data-mut', ...)` + `setAttribute('src', ...)` + `remove()`).
    // 3. Relayed `TopChild` message from nested child `B` (inside `A`) to top-level sibling `D`
    //    must preserve `B`'s identity so `D`'s `e.source.postMessage(...)` delivers back to `B`, not `A`.
    let (other_origin, other_srv) = server(3, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        match path {
            "/xo1" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                "<!doctype html><script>parent.postMessage('xo:1', '*');</script>",
            ),
            "/xo2" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                "<!doctype html><script>parent.postMessage('xo:2', '*');</script>",
            ),
            "/xo3" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                "<!doctype html><script>parent.postMessage('xo:3', '*');</script>",
            ),
            other => panic!("unexpected other path: {other}"),
        }
    });

    let other_clone = other_origin.clone();
    let (base, root_srv) = server(7, move |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                &format!(
                    r#"<!doctype html><body>
                    <iframe id="xo" name="xo" src="{other_clone}/xo1"></iframe>
                    <iframe id="fe" name="fe" src="/fe1"></iframe>
                    <iframe id="fd" name="D" src="/d"></iframe>
                    <script>
                    window.__xoLog = [];
                    window.__feLog = [];
                    window.__aStray = 0;
                    window.__bReply = '';
                    window.__dSrcNotA = false;
                    window.addEventListener('message', e => {{
                        if (e.data === 'd-ready') {{
                            const fa = document.createElement('iframe');
                            fa.id = 'fa';
                            fa.name = 'A';
                            fa.src = '/a';
                            document.body.appendChild(fa);
                        }} else if (typeof e.data === 'string' && e.data.startsWith('xo:')) {{
                            window.__xoLog.push(e.data);
                        }} else if (typeof e.data === 'string' && e.data.startsWith('fe:')) {{
                            window.__feLog.push(e.data);
                        }} else if (e.data && e.data.aStray) {{
                            window.__aStray += 1;
                        }} else if (e.data && e.data.bReply) {{
                            window.__bReply = e.data.bReply;
                        }} else if (e.data && e.data.dSrcNotA) {{
                            window.__dSrcNotA = e.data.dSrcNotA === 'true';
                        }}
                    }});
                    </script></body>"#
                ),
            ),
            "/fe1" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                window.frameElement.setAttribute('data-mut', 'from-child');
                window.frameElement.setAttribute('src', '/fe2');
                parent.postMessage('fe:1', '*');
                </script>"#,
            ),
            "/fe2" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                const wasConn = window.frameElement.isConnected;
                const mutAttr = window.frameElement.getAttribute('data-mut');
                window.frameElement.remove();
                const afterConn = window.frameElement.isConnected;
                parent.postMessage('fe:2:' + wasConn + ':' + mutAttr + ':' + afterConn, '*');
                </script>"#,
            ),
            "/a" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body>
                <iframe id="fb" name="B" src="/b"></iframe>
                <script>
                window.addEventListener('message', e => {
                    if (e.data === 'pong-from-D') window.top.postMessage({ aStray: true }, '*');
                });
                </script></body>"#,
            ),
            "/b" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                window.addEventListener('message', e => {
                    if (e.data === 'pong-from-D') {
                        const srcIsD = (e.source === window.top.frames['D']);
                        window.top.postMessage({ bReply: 'B-got-pong:' + srcIsD }, '*');
                    }
                });
                window.top.frames['D'].postMessage('ping-from-B', '*');
                </script>"#,
            ),
            "/d" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                window.addEventListener('message', e => {
                    if (e.data === 'ping-from-B') {
                        const notA = (e.source !== window.parent.frames['A'] && e.source !== window.parent);
                        window.parent.postMessage({ dSrcNotA: String(notA) }, '*');
                        e.source.postMessage('pong-from-D', '*');
                    }
                });
                window.parent.postMessage('d-ready', '*');
                </script>"#,
            ),
            "/favicon.ico" => response("204 No Content", "", ""),
            other => panic!("unexpected root path: {other}"),
        }
    });

    let mut page = Page::open_nowait(&format!("{base}/"));
    page.wait_until(
        "Boolean(window.__xoLog.includes('xo:1') && window.__feLog.some(s => s.startsWith('fe:2:')) && window.__bReply)",
        "true",
        Duration::from_secs(6),
    );
    // Verify frameElement.remove() genuinely removed `#fe` from the parent DOM!
    assert_eq!(page.eval("String(document.getElementById('fe') === null)"), "true");
    assert_eq!(
        page.eval("window.__feLog.find(s => s.startsWith('fe:2:'))"),
        "fe:2:true:from-child:false"
    );
    // Verify TopChild relay reply reached B (with e.source === top.frames['D']) and NOT A!
    assert_eq!(page.eval("String(window.__dSrcNotA)"), "true");
    assert_eq!(page.eval("window.__bReply"), "B-got-pong:true");
    assert_eq!(page.eval("String(window.__aStray)"), "0");

    // Verify cross-origin location.href = ... and location.replace(...) both navigate!
    page.eval(&format!(
        "document.getElementById('xo').contentWindow.location.href = '{other_origin}/xo2';"
    ));
    page.wait_until("String(window.__xoLog.includes('xo:2'))", "true", Duration::from_secs(5));
    page.eval(&format!(
        "document.getElementById('xo').contentWindow.location.replace('{other_origin}/xo3');"
    ));
    page.wait_until("String(window.__xoLog.includes('xo:3'))", "true", Duration::from_secs(5));

    other_srv.join().unwrap();
    root_srv.join().unwrap();
}

#[test]
fn codex_round3_child_write_order_windowproxy_focus_and_window_name_navigation() {
    // 1. In-heap child `document.write()` with nested subtree
    //    `<div><script>init</script><script src="/child-dep.js"></script><script>after</script></div>`
    //    must preserve strict script encounter order (inline initializer runs BEFORE external script).
    // 2. `WindowProxy.focus()` / `blur()` across parent -> child, sibling -> sibling, and
    //    child -> parent must update host `frames.focus`, fire window focus/blur + `document.hasFocus()`,
    //    and route keyboard input to the focused remote iframe.
    // 3. `window.name` changes inside a child iframe must survive same-origin navigations
    //    (both in-place `location.assign` and parent `iframe.src = ...`), update parent/sibling
    //    named frame lookups, and reset on cross-origin navigation without leaking across origins.
    let (other_origin, other_srv) = server(3, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        match path {
            "/focus-a" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                window.addEventListener('focus', () => {
                    parent.postMessage('a:focus:' + document.hasFocus(), '*');
                });
                window.addEventListener('blur', () => {
                    parent.postMessage('a:blur:' + document.hasFocus(), '*');
                });
                window.addEventListener('keydown', e => {
                    parent.postMessage('a:key:' + e.key, '*');
                });
                window.addEventListener('message', e => {
                    if (e.data === 'focus-sib-b') {
                        window.parent.frames['xoB'].focus();
                    }
                });
                parent.postMessage('a:ready', '*');
                </script>"#,
            ),
            "/focus-b" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                window.addEventListener('focus', () => {
                    parent.postMessage('b:focus:' + document.hasFocus(), '*');
                });
                window.addEventListener('blur', () => {
                    parent.postMessage('b:blur:' + document.hasFocus(), '*');
                });
                window.addEventListener('message', e => {
                    if (e.data === 'focus-parent') {
                        window.parent.focus();
                    }
                });
                parent.postMessage('b:ready', '*');
                </script>"#,
            ),
            "/n4-xo" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                parent.postMessage({ n4Name: window.name }, '*');
                </script>"#,
            ),
            other => panic!("unexpected other path: {other}"),
        }
    });

    let other_clone = other_origin.clone();
    let (base, root_srv) = server(7, move |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                &format!(
                    r#"<!doctype html><body>
                    <input id="pin" value="parent">
                    <iframe id="cw" name="cw"></iframe>
                    <iframe id="xoA" name="xoA" src="{other_clone}/focus-a"></iframe>
                    <iframe id="xoB" name="xoB" src="{other_clone}/focus-b"></iframe>
                    <iframe id="slot" name="slot" src="/n1"></iframe>
                    <script>
                    window.__focusLog = [];
                    window.__pinBlurred = false;
                    window.__n2 = null;
                    window.__n3Name = '';
                    window.__n4Name = '';
                    document.getElementById('pin').addEventListener('blur', () => {{
                        window.__pinBlurred = true;
                    }});
                    window.addEventListener('message', e => {{
                        if (typeof e.data === 'string') {{
                            window.__focusLog.push(e.data);
                        }} else if (e.data && e.data.n2) {{
                            window.__n2 = e.data.n2;
                        }} else if (e.data && typeof e.data.n3Name === 'string') {{
                            window.__n3Name = e.data.n3Name;
                        }} else if (e.data && typeof e.data.n4Name === 'string') {{
                            window.__n4Name = e.data.n4Name;
                        }}
                    }});
                    const cwDoc = document.getElementById('cw').contentDocument;
                    cwDoc.open();
                    cwDoc.write('<div><script>window.__seq = ["inline-init"]; window.__dep = 41;<\/script><script src="/child-dep.js"><\/script><script>window.__seq.push("inline-after:" + window.__depRes);<\/script></div>');
                    cwDoc.close();
                    </script></body>"#
                ),
            ),
            "/child-dep.js" => response(
                "200 OK",
                "Content-Type: application/javascript\r\n",
                "window.__depRes = window.__dep + 1; window.__seq.push('ext-dep:' + window.__depRes);",
            ),
            "/n1" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                window.name = 'checkout';
                location.assign('/n2');
                </script>"#,
            ),
            "/n2" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                parent.postMessage({
                    n2: [
                        window.name,
                        window.parent.frames['checkout'] === window,
                        window.parent.frames['slot'] === undefined
                    ].join('|')
                }, '*');
                </script>"#,
            ),
            "/n3" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                parent.postMessage({ n3Name: window.name }, '*');
                </script>"#,
            ),
            "/n3b" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                const res = [
                    window.name,
                    window.parent.frames['slotAttr'] === window,
                    window.parent.frames['checkout'] === undefined
                ].join('|');
                window.name = 'secretBeforeXo';
                parent.postMessage({ n3Name: res }, '*');
                </script>"#,
            ),
            "/favicon.ico" => response("204 No Content", "", ""),
            other => panic!("unexpected root path: {other}"),
        }
    });

    let mut page = Page::open_nowait(&format!("{base}/"));
    // Wait for child written scripts, focus frames ready, and n1 -> n2 same-origin navigation.
    page.wait_until(
        "Boolean(document.getElementById('cw').contentWindow.__seq && document.getElementById('cw').contentWindow.__seq.length === 3 && window.__focusLog.includes('a:ready') && window.__focusLog.includes('b:ready') && window.__n2)",
        "true",
        Duration::from_secs(6),
    );

    // 1. Verify child `document.write()` subtree script encounter order.
    assert_eq!(
        page.eval("document.getElementById('cw').contentWindow.__seq.join(',')"),
        "inline-init,ext-dep:42,inline-after:42"
    );

    // 2. Verify `window.name` survived same-origin `location.assign('/n2')` and updated lookups.
    assert_eq!(page.eval("window.__n2"), "checkout|true|true");
    assert_eq!(
        page.eval("[window.frames['checkout'] === document.getElementById('slot').contentWindow, window.frames['slot'] === undefined].join('|')"),
        "true|true"
    );

    // Parent-driven same-origin navigation (`iframe.src = '/n3'`) must also preserve `window.name`.
    page.eval("document.getElementById('slot').src = '/n3';");
    page.wait_until("window.__n3Name", "checkout", Duration::from_secs(5));

    // Dynamically renaming `<iframe name>` via property setter and `setAttribute` /
    // `removeAttribute` must propagate to both in-heap and remote child browsing contexts
    // and update parent + sibling named frame lookups immediately.
    assert_eq!(
        page.eval(r#"(() => {
            const cw = document.getElementById('cw');
            cw.name = 'cwRenamed';
            const r1 = [
                cw.contentWindow.name === 'cwRenamed',
                window.frames['cwRenamed'] === cw.contentWindow,
                window.frames['cw'] === undefined
            ];
            cw.setAttribute('name', 'cwAttr');
            const r2 = [
                cw.contentWindow.name === 'cwAttr',
                window.frames['cwAttr'] === cw.contentWindow,
                window.frames['cwRenamed'] === undefined
            ];
            cw.removeAttribute('name');
            const r3 = [
                cw.contentWindow.name === '',
                window.frames['cwAttr'] === undefined
            ];
            const slot = document.getElementById('slot');
            slot.name = 'slotRenamed';
            const r4 = [
                window.frames['slotRenamed'] === slot.contentWindow,
                window.frames['checkout'] === undefined
            ];
            return r1.concat(r2, r3, r4).join('|');
        })()"#),
        "true|true|true|true|true|true|true|true|true|true"
    );
    // Tick once so host syncs `slotRenamed` into remote child runtime & sibling snapshots,
    // then verify child `window.name` and `window.parent.frames['slotRenamed']` via same-origin nav.
    page.app.tick(&mut page.win);
    page.eval("window.__n3Name = ''; document.getElementById('slot').setAttribute('name', 'slotAttr');");
    page.app.tick(&mut page.win);
    page.eval("document.getElementById('slot').src = '/n3b';");
    page.wait_until("window.__n3Name", "slotAttr|true|true", Duration::from_secs(5));
    // Restore original attribute name before testing cross-origin reset to attr_name.
    page.eval("document.getElementById('slot').setAttribute('name', 'slot');");
    page.app.tick(&mut page.win);

    // Cross-origin navigation (`iframe.src = other/n4-xo`) must NOT leak `'checkout'` across origins.
    page.eval(&format!(
        "document.getElementById('slot').src = '{other_origin}/n4-xo';"
    ));
    page.wait_until("window.__n4Name", "slot", Duration::from_secs(5));

    // 3. Verify `WindowProxy.focus()` / `blur()` and keyboard routing across remote iframes.
    page.eval("document.getElementById('pin').focus();");
    page.app.tick(&mut page.win);
    page.eval("document.getElementById('xoA').contentWindow.focus();");
    assert_eq!(
        page.eval("[window.__pinBlurred, document.activeElement.id].join('|')"),
        "true|xoA"
    );
    page.wait_until(
        "String(window.__focusLog.includes('a:focus:true'))",
        "true",
        Duration::from_secs(5),
    );

    // Dispatch a real KeyDown event through BrowserApp and confirm it routes to focused xoA!
    page.app.handle_event(
        WindowEvent::KeyDown {
            key: Key::Char('k'),
            code: String::from("KeyK"),
            key_code: 75,
            modifiers: Modifiers::default(),
            repeat: false,
        },
        &mut page.win,
    );
    page.wait_until(
        "String(window.__focusLog.includes('a:key:k'))",
        "true",
        Duration::from_secs(5),
    );

    // Sibling WindowProxy focus: xoA focuses xoB via `window.parent.frames['xoB'].focus()`.
    page.eval("document.getElementById('xoA').contentWindow.postMessage('focus-sib-b', '*');");
    page.wait_until(
        "String(window.__focusLog.includes('a:blur:false') && window.__focusLog.includes('b:focus:true'))",
        "true",
        Duration::from_secs(5),
    );

    // Ancestor WindowProxy focus: xoB calls `window.parent.focus()`, blurring xoB.
    page.eval("document.getElementById('xoB').contentWindow.postMessage('focus-parent', '*');");
    page.wait_until(
        "String(window.__focusLog.includes('b:blur:false'))",
        "true",
        Duration::from_secs(5),
    );

    // Parent WindowProxy focus -> blur cycle on xoB.
    page.eval("window.__focusLog = []; document.getElementById('xoB').contentWindow.focus();");
    page.wait_until(
        "String(window.__focusLog.includes('b:focus:true'))",
        "true",
        Duration::from_secs(5),
    );
    page.eval("document.getElementById('xoB').contentWindow.blur();");
    page.wait_until(
        "String(window.__focusLog.includes('b:blur:false'))",
        "true",
        Duration::from_secs(5),
    );

    other_srv.join().unwrap();
    root_srv.join().unwrap();
}

#[test]
fn codex_round4_port_cycle_close_no_deadlock_and_consecutive_child_writes() {
    // 1. Mutual queued MessagePort transfer cycles must NEVER deadlock when closing
    //    or dropping ports (drop queued `TransferredPort`s outside the pair mutex).
    let mut rt = JsRuntime::new(
        parse_html("<!doctype html><body></body>"),
        Url::parse("https://ports.example/index.html").unwrap(),
        HttpClient::new(),
    );
    assert_eq!(
        eval_rt(
            &mut rt,
            r#"(() => {
                // Direct 2-channel cycle: ch1's port1 queue holds ch2.port2,
                // and ch2's port2 queue holds ch1.port2; closing ch1.port1 cascades
                // back into ch1 via mark_side_dropped().
                const ch1 = new MessageChannel();
                const ch2 = new MessageChannel();
                ch1.port2.postMessage('to-ch1-port1', [ch2.port2]);
                ch2.port1.postMessage('to-ch2-port2', [ch1.port2]);
                ch1.port1.close();
                ch2.port1.close();

                // Same-side cycle (port1 queue <-> port1 queue) closed via GC drop.
                (() => {
                    const a = new MessageChannel();
                    const b = new MessageChannel();
                    a.port2.postMessage('ab', [b.port1]);
                    b.port2.postMessage('ba', [a.port1]);
                    a.port2.close();
                    b.port2.close();
                })();
                return 'no-deadlock';
            })()"#
        ),
        "no-deadlock"
    );
    rt.collect_garbage();

    // 2. Consecutive `document.write()` calls from one in-heap child script
    //    inserting external A, external B, and inline C ahead of original parser
    //    script `orig-after` must execute strictly in order:
    //    start -> ext-a -> from-a-write -> ext-b:42 -> inline-c:42 -> orig-after.
    let (base, srv) = server(4, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body>
                <iframe id="cw"></iframe>
                <script>
                const cw = document.getElementById('cw');
                // Materialize an in-heap child realm first so `srcdoc` runs via
                // in-heap `run_parsed_subdoc_scripts` + `insert_child_write`.
                void cw.contentWindow;
                cw.srcdoc = [
                    '<script>',
                    'window.__seq = ["start"];',
                    'document.write("<script src=\\"/cw-a.js\\"><\\/script>");',
                    'document.write("<script src=\\"/cw-b.js\\"><\\/script>");',
                    'document.write("<script>window.__seq.push(\\"inline-c:\\" + window.__fromB);<\\/script>");',
                    '<\/script>',
                    '<script>window.__seq.push("orig-after");<\/script>'
                ].join('');
                </script>
                </body>"#,
            ),
            "/cw-a.js" => response(
                "200 OK",
                "Content-Type: application/javascript\r\n",
                r#"window.__fromA = 10; window.__seq.push('ext-a'); document.write('<script>window.__seq.push("from-a-write");<\/script>');"#,
            ),
            "/cw-b.js" => response(
                "200 OK",
                "Content-Type: application/javascript\r\n",
                "window.__fromB = window.__fromA + 32; window.__seq.push('ext-b:' + window.__fromB);",
            ),
            "/favicon.ico" => response("204 No Content", "", ""),
            other => panic!("unexpected path: {other}"),
        }
    });

    let mut page = Page::open_nowait(&format!("{base}/"));
    page.wait_until(
        "Boolean(document.getElementById('cw').contentWindow.__seq && document.getElementById('cw').contentWindow.__seq.length === 6)",
        "true",
        Duration::from_secs(6),
    );
    assert_eq!(
        page.eval("document.getElementById('cw').contentWindow.__seq.join(',')"),
        "start,ext-a,from-a-write,ext-b:42,inline-c:42,orig-after"
    );
    srv.join().unwrap();
}

#[test]
fn codex_round5_grandparent_proxy_top_remote_path_nav_and_empty_src_write() {
    // 1. In a 3-level remote tree `top -> A -> B -> C`, `window.parent.parent` inside C
    //    must resolve to A (`=== window.top.frames['A']`, `!== window.top`, and
    //    `window.parent.parent.parent === window.top`), and `parent.parent.postMessage(...)`
    //    must deliver to A (NOT top!).
    // 2. When C sends a message to `top`, `top`'s `event.source` is an `Endpoint::RemotePath`,
    //    `event.source.top === window`, and assigning `event.source.location.href = '/c2'`
    //    in top must drain `nav_outbox` and navigate C to `/c2` (leaving `has_pending_tasks() == false`).
    // 3. `document.write()` with `<script src="">...</script>` or `<script src="   ">...</script>`
    //    in BOTH main-doc and in-heap child-doc must NOT execute the inline script body and must
    //    fire an `error` event on the `<script>` element.
    let (base, srv) = server(6, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body>
                <iframe id="fa" name="A" src="/a"></iframe>
                <iframe id="cw"></iframe>
                <script>
                window.__topStray = 0;
                window.__aGotFromC = '';
                window.__cIdent = '';
                window.__c2Loaded = false;
                window.__topSrcChecks = '';
                window.__mainEmptyRan = false;
                window.__mainEmptyErrs = 0;
                document.write('<script src="" onerror="window.__mainEmptyErrs++">window.__mainEmptyRan = true;<\/script>');
                document.write('<script src="   " onerror="window.__mainEmptyErrs++">window.__mainEmptyRan = true;<\/script>');
                const cw = document.getElementById('cw');
                void cw.contentWindow;
                cw.srcdoc = [
                    '<script>',
                    'window.__childEmptyRan = false;',
                    'window.__childEmptyErrs = 0;',
                    'document.write("<script src=\\"\\" onerror=\\"window.__childEmptyErrs++\\">window.__childEmptyRan = true;<\\/script>");',
                    'document.write("<script src=\\"   \\" onerror=\\"window.__childEmptyErrs++\\">window.__childEmptyRan = true;<\\/script>");',
                    '<\/script>'
                ].join('');
                window.addEventListener('message', e => {
                    if (e.data === 'hi-grandparent-A') {
                        window.__topStray += 1;
                    } else if (e.data && e.data.aGot) {
                        window.__aGotFromC = e.data.aGot;
                    } else if (e.data && e.data.cIdent) {
                        window.__cIdent = e.data.cIdent;
                    } else if (e.data === 'navigate-me-from-top') {
                        window.__topSrcChecks = [
                            e.source.top === window,
                            e.source.parent !== window,
                            e.source.parent.parent === document.getElementById('fa').contentWindow
                        ].join('|');
                        e.source.location.href = '/c2';
                    } else if (e.data === 'c2-loaded') {
                        window.__c2Loaded = true;
                    }
                });
                </script></body>"#,
            ),
            "/a" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body>
                <iframe id="fb" name="B" src="/b"></iframe>
                <script>
                window.addEventListener('message', e => {
                    if (e.data === 'hi-grandparent-A') {
                        window.top.postMessage({ aGot: e.data }, '*');
                    }
                });
                </script></body>"#,
            ),
            "/b" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body><iframe id="fc" name="C" src="/c"></iframe></body>"#,
            ),
            "/c" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                const gp = window.parent.parent;
                const ident = [
                    gp !== window.top,
                    gp !== window.parent,
                    gp === window.top.frames['A'],
                    gp.parent === window.top
                ].join('|');
                window.top.postMessage({ cIdent: ident }, '*');
                gp.postMessage('hi-grandparent-A', '*');
                window.top.postMessage('navigate-me-from-top', '*');
                </script>"#,
            ),
            "/c2" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                window.top.postMessage('c2-loaded', '*');
                </script>"#,
            ),
            "/favicon.ico" => response("204 No Content", "", ""),
            other => panic!("unexpected path: {other}"),
        }
    });

    let mut page = Page::open_nowait(&format!("{base}/"));
    page.wait_until(
        "Boolean(window.__cIdent && window.__aGotFromC && window.__c2Loaded && document.getElementById('cw').contentWindow.__childEmptyErrs === 2)",
        "true",
        Duration::from_secs(6),
    );
    assert_eq!(page.eval("window.__cIdent"), "true|true|true|true");
    assert_eq!(page.eval("window.__aGotFromC"), "hi-grandparent-A");
    assert_eq!(page.eval("String(window.__topStray)"), "0");
    assert_eq!(page.eval("window.__topSrcChecks"), "true|true|true");
    assert_eq!(page.eval("String(window.__mainEmptyRan)"), "false");
    assert_eq!(page.eval("String(window.__mainEmptyErrs)"), "2");
    assert_eq!(
        page.eval("String(document.getElementById('cw').contentWindow.__childEmptyRan)"),
        "false"
    );
    // Confirm top-level nav_outbox was drained cleanly (not keeping runtime busy).
    page.app.tick(&mut page.win);
    assert!(
        page.app
            .cur_tab()
            .js
            .as_ref()
            .unwrap()
            .frames
            .nav_outbox
            .is_empty(),
        "top-level frames.nav_outbox must be empty after draining RemotePath navigation"
    );
    srv.join().unwrap();
}

#[test]
fn codex_round6_executing_child_write_sync_and_inline_async_defer_order() {
    // 1. An in-heap child's parser-loaded external script writing an inline script
    //    must execute that inline script synchronously (so immediate reads right
    //    after `document.write()` observe its side effects), even when later
    //    original parser external scripts follow it. If that external writer then
    //    writes an external dependency followed by an inline script, the second
    //    inline script must still queue behind the written external dependency.
    // 2. Main-document `document.write()` inserting `<script src="/dep.js"></script>`
    //    followed by inline classic `<script defer>` and `<script async>` must
    //    ignore `defer`/`async` on inline classic scripts and run them strictly
    //    after `/dep.js`.
    let (base, srv) = server(6, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body>
                <script>
                window.__mainSeq = [];
                document.write(
                    '<script src="/main-dep.js"><\/script>' +
                    '<script defer>window.__mainSeq.push("inline-defer:" + window.__mainDep);<\/script>' +
                    '<script async>window.__mainSeq.push("inline-async:" + window.__mainDep);<\/script>'
                );
                </script>
                <iframe id="cw"></iframe>
                <script>
                const cw = document.getElementById('cw');
                void cw.contentWindow;
                cw.srcdoc = [
                    '<script>',
                    'window.__cSeq = [];',
                    'document.write("<script>window.__earlyInline = 7;<\\/script>");',
                    'window.__cSeq.push("early-sync:" + window.__earlyInline);',
                    '<\/script>',
                    '<script src="/child-ext1.js"><\/script>',
                    '<script src="/child-later.js"><\/script>'
                ].join('');
                </script></body>"#,
            ),
            "/main-dep.js" => response(
                "200 OK",
                "Content-Type: application/javascript\r\n",
                "window.__mainDep = 99; window.__mainSeq.push('main-dep');",
            ),
            "/child-ext1.js" => response(
                "200 OK",
                "Content-Type: application/javascript\r\n",
                r#"
                document.write('<script>window.__ready = true;<\/script>');
                window.__cSeq.push('ext1-sync:' + window.__ready);
                document.write('<script src="/child-written-dep.js"><\/script>');
                document.write('<script>window.__cSeq.push("after-wdep:" + window.__wdep);<\/script>');
                "#,
            ),
            "/child-written-dep.js" => response(
                "200 OK",
                "Content-Type: application/javascript\r\n",
                "window.__wdep = 55; window.__cSeq.push('wdep');",
            ),
            "/child-later.js" => response(
                "200 OK",
                "Content-Type: application/javascript\r\n",
                "window.__cSeq.push('later');",
            ),
            "/favicon.ico" => response("204 No Content", "", ""),
            other => panic!("unexpected path: {other}"),
        }
    });

    let mut page = Page::open_nowait(&format!("{base}/"));
    page.wait_until(
        "Boolean(window.__mainSeq.length === 3 && document.getElementById('cw').contentWindow.__cSeq && document.getElementById('cw').contentWindow.__cSeq.length === 5)",
        "true",
        Duration::from_secs(6),
    );
    assert_eq!(
        page.eval("window.__mainSeq.join(',')"),
        "main-dep,inline-defer:99,inline-async:99"
    );
    assert_eq!(
        page.eval("document.getElementById('cw').contentWindow.__cSeq.join(',')"),
        "early-sync:7,ext1-sync:true,wdep,after-wdep:55,later"
    );
    srv.join().unwrap();
}

#[test]
fn codex_round9_same_origin_parent_function_bridge_and_cyclic_rejection() {
    // Same-origin remote child assigning `parent.onReady = fn` must genuinely bridge
    // the callback into the parent (callable from BOTH parent and child, preserving
    // identity `parent.onReady === fn`), while non-copyable cyclic objects must throw
    // `DataCloneError` instead of silently acknowledging a dropped write.
    let (base, srv) = server(3, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body>
                <iframe id="child" src="/child"></iframe>
                <script>
                window.__parentCallRes = '';
                window.__childRes = '';
                window.addEventListener('message', e => {
                    if (e.data && e.data.childRes) {
                        window.__childRes = e.data.childRes;
                        window.__parentCallRes = String(window.onReady(41));
                    }
                });
                </script></body>"#,
            ),
            "/child" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                let calls = 0;
                const fn = x => { calls += 1; return x + calls; };
                parent.onReady = fn;
                const sameIdentity = (parent.onReady === fn);
                const childCall = parent.onReady(10);
                let cycErr = 'no-throw';
                try {
                    const cyc = {};
                    cyc.self = cyc;
                    parent.cyclicProp = cyc;
                } catch (err) {
                    cycErr = err.name;
                }
                const cycUnset = (parent.cyclicProp === undefined);
                parent.postMessage({
                    childRes: [sameIdentity, childCall, cycErr, cycUnset].join('|')
                }, '*');
                </script>"#,
            ),
            "/favicon.ico" => response("204 No Content", "", ""),
            other => panic!("unexpected path: {other}"),
        }
    });

    let mut page = Page::open_nowait(&format!("{base}/"));
    page.wait_until(
        "Boolean(window.__childRes && window.__parentCallRes)",
        "true",
        Duration::from_secs(6),
    );
    assert_eq!(
        page.eval("window.__childRes"),
        "true|11|DataCloneError|true"
    );
    // Parent invoked child's callback as the 2nd call (`calls` became 2 -> 41 + 2 = 43)!
    assert_eq!(page.eval("window.__parentCallRes"), "43");
    srv.join().unwrap();
}

#[test]
fn codex_round10_same_origin_parent_mutations_src_origin_and_local_focus() {
    // 1. Same-origin remote `parent` proxy supports `delete parent.prop` and
    //    `Object.defineProperty(parent, ...)` (data, accessor, non-configurable)
    //    while cross-origin `parent` still throws `SecurityError`.
    // 2. Container `'src'` origin for `iframe.allow` is derived from `<iframe src>`
    //    (and document base URL) independently of `nav_overrides`, so bare
    //    `allow="fullscreen"` does NOT grant fullscreen after cross-origin navigation.
    // 3. Embedded remote iframe calling its own `window.focus()` / `window.blur()`
    //    (from initial inline script OR message handler) propagates to the host tab
    //    instead of being discarded in the child's own `tick_frames()`.
    let (other_base, other_srv) = server(2, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        match path {
            "/xorigin-parent-check" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                function sec(fn) {
                    try { fn(); return 'no-throw'; } catch (e) { return e.name; }
                }
                const delErr = sec(() => delete parent.someProp);
                const defErr = sec(() => Object.defineProperty(parent, 'someProp', { value: 1 }));
                parent.postMessage({ xoriginMut: delErr + '|' + defErr }, '*');
                </script>"#,
            ),
            "/other-fs" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                parent.postMessage({ fsStep: 'other', enabled: document.fullscreenEnabled }, '*');
                </script>"#,
            ),
            "/favicon.ico" => response("204 No Content", "", ""),
            other => panic!("unexpected other path: {other}"),
        }
    });

    let other_xorigin = format!("{other_base}/xorigin-parent-check");
    let other_fs = format!("{other_base}/other-fs");
    let (base, srv) = server(6, move |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                &format!(
                    r#"<!doctype html><body>
                    <iframe id="so" src="/so-child"></iframe>
                    <iframe id="xo" src="{other_xorigin}"></iframe>
                    <iframe id="fs" src="/fs-a1" allow="fullscreen"></iframe>
                    <iframe id="foc" src="/focus-child"></iframe>
                    <script>
                    window.__soChild = '';
                    window.__soParentAfter = '';
                    window.__xoMut = '';
                    window.__fsLog = [];
                    window.__focusLog = [];
                    window.addEventListener('message', e => {{
                        if (!e.data) return;
                        if (e.data.soStep === 'installed') {{
                            const callVal = window.onReady(5);
                            const dynVal = window.dynVal;
                            const accBefore = window.accVal;
                            window.accVal = 20;
                            const accAfter = window.accVal;
                            const lockedA = window.lockedObj.a;
                            window.__soParentBefore = [callVal, dynVal, accBefore, accAfter, lockedA].join('|');
                            document.getElementById('so').contentWindow.postMessage('cleanup', '*');
                        }} else if (e.data.soStep === 'cleaned') {{
                            window.__soChild = e.data.report;
                            window.__soParentAfter = [
                                typeof window.onReady,
                                'onReady' in window,
                                'dynVal' in window,
                                'accVal' in window,
                                window.lockedObj.a
                            ].join('|');
                        }} else if (e.data.xoriginMut) {{
                            window.__xoMut = e.data.xoriginMut;
                        }} else if (e.data.fsStep) {{
                            window.__fsLog.push(e.data.fsStep + ':' + e.data.enabled);
                            if (e.data.fsStep === 'a1') {{
                                document.getElementById('fs').contentWindow.location.href = {other_fs:?};
                            }} else if (e.data.fsStep === 'other') {{
                                document.getElementById('fs').contentWindow.location.href = '/fs-a2';
                            }}
                        }} else if (e.data.focusStep) {{
                            window.__focusLog.push(
                                e.data.focusStep
                                + ':' + ((document.activeElement && document.activeElement.id) || 'none')
                                + ':' + e.data.hasFocus
                            );
                            if (e.data.focusStep === 'inline-focused') {{
                                document.getElementById('foc').contentWindow.postMessage('do-blur', '*');
                            }} else if (e.data.focusStep === 'msg-blurred') {{
                                document.getElementById('foc').contentWindow.postMessage('do-focus', '*');
                            }}
                        }}
                    }});
                    </script></body>"#
                ),
            ),
            "/so-child" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                parent.onReady = x => x * 3;
                Object.defineProperty(parent, 'dynVal', {
                    value: 77,
                    writable: false,
                    enumerable: true,
                    configurable: true,
                });
                let accStore = 10;
                Object.defineProperty(parent, 'accVal', {
                    get() { return accStore; },
                    set(v) { accStore = v + 1; },
                    enumerable: true,
                    configurable: true,
                });
                const locked = { a: 9 };
                Object.defineProperty(parent, 'lockedObj', {
                    value: locked,
                    configurable: false,
                });
                const descDyn = Object.getOwnPropertyDescriptor(parent, 'dynVal');
                const descLocked = Object.getOwnPropertyDescriptor(parent, 'lockedObj');
                const roRejected = (Reflect.set(parent, 'dynVal', 99) === false);
                const keysOk = Object.keys(parent).includes('dynVal') && Object.keys(parent).includes('accVal');
                const childAccBefore = parent.accVal;
                parent.accVal = 11;
                const childAccAfter = parent.accVal;
                window.addEventListener('message', e => {
                    if (e.data !== 'cleanup') return;
                    const delOnReady = (delete parent.onReady);
                    const delDyn = (delete parent.dynVal);
                    const delAcc = (delete parent.accVal);
                    const delLocked = Reflect.deleteProperty(parent, 'lockedObj');
                    const report = [
                        descDyn.value === 77 && descDyn.writable === false && descDyn.enumerable === true,
                        descLocked.configurable === false,
                        roRejected,
                        keysOk,
                        childAccBefore === 10 && childAccAfter === 12,
                        delOnReady && !('onReady' in parent),
                        delDyn && !('dynVal' in parent),
                        delAcc && !('accVal' in parent),
                        delLocked === false && parent.lockedObj.a === 9,
                    ].join('|');
                    parent.postMessage({ soStep: 'cleaned', report }, '*');
                });
                parent.postMessage({ soStep: 'installed' }, '*');
                </script>"#,
            ),
            "/fs-a1" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                parent.postMessage({ fsStep: 'a1', enabled: document.fullscreenEnabled }, '*');
                </script>"#,
            ),
            "/fs-a2" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                parent.postMessage({ fsStep: 'a2', enabled: document.fullscreenEnabled }, '*');
                </script>"#,
            ),
            "/focus-child" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                window.focus();
                setTimeout(() => {
                    parent.postMessage({ focusStep: 'inline-focused', hasFocus: document.hasFocus() }, '*');
                }, 40);
                window.addEventListener('message', e => {
                    if (e.data === 'do-blur') {
                        window.blur();
                        setTimeout(() => {
                            parent.postMessage({ focusStep: 'msg-blurred', hasFocus: document.hasFocus() }, '*');
                        }, 40);
                    } else if (e.data === 'do-focus') {
                        window.focus();
                        setTimeout(() => {
                            parent.postMessage({ focusStep: 'msg-focused', hasFocus: document.hasFocus() }, '*');
                        }, 40);
                    }
                });
                </script>"#,
            ),
            "/favicon.ico" => response("204 No Content", "", ""),
            other => panic!("unexpected path: {other}"),
        }
    });

    let mut page = Page::open_nowait(&format!("{base}/"));
    page.wait_until(
        "Boolean(window.__soChild && window.__soParentAfter && window.__xoMut && window.__fsLog.length === 3 && window.__focusLog.length === 3) ? 'done' : JSON.stringify({soBefore: window.__soParentBefore, soChild: window.__soChild, soAfter: window.__soParentAfter, xo: window.__xoMut, fs: window.__fsLog, foc: window.__focusLog})",
        "done",
        Duration::from_secs(6),
    );
    assert_eq!(page.eval("window.__soParentBefore"), "15|77|12|21|9");
    assert_eq!(
        page.eval("window.__soChild"),
        "true|true|true|true|true|true|true|true|true"
    );
    assert_eq!(
        page.eval("window.__soParentAfter"),
        "undefined|false|false|false|9"
    );
    assert_eq!(page.eval("window.__xoMut"), "SecurityError|SecurityError");
    assert_eq!(
        page.eval("window.__fsLog.join(',')"),
        "a1:true,other:false,a2:true"
    );
    assert_eq!(
        page.eval("window.__focusLog.join(',')"),
        "inline-focused:foc:true,msg-blurred:none:false,msg-focused:foc:true"
    );
    srv.join().unwrap();
    other_srv.join().unwrap();
}

#[test]
fn codex_round11_child_define_property_sync_and_closed_port_transfer_rejection() {
    // 1. Defining configurable/non-configurable data properties on a same-origin
    //    remote iframe's `contentWindow` stays synchronized with live reads/writes
    //    from both parent and child without shadowing on the proxy target.
    // 2. Closed `MessagePort`s are rejected with `DataCloneError` in `structuredClone`,
    //    `window.postMessage`, and `MessagePort.postMessage` (both upfront AND when
    //    closed by a getter during serialization), without detaching sibling buffers.
    let (base, srv) = server(3, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body>
                <iframe id="child" src="/child"></iframe>
                <script>
                window.__r11 = '';
                window.__childSaw = '';
                window.addEventListener('message', e => {
                    if (!e.data) return;
                    if (e.data === 'child-ready') {
                        const w = document.getElementById('child').contentWindow;
                        // Configurable writable property
                        Object.defineProperty(w, 'counter', {
                            value: 1,
                            writable: true,
                            enumerable: true,
                            configurable: true,
                        });
                        const c1 = w.counter;
                        w.counter = 2;
                        const c2 = w.counter;

                        // Non-configurable writable property
                        Object.defineProperty(w, 'nc', {
                            value: 10,
                            writable: true,
                            enumerable: true,
                            configurable: false,
                        });
                        w.nc = 20;
                        const nc20 = w.nc;

                        // Configurable read-only property
                        Object.defineProperty(w, 'ro', {
                            value: 77,
                            writable: false,
                            enumerable: true,
                            configurable: true,
                        });
                        const roSetRejected = (Reflect.set(w, 'ro', 88) === false);
                        const roDescWritable = Object.getOwnPropertyDescriptor(w, 'ro').writable;
                        const roAfter = w.ro;

                        // Non-copyable non-configurable parent function stays readable on target
                        Object.defineProperty(w, 'pfn', {
                            value: () => 42,
                            writable: false,
                            configurable: false,
                        });
                        const pfnVal = w.pfn();

                        // Closed MessagePort transfer rejection checks
                        function cloneErr(fn) {
                            try { fn(); return 'no-throw'; } catch (err) { return err.name; }
                        }
                        const ch1 = new MessageChannel();
                        ch1.port1.close();
                        const scErr = cloneErr(() => structuredClone(ch1.port1, { transfer: [ch1.port1] }));

                        const buf1 = new ArrayBuffer(8);
                        const pmErr = cloneErr(() => window.postMessage({ buf1 }, '*', [ch1.port1, buf1]));
                        const buf1Intact = (buf1.byteLength === 8);

                        const ch2 = new MessageChannel();
                        const mpErr = cloneErr(() => ch2.port1.postMessage('hi', [ch1.port1]));

                        const ch3 = new MessageChannel();
                        const buf2 = new ArrayBuffer(16);
                        const getterMsg = {
                            get x() {
                                ch3.port1.close();
                                return 1;
                            },
                        };
                        const getterErr = cloneErr(() => window.postMessage(getterMsg, '*', [ch3.port1, buf2]));
                        const buf2Intact = (buf2.byteLength === 16);

                        window.__r11Part1 = [
                            c1, c2, nc20, roSetRejected, roDescWritable, roAfter, pfnVal,
                            scErr, pmErr, buf1Intact, mpErr, getterErr, buf2Intact,
                        ].join('|');
                        w.postMessage('mutate-in-child', '*');
                    } else if (e.data && e.data.childSaw) {
                        const w = document.getElementById('child').contentWindow;
                        window.__childSaw = e.data.childSaw;
                        const c3 = w.counter;
                        const nc30 = w.nc;
                        const ncDel = Reflect.deleteProperty(w, 'nc');
                        const roDel = (delete w.ro);
                        window.__r11 = window.__r11Part1 + '||' + [c3, nc30, ncDel, roDel, w.ro === undefined].join('|');
                    }
                });
                </script></body>"#,
            ),
            "/child" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                window.addEventListener('message', e => {
                    if (e.data !== 'mutate-in-child') return;
                    const saw = [window.counter, window.nc, window.ro].join(',');
                    window.counter = 3;
                    window.nc = 30;
                    parent.postMessage({ childSaw: saw }, '*');
                });
                parent.postMessage('child-ready', '*');
                </script>"#,
            ),
            "/favicon.ico" => response("204 No Content", "", ""),
            other => panic!("unexpected path: {other}"),
        }
    });

    let mut page = Page::open_nowait(&format!("{base}/"));
    page.wait_until("Boolean(window.__r11)", "true", Duration::from_secs(6));
    assert_eq!(page.eval("window.__childSaw"), "2,20,77");
    assert_eq!(
        page.eval("window.__r11"),
        "1|2|20|true|false|77|42|DataCloneError|DataCloneError|true|DataCloneError|DataCloneError|true||3|30|false|true|true"
    );
    srv.join().unwrap();
}

#[test]
fn codex_round12_nested_sibling_and_child_focus_propagation_and_port_ancestor_checkpoint() {
    // 1. When top-level focus is outside nested remote frame A, BOTH
    //    `parent.frames['c'].focus()` from A's child B (`Endpoint::Sibling`) AND
    //    `c.contentWindow.focus()` from A (`Endpoint::Child`) propagate focus up
    //    through A's embedding ancestors so top focuses A and C receives
    //    `page_focused = true` (`document.hasFocus() === true`).
    // 2. MessagePort delivery in a same-origin child yields when a handler calls
    //    a parent function that queues a Promise reaction (`agent_checkpoint_pending`),
    //    ensuring the parent microtask runs BEFORE the next MessagePort task.
    let (base, srv) = server(6, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body>
                <input id="topIn">
                <iframe id="a" src="/a"></iframe>
                <iframe id="mp" src="/mp"></iframe>
                <script>
                document.getElementById('topIn').focus();
                window.__parentStep = 0;
                window.__mpLog = [];
                window.__focusRes = [];
                window.__childReady = 0;

                window.queueParentMicrotask = function() {
                    window.__mpLog.push('first');
                    Promise.resolve().then(() => {
                        window.__parentStep = 1;
                        window.__mpLog.push('parent-microtask');
                    });
                };
                window.recordSecond = function() {
                    window.__mpLog.push('second:' + window.__parentStep);
                };

                window.addEventListener('message', e => {
                    if (!e.data) return;
                    if (e.data === 'bc-ready') {
                        window.__childReady += 1;
                        if (window.__childReady === 2) {
                            document.getElementById('a').contentWindow.postMessage('step1-sibling-focus', '*');
                        }
                    } else if (e.data.step === 'after-sibling-focus') {
                        window.__focusRes.push(
                            'sib:' + (document.activeElement && document.activeElement.id)
                            + ':' + e.data.aActive + ':' + e.data.cHasFocus
                        );
                        // Move focus back to top input so A loses focus, then ask A to focus C directly.
                        document.getElementById('topIn').focus();
                        setTimeout(() => {
                            document.getElementById('a').contentWindow.postMessage('step2-child-focus', '*');
                        }, 40);
                    } else if (e.data.step === 'after-child-focus') {
                        window.__focusRes.push(
                            'child:' + (document.activeElement && document.activeElement.id)
                            + ':' + e.data.aActive + ':' + e.data.cHasFocus
                        );
                    }
                });
                </script></body>"#,
            ),
            "/a" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body>
                <iframe id="b" name="b" src="/b"></iframe>
                <iframe id="c" name="c" src="/c"></iframe>
                <script>
                window.addEventListener('message', e => {
                    if (!e.data) return;
                    if (e.data === 'step1-sibling-focus') {
                        document.getElementById('b').contentWindow.postMessage('focus-c', '*');
                    } else if (e.data === 'step2-child-focus') {
                        document.getElementById('c').contentWindow.focus();
                        setTimeout(() => {
                            document.getElementById('c').contentWindow.postMessage('report-after-child', '*');
                        }, 60);
                    } else if (e.data.cReport) {
                        parent.postMessage({
                            step: e.data.cReport,
                            aActive: (document.activeElement && document.activeElement.id) || 'none',
                            cHasFocus: e.data.hasFocus,
                        }, '*');
                    }
                });
                </script></body>"#,
            ),
            "/b" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                window.addEventListener('message', e => {
                    if (e.data === 'focus-c') {
                        parent.frames['c'].focus();
                        setTimeout(() => {
                            parent.frames['c'].postMessage('report-after-sibling', '*');
                        }, 60);
                    }
                });
                top.postMessage('bc-ready', '*');
                </script>"#,
            ),
            "/c" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                window.addEventListener('message', e => {
                    if (e.data === 'report-after-sibling') {
                        parent.postMessage({ cReport: 'after-sibling-focus', hasFocus: document.hasFocus() }, '*');
                    } else if (e.data === 'report-after-child') {
                        parent.postMessage({ cReport: 'after-child-focus', hasFocus: document.hasFocus() }, '*');
                    }
                });
                top.postMessage('bc-ready', '*');
                </script>"#,
            ),
            "/mp" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                const ch = new MessageChannel();
                ch.port2.onmessage = e => {
                    if (e.data === 'first') {
                        parent.queueParentMicrotask();
                    } else if (e.data === 'second') {
                        parent.recordSecond();
                    }
                };
                ch.port1.postMessage('first');
                ch.port1.postMessage('second');
                </script>"#,
            ),
            "/favicon.ico" => response("204 No Content", "", ""),
            other => panic!("unexpected path: {other}"),
        }
    });

    let mut page = Page::open_nowait(&format!("{base}/"));
    page.wait_until(
        "Boolean(window.__focusRes.length === 2 && window.__mpLog.length === 3) ? 'done' : JSON.stringify({foc: window.__focusRes, mp: window.__mpLog})",
        "done",
        Duration::from_secs(8),
    );
    assert_eq!(
        page.eval("window.__focusRes.join('|')"),
        "sib:a:c:true|child:a:c:true"
    );
    assert_eq!(
        page.eval("window.__mpLog.join(',')"),
        "first,parent-microtask,second:1"
    );
    srv.join().unwrap();
}

#[test]
fn codex_round13_sibling_topchild_indexed_children_and_same_doc_fragment_nav() {
    // 1. Indexed and named children of `Sibling`, `TopChild`, and `Child` proxies
    //    resolve nested browsing contexts (instead of throwing `SecurityError`)
    //    and route `postMessage` + reply identity across sibling subtrees.
    // 2. Sibling `location.href` / `location.replace` to the target's current URL
    //    with a different fragment performs same-document navigation (preserving
    //    live JS state, firing `hashchange`, and honoring replace vs push history
    //    mode) instead of recreating the child Tab.
    let (other_base, other_srv) = server(3, |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        match path {
            "/b" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body>
                <iframe name="c" src="/c"></iframe>
                <script>
                window.__alive = 'yes';
                window.__initCount = (window.__initCount || 0) + 1;
                const baseLen = history.length;
                window.addEventListener('hashchange', e => {
                    top.postMessage({
                        bHash: [
                            location.hash,
                            window.__alive,
                            window.__initCount,
                            history.length - baseLen,
                        ].join('|'),
                    }, '*');
                });
                top.postMessage({ bReady: location.href }, '*');
                </script></body>"#,
            ),
            "/c" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                window.addEventListener('message', e => {
                    if (e.data === 'ping-from-a') {
                        e.source.postMessage('pong-from-c-to-a', '*');
                    } else if (e.data === 'ping-from-d') {
                        e.source.postMessage('pong-from-c-to-d', '*');
                    } else if (e.data === 'ping-from-top') {
                        e.source.postMessage('pong-from-c-to-top', '*');
                    }
                });
                top.postMessage('c-ready', '*');
                </script>"#,
            ),
            "/b-replaced" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                top.postMessage({ bReplaced: location.pathname + '|' + history.length }, '*');
                </script>"#,
            ),
            other => panic!("unexpected other path: {other}"),
        }
    });

    let b_url = format!("{other_base}/b");
    let b_replaced = format!("{other_base}/b-replaced");
    let (base, srv) = server(4, move |req| {
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                &format!(
                    r#"<!doctype html><body>
                    <iframe id="a" name="a" src="/a"></iframe>
                    <iframe id="b" name="b" src="{b_url}"></iframe>
                    <script>
                    window.__bUrl = '';
                    window.__cReady = false;
                    window.__dReady = false;
                    window.__aReport = '';
                    window.__dReport = '';
                    window.__topPong = '';
                    window.__bHashes = [];
                    window.__bReplaced = '';
                    function maybeStart() {{
                        if (window.__bUrl && window.__cReady && window.__dReady && !window.__started) {{
                            window.__started = true;
                            const bWin = document.getElementById('b').contentWindow;
                            const cFromTop = bWin[0];
                            window.__topC = cFromTop;
                            cFromTop.postMessage('ping-from-top', '*');
                            document.getElementById('a').contentWindow.postMessage({{
                                start: true,
                                bUrl: window.__bUrl,
                                bReplaced: {b_replaced:?},
                            }}, '*');
                        }}
                    }}
                    window.addEventListener('message', e => {{
                        if (!e.data) return;
                        if (e.data.bReady) {{
                            window.__bUrl = e.data.bReady;
                            maybeStart();
                        }} else if (e.data === 'c-ready') {{
                            window.__cReady = true;
                            maybeStart();
                        }} else if (e.data === 'd-ready') {{
                            window.__dReady = true;
                            maybeStart();
                        }} else if (e.data === 'pong-from-c-to-top') {{
                            window.__topPong = String(e.source === window.__topC);
                        }} else if (e.data.aReport) {{
                            window.__aReport = e.data.aReport;
                        }} else if (e.data.dReport) {{
                            window.__dReport = e.data.dReport;
                        }} else if (e.data.bHash) {{
                            window.__bHashes.push(e.data.bHash);
                            if (window.__bHashes.length === 1) {{
                                document.getElementById('a').contentWindow.postMessage('step-frag2', '*');
                            }} else if (window.__bHashes.length === 2) {{
                                document.getElementById('a').contentWindow.postMessage('step-replace-doc', '*');
                            }}
                        }} else if (e.data.bReplaced) {{
                            window.__bReplaced = e.data.bReplaced;
                        }}
                    }});
                    </script></body>"#
                ),
            ),
            "/a" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body>
                <iframe id="d" name="d" src="/d"></iframe>
                <script>
                let bUrl = '';
                let bReplaced = '';
                let cProxy = null;
                let aMeta = '';
                window.addEventListener('message', e => {
                    if (!e.data) return;
                    if (e.data.start) {
                        bUrl = e.data.bUrl;
                        bReplaced = e.data.bReplaced;
                        const b = parent.frames['b'];
                        const cByIdx = b.frames[0];
                        const cByName = b.frames['c'];
                        cProxy = cByIdx;
                        aMeta = [
                            b.length === 1,
                            cByIdx === cByName,
                            cByIdx.parent === b,
                            ('0' in b) && ('c' in b),
                        ].join('|');
                        cByIdx.postMessage('ping-from-a', '*');
                        document.getElementById('d').contentWindow.postMessage('ping-c', '*');
                        // Push same-document fragment navigation on sibling B
                        b.location.href = bUrl + '#frag1';
                    } else if (e.data === 'pong-from-c-to-a') {
                        top.postMessage({ aReport: aMeta + '|' + (e.source === cProxy) }, '*');
                    } else if (e.data === 'step-frag2') {
                        // Replace same-document fragment navigation on sibling B
                        parent.frames['b'].location.replace(bUrl + '#frag2');
                    } else if (e.data === 'step-replace-doc') {
                        // Cross-document replace navigation on sibling B
                        parent.frames['b'].location.replace(bReplaced);
                    }
                });
                </script></body>"#,
            ),
            "/d" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><script>
                let cProxy = null;
                let dMeta = '';
                window.addEventListener('message', e => {
                    if (e.data === 'ping-c') {
                        const b = top.frames['b'];
                        const c = b.frames[0];
                        cProxy = c;
                        dMeta = [b.length === 1, c === b.frames['c'], c.parent === b].join('|');
                        c.postMessage('ping-from-d', '*');
                    } else if (e.data === 'pong-from-c-to-d') {
                        top.postMessage({ dReport: dMeta + '|' + (e.source === cProxy) }, '*');
                    }
                });
                top.postMessage('d-ready', '*');
                </script>"#,
            ),
            "/favicon.ico" => response("204 No Content", "", ""),
            other => panic!("unexpected path: {other}"),
        }
    });

    let mut page = Page::open_nowait(&format!("{base}/"));
    page.wait_until(
        "Boolean(window.__topPong && window.__aReport && window.__dReport && window.__bHashes.length === 2 && window.__bReplaced) ? 'done' : JSON.stringify({topPong: window.__topPong, a: window.__aReport, d: window.__dReport, h: window.__bHashes, rep: window.__bReplaced})",
        "done",
        Duration::from_secs(10),
    );
    assert_eq!(page.eval("window.__topPong"), "true");
    assert_eq!(page.eval("window.__aReport"), "true|true|true|true|true");
    assert_eq!(page.eval("window.__dReport"), "true|true|true|true");
    // `#frag1` pushed (+1), `#frag2` replaced (+1 unchanged), JS state survived both!
    assert_eq!(
        page.eval("window.__bHashes.join(',')"),
        "#frag1|yes|1|1,#frag2|yes|1|1"
    );
    // Cross-document `location.replace('/b-replaced')` replaced the current history entry (length stays 2)!
    assert_eq!(page.eval("window.__bReplaced"), "/b-replaced|2");
    srv.join().unwrap();
    other_srv.join().unwrap();
}
