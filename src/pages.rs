//! Built-in internal `about:*` pages, `view-source:` syntax viewer, error pages,
//! and live interactive WebGL 3D & compiled binary WebAssembly showcases.

mod start;
mod library;
use crate::i18n::{Language, format_download_size};
use crate::storage::BrowserStorage;
use ferrum_net::{base64, HttpClient};

/// Version of this build, shown on the start page and `about:ferrum`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Author's website (`homepage` in `Cargo.toml`).
pub const WEBSITE_URL: &str = env!("CARGO_PKG_HOMEPAGE");

/// Source repository (`repository` in `Cargo.toml`); `about:help` opens its issue form.
pub const REPOSITORY_URL: &str = env!("CARGO_PKG_REPOSITORY");

/// Short identifier of the project license; kept in step with `LICENSE` by a test.
pub const LICENSE_ID: &str = "MITNC-1.0";

/// Address without scheme, `www.` and trailing slash, as shown in link text.
fn host_label(url: &str) -> String {
    url.trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_start_matches("www.")
        .trim_end_matches('/')
        .to_owned()
}

fn format_passwords_page(storage: &BrowserStorage, dark_mode: bool) -> (String, String) {
    let entries = if storage.incognito {
        Vec::new()
    } else {
        storage.passwords.list_all()
    };
    let bg = if dark_mode { "#101114" } else { "#f3f4f6" };
    let fg = if dark_mode { "#f5f6f8" } else { "#111827" };
    let muted = if dark_mode { "#aeb3bd" } else { "#4b5563" };
    let card = if dark_mode { "#1d1f24" } else { "#ffffff" };
    let border = if dark_mode { "#343946" } else { "#d1d5db" };
    let ks = if crate::storage::passwords::PasswordStore::is_keystore_supported() {
        "Windows DPAPI (активен)"
    } else {
        "не поддерживается на этой платформе"
    };
    let mut rows = String::new();
    if entries.is_empty() {
        rows.push_str(r#"<p class="muted">Сохранённых паролей нет.</p>"#);
    } else {
        for e in &entries {
            rows.push_str(&format!(
                r#"<div class="card"><strong>{}</strong> <span class="muted">{}</span></div>"#,
                escape_html(&e.origin),
                escape_html(&e.username),
            ));
        }
    }
    let html = format!(
        r#"<!doctype html><html lang="ru"><meta charset="utf-8"><title>Пароли — Ferrum</title>
<style>body{{margin:5% auto;max-width:680px;padding:24px;background:{bg};color:{fg};font:14px/1.55 system-ui,sans-serif;}}
.card{{background:{card};border:1px solid {border};border-radius:10px;padding:10px 14px;margin:8px 0;}}
.muted{{color:{muted};}}</style>
<h1>Менеджер паролей</h1>
<p class="muted">Хранилище ключей: {ks}. Открытые пароли никогда не выводятся в HTML.</p>
{rows}<p><a href="about:home">На главную</a></p></html>"#
    );
    (String::from("Пароли — Ferrum"), html)
}

pub fn generate_internal_page(
    url_str: &str,
    path: &str,
    storage: &BrowserStorage,
    http: &HttpClient,
    dark_mode: bool,
) -> (String, String) {
    let lang = storage.settings.language;
    let s = lang.strings();
    let page = path.trim().to_ascii_lowercase();
    match page.as_str() {
        "webgl" => (
            format!("{} — Ferrum", s.webgl_title),
            page_webgl(dark_mode, lang),
        ),
        "wasm" => (
            format!("{} — Ferrum", s.wasm_title),
            page_wasm(dark_mode, lang),
        ),
        "demo" => (
            format!("{} — Ferrum", s.demo_title),
            page_demo(dark_mode, lang),
        ),
        "bookmarks" | "history" | "downloads" | "cache" | "settings" | "ferrum" | "help" => {
            library::view(&page, storage, http, dark_mode)
        }
        "invalid-url" => (
            format!("{} — Ferrum", s.invalid_url_title),
            format!(
                r#"<!doctype html><html lang="{lang_code}" dir="{dir}"><meta charset="utf-8">
                <title>{title}</title><style>{vars}
                body {{ margin: 12% auto; padding: 32px; max-width: 560px; background: var(--bg);
                        color: var(--text); font: 16px/1.6 var(--font-ui); }}
                h1 {{ font: 700 36px/44px var(--font-heading); }}
                a {{ color: var(--link) }}</style>
                <h1>{title}</h1>
                <p>{desc}</p>
                <a href="about:home">{home}</a></html>"#,
                lang_code = lang.code(),
                dir = lang.dir(),
                title = escape_html(s.invalid_url_title),
                vars = theme_vars(dark_mode),
                desc = escape_html(s.invalid_url_desc),
                home = escape_html(s.nav_home),
            ),
        ),
        "blank" => (String::from("about:blank"), String::from("<html><body></body></html>")),
        "pdf" => crate::pdf::build_welcome_html(dark_mode),
        "extensions" => crate::extensions::format_extensions_page(&BrowserStorage::data_dir(), dark_mode),
        "updates" => crate::updater::format_updates_page(&BrowserStorage::data_dir(), dark_mode),
        "passwords" => format_passwords_page(storage, dark_mode),
        _ => {
            let _ = url_str;
            (
                format!("{} — Ferrum Browser", s.new_tab),
                start::home(storage, dark_mode),
            )
        }
    }
}

fn theme_vars(dark: bool) -> &'static str {
    if dark {
        r#"
        :root {
            --bg: #101114;
            --surface: #1d1f24;
            --surface-2: #2b2f36;
            --border: #41444d;
            --line: #2f3139;
            --text: #f5f6f8;
            --muted: #aeb3bd;
            --accent: #de103e;
            --accent-2: #ff7890;
            --link: #ff7890;
            --focus: #ff526f;
            --selection: #620b20;
            --hover: #2b2f36;
            --ok: #3fbf8a;
            --warning: #ffaa5a;
            --danger: #ff6e78;
            --primary: #de103e;
            --on-primary: #ffffff;
            --font-ui: "Roboto","Segoe UI",Arial,sans-serif;
            --font-heading: "Montserrat","Roboto","Segoe UI",Arial,sans-serif;
            --font-mono: "JetBrains Mono",Consolas,"Courier New",monospace;
        }
        "#
    } else {
        r#"
        :root {
            --bg: #f1f2f5;
            --surface: #ffffff;
            --surface-2: #e5e7ec;
            --border: #ccd0d8;
            --line: #e5e7ec;
            --text: #202227;
            --muted: #565d68;
            --accent: #de103e;
            --accent-2: #ad0d34;
            --link: #ad0d34;
            --focus: #ad0d34;
            --selection: #fadbe1;
            --hover: #e5e7ec;
            --ok: #167f57;
            --warning: #b45f0a;
            --danger: #c4222a;
            --primary: #de103e;
            --on-primary: #ffffff;
            --font-ui: "Roboto","Segoe UI",Arial,sans-serif;
            --font-heading: "Montserrat","Roboto","Segoe UI",Arial,sans-serif;
            --font-mono: "JetBrains Mono",Consolas,"Courier New",monospace;
        }
        "#
    }
}

