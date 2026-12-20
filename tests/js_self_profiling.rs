//! Exercise profiling via the real parser, VM, event queue and HTTP loader.
mod common;

use common::{response, server};
use ferrum_browser::app::BrowserApp;
use ferrum_js::{JsRuntime, pre_parse_script_with_url};
use ferrum_net::{CspPolicy, HttpClient, Url};
use ferrum_platform::{PlatformWindow, WindowConfig};
use std::time::{Duration, Instant};

fn runtime() -> JsRuntime {
    JsRuntime::new(
        ferrum_html::parse_html("<body>"),
        Url::parse("https://profile.test/page").unwrap(),
        HttpClient::new(),
    )
}

fn eval(rt: &mut JsRuntime, source: &str) -> String {
    let v = rt
        .eval_script(source)
        .unwrap_or_else(|e| panic!("{e}: {:?}", rt.console));
    rt.val_to_string(&v)
}

fn wait(rt: &mut JsRuntime, expected: &str) {
    let start = Instant::now();
    loop {
        rt.tick_timers_and_raf();
        let got = eval(rt, "String(globalThis.result)");
        if got == expected {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(6),
            "{got}, expected {expected}: {:?}",
            rt.console
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn policy_validation_and_single_use_stop() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        const opts = {maxBufferSize: 100, sampleInterval: 1};
        function error(f) { try { f() } catch (e) { return e.name } }
        [error(() => Profiler(opts)), error(() => new Profiler({sampleInterval:1})),
         error(() => new Profiler({maxBufferSize:1})),
         error(() => new Profiler({...opts, sampleInterval:Infinity})),
         error(() => new Profiler({...opts, sampleInterval:-1})),
         error(() => new Profiler(opts))].join()
    "#
        ),
        "TypeError,TypeError,TypeError,TypeError,RangeError,NotAllowedError"
    );
    rt.set_js_profiling_allowed(true);
    eval(
        &mut rt,
        r#"
        const instance = new Profiler(opts);
        const wasRunning = !instance.stopped;
        const first = instance.stop();
        const stopped = instance.stopped;
        Promise.all([first, instance.stop().catch(e => e.name),
                    Profiler.prototype.stop.call({}).catch(e => e.name)]).then(([a,b,c]) => {
            globalThis.result = [instance instanceof EventTarget, instance.sampleInterval,
                wasRunning, stopped, Array.isArray(a.samples), b, c].join();
        });
    "#,
    );
    wait(&mut rt, "true,1,true,true,true,InvalidStateError,TypeError");
}

#[test]
fn buffer_event_is_async_and_scoped_to_one_profiler() {
    let mut rt = runtime();
    rt.set_js_profiling_allowed(true);
    eval(
        &mut rt,
        r#"
        const short = new Profiler({sampleInterval:1, maxBufferSize:2});
        const long = new Profiler({sampleInterval:1, maxBufferSize:Number.MAX_SAFE_INTEGER});
        var result = 0, events = 0;
        long.addEventListener('samplebufferfull', () => result = 'wrong buffer');
        short.addEventListener('samplebufferfull', async e => {
            ++events;
            const a = await short.stop(), b = await long.stop();
            result = [e.target === short, a.samples.length, b.samples.length > 2,
                a.samples.every(s => !('marker' in s) && Math.round(s.timestamp*1000)%100 === 0)].join();
        });
    "#,
    );
    // Advance through separate idle tasks, without relying on VM throughput.
    for _ in 0..2 {
        std::thread::sleep(Duration::from_millis(4));
        rt.tick_timers_and_raf();
    }
    assert_eq!(eval(&mut rt, "events"), "0");
    rt.collect_garbage();
    wait(&mut rt, "true,2,true,true");
    rt.tick_timers_and_raf();
    assert_eq!(eval(&mut rt, "events"), "1");
}

#[test]
fn script_visibility_survives_async_calls_and_ignores_source_url_pragmas() {
    for muted in [true, false] {
        let mut rt = runtime();
        rt.set_js_profiling_allowed(true);
        let program = pre_parse_script_with_url(
            r#"
            setTimeout(function outer() {
                const p = new Profiler({sampleInterval:1, maxBufferSize:100});
                function inner() {
                    for (const end = performance.now()+45; performance.now()<end;) {}
                }
                inner();
                p.stop().then(t => {
                    const nested = t.stacks.some(s => t.frames[s.frameId].name === 'inner' &&
                        t.frames[t.stacks[s.parentId].frameId].name === 'outer');
                    globalThis.result = [t.samples.length>0, t.resources.join(), nested,
                        t.frames.length===0, t.samples.every(s => !('stackId' in s))].join('|');
                });
            });
            //# sourceURL=https://profile.test/forged.js
        "#,
            Some("https://other.test/actual.js"),
        );
        rt.eval_external_script(program, muted).unwrap();
        wait(
            &mut rt,
            if muted {
                "true||false|true|true"
            } else {
                "true|https://other.test/actual.js|true|false|false"
            },
        );
    }
}

