# Ferrum Browser

**Ferrum Browser** — полноценный 64-битный (`x86_64`) кроссплатформенный веб-браузер, написанный **полностью с нуля на чистом Rust** без использования каких-либо готовых браузерных движков, WebView или сторонних библиотечных крейтов (`Zero External Dependencies`).

Все подсистемы — от сетевого стека HTTPS/HTTP, алгоритма распаковки DEFLATE/Gzip, декодеров изображений (PNG, JPEG, GIF, BMP, ICO, SVG) и растеризатора шрифтов TrueType (`.ttf`) до парсеров HTML5/CSS3, движка вёрстки, интерпретатора **ES6+ JavaScript**, виртуальной машины **WebAssembly (Wasm)** и программируемого 3D-шейдерного конвейера **WebGL 1.0 / 2.0 (GLSL)** — разработаны самостоятельно внутри этого репозитория.

---

## Основные возможности

- **Собственный веб-движок полного цикла**:
  - **HTML5**: потоковый токенизатор, отказоустойчивое построение DOM-дерева (автозакрытие тегов, void-элементы, SVG-поддеревья, HTML5-сущности), быстрая индексная DOM-арена (`NodeId`) без утечек памяти, динамический `innerHTML`.
  - **CSS3**: селекторы любого уровня сложности (`querySelector` / `querySelectorAll`, псевдоклассы `:nth-child`, `:not`, `:hover`, `:focus` и др.), точный расчёт специфичности и каскада, CSS-переменные `var(--custom)`, выражения `calc(...)`, `@media` запросы (`min-width`, `max-width`, `prefers-color-scheme`).
  - **Layout Engine**: Block, Inline (перенос строк по метрикам глифов), Flexbox, CSS Grid, HTML Tables (`colspan`, автоширина колонок), Floats, позиционирование (`relative`, `absolute`, `fixed`), контексты наложения `z-index`.
- **Графический 2D-движок и шрифты (`ferrum_render`)**:
  - Аналитическая SDF-растеризация скруглённых прямоугольников, рамок, мягких теней (`box-shadow`), линейных и радиальных градиентов, кривых Безье и векторных путей SVG.
  - Собственный парсер и антиалиасинговый растеризатор шрифтов **TrueType (`.ttf`)** (`cmap` форматы 4/12, простые и составные глифы, кернинг, LRU-кэш глифов) с полной поддержкой кириллицы, латиницы и спецсимволов + встроенный резервный шрифт.
  - Полная поддержка **HTML5 `<canvas>` 2D Context**.
- **JavaScript ES6+ (`ferrum_js`)**:
  - Лексер, Pratt/рекурсивный парсер и интерпретатор: `let`/`const`/`var`, замыкания, стрелочные функции, классы (`class`/`extends`/`super`), прототипы, деструктуризация, spread (`...`), шаблонные строки, `try/catch/finally`, `for..of`/`for..in`.
  - Асинхронность: очередь микрозадач, `Promise`, `async` / `await`, таймеры `setTimeout` / `setInterval`, 60 FPS цикл `requestAnimationFrame`.
  - Бинарные буферы: общий `ArrayBuffer`, `DataView`, все типизированные массивы (`Uint8Array`, `Uint8ClampedArray`, `Int32Array`, `Float32Array`, `Float64Array` и др.), `TextEncoder`/`TextDecoder`, `atob`/`btoa`.
  - Live DOM & Web APIs: `window`, `document`, мутация узлов (`cloneNode`, `insertAdjacentHTML`), `style`, `classList`, всплытие и перехват событий (`addEventListener`, `Event`, `CustomEvent`), `URL`, `URLSearchParams`, `AbortController`, `crypto.getRandomValues`, `matchMedia`, `history`, `MutationObserver`/`ResizeObserver`/`IntersectionObserver`, `fetch` (SOP + CORS + CSP), `localStorage` (с сохранением по origin), `console`, Mark-and-Sweep GC.
- **WebAssembly 1.0 (`ferrum_wasm`)**:
  - Полный декодер бинарного формата `.wasm` (`\0asm`), валидатор структуры и стековая виртуальная машина (`i32`, `i64`, `f32`, `f64`, табличная косвенная адресация `call_indirect`, расширения `sign-ext`, `bulk-memory`, `trunc-sat`).
  - Полный JS API `WebAssembly` (`Module`, `Instance`, `Memory`, `Table`, `Global`, `instantiate`, `compile`, `validate`) с общей zero-copy линейной памятью (`memory.buffer` напрямую доступен из `TypedArray` и `WebGL`).
- **WebGL 1.0 / 2.0 и компилятор GLSL (`ferrum_webgl`)**:
  - Собственный компилятор шейдерного языка **GLSL ES 1.00 / 3.00** (`vec2/3/4`, `mat2/3/4`, `sampler2D`, swizzling `.xyz`/`.rgba`, встроенные геометрические и тригонометрические функции, пользовательские функции и циклы).
  - Программируемый 3D-конвейер: вершинные и фрагментные шейдеры, VBO / IBO / VAO, FBO (рендеринг в текстуру), перспективно-корректная барицентрическая интерполяция (`1/w`), Z-буфер глубины, отсечение граней (`cullFace`), альфа-блендинг, 2D-текстуры и мипмапы.
- **Сеть, безопасность и изображения (`ferrum_net`, `ferrum_image`)**:
  - Нативный **HTTPS (TLS 1.2 / TLS 1.3 с SNI и проверкой отзыва OCSP/CRL)** на Windows x64 через системный SSPI/Schannel (отклоняет TLS 1.0/1.1, RC4, слабый DH, просроченные/отозванные/самоподписанные сертификаты).
  - **RFC 9111 HTTP Cache** (RAM LRU + диск, `Cache-Control`, `ETag`/`If-None-Match` → `304 Not Modified`), **RFC 6265bis CookieJar** (`HttpOnly`, `Secure`, `SameSite`, `__Host-`/`__Secure-`, Public Suffix List), **HSTS**, **CSP**, защита от CRLF-инъекций, zip-bomb (лимит 64 МиБ) и выхода из песочницы `file://`.
  - Собственный декомпрессор RFC 1951 `DEFLATE`, `GZIP` и `ZLIB`.
  - Защищённые от повреждённых данных декодеры `PNG`, `JPEG` (Baseline & Progressive DCT), `GIF` (LZW), `BMP`, `ICO`, `SVG`.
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

## Лицензия

Проект распространяется под лицензией [MIT](LICENSE).