fn page_webgl(dark: bool, lang: Language) -> String {
    let vars = theme_vars(dark);
    let s = lang.strings();
    let arrow = if lang.is_rtl() { "→" } else { "←" };
    let tpl = r##"<!DOCTYPE html>
<html lang="__LANG__" dir="__DIR__">
<head>
<meta charset="utf-8">
<title>__TITLE__ — Ferrum</title>
<style>
__VARS__
* { box-sizing: border-box; }
body {
    margin: 0;
    padding: 24px;
    background-color: var(--bg);
    color: var(--text);
    font-family: var(--font-ui);
}
.wrap { max-width: 920px; margin: 0 auto; }
.topbar {
    display: flex;
    justify-content: space-between;
    align-items: center;
    margin-bottom: 14px;
}
.topbar a { color: var(--link); text-decoration: none; font-size: 14px; }
.panel {
    background-color: var(--surface);
    border: 1px solid var(--border);
    border-radius: 16px;
    padding: 18px;
}
.controls {
    display: flex;
    gap: 10px;
    margin-bottom: 14px;
    flex-wrap: wrap;
}
.btn {
    padding: 7px 14px;
    border-radius: 8px;
    border: 1px solid var(--border);
    background-color: var(--surface-2);
    color: var(--text);
    font-weight: 600;
    cursor: pointer;
}
.btn-primary {
    background-color: var(--primary);
    color: var(--on-primary);
    border: none;
}
.stats {
    margin-left: auto;
    font-family: var(--font-mono);
    font-size: 13px;
    color: var(--ok);
    padding: 7px 10px;
}
[dir="rtl"] .stats {
    margin-left: 0;
    margin-right: auto;
}
.stage {
    text-align: center;
}
canvas {
    border-radius: 12px;
    border: 1px solid var(--border);
    background-color: #090d16;
}
.hint {
    margin-top: 10px;
    font-size: 13px;
    color: var(--muted);
}
</style>
</head>
<body>
<div class="wrap">
    <div class="topbar">
        <h2 style="margin:0;">__HEADING__</h2>
        <a href="about:home">__ARROW__ __HOME__</a>
    </div>
    <div class="panel">
        <div class="controls">
            <button class="btn btn-primary" id="btnCube">__BTN_CUBE__</button>
            <button class="btn" id="btnCrystal">__BTN_CRYSTAL__</button>
            <button class="btn" id="btnWave">__BTN_WAVE__</button>
            <button class="btn" id="btnWire" data-solid="__MODE_SOLID__" data-wire="__MODE_WIRE__">__MODE_SOLID__</button>
            <button class="btn" id="btnPause">__BTN_PAUSE__</button>
            <span class="stats" id="fpsBox" dir="ltr">__READY__</span>
        </div>
        <div class="stage">
            <canvas id="glCanvas" width="460" height="300"></canvas>
        </div>
        <div class="hint">__HINT__</div>
    </div>
</div>

<script>
const canvas = document.getElementById('glCanvas');
const gl = canvas.getContext('webgl2');
const fpsBox = document.getElementById('fpsBox');

const vsMesh = `
    precision mediump float;
    attribute vec3 a_pos;
    attribute vec3 a_norm;
    attribute vec3 a_col;
    uniform mat4 u_mvp;
    uniform mat4 u_model;
    varying vec3 v_norm;
    varying vec3 v_col;
    void main() {
        v_norm = mat3(u_model) * a_norm;
        v_col = a_col;
        gl_Position = u_mvp * vec4(a_pos, 1.0);
    }
`;
const fsMesh = `
    precision mediump float;
    varying vec3 v_norm;
    varying vec3 v_col;
    uniform vec3 u_light;
    void main() {
        vec3 n = normalize(v_norm);
        vec3 l = normalize(u_light);
        float diff = max(dot(n, l), 0.0);
        vec3 viewDir = vec3(0.0, 0.0, 1.0);
        vec3 refl = reflect(-l, n);
        float spec = pow(max(dot(viewDir, refl), 0.0), 16.0) * 0.45;
        vec3 color = v_col * (0.24 + 0.76 * diff) + vec3(spec);
        gl_FragColor = vec4(clamp(color, 0.0, 1.0), 1.0);
    }
`;

const vsQuad = `
    attribute vec2 a_uv;
    varying vec2 v_uv;
    void main() {
        v_uv = a_uv;
        gl_Position = vec4(a_uv, 0.0, 1.0);
    }
`;
const fsQuad = `
    precision mediump float;
    varying vec2 v_uv;
    uniform float u_time;
    void main() {
        vec2 p = v_uv * 2.2;
        float r = length(p);
        float a = atan(p.y, p.x);
        float w1 = sin(r * 7.0 - u_time * 3.2 + sin(a * 4.0));
        float w2 = cos(p.x * 4.0 + u_time * 1.7) * sin(p.y * 4.0 - u_time * 1.3);
        vec3 c1 = vec3(0.12, 0.45, 0.98);
        vec3 c2 = vec3(0.92, 0.25, 0.65);
        vec3 col = mix(c1, c2, w1 * 0.5 + 0.5) + vec3(0.18, 0.35, 0.25) * w2;
        col *= 1.15 - r * 0.28;
        gl_FragColor = vec4(clamp(col, 0.0, 1.0), 1.0);
    }
`;

function buildProgram(vsSrc, fsSrc) {
    const vs = gl.createShader(gl.VERTEX_SHADER);
    gl.shaderSource(vs, vsSrc);
    gl.compileShader(vs);
    const fs = gl.createShader(gl.FRAGMENT_SHADER);
    gl.shaderSource(fs, fsSrc);
    gl.compileShader(fs);
    const p = gl.createProgram();
    gl.attachShader(p, vs);
    gl.attachShader(p, fs);
    gl.linkProgram(p);
    return p;
}

const meshProg = buildProgram(vsMesh, fsMesh);
const quadProg = buildProgram(vsQuad, fsQuad);

function makeCubeVertices() {
    const faces = [
        [[0,0,1],  [0.23,0.51,0.96], [[-1,-1,1],[1,-1,1],[1,1,1],[-1,1,1]]],
        [[0,0,-1], [0.94,0.27,0.27], [[1,-1,-1],[-1,-1,-1],[-1,1,-1],[1,1,-1]]],
        [[0,1,0],  [0.06,0.73,0.51], [[-1,1,1],[1,1,1],[1,1,-1],[-1,1,-1]]],
        [[0,-1,0], [0.96,0.62,0.04], [[-1,-1,-1],[1,-1,-1],[1,-1,1],[-1,-1,1]]],
        [[1,0,0],  [0.55,0.36,0.96], [[1,-1,1],[1,-1,-1],[1,1,-1],[1,1,1]]],
        [[-1,0,0], [0.08,0.72,0.83], [[-1,-1,-1],[-1,-1,1],[-1,1,1],[-1,1,-1]]]
    ];
    const out = [];
    for (const [n, c, q] of faces) {
        for (const idx of [0, 1, 2, 0, 2, 3]) {
            const p = q[idx];
            out.push(p[0]*0.85, p[1]*0.85, p[2]*0.85, n[0], n[1], n[2], c[0], c[1], c[2]);
        }
    }
    return new Float32Array(out);
}

function makeCrystalVertices() {
    const top = [0, 1.25, 0], bot = [0, -1.25, 0];
    const ring = [[1,0,0], [0,0,-1], [-1,0,0], [0,0,1]];
    const cols = [[0.25,0.65,1.0], [0.65,0.35,0.98], [0.1,0.85,0.65], [0.98,0.45,0.35]];
    const out = [];
    function pushTri(a, b, c, col) {
        const ux = b[0]-a[0], uy = b[1]-a[1], uz = b[2]-a[2];
        const vx = c[0]-a[0], vy = c[1]-a[1], vz = c[2]-a[2];
        const nx = uy*vz - uz*vy, ny = uz*vx - ux*vz, nz = ux*vy - uy*vx;
        for (const p of [a, b, c]) {
            out.push(p[0], p[1], p[2], nx, ny, nz, col[0], col[1], col[2]);
        }
    }
    for (let i = 0; i < 4; i++) {
        const p0 = ring[i], p1 = ring[(i + 1) % 4];
        pushTri(top, p1, p0, cols[i]);
        pushTri(bot, p0, p1, cols[(i + 1) % 4]);
    }
    return new Float32Array(out);
}

const cubeData = makeCubeVertices();
const crystalData = makeCrystalVertices();
const quadData = new Float32Array([-1,-1, 1,-1, 1,1, -1,-1, 1,1, -1,1]);

const vboCube = gl.createBuffer();
gl.bindBuffer(gl.ARRAY_BUFFER, vboCube);
gl.bufferData(gl.ARRAY_BUFFER, cubeData, gl.STATIC_DRAW);

const vboCrystal = gl.createBuffer();
gl.bindBuffer(gl.ARRAY_BUFFER, vboCrystal);
gl.bufferData(gl.ARRAY_BUFFER, crystalData, gl.STATIC_DRAW);

const vboQuad = gl.createBuffer();
gl.bindBuffer(gl.ARRAY_BUFFER, vboQuad);
gl.bufferData(gl.ARRAY_BUFFER, quadData, gl.STATIC_DRAW);

function mat4Mul(a, b) {
    const o = new Float32Array(16);
    for (let col = 0; col < 4; col++) {
        for (let row = 0; row < 4; row++) {
            o[col*4 + row] =
                a[row]*b[col*4] + a[4+row]*b[col*4+1] + a[8+row]*b[col*4+2] + a[12+row]*b[col*4+3];
        }
    }
    return o;
}

function mat4Perspective(fov, aspect, near, far) {
    const f = 1.0 / Math.tan(fov * 0.5);
    const nf = 1.0 / (near - far);
    return new Float32Array([
        f / aspect, 0, 0, 0,
        0, f, 0, 0,
        0, 0, (far + near) * nf, -1,
        0, 0, (2 * far * near) * nf, 0
    ]);
}

function mat4RotXY(rx, ry, tz) {
    const cx = Math.cos(rx), sx = Math.sin(rx);
    const cy = Math.cos(ry), sy = Math.sin(ry);
    const rotY = new Float32Array([cy,0,-sy,0, 0,1,0,0, sy,0,cy,0, 0,0,0,1]);
    const rotX = new Float32Array([1,0,0,0, 0,cx,sx,0, 0,-sx,cx,0, 0,0,0,1]);
    const m = mat4Mul(rotX, rotY);
    m[14] = tz;
    return m;
}

let mode = 0;
let wireframe = false;
let paused = false;
let rotX = 0.45, rotY = 0.65;
let dragging = false, lastX = 0, lastY = 0;
let frames = 0, lastFpsTime = performance.now();

canvas.addEventListener('mousedown', (e) => {
    dragging = true;
    lastX = e.clientX;
    lastY = e.clientY;
});
window.addEventListener('mouseup', () => { dragging = false; });
window.addEventListener('mousemove', (e) => {
    if (!dragging) return;
    rotY += (e.clientX - lastX) * 0.012;
    rotX += (e.clientY - lastY) * 0.012;
    lastX = e.clientX;
    lastY = e.clientY;
});

document.getElementById('btnCube').onclick = () => { mode = 0; };
document.getElementById('btnCrystal').onclick = () => { mode = 1; };
document.getElementById('btnWave').onclick = () => { mode = 2; };
document.getElementById('btnWire').onclick = (e) => {
    wireframe = !wireframe;
    e.target.textContent = e.target.getAttribute(wireframe ? 'data-wire' : 'data-solid');
};
document.getElementById('btnPause').onclick = () => { paused = !paused; };

const proj = mat4Perspective(0.85, canvas.width / canvas.height, 0.2, 20.0);

function renderFrame(now) {
    if (!paused && !dragging) {
        rotY += 0.022;
        rotX += 0.011;
    }

    gl.viewport(0, 0, canvas.width, canvas.height);
    gl.clearColor(0.05, 0.07, 0.12, 1.0);

    if (mode === 2) {
        gl.disable(gl.DEPTH_TEST);
        gl.clear(gl.COLOR_BUFFER_BIT);
        gl.useProgram(quadProg);
        gl.bindBuffer(gl.ARRAY_BUFFER, vboQuad);
        const loc = gl.getAttribLocation(quadProg, 'a_uv');
        gl.enableVertexAttribArray(loc);
        gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0);
        gl.uniform1f(gl.getUniformLocation(quadProg, 'u_time'), now * 0.001);
        gl.drawArrays(gl.TRIANGLES, 0, 6);
    } else {
        gl.enable(gl.DEPTH_TEST);
        gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
        gl.useProgram(meshProg);

        const buf = mode === 0 ? vboCube : vboCrystal;
        const count = mode === 0 ? 36 : 24;
        gl.bindBuffer(gl.ARRAY_BUFFER, buf);

        const lp = gl.getAttribLocation(meshProg, 'a_pos');
        const ln = gl.getAttribLocation(meshProg, 'a_norm');
        const lc = gl.getAttribLocation(meshProg, 'a_col');
        gl.enableVertexAttribArray(lp);
        gl.vertexAttribPointer(lp, 3, gl.FLOAT, false, 36, 0);
        gl.enableVertexAttribArray(ln);
        gl.vertexAttribPointer(ln, 3, gl.FLOAT, false, 36, 12);
        gl.enableVertexAttribArray(lc);
        gl.vertexAttribPointer(lc, 3, gl.FLOAT, false, 36, 24);

        const model = mat4RotXY(rotX, rotY, -3.4);
        const mvp = mat4Mul(proj, model);
        gl.uniformMatrix4fv(gl.getUniformLocation(meshProg, 'u_model'), false, model);
        gl.uniformMatrix4fv(gl.getUniformLocation(meshProg, 'u_mvp'), false, mvp);
        gl.uniform3f(gl.getUniformLocation(meshProg, 'u_light'), 0.6, 0.85, 1.0);

        gl.drawArrays(wireframe ? gl.LINES : gl.TRIANGLES, 0, count);
    }

    frames++;
    if (now - lastFpsTime >= 500) {
        const fps = Math.round((frames * 1000) / (now - lastFpsTime));
        fpsBox.textContent = `FPS: ${fps} | GLSL ES 3.00`;
        frames = 0;
        lastFpsTime = now;
    }

    requestAnimationFrame(renderFrame);
}

