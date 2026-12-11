# Changelog

Все заметные изменения проекта **Ferrum Browser** документируются в этом файле.
Формат основан на [Keep a Changelog](https://keepachangelog.com/ru/1.1.0/) и [Semantic Versioning](https://semver.org/lang/ru/).

## [0.2.0] - 2026-12-12

### Безопасность и стандарты (Production Hardening)
- **`ferrum_platform`**: Принудительный режим TLS 1.2 / TLS 1.3 (запрещены SSL/TLS 1.0/1.1 и шифры `< 128 bit`), проверка отзыва сертификатов **OCSP / CRL** (`SCH_CRED_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT`), защита буферов Schannel.
- **`ferrum_net`**:
  - Полноценный **RFC 6265bis `CookieJar`** (`HttpOnly`, `Secure`, `SameSite=Strict|Lax|None`, `__Secure-`/`__Host-`, защита от Public Suffix supercookie, сохранение на диск).
  - Полноценный **RFC 9111 `HttpCache`** (RAM LRU + дисковый кэш, `Cache-Control`, `ETag`/`If-None-Match` → `304 Not Modified`, `Last-Modified`).
  - **HSTS** (`Strict-Transport-Security`), **CSP** (`Content-Security-Policy`), защита от CRLF-инъекций, zip-bomb (64 МиБ), конфликтующих `Content-Length`, инкрементальное чтение тела без DoS-предаллокации, запрет кросс-схемных редиректов (`http/https` → `file:`/`javascript:`), защита `file://` от `%2e%2e`/симлинков, санитизация имён загрузок `Content-Disposition`.
- **`ferrum_js`**: Mark-and-Sweep сборщик мусора, лимиты глубины парсера и стека вызовов, изоляция `HttpOnly` в `document.cookie`, SOP + CORS + CSP в `fetch()`, современные Web API (`URL`, `URLSearchParams`, `Event`, `CustomEvent`, `AbortController`, `crypto.getRandomValues`, `matchMedia`, `history`, `MutationObserver`/`ResizeObserver`/`IntersectionObserver`, `cloneNode`, `insertAdjacentHTML`).
- **`ferrum_wasm` / `ferrum_webgl` / движки рендера**: Защита декодеров Wasm, GLSL, PNG, JPEG, GIF, BMP, ICO, SVG, TTF и HTML от повреждённых/злонамеренных входных данных; индексированный каскад CSS и мемоизация вёрстки.
- **Оболочка браузера**: Переполнение панели вкладок, восстановление закрытых вкладок (`Ctrl+Shift+T`), контекстное меню ПКМ с «Исследовать элемент», всплывающая панель безопасности сайта (TLS, Origin, CSP, куки, очистка кэша), выделение и копирование текста на странице, менеджер загрузок (`about:downloads`), инспектор кэша (`about:cache`), жёсткая перезагрузка (`Ctrl+Shift+R` / `Ctrl+F5`), комплексные тесты безопасности и живой аудит (`BadSSL` + Wikipedia/GitHub/HN).

## [0.1.0] - 2026-12-11

### Добавлено
- **Архитектура (x64, Zero External Crates)**: 10 модульных крейтов в Cargo Workspace без единой сторонней зависимости (`std` + собственный слой абстракции ОС).
- **`ferrum_platform`**: Кроссплатформенный интерфейс ОС и полная x64 реализация для Windows (Win32 окно, High-DPI Per-Monitor v2, DWM Dark Mode, буфер обмена UTF-16, TLS 1.2/1.3 через SSPI/Schannel с SNI, загрузка системных шрифтов в памяти через `GetFontData`).
- **`ferrum_net`**: RFC-совместимый парсер URL, декомпрессор DEFLATE/Gzip/Zlib с нуля, декодеры кодировок (UTF-8, Windows-1251, ISO-8859-1, UTF-16), CookieJar, HTTP/1.1 и HTTPS клиент (редиректы, chunked).
- **`ferrum_image`**: Собственные декодеры PNG, JPEG (Baseline & Progressive DCT), GIF (LZW), BMP, ICO и векторный растеризатор SVG.
- **`ferrum_html`**: HTML5 токенизатор, отказоустойчивый построитель дерева, декодер HTML-сущностей, DOM-арена и сериализатор `innerHTML`.
- **`ferrum_css`**: CSS3 токенизатор и парсер, движок селекторов, специфичность и каскад, CSS-переменные `var()`, `calc()`, `@media`, таблица стилей User-Agent.
- **`ferrum_render`**: 2D векторный/SDF растеризатор (скругления, тени, градиенты, кривые Безье), собственный парсер и растеризатор шрифтов TrueType (`.ttf`) с поддержкой кириллицы и латиницы, встроенный резервный шрифт, контекст HTML5 Canvas 2D.
- **`ferrum_wasm`**: Виртуальная машина и декодер бинарного формата WebAssembly 1.0 (включая `sign-ext`, `bulk-memory`, `trunc-sat`), общая линейная память с JS `ArrayBuffer`.
- **`ferrum_webgl`**: Собственный компилятор шейдеров GLSL ES 1.00/3.00, шейдерная VM и программируемый 3D-конвейер WebGL 1.0 / 2.0 (вершинные и фрагментные шейдеры, VBO/IBO/VAO, FBO, текстуры, Z-буфер, перспективно-корректная интерполяция, блендинг).
- **`ferrum_layout`**: Движок вёрстки (Block, Inline, Flexbox, CSS Grid, Table, Float, Relative/Absolute/Fixed), стек `z-index`, DisplayList и hit-testing.
- **`ferrum_js`**: Полноценный движок ES6+ JavaScript (лексер, парсер, интерпретатор, замыкания, классы, прототипы, `Promise` / `async` / `await`, `ArrayBuffer` / `TypedArray` / `DataView`, `WebAssembly.*`, `Canvas 2D`, `WebGL`, DOM API, события, `fetch`, `localStorage`, `requestAnimationFrame`).
- **Оболочка браузера (`ferrum-browser`)**: Вкладки, омнибокс с автодополнением, история, закладки, поиск по странице (`Ctrl+F`), масштабирование, светлая/тёмная темы, встроенный DevTools (`F12`: Elements, Console REPL, Network) и интерактивные демонстрационные страницы (`about:home`, `about:demo`, `about:webgl`, `about:wasm`).
