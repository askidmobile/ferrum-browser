# Ferrum Browser v0.3.0

**Ferrum Browser** — полноценный 64-битный (`x86_64`) кроссплатформенный веб-браузер, написанный **полностью с нуля на чистом Rust** без использования Chromium/WebView2/CEF/Gecko/WebKit/V8 и без единой сторонней библиотечной зависимости (`Zero External Crates`).

Все подсистемы — от сетевого стека HTTP/1.1 + HTTP/2 + HTTP/3 (QUIC), потоковой распаковки `gzip`/`deflate`/`br`, 39 кодировок WHATWG, декодеров изображений (PNG, JPEG, GIF, BMP, ICO, SVG) и растеризатора шрифтов TrueType/WOFF/WOFF2 до парсеров HTML5/CSS3, движка вёрстки, интерпретатора **JavaScript (ES2024+)**, виртуальной машины **WebAssembly (включая Threads/Atomics `0xFE`)**, медиаконвейера **MSE/AV1/H.264/Opus/AAC** и 3D-конвейера **WebGL 1.0 / 2.0 (GLSL)** — реализованы самостоятельно внутри этого репозитория.

---

## Основные возможности

- **Собственный веб-движок полного цикла**:
  - **HTML5**: потоковый токенизатор, отказоустойчивое построение DOM-дерева (автозакрытие тегов, void-элементы, SVG-поддеревья, HTML5-сущности), быстрая индексная DOM-арена (`NodeId`) без утечек памяти, динамический `innerHTML`.
  - **CSS3**: селекторы любого уровня сложности (`querySelector` / `querySelectorAll`, псевдоклассы `:nth-child`, `:not`, `:hover`, `:focus` и др.), точный расчёт специфичности и каскада, CSS-переменные `var(--custom)`, выражения `calc(...)`, `@media` запросы (`min-width`, `max-width`, `prefers-color-scheme`).
  - **Layout Engine**: Block, Inline (перенос строк по метрикам глифов), Flexbox, CSS Grid, HTML Tables (`colspan`, автоширина колонок), Floats, позиционирование (`relative`, `absolute`, `fixed`), контексты наложения `z-index`.
- **Графический 2D-движок, шрифты и SIMD (`ferrum_render`, `ferrum_platform`)**:
  - Аналитическая SDF-растеризация скруглённых прямоугольников, рамок, мягких теней (`box-shadow`), линейных и радиальных градиентов, кривых Безье и векторных путей SVG.
  - Векторное ускорение композитинга, масштабирования и NV12 -> BGRA в `ferrum_platform` (включая ручной x86-64 AVX2 `asm!` композитор `avx2::composite`) с runtime-выбором через `is_x86_feature_detected!("avx2")` и полным переносимым fallback (`--features portable-pixels`).
  - Собственный парсер и антиалиасинговый растеризатор шрифтов **TrueType (`.ttf`) / WOFF / WOFF2** (`cmap` форматы 4/12, простые и составные глифы, кернинг, LRU-кэш глифов) с полной поддержкой кириллицы, латиницы и спецсимволов + встроенный резервный шрифт.
  - Полная поддержка **HTML5 `<canvas>` 2D Context**.
- **JavaScript (`ferrum_js`) и хранилища Web API**:
  - Лексер, парсер и интерпретатор ES2024+: классы, модули ES (`import`/`export`), `Promise`/`async`/`await`, асинхронные генераторы, `Proxy`/`Reflect`, `Intl`, `Temporal`, `RegExp` (Unicode), Mark-and-Sweep GC.
  - Бинарные буферы и многопоточность: `ArrayBuffer`, `SharedArrayBuffer`, `Atomics`, `DataView`, все `TypedArray`, `DedicatedWorker`, `MessageChannel`/`BroadcastChannel`, `TextEncoder`/`TextDecoder` (все 39 кодировок WHATWG).
  - Полный стек Web API и хранилищ: `fetch`, `ReadableStream`/`WritableStream`/`TransformStream`, `XMLHttpRequest` (включая `responseXML`), `WebSocket`, `EventSource`, `IndexedDB`, `CacheStorage` (включая потоковые `add`/`addAll`), `StorageBuckets`, Origin Private File System (`fs`), `localStorage`/`sessionStorage`, Custom Elements / Shadow DOM, `MutationObserver`/`ResizeObserver`/`IntersectionObserver`, `TrustedTypes`.
