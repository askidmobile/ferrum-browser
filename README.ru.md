<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/horizontal-on-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="assets/brand/horizontal-on-light.png">
    <img src="assets/brand/horizontal-on-light.png" alt="Ferrum Browser" width="640">
  </picture>
</p>

<h1 align="center">Ferrum Browser</h1>

<p align="center">
  <strong>Браузер для Windows x64 с модульным веб-движком на Rust.</strong><br>
  Собственные движки отрисовки и JavaScript. <strong>Без внешних Rust-крейтов.</strong>
</p>

<p align="center">
  <a href="README.md">English</a> · <strong>Русский</strong>
</p>

<p align="center">
  <a href="LICENSE"><img alt="Лицензия: MITNC-1.0" src="https://img.shields.io/badge/License-MITNC--1.0-red.svg"></a>
  <img alt="Rust edition 2024" src="https://img.shields.io/badge/Rust-Edition%202024-orange?logo=rust&amp;logoColor=white">
  <img alt="Внешних крейтов: 0" src="https://img.shields.io/badge/external%20crates-0-blue">
  <img alt="Платформа: Windows x64" src="https://img.shields.io/badge/platform-Windows%20x64%20(primary)-0078D6?logo=windows&amp;logoColor=white">
  <a href="docs/BENCHMARKS.md"><img alt="Отчёты Test262 и WPT" src="https://img.shields.io/badge/Test262%20%26%20WPT-reports-238636"></a>
</p>

<p align="center">
  <a href="https://t.me/ArchTeamAI"><img alt="Telegram — ArchTeamAI" src="https://img.shields.io/badge/Telegram-ArchTeamAI-26A5E4?style=for-the-badge&amp;logo=telegram&amp;logoColor=white"></a>
  <a href="https://x.com/askid_mobile"><img alt="X (Twitter) — @askid_mobile" src="https://img.shields.io/badge/X-@askid_mobile-000000?style=for-the-badge&amp;logo=x&amp;logoColor=white"></a>
</p>

---

## Что такое Ferrum Browser?

**Ferrum Browser** — настольный браузер с собственным веб-движком. От получения ответа по HTTP до вывода на экран страница проходит через HTML-парсер, DOM, каскад CSS и расчёт вёрстки. Пока страница загружается, интерпретатор JavaScript может изменять тот же DOM.

В репозитории находятся оболочка браузера и 11 библиотечных крейтов. В Windows Ferrum использует системные службы, в том числе Schannel для TLS, Media Foundation для декодирования и AppContainer для изоляции процессов отрисовки.

## Особенности реализации

- **Локальные зависимости.** Все зависимости Rust входят в рабочее пространство. С установленными инструментами Rust MSVC и Windows SDK проект можно собрать без сети.
- **Общий движок.** Настольное приложение, тесты без графического интерфейса и средства проверки стандартов используют одни и те же парсеры и исполняющую среду.
- **Библиотеки.** Для запросов к DOM можно использовать `ferrum_html` и `ferrum_css`, для встраивания JS — `ferrum_js`, а для HTTP-клиента — `ferrum_net`.
- **Воспроизводимые проверки.** [Test262 и Web Platform Tests](docs/BENCHMARKS.md) проверяют JavaScript и веб-API. В отчётах указан состав каждого прогона.
- **Оптимизации для CPU.** Лексер и сканер строк JSON используют AVX2 при наличии поддержки. Для части числовых циклов в Windows x64 есть отдельный интерпретатор байткода. В [плане SIMD и ARM64](docs/JS_ASM_ARM_PLAN.md) перечислены проверки для новых реализаций.
- **Изоляция процессов.** В настольной версии Windows вкладки отрисовываются в процессах AppContainer. Доступ к сети и локальным ресурсам проходит через брокер.

## Для чего он нужен

