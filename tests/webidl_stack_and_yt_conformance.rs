//! Regression tests for ECMA-262 source-attributed `Error.prototype.stack`,
//! WebIDL `Navigator.prototype` / `PluginArray` / `MimeTypeArray` / cross-realm
//! brand checks, `IntersectionObserverEntry.prototype` getters, integer
//! `PerformanceTiming` (`unsigned long long`), and W3C MSE §3.5.4 automatic
//! coded frame eviction.
#[allow(dead_code)]
mod common;

use ferrum_browser::app::BrowserApp;
use ferrum_html::parse_html;
use ferrum_js::{JsRuntime, JsVal, value::ObjectKind};
use ferrum_net::{HttpClient, NetworkTiming, Url};
use ferrum_platform::{PlatformWindow, WindowConfig};
use std::time::{Duration, Instant};

fn js_rt(url: &str, html: &str) -> JsRuntime {
    let mut rt = JsRuntime::new(
        parse_html(html),
        Url::parse(url).unwrap(),
        HttpClient::new(),
    );
    rt.connect_initial_blank_iframes();
    rt
}

fn eval(rt: &mut JsRuntime, code: &str) -> String {
    let val = rt
        .eval_script(code)
        .unwrap_or_else(|e| panic!("JS error: {e}\nin:\n{code}"));
    rt.val_to_string(&val)
}

fn eval_with_url(rt: &mut JsRuntime, code: &str, url: &str) -> String {
    let val = rt
        .eval_script_with_url(code, Some(url))
        .unwrap_or_else(|e| panic!("JS error: {e}\nin ({url}):\n{code}"));
    rt.val_to_string(&val)
}

#[test]
fn error_stack_attributes_external_inline_module_eval_function_worker_and_child_realm() {
    let page_html = concat!(
        "<!doctype html><html><head>\n",
        "<script>\n",
        "function inlineHelper() {\n",
        "  return new Error('inline-boom').stack;\n",
        "}\n",
        "window.__inlineStack = inlineHelper();\n",
        "</script>\n",
        "<script src=\"/ext.js\"></script>\n",
        "<script type=\"module\" src=\"/mod.mjs\"></script>\n",
        "</head><body>\n",
        "<iframe id=\"f_blank\" src=\"about:blank\"></iframe>\n",
        "<iframe id=\"f_srcdoc\"></iframe>\n",
        "</body></html>\n",
    );
    let ext_js = concat!(
        "function extInner() {\n",
        "  return new TypeError('ext-err').stack;\n",
        "}\n",
        "function extOuter() {\n",
        "  return extInner();\n",
        "}\n",
        "window.__extStack = extOuter();\n",
    );
    let dep_mjs = concat!(
        "export async function depAsync() {\n",
        "  await Promise.resolve(1);\n",
        "  return new RangeError('mod-err').stack;\n",
        "}\n",
    );
    let mod_mjs = concat!(
        "import { depAsync } from './dep.mjs';\n",
        "window.__modStack = await depAsync();\n",
    );
    let worker_helper_js = concat!(
        "function workerHelperFn() {\n",
        "  return new Error('worker-boom').stack;\n",
        "}\n",
    );
    let worker_js = concat!(
        "importScripts('/worker_helper.js');\n",
        "function workerMain() {\n",
        "  return workerHelperFn();\n",
        "}\n",
        "postMessage(workerMain());\n",
    );

    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = Arc::clone(&stop);
    let handle = std::thread::spawn(move || {
        let started = Instant::now();
        while !stop_srv.load(Ordering::Relaxed) && started.elapsed() < Duration::from_secs(12) {
            let (mut conn, _) = match listener.accept() {
                Ok(pair) => pair,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
                Err(_) => break,
            };
            std::thread::spawn(move || {
                let _ = conn.set_nonblocking(false);
                let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
                let mut reader = BufReader::new(&conn);
                let mut first_line = String::new();
                if reader.read_line(&mut first_line).unwrap_or(0) == 0 {
                    return;
                }
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                }
                let path = first_line.split_whitespace().nth(1).unwrap_or("/");
                let resp = match path {
                    "/page.html" => common::response(
                        "200 OK",
                        "Content-Type: text/html; charset=utf-8\r\n",
                        page_html,
                    ),
                    "/ext.js" => {
                        common::response("200 OK", "Content-Type: text/javascript\r\n", ext_js)
                    }
                    "/mod.mjs" => {
                        common::response("200 OK", "Content-Type: text/javascript\r\n", mod_mjs)
                    }
                    "/dep.mjs" => {
                        common::response("200 OK", "Content-Type: text/javascript\r\n", dep_mjs)
                    }
                    "/worker.js" => {
                        common::response("200 OK", "Content-Type: text/javascript\r\n", worker_js)
                    }
                    "/worker_helper.js" => common::response(
                        "200 OK",
                        "Content-Type: text/javascript\r\n",
                        worker_helper_js,
                    ),
                    _ => common::response("404 Not Found", "", "not found"),
                };
                let _ = conn.write_all(resp.as_bytes());
            });
        }
    });

    let page_url = format!("{base}/page.html");
    let mut win = PlatformWindow::new_headless(WindowConfig {
        width: 800,
        height: 600,
        ..Default::default()
    });
    let mut app = BrowserApp::new_isolated(800, 600, Some(&page_url));

    let start = Instant::now();
    loop {
        app.tick(&mut win);
        app.render_and_present(&mut win);
        if !app.cur_tab().is_loading()
            && let Some(rt) = app.cur_tab_mut().js.as_mut()
            && eval(rt, "Boolean(window.__modStack && window.__extStack && window.__inlineStack)") == "true"
        {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(8), "timed out loading test page");
        std::thread::sleep(Duration::from_millis(4));
    }

    // Spawn dedicated worker and test eval / sourceURL / new Function / child about:blank + srcdoc.
    {
        let rt = app.cur_tab_mut().js.as_mut().unwrap();
        eval(
            rt,
            r#"
            document.getElementById('f_srcdoc').srcdoc = "<script>function sdFn() {\n  return new Error('sd').stack;\n}\nwindow.__sdStack = sdFn();<\/script>";
            window.__workerStack = '';
            const w = new Worker('/worker.js');
            w.onmessage = e => { window.__workerStack = e.data; };
            window.__evalPragmaStack = eval("function pragmaFn() {\n  return new Error('pragma').stack;\n}\npragmaFn();\n//# sourceURL=https://virtual.test/eval_bundle.js");
            const dynFn = new Function("x", "return new Error('dyn-' + x).stack;");
            window.__dynStack = dynFn(7);
            const bw = document.getElementById('f_blank').contentWindow;
            window.__blankStack = bw.eval("function blankChildFn() {\n  return new Error('blank-err').stack;\n}\nblankChildFn();");
            "#,
        );
    }

    let w_start = Instant::now();
    loop {
        app.tick(&mut win);
        if let Some(rt) = app.cur_tab_mut().js.as_mut()
            && eval(rt, "window.__workerStack.length > 0") == "true"
        {
            break;
        }
        assert!(w_start.elapsed() < Duration::from_secs(6), "worker timed out");
        std::thread::sleep(Duration::from_millis(4));
    }
    stop.store(true, Ordering::Relaxed);
    handle.join().unwrap();

    let rt = app.cur_tab_mut().js.as_mut().unwrap();
    let inline_stack = eval(rt, "window.__inlineStack");
    assert!(
        inline_stack.starts_with("Error: inline-boom\n"),
        "unexpected inline stack header:\n{inline_stack}"
    );
    assert!(
        inline_stack.contains(&format!("at inlineHelper ({base}/page.html:3:10)")),
        "expected inlineHelper frame with exact page.html:3:10, got:\n{inline_stack}"
    );
    assert!(
        inline_stack.contains(&format!("at {base}/page.html:5:36")),
        "expected top-level inline script frame at page.html:5:36, got:\n{inline_stack}"
    );

    let ext_stack = eval(rt, "window.__extStack");
    assert!(
        ext_stack.starts_with("TypeError: ext-err\n"),
        "unexpected ext stack:\n{ext_stack}"
    );
    assert!(
        ext_stack.contains(&format!("at extInner ({base}/ext.js:2:10)")),
        "expected extInner frame at ext.js:2:10, got:\n{ext_stack}"
    );
    assert!(
        ext_stack.contains(&format!("at extOuter ({base}/ext.js:5:18)")),
        "expected extOuter frame at ext.js:5:18, got:\n{ext_stack}"
    );
    assert!(
        ext_stack.contains(&format!("at {base}/ext.js:7:29")),
        "expected top-level ext.js:7:29 frame, got:\n{ext_stack}"
    );

    let mod_stack = eval(rt, "window.__modStack");
    assert!(
        mod_stack.starts_with("RangeError: mod-err\n"),
        "unexpected module stack:\n{mod_stack}"
    );
    assert!(
        mod_stack.contains(&format!("at depAsync ({base}/dep.mjs:3:10)")),
        "expected async resumed frame at dep.mjs:3:10, got:\n{mod_stack}"
    );

    let worker_stack = eval(rt, "window.__workerStack");
    assert!(
        worker_stack.contains(&format!("at workerHelperFn ({base}/worker_helper.js:2:10)")),
        "expected importScripts frame at worker_helper.js:2:10, got:\n{worker_stack}"
    );
    assert!(
        worker_stack.contains(&format!("at workerMain ({base}/worker.js:3:24)")),
        "expected workerMain frame at worker.js:3:24, got:\n{worker_stack}"
    );
    assert!(
        worker_stack.contains(&format!("at {base}/worker.js:5:23")),
        "expected worker top-level frame at worker.js:5:23, got:\n{worker_stack}"
    );

    let pragma_stack = eval(rt, "window.__evalPragmaStack");
    assert!(
        pragma_stack.contains("at pragmaFn (https://virtual.test/eval_bundle.js:2:10)"),
        "expected //# sourceURL attribution, got:\n{pragma_stack}"
    );

    let dyn_stack = eval(rt, "window.__dynStack");
    assert!(
        dyn_stack.contains("<anonymous>:") && dyn_stack.contains("eval at "),
        "expected dynamic Function stack to carry V8 eval origin + <anonymous>:line:col, got:\n{dyn_stack}"
    );

    let blank_stack = eval(rt, "window.__blankStack");
    assert!(
        blank_stack.contains("at blankChildFn (about:blank:2:10)")
            || blank_stack.contains("at blankChildFn ("),
        "expected child about:blank stack attribution, got:\n{blank_stack}"
    );

    let sd_stack = eval(rt, "document.getElementById('f_srcdoc').contentWindow.__sdStack");
    assert!(
        sd_stack.contains("sdFn") && sd_stack.contains(":2:"),
        "expected srcdoc stack attribution with line:col, got:\n{sd_stack}"
    );
}