renderFrame(performance.now());
</script>
</body>
</html>"##;
    crate::i18n::fmt_many(
        tpl,
        &[
            ("__LANG__", lang.code()),
            ("__DIR__", lang.dir()),
            ("__VARS__", vars),
            ("__TITLE__", &escape_html(s.webgl_title)),
            ("__HEADING__", &escape_html(s.webgl_heading)),
            ("__ARROW__", arrow),
            ("__HOME__", &escape_html(s.nav_home)),
            ("__BTN_CUBE__", &escape_html(s.webgl_btn_cube)),
            ("__BTN_CRYSTAL__", &escape_html(s.webgl_btn_crystal)),
            ("__BTN_WAVE__", &escape_html(s.webgl_btn_wave)),
            ("__MODE_SOLID__", &escape_html(s.webgl_mode_solid)),
            ("__MODE_WIRE__", &escape_html(s.webgl_mode_wireframe)),
            ("__BTN_PAUSE__", &escape_html(s.webgl_btn_pause)),
            ("__READY__", &escape_html(s.webgl_ready)),
            ("__HINT__", &escape_html(s.webgl_hint)),
        ],
    )
}

fn page_wasm(dark: bool, lang: Language) -> String {
    let vars = theme_vars(dark);
    let s = lang.strings();
    let arrow = if lang.is_rtl() { "→" } else { "←" };
    let wasm_b64 = build_mandelbrot_wasm_base64();
    let tpl = r##"<!DOCTYPE html>
<html lang="__LANG__" dir="__DIR__">
<head>
<meta charset="utf-8">
<title>__TITLE__ — Ferrum</title>
<style>
__VARS__
* { box-sizing: border-box; }
body {
    margin: 0;
    padding: 24px;
    background-color: var(--bg);
    color: var(--text);
    font-family: var(--font-ui);
}
.wrap { max-width: 920px; margin: 0 auto; }
.topbar {
    display: flex;
    justify-content: space-between;
    align-items: center;
    margin-bottom: 14px;
}
.topbar a { color: var(--link); text-decoration: none; font-size: 14px; }
.panel {
    background-color: var(--surface);
    border: 1px solid var(--border);
    border-radius: 16px;
    padding: 18px;
}
.controls {
    display: flex;
    gap: 10px;
    margin-bottom: 14px;
    flex-wrap: wrap;
}
.btn {
    padding: 7px 14px;
    border-radius: 8px;
    border: 1px solid var(--border);
    background-color: var(--surface-2);
    color: var(--text);
    font-weight: 600;
    cursor: pointer;
}
.btn-primary { background-color: var(--primary); color: var(--on-primary); border: none; }
.metrics {
    margin-top: 12px;
    padding: 12px 14px;
    border-radius: 10px;
    background-color: var(--surface-2);
    font-family: var(--font-mono);
    font-size: 13px;
    color: var(--ok);
}
canvas {
    border-radius: 12px;
    border: 1px solid var(--border);
}
</style>
</head>
<body>
<div class="wrap">
    <div class="topbar">
        <h2 style="margin:0;">__HEADING__</h2>
        <a href="about:home">__ARROW__ __HOME__</a>
    </div>
    <div class="panel">
        <div class="controls">
            <button class="btn btn-primary" id="btnZoomIn">__BTN_ZOOM_IN__</button>
            <button class="btn" id="btnZoomOut">__BTN_ZOOM_OUT__</button>
            <button class="btn" id="btnSeahorse">__BTN_SEAHORSE__</button>
            <button class="btn" id="btnPalette">__BTN_PALETTE__</button>
            <button class="btn" id="btnReset">__BTN_RESET__</button>
            <button class="btn" id="btnFib">__BTN_FIB__</button>
        </div>
        <div style="text-align:center;">
            <canvas id="wasmCanvas" width="320" height="210"></canvas>
        </div>
        <div class="metrics" id="wasmMetrics" data-fractal="__FMT_FRACTAL__" data-fib="__FMT_FIB__">__LOADING__</div>
    </div>
</div>

<script>
const WASM_B64 = "__WASM_B64__";
const rawBin = atob(WASM_B64);
const wasmBytes = new Uint8Array(rawBin.length);
for (let i = 0; i < rawBin.length; i++) {
    wasmBytes[i] = rawBin.charCodeAt(i);
}

const canvas = document.getElementById('wasmCanvas');
const ctx = canvas.getContext('2d');
const metricsEl = document.getElementById('wasmMetrics');

let cx = -0.65, cy = 0.0, scale = 0.011, palette = 0;
let wasmExports = null;

function renderWasmFractal() {
    if (!wasmExports) return;
    const t0 = performance.now();
    const w = canvas.width, h = canvas.height;
    const totalIters = wasmExports.mandelbrot(w, h, cx, cy, scale, 48, palette);
    const dt = (performance.now() - t0).toFixed(1);

    const rgbaView = new Uint8ClampedArray(wasmExports.memory.buffer, 0, w * h * 4);
    const imgData = ctx.createImageData(w, h);
    imgData.data.set(rgbaView);
    ctx.putImageData(imgData, 0, 0);

    metricsEl.textContent = (metricsEl.getAttribute('data-fractal') || '')
        .replace('{size}', `${w}x${h}`)
        .replace('{iters}', `${totalIters}`)
        .replace('{dt}', `${dt}`)
        .replace('{cx}', cx.toFixed(4))
        .replace('{cy}', cy.toFixed(4));
}

canvas.addEventListener('click', (e) => {
    cx += (e.offsetX - canvas.width * 0.5) * scale;
    cy += (e.offsetY - canvas.height * 0.5) * scale;
    scale *= 0.6;
    renderWasmFractal();
});

document.getElementById('btnZoomIn').onclick = () => { scale *= 0.55; renderWasmFractal(); };
document.getElementById('btnZoomOut').onclick = () => { scale *= 1.8; renderWasmFractal(); };
document.getElementById('btnSeahorse').onclick = () => {
    cx = -0.7453; cy = 0.1127; scale = 0.00065;
    renderWasmFractal();
};
document.getElementById('btnPalette').onclick = () => {
    palette = (palette + 1) % 5;
    renderWasmFractal();
};
document.getElementById('btnReset').onclick = () => {
    cx = -0.65; cy = 0.0; scale = 0.011;
    renderWasmFractal();
};
document.getElementById('btnFib').onclick = () => {
    if (!wasmExports) return;
    const t0 = performance.now();
    const res = wasmExports.fib(20);
    const dt = (performance.now() - t0).toFixed(2);
    metricsEl.textContent = (metricsEl.getAttribute('data-fib') || '')
        .replace('{res}', `${res}`)
        .replace('{dt}', `${dt}`);
};

async function boot() {
    const { instance } = await WebAssembly.instantiate(wasmBytes);
    wasmExports = instance.exports;
    renderWasmFractal();
}
boot();
</script>
</body>
</html>"##;
    crate::i18n::fmt_many(
        tpl,
        &[
            ("__LANG__", lang.code()),
            ("__DIR__", lang.dir()),
            ("__VARS__", vars),
            ("__WASM_B64__", &wasm_b64),
            ("__TITLE__", &escape_html(s.wasm_title)),
            ("__HEADING__", &escape_html(s.wasm_heading)),
            ("__ARROW__", arrow),
            ("__HOME__", &escape_html(s.nav_home)),
            ("__BTN_ZOOM_IN__", &escape_html(s.wasm_btn_zoom_in)),
            ("__BTN_ZOOM_OUT__", &escape_html(s.wasm_btn_zoom_out)),
            ("__BTN_SEAHORSE__", &escape_html(s.wasm_btn_seahorse)),
            ("__BTN_PALETTE__", &escape_html(s.wasm_btn_palette)),
            ("__BTN_RESET__", &escape_html(s.wasm_btn_reset)),
            ("__BTN_FIB__", &escape_html(s.wasm_btn_fib)),
            ("__LOADING__", &escape_html(s.wasm_loading)),
            ("__FMT_FRACTAL__", &escape_html(s.wasm_metrics_fractal)),
            ("__FMT_FIB__", &escape_html(s.wasm_metrics_fib)),
        ],
    )
}

