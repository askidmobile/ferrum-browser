<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/horizontal-on-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="assets/brand/horizontal-on-light.png">
    <img src="assets/brand/horizontal-on-light.png" alt="Ferrum Browser" width="640">
  </picture>
</p>

<h1 align="center">Ferrum Browser</h1>

<p align="center">
  <strong>Полноценный 64-битный веб-браузер и модульный веб-движок, написанный с нуля на чистом Rust.</strong><br>
  Без Chromium, WebView2, CEF, Gecko, WebKit и V8 — и с <strong>нулём внешних крейтов</strong>.
</p>

<p align="center">
  <a href="README.md">English</a> · <strong>Русский</strong>
</p>

<p align="center">
  <a href="LICENSE"><img alt="Лицензия: MIT" src="https://img.shields.io/badge/license-MIT-2ea44f"></a>
  <img alt="Rust" src="https://img.shields.io/badge/Rust-1.85%2B%20%C2%B7%20Edition%202024-orange?logo=rust&amp;logoColor=white">
  <img alt="Внешних крейтов: 0" src="https://img.shields.io/badge/external%20crates-0-blue">
  <img alt="Платформа: Windows x64" src="https://img.shields.io/badge/platform-Windows%20x64%20(primary)-0078D6?logo=windows&amp;logoColor=white">
  <img alt="Test262: 99.29%" src="https://img.shields.io/badge/Test262-99.29%25%20(65%2C484%2F65%2C951)-brightgreen">
</p>

<p align="center">
  <a href="https://t.me/ArchTeamAI"><img alt="Telegram — ArchTeamAI" src="https://img.shields.io/badge/Telegram-ArchTeamAI-26A5E4?style=for-the-badge&amp;logo=telegram&amp;logoColor=white"></a>
  <a href="https://x.com/askid_mobile"><img alt="X (Twitter) — @askid_mobile" src="https://img.shields.io/badge/X-@askid_mobile-000000?style=for-the-badge&amp;logo=x&amp;logoColor=white"></a>
</p>

---

## Что такое Ferrum Browser?

**Ferrum Browser** — полноценный 64-битный веб-браузер и браузерный движок, написанный **полностью с нуля на чистом Rust**. Он не оборачивает Chromium, WebView2, CEF, Gecko, WebKit или V8 и не зависит ни от одного стороннего крейта — все подсистемы живут в этом репозитории и собираются только со стандартной библиотекой Rust.

От HTTP/1.1, HTTP/2 и HTTP/3 (QUIC), TLS 1.2/1.3, потоковой распаковки `gzip`/`deflate`/`brotli`, 39 кодировок WHATWG, декодеров изображений (PNG, JPEG, GIF, BMP, ICO, SVG) и растеризатора шрифтов TrueType/WOFF/WOFF2 — до парсеров HTML5/CSS3, движка вёрстки, интерпретатора **ECMAScript 2026**, виртуальной машины **WebAssembly 1.0 + Threads/Atomics**, медиаконвейера **MSE/AV1/H.264/Opus/AAC** и 3D-конвейера **WebGL 1.0/2.0 (GLSL)**: всё это реализовано здесь с нуля.

## Чем Ferrum хорош

- **Действительно ноль зависимостей.** Никакого графа `crates.io`, вендоренных C/C++-движков и скрытых динамических библиотек. `cargo build` работает офлайн, а весь код можно прочитать и проверить в одном workspace.
- **Полный вертикальный стек.** Большинство проектов закрывают один слой (парсер HTML, JS-рантайм или рендерер). Ferrum связывает сетевой стек, песочницу браузера, DOM, CSS-каскад, вёрстку, растеризатор, JavaScript, WebAssembly, WebGL, медиа и настоящий десктопный интерфейс в один рабочий браузер.
- **Модульность.** Каждая подсистема — отдельный Rust-крейт с небольшим публичным API. Можно взять браузер целиком, только `ferrum_html` + `ferrum_css` для разбора страницы, `ferrum_js` как встраиваемый JS-рантайм или `ferrum_net` как HTTP-клиент.
- **Ориентация на стандарты.** Соответствие ECMAScript измеряется официальным набором Test262 (99,29% на 65 951 режиме в проверенных 20 разделах; 16 из 20 разделов — 100%), веб-API — наборами WPT, а производительность сравнивается с Chrome 158 в [docs/BENCHMARKS.md](docs/BENCHMARKS.md).
- **Быстро там, где это важно.** Рукописный x86-64 AVX2 `asm!`-композитор с переносимым fallback, runtime-диспетчеризация SIMD, холодный старт 39,9 мс, потоковая распаковка без двойного буфера, быстрый путь числовых циклов в JS VM и компактная событийная оболочка браузера.
- **Безопасность по построению.** Каждая вкладка работает в отдельном процессе Windows AppContainer с восстановлением после сбоя, за CSP, HSTS, COOP/COEP/CORP, SRI, cookie jar со списком Public Suffix, строгим TLS 1.2/1.3 с проверкой OCSP/CRL и усиленными бинарными декодерами.
- **Маленькая команда — большая ответственность.** Один workspace, один язык, одна команда сборки. Проект легко изучать, форкать, встраивать и развивать.

