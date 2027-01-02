//! Scratch-built ES6+ JavaScript Engine with Live DOM, Events, TypedArrays,
//! Promises / `async`-`await`, HTML5 Canvas 2D, WebGL 1/2, and WebAssembly APIs.

pub mod ast;
pub mod ast_wire;
mod fastnum;
mod interrupt;
mod workers;
pub use interrupt::Interrupt;
mod attributes;
mod animations;
mod blob;
mod document_write;
mod file_reader;
mod body;
use streams::byte_stream;
mod streams;
mod multipart;
mod character_data;
mod children;
mod clipboard_events;
mod components;
mod editing;
mod selection;
pub mod content_editable;
pub mod focus;
pub mod collections;
mod date;
pub(crate) mod errors;
mod encoding;
mod element_maps;
mod declarations;
mod events;
pub mod channels;
pub mod debugger;
pub mod forms;
mod validity;
mod visibility;
mod mutations;
mod observers;
mod performance;
mod profiler;
pub mod frames;
pub mod popup;
pub use popup::{
    MAX_POPUP_MESSAGE_BYTES, OpenTabRequest, PopupOp, PopupSandbox, PopupSource, alloc_popup_id,
    alloc_popup_seq, enqueue_popup_op, enqueue_tagged_popup_op,
};
pub(crate) mod realms;
pub mod fullscreen;
mod geometry;
mod interfaces;
mod intl;
mod images;
mod media;
mod media_query;
mod storage;
mod indexed;
mod trusted;
mod temporal;
pub use storage::{StorageNamespace,StorageBroker};
pub mod history;
mod bfcache;
pub mod structured;
mod requests;
mod realtime;
mod url_api;
mod webcrypto;
mod pairs;
mod xhr;
pub mod view;
pub mod dom_traversal_range;
pub mod lexer;
pub mod parser;
pub mod regexp;
pub mod value;
pub mod v2;
pub mod vm;
pub mod web_apis;
mod xpath;

pub use ferrum_platform::js_kernels::{
    KernelBackend, active_scanner_backend, select_scanner_backend,
};
pub use animations::{CompositorAnimations, CssAnimationNotice, PreservedMirrorCssState};
pub use parser::{
    MAX_AST_BUDGET_CAP, MAX_AST_BYTES, PreParsedScript, ast_budget_for_memory_limit,
    pre_parse_script, pre_parse_script_with_budget, pre_parse_script_with_url,
};
pub use realms::{InHeapRemoteFrame, MirrorDoc};
pub use requests::{
    Transfer, TransferKind, TransferState, current_net_request_epoch, current_net_request_id,
    next_net_request_id, seed_net_request_namespace,
};
pub use debugger::{
    Breakpoint, CallFrameSnapshot, DebugAction, DebuggerState, LoadedSource, MappedPosition,
    PauseReason, PauseSnapshot, ScopeEntry, ScopeSnapshot, SourceMap, StepMode, decode_vlq,
    extract_source_mapping_url,
};
pub use webcrypto::{p256_public_key_from_d, p256_sign_with_d, p256_verify};
pub use value::{ConsoleEntry, JsVal, LogLevel, ObjId};
pub use vm::{
    CompileProfile, FallbackReason, FunctionCost, FunctionProfile, GcStats, HeapMemoryStats,
    JsRuntime, JsTickTelemetry, LONG_TASK_RING_CAP, LONG_TASK_THRESHOLD_US, LongTaskRecord,
    PerfStage, SLOW_FRAME_THRESHOLD_US, TimerTraceRecord, uses_native_vm,
};
pub use web_apis::{
    DomEventInit, ScriptBlockKind, classify_script_element, dispatch_dom_event,
    is_js_mime_essence_exact, script_source_attr, wrap_dom_node,
};
pub use editing::{
    ClipboardCopyResult, ClipboardCutTarget, ClipboardPasteResult, clipboard_copy_event,
    clipboard_default_cut, clipboard_default_cut_for, clipboard_default_paste,
    clipboard_input_transfer, clipboard_paste_action, clipboard_paste_event,
};

/// Active execution backend for compiled numeric-loop bytecode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumericVmBackend {
    /// Portable Rust bytecode interpreter (`exec_bytecode_portable`).
    Portable,
    /// Hand-written Windows x64 direct-threaded VM provided by `ferrum_platform::js_vm`.
    Win64Asm,
}

/// Returns `true` when `ferrum_js` was compiled with `portable-kernels`.
#[inline]
pub const fn is_portable_kernels() -> bool {
    cfg!(feature = "portable-kernels")
}

