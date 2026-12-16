<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/horizontal-on-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="assets/brand/horizontal-on-light.png">
    <img src="assets/brand/horizontal-on-light.png" alt="Ferrum Browser" width="640">
  </picture>
</p>

<h1 align="center">Ferrum Browser</h1>

<p align="center">
  <strong>A full-featured x64 web browser and modular web engine written from scratch in pure Rust.</strong><br>
  No Chromium, WebView2, CEF, Gecko, WebKit or V8 — and <strong>zero external crates</strong>.
</p>

<p align="center">
  <strong>English</strong> · <a href="README.ru.md">Русский</a>
</p>

<p align="center">
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-2ea44f"></a>
  <img alt="Rust" src="https://img.shields.io/badge/Rust-1.85%2B%20%C2%B7%20Edition%202024-orange?logo=rust&amp;logoColor=white">
  <img alt="Zero external crates" src="https://img.shields.io/badge/external%20crates-0-blue">
  <img alt="Platform: Windows x64" src="https://img.shields.io/badge/platform-Windows%20x64%20(primary)-0078D6?logo=windows&amp;logoColor=white">
  <img alt="Test262: 99.29%" src="https://img.shields.io/badge/Test262-99.29%25%20(65%2C484%2F65%2C951)-brightgreen">
</p>

<p align="center">
  <a href="https://t.me/ArchTeamAI"><img alt="Telegram — ArchTeamAI" src="https://img.shields.io/badge/Telegram-ArchTeamAI-26A5E4?style=for-the-badge&amp;logo=telegram&amp;logoColor=white"></a>
  <a href="https://x.com/askid_mobile"><img alt="X (Twitter) — @askid_mobile" src="https://img.shields.io/badge/X-@askid_mobile-000000?style=for-the-badge&amp;logo=x&amp;logoColor=white"></a>
</p>

---

## What is Ferrum Browser?

**Ferrum Browser** is a complete 64-bit web browser and browser engine written **entirely from scratch in pure Rust**. It does not wrap Chromium, WebView2, CEF, Gecko, WebKit or V8, and it does not depend on a single external crate — every subsystem lives in this repository and builds with the Rust standard library alone.

From HTTP/1.1, HTTP/2 and HTTP/3 (QUIC), TLS 1.2/1.3, streaming `gzip`/`deflate`/`brotli`, 39 WHATWG encodings, image decoders (PNG, JPEG, GIF, BMP, ICO, SVG) and a TrueType/WOFF/WOFF2 font rasterizer — to HTML5/CSS3 parsers, a layout engine, an **ECMAScript 2026** interpreter, a **WebAssembly 1.0 + Threads/Atomics** VM, an **MSE/AV1/H.264/Opus/AAC** media pipeline and a **WebGL 1.0/2.0 (GLSL)** 3D pipeline: all of it is implemented here from first principles.

## Why Ferrum is special

- **Truly zero dependencies.** No `crates.io` graph, no vendored C/C++ engines, no hidden dynamic libraries. `cargo build` works offline and every line of code is auditable in one workspace.
- **A complete vertical stack.** Most projects cover one layer (HTML parsing, or a JS runtime, or a renderer). Ferrum connects a network stack, browser sandbox, DOM, CSS cascade, layout, rasterizer, JavaScript, WebAssembly, WebGL, media and a real desktop UI into one working browser.
- **Modular by design.** Every subsystem is a separate Rust crate with a small public surface. You can use the whole browser, or take only `ferrum_html` + `ferrum_css` to parse a page, or `ferrum_js` as an embeddable JS runtime, or `ferrum_net` for an HTTP client.
- **Standards-first implementation.** EcmaScript conformance is measured with the official Test262 suite (99.29% across 65,951 modes in the audited 20-section set; 16 of 20 sections at 100%), Web platform APIs with WPT suites, and performance against Chrome 158 is recorded in [docs/BENCHMARKS.md](docs/BENCHMARKS.md).
- **Fast where it matters.** Hand-written x86-64 AVX2 `asm!` compositor with portable fallback, runtime SIMD dispatch, a 39.9 ms cold start, streaming decompression without double buffering, a numeric-loop JIT-free fast path in the JS VM, and a compact event-driven browser shell.
- **Security by construction.** Each tab runs in a separate sandboxed Windows AppContainer process with crash recovery, behind CSP, HSTS, COOP/COEP/CORP, SRI, a Public Suffix List cookie jar, strict TLS 1.2/1.3 with OCSP/CRL checks and hardened binary decoders.
- **Small team, big ownership.** One workspace, one language, one build command. Easy to study, fork, embed and extend.

## What you can use it for