## Для чего он нужен

- **Как браузер** — лёгкий автономный браузер для Windows x64: вкладки, омнибокс, закладки, история, загрузки, поиск по странице, масштабирование, встроенные DevTools (Elements, Console REPL, Network) и современный тёмный/светлый интерфейс.
- **Как инструмент извлечения данных из HTML/CSS** — мониторинг цен, Telegram-боты, краулеры и обработка документов: разобрать страницу через `ferrum_html`, найти элементы через `ferrum_css` и получить структурированные данные без браузерного рантайма и зависимостей с crates.io.
- **Как веб-движок для Rust-приложений** — встроить полноценный рендерер страниц, JS-рантайм или WebAssembly-машину в свой десктопный инструмент, панель, просмотрщик документации или тестовый стенд.
- **Для изучения браузерных технологий** — понятная сквозная реализация того, из чего состоят браузеры: сетевые протоколы, парсеры, вёрстка, графика, сборка мусора, медиа и GPU-подобные конвейеры.
- **Как основа для собственного браузера** — переиспользуйте крейты, заменяйте оболочку или расширяйте движок; лицензия MIT, ноль внешних зависимостей.

## Основные возможности

### Браузерный движок (HTML5, CSS3, вёрстка, графика)

- **HTML5**: потоковый токенизатор, отказоустойчивое построение DOM-дерева (автозакрытие тегов, void-элементы, SVG-поддеревья, HTML-сущности), компактная индексная DOM-арена (`NodeId`) без утечек, живой `innerHTML`, Shadow DOM и Custom Elements.
- **CSS3**: полноценный движок селекторов (`querySelector` / `querySelectorAll`, `:nth-child`, `:not`, `:hover`, `:focus`, атрибутные селекторы и другие), специфичность и каскад, CSS-переменные `var(--custom)`, выражения `calc()`, `@media`-запросы (`min-width`, `max-width`, `prefers-color-scheme`), UA-таблица стилей.
- **Вёрстка**: Block, Inline (перенос строк по метрикам глифов), Flexbox, CSS Grid, HTML-таблицы (`colspan`, автоматическая ширина колонок), Float, позиционирование (`relative`, `absolute`, `fixed`), контексты наложения (`z-index`), hit-testing.
- **2D-рендерер**: аналитическая SDF-растеризация скруглённых прямоугольников, рамок, мягких теней (`box-shadow`), линейных и радиальных градиентов, кривых Безье и SVG-путей; полный контекст HTML5 `<canvas>` 2D.
- **Шрифты и SIMD**: собственный парсер и антиалиасинговый растеризатор TrueType (`.ttf`) / WOFF / WOFF2 (`cmap` форматы 4/12, простые и составные глифы, кернинг, LRU-кэш глифов, кириллица/латиница/спецсимволы, встроенный резервный шрифт); x86-64 AVX2 `asm!`-композитинг и преобразование NV12 → BGRA с runtime-выбором и fallback `--features portable-pixels`.

### JavaScript (`ferrum_js`)

