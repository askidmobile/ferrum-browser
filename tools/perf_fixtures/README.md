# Фикстуры страниц для Chrome-compare

Отслеживаемые статические HTML/PNG-фикстуры для CDP-сравнения Chrome и Ferrum
(`tools/chrome_compare/run.py`). В репозитории лежит только воспроизводимое
содержимое: без профилей браузера, cookies, `browser_data/`, `target/`, токенов
и личных данных.

## Проверка целостности

`manifest.sha256` содержит SHA-256 всех фикстур в формате `sha256sum`
(пути относительно каталога `tools/perf_fixtures/`). Проверка из Git Bash:

```bash
cd tools/perf_fixtures
sha256sum -c manifest.sha256
```

`tools/chrome_compare/run.py` автоматически сверяет manifest перед замером
(отключается флагом `--skip-manifest-check`).

## Состав

| Файл | Описание |
|---|---|
| `heavy/raf_mutate.html` | 900 строк `.item` (6308 элементов), rAF переключает `body.flip` (CSS-переменные `--ink/--bg/--accent`), без чтения геометрии — paint-only изменения. |
| `heavy/transition_color.html` | То же дерево + `.item { transition: color 250ms linear, background-color 250ms linear; }` — 900 одновременно анимируемых цветов/фонов. |
| `heavy/raf_read_28k.html` | 9000 HTML-комментариев (`Nodes` ≈ 36 тыс.), rAF переключает `body.flip` и читает `#probe.offsetHeight` (принудительный layout). |
| `heavy/raf_read_anim.html` | 9000 комментариев + бесконечная CSS-анимация `.spin` (`@keyframes spin`), rAF переключает `body.flip` и читает `#probe.offsetHeight`. |
| `heavy/raf_read_leaf.html` | 9000 комментариев, rAF переключает `.hi` (outline) на `#i0` и читает `#i0.offsetHeight` — локальное чтение геометрии листа. |
| `google/legacy_light.html` | Локальная копия legacy-страницы Google (светлая тема) с локальными `logo272x92.png`, `tia.png`, `al_icon.png`. |
| `google/legacy_dark.html` | Та же legacy-страница для тёмной темы (`Sec-CH-Prefers-Color-Scheme: dark`) с `logo_white_272x92.png`, `tia.png`, `al_icon.png`. |
| `wikipedia/article.html` | Снимок статьи ru.wikipedia «Яндекс Маркет», ревизия 156193810. |
| `wikipedia/main.html` | Снимок главной страницы ru.wikipedia, ревизия 153942229. |

## Происхождение и допустимые отличия

- **Тяжёлые фикстуры** — синтетические страницы из исследования производительности
  вёрстки; перенесены без изменения содержимого (переводы строк приведены к LF
  согласно `.gitattributes`). Внешних ресурсов и сети не требуют.
- **Google legacy** — публичный HTML legacy-варианта Google, сохранённый 2026-12-24
  для светлой и тёмной темы. Все `src` и CSS `url()` указывают на локальные
  относительные пути: `logo272x92.png`, `logo_white_272x92.png`, `tia.png`,
  `al_icon.png`; отсутствующий спрайт `nav_logo229.png` (светлая тема) тоже
  запрашивается локально и даёт локальный 404. `al_icon.png` (24×24, серые
  точки `#5f6368`) — синтетическая замена внешней иконки
  `https://ssl.gstatic.com/gb/images/bar/al-icon.png` в `<image>` шапки;
  разметка, атрибуты `width`/`height` и геометрия страницы не изменились.
  Внешних загружаемых ресурсов нет: оставшиеся `https://` в разметке — только
  ссылки/действия форм (`<a href>`, `form action`), которые не запрашиваются
  при открытии. Cookies, аккаунт и персональные данные не сохранялись. Живой
  Google не сравнивается: из-за честного UA Ferrum получает другой контент.
- **Wikipedia article** — снимок `perf-analysis/wiki-article.html` (2026-12-24),
  `wgRevisionId=156193810`, исходный SHA-256
  `7d9f667780fd73cb4b81a69cb9037f0d11a8e9910b0aa87faabd15237588c9ab`.
- **Wikipedia main** — снимок `https://ru.wikipedia.org/wiki/Заглавная_страница`,
  снят 2026-12-25 с ревизией `wgRevisionId=153942229`; исходный SHA-256
  `6d026ef688f5e5aed5df0546e0bc37be8b7998633c859b276a86799c1223e619`.
  Содержимое главной страницы меняется, поэтому фиксируется конкретная ревизия.
- **Допустимое отличие для Wikipedia-снимков:** сразу после `<head>` добавлена одна
  строка `<base href="https://ru.wikipedia.org/">`. Она нужна, чтобы при подаче
  снимка с локального HTTP-сервера относительные ссылки (`/w/load.php`,
  `/static/...`) и протокол-относительные CDN-URL резолвились к оригинальному
  хосту Wikimedia. Остальное содержимое HTML не изменялось. CSS/JS/изображения
  Wikipedia при этом загружаются с live-хоста — для прогона `run.py` нужна сеть,
  но HTML для Chrome и Ferrum байт-в-байт одинаков, потому что отдаётся локально.
  SHA-256 в `manifest.sha256` посчитаны уже после добавления `<base>`.

## Запрещено коммитить

Профили Chrome, cookies, `browser_data/`, `target/`, `*.log`, токены, пароли,
содержимое аккаунтов и любые персональные данные.
