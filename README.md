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
  - Live DOM & Web APIs: `window`, `document`, мутация узлов, `style`, `classList`, всплытие и перехват событий (`addEventListener`), `fetch`, `localStorage`, `console`.
- **WebAssembly 1.0 (`ferrum_wasm`)**:
  - Полный декодер бинарного формата `.wasm` (`\0asm`), валидатор структуры и стековая виртуальная машина (`i32`, `i64`, `f32`, `f64`, табличная косвенная адресация `call_indirect`, расширения `sign-ext`, `bulk-memory`, `trunc-sat`).
  - Полный JS API `WebAssembly` (`Module`, `Instance`, `Memory`, `Table`, `Global`, `instantiate`, `compile`, `validate`) с общей zero-copy линейной памятью (`memory.buffer` напрямую доступен из `TypedArray` и `WebGL`).
- **WebGL 1.0 / 2.0 и компилятор GLSL (`ferrum_webgl`)**:
  - Собственный компилятор шейдерного языка **GLSL ES 1.00 / 3.00** (`vec2/3/4`, `mat2/3/4`, `sampler2D`, swizzling `.xyz`/`.rgba`, встроенные геометрические и тригонометрические функции, пользовательские функции и циклы).
  - Программируемый 3D-конвейер: вершинные и фрагментные шейдеры, VBO / IBO / VAO, FBO (рендеринг в текстуру), перспективно-корректная барицентрическая интерполяция (`1/w`), Z-буфер глубины, отсечение граней (`cullFace`), альфа-блендинг, 2D-текстуры и мипмапы.
- **Сеть и изображения (`ferrum_net`, `ferrum_image`)**:
  - Нативный **HTTPS (TLS 1.2 / TLS 1.3 с SNI)** на Windows x64 через системный SSPI/Schannel + HTTP/1.1, редиректы, `chunked`, Cookies, кодировки `UTF-8` и `Windows-1251`.
  - Собственный декомпрессор RFC 1951 `DEFLATE`, `GZIP` и `ZLIB`.
  - Декодеры `PNG`, `JPEG` (Baseline & Progressive DCT), `GIF` (LZW), `BMP`, `ICO`, `SVG`.
- **Современный интерфейс браузера**:
  - Многовкладочный интерфейс, умная адресная строка (URL + веб-поиск + автодополнение), панель закладок, история, поиск по странице (`Ctrl+F`), масштабирование (`50%–300%`), переключение тёмной и светлой темы.
  - Встроенная панель разработчика **DevTools (`F12`)**: инспектор DOM и вычисленных CSS-стилей, интерактивная JS REPL-консоль, монитор сетевых запросов.
  - Встроенные интерактивные страницы: `about:home`, `about:demo`, `about:webgl` (живая интерактивная 3D-сцена на GLSL-шейдерах), `about:wasm` (живая симуляция на скомпилированном бинарном модуле WebAssembly), `about:bookmarks`, `about:history`, `about:settings`, `view-source:`.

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

# Запуск полного набора модульных и интеграционных тестов всех 10 крейтов движка
cargo test --workspace
```

---

## Горячие клавиши

| Сочетание | Действие |
|---|---|
| `Ctrl + T` | Новая вкладка |
| `Ctrl + W` | Закрыть текущую вкладку |
| `Ctrl + Tab` / `Ctrl + Shift + Tab` | Переключение между вкладками |
| `Ctrl + L` | Фокус на адресную строку (Омнибокс) |
| `Ctrl + R` / `F5` | Перезагрузить страницу |
| `Alt + Left` / `Alt + Right` | Назад / Вперёд по истории вкладки |
| `Ctrl + D` | Добавить / удалить страницу из закладок |
| `Ctrl + F` | Поиск текста на странице |
| `Ctrl + U` | Просмотр исходного HTML-кода (`view-source:`) |
| `Ctrl + +` / `Ctrl + -` / `Ctrl + 0` | Масштабирование страницы |
| `F12` | Открыть / закрыть панель разработчика (DevTools) |

---

## Лицензия

Проект распространяется под лицензией [MIT](LICENSE).