- Лексер, Pratt-парсер и интерпретатор **ECMAScript 2026**: классы и приватные элементы, ES-модули (`import`/`export`), `Promise` / `async` / `await`, асинхронные генераторы и итераторы, `Proxy` / `Reflect`, `Intl`, `Temporal`, Unicode `RegExp`, Mark-and-Sweep GC, ограничение бюджета исполнения для безопасных страниц.
- **Веб-API**: `fetch`, `ReadableStream` / `WritableStream` / `TransformStream`, `XMLHttpRequest` (включая `responseXML`), `WebSocket`, `EventSource`, `IndexedDB`, `CacheStorage`, `StorageBuckets`, Origin Private File System (`fs`), `localStorage` / `sessionStorage`, Custom Elements / Shadow DOM, `MutationObserver` / `ResizeObserver` / `IntersectionObserver`, `TrustedTypes`, DOM-события, canvas, history, таймеры, воркеры.
- **Бинарные данные и многопоточность**: `ArrayBuffer`, resizable-буферы, `SharedArrayBuffer`, `Atomics` (включая `waitAsync`), `DataView`, все `TypedArray`, включая `Float16Array`, `DedicatedWorker`, `MessageChannel` / `BroadcastChannel`, `TextEncoder` / `TextDecoder` (все 39 кодировок WHATWG).
- Проверено официальным Test262 (ревизия декабря 2026): **65 484 / 65 951 режимов (99,29%)** в проверенных 20 разделах, 16 разделов — на 100%; точечные исправления соответствия закрывают Annex B, `EvalDeclarationInstantiation`, early errors парсера, legacy-семантику RegExp и дескрипторы WeakRef/FinalizationRegistry.

### WebAssembly, WebGL и медиа

- **WebAssembly 1.0 + Threads/Atomics (`ferrum_wasm`)**: полный декодер `.wasm` (`\0asm`), валидатор и стековая ВМ (`i32`, `i64`, `f32`, `f64`, `call_indirect`, `sign-ext`, `bulk-memory`, `trunc-sat`, полный набор атомарных инструкций `0xFE`, `memory.grow/copy/fill`); JS API `WebAssembly.Module` / `Instance` / `Memory` (включая `{ shared: true }` → Worker) / `Table` / `Global` / `instantiate` / `compile` / `compileStreaming` / `validate`.
- **WebGL 1.0 / 2.0 (`ferrum_webgl`)**: собственный компилятор **GLSL ES 1.00 / 3.00** (`vec2/3/4`, `mat2/3/4`, `sampler2D`, swizzling, встроенные геометрические и тригонометрические функции, пользовательские функции и циклы), вершинные и фрагментные шейдеры, VBO/IBO/VAO, FBO-рендеринг в текстуру, перспективно-корректная барицентрическая интерполяция (`1/w`), Z-буфер, отсечение граней, альфа-блендинг, 2D-текстуры и мипмапы.
- **Медиа (`ferrum_media`)**: `<video>` / `<audio>`, `MediaSource` / `SourceBuffer` с ABR, `remove()`, `timestampOffset`, `sequence`/`segments`; декодирование H.264/AVC, AV1, VP9/WebM, AAC, Opus и MP3 через Windows Media Foundation с ограничением памяти буфера и поддержкой `Range` / `If-Range`.

### Сеть, хранилища и безопасность

- **Протоколы**: HTTP/1.1, HTTP/2 (ALPN `h2`) и HTTP/3 (QUIC), нативный HTTPS TLS 1.2 / 1.3 с SNI и OCSP/CRL через Windows Schannel, RFC 9111 HTTP-кэш (RAM LRU + диск, `ETag`/`If-None-Match`, `Last-Modified`, `If-Range` для файлов 96+ МиБ) и cookie jar по RFC 6265bis (`HttpOnly`, `Secure`, `SameSite`, `Partitioned`, `__Host-`/`__Secure-`, Public Suffix List).
- **Защита транспорта**: потоковые `gzip` / `deflate` / Brotli с защитой от zip-бомб (64 МиБ), проверка Subresource Integrity (SRI) до выдачи данных, HSTS, CSP, COOP/COEP/CORP, CORS, cross-origin isolation, защита от CRLF-инъекций, строгие правила same-origin и редиректов схем.
- **Изолированные вкладки**: каждая вкладка работает в отдельном процессе Windows AppContainer с восстановлением после сбоя и без консольных окон; профиль, кэш и загрузки хранятся локально.
- **Декодеры изображений**: усиленные декодеры PNG, JPEG (baseline и progressive DCT), GIF (LZW), BMP, ICO и SVG.