fn page_demo(dark: bool, lang: Language) -> String {
    let vars = theme_vars(dark);
    let s = lang.strings();
    let arrow = if lang.is_rtl() { "→" } else { "←" };
    let tpl = r##"<!DOCTYPE html>
<html lang="__LANG__" dir="__DIR__">
<head>
<meta charset="utf-8">
<title>__TITLE__ — Ferrum</title>
<style>
__VARS__
* { box-sizing: border-box; }
body {
    margin: 0;
    padding: 24px;
    background-color: var(--bg);
    color: var(--text);
    font-family: var(--font-ui);
}
.wrap { max-width: 940px; margin: 0 auto; }
.topbar {
    display: flex;
    justify-content: space-between;
    align-items: center;
    margin-bottom: 16px;
}
.topbar a { color: var(--link); text-decoration: none; }
.grid {
    display: grid;
    grid-template-columns: repeat(2, 1fr);
    gap: 16px;
}
.card {
    background-color: var(--surface);
    border: 1px solid var(--border);
    border-radius: 14px;
    padding: 18px;
}
.card h3 { margin: 0 0 10px 0; font-family: var(--font-heading); }
.todo-row { display: flex; gap: 8px; margin-bottom: 10px; }
.todo-input {
    flex: 1;
    padding: 7px 10px;
    border-radius: 8px;
    border: 1px solid var(--border);
    background-color: var(--surface-2);
    color: var(--text);
}
.btn {
    padding: 7px 14px;
    border-radius: 8px;
    border: none;
    background-color: var(--primary);
    color: var(--on-primary);
    font-weight: 600;
    cursor: pointer;
}
table {
    width: 100%;
    border-collapse: collapse;
    margin-top: 8px;
}
th, td {
    padding: 8px 10px;
    border: 1px solid var(--border);
    text-align: left;
    font-size: 13px;
}
[dir="rtl"] th, [dir="rtl"] td {
    text-align: right;
}
th { background-color: var(--surface-2); }
</style>
</head>
<body>
<div class="wrap">
    <div class="topbar">
        <h2 style="margin:0;">__HEADING__</h2>
        <a href="about:home">__ARROW__ __HOME__</a>
    </div>

    <div class="grid">
        <div class="card">
            <h3>__CARD_JS__</h3>
            <div class="todo-row">
                <input class="todo-input" id="taskInput" type="text" placeholder="__TASK_PH__">
                <button class="btn" id="addBtn">__ADD_BTN__</button>
            </div>
            <ul id="taskList">
                <li>__TASK_1__</li>
                <li>__TASK_2__</li>
                <li>__TASK_3__</li>
            </ul>
        </div>

        <div class="card">
            <h3>__CARD_SVG__</h3>
            <p style="color:var(--muted); font-size:13px;">__SVG_DESC__</p>
            <svg width="260" height="110" viewBox="0 0 260 110">
                <rect x="4" y="4" width="252" height="102" fill="#1e293b" stroke="#3b82f6" stroke-width="2" />
                <circle cx="55" cy="55" r="32" fill="#3b82f6" />
                <polygon points="130,22 164,88 96,88" fill="#10b981" />
                <path d="M 185 75 Q 210 15 238 75" fill="none" stroke="#f59e0b" stroke-width="4" />
            </svg>
        </div>

        <div class="card">
            <h3>__CARD_TABLE__</h3>
            <table>
                <thead>
                    <tr><th>__COL_CRATE__</th><th>__COL_PURPOSE__</th><th>__COL_STATUS__</th></tr>
                </thead>
                <tbody>
                    <tr><td><code dir="ltr">ferrum_platform</code></td><td>__ROW_PLATFORM__</td><td>OK</td></tr>
                    <tr><td><code dir="ltr">ferrum_render</code></td><td>__ROW_RENDER__</td><td>OK</td></tr>
                    <tr><td><code dir="ltr">ferrum_webgl</code></td><td>__ROW_WEBGL__</td><td>OK</td></tr>
                    <tr><td><code dir="ltr">ferrum_wasm</code></td><td>__ROW_WASM__</td><td>OK</td></tr>
                </tbody>
            </table>
        </div>

        <div class="card">
            <h3>__CARD_CANVAS__</h3>
            <canvas id="c2d" width="360" height="140" data-label="__CANVAS_LABEL__"></canvas>
        </div>
    </div>
</div>

<script>
const input = document.getElementById('taskInput');
const list = document.getElementById('taskList');
document.getElementById('addBtn').addEventListener('click', () => {
    const val = input.value.trim();
    if (!val) return;
    const li = document.createElement('li');
    li.textContent = val;
    list.appendChild(li);
    input.value = '';
});

const c = document.getElementById('c2d');
const ctx = c.getContext('2d');
const grad = ctx.createLinearGradient(0, 0, 360, 140);
grad.addColorStop(0, '#1d4ed8');
grad.addColorStop(1, '#7c3aed');
ctx.fillStyle = grad;
ctx.fillRect(0, 0, 360, 140);

ctx.strokeStyle = '#38bdf8';
ctx.lineWidth = 2.5;
ctx.beginPath();
for (let x = 0; x <= 360; x += 6) {
    const y = 72 + Math.sin(x * 0.045) * 36;
    if (x === 0) ctx.moveTo(x, y); else ctx.lineTo(x, y);
}
ctx.stroke();

ctx.fillStyle = '#ffffff';
ctx.font = 'bold 16px Segoe UI';
ctx.fillText(c.getAttribute('data-label') || '', 18, 30);
</script>
</body>
</html>"##;
    crate::i18n::fmt_many(
        tpl,
        &[
            ("__LANG__", lang.code()),
            ("__DIR__", lang.dir()),
            ("__VARS__", vars),
            ("__TITLE__", &escape_html(s.demo_title)),
            ("__HEADING__", &escape_html(s.demo_heading)),
            ("__ARROW__", arrow),
            ("__HOME__", &escape_html(s.nav_home)),
            ("__CARD_JS__", &escape_html(s.demo_card_js)),
            ("__TASK_PH__", &escape_html(s.demo_task_placeholder)),
            ("__ADD_BTN__", &escape_html(s.demo_add_btn)),
            ("__TASK_1__", &escape_html(s.demo_task_1)),
            ("__TASK_2__", &escape_html(s.demo_task_2)),
            ("__TASK_3__", &escape_html(s.demo_task_3)),
            ("__CARD_SVG__", &escape_html(s.demo_card_svg)),
            ("__SVG_DESC__", &escape_html(s.demo_svg_desc)),
            ("__CARD_TABLE__", &escape_html(s.demo_card_table)),
            ("__COL_CRATE__", &escape_html(s.demo_col_crate)),
            ("__COL_PURPOSE__", &escape_html(s.demo_col_purpose)),
            ("__COL_STATUS__", &escape_html(s.demo_col_status)),
            ("__ROW_PLATFORM__", &escape_html(s.demo_row_platform)),
            ("__ROW_RENDER__", &escape_html(s.demo_row_render)),
            ("__ROW_WEBGL__", &escape_html(s.demo_row_webgl)),
            ("__ROW_WASM__", &escape_html(s.demo_row_wasm)),
            ("__CARD_CANVAS__", &escape_html(s.demo_card_canvas)),
            ("__CANVAS_LABEL__", &escape_html(s.demo_canvas_label)),
        ],
    )
}

