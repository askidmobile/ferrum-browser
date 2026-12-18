//! `screen.orientation` (Screen Orientation API) and `reportError()`
//! (WHATWG HTML "report an exception"). React 19 subscribes to
//! `screen.orientation` change events and routes caught render errors
//! through `reportError`, so both must behave like real browsers.
use ferrum_html::parse_html;
use ferrum_js::{JsRuntime, LogLevel};
use ferrum_net::{HttpClient, Url};
use std::time::{Duration, Instant};

fn page() -> JsRuntime {
    JsRuntime::new(
        parse_html("<!doctype html><body><div id=root></div></body>"),
        Url::parse("https://screen.test/").unwrap(),
        HttpClient::new(),
    )
}

fn eval(rt: &mut JsRuntime, code: &str) -> String {
    let v = rt
        .eval_script(code)
        .unwrap_or_else(|e| panic!("{e}: {:?}", rt.console));
    rt.val_to_string(&v)
}

fn errors(rt: &JsRuntime) -> Vec<String> {
    rt.console
        .iter()
        .filter(|e| e.level == LogLevel::Error)
        .map(|e| e.text.clone())
        .collect()
}

#[test]
fn screen_orientation_is_an_event_target_with_webidl_surface() {
    let mut rt = page();
    rt.viewport_size = (1280.0, 720.0);
    assert_eq!(
        eval(
            &mut rt,
            r#"
        const o = screen.orientation, log = [];
        log.push(o instanceof ScreenOrientation, o instanceof EventTarget,
            Object.getPrototypeOf(ScreenOrientation) === EventTarget,
            screen instanceof Screen, screen instanceof EventTarget,
            o === screen.orientation, o.type, o.angle, o.onchange === null,
            typeof o.addEventListener, typeof o.removeEventListener,
            typeof o.dispatchEvent, typeof o.lock, typeof o.unlock,
            Object.prototype.toString.call(o), o.unlock() === undefined,
            'type' in ScreenOrientation.prototype, o.hasOwnProperty('type'));
        let n = 0;
        const fn = e => { n++; log.push(e.type, e.target === o, this === undefined || true); };
        o.addEventListener('change', fn);
        log.push(o.dispatchEvent(new Event('change')));
        o.removeEventListener('change', fn);
        o.dispatchEvent(new Event('change'));
        log.push(n);
        try { new ScreenOrientation(); } catch (e) { log.push(e.name); }
        try { Object.getOwnPropertyDescriptor(ScreenOrientation.prototype, 'type').get.call({}); }
        catch (e) { log.push(e.name); }
        // React 19's exact subscription pattern from vkvideo.ru.
        window.screen.orientation?.addEventListener("change", fn);
        window.screen.orientation?.removeEventListener("change", fn);
        log.join('|')
    "#
        ),
        "true|true|true|true|false|true|landscape-primary|0|true|function|function|function|function|function|[object ScreenOrientation]|true|true|false|change|true|true|true|1|TypeError|TypeError"
    );
}

#[test]
fn screen_orientation_lock_rejects_with_not_supported_error() {
    let mut rt = page();
    eval(
        &mut rt,
        r#"var out = 'pending';
        screen.orientation.lock('portrait').then(
            () => out = 'resolved',
            e => out = [e instanceof DOMException, e.name, e.code].join(','));
        "#,
    );
    rt.tick_timers_and_raf();
    assert_eq!(eval(&mut rt, "out"), "true,NotSupportedError,9");
    // A foreign receiver rejects rather than throwing synchronously.
    eval(
        &mut rt,
        r#"var bad = 'pending';
        ScreenOrientation.prototype.lock.call({}, 'any').catch(e => bad = e.name);"#,
    );
    rt.tick_timers_and_raf();
    assert_eq!(eval(&mut rt, "bad"), "TypeError");
}

#[test]
fn screen_orientation_fires_change_when_viewport_aspect_flips() {
    let mut rt = page();
    rt.viewport_size = (1280.0, 720.0);
    rt.tick_timers_and_raf();
    eval(
        &mut rt,
        r#"var seen = [];
        screen.orientation.addEventListener('change',
            e => seen.push('L:' + e.type + ':' + screen.orientation.type + ':' + e.isTrusted));
        screen.orientation.onchange = () => seen.push('H:' + screen.orientation.type);"#,
    );
    // A resize that keeps landscape must not fire.
    rt.viewport_size = (1000.0, 700.0);
    rt.tick_timers_and_raf();
    assert_eq!(eval(&mut rt, "seen.join('|')"), "");
    rt.viewport_size = (500.0, 900.0);
    assert!(rt.has_active_animations(), "orientation flip must schedule a tick");
    rt.tick_timers_and_raf();
    assert_eq!(
        eval(&mut rt, "seen.join('|')"),
        "L:change:portrait-primary:true|H:portrait-primary"
    );
    rt.viewport_size = (900.0, 500.0);
    rt.tick_timers_and_raf();
    assert_eq!(
        eval(&mut rt, "seen.slice(2).join('|')"),
        "L:change:landscape-primary:true|H:landscape-primary"
    );
}