- **Как браузер** — лёгкий автономный браузер для Windows x64: вкладки, омнибокс, закладки, история, загрузки, поиск по странице, масштабирование, многоязычный интерфейс на 36 языках с автоопределением языка ОС, встроенные DevTools (Elements, Console REPL, Network) и современный тёмный/светлый интерфейс.
- **Как инструмент извлечения данных из HTML/CSS** — мониторинг цен, Telegram-боты, краулеры и обработка документов: разобрать страницу через `ferrum_html`, найти элементы через `ferrum_css` и получить структурированные данные без браузерного рантайма и зависимостей с crates.io.
- **Как веб-движок для Rust-приложений** — встроить полноценный рендерер страниц, JS-рантайм или WebAssembly-машину в свой десктопный инструмент, панель, просмотрщик документации или тестовый стенд.
- **Для изучения браузерных технологий** — понятная сквозная реализация того, из чего состоят браузеры: сетевые протоколы, парсеры, вёрстка, графика, сборка мусора, медиа и GPU-подобные конвейеры.
- **Как основа для собственного браузера** — переиспользуйте крейты, заменяйте оболочку или расширяйте движок; лицензия MIT + NO CLAUDE (`MITNC-1.0`), ноль внешних зависимостей.

## Последние изменения

В [PR №5](https://github.com/askidmobile/ferrum-browser/pull/5) уточнили передачу событий между документами и сохранение ссылок на функции в дочерних фреймах с тем же источником. При наведении обновляются контуры, встроенный SVG и направление текста у потомков. Изменения в отрисовке, сети и медиаплеере описаны в [журнале изменений](CHANGELOG.md).

## Основные возможности

### Браузерный движок (HTML5, CSS3, вёрстка, графика)

- **HTML и DOM.** Парсер строит дерево узлов с идентификаторами `NodeId`. Движок обрабатывает изменения DOM, запросы по селекторам, текстовые диапазоны, Shadow DOM и Custom Elements.
- **CSS.** Селекторы, специфичность, каскад, пользовательские свойства, `calc()`, медиазапросы, градиенты и многослойные фоны.
- **Вёрстка.** Блочный и строчный потоки, Flexbox, Grid, таблицы, многоколоночный текст, позиционирование, контексты наложения и проверка попадания указателя.
- **Отрисовка.** Движок обрабатывает контуры SVG. В Canvas 2D доступны отсечение, штриховые линии и преобразования текста.
- **Шрифты и пиксели.** Поддерживаются TrueType, WOFF и WOFF2, кэширование глифов, композиция с AVX2 и преобразование NV12 → BGRA. Для проверки переносимых функций обработки пикселей используйте `--features ferrum_platform/portable-pixels`.

### JavaScript (`ferrum_js`)

- Интерпретатор поддерживает классы и закрытые поля, ES-модули, промисы, `async`-функции, генераторы, `Proxy`, `Reflect`, `Intl` и `Temporal`. Для исполнения задан бюджет шагов. Между задачами обработчик сообщений и таймеров возвращает управление отрисовке.
- **Веб-API**: `fetch`, `ReadableStream` / `WritableStream` / `TransformStream`, `XMLHttpRequest` (включая `responseXML`), `WebSocket`, `EventSource`, `IndexedDB`, `CacheStorage`, `StorageBuckets`, Origin Private File System (`fs`), `localStorage` / `sessionStorage`, Custom Elements / Shadow DOM, `MutationObserver` / `ResizeObserver` / `IntersectionObserver`, `TrustedTypes`, DOM-события, canvas, history, таймеры, воркеры.
- **Двоичные данные.** Движок поддерживает 12 видов типизированных массивов, включая `Float16Array`, `BigInt64Array` и `BigUint64Array`, буферы переменного размера, `SharedArrayBuffer`, `Atomics`, `DataView`, воркеры и обмен сообщениями. `TextEncoder` записывает UTF-8, а `TextDecoder` читает несколько кодировок WHATWG.
- **Строки и RegExp.** Строковые операции учитывают позиции в UTF-16 и сохраняют одиночные суррогаты. Для подходящих шаблонов поиск пропускает невозможные начальные позиции с учётом бюджета работы.

### WebAssembly, WebGL и медиа

- **WebAssembly 1.0 + Threads/Atomics (`ferrum_wasm`)**: полный декодер `.wasm` (`\0asm`), валидатор и стековая ВМ (`i32`, `i64`, `f32`, `f64`, `call_indirect`, `sign-ext`, `bulk-memory`, `trunc-sat`, полный набор атомарных инструкций `0xFE`, `memory.grow/copy/fill`); JS API `WebAssembly.Module` / `Instance` / `Memory` (включая `{ shared: true }` → Worker) / `Table` / `Global` / `instantiate` / `compile` / `compileStreaming` / `validate`.
- **WebGL 1.0 / 2.0 (`ferrum_webgl`)**: собственный компилятор **GLSL ES 1.00 / 3.00** (`vec2/3/4`, `mat2/3/4`, `sampler2D`, swizzling, встроенные геометрические и тригонометрические функции, пользовательские функции и циклы), вершинные и фрагментные шейдеры, VBO/IBO/VAO, FBO-рендеринг в текстуру, перспективно-корректная барицентрическая интерполяция (`1/w`), Z-буфер, отсечение граней, альфа-блендинг, 2D-текстуры и мипмапы.
- **Медиа (`ferrum_media`).** Аудио, видео и Media Source Extensions используют ограниченные буферы. Проигрыватель заранее планирует декодирование, обрабатывает перемотку, запросы диапазонов и переключение качества. Доступность кодеков зависит от Windows Media Foundation.

### Сеть, хранилища и безопасность

- **Соединения и кэш.** Ferrum повторно использует подходящие соединения HTTP/1.1 для GET-запросов и поддерживает HTTP/2 и HTTP/3. Кэши в памяти и на диске поддерживают повторную проверку и запросы диапазонов. В [описании сети](docs/NETWORKING_AND_SECURITY.md) разобраны пулы соединений, DNS, разделение кэша и Resource Timing.
- **Защита транспорта**: потоковые `gzip` / `deflate` / Brotli с защитой от zip-бомб (64 МиБ), проверка Subresource Integrity (SRI) до выдачи данных, HSTS, CSP, COOP/COEP/CORP, CORS, cross-origin isolation, защита от CRLF-инъекций, строгие правила same-origin и редиректов схем.
- **Изолированные вкладки**: каждая вкладка работает в отдельном процессе Windows AppContainer с восстановлением после сбоя и без консольных окон; профиль, кэш и загрузки хранятся локально.
- **Декодеры изображений**: усиленные декодеры PNG, JPEG (baseline и progressive DCT), GIF (LZW), BMP, ICO и SVG.

### Интерфейс и DevTools

- Многовкладочный интерфейс с прокруткой вкладок и восстановлением недавно закрытых (`Ctrl+Shift+T`).
- На новой вкладке (`about:home`) с 06:00 до 18:00 по местному времени компьютера над горами проходит солнце, а с 18:00 до 06:00 — луна. Положение обновляется каждую минуту и при возвращении на вкладку. Расписание одинаково для всех сезонов, геолокация не нужна. При выключенном JavaScript остаётся исходный статичный фон.
- При движении мыши ближний склон смещается быстрее дальних вершин. Логотип, поиск и ярлыки остаются на месте. При наведении по буквам Ferrum проходит блик. Если система уменьшает движение, откройте **Настройки → Уменьшение движения**, оставьте **Авто** и переключите **Новая вкладка** на **Выкл**. Это отключит ограничение только для главной страницы.
- Омнибокс с URL/поиском и автодополнением, панель безопасности/TLS/кэша/куки, панель закладок, история, менеджер загрузок (`about:downloads`), поиск по странице, масштабирование 50–300%, тёмная и светлая темы.
- Откройте **DevTools** клавишами `F12` или `Ctrl+Shift+I`. В Elements доступны дерево DOM и вычисленные стили, в Console — выполнение JavaScript, а в Network — статус, признак загрузки из кэша, размер ответа и длительность запроса.
- **«О браузере» и «Справка»**: внизу новой вкладки показаны версия сборки, сайт [askid.tech](https://askid.tech) и [репозиторий на GitHub](https://github.com/askidmobile/ferrum-browser). Страницы «О браузере» (`about:ferrum`) и «Справка» (`about:help`, `F1`) открываются из главного меню; «Справка» открывает на GitHub заранее заполненную форму задачи с версией, платформой и языком интерфейса.
- **Многоязычный интерфейс (36 языков)**: автоматическое определение языка ОС при первом запуске (с откатом на английский при неподдерживаемой локали), переключение языка на лету через меню настроек (`Ctrl+,` -> Язык) с сохранением в `browser_data/settings.tsv`, поддержка RTL и контекстного шейпинга для арабского, цепочки системных шрифтов для CJK/тайского/грузинского/кириллицы/греческого/латиницы, а также живое обновление HTTP `Accept-Language`, `navigator.language(s)` и локали `Intl` по умолчанию.
- Встроенные страницы: `about:home`, `about:demo`, `about:webgl`, `about:wasm`, `about:bookmarks`, `about:history`, `about:downloads`, `about:cache`, `about:settings`, `about:ferrum`, `about:help` и `view-source:`.

## Архитектура

Оболочка браузера использует 11 библиотечных крейтов одного рабочего пространства Cargo.

| Крейт | Ответственность |
|---|---|
| `ferrum_platform` | Слой абстракции ОС: окна Win32, High-DPI, Schannel TLS, шрифты, Media Foundation, WASAPI, песочница AppContainer, примитивы HTTP/2/3 и AVX2-ядра пикселей |
| `ferrum_net` | URL-парсер, HTTP/1.1, HTTP/2, HTTP/3 (QUIC), TLS-клиент, HTTP-кэш, cookies, 39 кодировок WHATWG, DEFLATE/Gzip/Brotli |
| `ferrum_html` | HTML5-токенизатор, отказоустойчивый построитель дерева, декодер сущностей, DOM-арена, мутации |
| `ferrum_css` | CSS3-токенизатор/парсер, селекторы, специфичность и каскад, значения/математика, переменные, media queries, UA-стили |
| `ferrum_layout` | Блочная и строчная вёрстка, flex, grid, таблицы, колонки, float, позиционирование, отрисовка и проверка попадания |
| `ferrum_render` | Растеризация, градиенты, тени, контуры, отрисовка шрифтов и Canvas 2D |
| `ferrum_image` | Чистые Rust-декодеры PNG, JPEG, GIF, BMP, ICO и SVG |
| `ferrum_js` | Движок ECMAScript 2026, DOM/Web API, воркеры, потоки, хранилища, fetch/XHR/WebSocket, привязки MSE/WebGL |
| `ferrum_wasm` | Декодер, валидатор и ВМ WebAssembly 1.0 + Threads/Atomics |
| `ferrum_webgl` | Компилятор GLSL ES 1.00/3.00 и 3D-конвейер WebGL 1.0/2.0 |
| `ferrum_media` | Медиаконтейнеры и MSE/ABR. Собственные декодеры FLAC (16 бит) и Vorbis I (WebM, Ogg, floor 1) для моно и стерео. H.264, HEVC Main (8 бит), AV1, VP8, VP9, AAC, AC-3, Opus и MP3 при наличии соответствующих декодеров Media Foundation |

Полный граф зависимостей и поток данных — в [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Стандарты и бенчмарки

- **Test262.** В [отчёте по 20 разделам](docs/BENCHMARKS.md) для ревизии `e4a5a93b…` зафиксировано 65 484 успешных режима из 65 951 (99,29%). Это результат выбранных разделов. Один режим — одно исполнение теста, например в строгом или обычном режиме.
- **Проверка изменений JavaScript.** В [18 выбранных разделах](docs/JS_ASM_ARM_PLAN.md) прошли 10 288 из 10 292 режимов. Четыре прежних сбоя относятся к одиночным суррогатам UTF-16 в `RegExp.source`. Выборка пересекается с предыдущим отчётом.
- **Web Platform Tests.** В [отчёте WPT](docs/BENCHMARKS.md) перечислены 15 закреплённых наборов и известные сбои. По умолчанию запускается IndexedDB. Другой набор можно выбрать через `--suite`.
- **Производительность.** [Бенчмарк JavaScript](examples/js_bench.rs) измеряет 51 заранее разобранную программу девяти классов — от числовых циклов до смешанной «страничной» нагрузки; [базовая линия против Chrome](docs/JS_PERF_BASELINE.md) фиксирует текущие числа. Разбор исходников, JSON, регулярные выражения и загрузку страниц нужно измерять отдельно.
- [Методы проверки и план ARM64](docs/JS_ASM_ARM_PLAN.md) · [Базовая линия JS](docs/JS_PERF_BASELINE.md) · [План JS-движка v2](docs/JS_ENGINE_V2_PLAN.md) · [Сеть и безопасность](docs/NETWORKING_AND_SECURITY.md) · [JavaScript, Wasm и WebGL](docs/JS_WASM_WEBGL.md) · [Отрисовка и вёрстка](docs/RENDERING_AND_LAYOUT.md) · [Матрица возможностей браузера](docs/BROWSER_FEATURES.md)

## Быстрый старт (Windows x64)

Для сборки нужны актуальная стабильная версия Rust для `x86_64-pc-windows-msvc` (Edition 2024), средства сборки C++ Visual Studio и Windows SDK. Проверки из [плана JS](docs/JS_ASM_ARM_PLAN.md) выполнялись на Rust 1.100.0.

```bash
git clone https://github.com/askidmobile/ferrum-browser.git
cd ferrum-browser

# Проверить рабочее пространство и запустить релизную сборку
cargo check --workspace --locked
cargo run --release --locked

# Запустить тесты и бенчмарк JavaScript
cargo test --workspace --locked
cargo run --release --locked --example js_bench

# Необязательные тесты с обращениями к внешним сайтам
cargo test --locked --release --test live_audit -- --ignored --nocapture
```

Основная настольная платформа — **Windows x64**. Для проверки кода под Windows ARM64 сначала установите стандартную библиотеку целевой платформы.

```bash
rustup target add aarch64-pc-windows-msvc
cargo check --workspace --locked --all-targets --target aarch64-pc-windows-msvc
```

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

Проект развивается. Совместимость зависит от сайта и используемых веб-стандартов.

- Для **Windows ARM64** пройдена кросс-проверка `cargo check`. Линковку, запуск и производительность на ARM-устройствах нужно проверить отдельно.
- Для **Linux и macOS** предусмотрено окно с буфером в памяти. Нативный интерфейс, TLS, медиа и изоляция процессов требуют дальнейшей работы. Подробности приведены в [матрице платформ](docs/JS_ASM_ARM_PLAN.md).
- Требуют доработки отдельные случаи ECMAScript и соответствие версиям Unicode. Поддержка карт исходного кода и полноценного отладчика ещё не реализована.
- Встроенные QA-наборы и воспроизводимые бенчмарки входят в репозиторий — см. [CONTRIBUTING.md](CONTRIBUTING.md).

## Участие в разработке

Сначала прочитайте [CONTRIBUTING.md](CONTRIBUTING.md) и [AGENTS.md](AGENTS.md). Изменения проходят через PR в `main`. Запустите проверки, обработайте замечания и получите успешное ревью Codex для последнего коммита. После успешных проверок выполните слияние через GitHub и обновите локальную копию, сохранив незавершённую работу.

## Лицензия

MIT + NO CLAUDE (`MITNC-1.0`, `LicenseRef-MITNC-1.0`) © Anton Pavlov. Полный текст условий (в стиле MIT с исключением Anthropic, PBC) см. в [LICENSE](LICENSE), а исходные открытые лицензии встроенных таблиц стандартов — в [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) (WHATWG Encoding, Unicode CLDR, IANA TZDB, Public Suffix List, Brotli RFC 7932).

## Сообщество и контакты

- **Telegram-канал:** [t.me/ArchTeamAI](https://t.me/ArchTeamAI)
- **X (Twitter):** [@askid_mobile](https://x.com/askid_mobile)
- **Автор:** Anton Pavlov ([@askidmobile](https://github.com/askidmobile))

Если Ferrum Browser вам полезен — поставьте звезду, подпишитесь на Telegram-канал и следите за проектом в X. Это лучший способ поддержать разработку.