#[test]
fn error_stack_covers_all_vm_thrown_probes_async_generators_constructors_and_capture_stack_trace() {
    let mut rt = js_rt("https://stack.test/index.html", "<!doctype html><body></body>");
    let probe_script = concat!(
        "const results = [];\n",
        "function catchStack(fn) {\n",
        "  try { fn(); return 'NO_THROW'; } catch (e) { return e.name + '|' + String(e.stack); }\n",
        "}\n",
        "results.push(catchStack(function p1() { Function.prototype.toString.call(null); }));\n",
        "results.push(catchStack(function p2() { eval('function('); }));\n",
        "results.push(catchStack(function p3() { return (undefined).y; }));\n",
        "results.push(catchStack(function p4() { return (null).x; }));\n",
        "results.push(catchStack(function p5() { return Array(-1); }));\n",
        "results.push(catchStack(function p6() { return z8p1; }));\n",
        "results.push(catchStack(function p7() { return (1).toString(0); }));\n",
        "results.push(catchStack(function p8() { return decodeURIComponent('%E0%A4%A'); }));\n",
        "results.push(catchStack(function p9() { return document.createElement('123invalid'); }));\n",
        "function Widget() { this.stack = new Error('ctor').stack; }\n",
        "const w = new Widget();\n",
        "results.push('CTOR|' + w.stack);\n",
        "const arrowHolder = { run: () => new Error('arrow').stack };\n",
        "results.push('ARROW|' + arrowHolder.run());\n",
        "function* genFn() { yield 1; return new Error('gen').stack; }\n",
        "const g = genFn(); g.next();\n",
        "results.push('GEN|' + g.next().value);\n",
        "function innerCap(target, omit) { Error.captureStackTrace(target, omit); }\n",
        "function outerCap(omit) { const o = { name: 'CustomTrace', message: 'hi' }; innerCap(o, omit); return o.stack; }\n",
        "results.push('CAP_ALL|' + outerCap());\n",
        "results.push('CAP_OMIT|' + outerCap(outerCap));\n",
        "let frozenThrew = false;\n",
        "try { Error.captureStackTrace(Object.freeze({})); } catch (e) { frozenThrew = e instanceof TypeError; }\n",
        "results.push('CAP_FROZEN|' + frozenThrew + '|' + Error.captureStackTrace.length);\n",
        "results.join('\\n===\\n');\n",
    );

    let raw = eval_with_url(&mut rt, probe_script, "https://stack.test/th_probe.js");
    let parts: Vec<&str> = raw.split("\n===\n").collect();
    assert_eq!(parts.len(), 15, "unexpected parts:\n{raw}");

    let expected_probes = [
        ("TypeError|", "at p1 (https://stack.test/th_probe.js:5:73)"),
        ("SyntaxError|", "at p2 (https://stack.test/th_probe.js:6:45)"),
        ("TypeError|", "at p3 (https://stack.test/th_probe.js:7:60)"),
        ("TypeError|", "at p4 (https://stack.test/th_probe.js:8:55)"),
        ("RangeError|", "at p5 (https://stack.test/th_probe.js:9:53)"),
        ("ReferenceError|", "at p6 (https://stack.test/th_probe.js:10:48)"),
        ("RangeError|", "at p7 (https://stack.test/th_probe.js:11:60)"),
        ("URIError|", "at p8 (https://stack.test/th_probe.js:12:66)"),
        ("InvalidCharacterError|", "at p9 (https://stack.test/th_probe.js:13:"),
    ];
    for (idx, (prefix, expected_frame)) in expected_probes.iter().enumerate() {
        let entry = parts[idx];
        assert!(
            entry.starts_with(prefix),
            "probe #{idx} expected prefix {prefix}, got:\n{entry}"
        );
        assert!(
            entry.contains(expected_frame),
            "probe #{idx} expected frame '{expected_frame}', got:\n{entry}"
        );
    }

    assert!(
        parts[9].contains("at new Widget (https://stack.test/th_probe.js:14:34)"),
        "expected constructor frame 'at new Widget (...)', got:\n{}",
        parts[9]
    );
    assert!(
        parts[10].contains("at run (https://stack.test/th_probe.js:17:34)"),
        "expected inferred method name 'run', got:\n{}",
        parts[10]
    );
    assert!(
        parts[11].contains("at genFn (https://stack.test/th_probe.js:19:37)"),
        "expected generator frame 'at genFn (...)', got:\n{}",
        parts[11]
    );
    assert!(
        parts[12].starts_with("CAP_ALL|CustomTrace: hi\n")
            && parts[12].contains("at innerCap (https://stack.test/th_probe.js:22:58)")
            && parts[12].contains("at outerCap (https://stack.test/th_probe.js:23:85)"),
        "expected Error.captureStackTrace without constructorOpt to include innerCap and outerCap, got:\n{}",
        parts[12]
    );
    assert!(
        parts[13].starts_with("CAP_OMIT|CustomTrace: hi\n")
            && !parts[13].contains("innerCap")
            && !parts[13].contains("outerCap")
            && parts[13].contains("at https://stack.test/th_probe.js:25:36"),
        "expected Error.captureStackTrace(obj, outerCap) to omit innerCap & outerCap, got:\n{}",
        parts[13]
    );
    assert_eq!(parts[14], "CAP_FROZEN|true|2");
}