- **As a browser** — a lightweight, self-contained Windows x64 browser with tabs, omnibox, bookmarks, history, downloads, find-in-page, zoom, built-in DevTools (Elements, Console REPL, Network) and a modern dark/light UI.
- **As an HTML/CSS extraction toolkit** — for price monitors, Telegram bots, crawlers and document processors: parse an HTML page with `ferrum_html`, query elements with `ferrum_css`, and get structured data without a browser runtime or crates.io dependencies.
- **As a web engine for Rust apps** — embed a full page renderer, a JS runtime or a WebAssembly VM in your own desktop tool, dashboard, documentation viewer or testing harness.
- **For browser engineering and education** — a readable end-to-end implementation of the pieces browsers are made of: network protocols, parsers, layout, graphics, garbage collection, media and GPU-style pipelines.
- **As a foundation for your own browser** — reuse the crates, replace the shell or extend the engine; MIT license, zero external dependencies.

## Main capabilities

### Browser engine (HTML5, CSS3, layout, graphics)

- **HTML5**: streaming tokenizer, error-tolerant DOM tree builder (implicit tag closing, void elements, SVG subtrees, HTML entities), compact index-based DOM arena (`NodeId`) without leaks, live `innerHTML`, Shadow DOM and Custom Elements.
- **CSS3**: full selector engine (`querySelector` / `querySelectorAll`, `:nth-child`, `:not`, `:hover`, `:focus`, attribute selectors and more), specificity and cascade, CSS variables `var(--custom)`, `calc()` expressions, `@media` queries (`min-width`, `max-width`, `prefers-color-scheme`), UA stylesheet.
- **Layout**: Block, Inline (line breaking by glyph metrics), Flexbox, CSS Grid, HTML Tables (`colspan`, automatic column widths), Floats, positioning (`relative`, `absolute`, `fixed`), stacking contexts (`z-index`), hit testing.
- **2D renderer**: analytic SDF rasterization of rounded rectangles, borders, soft shadows (`box-shadow`), linear and radial gradients, Bézier curves and SVG paths; full HTML5 `<canvas>` 2D context.
- **Fonts and SIMD**: own TrueType (`.ttf`) / WOFF / WOFF2 parser and antialiased rasterizer (`cmap` formats 4/12, simple and composite glyphs, kerning, LRU glyph cache, Cyrillic/Latin/special symbols, embedded fallback font); x86-64 AVX2 `asm!` compositing and NV12 → BGRA conversion with runtime detection and `--features portable-pixels` fallback.

### JavaScript (`ferrum_js`)

- Lexer, Pratt parser and interpreter for **ECMAScript 2026**: classes and private elements, ES modules (`import`/`export`), `Promise` / `async` / `await`, async generators and iterators, `Proxy` / `Reflect`, `Intl`, `Temporal`, Unicode `RegExp`, Mark-and-Sweep GC, budget-controlled execution for safe pages.
- **Web platform APIs**: `fetch`, `ReadableStream` / `WritableStream` / `TransformStream`, `XMLHttpRequest` (including `responseXML`), `WebSocket`, `EventSource`, `IndexedDB`, `CacheStorage`, `StorageBuckets`, Origin Private File System (`fs`), `localStorage` / `sessionStorage`, Custom Elements / Shadow DOM, `MutationObserver` / `ResizeObserver` / `IntersectionObserver`, `TrustedTypes`, DOM events, canvas, history, timers, workers.
- **Binary data and concurrency**: `ArrayBuffer`, resizable buffers, `SharedArrayBuffer`, `Atomics` (incl. `waitAsync`), `DataView`, all `TypedArray` types including `Float16Array`, `DedicatedWorker`, `MessageChannel` / `BroadcastChannel`, `TextEncoder` / `TextDecoder` (all 39 WHATWG encodings).
- Tested against the official Test262 revision from December 2026: **65,484 / 65,951 modes (99.29%)** in the audited 20-section set, with 16 sections at 100%; targeted conformance fixes cover Annex B, eval declaration instantiation, early parser errors, RegExp legacy semantics and WeakRef/FinalizationRegistry descriptors.

### WebAssembly, WebGL and media

