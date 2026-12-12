//! Scratch-built ES6+ JavaScript Engine with Live DOM, Events, TypedArrays,
//! Promises / `async`-`await`, HTML5 Canvas 2D, WebGL 1/2, and WebAssembly APIs.

pub mod ast;
pub mod dom_traversal_range;
pub mod lexer;
pub mod parser;
pub mod regexp;
pub mod value;
pub mod vm;
pub mod web_apis;

pub use value::{ConsoleEntry, JsVal, LogLevel, ObjId};
pub use vm::JsRuntime;
pub use web_apis::{dispatch_dom_event, wrap_dom_node, DomEventInit};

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
            var ws = new WebSocket("wss://example.com/ws");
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
            "true | POP | sampleFn:2 | 1 | 7:base:ok | a|b|c | foo[24]bar[68] | true | 3,4,5 | true | true | #icon | 2 | function | suspended | 3 | true | true | true | true | true"
        );
    }
}
