//! Built-in internal `about:*` pages, `view-source:` syntax viewer, error pages,
//! and live interactive WebGL 3D & compiled binary WebAssembly showcases.

use crate::storage::BrowserStorage;
use ferrum_net::{base64, HttpClient};

pub fn generate_internal_page(
    url_str: &str,
    path: &str,
    storage: &BrowserStorage,
    http: &HttpClient,
    dark_mode: bool,
) -> (String, String) {
    let page = path.trim().to_ascii_lowercase();
    match page.as_str() {
        "webgl" => (String::from("WebGL 3D Shader Studio — Ferrum"), page_webgl(dark_mode)),
        "wasm" => (String::from("WebAssembly Binary VM Lab — Ferrum"), page_wasm(dark_mode)),
        "demo" => (String::from("HTML5 / CSS3 / ES6+ JS Showcase — Ferrum"), page_demo(dark_mode)),
        "bookmarks" => (String::from("Закладки — Ferrum"), page_bookmarks(storage, dark_mode)),
        "history" => (String::from("История — Ferrum"), page_history(storage, dark_mode)),
        "downloads" => (String::from("Загрузки — Ferrum"), page_downloads(storage, dark_mode)),
        "cache" => (String::from("HTTP Кэш и Куки — Ferrum"), page_cache(http, dark_mode)),
        "settings" => (String::from("Настройки — Ferrum"), page_settings(storage, dark_mode)),
        "blank" => (String::from("about:blank"), String::from("<html><body></body></html>")),
        _ => {
            let _ = url_str;
            (String::from("Новая вкладка — Ferrum Browser"), page_home(storage, dark_mode))
        }
    }
}

fn theme_vars(dark: bool) -> &'static str {
    if dark {
        r#"
        :root {
            --bg: #0f1117;
            --surface: #181b24;
            --surface-2: #212634;
            --border: #2c3347;
            --text: #f1f5f9;
            --muted: #94a3b8;
            --accent: #3b82f6;
            --accent-2: #8b5cf6;
            --ok: #10b981;
        }
        "#
    } else {
        r#"
        :root {
            --bg: #f8fafc;
            --surface: #ffffff;
            --surface-2: #f1f5f9;
            --border: #e2e8f0;
            --text: #0f172a;
            --muted: #64748b;
            --accent: #2563eb;
            --accent-2: #7c3aed;
            --ok: #059669;
        }
        "#
    }
}

