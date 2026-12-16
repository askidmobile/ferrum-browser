# Changelog

Все заметные изменения проекта **Ferrum Browser** документируются в этом файле.
Формат основан на [Keep a Changelog](https://keepachangelog.com/ru/1.1.0/) и [Semantic Versioning](https://semver.org/lang/ru/).

## [Unreleased]

### Обработка страниц, сеть и мультимедиа

- Ускорены переносимые кодеки Base64 и Hex (A7) с сохранением строгого разделения трёх контрактов: в `ferrum_net::base64` добавлены блочное кодирование 12->16 с прямым выбором алфавита (`base64`/`base64url`) и опцией `omitPadding` (`encode_with_options`/`encode_into`) и однопроходное табличное декодирование (15–18× на 4 КиБ–1 МиБ); в `ferrum_js` (`Uint8Array.{fromBase64,setFromBase64,toBase64,fromHex,setFromHex,toHex}`) ускорены блочное Base64-декодирование (20–24×), табличное Hex-кодирование/декодирование (2–3× / 8,8–11×) и однопроходные `btoa`/`atob` без промежуточных буферов; добавлены дифференциальные тесты и микробенчмарки §7.4.
- В `ferrum_platform` и `ferrum_js` добавлен переносимый режим ядер (`ferrum_js/portable-kernels` -> `ferrum_platform/portable-js-kernels`, независимо от `portable-pixels`): x86-64 AVX2-сканеры лексера, AVX2 `scan_json_string` и кэшированное определение AVX2 изолированы в `crates/ferrum_platform/src/js_kernels`, `vm/asm_x64.rs` отключает `global_asm!` в переносимом режиме с сохранением исполнения байткода через `exec_bytecode_portable`, устранены все предупреждения компиляции на `aarch64-pc-windows-msvc` в `pixels.rs` и `ferrum_js`, добавлены дифференциальные тесты §7.2 и тест границ чтения на страницах `PAGE_NOACCESS`.
- В JS-движке уточнены разрешение имён при присваивании, порядок перечисления свойств и обработка строк UTF-16. Поиск RegExp пропускает неподходящие начальные позиции с учётом лимита работы.
- Обновлены обработка фоновых изображений CSS, многоколоночная вёрстка, отрисовка SVG и поддержка штриховых линий и областей отсечения Canvas 2D.
- В сетевом стеке добавлены повторное использование соединений HTTP/1.1 и сбор временных показателей запросов. В инспекторе обновлён просмотр сетевых операций.
- Обновлены декодирование медиа, планирование кадров и обработка задач JS между кадрами. Добавлены тесты и инструменты измерения загрузки страниц и воспроизведения.

### Соответствие ECMAScript (ECMA-262, по итогам Test262-аудита)
- **Annex B String (`ferrum_js`)**: реализованы 13 legacy HTML-методов `String.prototype` (`anchor`, `big`, `blink`, `bold`, `fixed`, `fontcolor`, `fontsize`, `italics`, `link`, `small`, `strike`, `sub`, `sup`) по `CreateHTML` с корректными `length`/`name`/дескрипторами; добавлены алиасы `trimLeft`/`trimRight`, разделяющие функции с `trimStart`/`trimEnd`.
- **Annex B RegExp (`ferrum_js`)**: добавлены legacy-аксессоры `RegExp.input`/`$_`, `lastMatch`/`$&`, `lastParen`/`$+`, `leftContext`/``$` ``, `rightContext`/`$'`, `$1`..`$9` с проверкой receiver `%RegExp%` и обновлением состояния на матчах; `RegExp.prototype.compile` отклоняет экземпляры подклассов; исправлена legacy-обработка невалидных `\c`-экранирований.
- **Annex B.3.3 и eval (`ferrum_js`)**: реализованы `EvalDeclarationInstantiation` (глобальные/локальные var- и function-декларации, `CanDeclareGlobalVar`/`CanDeclareGlobalFunction`, deletable-привязки, сохранение дескрипторов) и web-legacy хойстинг блочных function declarations для eval/function/global code (`scopes.rs`, `vm.rs`, `value.rs`).
- **Лексер и парсер (`ferrum_js`)**: поддержка `HashbangComment` в Script/Module/eval (LF/CR/LS/PS и без завершающего перевода строки); early errors для экранированных ключевых слов/`new.target`/меток, унарного основания `**`, legacy octal/non-octal escapes в strict-строках; исправлен разбор `/` после объектного литерала (`2n / {...}`).
- **Runtime-края (`ferrum_js`)**: корректные дескрипторы и `newTarget.prototype` у `WeakRef`/`FinalizationRegistry`; запрет добавления приватных элементов на non-extensible объект; `PutValue` через `ToObject` для примитивной базы; резолв идентификатора до RHS простого присваивания (strict unresolvable -> `ReferenceError`).
- **Тесты**: добавлен `tests/ecma_conformance.rs` (6 регрессий); репозиторные JS-тесты 126 passed; точечные прогоны Test262: `language/eval-code` 452/452, `annexB/language` 763/763, `annexB/built-ins/String` 208/210 (только `instruction budget`), `annexB/built-ins/RegExp` 106/110 (только `instruction budget`), `built-ins/WeakRef` + `FinalizationRegistry` 148/148, private-fields 3373/3373, целевой parser-набор 1903/1915 (12 `instruction budget`, 0 семантических провалов).

### WebIDL-окружение событий и DOM (`ferrum_js`)
- **События (`events.rs`, `objects.rs`, `vm/proxy_object.rs`)**: для `Event`, `UIEvent`, `MouseEvent`, `KeyboardEvent`, `PointerEvent`, `WheelEvent`, `FocusEvent`, `InputEvent`, `CustomEvent`, `MessageEvent` и других реализованы WebIDL-дефолты полей (`metaKey=false`, нулевые координаты, `relatedTarget=null` и т. д.) и legacy-инициализаторы (`getModifierState`, `initMouseEvent`, `initKeyboardEvent`, `initMessageEvent`); подклассы событий наследуют инициализацию базового интерфейса через цепочку прототипов. Прототипы событий получили перечислимые WebIDL-члены в порядке Chromium; собственные поля события скрыты из `Object.keys`/`for..in`/`Object.getOwnPropertyNames`/`hasOwnProperty`/дескрипторов (кроме `isTrusted`), включая запросы через `Proxy`, но явно определённые скриптом свойства через `Object.defineProperty` остаются отражаемыми и не скрываются последующими внутренними обновлениями. Числовые аргументы legacy-инициализаторов приводятся к WebIDL `long`/`short`/`unsigned long` (`ToInt32`/`ToInt16`/`ToUint32`) с сохранением исключений преобразования; brand интерфейса фиксируется при создании события и не зависит от последующей смены прототипа; инициализаторы и `getModifierState` проверяют brand своего интерфейса (включая подклассы) до преобразования аргументов и изменения состояния, а удаление скрытых полей не стирает внутренние данные; обновления полей при `dispatch` сохраняют дескрипторы, включая `relatedTarget` у замороженных и запечатанных событий; `getModifierState` пробрасывает ошибки преобразования DOMString; `MessageEvent.ports` по умолчанию — пустой массив, а переданная последовательность портов валидируется поэлементно во время итерации (итератор закрывается при ошибке), преобразуется в массив и копируется. Проверка `Object.defineProperty` и `Object.isFrozen`/`isSealed` учитывает только видимые скрипту свойства события.
- **DOM-интерфейсы (`interfaces.rs`)**: прототипы получили корректный `@@toStringTag` (`Window`, `HTMLImageElement`, `HTMLDivElement`, `EventTarget` и др.).
- **CSSStyleDeclaration и Navigator (`web_apis.rs`)**: поверхность атрибутов `CSSStyleDeclaration` распознаёт все стандартные CSS-свойства, включая `vector-effect`/`position-anchor`, `line-clamp` и vendor-префиксы (`webkit-*`), с возвратом пустой строки для незаданных значений, как в Chromium; `CSS.supports()` по-прежнему проверяет только фактически поддерживаемый движком набор свойств. `Navigator.prototype` получил WebIDL-геттеры `plugins`, `mimeTypes`, `permissions`, `webdriver` с brand-check, `Permissions.prototype.query` работает без жёсткой проверки receiver.
- **Медиа и JS-семантика (`media.rs`, `vm.rs`, `lexer.rs`, `vm/*.rs`)**: `HTMLMediaElement.prototype.canPlayType` проверяет brand (`Illegal invocation`); сообщения об ошибках чтения/записи/удаления свойств `null`/`undefined`, `toString(radix)`, незавершённых строк и `Function.prototype.toString` приведены к формату V8; порядок вычисления ключа и `delete` для `null`/`undefined` уточнён; исправлен дедлайн `requestIdleCallback` относительно `start`.
- **Тесты**: добавлен `tests/webidl_environment.rs` (22 регрессии: дефолты и энумерация событий, WebIDL-члены прототипов, DOM-теги и CSS-свойства, пользовательские и явно определённые свойства событий, скрытие внутренних полей через `Proxy`, подклассы событий, аргументы legacy-инициализаторов, преобразование аргумента `getModifierState`, порты `MessageEvent` и их поэлементное sequence-преобразование с закрытием итератора, WebIDL-преобразование чисел, brand-check инициализаторов, `getModifierState` и медиа, устойчивость brand к смене прототипа, удаление скрытых полей, V8-сообщения об ошибках, целостность замороженных и запечатанных событий при `dispatch` и через `Proxy`, запрет определения скрытых полей на нерасширяемом событии).

## [0.3.0] - 2026-12-14

### Новые возможности и стандарты
- **Полный набор из 39 кодировок WHATWG (`ferrum_net`, `ferrum_js`)**:
  - Добавлен генератор `tools/encoding_tables.py` с проверкой SHA-256 и компактные бинарные таблицы в `crates/ferrum_net/src/charset/data/` (CC0 1.0).
  - Реализованы декодеры `Shift_JIS`, `EUC-JP`, `ISO-2022-JP`, `GBK` / `gb18030` (включая 4-байтные диапазоны), `Big5` (включая двухсимвольные указатели), `EUC-KR`, всех 27 однобайтовых кодировок и `x-user-defined`; `replacement` отклоняется в `TextDecoder` через `RangeError`.
- **Разделяемая память WebAssembly и атомарные операции (`ferrum_wasm`, `ferrum_js`)**:
  - Реализована `WebAssembly.Memory({ shared: true })` с постраничным demand-paged `SharedBlock` (лимит 256 МиБ), атомарным `grow_pages` и унифицированным `WaitList` для `Atomics.wait`/`notify` и `memory.atomic.*`.
  - Добавлены декодирование, валидация и исполнение полного префикса Wasm Threads/Atomics `0xFE`, корректная инициализация `%SharedArrayBuffer.prototype%` и структурированная передача `SharedArrayBuffer` / разделяемой памяти `WebAssembly.Memory` в `Worker`.
- **Инкрементальная потоковая распаковка HTTP и кэш 96+ МиБ (`ferrum_net`, `ferrum_media`)**:
  - Реализованы потоковые декодеры `GzipStream` (многочастный GZIP с IEEE 802.3 `CRC32` и `ISIZE`), `DeflateStream`, `HttpDeflateStream`, `BrotliStream` и цепочка `ContentDecoder` (до 8 слоёв) с жёстким лимитом 64 МиБ.
  - Включена потоковая распаковка без накопления второй полной копии буфера по HTTP/1.1, HTTP/2 и HTTP/3, сохранён запрет выдачи тела до проверки SRI, предотвращено кэширование потоков `no-store` и `> 16 MiB`.
  - Реализована поддержка `If-Range` в `HttpCache` и CORS-безопасного `If-Range` в `ferrum_media::remote`, подтверждённая тестом виртуального файла 96 МиБ с вытеснением RAM `<= 16 MiB`, перезапуском кэша, ротацией `ETag` и `416`.
- **Совместимость Web API и мультимедиа (`ferrum_js`, `ferrum_media`)**:
  - Реализованы `XMLHttpRequest.responseXML` / `responseType = "document"` и точечное объединение событий прогресса загрузки: WPT `xhr` вырос до **`73/74` файлов (`581` passed)** (единственное отклонение — намеренное сохранение строгой RFC 9110 проверки CTL-символов).
  - Исправлено асинхронное потоковое чтение `Response` в `Cache.add` и `Cache.addAll` (с поддержкой `AbortSignal` после получения заголовков): WPT `service-workers/cache-storage` вырос до **`11/11` файлов (`151/0`)**.
  - Исправлено синхронное восстановление `<audio>`/`<video>` при изменении `src` через `setAttribute`/`removeAttribute` после ошибки `src=""`.
  - Добавлен 30-минутный локальный стресс-тест MSE + ABR (`320×240 <-> 640×480` + AAC, `920` сегментов, `1840` с, `42 МиБ` прокачано, `1909 КиБ` удержано в RAM) и постоянный тест гонок автодополнения поиска с `AbortController`, клавиатурой и Unicode.

### Оптимизация производительности и ручной x86-64 ассемблер
- **`ferrum_platform`**: `avx2::composite` переписан на ручной x86-64 AVX2 встроенный ассемблер `core::arch::asm!` (только при runtime `is_x86_feature_detected!("avx2")`, с полным `--features portable-pixels` fallback и побитовой проверкой хешей): `6,06×` ускорение полупрозрачного слоя (`0,162 мс`), `11,76×` непрозрачного RGBA (`0,192 мс`), `5,06×` NV12 -> BGRA.
- **`ferrum_js`**: предаллокация `Slots`, переиспользование объектов в GC и устранение `RefCell`-заимствований в `numeric_loop`: ускорение `object literals` на **20,0% (`1,25×`: `50,1710 -> 40,1360 мс`)**.

### Верификация Windows x64 GUI
- Релизный `ferrum-browser.exe` (`PE Subsystem = 2 / WINDOWS_GUI`, `0` консольных окон `ConsoleWindowClass`, холодный старт `39,9 мс`, `1..20` вкладок в изолированных AppContainer-процессах, `0` процессов-сирот при закрытии).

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
