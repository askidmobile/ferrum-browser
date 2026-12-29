<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/horizontal-on-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="assets/brand/horizontal-on-light.png">
    <img src="assets/brand/horizontal-on-light.png" alt="Ferrum Browser" width="640">
  </picture>
</p>

<h1 align="center">Ferrum Browser</h1>

<p align="center">
  <strong>A Windows x64 browser with a modular web engine written in Rust.</strong><br>
  Ferrum has its own rendering and JavaScript engines and uses <strong>zero external Rust crates</strong>.
</p>

<p align="center">
  <strong>English</strong> · <a href="README.ru.md">Русский</a>
</p>

<p align="center">
  <a href="LICENSE"><img alt="License: MITNC-1.0" src="https://img.shields.io/badge/License-MITNC--1.0-red.svg"></a>
  <img alt="Rust edition 2024" src="https://img.shields.io/badge/Rust-Edition%202024-orange?logo=rust&amp;logoColor=white">
  <img alt="Zero external crates" src="https://img.shields.io/badge/external%20crates-0-blue">
  <img alt="Platform: Windows x64" src="https://img.shields.io/badge/platform-Windows%20x64%20(primary)-0078D6?logo=windows&amp;logoColor=white">
  <a href="docs/BENCHMARKS.md"><img alt="Test262 and WPT reports" src="https://img.shields.io/badge/Test262%20%26%20WPT-reports-238636"></a>
</p>

<p align="center">
  <a href="https://t.me/ArchTeamAI"><img alt="Telegram — ArchTeamAI" src="https://img.shields.io/badge/Telegram-ArchTeamAI-26A5E4?style=for-the-badge&amp;logo=telegram&amp;logoColor=white"></a>
  <a href="https://x.com/askid_mobile"><img alt="X (Twitter) — @askid_mobile" src="https://img.shields.io/badge/X-@askid_mobile-000000?style=for-the-badge&amp;logo=x&amp;logoColor=white"></a>
</p>

---

## What is Ferrum Browser?

**Ferrum Browser** is a desktop browser built around its own web engine. A page travels from the HTTP client through the HTML parser, DOM, CSS and layout engines to the pixels on screen. The JavaScript interpreter can update the same DOM while the page is loading.

The browser shell and 11 library crates live in this repository. On Windows, Ferrum uses system services including Schannel for TLS, Media Foundation for decoding and AppContainer for renderer isolation.

## Design choices

- **Local dependencies.** Every Rust dependency is a workspace crate. With the Rust MSVC toolchain and Windows SDK installed, you can build offline.
- **One engine across the browser and tests.** The desktop app, headless tests and conformance runners share the parsers and execution engine.
- **Reusable libraries.** Use `ferrum_html` and `ferrum_css` for DOM queries, `ferrum_js` to embed the runtime or `ferrum_net` for an HTTP client.
- **Reproducible checks.** [Test262 and Web Platform Tests](docs/BENCHMARKS.md) track JavaScript and web API behaviour. Each report specifies the suites it covers.
- **CPU-specific optimizations.** The lexer and JSON string scanner use AVX2 when available. Selected numeric loops use a separate bytecode interpreter on Windows x64. [The SIMD and ARM64 plan](docs/JS_ASM_ARM_PLAN.md) lists the checks needed before adding new paths.
- **Process isolation.** The Windows desktop browser runs tab renderers in AppContainer processes. A broker handles requests for network and local resources.

## What you can use it for

- **As a browser** — a lightweight, self-contained Windows x64 browser with tabs, omnibox, bookmarks, history, downloads, find-in-page, zoom, 36-language UI with automatic OS language detection, built-in DevTools (Elements, Console REPL, Network) and a modern dark/light UI.
- **As an HTML/CSS extraction toolkit** — for price monitors, Telegram bots, crawlers and document processors: parse an HTML page with `ferrum_html`, query elements with `ferrum_css`, and get structured data without a browser runtime or crates.io dependencies.
- **As a web engine for Rust apps** — embed a full page renderer, a JS runtime or a WebAssembly VM in your own desktop tool, dashboard, documentation viewer or testing harness.
- **For browser engineering and education** — a readable end-to-end implementation of the pieces browsers are made of: network protocols, parsers, layout, graphics, garbage collection, media and GPU-style pipelines.
- **As a foundation for your own browser** — reuse the crates, replace the shell or extend the engine; MIT + NO CLAUDE (`MITNC-1.0`) license, zero external dependencies.