- **Мультимедиа и MSE (`ferrum_media`)**:
  - Поддержка `<video>` / `<audio>`, `MediaSource` / `SourceBuffer` (ABR, `remove()`, `timestampOffset`, `sequence`/`segments`), декодирование H.264/AVC, AV1, VP9/WebM, AAC, Opus, MP3 через системный Media Foundation Windows с ограничением памяти буфера и поддержкой диапазонов `Range` / `If-Range`.
- **WebAssembly 1.0 + Threads/Atomics (`ferrum_wasm`)**:
  - Полный декодер `.wasm` (`\0asm`), валидатор и стековая ВМ (`i32`, `i64`, `f32`, `f64`, `call_indirect`, `sign-ext`, `bulk-memory`, `trunc-sat`, полный набор атомарных инструкций `0xFE`).
  - Полный JS API `WebAssembly` (`Module`, `Instance`, `Memory` в т.ч. `{ shared: true }`, `Table`, `Global`, `instantiate`, `compile`, `compileStreaming`, `validate`) с передачей разделяемой памяти в `Worker`.
- **WebGL 1.0 / 2.0 и компилятор GLSL (`ferrum_webgl`)**:
  - Собственный компилятор шейдерного языка **GLSL ES 1.00 / 3.00** (`vec2/3/4`, `mat2/3/4`, `sampler2D`, swizzling `.xyz`/`.rgba`, встроенные геометрические и тригонометрические функции, пользовательские функции и циклы).
  - Программируемый 3D-конвейер: вершинные и фрагментные шейдеры, VBO / IBO / VAO, FBO (рендеринг в текстуру), перспективно-корректная барицентрическая интерполяция (`1/w`), Z-буфер глубины, отсечение граней (`cullFace`), альфа-блендинг, 2D-текстуры и мипмапы.
- **Сеть, изоляция и безопасность (`ferrum_net`, `ferrum_platform`, `ferrum_image`)**:
  - **HTTP/1.1, HTTP/2 (ALPN `h2`) и HTTP/3 (QUIC)** поверх нативного **HTTPS (TLS 1.2 / TLS 1.3 с SNI и OCSP/CRL через SSPI/Schannel)**.
  - Потоковая распаковка `gzip` (многочастный с CRC32/ISIZE), `deflate` и `br` (Brotli) без двойного буфера с защитой от zip-bomb (64 МиБ) и проверкой Subresource Integrity (SRI) до выдачи данных.
  - **RFC 9111 HTTP Cache** (RAM LRU + диск, `ETag`/`If-None-Match`, `Last-Modified`, `If-Range` для файлов 96+ МиБ), **RFC 6265bis CookieJar** (`HttpOnly`, `Secure`, `SameSite`, `Partitioned`, `__Host-`/`__Secure-`, Public Suffix List), **HSTS**, **CSP**, **COOP/COEP/CORP**.
  - **Многопроцессная песочница вкладок (Windows AppContainer)**: каждая вкладка работает в изолированном дочернем процессе с восстановлением при сбое и отсутствием консольных окон (`PE Subsystem = 2 / WINDOWS_GUI`).
  - Защищённые декодеры `PNG`, `JPEG` (Baseline & Progressive DCT), `GIF` (LZW), `BMP`, `ICO`, `SVG`.
- **Современный интерфейс браузера**:
  - Многовкладочный интерфейс с прокруткой при переполнении и восстановлением закрытых вкладок (`Ctrl+Shift+T`), умная адресная строка (URL + веб-поиск + автодополнение + всплывающая панель безопасности/TLS/кэша/куки по клику на замок), контекстное меню ПКМ, выделение и копирование текста на странице, панель закладок, история, менеджер загрузок (`about:downloads`), поиск по странице (`Ctrl+F`), масштабирование (`50%–300%`), переключение тёмной и светлой темы.
  - Встроенная панель разработчика **DevTools (`F12` / `Ctrl+Shift+I`)**: инспектор DOM и вычисленных CSS-стилей (`Elements` + «Исследовать элемент» из ПКМ), интерактивная JS REPL-консоль (`Console`), монитор сетевых запросов с индикацией кэша (`Network`).
  - Встроенные интерактивные и служебные страницы: `about:home`, `about:demo`, `about:webgl`, `about:wasm`, `about:bookmarks`, `about:history`, `about:downloads`, `about:cache`, `about:settings`, `view-source:`.