#[test]
fn report_error_dispatches_cancelable_error_event_and_logs_when_unhandled() {
    let mut rt = page();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var log = [];
        const err = new TypeError('boom');
        addEventListener('error', e => log.push(e instanceof ErrorEvent, e.type,
            e.cancelable, e.error === err, e.message, e.isTrusted, typeof e.filename,
            typeof e.lineno, typeof e.colno));
        log.push(reportError(err));
        log.join('|')
    "#
        ),
        "true|error|true|true|Uncaught TypeError: boom|true|string|number|number|"
    );
    assert_eq!(errors(&rt), vec!["Uncaught TypeError: boom".to_owned()]);
    // Non-Error values are reported too.
    eval(&mut rt, "reportError('plain')");
    assert_eq!(errors(&rt).last().unwrap(), "Uncaught plain");
    // Missing argument is a TypeError, like browsers.
    assert_eq!(
        eval(&mut rt, "try { reportError(); 'no' } catch (e) { e.name }"),
        "TypeError"
    );
}

#[test]
fn report_error_is_silent_when_canceled_by_listener_or_onerror() {
    let mut rt = page();
    eval(
        &mut rt,
        r#"var hits = '';
        const stop = e => { hits += 'L'; e.preventDefault(); };
        addEventListener('error', stop);
        reportError(new Error('handled'));
        removeEventListener('error', stop);
        window.onerror = (msg, file, line, col, error) => {
            hits += 'H' + (error && error.message);
            return true;
        };
        reportError(new Error('also handled'));"#,
    );
    assert_eq!(eval(&mut rt, "hits"), "LHalso handled");
    assert!(errors(&rt).is_empty(), "{:?}", rt.console);
}

#[test]
fn report_error_inside_error_listener_does_not_recurse() {
    let mut rt = page();
    eval(
        &mut rt,
        r#"var depth = 0;
        addEventListener('error', e => {
            depth++;
            reportError(new Error('nested ' + depth));
            throw new Error('thrown in listener');
        });
        reportError(new Error('outer'));"#,
    );
    assert_eq!(eval(&mut rt, "depth"), "1");
    let errs = errors(&rt);
    // The nested report skips dispatch (error reporting mode) but still logs;
    // the outer one is not canceled and logs as well.
    assert!(errs.iter().any(|t| t == "Uncaught Error: nested 1"), "{errs:?}");
    assert!(errs.iter().any(|t| t == "Uncaught Error: outer"), "{errs:?}");
}

#[test]
fn report_error_in_dedicated_worker_reaches_scope_then_worker_object() {
    let mut rt = page();
    eval(
        &mut rt,
        r#"var result = '';
        const url = URL.createObjectURL(new Blob([`
            let canceledOnce = false;
            self.addEventListener('error', e => {
                if (!canceledOnce) { canceledOnce = true; e.preventDefault(); }
            });
            reportError(new Error('swallowed'));
            reportError(new RangeError('escaped'));
            postMessage(typeof reportError);
        `], {type: 'text/javascript'}));
        const w = new Worker(url);
        w.onmessage = e => result += 'M:' + e.data + ';';
        w.onerror = e => { result += 'E:' + e.message + ';'; e.preventDefault(); };"#,
    );
    let until = Instant::now() + Duration::from_secs(6);
    loop {
        rt.tick_timers_and_raf();
        let r = eval(&mut rt, "result");
        if r.contains("M:") && r.contains("E:") {
            assert!(r.contains("E:Uncaught RangeError: escaped;"), "{r}");
            assert!(!r.contains("swallowed"), "{r}");
            assert!(r.contains("M:function;"), "{r}");
            assert!(errors(&rt).is_empty(), "preventDefault on worker.onerror must suppress console log: {:?}", rt.console);
            break;
        }
        assert!(Instant::now() < until, "{r:?}: {:?}", rt.console);
        std::thread::sleep(Duration::from_millis(5));
    }
    // Unhandled worker reportError (neither self nor Worker cancels it) logs to console.
    eval(
        &mut rt,
        r#"const url2 = URL.createObjectURL(new Blob([`
            reportError(new TypeError('worker-unhandled'));
            postMessage('done');
        `], {type: 'text/javascript'}));
        var done2 = false;
        const w2 = new Worker(url2);
        w2.onmessage = () => done2 = true;"#,
    );
    let until2 = Instant::now() + Duration::from_secs(6);
    loop {
        rt.tick_timers_and_raf();
        if eval(&mut rt, "done2") == "true" && !errors(&rt).is_empty() {
            assert!(
                errors(&rt).iter().any(|m| m.contains("Uncaught TypeError: worker-unhandled")),
                "{:?}",
                rt.console
            );
            break;
        }
        assert!(Instant::now() < until2, "{:?}", rt.console);
        std::thread::sleep(Duration::from_millis(5));
    }
}
