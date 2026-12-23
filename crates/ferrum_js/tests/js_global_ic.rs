//! Global-object inline cache and try/catch environment correctness.
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, Url};

fn js_rt() -> JsRuntime {
    JsRuntime::new(
        parse_html("<!doctype html>"),
        Url::parse("https://globals.example/").unwrap(),
        HttpClient::new(),
    )
}

fn eval(rt: &mut JsRuntime, code: &str) -> String {
    let val = rt
        .eval_script(code)
        .unwrap_or_else(|e| panic!("JS error: {e}\nin:\n{code}"));
    rt.val_to_string(&val)
}

#[test]
fn global_property_read_and_write_track_descriptors() {
    let mut rt = js_rt();
    let out = eval(
        &mut rt,
        r#"
        Object.defineProperty(globalThis, 'target', {
            value: function(){ return 1 }, writable: true, configurable: true
        });
        function probe(){ return target() }
        var log = [];
        for (let i = 0; i < 200; i++) probe();
        log.push(probe());
        delete globalThis.target;
        log.push(typeof target);
        Object.defineProperty(globalThis, 'target', {
            value: function(){ return 2 }, writable: true, configurable: true
        });
        log.push(probe());
        Object.defineProperty(globalThis, 'target', {
            get: function(){ return function(){ return 3 } }, configurable: true
        });
        log.push(probe());
        Object.defineProperty(globalThis, 'target', {
            value: function(){ return 4 }, writable: false, configurable: true
        });
        log.push(probe());
        target = function(){ return 5 };
        log.push(probe());
        var scope = { target: function(){ return 6 } };
        with (scope) {
            log.push(target());
            log.push(probe());
        }
        log.join(',')
        "#,
    );
    assert_eq!(out, "1,undefined,2,3,4,4,6,4");
}

#[test]
fn global_var_write_falls_back_for_readonly_and_accessor() {
    let mut rt = js_rt();
    let out = eval(
        &mut rt,
        r#"
        var g = 0;
        function bump(){ g += 1; return g }
        for (let i = 0; i < 200; i++) bump();
        var log = [bump(), g];
        g = 10;
        log.push(bump(), g);
        Object.defineProperty(globalThis, 'g', {
            value: 100, writable: false
        });
        log.push(bump(), g);
        Object.defineProperty(globalThis, 'acc', {
            value: 5, writable: true, configurable: true
        });
        function bumpAcc(){ acc += 1; return acc }
        for (let i = 0; i < 200; i++) bumpAcc();
        log.push(bumpAcc(), acc);
        Object.defineProperty(globalThis, 'acc', {
            get: function(){ return 7 },
            set: function(v){ globalThis._acc = v },
            configurable: true
        });
        log.push(bumpAcc(), acc, globalThis._acc);
        log.join(',')
        "#,
    );
    assert_eq!(out, "201,201,11,11,100,100,206,206,7,7,8");
}

#[test]
fn global_lexical_binding_shadows_property_across_scripts() {
    let mut rt = js_rt();
    eval(&mut rt, "globalThis.hidden = 1; hidden");
    assert_eq!(eval(&mut rt, "let hidden = 2; hidden"), "2");
    assert_eq!(eval(&mut rt, "hidden"), "2");
    assert_eq!(eval(&mut rt, "globalThis.hidden"), "1");
}

#[test]
fn try_catch_with_let_and_catch_parameter_scopes() {
    let mut rt = js_rt();
    let out = eval(
        &mut rt,
        r#"
        var log = [];
        function run(x){
            try {
                let only = x + 1;
                if (x & 1) throw only;
                log.push('t' + only);
            } catch (e) {
                let inner = e * 2;
                log.push('c' + e + '/' + inner);
            } finally {
                log.push('f');
            }
            return log.length;
        }
        run(2);
        run(3);
        var log2 = [];
        try {
            log2.push('a');
            throw 4;
        } catch (e) {
            log2.push('b' + e);
        } finally {
            log2.push('c');
        }
        log.join('|') + '#' + log2.join('')
        "#,
    );
    assert_eq!(out, "t3|f|c4/8|f#ab4c");
}

#[test]
fn global_property_cache_respects_direct_eval_bindings_in_closures() {
    let mut rt = js_rt();
    let out = eval(
        &mut rt,
        r#"
        Object.defineProperty(globalThis, 'x', {
            value: 1, writable: true, configurable: true
        });
        function make(b) {
            if (b) eval('var x = 2');
            return function(){ return x };
        }
        var a = make(true), b = make(false);
        [b(), a(), b(), a()].join(',')
        "#,
    );
    assert_eq!(out, "1,2,1,2");
}

#[test]
fn catch_with_let_keeps_tail_calls_disabled_while_finally_pending() {
    let mut rt = js_rt();
    let out = eval(
        &mut rt,
        r#"
        'use strict';
        var log = [];
        function g(){ log.push('g'); return 'r'; }
        function f(){
            try { throw 0; }
            catch { let x = 1; return g(); }
            finally { log.push('finally'); }
        }
        var res = f();
        res + ':' + log.join(',')
        "#,
    );
    assert_eq!(out, "r:g,finally");
}

#[test]
fn separate_realm_keeps_its_own_global_property() {
    let mut rt = js_rt();
    let out = eval(
        &mut rt,
        r#"
        Object.defineProperty(globalThis, 'shared', {
            value: 'parent', writable: true, configurable: true
        });
        function probe(){ return shared }
        probe();
        const f = document.createElement('iframe');
        document.body.appendChild(f);
        const child = f.contentWindow;
        Object.defineProperty(child, 'shared', {
            value: 'child', writable: true, configurable: true
        });
        [probe(), child.eval('shared'), child.eval('typeof shared')].join(',')
        "#,
    );
    assert_eq!(out, "parent,child,string");
}