---

## Архитектура и документация

Подробное описание архитектуры каждого уровня находится в каталоге [`docs/`](docs/):

- [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) — Общая архитектура рабочего пространства, граф зависимостей крейтов и поток данных.
- [`docs/RENDERING_AND_LAYOUT.md`](docs/RENDERING_AND_LAYOUT.md) — Парсинг HTML5/CSS3, алгоритм каскада, вёрстка, DisplayList, 2D SDF-рендерер и шрифтовой движок TrueType.
- [`docs/JS_WASM_WEBGL.md`](docs/JS_WASM_WEBGL.md) — Архитектура интерпретатора ES6+ JS, виртуальной машины WebAssembly и 3D-шейдерного конвейера GLSL / WebGL.
- [`docs/NETWORKING_AND_SECURITY.md`](docs/NETWORKING_AND_SECURITY.md) — Сетевой стек HTTP/HTTPS, Schannel TLS, DEFLATE и изоляция локальных данных.
- [`docs/CROSS_PLATFORM_PORTING.md`](docs/CROSS_PLATFORM_PORTING.md) — Слой платформенной абстракции `ferrum_platform` (x64 Windows и портирование на Linux/macOS).

---

## Быстрый старт (Windows x64)

Требуется установленный компилятор Rust (`x86_64-pc-windows-msvc`, Rust 1.85+ / Edition 2024). Никакие внешние библиотеки или скачивание пакетов из интернета не требуются.

```bash
# Сборка и запуск браузера в режиме максимальной оптимизации (рекомендуется для 60 FPS WebGL/Wasm)
cargo run --release

# Запуск полного набора модульных, интеграционных и security-тестов
cargo test --workspace

# Запуск живого аудита (BadSSL TLS-уязвимости + бенчмарк рендера Wikipedia/GitHub/HN + HTTP-кэш)
cargo test --release --test live_audit -- --ignored --nocapture
```

---

## Горячие клавиши

| Сочетание | Действие |
|---|---|
| `Ctrl + T` | Новая вкладка |
| `Ctrl + Shift + T` | Восстановить последнюю закрытую вкладку |
| `Ctrl + W` | Закрыть текущую вкладку |
| `Ctrl + Tab` / `Ctrl + Shift + Tab` | Переключение между вкладками |
| `Ctrl + 1..9` | Переход к вкладке по номеру |
| `Ctrl + L` | Фокус на адресную строку (Омнибокс) |
| `Ctrl + R` / `F5` | Перезагрузить страницу |
| `Ctrl + Shift + R` / `Ctrl + F5` | Жёсткая перезагрузка (в обход HTTP-кэша) |
| `Alt + Left` / `Alt + Right` | Назад / Вперёд по истории вкладки |
| `Ctrl + D` | Добавить / удалить страницу из закладок |
| `Ctrl + H` / `Ctrl + J` | Открыть историю (`about:history`) / загрузки (`about:downloads`) |
| `Ctrl + F` | Поиск текста на странице |
| `Ctrl + U` | Просмотр исходного HTML-кода (`view-source:`) |
| `Ctrl + +` / `Ctrl + -` / `Ctrl + 0` | Масштабирование страницы |
| `F12` / `Ctrl + Shift + I` | Открыть / закрыть панель разработчика (DevTools) |

---

## Лицензия и уведомления

Проект распространяется под лицензией [MIT](LICENSE). Лицензии встроенных таблиц веб-стандартов (WHATWG Encoding CC0, Unicode CLDR, IANA TZDB, Public Suffix List MPL-2.0, Brotli RFC 7932) приведены в [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). Подробная методика и результаты замеров — в [docs/BENCHMARKS.md](docs/BENCHMARKS.md), история изменений — в [CHANGELOG.md](CHANGELOG.md).