- **WebAssembly 1.0 + Threads/Atomics (`ferrum_wasm`)**: full `.wasm` decoder (`\0asm`), validator and stack VM (`i32`, `i64`, `f32`, `f64`, `call_indirect`, `sign-ext`, `bulk-memory`, `trunc-sat`, full atomic `0xFE` instruction set, `memory.grow/copy/fill`); JS API `WebAssembly.Module` / `Instance` / `Memory` (including `{ shared: true }` → Worker) / `Table` / `Global` / `instantiate` / `compile` / `compileStreaming` / `validate`.
- **WebGL 1.0 / 2.0 (`ferrum_webgl`)**: own **GLSL ES 1.00 / 3.00** compiler (`vec2/3/4`, `mat2/3/4`, `sampler2D`, swizzling, built-in geometric/trigonometric functions, user functions and loops), vertex/fragment shaders, VBO/IBO/VAO, FBO render-to-texture, perspective-correct barycentric interpolation (`1/w`), Z-buffer, culling, alpha blending, 2D textures and mipmaps.
- **Media (`ferrum_media`)**: `<video>` / `<audio>`, `MediaSource` / `SourceBuffer` with ABR, `remove()`, `timestampOffset`, `sequence`/`segments`; decoding of H.264/AVC, AV1, VP9/WebM, AAC, Opus and MP3 through Windows Media Foundation with buffer-memory limits and `Range` / `If-Range` support.

### Network, storage and security

- **Protocols**: HTTP/1.1, HTTP/2 (ALPN `h2`) and HTTP/3 (QUIC), native HTTPS TLS 1.2 / 1.3 with SNI and OCSP/CRL checks through Windows Schannel, RFC 9111 HTTP cache (RAM LRU + disk, `ETag`/`If-None-Match`, `Last-Modified`, `If-Range` for 96+ MiB files) and RFC 6265bis cookie jar (`HttpOnly`, `Secure`, `SameSite`, `Partitioned`, `__Host-`/`__Secure-`, Public Suffix List).
- **Transport hardening**: streaming `gzip` / `deflate` / Brotli with zip-bomb protection (64 MiB), Subresource Integrity (SRI) verified before data is exposed, HSTS, CSP, COOP/COEP/CORP, CORS, cross-origin isolation, CRLF-injection protection, strict same-origin and scheme redirect rules.
- **Sandboxed tabs**: each tab runs in an isolated Windows AppContainer process with crash recovery and no console windows; profile data, cache and downloads are stored locally.
- **Image decoders**: hardened PNG, JPEG (baseline & progressive DCT), GIF (LZW), BMP, ICO and SVG decoders.

### Browser UI and DevTools

- Multi-tab UI with tab overflow and recently closed tab restore (`Ctrl+Shift+T`).
- Omnibox with URL/search autofill, security/TLS/cache/cookie popover, bookmarks bar, history, downloads manager (`about:downloads`), find-in-page, zoom 50–300%, dark and light themes.
- Built-in **DevTools** (`F12` / `Ctrl+Shift+I`): DOM and computed CSS inspector (`Elements` + “Inspect element”), interactive JS REPL (`Console`), network monitor with cache indicators (`Network`).
- Built-in pages: `about:home`, `about:demo`, `about:webgl`, `about:wasm`, `about:bookmarks`, `about:history`, `about:downloads`, `about:cache`, `about:settings`, and `view-source:`.

## Architecture

The workspace contains 11 Rust crates — all with **zero external dependencies**:

| Crate | Responsibility |
|---|---|
| `ferrum_platform` | OS abstraction layer: Win32 windowing, High-DPI, Schannel TLS, fonts, Media Foundation, WASAPI, AppContainer sandbox, HTTP/2/3 primitives and AVX2 pixel kernels |
| `ferrum_net` | URL parser, HTTP/1.1, HTTP/2, HTTP/3 (QUIC), TLS client, HTTP cache, cookies, 39 WHATWG encodings, DEFLATE/Gzip/Brotli |
| `ferrum_html` | HTML5 tokenizer, error-tolerant tree builder, entity decoder, DOM arena, mutations |
| `ferrum_css` | CSS3 tokenizer/parser, selectors, specificity and cascade, values/math, variables, media queries, UA stylesheet |
| `ferrum_layout` | Block, inline, flex, grid, table, floats, positioning, stacking contexts, paint and hit-testing |
| `ferrum_render` | 2D SDF rasterizer, gradients, shadows, Bézier/SVG paths, TrueType/WOFF fonts, WebGL-less Canvas 2D |
| `ferrum_image` | Pure-Rust PNG, JPEG, GIF, BMP, ICO and SVG decoders |
| `ferrum_js` | ECMAScript 2026 engine, DOM/Web APIs, workers, streams, storage, fetch/XHR/WebSocket, MSE/WebGL bindings |
| `ferrum_wasm` | WebAssembly 1.0 + Threads/Atomics decoder, validator and VM |
| `ferrum_webgl` | GLSL ES 1.00/3.00 compiler and WebGL 1.0/2.0 3D pipeline |
| `ferrum_media` | Media containers, MSE/ABR, H.264/AV1/VP9/AAC/Opus/MP3 through Media Foundation |

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the full dependency graph and data flow.

## Standards and benchmarks