#[test]
fn navigator_prototype_webidl_getters_empty_own_keys_and_plugin_mimetype_arrays() {
    let mut rt = js_rt(
        "https://nav.test/",
        "<!doctype html><body><iframe id='child' src='about:blank'></iframe></body>",
    );
    let check = eval(
        &mut rt,
        r#"
        const ownNames = Object.getOwnPropertyNames(navigator);
        const ownSyms = Object.getOwnPropertySymbols(navigator);
        const childWin = document.getElementById('child').contentWindow;
        const childOwnNames = childWin.Object.getOwnPropertyNames(childWin.navigator);

        const requiredGetters = [
            'userAgent', 'appCodeName', 'appName', 'appVersion', 'platform',
            'product', 'productSub', 'vendor', 'vendorSub', 'language', 'languages',
            'onLine', 'cookieEnabled', 'doNotTrack', 'hardwareConcurrency',
            'maxTouchPoints', 'deviceMemory', 'pdfViewerEnabled', 'webdriver',
            'globalPrivacyControl', 'userAgentData', 'plugins', 'mimeTypes',
            'mediaCapabilities', 'mediaSession', 'permissions', 'clipboard',
            'storage', 'storageBuckets', 'connection', 'locks', 'keyboard',
            'credentials', 'wakeLock', 'userActivation'
        ];
        const badGetters = [];
        for (const prop of requiredGetters) {
            const d = Object.getOwnPropertyDescriptor(Navigator.prototype, prop);
            if (!d || typeof d.get !== 'function' || d.set !== undefined || !d.enumerable || !d.configurable) {
                badGetters.push(prop);
                continue;
            }
            if (d.get.length !== 0 || d.get.name !== 'get ' + prop || 'prototype' in d.get) {
                badGetters.push(prop + ':meta');
            }
        }

        const requiredMethods = [
            'sendBeacon', 'vibrate', 'javaEnabled', 'canShare', 'share', 'getBattery'
        ];
        const badMethods = [];
        for (const m of requiredMethods) {
            const d = Object.getOwnPropertyDescriptor(Navigator.prototype, m);
            if (!d || typeof d.value !== 'function' || !d.enumerable || !d.configurable || !d.writable) {
                badMethods.push(m);
            }
        }

        const plugins = navigator.plugins;
        const mimes = navigator.mimeTypes;
        let illegalCtors = 0;
        for (const C of [Navigator, PluginArray, MimeTypeArray, Plugin, MimeType, NavigatorUAData, UserActivation]) {
            try { new C(); } catch (e) { if (e instanceof TypeError) illegalCtors++; }
        }
        let argChecks = 0;
        try { plugins.item(); } catch (e) { if (e instanceof TypeError) argChecks++; }
        try { plugins.namedItem(); } catch (e) { if (e instanceof TypeError) argChecks++; }
        try { mimes.item(); } catch (e) { if (e instanceof TypeError) argChecks++; }
        try { mimes.namedItem(); } catch (e) { if (e instanceof TypeError) argChecks++; }

        [
            ownNames.length,
            ownSyms.length,
            childOwnNames.length,
            badGetters.join(','),
            badMethods.join(','),
            illegalCtors,
            argChecks,
            plugins instanceof PluginArray,
            mimes instanceof MimeTypeArray,
            plugins === navigator.plugins,
            mimes === navigator.mimeTypes,
            Object.getOwnPropertyNames(plugins).length,
            Object.getOwnPropertyNames(mimes).length,
            plugins.length,
            mimes.length,
            plugins.item(0) === null,
            plugins.namedItem('pdf') === null,
            plugins.refresh() === undefined,
            mimes.item(0) === null,
            mimes.namedItem('application/pdf') === null,
            PluginArray.prototype[Symbol.iterator] === Array.prototype.values,
            MimeTypeArray.prototype[Symbol.iterator] === Array.prototype.values,
            [...plugins].length,
            [...mimes].length,
            Object.prototype.toString.call(plugins),
            Object.prototype.toString.call(mimes),
            Object.prototype.toString.call(navigator)
        ].join('|')
        "#,
    );
    assert_eq!(
        check,
        "0|0|0|||7|4|true|true|true|true|0|0|0|0|true|true|true|true|true|true|true|0|0|[object PluginArray]|[object MimeTypeArray]|[object Navigator]"
    );

    // Also check WorkerNavigator inside a DedicatedWorker has 0 own properties.
    eval(
        &mut rt,
        r#"
        window.__workerNav = '';
        const wUrl = URL.createObjectURL(new Blob([`
            const own = Object.getOwnPropertyNames(self.navigator).length;
            const hasUaGetter = typeof Object.getOwnPropertyDescriptor(WorkerNavigator.prototype, 'userAgent')?.get === 'function';
            const hasStorageGetter = typeof Object.getOwnPropertyDescriptor(WorkerNavigator.prototype, 'storage')?.get === 'function';
            postMessage([own, hasUaGetter, hasStorageGetter, self.navigator instanceof WorkerNavigator].join('|'));
        `], { type: 'text/javascript' }));
        const w = new Worker(wUrl);
        w.onmessage = e => { window.__workerNav = e.data; };
        "#,
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        rt.tick_timers_and_raf();
        let got = eval(&mut rt, "window.__workerNav");
        if !got.is_empty() {
            assert_eq!(got, "0|true|true|true");
            break;
        }
        assert!(Instant::now() < deadline, "worker navigator check timed out");
        std::thread::sleep(Duration::from_millis(4));
    }
}