pub fn generate_view_source_page(
    target_url: &str,
    raw_html: &str,
    dark: bool,
    lang: Language,
) -> String {
    let vars = theme_vars(dark);
    let s = lang.strings();
    let mut lines_html = String::with_capacity(raw_html.len() * 2);
    for (idx, line) in raw_html.lines().enumerate() {
        lines_html.push_str(&format!(
            "<div><span class=\"ln\">{:>4}</span> {}</div>\n",
            idx + 1,
            escape_html(line)
        ));
    }
    format!(
        r##"<!DOCTYPE html>
<html lang="{lang_code}" dir="{dir}"><head><meta charset="utf-8"><title>view-source:{url}</title>
<style>
{vars}
body {{ margin:0; padding:16px; background:var(--bg); color:var(--text); font-family:var(--font-mono); font-size:13px; }}
.hdr {{ padding:10px 14px; border-radius:8px; background:var(--surface); border:1px solid var(--border); margin-bottom:12px; font-family:var(--font-ui); }}
.code {{ padding:14px; border-radius:8px; background:var(--surface); border:1px solid var(--border); white-space:pre-wrap; text-align:left; }}
.ln {{ color:var(--muted); margin-right:12px; }}
</style></head>
<body>
    <div class="hdr">{label} <b dir="ltr">{url}</b></div>
    <div class="code" dir="ltr">{lines_html}</div>
</body></html>"##,
        lang_code = lang.code(),
        dir = lang.dir(),
        label = escape_html(s.view_source_label),
        url = escape_html(target_url)
    )
}

pub fn generate_error_page(url: &str, error_msg: &str, dark: bool, lang: Language) -> String {
    let vars = theme_vars(dark);
    let s = lang.strings();
    let retry = crate::storage::links::destination(url)
        .map(|u| {
            format!(
                r#"<a class="btn" href="{}">{}</a>"#,
                escape_html(&u.to_string()),
                escape_html(s.error_page_retry)
            )
        })
        .unwrap_or_default();
    format!(
        r##"<!DOCTYPE html>
<html lang="{lang_code}" dir="{dir}"><head><meta charset="utf-8"><title>{title}</title>
<style>
{vars}
body {{ margin:0; padding:48px 24px; background:var(--bg); color:var(--text); font-family:var(--font-ui); }}
.card {{ max-width:620px; margin:0 auto; padding:28px; border-radius:16px; background:var(--surface); border:1px solid var(--border); }}
.err {{ padding:12px; border-radius:8px; background:var(--surface-2); font-family:var(--font-mono); font-size:13px; color:var(--danger); margin:14px 0; text-align:left; }}
.btn {{ display:inline-block; padding:8px 18px; border-radius:8px; background:var(--primary); color:var(--on-primary); text-decoration:none; font-weight:600; margin-right:10px; }}
[dir="rtl"] .btn {{ margin-right:0; margin-left:10px; }}
</style></head>
<body>
    <div class="card">
        <h2 style="margin-top:0;">{heading}</h2>
        <p>{desc}</p>
        <p>{addr_label} <b dir="ltr">{u}</b></p>
        <div class="err" dir="ltr">{e}</div>
        {retry}
        <a href="about:home" style="color:var(--link);">{home}</a>
    </div>
</body></html>"##,
        lang_code = lang.code(),
        dir = lang.dir(),
        title = escape_html(s.error_page_title),
        heading = escape_html(s.error_page_heading),
        desc = escape_html(s.error_page_desc),
        addr_label = escape_html(s.error_page_address_label),
        home = escape_html(s.nav_home),
        u = escape_html(&crate::storage::links::display_address(url, lang)),
        e = escape_html(&crate::storage::links::text(error_msg, 1024)),
    )
}

pub fn generate_download_complete_page(
    filename: &str,
    size_bytes: usize,
    saved_rel_path: &str,
    dark: bool,
    lang: Language,
) -> String {
    let vars = theme_vars(dark);
    let s = lang.strings();
    let size = format_download_size(lang, size_bytes as u64);
    format!(
        r##"<!DOCTYPE html>
<html lang="{lang_code}" dir="{dir}"><head><meta charset="utf-8"><title>{title}</title>
<style>
{vars}
body {{ margin:0; padding:40px 24px; background:var(--bg); color:var(--text); font-family:var(--font-ui); }}
.card {{ max-width:620px; margin:0 auto; padding:28px; border-radius:16px; background:var(--surface); border:1px solid var(--border); }}
code {{ font-family:var(--font-mono); color:var(--muted); }}
a {{ color:var(--link); }}
</style></head>
<body>
    <div class="card">
        <h2 style="margin-top:0;">{heading}</h2>
        <p>{file_label} <b dir="ltr">{filename}</b> (<span dir="ltr">{size}</span>)</p>
        <p>{path_label} <code dir="ltr">{path}</code></p>
        <p><a href="about:downloads">{open_manager}</a></p>
    </div>
</body></html>"##,
        lang_code = lang.code(),
        dir = lang.dir(),
        title = escape_html(s.download_done_title),
        heading = escape_html(s.download_done_heading),
        file_label = escape_html(s.download_file_label),
        filename = escape_html(filename),
        size = escape_html(&size),
        path_label = escape_html(s.download_path_label),
        path = escape_html(saved_rel_path),
        open_manager = escape_html(s.download_open_manager),
    )
}