- **Test262 (official suite, Dec 2026 revision, `e4a5a93b…`)**: `65,484 / 65,951` modes (**99.29%**) on the audited 20-section set; 16 of 20 sections at 100%, including `Array`, `Object`, `JSON`, `Promise`, `Map`, `Set`, `Reflect`, `Math`, `Number`, `Date`.
- **WPT (15 pinned sets)**: 10 sets at 100% (`webstorage`, `IndexedDB`, `fs`, `storage/buckets`, `cache-storage`, `streams` and related); partial coverage in `xhr` (73/74 files, 581/1), `fetch/api/*`, `streams/readable-streams`.
- **Performance**: AVX2 `asm!` compositor up to 11.76× faster than the portable path; cold GUI start 39.9 ms; 20 tabs at 717 MiB working set; 30-minute MSE + ABR stress test streams 42 MiB while retaining 1.86 MiB in RAM.
- Full methodology and tables: [docs/BENCHMARKS.md](docs/BENCHMARKS.md), [docs/NETWORKING_AND_SECURITY.md](docs/NETWORKING_AND_SECURITY.md), [docs/JS_WASM_WEBGL.md](docs/JS_WASM_WEBGL.md), [docs/RENDERING_AND_LAYOUT.md](docs/RENDERING_AND_LAYOUT.md).

## Quick start (Windows x64)

Requirements: Rust 1.85+ (`x86_64-pc-windows-msvc`, Edition 2024). No external libraries or package downloads are required.

```bash
git clone https://github.com/askidmobile/ferrum-browser.git
cd ferrum-browser

# Build and launch the browser in release mode (recommended for 60 FPS WebGL/Wasm)
cargo run --release

# Run the complete unit, integration and security test suite
cargo test --workspace --locked

# Optional: live audit (BadSSL TLS checks + Wikipedia/GitHub/HN render benchmark + HTTP cache)
cargo test --release --test live_audit -- --ignored --nocapture
```

Primary target: **Windows x64**. The platform layer (`ferrum_platform`) is isolated for porting to Linux and macOS.

## Keyboard shortcuts

| Shortcut | Action |
|---|---|
| `Ctrl + T` | New tab |
| `Ctrl + Shift + T` | Reopen last closed tab |
| `Ctrl + W` | Close tab |
| `Ctrl + Tab` / `Ctrl + Shift + Tab` | Next / previous tab |
| `Ctrl + 1..9` | Switch to tab by number |
| `Ctrl + L` | Focus omnibox |
| `Ctrl + R` / `F5` | Reload |
| `Ctrl + Shift + R` / `Ctrl + F5` | Hard reload (bypass HTTP cache) |
| `Alt + Left` / `Alt + Right` | Back / forward |
| `Ctrl + D` | Toggle bookmark |
| `Ctrl + H` / `Ctrl + J` | History / Downloads |
| `Ctrl + F` | Find in page |
| `Ctrl + U` | View page source (`view-source:`) |
| `Ctrl + +` / `Ctrl + -` / `Ctrl + 0` | Zoom in / out / reset |
| `F12` / `Ctrl + Shift + I` | Toggle DevTools |

## Project status and honest limitations

Ferrum is an active, ambitious project showing that a complete browser engine can be built in pure Rust with zero dependencies.

- **Not yet a fully polished daily driver** for every website; compatibility work is ongoing.
- **Windows x64 is the primary target**; Linux/macOS support requires porting `ferrum_platform`.
- Some advanced web standards are still in progress: Source Map format (ECMA-426) and a full debugger are not implemented; a few ECMAScript edge cases and full Unicode-version alignment remain on the roadmap (see [docs/BENCHMARKS.md](docs/BENCHMARKS.md)).
- Built-in QA suites and reproducible benchmarks are part of the repository — see [CONTRIBUTING.md](CONTRIBUTING.md).

## Contributing

Issues, ideas and pull requests are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md) first; the project keeps the **zero external crate** rule, prefers standard-library and platform APIs, and asks for tests and measurements with behaviour changes.

## License

MIT © Anton Pavlov. See [LICENSE](LICENSE) and [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for embedded standard tables and notices (WHATWG Encoding, Unicode CLDR, IANA TZDB, Public Suffix List, Brotli RFC 7932).

## Community and contacts

- **Telegram channel:** [t.me/ArchTeamAI](https://t.me/ArchTeamAI)
- **X (Twitter):** [@askid_mobile](https://x.com/askid_mobile)
- **Author:** Anton Pavlov ([@askidmobile](https://github.com/askidmobile))

If Ferrum Browser is useful to you, give it a star, subscribe to the Telegram channel and follow on X — that is the best way to support the project.