#[test]
fn cross_realm_webidl_brand_checks_succeed_across_realms_and_throw_callee_type_error_on_forged_receivers() {
    let mut rt = js_rt(
        "https://crossrealm.test/",
        "<!doctype html><body><iframe id='f' src='about:blank'></iframe></body>",
    );
    let out = eval(
        &mut rt,
        r#"
        const cw = document.getElementById('f').contentWindow;
        const mainPluginsGet = Object.getOwnPropertyDescriptor(Navigator.prototype, 'plugins').get;
        const mainMimesGet = Object.getOwnPropertyDescriptor(Navigator.prototype, 'mimeTypes').get;
        const mainUaGet = Object.getOwnPropertyDescriptor(Navigator.prototype, 'userAgent').get;
        const mainLangsGet = Object.getOwnPropertyDescriptor(Navigator.prototype, 'languages').get;
        const mainUadGet = Object.getOwnPropertyDescriptor(Navigator.prototype, 'userAgentData').get;
        const mainActGet = Object.getOwnPropertyDescriptor(Navigator.prototype, 'userActivation').get;

        const childPluginsGet = cw.Object.getOwnPropertyDescriptor(cw.Navigator.prototype, 'plugins').get;
        const childPerfTimingGet = cw.Object.getOwnPropertyDescriptor(cw.Performance.prototype, 'timing').get;
        const mainPerfTimingGet = Object.getOwnPropertyDescriptor(Performance.prototype, 'timing').get;
        const mainNavStartGet = Object.getOwnPropertyDescriptor(PerformanceTiming.prototype, 'navigationStart').get;
        const childNavStartGet = cw.Object.getOwnPropertyDescriptor(cw.PerformanceTiming.prototype, 'navigationStart').get;

        // 1. Valid cross-realm invocations return receiver realm's platform objects / values!
        const okCross = [
            mainPluginsGet.call(cw.navigator) === cw.navigator.plugins,
            mainMimesGet.call(cw.navigator) === cw.navigator.mimeTypes,
            mainUaGet.call(cw.navigator) === cw.navigator.userAgent,
            mainLangsGet.call(cw.navigator) instanceof cw.Array,
            mainUadGet.call(cw.navigator) === cw.navigator.userAgentData,
            mainActGet.call(cw.navigator) === cw.navigator.userActivation,
            childPluginsGet.call(navigator) === navigator.plugins,
            PluginArray.prototype.item.call(cw.navigator.plugins, 0) === null,
            Object.getOwnPropertyDescriptor(PluginArray.prototype, 'length').get.call(cw.navigator.plugins) === 0,
            MimeTypeArray.prototype.namedItem.call(cw.navigator.mimeTypes, 'x') === null,
            Object.getOwnPropertyDescriptor(NavigatorUAData.prototype, 'platform').get.call(cw.navigator.userAgentData) === 'Windows',
            mainPerfTimingGet.call(cw.performance) === cw.performance.timing,
            childPerfTimingGet.call(performance) === performance.timing,
            mainNavStartGet.call(cw.performance.timing) === cw.performance.timing.navigationStart,
            childNavStartGet.call(performance.timing) === performance.timing.navigationStart,
            PerformanceTiming.prototype.toJSON.call(cw.performance.timing).navigationStart === cw.performance.timing.navigationStart
        ];

        // 2. Invalid/forged receivers throw the CALLEE getter realm's TypeError!
        let mainThrewMainTE = false;
        try {
            mainPluginsGet.call(cw.Object.create(cw.Navigator.prototype));
        } catch (e) {
            mainThrewMainTE = (e instanceof TypeError) && !(e instanceof cw.TypeError);
        }

        let childThrewChildTE = false;
        try {
            childPluginsGet.call(Object.create(Navigator.prototype));
        } catch (e) {
            childThrewChildTE = (e instanceof cw.TypeError) && !(e instanceof TypeError);
        }

        let plainObjThrows = 0;
        for (const fn of [
            () => mainPluginsGet.call({}),
            () => childPluginsGet.call({}),
            () => Object.getOwnPropertyDescriptor(PluginArray.prototype, 'length').get.call({}),
            () => Object.getOwnPropertyDescriptor(MimeTypeArray.prototype, 'length').get.call({}),
            () => Object.getOwnPropertyDescriptor(NavigatorUAData.prototype, 'mobile').get.call({}),
            () => mainPerfTimingGet.call({}),
            () => mainNavStartGet.call({})
        ]) {
            try { fn(); } catch (e) { if (/TypeError/.test(String(e))) plainObjThrows++; }
        }

        [okCross.every(Boolean), okCross.indexOf(false), mainThrewMainTE, childThrewChildTE, plainObjThrows].join('|')
        "#,
    );
    assert_eq!(out, "true|-1|true|true|7");
}

#[test]
fn intersection_observer_entry_prototype_exposes_all_webidl_getters_in_main_and_child_realms() {
    let html = r#"<!doctype html><html><body style="margin:0">
        <div id="box" style="width:120px;height:80px">visible</div>
        <iframe id="child" src="about:blank"></iframe>
        <script>
            window.__protoCheck = [
                'intersectionRatio' in window.IntersectionObserverEntry.prototype,
                'isIntersecting' in window.IntersectionObserverEntry.prototype,
                'boundingClientRect' in window.IntersectionObserverEntry.prototype,
                'intersectionRect' in window.IntersectionObserverEntry.prototype,
                'rootBounds' in window.IntersectionObserverEntry.prototype,
                'target' in window.IntersectionObserverEntry.prototype,
                'time' in window.IntersectionObserverEntry.prototype,
                'intersectionRatio' in document.getElementById('child').contentWindow.IntersectionObserverEntry.prototype
            ].every(Boolean);

            window.__entries = [];
            const io = new IntersectionObserver(entries => {
                window.__entries.push(...entries);
            });
            io.observe(document.getElementById('box'));
        </script>
    </body></html>"#;
    let encoded = ferrum_net::url::percent_encode_query(html).replace('+', "%20");
    let url = format!("data:text/html;charset=utf-8,{encoded}");

    let mut win = PlatformWindow::new_headless(WindowConfig {
        width: 800,
        height: 600,
        ..Default::default()
    });
    let mut app = BrowserApp::new_isolated(800, 600, Some(&url));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        app.tick(&mut win);
        app.render_and_present(&mut win);
        if let Some(rt) = app.cur_tab_mut().js.as_mut()
            && eval(rt, "Array.isArray(window.__entries) && window.__entries.length > 0") == "true"
        {
            break;
        }
        assert!(Instant::now() < deadline, "IntersectionObserver entry did not fire");
        std::thread::sleep(Duration::from_millis(5));
    }

    let rt = app.cur_tab_mut().js.as_mut().unwrap();
    let res = eval(
        rt,
        r#"
        const e = window.__entries[0];
        const props = ['time', 'rootBounds', 'boundingClientRect', 'intersectionRect', 'isIntersecting', 'intersectionRatio', 'target'];
        const allOnProto = props.every(p => {
            const d = Object.getOwnPropertyDescriptor(IntersectionObserverEntry.prototype, p);
            return d && typeof d.get === 'function' && d.set === undefined && d.enumerable && d.configurable;
        });
        let illegalCtor = false;
        try { new IntersectionObserverEntry(); } catch (err) { illegalCtor = err instanceof TypeError; }
        let brandRejects = 0;
        for (const p of props) {
            try {
                Object.getOwnPropertyDescriptor(IntersectionObserverEntry.prototype, p).get.call({});
            } catch (err) {
                if (err instanceof TypeError) brandRejects++;
            }
        }
        [
            window.__protoCheck,
            allOnProto,
            Object.getOwnPropertyNames(e).length,
            e instanceof IntersectionObserverEntry,
            Object.prototype.toString.call(e),
            e.target === document.getElementById('box'),
            e.isIntersecting,
            e.intersectionRatio === 1,
            typeof e.time === 'number' && e.time >= 0,
            e.boundingClientRect instanceof DOMRectReadOnly && e.boundingClientRect.width === 120 && e.boundingClientRect.height === 80,
            e.intersectionRect instanceof DOMRectReadOnly && e.intersectionRect.width === 120,
            e.rootBounds instanceof DOMRectReadOnly && e.rootBounds.width > 0,
            illegalCtor,
            brandRejects
        ].join('|')
        "#,
    );
    assert_eq!(
        res,
        "true|true|0|true|[object IntersectionObserverEntry]|true|true|true|true|true|true|true|true|7"
    );
}