### Интерфейс и DevTools

- Многовкладочный интерфейс с прокруткой вкладок и восстановлением недавно закрытых (`Ctrl+Shift+T`).
- Омнибокс с URL/поиском и автодополнением, панель безопасности/TLS/кэша/куки, панель закладок, история, менеджер загрузок (`about:downloads`), поиск по странице, масштабирование 50–300%, тёмная и светлая темы.
- Встроенные **DevTools** (`F12` / `Ctrl+Shift+I`): инспектор DOM и вычисленных CSS-стилей (`Elements` + «Исследовать элемент»), интерактивная JS-консоль (`Console`), монитор сети с индикацией кэша (`Network`).
- Встроенные страницы: `about:home`, `about:demo`, `about:webgl`, `about:wasm`, `about:bookmarks`, `about:history`, `about:downloads`, `about:cache`, `about:settings` и `view-source:`.

## Архитектура

Workspace состоит из 11 Rust-крейтов — все с **нулём внешних зависимостей**:

| Крейт | Ответственность |
|---|---|
| `ferrum_platform` | Слой абстракции ОС: окна Win32, High-DPI, Schannel TLS, шрифты, Media Foundation, WASAPI, песочница AppContainer, примитивы HTTP/2/3 и AVX2-ядра пикселей |
| `ferrum_net` | URL-парсер, HTTP/1.1, HTTP/2, HTTP/3 (QUIC), TLS-клиент, HTTP-кэш, cookies, 39 кодировок WHATWG, DEFLATE/Gzip/Brotli |
| `ferrum_html` | HTML5-токенизатор, отказоустойчивый построитель дерева, декодер сущностей, DOM-арена, мутации |
| `ferrum_css` | CSS3-токенизатор/парсер, селекторы, специфичность и каскад, значения/математика, переменные, media queries, UA-стили |
| `ferrum_layout` | Block, inline, flex, grid, таблицы, float, позиционирование, контексты наложения, отрисовка и hit-testing |
| `ferrum_render` | 2D SDF-растеризатор, градиенты, тени, Безье/SVG-пути, шрифты TrueType/WOFF, Canvas 2D |
| `ferrum_image` | Чистые Rust-декодеры PNG, JPEG, GIF, BMP, ICO и SVG |
| `ferrum_js` | Движок ECMAScript 2026, DOM/Web API, воркеры, потоки, хранилища, fetch/XHR/WebSocket, привязки MSE/WebGL |
| `ferrum_wasm` | Декодер, валидатор и ВМ WebAssembly 1.0 + Threads/Atomics |
| `ferrum_webgl` | Компилятор GLSL ES 1.00/3.00 и 3D-конвейер WebGL 1.0/2.0 |
| `ferrum_media` | Медиаконтейнеры, MSE/ABR, H.264/AV1/VP9/AAC/Opus/MP3 через Media Foundation |

