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
use ferrum_platform::{PlatformWindow, WindowConfig};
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
        parse_html("<!doctype html><body><iframe id='f'></iframe></body>"),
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

        // 1. Validation errors: duplicate transfer, non-transferable, port in message without transfer,
        //    non-iterable 3rd arg, self/peer transfer on MessagePort.
        const badCh = new MessageChannel();
        const tryErr = fn => { try { fn(); return 'ok'; } catch (e) { return e.name; } };
        log.push(tryErr(() => cw.postMessage('x', '*', [badCh.port1, badCh.port1])));
        log.push(tryErr(() => cw.postMessage('x', '*', [{}])));
        log.push(tryErr(() => cw.postMessage(badCh.port1, '*')));
        log.push(tryErr(() => cw.postMessage('x', '*', 123)));
        log.push(tryErr(() => badCh.port1.postMessage('self', [badCh.port1])));
        log.push(tryErr(() => badCh.port1.postMessage('peer', [badCh.port2])));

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

        log.join('|');
        "#,
    );
    assert_eq!(
        res,
        "DataCloneError|DataCloneError|DataCloneError|TypeError|DataCloneError|DataCloneError|true|DataCloneError|0|DataCloneError"
    );

    for _ in 0..8 {
        rt.tick_timers_and_raf();
    }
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
                window.__preLoadCheck = '';
                window.__sameIdentityAfterLoad = false;
                const f = document.getElementById('f');
                f.onload = () => {
                    window.__iframeLoadFired = true;
                    window.__sameIdentityAfterLoad = (f.contentDocument === window.__savedDoc);
                };
                window.addEventListener('message', e => {
                    if (e.data === 'fox') {
                        const doc = f.contentDocument;
                        window.__savedDoc = doc;
                        const sub = doc ? doc.implementation.createHTMLDocument('moved') : null;
                        window.__preLoadCheck = [
                            !window.__iframeLoadFired,
                            doc !== null,
                            doc ? doc.getElementById('probe').textContent : 'missing',
                            sub ? sub.title : 'no-sub'
                        ].join('|');
                    }
                });
                </script></body>"#,
            ),
            "/child" => response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><body><div id="probe">committed-early</div>
                <script>parent.postMessage('fox', '*');</script>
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
    page.wait_until("window.__preLoadCheck", "true|true|committed-early|moved", Duration::from_secs(5));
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

    // Navigating the same iframe cross-origin must clear contentDocument & enforce SecurityError.
    page.eval(&format!("document.getElementById('f').src = '{cross_origin}/x';"));
    page.tick();
    assert_eq!(
        page.eval("(() => { const f = document.getElementById('f'); try { void f.contentWindow.document; return 'leaked'; } catch (e) { return (f.contentDocument === null) + ':' + e.name; } })()"),
        "true:SecurityError"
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
                    document.write('<script>window.__writeSeq.push("inline1");<\/script><script src="/written.js"><\/script>');
                    document.writeln('<script>window.__writeSeq.push("inline2");<\/script>');
                </script>
                <script src="/missing-404.js"></script>
                <script src="https://blocked.invalid/csp.js"></script>
                <form id="fm">
                    <input id="inp" name="user" value="ferrum"
                           onclick="window.__inpScope = value + '|' + id + '|' + elements.length + '|' + getElementById('inp').name">
                    <button type="button" id="btn"
                            onclick="window.__btnScope = user.value + '|' + globalVal">go</button>
                </form>
                <div id="plain" title="div-tip" onclick="window.__divScope = globalVal + '|' + title + '|' + body.tagName">box</div>
                </body>"#,
            ),
            "/written.js" => response(
                "200 OK",
                "Content-Type: application/javascript\r\n",
                "window.__writeSeq.push('ext-written');",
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
        "inline1,inline2,ext-written"
    );
    assert_eq!(page.eval("window.__bodyScope"), "ScopeTitle:from-win");

    page.eval("document.getElementById('inp').click(); document.getElementById('btn').click(); document.getElementById('plain').click();");
    assert_eq!(page.eval("window.__inpScope"), "ferrum|inp|2|user");
    assert_eq!(page.eval("window.__btnScope"), "ferrum|from-win");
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