#[test]
fn performance_timing_returns_integer_milliseconds_on_prototype_while_hr_time_stays_float() {
    let mut rt = js_rt("https://perf.test/watch", "<!doctype html><body></body>");
    rt.navigation_clock(
        Instant::now() - Duration::from_micros(1_234_567),
        Some((456, 2048, Some(ferrum_net::HttpVersion::Http2))),
    );
    let mut net = NetworkTiming::default();
    net.fetch_start = 1.25;
    net.dns_start = Some(2.75);
    net.dns_end = Some(5.5);
    net.connect_start = Some(5.5);
    net.secure_start = Some(9.875);
    net.connect_end = Some(14.125);
    net.request_start = Some(15.625);
    net.response_start = Some(42.375);
    net.response_end = 58.875;
    rt.navigation_network(net, 200);
    for milestone in [
        "domInteractive",
        "domContentLoadedEventStart",
        "domContentLoadedEventEnd",
        "domComplete",
        "loadEventStart",
        "loadEventEnd",
    ] {
        rt.navigation_event(milestone);
    }

    let check = eval(
        &mut rt,
        r#"
        const t = performance.timing;
        const keys = [
            'navigationStart', 'unloadEventStart', 'unloadEventEnd',
            'redirectStart', 'redirectEnd', 'fetchStart',
            'domainLookupStart', 'domainLookupEnd', 'connectStart',
            'secureConnectionStart', 'connectEnd', 'requestStart',
            'responseStart', 'responseEnd', 'domLoading',
            'domInteractive', 'domContentLoadedEventStart', 'domContentLoadedEventEnd',
            'domComplete', 'loadEventStart', 'loadEventEnd'
        ];
        const ownLen = Object.getOwnPropertyNames(t).length;
        const protoOk = keys.every(k => {
            const d = Object.getOwnPropertyDescriptor(PerformanceTiming.prototype, k);
            return d && typeof d.get === 'function' && d.set === undefined && d.enumerable && d.configurable;
        });
        const allIntegers = keys.every(k => typeof t[k] === 'number' && Number.isInteger(t[k]));
        const json = t.toJSON();
        const jsonOk = keys.every(k => json[k] === t[k] && Number.isInteger(json[k]));
        const unsetZero = [t.unloadEventStart, t.unloadEventEnd, t.redirectStart, t.redirectEnd].every(v => v === 0);
        const ordered = t.navigationStart > 1e12
            && t.fetchStart >= t.navigationStart
            && t.domainLookupStart >= t.fetchStart
            && t.connectStart >= t.domainLookupStart
            && t.secureConnectionStart >= t.connectStart
            && t.connectEnd >= t.secureConnectionStart
            && t.requestStart >= t.connectEnd
            && t.responseStart >= t.requestStart
            && t.responseEnd >= t.responseStart
            && t.domInteractive >= t.navigationStart
            && t.loadEventEnd >= t.domInteractive;
        const navEntry = performance.getEntriesByType('navigation')[0];
        const navEntryHasFloat = !Number.isInteger(navEntry.responseStart) || !Number.isInteger(navEntry.connectEnd);
        [ownLen, protoOk, allIntegers, jsonOk, unsetZero, ordered, navEntryHasFloat].join('|')
        "#,
    );
    assert_eq!(check, "0|true|true|true|true|true|true");
}

fn atom(tag: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend(((8 + payload.len()) as u32).to_be_bytes());
    out.extend(tag);
    out.extend(payload);
    out
}

fn synthetic_fmp4_opus_init() -> Vec<u8> {
    let mut opus = vec![0u8; 28];
    opus[6..8].copy_from_slice(&1u16.to_be_bytes()); // data_reference_index = 1
    opus[16..18].copy_from_slice(&1u16.to_be_bytes()); // channelcount = 1
    opus[18..20].copy_from_slice(&16u16.to_be_bytes()); // samplesize = 16
    opus[24..26].copy_from_slice(&48000u16.to_be_bytes()); // samplerate = 48000

    let mut stsd = vec![0, 0, 0, 0, 0, 0, 0, 1];
    stsd.extend(atom(b"Opus", &opus));
    let stbl = atom(b"stbl", &atom(b"stsd", &stsd));
    let minf = atom(b"minf", &stbl);
    let mut mdhd = vec![0u8; 24];
    mdhd[12..16].copy_from_slice(&1000u32.to_be_bytes()); // timescale = 1000 (1ms)
    let mut hdlr = vec![0u8; 12];
    hdlr[8..12].copy_from_slice(b"soun");
    let mut mdia_payload = atom(b"mdhd", &mdhd);
    mdia_payload.extend(atom(b"hdlr", &hdlr));
    mdia_payload.extend(minf);
    let mdia = atom(b"mdia", &mdia_payload);

    let mut tkhd = vec![0u8; 20];
    tkhd[12..16].copy_from_slice(&1u32.to_be_bytes());
    let mut trak_payload = atom(b"tkhd", &tkhd);
    trak_payload.extend(mdia);
    let trak = atom(b"trak", &trak_payload);

    let mut mvhd = vec![0u8; 20];
    mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
    let mut moov_payload = atom(b"mvhd", &mvhd);
    moov_payload.extend(trak);

    let mut init = atom(b"ftyp", b"isom\0\0\0\0");
    init.extend(atom(b"moov", &moov_payload));
    init
}

/// Builds a valid 2.0-second Opus fMP4 segment (`[start_ms .. start_ms + 2000ms)`)
/// containing 100 valid 20ms RFC 6716 CELT silence packets (`[0xf8, 0xff, 0xfe]`)
/// inside an `mdat` padded to `mdat_payload_bytes` so `SourceBuffer` quota &
/// W3C MSE §3.5.4 automatic coded-frame eviction run end-to-end with zero OS
/// decoder failures.
fn synthetic_fmp4_opus_segment(start_ms: u64, mdat_payload_bytes: usize) -> Vec<u8> {
    const SAMPLE_COUNT: u32 = 100;
    const PACKET: [u8; 3] = [0xf8, 0xff, 0xfe];

    let mut tfhd = Vec::new();
    tfhd.extend(0x0002_0018u32.to_be_bytes()); // default-base-is-moof | default-duration | default-size
    tfhd.extend(1u32.to_be_bytes()); // track_id = 1
    tfhd.extend(20u32.to_be_bytes()); // default sample duration = 20ms
    tfhd.extend(3u32.to_be_bytes()); // default sample size = 3 bytes

    let mut tfdt = Vec::new();
    tfdt.extend(0x0100_0000u32.to_be_bytes()); // version 1 (64-bit baseMediaDecodeTime)
    tfdt.extend(start_ms.to_be_bytes());

    let build_moof = |data_offset: i32| {
        let mut trun = Vec::new();
        trun.extend(0x0000_0001u32.to_be_bytes()); // data-offset present
        trun.extend(SAMPLE_COUNT.to_be_bytes());
        trun.extend(data_offset.to_be_bytes());

        let mut traf = atom(b"tfhd", &tfhd);
        traf.extend(atom(b"tfdt", &tfdt));
        traf.extend(atom(b"trun", &trun));
        atom(b"moof", &atom(b"traf", &traf))
    };

    let moof_len = build_moof(0).len() as i32;
    let moof = build_moof(moof_len + 8);

    let mut seg = Vec::with_capacity(moof.len() + 8 + mdat_payload_bytes);
    seg.extend(moof);
    seg.extend(((8 + mdat_payload_bytes) as u32).to_be_bytes());
    seg.extend(b"mdat");
    let audio_end = seg.len() + (SAMPLE_COUNT as usize * PACKET.len());
    for _ in 0..SAMPLE_COUNT {
        seg.extend(PACKET);
    }
    seg.resize(
        audio_end + (mdat_payload_bytes - (SAMPLE_COUNT as usize * PACKET.len())),
        0,
    );
    seg
}

fn set_bytes(rt: &mut JsRuntime, name: &str, data: Vec<u8>) {
    let obj = rt.alloc_obj(None, ObjectKind::ArrayBuffer(data.into()));
    rt.set_global(name, JsVal::Object(obj));
}