#[test]
fn inferred_names_are_read_without_calling_user_getters() {
    let mut rt = runtime();
    rt.set_js_profiling_allowed(true);
    eval(
        &mut rt,
        r#"
        let reads = 0;
        const busy = () => {
            for (const end = performance.now()+45; performance.now()<end;) {}
        };
        const expression = function () { busy(); };
        const wrapped = () => { expression(); };
        Object.defineProperty(wrapped, 'name', {get() { reads++; return 'trap'; }});
        const p = new Profiler({sampleInterval:1, maxBufferSize:100});
        wrapped();
        p.stop().then(t => {
            const names = t.frames.map(f => f.name);
            globalThis.result = [names.includes('busy'), names.includes('expression'),
                names.includes('trap'), reads].join();
        });
    "#,
    );
    wait(&mut rt, "true,true,false,0");
}

#[test]
fn document_policy_and_inline_positions_come_from_the_http_document() {
    for (tag, expected) in [
        ("<script>", "3,28,true"),
        ("<script type=module>", "3,40,true"),
    ] {
        check_inline_position(tag, expected);
    }
}

fn check_inline_position(tag: &'static str, expected: &str) {
    let (base, srv) = server(1, move |_| {
        response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\nDocument-Policy: js-profiling-mode=lazy\r\nDocument-Policy-Report-Only: js-profiling=?0\r\n",
            &"<!doctype html>\r\n<!-- <script> -->\r\nTAG/*🦀*/function burn() {\r\n\
        for (const end = performance.now()+45; performance.now()<end;) {}\r\n\
        }\r\nconst p = new Profiler({sampleInterval:1, maxBufferSize:100});burn();\r\n\
        p.stop().then(t => {const f=t.frames.find(f=>f.name==='burn');\r\n\
        window.result=[f.line,f.column,t.resources[f.resourceId]===location.href].join()});</script>".replace("TAG", tag),
        )
    });
    let mut window = PlatformWindow::new_headless(WindowConfig::default());
    let mut app = BrowserApp::new_isolated(800, 600, Some(&format!("{base}/")));
    let start = Instant::now();
    loop {
        app.tick(&mut window);
        if let Some(rt) = app.cur_tab_mut().js.as_mut()
            && eval(rt, "typeof result") == "string"
        {
            assert_eq!(eval(rt, "result"), expected);
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(6));
        std::thread::sleep(Duration::from_millis(2));
    }
    srv.join().unwrap();
}

#[test]
fn network_workers_use_the_entry_policy_and_local_workers_inherit_only_the_grant() {
    let (base, srv) = server(2, |request| {
        let policy = if request.starts_with("GET /yes ") {
            "Document-Policy: js-profiling\r\n"
        } else {
            "Document-Policy-Report-Only: js-profiling\r\n"
        };
        response(
            "200 OK",
            &format!("Content-Type: text/javascript\r\n{policy}"),
            "try {new Profiler({sampleInterval:1,maxBufferSize:1});postMessage('yes')} catch(e){postMessage(e.name)}",
        )
    });
    let mut rt = JsRuntime::new(
        ferrum_html::parse_html("<body>"),
        Url::parse(&base).unwrap(),
        HttpClient::new(),
    );
    eval(
        &mut rt,
        r#"
        function check(url, type) {
            const worker = new Worker(url, {type});
            worker.onmessage = e => {globalThis.result=e.data;worker.terminate()};
            worker.onerror = e => {globalThis.result='blocked';e.preventDefault()};
        }
        check('/yes', 'module');
    "#,
    );
    wait(&mut rt, "yes");
    rt.set_js_profiling_allowed(true);
    eval(&mut rt, "check('/no', 'classic')");
    wait(&mut rt, "NotAllowedError");
    srv.join().unwrap();
    eval(
        &mut rt,
        r#"
        const code = "const p=new Profiler({sampleInterval:1,maxBufferSize:1});p.stop().then(()=>postMessage(origin));";
        const data = 'data:text/javascript,'+encodeURIComponent(code);
        check(data, 'classic');
    "#,
    );
    wait(&mut rt, "null");
    eval(
        &mut rt,
        "check(URL.createObjectURL(new Blob([code],{type:'text/javascript'})), 'module')",
    );
    wait(&mut rt, &base);
    rt.csp = Some(CspPolicy::parse("worker-src 'none'"));
    eval(&mut rt, "check(data, 'module')");
    wait(&mut rt, "blocked");
}