pub fn generate_download_failed_page(dark: bool, lang: Language) -> String {
    let vars = theme_vars(dark);
    let s = lang.strings();
    format!(
        r##"<!doctype html>
<html lang="{lang_code}" dir="{dir}"><head><meta charset="utf-8"><title>{title}</title>
<style>
{vars}
body {{ margin:0; padding:40px 24px; background:var(--bg); color:var(--text); font:18px/1.5 var(--font-ui); }}
main {{ max-width:620px; margin:0 auto; padding:28px; border-radius:16px; background:var(--surface); border:1px solid var(--border); }}
</style></head>
<body><main><h1 style="margin-top:0;">{title}</h1><p>{desc}</p></main></body></html>"##,
        lang_code = lang.code(),
        dir = lang.dir(),
        title = escape_html(s.download_failed_title),
        desc = escape_html(s.download_failed_desc),
    )
}

pub fn generate_image_error_page(dark: bool, lang: Language) -> String {
    let vars = theme_vars(dark);
    let s = lang.strings();
    format!(
        r##"<!doctype html>
<html lang="{lang_code}" dir="{dir}"><head><meta charset="utf-8">
<style>{vars} body {{ margin:0; padding:32px; background:var(--bg); color:var(--text); font:16px/1.5 var(--font-ui); }}</style></head>
<body><p>{msg}</p></body></html>"##,
        lang_code = lang.code(),
        dir = lang.dir(),
        msg = escape_html(s.image_decode_failed),
    )
}

pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

// ============================================================================
// Programmatic Binary WebAssembly (`.wasm`) Module Generator for `about:wasm`
// ============================================================================

fn push_leb_u32(out: &mut Vec<u8>, mut val: u32) {
    loop {
        let mut b = (val & 0x7F) as u8;
        val >>= 7;
        if val != 0 {
            b |= 0x80;
        }
        out.push(b);
        if val == 0 {
            break;
        }
    }
}

fn push_leb_i32(out: &mut Vec<u8>, mut val: i32) {
    loop {
        let b = (val & 0x7F) as u8;
        val >>= 7;
        let done = (val == 0 && (b & 0x40) == 0) || (val == -1 && (b & 0x40) != 0);
        if done {
            out.push(b);
            break;
        } else {
            out.push(b | 0x80);
        }
    }
}

fn push_section(wasm: &mut Vec<u8>, section_id: u8, payload: &[u8]) {
    wasm.push(section_id);
    push_leb_u32(wasm, payload.len() as u32);
    wasm.extend_from_slice(payload);
}

/// Builds a genuine spec-compliant binary `.wasm` module containing:
/// - `memory` (4 pages = 256 KiB linear memory)
/// - `mandelbrot(w: i32, h: i32, cx: f64, cy: f64, scale: f64, max_iter: i32, palette: i32) -> i32`
/// - `fib(n: i32) -> i32`
pub fn build_mandelbrot_wasm_bytes() -> Vec<u8> {
    let mut wasm = Vec::from(&b"\0asm\x01\x00\x00\x00"[..]);

    // Section 1: Types
    // Type 0: (i32, i32, f64, f64, f64, i32, i32) -> (i32)
    // Type 1: (i32) -> (i32)
    let sec_type = [
        0x02, // 2 types
        0x60, 0x07, 0x7F, 0x7F, 0x7C, 0x7C, 0x7C, 0x7F, 0x7F, 0x01, 0x7F,
        0x60, 0x01, 0x7F, 0x01, 0x7F,
    ];
    push_section(&mut wasm, 1, &sec_type);

    // Section 3: Functions (func 0 -> type 0, func 1 -> type 1)
    push_section(&mut wasm, 3, &[0x02, 0x00, 0x01]);

    // Section 5: Memory (1 memory, min = 5 pages = 320 KiB)
    push_section(&mut wasm, 5, &[0x01, 0x00, 0x05]);

    // Section 7: Exports ("memory" -> mem 0, "mandelbrot" -> func 0, "fib" -> func 1)
    let mut sec_exp = vec![0x03];
    sec_exp.push(6);
    sec_exp.extend_from_slice(b"memory");
    sec_exp.extend_from_slice(&[0x02, 0x00]);
    sec_exp.push(10);
    sec_exp.extend_from_slice(b"mandelbrot");
    sec_exp.extend_from_slice(&[0x00, 0x00]);
    sec_exp.push(3);
    sec_exp.extend_from_slice(b"fib");
    sec_exp.extend_from_slice(&[0x00, 0x01]);
    push_section(&mut wasm, 7, &sec_exp);

    // Body 0: `mandelbrot`
    // Params: 0:w(i32), 1:h(i32), 2:cx(f64), 3:cy(f64), 4:scale(f64), 5:max_iter(i32), 6:pal(i32)
    // Locals:
    //   7..=12 (6 x i32): 7:py, 8:px, 9:iter, 10:addr, 11:total, 12:rgba
    //   13..=18 (6 x f64): 13:x0, 14:y0, 15:zx, 16:zy, 17:zx2, 18:zy2
    let mut b0 = Vec::new();
    b0.extend_from_slice(&[0x02, 0x06, 0x7F, 0x06, 0x7C]); // 2 local groups: 6 x i32, 6 x f64

    // py = 0; addr = 0; total = 0;
    b0.extend_from_slice(&[0x41, 0x00, 0x21, 7]);
    b0.extend_from_slice(&[0x41, 0x00, 0x21, 10]);
    b0.extend_from_slice(&[0x41, 0x00, 0x21, 11]);

    // Outer Y block + loop
    b0.extend_from_slice(&[0x02, 0x40, 0x03, 0x40]);
    // br_if 1 (py >= h)
    b0.extend_from_slice(&[0x20, 7, 0x20, 1, 0x4E, 0x0D, 0x01]);

    // y0 = cy + (f64(py) - f64(h) * 0.5) * scale
    b0.extend_from_slice(&[0x20, 3]); // cy
    b0.extend_from_slice(&[0x20, 7, 0xB7]); // f64.convert_i32_s(py)
    b0.extend_from_slice(&[0x20, 1, 0xB7]); // f64.convert_i32_s(h)
    b0.push(0x44);
    b0.extend_from_slice(&0.5f64.to_le_bytes());
    b0.extend_from_slice(&[0xA2, 0xA1]); // * 0.5, sub
    b0.extend_from_slice(&[0x20, 4, 0xA2, 0xA0, 0x21, 14]); // * scale + cy -> y0

    // px = 0
    b0.extend_from_slice(&[0x41, 0x00, 0x21, 8]);

    // Middle X block + loop
    b0.extend_from_slice(&[0x02, 0x40, 0x03, 0x40]);
    // br_if 1 (px >= w)
    b0.extend_from_slice(&[0x20, 8, 0x20, 0, 0x4E, 0x0D, 0x01]);

    // x0 = cx + (f64(px) - f64(w) * 0.5) * scale
    b0.extend_from_slice(&[0x20, 2]); // cx
    b0.extend_from_slice(&[0x20, 8, 0xB7]);
    b0.extend_from_slice(&[0x20, 0, 0xB7]);
    b0.push(0x44);
    b0.extend_from_slice(&0.5f64.to_le_bytes());
    b0.extend_from_slice(&[0xA2, 0xA1]);
    b0.extend_from_slice(&[0x20, 4, 0xA2, 0xA0, 0x21, 13]); // -> x0

    // zx = 0.0; zy = 0.0; iter = 0;
    b0.push(0x44);
    b0.extend_from_slice(&0.0f64.to_le_bytes());
    b0.extend_from_slice(&[0x21, 15]);
    b0.push(0x44);
    b0.extend_from_slice(&0.0f64.to_le_bytes());
    b0.extend_from_slice(&[0x21, 16]);
    b0.extend_from_slice(&[0x41, 0x00, 0x21, 9]);

    // Inner Mandelbrot iteration block + loop
    b0.extend_from_slice(&[0x02, 0x40, 0x03, 0x40]);
    // zx2 = zx * zx; zy2 = zy * zy;
    b0.extend_from_slice(&[0x20, 15, 0x20, 15, 0xA2, 0x21, 17]);
    b0.extend_from_slice(&[0x20, 16, 0x20, 16, 0xA2, 0x21, 18]);
    // if (zx2 + zy2 > 4.0) | (iter >= max_iter) => br_if 1
    b0.extend_from_slice(&[0x20, 17, 0x20, 18, 0xA0]);
    b0.push(0x44);
    b0.extend_from_slice(&4.0f64.to_le_bytes());
    b0.push(0x64); // f64.gt
    b0.extend_from_slice(&[0x20, 9, 0x20, 5, 0x4E]); // iter >= max_iter
    b0.extend_from_slice(&[0x72, 0x0D, 0x01]); // i32.or, br_if 1

    // zy = 2.0 * zx * zy + y0
    b0.push(0x44);
    b0.extend_from_slice(&2.0f64.to_le_bytes());
    b0.extend_from_slice(&[0x20, 15, 0xA2, 0x20, 16, 0xA2, 0x20, 14, 0xA0, 0x21, 16]);
    // zx = zx2 - zy2 + x0
    b0.extend_from_slice(&[0x20, 17, 0x20, 18, 0xA1, 0x20, 13, 0xA0, 0x21, 15]);
    // iter += 1; br 0
    b0.extend_from_slice(&[0x20, 9, 0x41, 0x01, 0x6A, 0x21, 9, 0x0C, 0x00]);
    b0.extend_from_slice(&[0x0B, 0x0B]); // end inner loop + block

    // total += iter
    b0.extend_from_slice(&[0x20, 11, 0x20, 9, 0x6A, 0x21, 11]);

    // Compute packed RGBA u32 for `i32.store` at `addr`:
    // if (iter >= max_iter) { rgba = 0xFF160B09 } else { vivid RGB }
    b0.extend_from_slice(&[0x20, 9, 0x20, 5, 0x4E, 0x04, 0x7F]);
    b0.push(0x41);
    push_leb_i32(&mut b0, 0xFF16_0B09u32 as i32);
    b0.push(0x05); // else
    // R = ((iter * 11) + (pal * 47)) & 255
    b0.extend_from_slice(&[0x20, 9, 0x41, 11, 0x6C, 0x20, 6, 0x41, 47, 0x6C, 0x6A]);
    b0.push(0x41);
    push_leb_i32(&mut b0, 255);
    b0.push(0x71);
    // G = (((iter * 6) + (pal * 83)) & 255) << 8
    b0.extend_from_slice(&[0x20, 9, 0x41, 6, 0x6C, 0x20, 6, 0x41]);
    push_leb_i32(&mut b0, 83);
    b0.extend_from_slice(&[0x6C, 0x6A]);
    b0.push(0x41);
    push_leb_i32(&mut b0, 255);
    b0.extend_from_slice(&[0x71, 0x41, 8, 0x74, 0x72]);
    // B = ((96 + iter * 17 + pal * 29) & 255) << 16
    b0.push(0x41);
    push_leb_i32(&mut b0, 96);
    b0.extend_from_slice(&[0x20, 9, 0x41, 17, 0x6C, 0x6A, 0x20, 6, 0x41, 29, 0x6C, 0x6A]);
    b0.push(0x41);
    push_leb_i32(&mut b0, 255);
    b0.extend_from_slice(&[0x71, 0x41, 16, 0x74, 0x72]);
    // Alpha = 0xFF000000
    b0.push(0x41);
    push_leb_i32(&mut b0, 0xFF00_0000u32 as i32);
    b0.push(0x72);
    b0.push(0x0B); // end if
    b0.extend_from_slice(&[0x21, 12]); // -> local 12 (rgba)

    // mem[addr] = rgba; addr += 4; px += 1; br 0
    b0.extend_from_slice(&[0x20, 10, 0x20, 12, 0x36, 0x02, 0x00]);
    b0.extend_from_slice(&[0x20, 10, 0x41, 0x04, 0x6A, 0x21, 10]);
    b0.extend_from_slice(&[0x20, 8, 0x41, 0x01, 0x6A, 0x21, 8, 0x0C, 0x00]);
    b0.extend_from_slice(&[0x0B, 0x0B]); // end middle X loop + block

    // py += 1; br 0
    b0.extend_from_slice(&[0x20, 7, 0x41, 0x01, 0x6A, 0x21, 7, 0x0C, 0x00]);
    b0.extend_from_slice(&[0x0B, 0x0B]); // end outer Y loop + block

    // return total
    b0.extend_from_slice(&[0x20, 11, 0x0B]);

    // Body 1: recursive `fib(n: i32) -> i32`
    let b1: &[u8] = &[
        0x00, // 0 locals
        0x20, 0x00, 0x41, 0x01, 0x4C, 0x04, 0x7F, 0x20, 0x00, 0x05, 0x20, 0x00, 0x41, 0x01, 0x6B,
        0x10, 0x01, 0x20, 0x00, 0x41, 0x02, 0x6B, 0x10, 0x01, 0x6A, 0x0B, 0x0B,
    ];

    let mut sec_code = vec![0x02];
    push_leb_u32(&mut sec_code, b0.len() as u32);
    sec_code.extend_from_slice(&b0);
    push_leb_u32(&mut sec_code, b1.len() as u32);
    sec_code.extend_from_slice(b1);
    push_section(&mut wasm, 10, &sec_code);

    wasm
}