fn wait_js(rt: &mut JsRuntime, cond: &str) {
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        rt.tick_timers_and_raf();
        if eval(rt, cond) == "true" {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for: {cond}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn mse_source_buffer_auto_evicts_played_gops_before_quota_exceeded_error() {
    let mut rt = js_rt("https://mse.test/", "<!doctype html><body><audio id='v' muted></audio></body>");
    set_bytes(&mut rt, "initSeg", synthetic_fmp4_opus_init());
    // Each segment is ~15.5 MiB and 2.0s long; 6 segments = ~93 MiB (< MAX_BUFFER_BYTES = 96 MiB),
    // 7 segments = ~108.5 MiB (> 96 MiB).
    let seg_payload = 15 * 1024 * 1024 + 512 * 1024;
    for i in 0..8u64 {
        set_bytes(
            &mut rt,
            &format!("gop{i}"),
            synthetic_fmp4_opus_segment(i * 2000, seg_payload),
        );
    }

    eval(
        &mut rt,
        r#"
        var ms = new MediaSource();
        var sb = null;
        var updates = 0;
        v.src = URL.createObjectURL(ms);
        ms.onsourceopen = () => {
            sb = ms.addSourceBuffer('audio/mp4; codecs="opus"');
            sb.onupdateend = () => { updates++; };
            sb.appendBuffer(initSeg);
        };
        "#,
    );
    wait_js(&mut rt, "updates === 1 && !sb.updating");

    // Append 6 segments (0..12s, ~93 MiB < 96 MiB).
    for i in 0..6 {
        let target = i + 2;
        eval(&mut rt, &format!("sb.appendBuffer(gop{i});"));
        wait_js(&mut rt, &format!("updates === {target} && !sb.updating"));
    }
    assert_eq!(
        eval(
            &mut rt,
            "[v.error === null, sb.buffered.length, sb.buffered.start(0), sb.buffered.end(0)].join('|')"
        ),
        "true|1|0|12"
    );

    // At currentTime == 0, nothing is safely behind currentTime - 2.0s, so appending gop6 (>96 MiB)
    // must still throw QuotaExceededError cleanly without corrupting [0..12s].
    assert_eq!(
        eval(
            &mut rt,
            "var qErr = ''; try { sb.appendBuffer(gop6); } catch (e) { qErr = e.name; } [qErr, sb.updating, sb.buffered.start(0), sb.buffered.end(0)].join('|')"
        ),
        "QuotaExceededError|false|0|12"
    );

    // Seek playback position to 8.5s (cutoff = 6.5s). Appending gop6 (+15.5 MiB) evicts the
    // earliest played segment [0..2s) to fit under 96 MiB; appending gop7 (+15.5 MiB) evicts
    // the next played segment [2..4s), leaving [4..16s] buffered with zero QuotaExceededError!
    eval(&mut rt, "v.currentTime = 8.5;");
    wait_js(&mut rt, "!v.seeking && Math.abs(v.currentTime - 8.5) < 0.05");

    eval(&mut rt, "sb.appendBuffer(gop6);");
    wait_js(&mut rt, "updates === 8 && !sb.updating");
    eval(&mut rt, "sb.appendBuffer(gop7);");
    wait_js(&mut rt, "updates === 9 && !sb.updating");

    let after = eval(
        &mut rt,
        "[v.error === null, sb.buffered.length, sb.buffered.start(0), sb.buffered.end(0)].join('|')",
    );
    assert_eq!(
        after, "true|1|4|16",
        "expected played segments [0..4s) to be evicted minimally and [4..16s] retained, got {after}"
    );
    let retained = rt.http_client.cache.stats().mse_retained;
    assert!(
        retained <= 96 * 1024 * 1024,
        "mse_retained must remain within 96 MiB cap after automatic eviction, got {retained}"
    );
}

#[test]
fn navigator_omits_unimplemented_devices_and_rejects_their_permission_queries() {
    for url in ["https://nav.test/", "http://nav.test/", "file:///C:/nav.html"] {
        let mut rt = js_rt(
            url,
            "<!doctype html><body><iframe id='child' src='about:blank'></iframe></body>",
        );
        let exposed = eval(
            &mut rt,
            r#"
            const child = document.getElementById('child').contentWindow;
            const devices = ['geolocation','getGamepads','bluetooth','usb','xr','serial','gpu'];
            const leaked = devices.filter(p =>
                p in navigator || p in Navigator.prototype ||
                p in child.navigator || p in child.Navigator.prototype
            );
            const names = [
                'geolocation', 'gamepad', 'bluetooth', 'usb', 'serial',
                'xr', 'xr-spatial-tracking', 'gpu', 'webgpu'
            ];
            const queries = names.map(name => navigator.permissions.query({name}).then(
                () => name + ':resolved', e => e instanceof TypeError ? '' : name + ':wrong error'
            ));
            const sentinel = {};
            let reads = 0;
            queries.push(navigator.permissions.query({
                get name() { reads++; throw sentinel; }
            }).then(() => 'getter:resolved', e => e === sentinel && reads === 1 ? '' : 'getter:error'));
            window.results = null;
            Promise.all(queries).then(values => { window.results = values.filter(Boolean).join(','); });
            leaked.join(',')
            "#,
        );
        assert_eq!(exposed, "", "unexpected device exposure at {url}");
        wait_js(&mut rt, "window.results !== null");
        assert_eq!(
            eval(&mut rt, "window.results"),
            "",
            "permission for an unavailable device at {url}"
        );
    }
}

#[test]
fn navigator_secure_context_and_worker_exposure_isolation_and_dataclone_error() {
    // 1. Insecure HTTP context (`http://insecure.nav.test/`): ALL `[SecureContext]` members must
    // be absent from `Navigator.prototype`, while standard non-secure Window members remain present.
    let mut http_rt = js_rt("http://insecure.nav.test/", "<!doctype html><body></body>");
    let http_check = eval(
        &mut http_rt,
        r#"
        const secureOnly = [
            'deviceMemory', 'locks', 'keyboard', 'credentials',
            'clipboard', 'wakeLock', 'share', 'canShare', 'getBattery',
            'storage', 'storageBuckets', 'userAgentData'
        ];
        const leakedOnHttp = secureOnly.filter(
            p => (p in navigator) || Object.getOwnPropertyDescriptor(Navigator.prototype, p) !== undefined
        );
        const nonSecureWindow = [
            'userAgent', 'languages', 'hardwareConcurrency', 'pdfViewerEnabled',
            'plugins', 'mimeTypes', 'vibrate',
            'sendBeacon', 'javaEnabled', 'permissions', 'mediaCapabilities',
            'mediaSession', 'userActivation', 'connection'
        ];
        const missingOnHttp = nonSecureWindow.filter(p => !(p in Navigator.prototype));
        [isSecureContext, leakedOnHttp.join(','), missingOnHttp.join(',')].join('|')
        "#,
    );
    assert_eq!(http_check, "false||");

    // 2. Local `file://` URL is a secure context: `storage`, `storageBuckets`, `deviceMemory`, etc. are exposed.
    let mut file_rt = js_rt("file:///C:/ferrum_test/index.html", "<!doctype html><body></body>");
    assert_eq!(
        eval(
            &mut file_rt,
            "[isSecureContext, 'storage' in navigator, 'storageBuckets' in navigator, 'deviceMemory' in navigator, 'clipboard' in navigator].join('|')"
        ),
        "true|true|true|true|true"
    );

    // 3. Secure HTTPS context (`https://secure.nav.test/`):
    //    - Cross-realm `StorageManager` & `StorageBucketManager` calls succeed across `about:blank` iframe.
    //    - `structuredClone(...)` rejects EVERY non-serializable Navigator / Storage platform singleton with `DataCloneError`.
    //    - `DedicatedWorker` (`WorkerNavigator.prototype`) excludes ALL `[Exposed=Window]`-only members.
    let mut https_rt = js_rt(
        "https://secure.nav.test/",
        "<!doctype html><body><iframe id='child' src='about:blank'></iframe></body>",
    );
    eval(
        &mut https_rt,
        r#"
        const cw = document.getElementById('child').contentWindow;
        window.__crossStorage = '';
        Promise.all([
            StorageManager.prototype.estimate.call(cw.navigator.storage),
            StorageBucketManager.prototype.keys.call(cw.navigator.storageBuckets)
        ]).then(([est, keys]) => {
            window.__crossStorage = [
                typeof est.usage === 'number',
                typeof est.quota === 'number',
                Array.isArray(keys)
            ].join('|');
        }).catch(err => {
            window.__crossStorage = 'ERR:' + err;
        });

        const singletons = [
            navigator,
            navigator.plugins,
            navigator.mimeTypes,
            navigator.userActivation,
            navigator.permissions,
            navigator.mediaCapabilities,
            navigator.mediaSession,
            navigator.connection,
            navigator.locks,
            navigator.keyboard,
            navigator.credentials,
            navigator.clipboard,
            navigator.wakeLock,
            navigator.storage,
            navigator.storageBuckets,
            navigator.userAgentData,
            cw.navigator,
            cw.navigator.plugins,
            cw.navigator.storage
        ];
        let cloneRejected = 0;
        for (const obj of singletons) {
            try {
                structuredClone(obj);
            } catch (e) {
                if (e && e.name === 'DataCloneError') cloneRejected++;
            }
        }
        window.__cloneCheck = cloneRejected + '/' + singletons.length;

        window.__workerExposure = '';
        const wUrl = URL.createObjectURL(new Blob([`
            const unavailable = [
                'geolocation', 'vibrate', 'getGamepads', 'sendBeacon', 'javaEnabled',
                'plugins', 'mimeTypes', 'userActivation', 'mediaSession', 'keyboard',
                'bluetooth', 'credentials', 'clipboard', 'xr', 'wakeLock',
                'share', 'canShare', 'getBattery', 'usb', 'serial', 'gpu'
            ];
            const leaked = unavailable.filter(
                p => (p in self.navigator) || (p in WorkerNavigator.prototype)
            );
            const workerAllowed = [
                'userAgent', 'languages', 'hardwareConcurrency', 'deviceMemory',
                'locks', 'storage', 'storageBuckets', 'permissions',
                'mediaCapabilities', 'connection', 'userAgentData'
            ];
            const missing = workerAllowed.filter(p => !(p in WorkerNavigator.prototype));
            let cloneErr = '';
            try { structuredClone(self.navigator); } catch (e) { cloneErr = e.name; }
            navigator.permissions.query({name:'usb'}).then(
                () => postMessage('unexpected USB permission'),
                err => postMessage([leaked.join(','), missing.join(','), cloneErr, err.name].join('|'))
            );
        `], { type: 'text/javascript' }));
        const w = new Worker(wUrl);
        w.onmessage = e => { window.__workerExposure = e.data; };
        "#,
    );
    assert_eq!(eval(&mut https_rt, "window.__cloneCheck"), "19/19");
    wait_js(
        &mut https_rt,
        "window.__crossStorage !== '' && window.__workerExposure !== ''",
    );
    assert_eq!(eval(&mut https_rt, "window.__crossStorage"), "true|true|true");
    assert_eq!(eval(&mut https_rt, "window.__workerExposure"), "||DataCloneError|TypeError");
}

#[test]
fn lexer_source_url_pragma_error_stack_edge_cases_and_observer_root_bounds() {
    let mut rt = js_rt("https://edge.conformance.test/index.html", "<!doctype html><body></body>");

    // 1. P1-4: Lexer-based `# sourceURL=` pragma extraction — never leaks minified code after `*/`
    //    and never gets spoofed by multiline template literals containing `//# sourceURL=...`.
    let minified_pragma = "/*# sourceURL=https://cdn.edge.test/min.js */ function runMin(secret) { return new Error('m').stack; } runMin('TOP_SECRET_123'); /* trailing comment */";
    let min_val = rt
        .eval_script_with_url(minified_pragma, Some("https://edge.conformance.test/orig.js"))
        .expect("minified pragma eval");
    let min_stack = rt.val_to_string(&min_val);
    assert!(
        min_stack.contains("at runMin (https://cdn.edge.test/min.js:1:80)")
            && !min_stack.contains("TOP_SECRET_123")
            && !min_stack.contains("trailing"),
        "minified block pragma must terminate at closing */ without leaking code:\n{min_stack}"
    );

    let spoof_template = "const s = `line1\n//# sourceURL=https://evil.spoof.test/fake.js\nline3`;\nfunction realFn() { return new Error('real').stack; }\nrealFn();";
    let spoof_val = rt
        .eval_script_with_url(spoof_template, Some("https://edge.conformance.test/real.js"))
        .expect("spoof template eval");
    let spoof_stack = rt.val_to_string(&spoof_val);
    assert!(
        spoof_stack.contains("at realFn (https://edge.conformance.test/real.js:4:28)")
            && !spoof_stack.contains("evil.spoof.test"),
        "template literal content must never hijack ScriptOrigin sourceURL:\n{spoof_stack}"
    );

    // 2. P2-5 & P2-6: Error.captureStackTrace edge cases (frozen Error, non-configurable writable stack,
    //    Proxy defineProperty trap, skip_until == Error.captureStackTrace, SubError.prototype.name,
    //    non-string err.stack setter), template `${...}` closure `:line:col`, and recursive `generator.next()`.
    let stack_edges = eval(
        &mut rt,
        r#"
        let frozenThrew = false;
        try {
            Error.captureStackTrace(Object.freeze(new Error('frz')));
        } catch (e) {
            frozenThrew = e instanceof TypeError;
        }

        const ncErr = new Error('nc');
        Object.defineProperty(ncErr, 'stack', { value: 'old', writable: true, configurable: false });
        Error.captureStackTrace(ncErr);
        const ncDesc = Object.getOwnPropertyDescriptor(ncErr, 'stack');
        const ncOk = ncDesc.configurable === false && ncDesc.writable === true && ncErr.stack.startsWith('Error: nc\n');

        const trapLog = [];
        const proxyTarget = { name: 'ProxyErr', message: 'trapped' };
        const proxy = new Proxy(proxyTarget, {
            defineProperty(t, k, desc) {
                trapLog.push([k, typeof desc.value, desc.writable, desc.enumerable, desc.configurable].join(':'));
                return Reflect.defineProperty(t, k, desc);
            }
        });
        Error.captureStackTrace(proxy);
        const proxyOk = trapLog.join(',') === 'stack:string:true:false:true' && proxyTarget.stack.startsWith('ProxyErr: trapped\n');

        function capSelfCaller() {
            const holder = { name: 'SelfSkip', message: 'ok' };
            Error.captureStackTrace(holder, Error.captureStackTrace);
            return holder.stack;
        }
        const selfSkipStack = capSelfCaller();
        const selfSkipOk = selfSkipStack.includes('capSelfCaller');

        class SubError extends Error {}
        SubError.prototype.name = 'CustomSubError';
        let getterCalled = false;
        class GetterNameError extends Error {}
        Object.defineProperty(GetterNameError.prototype, 'name', {
            get() { getterCalled = true; return 'ShouldNotRun'; }
        });
        const subOk = (new SubError('submsg')).stack.startsWith('CustomSubError: submsg\n');
        const noGetterOk = (new GetterNameError('gmsg')).stack.startsWith('Error: gmsg\n') && !getterCalled;

        const setErr = new Error('set');
        let setNonStrThrew = false;
        try { setErr.stack = undefined; } catch (e) { setNonStrThrew = e instanceof TypeError; }
        setErr.stack = 'custom-trace';
        const setStrOk = setErr.stack === 'custom-trace';

        function* recGen(n) {
            if (n > 0) return recGen(n - 1).next().value;
            return new Error('gen').stack;
        }
        const genStack = recGen(2).next().value;
        const genCount = genStack.split('at recGen ').length - 1;

        const ownErr = new Error('own');
        Error.captureStackTrace(ownErr);
        const ownErrDesc = Object.getOwnPropertyDescriptor(ownErr, 'stack');
        const ownErrOk = Boolean(
            ownErrDesc &&
            typeof ownErrDesc.value === 'string' &&
            ownErrDesc.value.startsWith('Error: own\n') &&
            ownErrDesc.writable &&
            !ownErrDesc.enumerable &&
            ownErrDesc.configurable
        );

        const nullProto1 = new Error('np1');
        Object.setPrototypeOf(nullProto1, null);
        Object.defineProperty(nullProto1, 'stack', { value: 'stale', configurable: true, writable: true });
        Error.captureStackTrace(nullProto1);
        const nullProto2 = new Error('np2');
        Object.setPrototypeOf(nullProto2, null);
        Error.captureStackTrace(nullProto2);
        const nullProtoOk = (
            typeof nullProto1.stack === 'string' &&
            nullProto1.stack.startsWith('Error: np1\n') &&
            typeof nullProto2.stack === 'string' &&
            nullProto2.stack.startsWith('Error: np2\n')
        );

        [frozenThrew, ncOk, proxyOk, selfSkipOk, subOk, noGetterOk, setNonStrThrew, setStrOk, genCount, ownErrOk, nullProtoOk].join('|')
        "#,
    );
    assert_eq!(stack_edges, "true|true|true|true|true|true|true|true|3|true|true");

    let tpl_src = "const x = `\n  ${(() => new Error('tpl').stack)()}\n`;\nx;";
    let tpl_val = rt
        .eval_script_with_url(tpl_src, Some("https://edge.conformance.test/tpl.js"))
        .expect("template arrow eval");
    let tpl_stack = rt.val_to_string(&tpl_val);
    assert!(
        tpl_stack.contains("https://edge.conformance.test/tpl.js:2:12"),
        "arrow closure inside template interpolation must report exact 1-based line:col (2:12), got:\n{tpl_stack}"
    );

    let nested_tpl_src = "const y = `${`${(() => new Error('nested-tpl').stack)()}`}`; y;";
    let nested_tpl_val = rt
        .eval_script_with_url(nested_tpl_src, Some("https://edge.conformance.test/nested_tpl.js"))
        .expect("nested template arrow eval");
    let nested_tpl_stack = rt.val_to_string(&nested_tpl_val);
    assert!(
        nested_tpl_stack.contains("https://edge.conformance.test/nested_tpl.js:1:24"),
        "nested template interpolation closure must report exact 1-based line:col (1:24), got:\n{nested_tpl_stack}"
    );

    // Unicode LineTerminators U+2028 (LS) and U+2029 (PS) in ScriptOrigin line table.
    let ls_ps_src = "function uLine() {\u{2028}return new Error('ls').stack;\u{2029}}\nuLine();";
    let ls_ps_val = rt
        .eval_script_with_url(ls_ps_src, Some("https://edge.conformance.test/unicode_lines.js"))
        .expect("unicode line terminators eval");
    let ls_ps_stack = rt.val_to_string(&ls_ps_val);
    assert!(
        ls_ps_stack.contains("at uLine (https://edge.conformance.test/unicode_lines.js:2:8)")
            && ls_ps_stack.contains("https://edge.conformance.test/unicode_lines.js:4:6"),
        "U+2028 and U+2029 must advance line numbers and reset UTF-16 columns, got:\n{ls_ps_stack}"
    );

    // Long single-line non-ASCII prefix followed by many `${...}` substitutions must parse in O(N)
    // without quadratic prefix rescanning and still compute exact UTF-16 columns when queried.
    let mut big_line = String::with_capacity(420_000);
    big_line.push_str("/* — */ const pad = '");
    big_line.push_str(&"a".repeat(250_000));
    big_line.push_str("'; const many = `");
    for _ in 0..4_000 {
        big_line.push_str("${1}");
    }
    big_line.push_str("${(() => new Error('big').stack)()}`; many;");
    let parse_start = Instant::now();
    let big_val = rt
        .eval_script_with_url(&big_line, Some("https://edge.conformance.test/big_single_line.js"))
        .expect("big single-line template eval");
    let elapsed = parse_start.elapsed();
    let big_stack = rt.val_to_string(&big_val);
    // Prefix UTF-16 length before `new Error('big')`:
    // "/* — */ const pad = '" (21 UTF-16 units) + 250_000 + "'; const many = `" (17) + 4000*4 (16_000) + "${(() => " (9) = 266_047 => 1-based col 266_048!
    assert!(
        big_stack.contains("https://edge.conformance.test/big_single_line.js:1:266048"),
        "expected exact 1-based UTF-16 column 1:266048 on large single-line non-ASCII script, got:\n{big_stack}"
    );
    assert!(
        elapsed < Duration::from_secs(3),
        "single-line multi-interpolation parse+eval should stay linear/fast, took {elapsed:?}"
    );

    // 3. P2-7: IntersectionObserverEntry.rootBounds === null when explicit `root` is detached
    //    or target is not a descendant of explicit `root`, plus cross-realm `takeRecords`.
    let html = r#"<!doctype html><html><body style="margin:0">
        <div id="root_box" style="width:200px;height:200px;overflow:hidden">
          <div id="inside_box" style="width:50px;height:50px"></div>
        </div>
        <div id="outside_box" style="width:50px;height:50px"></div>
        <div id="main_watch" style="width:40px;height:40px"></div>
        <iframe id="child" src="about:blank"></iframe>
        <script>
          window.__ioRootRes = {};
          const cw = document.getElementById('child').contentWindow;
          cw.document.body.style.margin = '0';
          const childBox = cw.document.createElement('div');
          childBox.style.width = '30px';
          childBox.style.height = '30px';
          cw.document.body.appendChild(childBox);

          const detachedRoot = document.createElement('div');
          const connectedRoot = document.getElementById('root_box');
          const insideBox = document.getElementById('inside_box');
          const outsideBox = document.getElementById('outside_box');
          const mainWatch = document.getElementById('main_watch');

          let childObs = null;
          const mainDriver = new IntersectionObserver(() => {
              if (childObs && !window.__ioRootRes.cross) {
                  const recs = IntersectionObserver.prototype.takeRecords.call(childObs);
                  window.__ioRootRes.cross = [
                      recs instanceof cw.Array,
                      recs.length === 1,
                      recs[0] instanceof cw.IntersectionObserverEntry,
                      recs[0].boundingClientRect instanceof cw.DOMRectReadOnly,
                      recs[0].rootBounds instanceof cw.DOMRectReadOnly
                  ].join(':');
              }
          });
          mainDriver.observe(mainWatch);

          childObs = new cw.IntersectionObserver(() => {});
          childObs.observe(childBox);

          new IntersectionObserver(entries => {
              window.__ioRootRes.detached = [entries[0].rootBounds === null, entries[0].isIntersecting].join(':');
          }, { root: detachedRoot }).observe(insideBox);

          new IntersectionObserver(entries => {
              window.__ioRootRes.nonDesc = [
                  entries[0].rootBounds instanceof DOMRectReadOnly && entries[0].rootBounds.width === 200,
                  entries[0].isIntersecting
              ].join(':');
          }, { root: connectedRoot }).observe(outsideBox);

          new IntersectionObserver(entries => {
              window.__ioRootRes.validDesc = [entries[0].rootBounds instanceof DOMRectReadOnly, entries[0].isIntersecting].join(':');
          }, { root: connectedRoot }).observe(insideBox);
        </script>
    </body></html>"#;
    let encoded = ferrum_net::url::percent_encode_query(html).replace('+', "%20");
    let url = format!("data:text/html;charset=utf-8,{encoded}");
    let mut win = PlatformWindow::new_headless(WindowConfig {
        width: 800,
        height: 600,
        ..Default::default()
    });
    let mut app = BrowserApp::new_isolated(800, 600, Some(&url));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        app.tick(&mut win);
        app.render_and_present(&mut win);
        if let Some(app_rt) = app.cur_tab_mut().js.as_mut()
            && eval(app_rt, "Boolean(window.__ioRootRes && window.__ioRootRes.validDesc)") == "true"
        {
            break;
        }
        assert!(Instant::now() < deadline, "IntersectionObserver rootBounds check timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
    let app_rt = app.cur_tab_mut().js.as_mut().unwrap();
    assert_eq!(
        eval(
            app_rt,
            "[window.__ioRootRes.detached, window.__ioRootRes.nonDesc, window.__ioRootRes.validDesc, window.__ioRootRes.cross].join('|')"
        ),
        "true:false|true:false|true:true|true:true:true:true:true"
    );
}