## Recent changes

[Browser changes in PR #5](https://github.com/askidmobile/ferrum-browser/pull/5) include cross-frame event propagation, stable references to functions in same-origin frames and more reliable hover updates for outlines, inline SVG and right-to-left text. The [changelog](CHANGELOG.md) records the related rendering, networking and media changes.

## Main capabilities

### Browser engine (HTML5, CSS3, layout, graphics)

- **HTML and DOM.** The parser builds an arena of nodes identified by `NodeId`. The engine handles live DOM mutations, selector queries, text ranges, Shadow DOM and Custom Elements.
- **CSS.** Selectors, specificity, the cascade, custom properties, `calc()`, media queries, gradients and layered backgrounds.
- **Layout.** Block and inline flow, Flexbox, Grid, tables, multi-column text, positioning, stacking contexts and hit testing.
- **Rendering.** The renderer handles SVG paths. Canvas 2D supports clipping, dashed strokes and text transforms.
- **Fonts and pixels.** TrueType, WOFF and WOFF2 support, glyph caching, AVX2 compositing and NV12 → BGRA conversion. Use `--features ferrum_platform/portable-pixels` to test the portable pixel routines.

### JavaScript (`ferrum_js`)

- The interpreter supports classes and private fields, ES modules, promises, `async` functions, generators, `Proxy`, `Reflect`, `Intl` and `Temporal`. Execution has a step budget. Message and timer processing yields to rendering between tasks.
- **Web platform APIs**: `fetch`, `ReadableStream` / `WritableStream` / `TransformStream`, `XMLHttpRequest` (including `responseXML`), `WebSocket`, `EventSource`, `IndexedDB`, `CacheStorage`, `StorageBuckets`, Origin Private File System (`fs`), `localStorage` / `sessionStorage`, Custom Elements / Shadow DOM, `MutationObserver` / `ResizeObserver` / `IntersectionObserver`, `TrustedTypes`, DOM events, canvas, history, timers, workers.
- **Binary data.** The twelve typed array kinds include `Float16Array`, `BigInt64Array` and `BigUint64Array`. The runtime also supports resizable buffers, `SharedArrayBuffer`, `Atomics`, `DataView`, workers and messaging. `TextEncoder` writes UTF-8. `TextDecoder` supports multiple WHATWG encodings.
- **Strings and RegExp.** String operations use UTF-16 offsets and preserve lone surrogates. For eligible patterns the matcher skips impossible start positions while accounting for the search budget.

### WebAssembly, WebGL and media

- **WebAssembly 1.0 + Threads/Atomics (`ferrum_wasm`)**: full `.wasm` decoder (`\0asm`), validator and stack VM (`i32`, `i64`, `f32`, `f64`, `call_indirect`, `sign-ext`, `bulk-memory`, `trunc-sat`, full atomic `0xFE` instruction set, `memory.grow/copy/fill`); JS API `WebAssembly.Module` / `Instance` / `Memory` (including `{ shared: true }` → Worker) / `Table` / `Global` / `instantiate` / `compile` / `compileStreaming` / `validate`.
- **WebGL 1.0 / 2.0 (`ferrum_webgl`)**: own **GLSL ES 1.00 / 3.00** compiler (`vec2/3/4`, `mat2/3/4`, `sampler2D`, swizzling, built-in geometric/trigonometric functions, user functions and loops), vertex/fragment shaders, VBO/IBO/VAO, FBO render-to-texture, perspective-correct barycentric interpolation (`1/w`), Z-buffer, culling, alpha blending, 2D textures and mipmaps.
- **Media (`ferrum_media`).** Audio, video and Media Source Extensions use bounded buffers. The player schedules decode work ahead of playback and handles seeks, range requests and representation changes. Available codecs depend on Windows Media Foundation.

### Network, storage and security

- **Connections and caching.** Ferrum reuses eligible HTTP/1.1 connections for GET requests and supports HTTP/2 and HTTP/3. The memory and disk caches support revalidation and range requests. [Network details](docs/NETWORKING_AND_SECURITY.md) cover connection pools, DNS, cache partitions and Resource Timing.
- **Transport hardening**: streaming `gzip` / `deflate` / Brotli with zip-bomb protection (64 MiB), Subresource Integrity (SRI) verified before data is exposed, HSTS, CSP, COOP/COEP/CORP, CORS, cross-origin isolation, CRLF-injection protection, strict same-origin and scheme redirect rules.
- **Sandboxed tabs**: each tab runs in an isolated Windows AppContainer process with crash recovery and no console windows; profile data, cache and downloads are stored locally.
- **Image decoders**: hardened PNG, JPEG (baseline & progressive DCT), GIF (LZW), BMP, ICO and SVG decoders.

### Browser UI and DevTools

- Multi-tab UI with tab overflow and recently closed tab restore (`Ctrl+Shift+T`).
- On the new tab page (`about:home`), the sun crosses the sky from 06:00 to 18:00 and the moon from 18:00 to 06:00 on your computer's local clock. The position updates every minute and when you return to the tab. This year-round schedule requires no location access. With JavaScript off, the original static background remains.
- As you move the pointer, the foothills shift faster than the distant mountains. The logo, search and shortcuts stay in place. Hover over Ferrum to see a highlight travel across the letters. If your system reduces motion, open **Settings → Reduce motion**, keep **Auto** selected and set **New Tab** to **Off** to lift that restriction on the start page alone.
- Omnibox with URL/search autofill, security/TLS/cache/cookie popover, bookmarks bar, history, downloads manager (`about:downloads`), find-in-page, zoom 50–300%, dark and light themes.
- Open **DevTools** with `F12` or `Ctrl+Shift+I`. Inspect DOM nodes and computed CSS in Elements, run JavaScript in Console and compare request status, cache use, sizes and durations in Network.
- **About and Help**: the start page footer shows the build version, [askid.tech](https://askid.tech) and the [GitHub repository](https://github.com/askidmobile/ferrum-browser). Open **About** (`about:ferrum`) and **Help** (`about:help`, `F1`) from the main menu; Help opens a prefilled GitHub issue form that carries the version, platform and interface language.
- **Multilingual UI (36 languages)**: automatic OS language detection on first launch (falling back to English when unsupported), live language switching from Preferences (`Ctrl+,` -> Language) persisted in `browser_data/settings.tsv`, full RTL layout & Arabic contextual shaping, Thai/CJK/Georgian/Cyrillic/Greek/Latin system font fallback chains, and live updates to HTTP `Accept-Language`, `navigator.language(s)` and `Intl` defaults.
- Built-in pages: `about:home`, `about:demo`, `about:webgl`, `about:wasm`, `about:bookmarks`, `about:history`, `about:downloads`, `about:cache`, `about:settings`, `about:ferrum`, `about:help`, and `view-source:`.

## Architecture

The desktop application uses 11 library crates in this Cargo workspace.

| Crate | Responsibility |
|---|---|
| `ferrum_platform` | OS abstraction layer: Win32 windowing, High-DPI, Schannel TLS, fonts, Media Foundation, WASAPI, AppContainer sandbox, HTTP/2/3 primitives and AVX2 pixel kernels |
| `ferrum_net` | URL parser, HTTP/1.1, HTTP/2, HTTP/3 (QUIC), TLS client, HTTP cache, cookies, 39 WHATWG encodings, DEFLATE/Gzip/Brotli |
| `ferrum_html` | HTML5 tokenizer, error-tolerant tree builder, entity decoder, DOM arena, mutations |
| `ferrum_css` | CSS3 tokenizer/parser, selectors, specificity and cascade, values/math, variables, media queries, UA stylesheet |
| `ferrum_layout` | Block and inline layout, flex, grid, tables, columns, floats, positioning, painting and hit testing |
| `ferrum_render` | Rasterization, gradients, shadows, paths, font rendering and Canvas 2D |
| `ferrum_image` | Pure-Rust PNG, JPEG, GIF, BMP, ICO and SVG decoders |
| `ferrum_js` | ECMAScript 2026 engine, DOM/Web APIs, workers, streams, storage, fetch/XHR/WebSocket, MSE/WebGL bindings |
| `ferrum_wasm` | WebAssembly 1.0 + Threads/Atomics decoder, validator and VM |
| `ferrum_webgl` | GLSL ES 1.00/3.00 compiler and WebGL 1.0/2.0 3D pipeline |
| `ferrum_media` | Media containers and MSE/ABR. Built-in FLAC (16-bit) and Vorbis I (WebM, Ogg, floor 1) decoders for mono and stereo. H.264, HEVC Main (8-bit), AV1, VP8, VP9, AAC, AC-3, Opus and MP3 when the corresponding Media Foundation decoders are available |

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the full dependency graph and data flow.

## Standards and benchmarks

- **Test262.** The [20-section report](docs/BENCHMARKS.md) recorded 65,484 passes across 65,951 modes (99.29%) for revision `e4a5a93b…`. The report covers a selected set. A mode is one execution of a test, such as strict or non-strict.
- **Focused JavaScript regression run.** Across [18 selected suites](docs/JS_ASM_ARM_PLAN.md), 10,288 of 10,292 modes passed. The four remaining failures involve lone UTF-16 surrogates in `RegExp.source`. This sample overlaps the earlier report.
- **Web Platform Tests.** The [WPT report](docs/BENCHMARKS.md) lists 15 pinned suites and known failures. The runner selects IndexedDB by default. Use `--suite` to select another group.
- **Performance.** The [JavaScript benchmark](examples/js_bench.rs) times 51 pre-parsed workloads across nine classes, from numeric loops to a mixed page-like workload; the [Chrome baseline](docs/JS_PERF_BASELINE.md) records the current numbers. Measure parsing, JSON, regular expressions and page loading separately.
- [Measurement methods and ARM64 work](docs/JS_ASM_ARM_PLAN.md) · [JS baseline](docs/JS_PERF_BASELINE.md) · [JS engine v2 plan](docs/JS_ENGINE_V2_PLAN.md) · [Network and security](docs/NETWORKING_AND_SECURITY.md) · [JavaScript, Wasm and WebGL](docs/JS_WASM_WEBGL.md) · [Rendering and layout](docs/RENDERING_AND_LAYOUT.md) · [Browser feature matrix](docs/BROWSER_FEATURES.md)

## Quick start (Windows x64)

Use a current stable Rust toolchain for `x86_64-pc-windows-msvc` (Edition 2024), the Visual Studio C++ build tools and a Windows SDK. The checks in the [JS plan](docs/JS_ASM_ARM_PLAN.md) used Rust 1.100.0.

```bash
git clone https://github.com/askidmobile/ferrum-browser.git
cd ferrum-browser

# Check the workspace, then launch the release build
cargo check --workspace --locked
cargo run --release --locked

# Run tests and the JavaScript benchmark
cargo test --workspace --locked
cargo run --release --locked --example js_bench

# Optional live tests access external sites
cargo test --locked --release --test live_audit -- --ignored --nocapture
```

The primary desktop target is **Windows x64**. For a local check of the ARM64 Windows build, install the target standard library first.

```bash
rustup target add aarch64-pc-windows-msvc
cargo check --workspace --locked --all-targets --target aarch64-pc-windows-msvc
```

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

The project is under active development. Site compatibility and support for web standards vary.

- **Windows ARM64** has passed cross-target `cargo check`. Linking, runtime tests and performance on ARM hardware require separate verification.
- **Linux and macOS** have a headless window implementation. Native desktop integration, TLS, media and process isolation still require platform work. See the [target matrix](docs/JS_ASM_ARM_PLAN.md).
- Some ECMAScript edge cases, Unicode data alignment, source maps and debugger support remain open work.
- Built-in QA suites and reproducible benchmarks are part of the repository — see [CONTRIBUTING.md](CONTRIBUTING.md).

## Contributing

Start with [CONTRIBUTING.md](CONTRIBUTING.md) and [AGENTS.md](AGENTS.md). Changes go through a pull request against `main`. Run the relevant tests, address review comments and obtain a successful Codex review of the latest commit. Once the checks pass, merge through GitHub and update the local checkout while preserving unfinished work.

## License

MIT + NO CLAUDE (`MITNC-1.0`, `LicenseRef-MITNC-1.0`) © Anton Pavlov. See [LICENSE](LICENSE) for full terms (MIT-style permissive terms excluding Anthropic, PBC) and [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for embedded standard tables and their original open licenses (WHATWG Encoding, Unicode CLDR, IANA TZDB, Public Suffix List, Brotli RFC 7932).

## Community and contacts

- **Telegram channel:** [t.me/ArchTeamAI](https://t.me/ArchTeamAI)
- **X (Twitter):** [@askid_mobile](https://x.com/askid_mobile)
- **Author:** Anton Pavlov ([@askidmobile](https://github.com/askidmobile))

If Ferrum Browser is useful to you, give it a star, subscribe to the Telegram channel and follow on X — that is the best way to support the project.