pub fn build_mandelbrot_wasm_base64() -> String {
    base64::encode(&build_mandelbrot_wasm_bytes())
}

#[cfg(test)]
mod design_tests {
    use super::*;
    use crate::storage::{Bookmark, DownloadItem};

    #[test]
    fn start_page_uses_brand_assets_guide_metrics_and_limits_shortcuts() {
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let (title, light) =
            generate_internal_page("about:home", "home", &storage, &http, false);
        assert_eq!(title, "New Tab — Ferrum Browser");
        assert!(light.contains(r#"<html lang="en" dir="ltr">"#));
        assert!(light.contains("body class=\"day\""));
        assert!(light.contains(r#"<img class="background" src="data:image/png;base64,"#));
        assert!(light.matches("data:image/png;base64,").count() >= 2);
        assert!(light.contains("alt=\"Ferrum\""));
        assert!(light.contains("width=\"340\" height=\"78\""));
        assert!(light.contains("height:56px"));
        assert!(light.contains("min-width:107px;width:auto;height:44px"));
        assert!(light.contains("width:48px;height:48px"));
        assert!(light.contains("#f1f2f5"));
        assert!(light.contains("#202227"));
        assert!(light.contains("#de103e"));
        assert!(light.contains(">Search</button>"));

        storage.settings.language = Language::Ru;
        let (ru_title, ru_html) =
            generate_internal_page("about:home", "home", &storage, &http, false);
        assert_eq!(ru_title, "Новая вкладка — Ferrum Browser");
        assert!(ru_html.contains(r#"<html lang="ru" dir="ltr">"#));
        assert!(ru_html.contains(">Найти</button>"));

        storage.settings.language = Language::Ar;
        let (_, ar_html) =
            generate_internal_page("about:home", "home", &storage, &http, false);
        assert!(ar_html.contains(r#"<html lang="ar" dir="rtl">"#));

        storage.settings.language = Language::En;
        let dark = start::home(&storage, true);
        assert!(dark.contains("body class=\"night\""));
        assert!(dark.contains("#101114"));
        assert!(dark.contains("#1d1f24"));
        assert!(dark.contains("#f5f6f8"));
        assert_ne!(light, dark);

        storage.bookmarks = (0..8)
            .map(|i| Bookmark {
                title: format!("Site {i}"),
                url: format!("https://site{i}.example/"),
            })
            .collect();
        let many = start::home(&storage, false);
        assert_eq!(many.matches("class=\"shortcut\"").count(), 6);
        assert!(many.contains("Site 4"));
        assert!(!many.contains("Site 5"));
        assert!(many.contains("about:bookmarks"));
    }

    #[test]
    fn downloads_page_matches_guide_layout_copy_and_source_label() {
        let mut storage = BrowserStorage::in_memory();
        storage.settings.language = Language::Ru;
        let http = HttpClient::new();
        let empty = generate_internal_page("about:downloads", "downloads", &storage, &http, false).1;
        assert!(empty.contains("Загруженных файлов пока нет"));
        assert!(empty.contains("Папка для файлов"));
        assert!(empty.contains("browser_data/downloads"));

        storage.downloads.push(DownloadItem {
            filename: String::from("Ferrum-Brandbook.pdf"),
            url: String::from("https://design.example/ferrum/Ferrum-Brandbook.pdf"),
            size_bytes: 7_760_000,
            saved_rel_path: String::from("browser_data/downloads/Ferrum-Brandbook.pdf"),
        });
        let long_name = "very-long-report-name-with-many-parts-and-an-extra-long-suffix-2026-final.pdf";
        storage.downloads.push(DownloadItem {
            filename: long_name.to_owned(),
            url: String::from("https://design.example/art/report.pdf"),
            size_bytes: 390,
            saved_rel_path: format!("browser_data/downloads/{long_name}"),
        });
        let (title, light) =
            generate_internal_page("about:downloads", "downloads", &storage, &http, false);
        assert_eq!(title, "Загрузки");
        assert!(light.contains("aria-current=\"page\""));
        assert!(light.contains("class=\"search\""));
        assert!(light.contains("id=\"filter\""));
        assert!(light.contains("class=\"entry\""));
        assert!(light.contains("design.example / ferrum"));
        assert!(light.contains("design.example / art"));
        assert!(light.contains("7,4 МБ"));
        assert!(light.contains("390 Б"));
        assert!(light.contains("&hellip;") || light.contains('…'));
        assert!(!light.contains(long_name));
        assert!(light.contains("max-width:928px"));
        assert!(light.contains("min-height:84px"));
        assert!(light.contains("width:42px;height:42px"));
        assert!(light.contains("var(--font-heading)"));
        assert!(light.contains("Ничего не найдено. Попробуйте другой запрос"));
        assert!(light.contains("browser_data/downloads"));

        storage.settings.language = Language::En;
        let (en_title, en_light) =
            generate_internal_page("about:downloads", "downloads", &storage, &http, false);
        assert_eq!(en_title, "Downloads");
        assert!(en_light.contains("7.4 MB"));
        assert!(en_light.contains("390 B"));

        let dark = generate_internal_page("about:downloads", "downloads", &storage, &http, true).1;
        assert!(dark.contains("body class=\"dark\""));
        assert!(dark.contains("#101114"));
    }

    #[test]
    fn start_page_footer_links_version_site_and_repository() {
        let storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let (_, light) = generate_internal_page("about:home", "home", &storage, &http, false);
        let footer = light
            .split_once("<footer>")
            .and_then(|(_, rest)| rest.split_once("</footer>"))
            .map(|(inner, _)| inner)
            .expect("start page footer");
        let expected = format!(
            r#"<a href="about:ferrum">Ferrum Browser {version}</a><a href="{website}" rel="noreferrer">{host}</a><a href="{repository}" rel="noreferrer">GitHub</a>"#,
            version = VERSION,
            website = WEBSITE_URL,
            host = host_label(WEBSITE_URL),
            repository = REPOSITORY_URL,
        );
        assert_eq!(footer, expected);
        assert_eq!(light.matches("<footer>").count(), 1);
        assert!(light.ends_with("</footer></body></html>"));
        // Links only: opening the page still loads nothing from the network.
        assert!(!light.contains("<script src") && !light.contains("<link "));

        // The footer reports the same build the network stack announces.
        assert_eq!(VERSION, ferrum_net::http::FERRUM_VERSION);
        assert_eq!(host_label("https://www.example.com/"), "example.com");
        assert!(host_label(WEBSITE_URL).contains('.'));
        assert!(REPOSITORY_URL.starts_with("https://"));
    }

    #[test]
    fn about_and_help_pages_list_project_links_in_every_direction() {
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let (title, about) =
            generate_internal_page("about:ferrum", "ferrum", &storage, &http, false);
        assert_eq!(title, "About Ferrum");
        assert!(about.contains("<h1>About Ferrum</h1>"));
        assert!(about.contains(&format!(
            r#"<strong dir="ltr">{VERSION}</strong>"#
        )));
        assert!(about.contains(&format!(
            r#"<a class="row link" href="{WEBSITE_URL}" rel="noreferrer"><span>Website</span><strong><span dir="ltr">{}</span> ›</strong></a>"#,
            host_label(WEBSITE_URL)
        )));
        assert!(about.contains(&format!(
            r#"<a class="row link" href="{REPOSITORY_URL}" rel="noreferrer"><span>Source code</span><strong>GitHub ›</strong></a>"#
        )));
        assert!(about.contains(&format!(
            r#"<a class="row link" href="{REPOSITORY_URL}/blob/HEAD/LICENSE" rel="noreferrer"><span>License</span><strong><span dir="ltr">{LICENSE_ID}</span> ›</strong></a>"#
        )));
        assert!(about.contains(r#"<a class="row link" href="about:help"><span>Help</span>"#));
        // Shown to users, so it has to be the identifier the license file declares.
        assert!(include_str!("../LICENSE").contains(LICENSE_ID));
        // Both pages stand beside the library sections: no section is highlighted.
        fn nav(html: &str) -> &str {
            html.split_once("<nav ")
                .and_then(|(_, rest)| rest.split_once("</nav>"))
                .map(|(nav, _)| nav)
                .unwrap_or_default()
        }
        assert!(!nav(&about).contains("aria-current"));

        let (title, help) = generate_internal_page("about:help", "help", &storage, &http, false);
        assert_eq!(title, "Help");
        assert!(help.contains(&format!(
            r#"<form action="{REPOSITORY_URL}/issues/new" method="get" rel="noreferrer">"#
        )));
        assert!(help.contains(r#"<input id="issue-title" name="title" type="text""#));
        let template = Language::En
            .strings()
            .help_issue_body(VERSION, &library::platform(), "en");
        assert!(help.contains(&format!(
            r#"<textarea id="issue-body" name="body" rows="12">{}</textarea>"#,
            escape_html(&template)
        )));
        assert!(help.contains(&format!(
            r#"<a class="row link" href="{REPOSITORY_URL}/issues" rel="noreferrer"><span>All issues on GitHub</span>"#
        )));
        assert!(help.contains(
            r#"<a class="row link" href="about:ferrum"><span>About Ferrum</span>"#
        ));
        assert!(!nav(&help).contains("aria-current"));
        // A plain form: nothing leaves the browser until it is submitted on GitHub.
        assert!(!help.contains("<script"));
        // Control: a library page does highlight its own section.
        let (_, settings) =
            generate_internal_page("about:settings", "settings", &storage, &http, false);
        assert!(nav(&settings).contains("aria-current=\"page\""));

        storage.settings.language = Language::Ru;
        let (title, ru_help) = generate_internal_page("about:help", "help", &storage, &http, true);
        assert_eq!(title, "Справка");
        assert!(ru_help.contains(r#"<html lang="ru" dir="ltr">"#));
        assert!(ru_help.contains("body class=\"dark\""));
        assert!(ru_help.contains("<h1>Справка</h1>"));
        assert!(ru_help.contains("- Язык интерфейса: ru"));
        assert!(!ru_help.contains("<script"));

        storage.settings.language = Language::Ar;
        let (title, ar_about) =
            generate_internal_page("about:ferrum", "ferrum", &storage, &http, false);
        assert_eq!(title, Language::Ar.strings().about_title);
        assert!(ar_about.contains(r#"<html lang="ar" dir="rtl">"#));
        // The chevron flips with the direction; the address itself does not.
        assert!(ar_about.contains(&format!(
            r#"<strong><span dir="ltr">{}</span> ‹</strong>"#,
            host_label(WEBSITE_URL)
        )));
    }

    #[test]
    fn error_and_invalid_pages_use_guide_copy_and_palette() {
        let err = generate_error_page("https://example.com/", "timeout", true, Language::Ru);
        assert!(err.contains("Не удалось открыть страницу"));
        assert!(err.contains("Проверьте адрес и попробуйте снова"));
        assert!(err.contains("#101114"));
        assert!(err.contains("#de103e"));
        let err_en = generate_error_page("https://example.com/", "timeout", true, Language::En);
        assert!(err_en.contains("Unable to open page"));
        assert!(err_en.contains(r#"<html lang="en" dir="ltr">"#));
        let err_ar = generate_error_page("https://example.com/", "timeout", true, Language::Ar);
        assert!(err_ar.contains(r#"<html lang="ar" dir="rtl">"#));

        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let (_, invalid_en) =
            generate_internal_page("about:invalid-url", "invalid-url", &storage, &http, false);
        assert!(invalid_en.contains("Check the address"));
        assert!(invalid_en.contains("#f1f2f5"));
        assert!(invalid_en.contains("var(--link)"));

        storage.settings.language = Language::Ru;
        let (_, invalid_ru) =
            generate_internal_page("about:invalid-url", "invalid-url", &storage, &http, false);
        assert!(invalid_ru.contains("Проверьте адрес"));
        let (_, view) = generate_internal_page("about:home", "home", &storage, &http, true);
        assert!(view.contains("Новая вкладка"));
    }
}
