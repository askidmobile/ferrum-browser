# Chrome-compare: CDP-сравнение Chrome и Ferrum на реальных страницах

Отслеживаемый измерительный harness (только stdlib Python) для ворот FR-007:
сравнение Chrome 159 и Ferrum на одинаковых локальных фикстурах и закреплённых
снимках Wikipedia по метрикам `Performance.getMetrics`, rAF и longtask.

Скрипты перенесены из рабочего исследования (`chrome_measure.py`,
`ferrum_measure.py`, `cdp_ws.py`, `summarize.py`, `make_tables.py`,
`verify_numbers.py`) и адаптированы: пути считаются от корня репозитория,
браузер передаётся через `--browser`, временные профили Chrome создаются в
`target/chrome-compare/profiles/`, а фикстуры лежат в `tools/perf_fixtures/`
с `manifest.sha256`.

## Требования

- Windows x64 (используются Win32 `GetProcessMemoryInfo`, `taskkill`,
  `Win32_Processor.LoadPercentage`), Python 3.10+ (только стандартная
  библиотека).
- Chrome/Chromium: эталон протокола — **Chrome 159.0.8154.113**. Версия
  измеряется в каждом прогоне (`Browser` из `/json/version`) и пишется в
  `report.md`/`meta.json`; при отличии от эталонной выводится предупреждение.
- Собранные примеры Ferrum для замера страниц:
  `cargo build --release --locked --example startup_metrics --example page_probe`.
  Скрипты по умолчанию ищут их в `target/release/examples/` текущего checkout;
  при запуске из worktree, где бинарники не собраны, передайте
  `--repo <путь к checkout с собранными примерами>`.
- Фикстуры из `tools/perf_fixtures/` (см. их `README.md`); `run.py` сверяет
  `manifest.sha256` перед стартом.

## Протокол измерений

1. **Машина должна быть незагружена: Load ≤ 20 %.** `run.py` снимает
   `Win32_Processor.LoadPercentage` до и после серии и записывает значения в
   `meta.json`/`report.md`. При Load > `--max-load` (по умолчанию 20) запуск
   прекращается; `--allow-high-load` разрешает диагностический прогон с
   фиксацией фактической нагрузки, но его числа не являются воротами.
2. **Одинаковые условия.** Chrome запускается с `--headless=new`, отдельным
   временным профилем на каждый прогон (холодный кэш), viewport 1308×748,
   DPR 1, UA desktop Chrome 159. Ferrum запускается в отдельном процессе
   `startup_metrics` на каждый прогон (окно 1320×860, страница 1308×748),
   окно измерения — 4000 мс от начала навигации; `page_probe` снимает
   дополнительные счётчики (боксы, тики, long_tick). Временные профили Chrome
   удаляются после прогона, если не указан `--keep-profiles`.
3. **Не менее 3 прогонов/раундов на сценарий, медианы.** `run.py --rounds 3`
   передаёт `--runs 3` обоим измерителям; в таблицах — медианы, сырые значения
   по прогонам остаются в JSON. Для `js_bench` отдельный протокол:
   `python -X utf8 tools/js_compare.py --browser <chrome.exe> --batch 8 --rounds 3`
   (медиана 3 раундов, для нагрузок Chrome < 0.05 мс учитывается шаг таймера
   Chrome ~5 мкс и допуск 1.05× — см. `docs/JS_PERF_BASELINE.md`).
4. **Сырые JSON обязательны.** Результаты пишутся в
   `target/chrome-compare/raw/chrome_<tag>.json` и `ferrum_<tag>.json`; отчёт
   `report.md` и таблицы `tables.md` генерируются из `summary.json`, который
   пересчитывается из сырых JSON. `verify_numbers.py` проверяет совпадение
   `summary.json` с пересчитанными raw-данными, согласованность отношений и
   каждую строку таблиц 1–5 в отчёте.
5. **Одинаковый режим для p95.** Chrome измеряется в `--headless=new`, Ferrum —
   headless-окном `startup_metrics`; p95/rAF-интервалы и longtask сравниваются
   только внутри одинакового режима. На этом хосте rAF headless Chrome тикает с
   шагом ~31 мс (≈32 Гц), поэтому p50/p95 rAF — не абсолютная частота кадров, а
   относительная метрика; при разных режимах используются только
   `TaskDuration`/longtask и CPU-стадии.
6. **Окна и счётчики.** Ferrum суммирует собственные стадии
   (`js_us`/`style_us`/`layout_us`/`paint_us`) за 4 с от начала навигации.
   Chrome снимает накопительные `Performance.getMetrics`: `s0` до навигации,
   `s_load` после load, `s_load4` через 4 с после load. Сравниваются дельты:
   фаза загрузки `s_load - s0`, окно после загрузки `s_load4 - s_load`, сумма
   `s_load4 - s0` (таблица 1, сопоставима с 4-секундным окном Ferrum). Стадия
   сравнивается со стадией, `Σ стадий Ferrum` с `TaskDuration` Chrome — как
   порядок величины, а не строгое равенство.