/// Returns the active numeric-loop bytecode VM backend for this build.
#[inline]
pub const fn active_numeric_vm_backend() -> NumericVmBackend {
    if uses_native_vm() {
        NumericVmBackend::Win64Asm
    } else {
        NumericVmBackend::Portable
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_html::parse_html;
    use ferrum_net::{HttpClient, Url};

    #[test]
    fn test_es6_classes_closures_async_dom_webgl_and_webassembly() {
        let html = r#"<!DOCTYPE html>
        <html><body>
            <div id="out">init</div>
            <canvas id="glcanvas" width="32" height="32"></canvas>
        </body></html>"#;

        let doc = parse_html(html);
        let url = Url::parse("https://ferrum.local/app").unwrap();
        let mut rt = JsRuntime::new(doc, url, HttpClient::new());

        let script = r#"
            // 1. ES6 Classes, Inheritance, Closures & Destructuring
            class Vec {
                constructor(x, y) { this.x = x; this.y = y; }
                magSq() { return this.x ** 2 + this.y ** 2; }
            }
            class Vec3 extends Vec {
                constructor(x, y, z = 5) { super(x, y); this.z = z; }
                total() { return this.magSq() + this.z * this.z; }
            }
            const v = new Vec3(3, 4);
            const { x, z } = v;

            // 2. Live DOM Manipulation
            const outEl = document.querySelector('#out');
            outEl.textContent = `vec=${v.total()}:${x}:${z}`;
            outEl.style.backgroundColor = '#3b82f6';
            outEl.classList.add('ready');

            // 3. WebGL Programmable Shader Rendering from JS Float32Array
            const canvas = document.getElementById('glcanvas');
            const gl = canvas.getContext('webgl');
            gl.clearColor(0.0, 0.0, 0.0, 1.0);
            gl.clear(gl.COLOR_BUFFER_BIT);

            const vs = gl.createShader(gl.VERTEX_SHADER);
            gl.shaderSource(vs, `
                attribute vec2 a_pos;
                void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }
            `);
            gl.compileShader(vs);

            const fs = gl.createShader(gl.FRAGMENT_SHADER);
            gl.shaderSource(fs, `
                precision mediump float;
                uniform vec3 u_col;
                void main() { gl_FragColor = vec4(u_col, 1.0); }
            `);
            gl.compileShader(fs);

            const prog = gl.createProgram();
            gl.attachShader(prog, vs);
            gl.attachShader(prog, fs);
            gl.linkProgram(prog);
            gl.useProgram(prog);

            const buf = gl.createBuffer();
            gl.bindBuffer(gl.ARRAY_BUFFER, buf);
            gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
            const loc = gl.getAttribLocation(prog, 'a_pos');
            gl.enableVertexAttribArray(loc);
            gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0);
            gl.uniform3f(gl.getUniformLocation(prog, 'u_col'), 0.0, 1.0, 0.5);
            gl.drawArrays(gl.TRIANGLES, 0, 3);

            // 4. WebAssembly Instantiate + Shared Memory + Async/Await!
            // Minimal Wasm binary exporting `add(a: i32, b: i32) -> i32`
            const wasmBytes = new Uint8Array([
                0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
                0x01, 0x07, 0x01, 0x60, 0x02, 0x7f, 0x7f, 0x01, 0x7f,
                0x03, 0x02, 0x01, 0x00,
                0x07, 0x07, 0x01, 0x03, 0x61, 0x64, 0x64, 0x00, 0x00,
                0x0a, 0x09, 0x01, 0x07, 0x00, 0x20, 0x00, 0x20, 0x01, 0x6a, 0x0b
            ]);

            async function runWasm() {
                const { instance } = await WebAssembly.instantiate(wasmBytes);
                const sum = instance.exports.add(19, 23);
                document.getElementById('out').dataset;
                document.getElementById('out').setAttribute('data-wasm', String(sum));
            }
            runWasm();
        "#;

        rt.eval_script(script).expect("JS + WebGL + Wasm script should succeed");

        let out_id = rt.doc.get_element_by_id("out").unwrap();
        assert_eq!(rt.doc.text_content(out_id), "vec=50:3:5");
        assert_eq!(
            rt.doc.get_attribute(out_id, "data-wasm").as_deref(),
            Some("42")
        );
        assert!(rt.doc.as_element(out_id).unwrap().has_class("ready"));

        // Verify `<canvas>` DOM surface received WebGL shader output `(0, 255, 128, 255)`!
        let gl_id = rt.doc.get_element_by_id("glcanvas").unwrap();
        let surf = &rt.doc.canvas_surfaces[&gl_id];
        let mid = (16 * 32 + 16) * 4;
        assert_eq!(surf.rgba[mid], 0);
        assert_eq!(surf.rgba[mid + 1], 255);
        assert!((surf.rgba[mid + 2] as i32 - 128).abs() <= 1);
        assert_eq!(surf.rgba[mid + 3], 255);
    }

    #[test]
    fn test_webpack5_runtime_and_modern_es_features() {
        let html = r#"<!DOCTYPE html><html><body><div id="p"><span id="c">hi</span></div><input id="inp" value="init"></body></html>"#;
        let doc = parse_html(html);
        let url = Url::parse("https://ferrum.local/app").unwrap();
        let mut rt = JsRuntime::new(doc, url, HttpClient::new());

        let script = r#"
            var log = [];
            // 1. Exact Webpack 5 / Rspack runtime (y.d lazy getters, y.O deferred chunk queue, serpWebpackJsonp)
            (self.testJsonp = self.testJsonp || []).push([
                [77731],
                {
                    811343(e, t, n) {
                        var dep = n(379924);
                        log.push("811343:" + dep.OA() + ":" + dep.val);
                    }
                },
                function(e) {
                    var t = function(t) { return e(e.s = t); };
                    e.O(0, [88237], function() { return t(379924), t(811343); }), e.O();
                }
            ]);

            (function() {
                var m = {}, g = {};
                function y(c) {
                    var e = g[c];
                    if (void 0 !== e) return e.exports;
                    var a = g[c] = { exports: {} };
                    return m[c].call(a.exports, a, a.exports, y), a.exports;
                }
                y.m = m;
                y.o = (c, e) => Object.prototype.hasOwnProperty.call(c, e);
                y.d = (c, e, a) => {
                    var f = (e, a) => {
                        for (var f in e) y.o(e, f) && !y.o(c, f) && Object.defineProperty(c, f, { enumerable: !0, [a]: e[f] });
                    };
                    f(e, "get"), f(a, "value");
                };
                var r = [];
                y.O = (c, e, a, f) => {
                    if (e) {
                        f = f || 0;
                        for (var d = r.length; d > 0 && r[d - 1][2] > f; d--) r[d] = r[d - 1];
                        r[d] = [e, a, f];
                        return;
                    }
                    for (var b = 1 / 0, d = 0; d < r.length; d++) {
                        for (var [e, a, f] = r[d], t = !0, s = 0; s < e.length; s++)
                            (!1 & f || b >= f) && Object.keys(y.O).every(c => y.O[c](e[s]))
                                ? e.splice(s--, 1)
                                : (t = !1, f < b && (b = f));
                        if (t) {
                            r.splice(d--, 1);
                            var n = a();
                            void 0 !== n && (c = n);
                        }
                    }
                    return c;
                };
                var l = { 999: 0 };
                y.O.j = c => 0 === l[c];
                var p = (c, e) => {
                    var a, f, [d, b, t] = e, s = 0;
                    if (d.some(c => 0 !== l[c])) {
                        for (a in b) y.o(b, a) && (y.m[a] = b[a]);
                        if (t) var r = t(y);
                    }
                    for (c && c(e); s < d.length; s++) f = d[s], y.o(l, f) && l[f] && l[f][0](), l[f] = 0;
                    return y.O(r);
                };
                var v = self.testJsonp = self.testJsonp || [];
                v.forEach(p.bind(null, 0));
                v.push = p.bind(null, v.push.bind(v));
            })();

            self.testJsonp.push([
                [88237],
                {
                    379924(e, t, i) {
                        i.d(t, { OA: () => fn, val: () => x });
                        let x = 42;
                        function fn() { return "ok"; }
                    }
                }
            ]);

            // 2. Tagged template + String.raw + class fields + default derived ctor + object rest + Proxy + Node.contains
            function tag(s, ...vals) { return s.raw.join("|") + ":" + vals.join(","); }
            var tagged = tag`a\nb${10}c${20}`;
            class Base { x = 1; constructor(v) { this.v = v; } }
            class Sub extends Base { y = 2; }
            var sub = new Sub(7);
            var { a, ...rest } = { a: 1, b: 2, c: 3 };
            var pr = new Proxy({ k: 5 }, { get(t, k) { return t[k] * 2; } });
            var parent = document.getElementById("p");
            var child = document.getElementById("c");
            var inp = document.getElementById("inp");
            var desc = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value");
            var inpVal = desc && desc.get ? desc.get.call(inp) : "NO_DESC";
            log.push([tagged, sub.x, sub.y, sub.v, a, rest.b, rest.c, pr.k, parent.contains(child), child.contains(parent), inpVal].join("/"));
            log.join(" || ");
        "#;

        let res = rt.eval_script(script).expect("webpack5 + modern ES script");
        let s = rt.val_to_string(&res);
        assert_eq!(
            s,
            r"811343:ok:42 || a\nb|c|:10,20/1/2/7/1/2/3/10/true/false/init"
        );
    }

    #[test]
    fn test_es2022_symbols_class_scope_labels_and_web_apis() {
        let doc = parse_html(
            r#"<!doctype html><html><body><svg id="s"></svg><textarea id="ta">hi</textarea></body></html>"#,
        );
        let url = Url::parse("https://example.com/app").unwrap();
        let mut rt = JsRuntime::new(doc, url, HttpClient::new());

        let script = r##"
            // 1. First-class ES6 Symbol primitive & non-enumerability
            var sym = Symbol.for("react.fragment");
            var obj = { a: 1 };
            obj[sym] = 99;
            var symOk = (typeof sym === "symbol")
                && (Symbol.keyFor(sym) === "react.fragment")
                && (Object.keys(obj).join(",") === "a")
                && (Object.getOwnPropertySymbols(obj).length === 1)
                && (obj[sym] === 99);

            // 2. ECMA-262 §14.3.2.1 `var` without initializer must not clobber existing binding
            var enumVal = (function() {
                (n = s || (s = {})).Pop = "POP";
                var n, s;
                return s.Pop;
            })();

            // 3. Function.length & Function.name (used by Svelte stores / React)
            function sampleFn(a, b, c = 1) { return a + b + c; }
            var fnMeta = sampleFn.name + ":" + sampleFn.length;

            // 4. Labeled blocks (`break label;`)
            var lbl = 0;
            outer: {
                lbl = 1;
                if (lbl === 1) break outer;
                lbl = 999;
            }

            // 5. Named class expression inner lexical scope & static inheritance
            var clsVal = (function(e) {
                class Base { static tag() { return "base"; } }
                var Sub = class e extends Base {
                    constructor(v) { super(); this.v = v; }
                    static make(v) { return new e(v); }
                };
                return Sub.make(7).v + ":" + Sub.tag() + ":" + e.outer;
            })({ outer: "ok" });

            // 6. RegExp split (with captures) & replace callback + Unicode escapes
            var sp = "a  b\tc".split(/\s+/).join("|");
            var rep = "foo12bar34".replace(/(\d+)/g, function(m, d) { return "[" + (+d * 2) + "]"; });
            var uni = /\u{1F600}/u.test("\u{1F600}");

            // 7. TypedArray.from & Object.hasOwn / propertyIsEnumerable
            var taArr = Array.from(Uint8Array.from([3, 4, 5])).join(",");
            var hasOwnOk = Object.hasOwn(obj, "a") && obj.propertyIsEnumerable("a");

            // 8. Web Platform APIs (GlobalEventHandlers, NS attrs, Selection, Audio, WebSocket, crypto, performance, sessionStorage)
            var onInputInDoc = ("oninput" in document) && ("onclick" in document);
            var svg = document.getElementById("s");
            svg.setAttributeNS("http://www.w3.org/1999/xlink", "xlink:href", "#icon");
            var nsAttr = svg.getAttributeNS("http://www.w3.org/1999/xlink", "href");
            var textarea = document.getElementById("ta");
            textarea.setSelectionRange(0, 2);
            var audio = new Audio();
            var ac = new AudioContext();
            var ws = new WebSocket("ws://127.0.0.1:9/ws");
            var sel = window.getSelection();
            var uuid = crypto.randomUUID();
            sessionStorage.setItem("k", "v");
            sessionStorage.removeItem("k");
            var ssGone = sessionStorage.getItem("k") === null;
            var perfOk = typeof performance.timing.navigationStart === "number" && performance.timeOrigin > 0;
            history.replaceState({ p: 1 }, "", "/app");
            var histOk = history.state && history.state.p === 1;

            [
                symOk, enumVal, fnMeta, lbl, clsVal, sp, rep, uni,
                taArr, hasOwnOk, onInputInDoc, nsAttr,
                textarea.selectionEnd, typeof audio.canPlayType, ac.state, ws.readyState,
                sel.isCollapsed, uuid.length === 36, ssGone, perfOk, histOk
            ].join(" | ");
        "##;

        let res = rt.eval_script(script).expect("ES2022 + Web APIs test");
        assert_eq!(
            rt.val_to_string(&res),
            "true | POP | sampleFn:2 | 1 | 7:base:ok | a|b|c | foo[24]bar[68] | true | 3,4,5 | true | true | #icon | 2 | function | suspended | 0 | true | true | true | true | true"
        );
    }

    fn new_test_rt(html: &str) -> JsRuntime {
        let doc = parse_html(html);
        let url = Url::parse("https://example.com/app").unwrap();
        JsRuntime::new(doc, url, HttpClient::new())
    }

    #[test]
    fn test_deep_chains_iterative_no_nesting_error() {
        let mut rt = new_test_rt("<!doctype html><html><body></body></html>");

        // 1. 600-deep `if / else if / else` chain.
        let mut ifelse = String::from("function pickIf(n) {\n");
        for i in 0..600 {
            if i == 0 {
                ifelse.push_str(&format!("if (n === {i}) return {i};\n"));
            } else {
                ifelse.push_str(&format!("else if (n === {i}) return {i};\n"));
            }
        }
        ifelse.push_str("else return -1;\n}\n[pickIf(0), pickIf(300), pickIf(599), pickIf(999)].join(',');");
        let res = rt.eval_script(&ifelse).expect("600-deep else-if chain");
        assert_eq!(rt.val_to_string(&res), "0,300,599,-1");

        // 2. 600-deep right-recursive chained ternary (`a ? b : c ? d : ...`).
        let mut tern = String::from("function pickTern(n) { return ");
        for i in 0..600 {
            tern.push_str(&format!("n === {i} ? {i} : "));
        }
        tern.push_str("-1; }\n[pickTern(0), pickTern(300), pickTern(599), pickTern(999)].join(',');");
        let res = rt.eval_script(&tern).expect("600-deep ternary chain");
        assert_eq!(rt.val_to_string(&res), "0,300,599,-1");

        // 3. 1200-deep binary, logical (||, &&, ??), and comma chains.
        let add_chain = format!("({});", vec!["1"; 1200].join("+"));
        let res = rt.eval_script(&add_chain).expect("1200-deep addition chain");
        assert_eq!(rt.val_to_string(&res), "1200");

        let mut or_chain = vec!["0"; 1199];
        or_chain.push("1200");
        let res = rt
            .eval_script(&format!("({});", or_chain.join("||")))
            .expect("1200-deep || chain");
        assert_eq!(rt.val_to_string(&res), "1200");

        let mut and_chain = vec!["1"; 1199];
        and_chain.push("1199");
        let res = rt
            .eval_script(&format!("({});", and_chain.join("&&")))
            .expect("1200-deep && chain");
        assert_eq!(rt.val_to_string(&res), "1199");

        let mut nullish_chain = vec!["null"; 1199];
        nullish_chain.push("77");
        let res = rt
            .eval_script(&format!("({});", nullish_chain.join("??")))
            .expect("1200-deep ?? chain");
        assert_eq!(rt.val_to_string(&res), "77");

        let mut comma_chain = vec!["0"; 1199];
        comma_chain.push("42");
        let res = rt
            .eval_script(&format!("({});", comma_chain.join(",")))
            .expect("1200-deep comma chain");
        assert_eq!(rt.val_to_string(&res), "42");

        // 4. 1000-deep right-chained assignment (`v0 = v1 = ... = 77`).
        let mut decls = String::from("var ");
        let mut assign = String::new();
        for i in 0..1000 {
            if i > 0 {
                decls.push(',');
            }
            decls.push_str(&format!("v{i}"));
            assign.push_str(&format!("v{i} = "));
        }
        decls.push_str(";\n");
        assign.push_str("77;\n[v0, v500, v999].join(',');");
        let res = rt
            .eval_script(&format!("{decls}{assign}"))
            .expect("1000-deep assignment chain");
        assert_eq!(rt.val_to_string(&res), "77,77,77");

        // 5. 1000-deep postfix member chain (`o.a.a...v`) and optional chain (`o?.a?.a...?.v`).
        let mut member = String::from("var o = { v: 123 }; o.a = o; o");
        let mut opt = String::from("o");
        for _ in 0..1000 {
            member.push_str(".a");
            opt.push_str("?.a");
        }
        member.push_str(".v");
        opt.push_str("?.v");
        let res = rt
            .eval_script(&format!("{member} + ':' + ({opt});"))
            .expect("1000-deep member + optional chain");
        assert_eq!(rt.val_to_string(&res), "123:123");
    }

    #[test]
    fn test_deep_genuine_nesting_up_to_300_and_clean_cap() {
        let mut rt = new_test_rt("<!doctype html><html><body></body></html>");

        // 300 nested parens
        let parens = format!("{}42{}", "(".repeat(300), ")".repeat(300));
        let res = rt.eval_script(&parens).expect("300 nested parens");
        assert_eq!(rt.val_to_string(&res), "42");

        // 300 nested blocks
        let blocks = format!("var out = 0; {}out = 99;{} out;", "{".repeat(300), "}".repeat(300));
        let res = rt.eval_script(&blocks).expect("300 nested blocks");
        assert_eq!(rt.val_to_string(&res), "99");

        // 300 nested object literals
        let mut obj = String::from("var deep = ");
        for _ in 0..300 {
            obj.push_str("{a:");
        }
        obj.push('7');
        for _ in 0..300 {
            obj.push('}');
        }
        obj.push_str("; var cur = deep; for (var i = 0; i < 300; i++) cur = cur.a; cur;");
        let res = rt.eval_script(&obj).expect("300 nested object literals");
        assert_eq!(rt.val_to_string(&res), "7");

        // 300 nested arrow IIFEs
        let mut iife = String::new();
        for _ in 0..300 {
            iife.push_str("(() => ");
        }
        iife.push_str("123");
        for _ in 0..300 {
            iife.push_str(")()");
        }
        let res = rt.eval_script(&iife).expect("300 nested arrow IIFEs");
        assert_eq!(rt.val_to_string(&res), "123");

        // Exceeding MAX_NESTING_DEPTH (1024) must fail cleanly without stack overflow.
        let too_deep = format!("{}1{}", "(".repeat(1200), ")".repeat(1200));
        let err = pre_parse_script(&too_deep).expect_err("1200 nested parens must fail cleanly");
        assert!(
            err.contains("Maximum JavaScript nesting depth exceeded"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn test_pre_parse_script_multithreaded_and_error_events() {
        let sources = vec![
            "var shared = 10; function bump(x) { return shared + x; }".to_string(),
            "class Counter { constructor(n) { this.n = n; } inc() { return ++this.n; } } var c = new Counter(bump(5));".to_string(),
            "c.inc() + c.inc();".to_string(),
            "function broken( { return 1;".to_string(),
        ];

        let handles: Vec<_> = sources
            .into_iter()
            .map(|src| std::thread::spawn(move || pre_parse_script(&src)))
            .collect();
        let mut parsed: Vec<Result<PreParsedScript, String>> = handles
            .into_iter()
            .map(|h| h.join().expect("pre_parse worker thread"))
            .collect();

        let mut rt = new_test_rt("<!doctype html><html><body></body></html>");
        rt.eval_script(
            r#"
            window.__errs = [];
            window.addEventListener("error", function(e) {
                window.__errs.push(String(e.message || ""));
            });
            "#,
        )
        .expect("install error listener");

        let p0 = parsed.remove(0).expect("script 0 parsed");
        let p1 = parsed.remove(0).expect("script 1 parsed");
        let p2 = parsed.remove(0);
        let p3 = parsed.remove(0);

        rt.eval_pre_parsed(p0).expect("eval script 0");
        rt.eval_pre_parsed(p1).expect("eval script 1");
        let sum = rt.eval_pre_parsed_result(p2).expect("eval script 2");
        assert_eq!(rt.val_to_string(&sum), "33");

        // Syntax error delivered through `eval_pre_parsed_result` must log once without double
        // `SyntaxError: SyntaxError:` and dispatch a `window` `error` `ErrorEvent`.
        let err = rt
            .eval_pre_parsed_result(p3)
            .expect_err("syntax error script must fail");
        assert!(
            err.contains("SyntaxError") || err.contains("syntax error"),
            "expected syntax error, got {err}"
        );
        assert!(
            rt.console
                .iter()
                .any(|m| m.text.starts_with("Uncaught SyntaxError:")),
            "expected Uncaught SyntaxError console entry, got: {:?}",
            rt.console
        );
        assert!(
            !rt.console
                .iter()
                .any(|m| m.text.contains("SyntaxError: SyntaxError:")),
            "duplicate SyntaxError prefix found in console: {:?}",
            rt.console
        );

        // Runtime uncaught error must also dispatch `window` `error` `ErrorEvent`.
        let _ = rt.eval_script("nonExistentGlobalVarForTest + 1;");
        let errs = rt
            .eval_script("window.__errs.length + '|' + window.__errs[0] + '|' + window.__errs[1]")
            .expect("read error events");
        let err_str = rt.val_to_string(&errs);
        assert!(err_str.starts_with("2|"), "expected 2 error events, got {err_str}");
        assert!(err_str.contains("SyntaxError"), "missing SyntaxError event: {err_str}");
        assert!(
            err_str.contains("ReferenceError"),
            "missing ReferenceError event: {err_str}"
        );

        // Compile-time RangeError delivered via `eval_pre_parsed_result` must surface
        // as `RangeError` (NEVER `SyntaxError: RangeError:`) in both console and ErrorEvent.
        rt.console.clear();
        let range_err = rt
            .eval_pre_parsed_result(Err(String::from(
                "RangeError: JavaScript AST memory limit exceeded",
            )))
            .expect_err("pre-parsed RangeError must fail");
        assert!(
            range_err.starts_with("RangeError:") && !range_err.contains("SyntaxError:"),
            "expected clean RangeError, got: {range_err}"
        );
        assert!(
            rt.console
                .iter()
                .any(|m| m.text == "Uncaught RangeError: JavaScript AST memory limit exceeded"),
            "expected exact Uncaught RangeError console entry, got: {:?}",
            rt.console
        );
        assert!(
            !rt.console
                .iter()
                .any(|m| m.text.contains("SyntaxError: RangeError:")),
            "double SyntaxError: RangeError: prefix found in console: {:?}",
            rt.console
        );
        let range_evt = rt
            .eval_script("window.__errs[window.__errs.length - 1]")
            .expect("read RangeError ErrorEvent");
        assert_eq!(
            rt.val_to_string(&range_evt),
            "Uncaught RangeError: JavaScript AST memory limit exceeded"
        );
    }

    #[test]
    fn test_shape_and_member_ic_invalidation_semantics() {
        let mut rt = new_test_rt("<!doctype html><html><body></body></html>");
        let script = r#"
            function make(i) {
                return { a: i, b: i + 1, c: i + 2 };
            }
            // Warm monomorphic read & write ICs on shared shape.
            var total = 0;
            for (var i = 0; i < 64; i++) {
                var o = make(i);
                o.b = o.a * 2;
                total += o.b + o.c - o.a;
            }
            // Expected per iter: 2i + (i+2) - i = 2i + 2; sum_{0..63} = 2*(63*64/2) + 128 = 4160.

            // Property delete invalidates shape -> reads fall back to prototype.
            var proto = { a: 777 };
            var x = Object.create(proto);
            x.a = 10;
            function readA(obj) { return obj.a; }
            var r1 = readA(x);
            delete x.a;
            var r2 = readA(x);

            // Redefining own data slot as accessor must bypass stale data IC.
            var acc = { v: 1 };
            function readV(obj) { return obj.v; }
            function writeV(obj, val) { obj.v = val; }
            var v1 = readV(acc);
            var backed = 10;
            Object.defineProperty(acc, "v", {
                get: function() { return backed * 3; },
                set: function(n) { backed = n + 1; },
                configurable: true
            });
            writeV(acc, 5);
            var v2 = readV(acc);

            // Non-writable property write must fail cleanly (strict throws TypeError, sloppy ignores).
            var frozen = Object.freeze({ k: 42 });
            function writeKSloppy(o, v) { o.k = v; }
            function writeKStrict(o, v) { "use strict"; o.k = v; }
            writeKSloppy(frozen, 99);
            var strictThrew = false;
            try { writeKStrict(frozen, 99); } catch (e) { strictThrew = e instanceof TypeError; }

            // Dynamic host object (history.state) must never be mis-cached across mutations.
            function readState(h) { return h.state ? h.state.step : -1; }
            history.replaceState({ step: 1 }, "", "/s1");
            var hs1 = readState(history);
            history.replaceState({ step: 2 }, "", "/s2");
            var hs2 = readState(history);

            [total, r1, r2, v1, v2, frozen.k, strictThrew, hs1, hs2].join("|");
        "#;
        let res = rt.eval_script(script).expect("shape + IC invalidation test");
        assert_eq!(rt.val_to_string(&res), "4160|10|777|1|18|42|true|1|2");
    }

    #[test]
    fn test_constructable_stylesheet_adopted_stylesheets_and_dialog() {
        let mut rt = new_test_rt(
            r#"<!doctype html><html><body><div id="host"></div><dialog id="dlg">hi</dialog></body></html>"#,
        );
        let script = r#"
            var s1 = new CSSStyleSheet();
            s1.replaceSync("body { color: red; }");
            var idx = s1.insertRule("p { margin: 0; }", 1);
            document.adoptedStyleSheets = [s1];

            var host = document.getElementById("host");
            var sr = host.attachShadow({ mode: "open" });
            var s2 = new CSSStyleSheet();
            s2.replaceSync(":host { display: block; }");
            sr.adoptedStyleSheets = [s2];

            var asyncOk = false;
            s2.replace(":host { padding: 4px; }").then(function(resolved) {
                asyncOk = (resolved === s2);
            });

            var dlg = document.getElementById("dlg");
            var closedFired = false;
            dlg.addEventListener("close", function() { closedFired = true; });
            dlg.showModal();
            var openWhileModal = dlg.open;
            dlg.close("saved");

            [
                idx,
                document.adoptedStyleSheets.length,
                document.adoptedStyleSheets[0] === s1,
                sr.adoptedStyleSheets.length,
                sr.adoptedStyleSheets[0] === s2,
                openWhileModal,
                dlg.open,
                dlg.returnValue,
                closedFired
            ].join("|");
        "#;
        let res = rt.eval_script(script).expect("CSSStyleSheet + dialog test");
        // `close` is queued as a task (Chrome 159), so it has not fired yet
        // when `close()` returns.
        assert_eq!(rt.val_to_string(&res), "1|1|true|1|true|true|false|saved|false");

        rt.drain_microtasks();
        let async_ok = rt.eval_script("asyncOk").expect("check replace() promise");
        assert_eq!(rt.val_to_string(&async_ok), "true");

        rt.tick_timers_and_raf();
        let closed_fired = rt.eval_script("closedFired").expect("check close event");
        assert_eq!(rt.val_to_string(&closed_fired), "true");

        let all_adopted = rt.doc.all_adopted_stylesheets();
        assert_eq!(all_adopted.len(), 2, "expected doc + shadow adopted sheets");
        let adopted_texts: Vec<String> = all_adopted
            .iter()
            .map(|(nid, _)| rt.doc.text_content(*nid))
            .collect();
        assert!(
            adopted_texts
                .iter()
                .any(|css| css.contains("body { color: red; }") && css.contains("p { margin: 0; }")),
            "document adopted stylesheet missing expected CSS: {adopted_texts:?}"
        );
        assert!(
            adopted_texts
                .iter()
                .any(|css| css.contains(":host { padding: 4px; }")),
            "shadow root adopted stylesheet did not update on replace(): {adopted_texts:?}"
        );
    }

    #[test]
    fn test_join_dense_fast_path_semantics() {
        let mut rt = new_test_rt("<!doctype html><html><body></body></html>");
        let script = r#"
            var out = [];
            out.push([1, "a", true, null, undefined, 2.5, ""].join("-"));
            out.push([1, 2, 3].join());
            out.push([].join("|"));
            out.push(new Array(3).join("x"));
            out.push([1, , 3].join(","));
            out.push(["😀", "é", "x"].join("|"));

            var extra = [1, 2, 3];
            extra.note = "kept";
            out.push(extra.join("|"));

            var mutated = [1, 2];
            mutated[0] = { toString() { mutated[1] = "changed"; return "first"; } };
            out.push(mutated.join("-"));

            var getter = ["a"];
            Object.defineProperty(getter, "1", {
                get() { getter.push("pushed"); return "b"; },
                enumerable: true,
                configurable: true
            });
            getter.push("c");
            out.push(getter.join(","));
            out.push(getter.length);

            var cyclic = [1];
            cyclic.push(cyclic);
            out.push(cyclic.join(","));

            var nested = [1, [2, 3], 4];
            out.push(nested.join(","));

            out.push("ok");
            out.join(";");
        "#;
        let res = rt.eval_script(script).expect("join semantics");
        assert_eq!(
            rt.val_to_string(&res),
            "1-a-true---2.5-;1,2,3;;xx;1,,3;😀|é|x;1|2|3;first-changed;a,b,c;4;1,;1,2,3,4;ok"
        );
    }

    #[test]
    fn test_map_set_order_and_fxhash_table() {
        let mut rt = new_test_rt("<!doctype html><html><body></body></html>");
        let script = r#"
            var m = new Map([["a", 1], ["b", 2]]);
            m.set("a", 3);
            var keys1 = Array.from(m.keys()).join(",");
            var vals1 = Array.from(m.values()).join(",");
            m.delete("b");
            m.set("c", 4);
            var entries = Array.from(m.entries()).map(function(e) { return e[0] + ":" + e[1]; }).join(",");
            var s = new Set([1, 2, 3]);
            s.delete(2);
            s.add(2);
            var order = Array.from(s.values()).join(",");
            [keys1, vals1, entries, order].join("|");
        "#;
        let res = rt.eval_script(script).expect("Map/Set table semantics");
        assert_eq!(rt.val_to_string(&res), "a,b|3,2|a:3,c:4|1,3,2");
    }

    #[test]
    fn test_loop_header_and_lexical_env_reuse() {
        let mut rt = new_test_rt("<!doctype html><html><body></body></html>");
        let script = r#"
            var out = [];
            var closures = [];
            for (let i = 0; i < 3; i++) closures.push(function() { return i; });
            out.push(closures.map(function(f) { return f(); }).join(","));

            var evalClosures = [];
            for (let i = 0; i < 3; i++) evalClosures.push(eval("(function(){return i})"));
            out.push(evalClosures.map(function(f) { return f(); }).join(","));

            var ofClosures = [];
            for (const x of [1, 2, 3]) ofClosures.push(function() { return x; });
            out.push(ofClosures.map(function(f) { return f(); }).join(","));

            var sum = 0;
            for (const x of [4, 5, 6]) sum += x;
            out.push(sum);

            var blockClosures = [];
            for (var b = 0; b < 3; b++) {
                let q = b * 2;
                blockClosures.push(function() { return q; });
            }
            out.push(blockClosures.map(function(f) { return f(); }).join(","));

            var count = 0;
            for (var i = 0; i < 5; i++) { if (i === 2) i = "x"; count++; }
            out.push(count);

            var arr = [1, 2, 3], total = 0;
            for (var i = 0; i < arr.length; i++) {
                total += arr[i];
                if (i === 1) arr = [1, 2, 3, 4, 5];
            }
            out.push(total);

            var down = 0;
            for (var i = 3; i !== 0; i--) down += i;
            out.push(down);

            var up = 0;
            for (var i = 0; i <= 3; i += 1) up += i;
            out.push(up);

            var step = 0;
            for (var i = 5; i > 0; i -= 2) step += i;
            out.push(step);

            var varClosures = [];
            for (var i = 0; i < 3; i++) varClosures.push(function() { return i; });
            out.push(varClosures.map(function(f) { return f(); }).join(","));

            function outer() {
                var n = 3;
                function inner() {
                    var s = 0;
                    for (var i = 0; i < n; i++) {
                        if (i === 0) n = 1;
                        s++;
                    }
                    return s;
                }
                return inner();
            }
            out.push(outer());

            var codes = 0;
            for (var i = 0; i < "abc".length; i++) codes += "abc".charCodeAt(i);
            out.push(codes);
            out.join("|");
        "#;
        let res = rt.eval_script(script).expect("loop semantics");
        assert_eq!(
            rt.val_to_string(&res),
            "0,1,2|0,1,2|1,2,3|15|0,2,4|3|15|6|6|9|3,3,3|1|294"
        );
    }

    #[test]
    fn test_ident_cache_leaf_functions_and_global_bindings() {
        let mut rt = new_test_rt("<!doctype html><html><body></body></html>");
        let script = r#"
            var out = [];
            var gv = 1;
            function readGv() { return gv; }
            gv = 2;
            window.gv = 3;
            out.push(readGv());
            window.gv = 4;
            out.push(readGv());

            implicitGlobal = 5;
            function readImplicit() { return implicitGlobal; }
            out.push(readImplicit());
            Object.defineProperty(window, "implicitGlobal", {
                get: function() { return 9; },
                configurable: true
            });
            out.push(readImplicit());
            delete window.implicitGlobal;
            out.push(typeof implicitGlobal);

            function leaf(x) { return x * 2; }
            out.push(leaf(21));

            function mkAdder(x) { return function(y) { return x + y; }; }
            var add5 = mkAdder(5);
            out.push(add5(3));

            function retThis() { return this; }
            var obj = { f: retThis, x: 42 };
            out.push(obj.f() === obj);
            out.push(retThis() === globalThis);

            var arrow = (v) => v + 1;
            out.push(arrow(41));

            function withArgs() { return arguments.length; }
            out.push(withArgs(1, 2, 3));

            function fact(n) { return n <= 1 ? 1 : n * fact(n - 1); }
            out.push(fact(6));

            function withLocal(a) { var z = (a + 1) | 0; return z; }
            out.push(withLocal(10));

            var loopSum = 0;
            for (var li = 0; li < 5; li++) loopSum += li;
            out.push(loopSum);
            out.join("|");
        "#;
        let res = rt.eval_script(script).expect("ident/leaf/global semantics");
        assert_eq!(
            rt.val_to_string(&res),
            "3|4|5|9|undefined|42|8|true|true|42|3|720|11|10"
        );
    }

    #[test]
    fn test_parser_backtracking_arrows_and_destructuring() {
        let mut rt = new_test_rt("<!doctype html><html><body></body></html>");
        let script = r#"
            var out = [];
            const add = (a, b = 1) => a + b;
            out.push(add(2));
            out.push(add(2, 3));
            const dbl = x => x * 2;
            out.push(dbl(4));
            var mk = (a) => (b) => a + b;
            out.push(mk(1)(2));
            out.push(((1 + 2) * 3));

            var obj = { a: 1, b: 2 }, a = 0, b = 0;
            ({ a, b } = obj);
            out.push(a + b);
            var arr = [1, 2, 3], first = 0, rest = [];
            [first, ...rest] = arr;
            out.push(first + ":" + rest.join(","));

            var sum = 0;
            for (const [x, y] of [[1, 2], [3, 4]]) sum += x * y;
            out.push(sum);
            var k = 0;
            for (var i = 0; i < 3; i++) {}
            out.push(i);
            var t = 0;
            for (let i2 = 0; i2 < 3; i2++) { let q = i2 * 2; t += q; }
            out.push(t);
            function destruct({ a = 5, b }, [c, d]) { return a + b + c + d; }
            out.push(destruct({ b: 2 }, [1, 1]));
            function* gen() { yield 1; yield* [2, 3]; }
            out.push(Array.from(gen()).join(""));
            class C { static x = 2; y = 3; m() { return this.y; } }
            out.push(C.x + new C().m());
            var outer = 0;
            loop: for (var i3 = 0; i3 < 3; i3++) {
                for (var j3 = 0; j3 < 3; j3++) {
                    if (j3 === 1) continue loop;
                    outer++;
                }
            }
            out.push(outer);
            out.join("|");
        "#;
        let res = rt.eval_script(script).expect("parser backtracking semantics");
        assert_eq!(
            rt.val_to_string(&res),
            "3|5|8|3|9|3|1:2,3|14|3|6|9|123|5|3"
        );
        assert!(super::parser::parse_script("var f = x
=> x;").is_err());
        assert!(super::parser::parse_script("[...a, b] = [1, 2];").is_err());
        assert!(super::parser::parse_script("({ a }) = 1;").is_err());
    }

    #[test]
    fn test_global_cache_redefinition_and_slot_index_stability() {
        let mut rt = new_test_rt("<!doctype html><html><body></body></html>");
        let script = r#"
            var out = [];
            var gx = 1;
            function rgx() { return gx; }
            out.push(rgx());
            Object.defineProperty(window, "gx", { value: 7, writable: true });
            out.push(rgx());
            gx = 8;
            out.push(rgx());

            ig1 = 1; ig2 = 2; ig3 = 3;
            function rig() { return ig2 + "," + ig3; }
            out.push(rig());
            delete window.ig1;
            out.push(rig());
            out.push(typeof ig1);

            var big = { };
            for (var n = 0; n < 64; n++) big["k" + n] = n;
            var sum = 0;
            for (var k in big) sum += big[k];
            out.push(sum);
            delete big.k10;
            out.push(big.k63);
            out.join("|");
        "#;
        let res = rt.eval_script(script).expect("global cache + promoted slots");
        assert_eq!(
            rt.val_to_string(&res),
            "1|7|8|2,3|2,3|undefined|2016|63"
        );
    }

    #[test]
    fn test_tiny_functions_native_fast_path_and_ascii_join() {
        let mut rt = new_test_rt("<!doctype html><html><body></body></html>");
        let script = r#"
            var out = [];
            function noop() {}
            out.push(String(noop()));
            function side(x) { sideResult = x + 1; }
            var sideReturn = side(4);
            out.push(String(sideReturn));
            out.push(sideResult);
            function mk(y) { return function() { return y; }; }
            var getter = mk(7);
            out.push(getter());
            var calls = 0;
            function touch(x) { calls += x; }
            touch(3);
            out.push(calls);
            var ev = eval;
            out.push(ev("2+3"));
            out.push(parseInt("42"));
            var threw = false;
            try { Map(); } catch (e) { threw = /requires new/.test(String(e)); }
            out.push(threw);
            out.push(["a", "b", "c"].join("|"));
            out.push(["", "", ""].join("-"));
            out.push(["a", "b"].join(""));
            out.push(["é", "b"].join("-"));
            out.join(";");
        "#;
        let res = rt.eval_script(script).expect("tiny functions and native dispatch");
        assert_eq!(
            rt.val_to_string(&res),
            "undefined;undefined;5;7;3;5;42;true;a|b|c;--;ab;é-b"
        );
    }

    #[test]
    fn test_json_fast_integer_and_string_paths() {
        let mut rt = new_test_rt("<!doctype html><html><body></body></html>");
        let script = r#"
            var out = [];
            out.push(Object.is(JSON.parse("-0"), -0));
            out.push(JSON.parse("18446744073709551615") === 18446744073709552000);
            out.push(JSON.parse("9007199254740993") === 9007199254740992);
            out.push(JSON.parse("1.5e3"));
            var bs = String.fromCharCode(92);
            out.push(JSON.parse('"plain' + bs + 'u0041"') === "plainA");
            out.push(JSON.parse('"a' + bs + 'tb"').charCodeAt(1) === 9);
            var bad1 = false;
            try { JSON.parse("01"); } catch (e) { bad1 = true; }
            var bad2 = false;
            try { JSON.parse("1e"); } catch (e) { bad2 = true; }
            var bad3 = false;
            try { JSON.parse('"bad' + String.fromCharCode(10) + 'line"'); } catch (e) { bad3 = true; }
            out.push(bad1, bad2, bad3);
            out.push(JSON.stringify(JSON.parse('{"a":[1,2,3],"b":"x"}')));
            out.join("|");
        "#;
        let res = rt.eval_script(script).expect("JSON fast paths");
        assert_eq!(
            rt.val_to_string(&res),
            "true|true|true|1500|true|true|true|true|true|{\"a\":[1,2,3],\"b\":\"x\"}"
        );
    }

    #[test]
    fn test_dom_member_ic_invalidation() {
        let mut rt = new_test_rt("<!doctype html><html><body></body></html>");
        let script = r#"
            var out = [];
            var el = document.createElement("div");
            el.className = "item 1";
            document.body.appendChild(el);
            function read() { return el.className; }
            function readMethod() { return el.getAttribute("class"); }
            for (var i = 0; i < 50; i++) { read(); readMethod(); }
            out.push(read(), readMethod());

            Object.defineProperty(Element.prototype, "className", {
                get: function() { return "patched"; },
                configurable: true
            });
            out.push(read());

            Element.prototype.getAttribute = function() { return "custom"; };
            out.push(readMethod());

            Object.defineProperty(el, "className", { value: "own", configurable: true });
            out.push(el.className);

            var el2 = document.createElement("div");
            el2.className = "orig";
            document.body.appendChild(el2);
            function read2() { return el2.className; }
            for (i = 0; i < 50; i++) read2();
            Object.setPrototypeOf(el2, { get className() { return "changed"; } });
            out.push(read2());
            out.join("|");
        "#;
        let res = rt.eval_script(script).expect("DOM member cache invalidation");
        assert_eq!(
            rt.val_to_string(&res),
            "item 1|item 1|patched|custom|own|changed"
        );
    }

    #[test]
    fn test_json_simd_string_scan_paths() {
        let mut rt = new_test_rt("<!doctype html><html><body></body></html>");
        let script = r#"
            var out = [];
            var long = "x".repeat(200);
            var parsed = JSON.parse('"' + long + '"');
            out.push(parsed.length, parsed === long);
            var bs = String.fromCharCode(92);
            var text = "a".repeat(100) + bs + "u0042" + "b".repeat(100);
            var escaped = JSON.parse('"' + text + '"');
            out.push(escaped.length, escaped.charCodeAt(100), escaped.length === 201);
            var badControl = false;
            try {
                JSON.parse('"' + "a".repeat(100) + String.fromCharCode(1) + "b".repeat(100) + '"');
            } catch (e) { badControl = true; }
            out.push(badControl);
            var badQuote = false;
            try {
                JSON.parse('"' + "a".repeat(100) + '"' + 'tail"');
            } catch (e) { badQuote = true; }
            out.push(badQuote);
            // Long string with a trailing escape after the 32-byte vector loop.
            var tail = "z".repeat(97) + bs + "n";
            var tailParsed = JSON.parse('"' + tail + '"');
            out.push(tailParsed.length, tailParsed.charCodeAt(97));
            out.join("|");
        "#;
        let res = rt.eval_script(script).expect("JSON SIMD string scanning");
        assert_eq!(rt.val_to_string(&res), "200|true|201|66|true|true|true|98|10");
    }

    #[test]
    fn test_for_of_bindings_and_deep_postfix_chains() {
        let mut rt = new_test_rt("<!doctype html><html><body></body></html>");
        let script = r#"
            var out = [];
            var total = 0;
            for (var v of [1, 2, 3, 4]) total += v;
            out.push(total, v);
            var fns = [];
            for (let x of [5, 6, 7]) fns.push(function() { return x; });
            out.push(fns.map(function(f) { return f(); }).join(","));
            var pairs = 0;
            for (const [a, b] of [[1, 2], [3, 4]]) pairs += a * 10 + b;
            out.push(pairs);
            var obj = { f: function() { return obj; } };
            var cur = obj;
            var chain = obj;
            for (var i = 0; i < 120; i++) chain = chain.f();
            out.push(chain === obj);
            out.join("|");
        "#;
        let res = rt.eval_script(script).expect("for-of bindings");
        assert_eq!(rt.val_to_string(&res), "10|4|5,6,7|46|true");

        let mut deep = String::from("var o={}; o.x=o; var r=o");
        for _ in 0..1200 {
            deep.push_str(".x");
        }
        deep.push_str("; r=o===r; r;");
        let res = rt.eval_script(&deep).expect("deep member chain");
        assert_eq!(rt.val_to_string(&res), "true");
    }

    #[test]
    fn test_loop_header_hot_paths_with_closures_and_mutations() {
        let mut rt = new_test_rt("<!doctype html><html><body></body></html>");
        let script = r#"
            var out = [];
            var fns = [];
            for (let i = 0; i < 40; i++) {
                let q = i * 2;
                fns.push(function() { return q; });
            }
            out.push(fns[0]() + "," + fns[20]() + "," + fns[39]());

            var shared = [];
            for (var k = 0; k < 40; k++) shared.push(function() { return k; });
            out.push(shared[0]() + "," + shared[39]());

            var count = 0;
            for (var i = 0; i < 100; i++) { if (i === 50) i = "x"; count++; }
            out.push(count);

            var arr = [];
            for (var j = 0; j < 20; j++) arr.push(j);
            var sum = 0;
            for (var t = 0; t < arr.length; t++) {
                sum += arr[t];
                if (t === 5) arr.length = 10;
            }
            out.push(sum);

            var total = 0;
            for (let z = 0; z < 40; z++) {
                if (z === 20) continue;
                total += z;
            }
            out.push(total);

            var g = 0;
            for (g = 0; g < 30; g++) {
                if (g === 15) {
                    Object.defineProperty(window, "g", { value: 100, writable: true });
                }
            }
            out.push(g, window.g);

            var text = "abcdefghij".repeat(5);
            var bits = 0;
            for (var b = 0; b < text.length; b++) bits += text.charCodeAt(b) & 1;
            out.push(bits, text.length);
            out.join("|");
        "#;
        let res = rt.eval_script(script).expect("hot loop header paths");
        assert_eq!(
            rt.val_to_string(&res),
            "0,40,78|40,40|51|45|760|101|101|25|50"
        );
    }

    #[test]
    fn test_using_disposal_and_eval_ident_cache_invalidation() {
        let mut rt = new_test_rt("<!doctype html><html><body></body></html>");
        let script = r#"
            var log = [];
            function cleanup() {
                using a = { [Symbol.dispose]() { log.push("a"); } };
                using b = { [Symbol.dispose]() { log.push("b"); } };
                return "ok";
            }
            var r = cleanup();
            var x = 10;
            function shadow(flag) {
                if (flag) eval("var x=1");
                return x;
            }
            var first = shadow(false);
            var second = shadow(true);
            [r, log.join(""), first, second].join(",");
        "#;
        let res = rt.eval_script(script).expect("using disposal + eval shadow");
        assert_eq!(rt.val_to_string(&res), "ok,ba,10,1");

        // Repeated top-level parses exercise pointer-keyed identifier caches
        // whose AST nodes are freed and potentially reused by later scripts.
        for _ in 0..64 {
            let v = rt
                .eval_script("var a = Object.freeze([3,1,2]); a.join('')")
                .unwrap();
            assert_eq!(rt.val_to_string(&v), "312");
            let v = rt
                .eval_script("var keys = a => Object.keys(a).join(''); keys([9,8,7,6])")
                .unwrap();
            assert_eq!(rt.val_to_string(&v), "0123");
        }
    }

    #[test]
    fn test_x64_threaded_vm_loops_and_deopt_correctness() {
        let mut rt = new_test_rt("<!doctype html><html><body></body></html>");
        let script = r#"
            // 1. Integer sum (for + while)
            function sumFor(n) { let s = 0; for (let i = 1; i <= n; ++i) s += i; return s; }
            function sumWhile(n) { let s = 0, i = 1; while (i <= n) { s += i; i++; } return s; }

            // 2. TypedArray xorshift fill + sum
            function byteStream(len, state) {
                var out = new Uint8Array(len);
                for (let i = 0; i < len; ++i) {
                    state ^= state << 13;
                    state ^= state >> 17;
                    state ^= state << 5;
                    out[i] = state & 255;
                }
                let s = 0;
                for (let i = 0; i < len; ++i) s += out[i];
                return s;
            }

            // 3. Dense Array reads + store-forwarding writes
            var dense = [];
            for (var j = 0; j < 1024; j++) dense.push(j);
            var denseSum = 0;
            for (var i = 0; i < 16384; i++) { denseSum += dense[i & 1023]; }

            var rw = [];
            for (var j = 0; j < 128; j++) rw.push(0);
            var rwSum = 0;
            for (var i = 0; i < 4096; i++) {
                rw[i & 127] = i;
                rwSum += rw[i & 127];
            }

            // 4. Deopt / bailout correctness: non-numeric element mid-array + out-of-bounds read + early break
            var mixed = [1, 2, 3, "4", 5];
            var mixedOut = 0;
            for (var i = 0; i < mixed.length; i++) mixedOut = mixedOut + mixed[i];

            var small = [10, 20];
            var oob = 0;
            for (var i = 0; i < 3; i++) oob += small[i];

            var early = 0;
            for (var i = 0; i < 100; i++) {
                if (i === 10) break;
                early += i;
            }

            [
                sumFor(10000),
                sumWhile(10000),
                byteStream(2048, 372055) > 0,
                denseSum,
                rwSum,
                rw[127],
                mixedOut,
                Number.isNaN(oob),
                early
            ].join("|");
        "#;
        let res = rt.eval_script(script).expect("threaded VM loops + deopt test");
        assert_eq!(
            rt.val_to_string(&res),
            "50005000|50005000|true|8380416|8386560|4095|645|true|45"
        );
    }

    #[test]
    fn portable_kernels_mode_selects_expected_backends_for_scanners_json_and_numeric_vm() {
        assert_eq!(is_portable_kernels(), cfg!(feature = "portable-kernels"));
        if is_portable_kernels() {
            assert!(
                ferrum_platform::js_kernels::is_portable_mode(),
                "ferrum_js/portable-kernels must enable ferrum_platform/portable-js-kernels"
            );
        }
        if ferrum_platform::js_kernels::is_portable_mode() {
            assert_eq!(active_scanner_backend(), KernelBackend::Portable);
            assert!(!ferrum_platform::js_kernels::has_avx2());
            assert!(!ferrum_platform::js_kernels::has_neon());
            assert!(!ferrum_platform::js_kernels::has_simd_scanners());
            assert!(!ferrum_platform::js_vm::has_native_x64_vm());
            assert!(!uses_native_vm());
            assert_eq!(active_numeric_vm_backend(), NumericVmBackend::Portable);
        }

        let expected_vm =
            ferrum_platform::js_vm::has_native_x64_vm() && !cfg!(feature = "portable-kernels");
        assert_eq!(uses_native_vm(), expected_vm);
        assert_eq!(
            active_numeric_vm_backend(),
            if expected_vm {
                NumericVmBackend::Win64Asm
            } else {
                NumericVmBackend::Portable
            }
        );

        if cfg!(feature = "portable-kernels") {
            assert_eq!(active_scanner_backend(), KernelBackend::Portable);
            assert!(!uses_native_vm());
            assert_eq!(active_numeric_vm_backend(), NumericVmBackend::Portable);
            assert!(!ferrum_platform::js_kernels::has_avx2());
            assert!(!ferrum_platform::js_kernels::has_neon());
        } else {
            let expected_scanner = if ferrum_platform::js_kernels::has_avx2() {
                KernelBackend::Avx2
            } else if ferrum_platform::js_kernels::has_neon() {
                KernelBackend::Neon
            } else {
                KernelBackend::Portable
            };
            assert_eq!(active_scanner_backend(), expected_scanner);
        }

        // Exercise lexer scanners, JSON.parse, and hot numeric bytecode loops end-to-end
        // under whichever backend (default or portable-kernels) is active.
        let doc = parse_html("<!DOCTYPE html><html><body></body></html>");
        let url = Url::parse("https://ferrum.local/portable-check").unwrap();
        let mut rt = JsRuntime::new(doc, url, HttpClient::new());
        rt.reset_numeric_bytecode_stats();
        let script = r#"
            const longIdentifierNameAcrossSixtyFourByteAvx2BoundaryForLexerCheck = 42;
            const parsed = JSON.parse('{"k":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaé€😀bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}');
            function runNumeric() {
                var arr = new Float64Array(256);
                for (var j = 0; j < 256; j++) {
                    arr[j] = j * 1.5;
                }
                var acc = 0;
                for (var i = 0; i < 4096; i++) {
                    acc += arr[i & 255];
                }
                return acc;
            }
            `${longIdentifierNameAcrossSixtyFourByteAvx2BoundaryForLexerCheck}|${parsed.k.length}|${runNumeric()}`;
        "#;
        let out = rt.eval_script(script).expect("end-to-end portable check");
        assert_eq!(rt.val_to_string(&out), "42|76|783360");
        let (entries, chunks, iters, _) = rt.numeric_bytecode_stats();
        assert!(
            entries > 0 && chunks > 0 && iters > 0,
            "numeric loop must enter bytecode path (not Plan::one) in both default and portable-kernels modes: stats=({entries}, {chunks}, {iters})"
        );
    }

    #[test]
    fn gc_releases_zombie_slot_buffers_beyond_retained_pool() {
        let mut rt = new_test_rt("<!doctype html><html><body></body></html>");
        // Allocate >5000 temporary objects with properties AND >5000 temporary closure scopes,
        // then pin one tail object & closure so neither `heap` nor `envs` can truncate.
        rt.eval_script(
            r#"
            (function () {
                var tmp = [];
                for (var i = 0; i < 5200; i++) {
                    tmp.push({ a: i, b: i + 1, c: i + 2 });
                }
                window.__pinObj = { sentinel: 99 };
                tmp = null;

                var fns = [];
                for (var j = 0; j < 5200; j++) {
                    (function (x) {
                        var y = x + 1;
                        fns.push(function () { return x + y; });
                    })(j);
                }
                window.__pinFn = (function (k) {
                    var m = k * 2;
                    return function () { return k + m; };
                })(14);
                fns = null;
            })();
            "#,
        )
        .expect("allocate and drop objects + scopes");

        let peak_cap = rt.heap.capacity();
        rt.collect_garbage();
        let after_cap = rt.heap.capacity();

        let dead_objs = rt.heap.iter().filter(|o| !o.alive).count();
        let retained_dead_obj_bufs = rt
            .heap
            .iter()
            .filter(|o| !o.alive && o.props.capacity() > 0)
            .count();
        let retained_dead_env_bufs = rt
            .envs
            .iter()
            .filter(|e| !e.live && (!e.bindings.is_small() || e.bindings.capacity() > 0))
            .count();
        assert!(
            after_cap < peak_cap,
            "wholly dead arena pages should be released: peak={peak_cap} after={after_cap}"
        );
        assert!(
            dead_objs <= 8192,
            "dead slots must stay confined to pages hosting live objects, got {dead_objs}"
        );
        assert!(
            retained_dead_obj_bufs <= 4096,
            "dead object Slots buffers should be capped at 4096, got {retained_dead_obj_bufs}"
        );
        assert!(
            retained_dead_env_bufs <= 4096,
            "dead env Slots buffers should be capped at 4096, got {retained_dead_env_bufs}"
        );
        let check = rt
            .eval_script("window.__pinObj.sentinel + ':' + window.__pinFn()")
            .expect("pinned values remain intact");
        assert_eq!(rt.val_to_string(&check), "99:42");
    }

    #[test]
    fn console_log_is_bounded_and_preserves_latest_entries() {
        let mut rt = new_test_rt("<!doctype html><html><body></body></html>");
        rt.eval_script(
            r#"
            for (var i = 0; i < 4600; i++) {
                console.log("msg-" + i);
            }
            for (var j = 0; j < 4300; j++) {
                console.count("c-" + j);
                console.time("t-" + j);
            }
            "#,
        )
        .expect("console spam");
        assert!(
            rt.console.len() <= crate::vm::MAX_CONSOLE_ENTRIES,
            "console log must stay bounded at {}, got {}",
            crate::vm::MAX_CONSOLE_ENTRIES,
            rt.console.len()
        );
        assert!(
            rt.console.last().is_some_and(|e| e.text == "c-4299: 1"),
            "latest console entry must be retained, got {:?}",
            rt.console.last()
        );
        assert!(rt.console_counts.len() <= crate::vm::MAX_CONSOLE_ENTRIES);
        assert!(rt.console_timers.len() <= crate::vm::MAX_CONSOLE_ENTRIES);
    }

    #[test]
    fn es6_hoist_plan_and_coroutine_code_cache_preserve_semantics() {
        let mut rt = new_test_rt("<!doctype html><html><body></body></html>");
        let out = rt
            .eval_script(
                r#"
                "use strict";
                function es6(a, b) {
                    const c = a + b;
                    let tdz = false;
                    class Box { constructor(v) { this.v = v; } }
                    var v = helper(c);
                    function helper(x) { return x * 2; }
                    if (c > 0) {
                        function blockOnly() { return 99; }
                        tdz = blockOnly() === 99;
                    }
                    return new Box(v).v + (tdz ? 1 : 0);
                }
                function tdzCheck() {
                    try { return x; } catch (e) { let x = 1; return e.name; }
                }
                function defParam(a = 5) {
                    var a;
                    const b = a + 1;
                    return b;
                }
                function* gen(n) {
                    const base = n * 10;
                    yield base + 1;
                    yield base + 2;
                }
                async function asyncAdd(x) {
                    const y = await Promise.resolve(x + 3);
                    return y * 2;
                }
                let sum = 0;
                for (let i = 0; i < 8; i++) {
                    sum += es6(i, 1);
                }
                let gsum = 0;
                for (let i = 0; i < 4; i++) {
                    const it = gen(i);
                    gsum += it.next().value + it.next().value;
                }
                window.__asyncOut = 0;
                asyncAdd(4).then(v => { window.__asyncOut += v; });
                asyncAdd(10).then(v => { window.__asyncOut += v; });
                `${sum}|${tdzCheck()}|${defParam()}|${defParam(9)}|${gsum}`;
                "#,
            )
            .expect("es6 hoist and coroutine eval");
        rt.drain_microtasks();
        let async_out = rt.eval_script("window.__asyncOut").unwrap();
        assert_eq!(rt.val_to_string(&out), "80|ReferenceError|6|10|132");
        assert_eq!(rt.val_to_string(&async_out), "40");
    }

    #[test]
    fn dom_ic_with_react_expandos_and_noop_classlist_and_style_only_gcss() {
        let mut rt = new_test_rt(
            "<!doctype html><html><body><div id='card' class='a b' style='width:100px;height:40px;color:rgb(1,2,3)'>Hi</div></body></html>",
        );
        rt.flush_layout();
        rt.dom_mutated = false;

        // 1. DOM IC works even when React-style expando properties exist on the wrapper.
        let ic_res = rt
            .eval_script(
                r#"
                var el = document.getElementById('card');
                el['__reactFiber$xyz'] = { tag: 5 };
                el['__reactProps$xyz'] = { onClick: null };
                var ok = 0;
                for (var i = 0; i < 16; i++) {
                    if (el.tagName === 'DIV' && el.nodeType === 1 && el['__reactFiber$xyz'].tag === 5) {
                        ok++;
                    }
                }
                ok;
                "#,
            )
            .expect("DOM IC with expandos");
        assert_eq!(rt.val_to_string(&ic_res), "16");

        // 2. No-op classList.add / remove must NOT bump dirty_generation or set dom_mutated,
        // while still delivering MutationObserver attribute records per WHATWG DOM.
        let gen_before = rt.doc.dirty_generation;
        rt.dom_mutated = false;
        rt.eval_script(
            r#"
            window.__muts = 0;
            var mo = new MutationObserver(recs => { window.__muts += recs.length; });
            mo.observe(el, { attributes: true });
            el.classList.add('a');
            el.classList.remove('not-present');
            "#,
        )
        .expect("no-op classList");
        rt.drain_microtasks();
        assert_eq!(rt.doc.dirty_generation, gen_before);
        assert!(!rt.dom_mutated);
        let muts = rt.eval_script("window.__muts").unwrap();
        assert_eq!(rt.val_to_string(&muts), "2");

        // 3. Layout-independent getComputedStyle(el).color updates styles WITHOUT flushing layout.
        let color_res = rt
            .eval_script(
                r#"
                el.style.color = 'rgb(10, 20, 30)';
                getComputedStyle(el).color;
                "#,
            )
            .expect("style-only getComputedStyle");
        assert_eq!(rt.val_to_string(&color_res), "rgb(10, 20, 30)");
        assert!(
            rt.pending_layout(),
            "style-only getComputedStyle(color) must not run full layout"
        );
        // Subsequent geometry read still flushes layout cleanly.
        let w = rt
            .eval_script("document.getElementById('card').offsetWidth")
            .expect("offsetWidth");
        assert_eq!(rt.val_to_string(&w), "100");
        assert!(!rt.pending_layout());
    }

    #[test]
    fn selector_cache_holds_over_64_queries_with_bounded_eviction() {
        let mut rt = new_test_rt("<!doctype html><html><body><div id='a' class='x'></div></body></html>");
        rt.eval_script(
            r#"
            for (let i = 0; i < 600; i++) {
                document.querySelector('.q' + i);
            }
            "#,
        )
        .expect("selector queries");
        let n = rt.dom_queries.len();
        assert!(
            n > 64 && n <= 512,
            "selector cache must retain >64 entries with bounded eviction <=512, got {n}"
        );
    }

    #[test]
    fn computed_style_serializes_clear_min_size_and_gap_defaults() {
        let mut rt = new_test_rt(
            r#"<!doctype html><html><body>
                <div id="block">b</div>
                <div id="flex" style="display:flex"><div id="flexitem">f</div></div>
                <div id="grid" style="display:grid"><div id="griditem">g</div></div>
                <div id="auto" style="min-width:auto;min-height:auto">a</div>
                <div id="clearboth" style="clear:both">c</div>
                <div id="gapmixed" style="gap:5px 24px">g</div>
                <div id="gapcol" style="column-gap:24px">gc</div>
                <div id="gapzero" style="gap:0">gz</div>
                <div id="gapnormal" style="gap:normal">gn</div>
                <div id="bordered" style="border-bottom:2px inset rgb(1, 2, 3)">bd</div>
                <div id="uniform" style="border:2px solid rgb(1, 2, 3)">u</div>
                <div id="mixedborder" style="border-top:1px solid red;border-right:2px solid red;border-bottom:1px solid red;border-left:1px solid red">m</div>
                <input id="inp">
            </body></html>"#,
        );
        let out = rt
            .eval_script(
                r#"
                const gs = id => getComputedStyle(document.getElementById(id));
                const block = gs('block');
                const flexitem = gs('flexitem');
                const griditem = gs('griditem');
                const auto = gs('auto');
                const mixed = gs('gapmixed');
                const col = gs('gapcol');
                const zero = gs('gapzero');
                const normal = gs('gapnormal');
                [
                    block.clear, block.minWidth, block.minHeight,
                    block.gap, block.rowGap, block.columnGap,
                    flexitem.minWidth, flexitem.minHeight,
                    griditem.minWidth, griditem.minHeight,
                    auto.minWidth, auto.minHeight,
                    gs('clearboth').clear,
                    mixed.gap, mixed.rowGap, mixed.columnGap,
                    col.gap, col.rowGap, col.columnGap,
                    zero.gap, zero.rowGap, zero.columnGap,
                    normal.gap, normal.rowGap, normal.columnGap,
                    gs('bordered').borderBottom, gs('bordered').borderBottomStyle,
                    gs('bordered').borderTopStyle, gs('bordered').border,
                    block.border,
                    gs('uniform').border, gs('uniform').borderTop,
                    gs('uniform').borderWidth, gs('uniform').borderStyle,
                    gs('uniform').borderColor,
                    gs('mixedborder').border,
                    gs('inp').border, gs('inp').borderWidth, gs('inp').borderStyle
                ].join('|')
                "#,
            )
            .expect("computed style serialization query");
        assert_eq!(
            rt.val_to_string(&out),
            "none|0px|0px|normal|normal|normal|auto|auto|auto|auto|0px|0px|both|\
5px 24px|5px|24px|normal 24px|normal|24px|0px|0px|0px|normal|normal|normal|\
2px inset rgb(1, 2, 3)|inset|none||0px none rgb(0, 0, 0)|\
2px solid rgb(1, 2, 3)|2px solid rgb(1, 2, 3)|2px|solid|rgb(1, 2, 3)||\
2px inset rgb(118, 118, 118)|2px|inset"
        );
    }
}