fn page_home(storage: &BrowserStorage, dark: bool) -> String {
    let vars = theme_vars(dark);
    let mut bookmark_cards = String::new();
    for b in storage.bookmarks.iter().take(8) {
        bookmark_cards.push_str(&format!(
            r#"<a class="dial" href="{url}">
                <div class="dial-title">{title}</div>
                <div class="dial-url">{url}</div>
            </a>"#,
            title = escape_html(&b.title),
            url = escape_html(&b.url),
        ));
    }

    format!(
        r##"<!DOCTYPE html>
<html>
<head>
<meta charset="utf-8">
<title>Новая вкладка — Ferrum Browser</title>
<style>
{vars}
* {{ box-sizing: border-box; }}
html, body {{
    margin: 0;
    padding: 0;
    background-color: var(--bg);
    color: var(--text);
    font-family: "Segoe UI", Arial, sans-serif;
}}
.container {{
    max-width: 960px;
    margin: 0 auto;
    padding: 36px 24px 48px 24px;
}}
.hero {{
    padding: 28px 32px;
    border-radius: 18px;
    background: linear-gradient(135deg, #1e3a8a, #4c1d95);
    color: #ffffff;
    box-shadow: 0 12px 28px rgba(0, 0, 0, 0.25);
    margin-bottom: 24px;
}}
.badge {{
    display: inline-block;
    padding: 4px 12px;
    border-radius: 999px;
    background-color: rgba(255, 255, 255, 0.16);
    font-size: 12px;
    font-weight: 700;
    margin-bottom: 10px;
}}
.hero h1 {{
    margin: 0 0 8px 0;
    font-size: 32px;
}}
.hero p {{
    margin: 0 0 18px 0;
    color: #dbeafe;
    font-size: 15px;
}}
.search-row {{
    display: flex;
    gap: 10px;
}}
.search-input {{
    flex: 1;
    height: 42px;
    padding: 8px 14px;
    border-radius: 10px;
    border: 1px solid rgba(255, 255, 255, 0.28);
    background-color: rgba(15, 23, 42, 0.55);
    color: #ffffff;
    font-size: 15px;
}}
.search-btn {{
    height: 42px;
    padding: 0 22px;
    border-radius: 10px;
    border: none;
    background-color: #3b82f6;
    color: #ffffff;
    font-weight: 700;
    font-size: 14px;
    cursor: pointer;
}}
.section-title {{
    font-size: 14px;
    font-weight: 700;
    text-transform: uppercase;
    color: var(--muted);
    margin: 22px 0 12px 0;
    letter-spacing: 0.6px;
}}
.labs-grid {{
    display: grid;
    grid-template-columns: repeat(3, 1fr);
    gap: 14px;
}}
.lab-card {{
    display: block;
    padding: 18px;
    border-radius: 14px;
    background-color: var(--surface);
    border: 1px solid var(--border);
    text-decoration: none;
    color: var(--text);
}}
.lab-tag {{
    display: inline-block;
    padding: 3px 9px;
    border-radius: 6px;
    font-size: 11px;
    font-weight: 700;
    background-color: var(--surface-2);
    color: var(--accent);
    margin-bottom: 8px;
}}
.lab-card h3 {{
    margin: 0 0 6px 0;
    font-size: 17px;
}}
.lab-card p {{
    margin: 0;
    font-size: 13px;
    color: var(--muted);
    line-height: 1.45;
}}
.dials-grid {{
    display: grid;
    grid-template-columns: repeat(4, 1fr);
    gap: 12px;
}}
.dial {{
    display: block;
    padding: 14px;
    border-radius: 12px;
    background-color: var(--surface);
    border: 1px solid var(--border);
    text-decoration: none;
    color: var(--text);
}}
.dial-title {{
    font-weight: 700;
    font-size: 14px;
    margin-bottom: 4px;
}}
.dial-url {{
    font-size: 12px;
    color: var(--muted);
}}
.footer-links {{
    margin-top: 26px;
    display: flex;
    gap: 18px;
    font-size: 13px;
}}
.footer-links a {{
    color: var(--accent);
    text-decoration: none;
}}
</style>
</head>
<body>
<div class="container">
    <div class="hero">
        <span class="badge">PURE RUST x64 • ZERO EXTERNAL CRATES</span>
        <h1>Ferrum Browser</h1>
        <p>Собственный движок с нуля: HTML5, CSS3, ES6+ JavaScript, WebGL 2.0 (GLSL), WebAssembly 1.0 и HTTPS/TLS.</p>
        <form action="https://html.duckduckgo.com/html/" method="GET">
            <div class="search-row">
                <input class="search-input" type="text" name="q" placeholder="Поиск в интернете через DuckDuckGo или введите URL в адресной строке...">
                <button class="search-btn" type="submit">Найти в сети</button>
            </div>
        </form>
    </div>

    <div class="section-title">Интерактивные демонстрации движка</div>
    <div class="labs-grid">
        <a class="lab-card" href="about:webgl">
            <span class="lab-tag">WEBGL 2.0 + GLSL</span>
            <h3>3D Shader Studio</h3>
            <p>Живой 3D-рендеринг с вершинными и фрагментными шейдерами GLSL, Z-буфером, освещением Фонга и управлением мышью.</p>
        </a>
        <a class="lab-card" href="about:wasm">
            <span class="lab-tag">WEBASSEMBLY 1.0</span>
            <h3>Wasm Binary VM Lab</h3>
            <p>Исполнение настоящего скомпилированного бинарного модуля .wasm в общей линейной памяти с отрисовкой на Canvas.</p>
        </a>
        <a class="lab-card" href="about:demo">
            <span class="lab-tag">HTML5 + CSS3 + ES6+</span>
            <h3>Web Platform Sandbox</h3>
            <p>Flexbox, CSS Grid, таблицы, SVG-векторы, кириллица TrueType и живые приложения на JavaScript и DOM API.</p>
        </a>
    </div>

    <div class="section-title">Быстрый доступ и закладки</div>
    <div class="dials-grid">
        {bookmark_cards}
    </div>

    <div class="footer-links">
        <a href="about:bookmarks">Закладки</a>
        <a href="about:history">История</a>
        <a href="about:downloads">Загрузки</a>
        <a href="about:cache">HTTP Кэш и Куки</a>
        <a href="about:settings">Настройки</a>
        <a href="https://example.com/">HTTPS (example.com)</a>
        <a href="https://news.ycombinator.com/">Hacker News</a>
    </div>
</div>
</body>
</html>"##
    )
}

fn page_webgl(dark: bool) -> String {
    let vars = theme_vars(dark);
    let tpl = r##"<!DOCTYPE html>
<html>
<head>
<meta charset="utf-8">
<title>WebGL 3D Shader Studio — Ferrum</title>
<style>
__VARS__
* { box-sizing: border-box; }
body {
    margin: 0;
    padding: 24px;
    background-color: var(--bg);
    color: var(--text);
    font-family: "Segoe UI", Arial, sans-serif;
}
.wrap { max-width: 920px; margin: 0 auto; }
.topbar {
    display: flex;
    justify-content: space-between;
    align-items: center;
    margin-bottom: 14px;
}
.topbar a { color: var(--accent); text-decoration: none; font-size: 14px; }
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
    background-color: var(--accent);
    color: #ffffff;
    border: none;
}
.stats {
    margin-left: auto;
    font-family: Consolas, monospace;
    font-size: 13px;
    color: var(--ok);
    padding: 7px 10px;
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
        <h2 style="margin:0;">WebGL 3D Programmable GLSL Studio</h2>
        <a href="about:home">← На главную</a>
    </div>
    <div class="panel">
        <div class="controls">
            <button class="btn btn-primary" id="btnCube">3D Куб (Phong GLSL)</button>
            <button class="btn" id="btnCrystal">3D Кристалл</button>
            <button class="btn" id="btnWave">GLSL Фрагментный Шейдер</button>
            <button class="btn" id="btnWire">Режим: Грани</button>
            <button class="btn" id="btnPause">Пауза / Старт</button>
            <span class="stats" id="fpsBox">WebGL 2.0 Ready</span>
        </div>
        <div class="stage">
            <canvas id="glCanvas" width="460" height="300"></canvas>
        </div>
        <div class="hint">Зажмите левую кнопку мыши на холсте для вращения 3D-камеры в реальном времени. Весь конвейер GLSL + Z-Buffer работает на чистом Rust!</div>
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
    e.target.textContent = wireframe ? 'Режим: Каркас' : 'Режим: Грани';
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
    tpl.replace("__VARS__", vars)
}

fn page_wasm(dark: bool) -> String {
    let vars = theme_vars(dark);
    let wasm_b64 = build_mandelbrot_wasm_base64();
    let tpl = r##"<!DOCTYPE html>
<html>
<head>
<meta charset="utf-8">
<title>WebAssembly Binary VM Lab — Ferrum</title>
<style>
__VARS__
* { box-sizing: border-box; }
body {
    margin: 0;
    padding: 24px;
    background-color: var(--bg);
    color: var(--text);
    font-family: "Segoe UI", Arial, sans-serif;
}
.wrap { max-width: 920px; margin: 0 auto; }
.topbar {
    display: flex;
    justify-content: space-between;
    align-items: center;
    margin-bottom: 14px;
}
.topbar a { color: var(--accent); text-decoration: none; font-size: 14px; }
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
.btn-primary { background-color: var(--accent); color: #ffffff; border: none; }
.metrics {
    margin-top: 12px;
    padding: 12px 14px;
    border-radius: 10px;
    background-color: var(--surface-2);
    font-family: Consolas, monospace;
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
        <h2 style="margin:0;">WebAssembly 1.0 Binary Execution Lab</h2>
        <a href="about:home">← На главную</a>
    </div>
    <div class="panel">
        <div class="controls">
            <button class="btn btn-primary" id="btnZoomIn">Приблизить (×1.8)</button>
            <button class="btn" id="btnZoomOut">Отдалить</button>
            <button class="btn" id="btnSeahorse">Долина Морских Коньков</button>
            <button class="btn" id="btnPalette">Сменить палитру</button>
            <button class="btn" id="btnReset">Сброс</button>
            <button class="btn" id="btnFib">Тест Wasm fib(20)</button>
        </div>
        <div style="text-align:center;">
            <canvas id="wasmCanvas" width="320" height="210"></canvas>
        </div>
        <div class="metrics" id="wasmMetrics">Загрузка бинарного модуля WebAssembly...</div>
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

    metricsEl.textContent =
        `Wasm VM OK | Размер: ${w}x${h} | Итераций f64 в Wasm: ${totalIters} | Время Wasm: ${dt} мс | Центр: (${cx.toFixed(4)}, ${cy.toFixed(4)})`;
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
    metricsEl.textContent = `Рекурсивный вызов Wasm fib(20) = ${res} (выполнено за ${dt} мс)`;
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
    tpl.replace("__VARS__", vars)
        .replace("__WASM_B64__", &wasm_b64)
}

fn page_demo(dark: bool) -> String {
    let vars = theme_vars(dark);
    let tpl = r##"<!DOCTYPE html>
<html>
<head>
<meta charset="utf-8">
<title>HTML5 / CSS3 / ES6+ JS Showcase — Ferrum</title>
<style>
__VARS__
* { box-sizing: border-box; }
body {
    margin: 0;
    padding: 24px;
    background-color: var(--bg);
    color: var(--text);
    font-family: "Segoe UI", Arial, sans-serif;
}
.wrap { max-width: 940px; margin: 0 auto; }
.topbar {
    display: flex;
    justify-content: space-between;
    align-items: center;
    margin-bottom: 16px;
}
.topbar a { color: var(--accent); text-decoration: none; }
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
.card h3 { margin: 0 0 10px 0; }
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
    background-color: var(--accent);
    color: #ffffff;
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
th { background-color: var(--surface-2); }
</style>
</head>
<body>
<div class="wrap">
    <div class="topbar">
        <h2 style="margin:0;">Демонстрация веб-платформы Ferrum</h2>
        <a href="about:home">← На главную</a>
    </div>

    <div class="grid">
        <div class="card">
            <h3>1. Живое приложение ES6+ JS &amp; DOM</h3>
            <div class="todo-row">
                <input class="todo-input" id="taskInput" type="text" placeholder="Новая задача...">
                <button class="btn" id="addBtn">Добавить</button>
            </div>
            <ul id="taskList">
                <li>Собственный парсер HTML5 и CSS3</li>
                <li>Рендерер шрифтов TrueType (Кириллица + Латиница)</li>
                <li>Движок ES6+ JS, WebGL 2.0 и WebAssembly</li>
            </ul>
        </div>

        <div class="card">
            <h3>2. Векторная графика Inline SVG</h3>
            <p style="color:var(--muted); font-size:13px;">Отрисовано нашим векторным растеризатором SVG:</p>
            <svg width="260" height="110" viewBox="0 0 260 110">
                <rect x="4" y="4" width="252" height="102" fill="#1e293b" stroke="#3b82f6" stroke-width="2" />
                <circle cx="55" cy="55" r="32" fill="#3b82f6" />
                <polygon points="130,22 164,88 96,88" fill="#10b981" />
                <path d="M 185 75 Q 210 15 238 75" fill="none" stroke="#f59e0b" stroke-width="4" />
            </svg>
        </div>

        <div class="card">
            <h3>3. Подсистемы движка (HTML Table)</h3>
            <table>
                <thead>
                    <tr><th>Крейт</th><th>Назначение</th><th>Статус</th></tr>
                </thead>
                <tbody>
                    <tr><td><code>ferrum_platform</code></td><td>Win32 x64, Schannel TLS, GDI TTF</td><td>OK</td></tr>
                    <tr><td><code>ferrum_render</code></td><td>2D SDF, TrueType, Canvas 2D</td><td>OK</td></tr>
                    <tr><td><code>ferrum_webgl</code></td><td>Компилятор GLSL ES, 3D Z-Buffer</td><td>OK</td></tr>
                    <tr><td><code>ferrum_wasm</code></td><td>Декодер и стек-ВМ WebAssembly 1.0</td><td>OK</td></tr>
                </tbody>
            </table>
        </div>

        <div class="card">
            <h3>4. Интерактивный Canvas 2D</h3>
            <canvas id="c2d" width="360" height="140"></canvas>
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
ctx.fillText('HTML5 Canvas 2D Context — Pure Rust', 18, 30);
</script>
</body>
</html>"##;
    tpl.replace("__VARS__", vars)
}

fn page_bookmarks(storage: &BrowserStorage, dark: bool) -> String {
    let vars = theme_vars(dark);
    let mut rows = String::new();
    for b in &storage.bookmarks {
        rows.push_str(&format!(
            r#"<div class="item">
                <a class="title" href="{url}">{title}</a>
                <span class="url">{url}</span>
            </div>"#,
            title = escape_html(&b.title),
            url = escape_html(&b.url),
        ));
    }
    format!(
        r##"<!DOCTYPE html>
<html><head><meta charset="utf-8"><title>Закладки</title>
<style>
{vars}
body {{ margin:0; padding:28px; background:var(--bg); color:var(--text); font-family:"Segoe UI",sans-serif; }}
.wrap {{ max-width:780px; margin:0 auto; }}
.item {{ padding:14px 16px; border-radius:10px; background:var(--surface); border:1px solid var(--border); margin-bottom:10px; }}
.title {{ font-weight:700; color:var(--accent); text-decoration:none; display:block; margin-bottom:4px; }}
.url {{ font-size:12px; color:var(--muted); }}
</style></head>
<body><div class="wrap">
    <h2>Сохранённые закладки ({count})</h2>
    <p style="color:var(--muted); font-size:13px;">Нажмите ★ в адресной строке или <code>Ctrl+D</code> на любой странице, чтобы добавить или удалить закладку.</p>
    {rows}
    <p><a href="about:home" style="color:var(--accent);">← Вернуться на главную</a></p>
</div></body></html>"##,
        count = storage.bookmarks.len()
    )
}

fn page_history(storage: &BrowserStorage, dark: bool) -> String {
    let vars = theme_vars(dark);
    let mut rows = String::new();
    if storage.history.is_empty() {
        rows.push_str("<p>История посещений пока пуста.</p>");
    } else {
        for h in storage.history.iter().rev().take(100) {
            rows.push_str(&format!(
                r#"<div class="item">
                    <a class="title" href="{url}">#{idx} — {title}</a>
                    <span class="url">{url}</span>
                </div>"#,
                idx = h.visit_index,
                title = escape_html(&h.title),
                url = escape_html(&h.url),
            ));
        }
    }
    format!(
        r##"<!DOCTYPE html>
<html><head><meta charset="utf-8"><title>История</title>
<style>
{vars}
body {{ margin:0; padding:28px; background:var(--bg); color:var(--text); font-family:"Segoe UI",sans-serif; }}
.wrap {{ max-width:780px; margin:0 auto; }}
.item {{ padding:12px 16px; border-radius:10px; background:var(--surface); border:1px solid var(--border); margin-bottom:8px; }}
.title {{ font-weight:600; color:var(--accent); text-decoration:none; display:block; }}
.url {{ font-size:12px; color:var(--muted); }}
</style></head>
<body><div class="wrap">
    <h2>История посещений ({count})</h2>
    {rows}
    <p><a href="about:home" style="color:var(--accent);">← Вернуться на главную</a></p>
</div></body></html>"##,
        count = storage.history.len()
    )
}

fn page_downloads(storage: &BrowserStorage, dark: bool) -> String {
    let vars = theme_vars(dark);
    let mut rows = String::new();
    if storage.downloads.is_empty() {
        rows.push_str("<p>Загруженных файлов пока нет. Все загрузки сохраняются в локальную папку <code>./browser_data/downloads/</code>.</p>");
    } else {
        for d in storage.downloads.iter().rev() {
            rows.push_str(&format!(
                r#"<div class="item">
                    <div class="title">{name} ({kb:.1} КБ)</div>
                    <div class="url">Источник: {url}</div>
                    <div class="url">Сохранено: <code>{path}</code></div>
                </div>"#,
                name = escape_html(&d.filename),
                kb = d.size_bytes as f32 / 1024.0,
                url = escape_html(&d.url),
                path = escape_html(&d.saved_rel_path),
            ));
        }
    }
    format!(
        r##"<!DOCTYPE html>
<html><head><meta charset="utf-8"><title>Загрузки — Ferrum</title>
<style>
{vars}
body {{ margin:0; padding:28px; background:var(--bg); color:var(--text); font-family:"Segoe UI",sans-serif; }}
.wrap {{ max-width:780px; margin:0 auto; }}
.item {{ padding:12px 16px; border-radius:10px; background:var(--surface); border:1px solid var(--border); margin-bottom:8px; }}
.title {{ font-weight:700; margin-bottom:4px; }}
.url {{ font-size:12px; color:var(--muted); }}
</style></head>
<body><div class="wrap">
    <h2>Менеджер загрузок ({count})</h2>
    {rows}
    <p><a href="about:home" style="color:var(--accent);">← Вернуться на главную</a></p>
</div></body></html>"##,
        count = storage.downloads.len()
    )
}

fn page_cache(http: &HttpClient, dark: bool) -> String {
    let vars = theme_vars(dark);
    let stats = http.cache.stats();
    let cookie_count = http.cookies.total_count();
    let mut rows = String::new();
    for (url, size, etag, fresh) in http.cache.list_entries().into_iter().take(60) {
        rows.push_str(&format!(
            "<tr><td>{}</td><td>{:.1} КБ</td><td>{}</td><td>{}</td></tr>",
            escape_html(&url),
            size as f32 / 1024.0,
            if fresh { "Свежий (Fresh)" } else { "Ревалидация (Stale)" },
            escape_html(etag.as_deref().unwrap_or("—")),
        ));
    }
    if rows.is_empty() {
        rows.push_str("<tr><td colspan=\"4\">Кэш пока пуст — откройте любой веб-сайт.</td></tr>");
    }
    format!(
        r##"<!DOCTYPE html>
<html><head><meta charset="utf-8"><title>HTTP Кэш и Куки — Ferrum</title>
<style>
{vars}
body {{ margin:0; padding:28px; background:var(--bg); color:var(--text); font-family:"Segoe UI",sans-serif; }}
.wrap {{ max-width:900px; margin:0 auto; }}
.cards {{ display:grid; grid-template-columns:repeat(4,1fr); gap:12px; margin-bottom:18px; }}
.card {{ padding:14px; border-radius:12px; background:var(--surface); border:1px solid var(--border); }}
.num {{ font-size:22px; font-weight:700; color:var(--accent); }}
.lbl {{ font-size:12px; color:var(--muted); }}
table {{ width:100%; border-collapse:collapse; background:var(--surface); }}
th, td {{ border:1px solid var(--border); padding:8px; font-size:12px; text-align:left; }}
th {{ background:var(--surface-2); }}
</style></head>
<body><div class="wrap">
    <h2>RFC 9111 HTTP Кэш и Хранилище Куки</h2>
    <div class="cards">
        <div class="card"><div class="num">{entries}</div><div class="lbl">Записей в кэше</div></div>
        <div class="card"><div class="num">{kb:.1} КБ</div><div class="lbl">Размер кэша в ОЗУ</div></div>
        <div class="card"><div class="num">{hits} / {reval}</div><div class="lbl">Попаданий / 304</div></div>
        <div class="card"><div class="num">{cookies}</div><div class="lbl">Активных куки</div></div>
    </div>
    <table>
        <thead><tr><th>URL</th><th>Размер</th><th>Статус</th><th>ETag</th></tr></thead>
        <tbody>{rows}</tbody>
    </table>
    <p><a href="about:home" style="color:var(--accent);">← Вернуться на главную</a></p>
</div></body></html>"##,
        entries = stats.entries,
        kb = stats.total_bytes as f32 / 1024.0,
        hits = stats.hits,
        reval = stats.revalidations,
        cookies = cookie_count,
    )
}

fn page_settings(storage: &BrowserStorage, dark: bool) -> String {
    let vars = theme_vars(dark);
    format!(
        r##"<!DOCTYPE html>
<html><head><meta charset="utf-8"><title>Настройки — Ferrum</title>
<style>
{vars}
body {{ margin:0; padding:28px; background:var(--bg); color:var(--text); font-family:"Segoe UI",sans-serif; }}
.wrap {{ max-width:760px; margin:0 auto; }}
.card {{ padding:18px; border-radius:12px; background:var(--surface); border:1px solid var(--border); margin-bottom:14px; }}
code {{ background:var(--surface-2); padding:2px 6px; border-radius:4px; }}
</style></head>
<body><div class="wrap">
    <h2>Настройки и сведения о Ferrum Browser</h2>
    <div class="card">
        <h3>Текущая конфигурация</h3>
        <p>Архитектура: <code>x86_64 (64-bit Native Rust)</code></p>
        <p>Тема оформления: <code>{theme}</code> (переключается кнопкой ☀/☾ на панели инструментов)</p>
        <p>Домашняя страница: <code>{home}</code></p>
        <p>Поисковая система омнибокса: <code>{search}</code></p>
        <p>JavaScript / WebGL / WebAssembly: <code>Включены</code></p>
        <p>Локальная папка профиля: <code>./browser_data/</code></p>
    </div>
    <p><a href="about:home" style="color:var(--accent);">← Вернуться на главную</a></p>
</div></body></html>"##,
        theme = if dark { "Тёмная (Dark)" } else { "Светлая (Light)" },
        home = escape_html(&storage.settings.home_url),
        search = escape_html(&storage.settings.search_template),
    )
}

pub fn generate_view_source_page(target_url: &str, raw_html: &str, dark: bool) -> String {
    let vars = theme_vars(dark);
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
<html><head><meta charset="utf-8"><title>view-source:{url}</title>
<style>
{vars}
body {{ margin:0; padding:16px; background:var(--bg); color:var(--text); font-family:Consolas,monospace; font-size:13px; }}
.hdr {{ padding:10px 14px; border-radius:8px; background:var(--surface); border:1px solid var(--border); margin-bottom:12px; }}
.code {{ padding:14px; border-radius:8px; background:var(--surface); border:1px solid var(--border); white-space:pre-wrap; }}
.ln {{ color:var(--muted); margin-right:12px; }}
</style></head>
<body>
    <div class="hdr">Исходный HTML-код: <b>{url}</b></div>
    <div class="code">{lines_html}</div>
</body></html>"##,
        url = escape_html(target_url)
    )
}

pub fn generate_error_page(url: &str, error_msg: &str, dark: bool) -> String {
    let vars = theme_vars(dark);
    format!(
        r##"<!DOCTYPE html>
<html><head><meta charset="utf-8"><title>Ошибка загрузки страницы</title>
<style>
{vars}
body {{ margin:0; padding:48px 24px; background:var(--bg); color:var(--text); font-family:"Segoe UI",sans-serif; }}
.card {{ max-width:620px; margin:0 auto; padding:28px; border-radius:16px; background:var(--surface); border:1px solid var(--border); }}
.err {{ padding:12px; border-radius:8px; background:var(--surface-2); font-family:Consolas,monospace; font-size:13px; color:#ef4444; margin:14px 0; }}
.btn {{ display:inline-block; padding:8px 18px; border-radius:8px; background:var(--accent); color:#fff; text-decoration:none; font-weight:600; margin-right:10px; }}
</style></head>
<body>
    <div class="card">
        <h2 style="margin-top:0;">Не удалось открыть страницу</h2>
        <p>Адрес: <b>{u}</b></p>
        <div class="err">{e}</div>
        <a class="btn" href="{u}">Повторить попытку</a>
        <a href="about:home" style="color:var(--accent);">На главную</a>
    </div>
</body></html>"##,
        u = escape_html(url),
        e = escape_html(error_msg),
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
