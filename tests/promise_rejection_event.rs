//! PromiseRejectionEvent must be a real constructible interface: feature
//! detection (Closure Library) keeps the engine's native Promise only when
//! the global exists, and consumers read the required promise/reason fields.
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, Url};

fn runtime() -> JsRuntime {
    JsRuntime::new(
        parse_html("<body>"),
        Url::parse("https://test.example/").unwrap(),
        HttpClient::new(),
    )
}

#[test]
fn promise_rejection_event_exposes_real_fields_and_brand_checks() {
    let mut rt = runtime();
    let value = rt
        .eval_script(
            r#"
            const out = [];
            out.push(typeof PromiseRejectionEvent);
            out.push(Promise.toString().includes('[native code]'));
            const p = Promise.resolve(1);
            const e = new PromiseRejectionEvent('unhandledrejection', {
              promise: p,
              reason: 42,
              cancelable: true,
            });
            out.push(
              e instanceof Event,
              e instanceof PromiseRejectionEvent,
              e.type,
              e.cancelable,
              e.composed,
              e.promise === p,
              e.reason,
              Object.prototype.toString.call(e),
            );
            const e2 = new PromiseRejectionEvent('x', {promise: p});
            out.push(e2.reason === undefined, 'reason' in e2);
            let errors = 0;
            for (const bad of [
              () => new PromiseRejectionEvent('x'),
              () => new PromiseRejectionEvent('x', {}),
              () => Object.getOwnPropertyDescriptor(PromiseRejectionEvent.prototype, 'promise').get.call(new Event('x')),
              () => Object.getOwnPropertyDescriptor(PromiseRejectionEvent.prototype, 'reason').get.call({}),
              () => PromiseRejectionEvent('x', {promise: p}),
            ]) {
              try { bad(); } catch (err) { errors++; }
            }
            out.push(errors);
            out.join('|');
            "#,
        )
        .unwrap();
    assert_eq!(
        rt.val_to_string(&value),
        "function|true|true|true|unhandledrejection|true|false|true|42|[object PromiseRejectionEvent]|true|true|5"
    );
}

#[test]
fn a_closure_style_native_promise_probe_keeps_the_native_constructor() {
    let mut rt = runtime();
    let value = rt
        .eval_script(
            r#"
            // The condition Closure Library uses (m=base.js) before replacing
            // window.Promise with its setTimeout-batching polyfill.
            const keepNative =
              typeof PromiseRejectionEvent !== 'undefined' ||
              !Promise ||
              Promise.toString().indexOf('[native code]') === -1;
            keepNative ? 'native' : 'polyfill';
            "#,
        )
        .unwrap();
    assert_eq!(rt.val_to_string(&value), "native");
}