Полный граф зависимостей и поток данных — в [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Стандарты и бенчмарки

- **Test262 (официальный набор, ревизия декабря 2026, `e4a5a93b…`)**: `65 484 / 65 951` режимов (**99,29%**) в проверенных 20 разделах; 16 из 20 разделов — 100%, включая `Array`, `Object`, `JSON`, `Promise`, `Map`, `Set`, `Reflect`, `Math`, `Number`, `Date`.
- **WPT (15 закреплённых наборов)**: 10 наборов на 100% (`webstorage`, `IndexedDB`, `fs`, `storage/buckets`, `cache-storage`, `streams` и связанные); частичное покрытие в `xhr` (73/74 файлов, 581/1), `fetch/api/*`, `streams/readable-streams`.
- **Производительность**: AVX2 `asm!`-композитор до 11,76× быстрее переносимого пути; холодный старт GUI 39,9 мс; 20 вкладок при 717 МиБ working set; 30-минутный стресс-тест MSE + ABR прокачивает 42 МиБ, удерживая 1,86 МиБ в RAM.
- Полная методика и таблицы: [docs/BENCHMARKS.md](docs/BENCHMARKS.md), [docs/NETWORKING_AND_SECURITY.md](docs/NETWORKING_AND_SECURITY.md), [docs/JS_WASM_WEBGL.md](docs/JS_WASM_WEBGL.md), [docs/RENDERING_AND_LAYOUT.md](docs/RENDERING_AND_LAYOUT.md).

## Быстрый старт (Windows x64)

Требуется Rust 1.85+ (`x86_64-pc-windows-msvc`, Edition 2024). Никакие внешние библиотеки и скачивание пакетов не нужны.

```bash
git clone https://github.com/askidmobile/ferrum-browser.git
cd ferrum-browser

# Сборка и запуск браузера в release-режиме (рекомендуется для 60 FPS WebGL/Wasm)
cargo run --release

# Полный набор модульных, интеграционных и security-тестов
cargo test --workspace --locked

# Опционально: живой аудит (BadSSL TLS + бенчмарк Wikipedia/GitHub/HN + HTTP-кэш)
cargo test --release --test live_audit -- --ignored --nocapture
```

Основная платформа: **Windows x64**. Слой `ferrum_platform` изолирован для портирования на Linux и macOS.

## Горячие клавиши

| Сочетание | Действие |
|---|---|
| `Ctrl + T` | Новая вкладка |
| `Ctrl + Shift + T` | Восстановить последнюю закрытую вкладку |
| `Ctrl + W` | Закрыть вкладку |
| `Ctrl + Tab` / `Ctrl + Shift + Tab` | Следующая / предыдущая вкладка |
| `Ctrl + 1..9` | Перейти к вкладке по номеру |
| `Ctrl + L` | Фокус на адресную строку |
| `Ctrl + R` / `F5` | Перезагрузить |
| `Ctrl + Shift + R` / `Ctrl + F5` | Жёсткая перезагрузка (в обход HTTP-кэша) |
| `Alt + Left` / `Alt + Right` | Назад / вперёд |
| `Ctrl + D` | Добавить / удалить закладку |
| `Ctrl + H` / `Ctrl + J` | История / Загрузки |
| `Ctrl + F` | Поиск по странице |
| `Ctrl + U` | Просмотр исходного HTML (`view-source:`) |
| `Ctrl + +` / `Ctrl + -` / `Ctrl + 0` | Масштабирование страницы |
| `F12` / `Ctrl + Shift + I` | Открыть / закрыть DevTools |

## Статус проекта и честные ограничения

Ferrum — активный амбициозный проект, доказывающий, что полноценный браузерный движок можно собрать на чистом Rust без единой зависимости.

- **Пока не идеальный ежедневный браузер** для любого сайта; работа над совместимостью продолжается.
- **Основная цель — Windows x64**; для Linux/macOS требуется портирование `ferrum_platform`.
- Часть продвинутых веб-стандартов ещё в работе: формат Source Map (ECMA-426) и полноценный отладчик не реализованы; несколько краевых случаев ECMAScript и полное выравнивание версии Unicode остаются в планах (см. [docs/BENCHMARKS.md](docs/BENCHMARKS.md)).
- Встроенные QA-наборы и воспроизводимые бенчмарки входят в репозиторий — см. [CONTRIBUTING.md](CONTRIBUTING.md).

## Участие в разработке

Issues, идеи и pull requests приветствуются. Сначала прочитайте [CONTRIBUTING.md](CONTRIBUTING.md): проект держит правило **нуля внешних крейтов**, предпочитает стандартную библиотеку и платформенные API и просит тесты и измерения к изменениям поведения.

## Лицензия

MIT © Anton Pavlov. См. [LICENSE](LICENSE) и [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) — уведомления о встроенных таблицах стандартов (WHATWG Encoding, Unicode CLDR, IANA TZDB, Public Suffix List, Brotli RFC 7932).

## Сообщество и контакты

- **Telegram-канал:** [t.me/ArchTeamAI](https://t.me/ArchTeamAI)
- **X (Twitter):** [@askid_mobile](https://x.com/askid_mobile)
- **Автор:** Anton Pavlov ([@askidmobile](https://github.com/askidmobile))

Если Ferrum Browser вам полезен — поставьте звезду, подпишитесь на Telegram-канал и следите за проектом в X. Это лучший способ поддержать разработку.
