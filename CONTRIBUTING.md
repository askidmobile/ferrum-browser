# Руководство для разработчиков (Contributing)

Спасибо за интерес к развитию **Ferrum Browser**!

## Ключевые принципы проекта

1. **Никаких готовых браузерных или сторонних решений (`Zero External Crates`)**:
   Весь стек — от декомпрессора DEFLATE, декодеров PNG/JPEG и парсера шрифтов TrueType до HTML5/CSS3, движка JavaScript ES6+, виртуальной машины WebAssembly и 3D-шейдерного конвейера WebGL — реализован с нуля на чистом Rust.
2. **Целевая разрядность `x86_64` (64-bit)** и **кроссплатформенная изоляция**:
   Системно-зависимый код допускается **исключительно** внутри крейта `crates/ferrum_platform`. Все остальные крейты движка на 100% платформонезависимы.
3. **Изоляция данных**:
   Браузер хранит пользовательские данные (историю, закладки, настройки, хранилище) локально в папке `./browser_data/` (игнорируется Git).

## Структура репозитория

- `src/` — графическая оболочка браузера, управление вкладками, UI, DevTools, внутренние `about:*` страницы.
- `crates/ferrum_platform/` — абстракция ОС (Windows x64 Win32, Schannel TLS, GDI шрифты, буфер обмена + headless бэкенд).
- `crates/ferrum_net/` — URL, DEFLATE/Gzip/Zlib, кодировки, Cookies, HTTP/1.1 & HTTPS.
- `crates/ferrum_image/` — декодеры PNG, JPEG, GIF, BMP, ICO, SVG.
- `crates/ferrum_html/` — HTML5 парсер и DOM-арена.
- `crates/ferrum_css/` — CSS3 парсер, селекторы, каскад, переменные, медиа-запросы.
- `crates/ferrum_render/` — 2D растеризатор, шрифтовой движок TrueType, Canvas 2D.
- `crates/ferrum_wasm/` — декодер и виртуальная машина WebAssembly 1.0.
- `crates/ferrum_webgl/` — компилятор GLSL и программируемый 3D-конвейер WebGL 1/2.
- `crates/ferrum_layout/` — движок компоновки (Block, Inline, Flex, Grid, Table) и DisplayList.
- `crates/ferrum_js/` — движок ES6+ JavaScript и Web API биндинги (DOM, Events, Fetch, Canvas 2D, WebGL, WebAssembly).
- `docs/` — подробная архитектурная и техническая документация.
- `examples/` — локальные тестовые HTML/CSS/JS/WebGL/Wasm страницы.

## Коммиты, Pull Request и проверка Codex

**Все изменения в проекте проходят только через Pull Request на GitHub** в репозитории [`askidmobile/ferrum-browser`](https://github.com/askidmobile/ferrum-browser). Прямые коммиты и push в `main` запрещены.

1. Создайте ветку от актуального `main`.
2. Внесите изменения и закоммитьте их (Conventional Commits; описания на русском).
3. Отправьте ветку на GitHub и откройте Pull Request в `main`.
4. Дождитесь ревью **Codex** — он следит за PR и проверяет изменения.
5. **Учитывайте все замечания Codex:** исправляйте код/документацию, отвечайте на комментарии, пушьте обновления и повторно запускайте нужные проверки и тесты.
6. Мержить PR в `main` можно **только после одобрения Codex**, когда все замечания закрыты, а проверки и тесты прошли успешно.

Подробные правила для агентов и разработчиков — в [AGENTS.md](AGENTS.md).

## Сборка и тестирование

```bash
# Проверка компиляции всего рабочего пространства
cargo check --workspace

# Запуск всех модульных и интеграционных тестов
cargo test --workspace

# Сборка и запуск оптимизированной x64 версии браузера
cargo run --release
```
