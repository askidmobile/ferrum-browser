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
}