7. **Одинаковый HTML.** Google сравнивается только на локальных legacy-
   фикстурах (живой Google отдаёт Ferrum другой контент из-за честного UA,
   D-002). Wikipedia article/main — закреплённые HTML-снимки ревизий
   156193810 и 153942229 с `<base href="https://ru.wikipedia.org/">`; HTML
   одинаков для обоих браузеров, внешние CSS/JS/изображения требуют сети.
8. **Версия Chrome фиксируется в каждом отчёте.** Текущая эталонная —
   159.0.8154.113; историческая база `compare-chrome-ab3dffa` снята на
   159.0.8154.113 при `main ab3dffa` до #130–#134 и служит точкой отсчёта.
   Этап 0 JS-базы (`docs/JS_PERF_BASELINE.md`) снят на 159.0.8154.108.

## Команды

```bash
# Собрать измерители Ferrum (в нужном checkout)
cargo build --release --locked --example startup_metrics --example page_probe

# Группа страниц: Google legacy dark/light + Wikipedia article/main
python -X utf8 tools/chrome_compare/run.py --group pages --browser "<chrome.exe>" --rounds 3

# Группа тяжёлых фикстур
python -X utf8 tools/chrome_compare/run.py --group heavy --browser "<chrome.exe>" --rounds 3

# Если бинарники Ferrum собраны в другом checkout (например, основной рабочей копии)
python -X utf8 tools/chrome_compare/run.py --group heavy --browser "<chrome.exe>" --repo "<checkout>" --rounds 3

# Посмотреть сценарии и справку
python -X utf8 tools/chrome_compare/run.py --list
python -X utf8 tools/chrome_compare/run.py --help
python -X utf8 tools/chrome_compare/run.py --group pages --help
```

Запуск `run.py` создаёт/обновляет в `target/chrome-compare/`:

- `raw/chrome_<tag>.json`, `raw/ferrum_<tag>.json` — сырые результаты прогонов;
- `summary.json` — медианы и отношения по сценариям;
- `tables.md` — таблицы 1–5;
- `report.md` — отчёт с версией Chrome, Load, версией/путями и таблицами;
- `meta.json` — метаданные прогона (сценарии, версии, нагрузка, пути);
- `profiles/` — временные профили Chrome (удаляются после прогонов).

Отдельные измерители и пересчёт можно запускать вручную:

```bash
python -X utf8 tools/chrome_compare/chrome_measure.py --url <url> --tag <tag> --out raw/chrome_<tag>.json --runs 3 --browser "<chrome.exe>"
python -X utf8 tools/chrome_compare/ferrum_measure.py --url <url> --tag <tag> --out raw/ferrum_<tag>.json --runs 3 --repo "<checkout>"
python -X utf8 tools/chrome_compare/summarize.py --raw-dir target/chrome-compare/raw
python -X utf8 tools/chrome_compare/make_tables.py --summary target/chrome-compare/summary.json
python -X utf8 tools/chrome_compare/verify_numbers.py target/chrome-compare/report.md --raw-dir target/chrome-compare/raw
python -X utf8 tools/chrome_compare/serve_compare.py 18995 target/chrome-compare/server.pid
```

`serve_compare.py` отдаёт `tools/perf_fixtures/` по префиксам `/fixtures/`,
а также `/perf/` → `heavy/`, `/google/` → `google/`, `/wiki/` → `wikipedia/`
для ручных прогонов; `run.py` поднимает такой же сервер сам на свободном порту.

## Сценарии

| Группа | tag | Фикстура |
|---|---|---|
| `pages` | `google_fixture_dark` | `google/legacy_dark.html` |
| `pages` | `google_fixture_light` | `google/legacy_light.html` |
| `pages` | `wikipedia_article` | `wikipedia/article.html` (ревизия 156193810) |
| `pages` | `wikipedia_main` | `wikipedia/main.html` (ревизия 153942229) |
| `heavy` | `heavy_raf_read_28k` | `heavy/raf_read_28k.html` |
| `heavy` | `heavy_transition_color` | `heavy/transition_color.html` |
| `heavy` | `heavy_raf_mutate` | `heavy/raf_mutate.html` |
| `heavy` | `heavy_raf_read_anim` | `heavy/raf_read_anim.html` |
| `heavy` | `heavy_raf_read_leaf` | `heavy/raf_read_leaf.html` |

## Ограничения интерпретации

- Разные счётчики: внутренние стадии Ferrum и `Performance.getMetrics` Chrome;
  `TaskDuration` включает больше работы, чем `Σ стадий` Ferrum.
- Chrome `load`/DCL (wall) в headless на загруженной машине нестабильны; для
  сравнения CPU-работы загрузки используются `load_phase`-метрики.
- `page_probe long_tick` видит только `app.tick`; работа в paint попадает в
  `paint_ms`/`longest_paint_ms`.
- Память Chrome (дерево процессов из 11 процессов и сумма renderer, включая
  запасные) несопоставима с пиком рабочего набора одного процесса Ferrum.
- Живой Google не сравнивается; сравнение только по legacy-фикстурам.
- Фикстуры Wikipedia требуют сеть для live CSS/JS/картинок; без сети страница
  останется нестилизованной у обоих браузеров.
- Не коммить сырые профили, cookies, `browser_data/`, `target/` и логи.
