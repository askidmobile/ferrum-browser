# Как измерять производительность и соответствие стандартам Ferrum Browser v0.3.0

Тестовая машина: Windows x64 `10.0.26300`, Intel Core i7-9700, `rustc 1.100.0` (Edition 2024), Python 3.12.5. Эталон для локальных страниц и JavaScript — установленный Chrome `158.0.8127.108`. Все замеры от 14 декабря 2026 года выполнены в release-сборках.

## 1. Отрисовка и ручной x86-64 AVX2 `asm!` (`ferrum_platform`)

```powershell
python -X utf8 tools/paint_compare.py --rounds 3
cargo test --locked -p ferrum_platform pixels
cargo test --locked -p ferrum_platform --features portable-pixels pixels
cargo test --release --locked -p ferrum_platform conversion_benchmark -- --ignored --nocapture
```

Скрипт собирает одну ревизию дважды: с `--features ferrum_platform/portable-pixels` (отключает ручные векторные и `asm!`-функции) и в стандартной сборке с runtime-выбором через `is_x86_feature_detected!("avx2")` (без глобального `-C target-feature=+avx2`). Все шесть хешей итоговых кадров `1280 × 720` совпали побитово во всех трёх раундах.

| Операция | Реализация | Переносимый путь, мс | AVX2, мс (медиана) | Лучший раунд AVX2, мс | Ускорение vs portable |
| --- | --- | ---: | ---: | ---: | ---: |
| Сплошная заливка | общий код | 0,104 | 0,104 | 0,095 | 1,00× (шум) |
| Полупрозрачный слой (`avx2::composite`) | **ручной x86-64 AVX2 `core::arch::asm!`** | 0,982 | **0,162** | 0,152 | **6,06×** |
| Скруглённые карточки | `std::arch` AVX2 | 1,861 | 1,182 | 1,105 | 1,57× |
| Непрозрачное RGBA | `std::arch` AVX2 | 2,256 | **0,192** | 0,160 | **11,76×** |
| Полупрозрачное RGBA | `std::arch` AVX2 | 2,258 | **0,390** | 0,347 | **5,79×** |
| Масштабирование RGBA | `std::arch` AVX2 | 25,016 | **3,773** | 3,618 | **6,63×** |
| NV12 -> BGRA (`1920 × 1080`, шум) | `std::arch` AVX2 | 7,7551 | **1,5319** | — | **5,06×** |
| NV12 -> BGRA (`1920 × 1080`, градиент) | `std::arch` AVX2 | 6,3519 | **1,5165** | — | **4,19×** |

Модульные дифференциальные тесты `pixels` (с канареечной защитой границ строк) пройдены `6/6` как в режиме AVX2, так и в режиме `--features portable-pixels`.

### Параллельный расчёт стилей

```powershell
cargo test --release --locked -p ferrum_css bench_cascade_lanes --lib -- --ignored --nocapture --test-threads=1
```

Тест строит каталог из 1024 карточек, разбирает HTML и CSS, затем измеряет полный каскад для одного и того же дерева и индекса правил. Время включает планирование, запуск помощников и сбор результатов. Тест сверяет карту стилей с последовательным расчётом, меняет порядок запусков, пропускает два прогрева и выводит медиану и 90-й процентиль по 15 измерениям. Параметр `--test-threads=1` относится к тестовому раннеру.

Локальный прогон 21 декабря 2026 года на Core i7-9700 под Windows x64, 8197 вычисленных стилей.

| Потоки с учётом вызывающего | Медиана, мс | 90-й процентиль, мс |
| ---: | ---: | ---: |
| 1 | 22,43 | 23,75 |
| 2 | 12,03 | 12,94 |
| 4 | 6,80 | 8,11 |

На сохранённых HTML со встроенными стилями отдельно измерялся первый вызов `StyleCache::compute` с пустым кэшем и областью просмотра 1475 × 985. На каталоге Маркета (3088 стилей) медиана сократилась с 87,6 до 40,6 мс, на дереве страницы просмотра YouTube (3622 стиля) с 9,2 до 5,7 мс. Использовались локальные сборки `rustc -C opt-level=3 -C codegen-units=1`, три прогрева и 11 замеров. Время сети, выполнения сценариев, вёрстки и вывода на экран в эти числа не входит. Малые изменения и страницы с одним большим неразветвлённым поддеревом дают меньше возможностей для параллельной работы.

## 2. JavaScript VM (`examples/js_bench.rs`, до и после оптимизаций)

```powershell
cargo build --release --locked --example js_bench
python -X utf8 tools/js_compare.py --before target/qa-ferrum/handoff-base-20261214/js_bench-before.exe --browser 'C:\Program Files (x86)\Google\Chrome\Application\chrome.exe' --batch 8 --rounds 3
```

Все контрольные суммы совпали между `before` (SHA-256 `e95dc3e9...`), `after` (SHA-256 `6bddca1f...`) и Chrome `158.0.8127.108`.

| Задача (`--batch 8 --rounds 3`) | Ferrum до, мс | Ferrum после, мс | Дельта | Chrome 158 (V8), мс |
| --- | ---: | ---: | ---: | ---: |
| `object literals` | 50,1710 | **40,1360** | **−20,0% (1,25×)** | 1,3750 |
| `integer sum` | 4,9810 | **4,8150** | −3,3% | 0,3500 |
| `property writes` | 3,8120 | **3,7420** | −1,8% | 0,4625 |
| `byte stream` | 20,8420 | 20,8690 | +0,1% (шум) | 2,1875 |
| `dense array` | 4,7460 | 4,7790 | +0,7% (шум) | 0,6875 |
| `typed array` | 5,1270 | 5,1450 | +0,4% (шум) | 0,7250 |
| `indexed object` | 4,7020 | 4,7140 | +0,3% (шум) | 0,7125 |

## 3. Память, старт Windows GUI и длительные потоки

Замеры релизного `ferrum-browser.exe` v0.3.0 (`PE Subsystem = 2 / WINDOWS_GUI`, `0` консольных окон `ConsoleWindowClass`, запуск через `.lnk` + `ShellExecuteW` в изолированной папке):

- Холодный старт до видимого отрисованного окна: **`39,9 мс`**; тёплый старт: **`58,2 мс`**.
- Чистое закрытие `WM_CLOSE` для 22 процессов: **`159,9 мс`**, процессов-сирот: **`0`**.

| Число вкладок | Всего процессов (родитель + AppContainer) | Working Set, МиБ | Private Bytes, МиБ | Idle CPU, % |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 2 | 62,1 | 40,1 | 0,00 |
| 5 | 6 | 199,9 | 144,3 | 5,86 |
| 10 | 11 | 372,3 | 275,6 | 0,00 |
| 20 | 21 | 717,1 | 538,1 | 0,00 |

- **30-минутный локальный стресс-тест MSE + ABR** (`tests/media_playback.rs::media_source_thirty_minute_abr_eviction_seek_and_controls`): `920` парных сегментов (`1840` с видео AVC `320×240 <-> 640×480` + `1880` с аудио AAC), прокачано **`42 МиБ`**, удержано в RAM после скользящего `SourceBuffer.remove()` **`1909 КиБ` (`1,86 МиБ`)**, `0` ошибок, после `drop(rt)` удержано `0` Б.
- **96-МиБ кэш с `If-Range`** (`crates/ferrum_net/tests/cache_network.rs::large_96mib_ranges_if_range_eviction_restart_and_416`): виртуальный файл `96 МиБ`, передано `18 МиБ << 96 МиБ`, RAM-кэш ограничен `<= 16 MiB`, `0` сетевых запросов после перезапуска кэша.

## 4. Соответствие веб-стандартам (WPT и Test262)

### Проверка ранее пропущенных файлов Test262

На ревизии `e4a5a93b463b02653ce963c58c9fabbfaec528d3` в выборке для функций, стрелок, классов и Promise раньше пропускались 107 файлов. По [правилам Test262](https://github.com/tc39/test262/blob/e4a5a93b463b02653ce963c58c9fabbfaec528d3/INTERPRETING.md) тест с `negative.phase: parse` должен завершиться ошибкой до исполнения. В 96 файлах такой код упоминал `$DONE`. Теперь раннер проверяет ожидаемую ошибку парсера в обоих режимах и не загружает вспомогательные скрипты.

Остальные 11 файлов требуют `$262.createRealm()`. Каждый вызов создаёт в общей куче отдельное окружение с собственным глобальным объектом, конструкторами и прототипами. Оно наследует ограничения офлайн-раннера. `$262.evalScript()` выполняет скрипт в окружении, которому принадлежит этот метод. Интерфейс устанавливает только тестовый хост при включённом флаге Cargo `conformance`.

Повторная проверка 107 файлов дала 207 успешных запусков, из них 192 проверки синтаксиса и 15 проверок взаимодействия окружений. В расширенной выборке прошли все 20 417 режимов из 10 397 файлов без пропусков. Это та же выборка, в которой ранее проходили 20 210 режимов. Отдельно прошли 44 режима из 31 файла с `$262.evalScript`. Эти числа не описывают весь архив.

Для воспроизведения укажите путь к ZIP-архиву в переменной PowerShell `$archive`. Скрипт проверяет контрольную сумму архива.

```powershell
cargo build --locked --example test262
python tools/test262.py $archive --include-async --include-modules --suite language/expressions/function --suite language/expressions/arrow-function --suite language/statements/function --suite language/statements/class --suite language/expressions/class --suite built-ins/Promise
```

Чтобы повторить только пропуски, укажите в `$previous` путь к предыдущему TSV-отчёту. Параметр `--retry-skipped` выбирает строки с режимом `skip` и заново определяет применимые режимы по метаданным файлов. Если остались пропуски, команда вернёт ненулевой код. Исходный отчёт и результат должны храниться в разных файлах.

```powershell
python tools/test262.py $archive --retry-skipped $previous --include-async --include-modules --out target/retry.tsv
```

### Предыдущие прогоны и другие наборы

- **Официальный Test262** (ревизия `e4a5a93b463b02653ce963c58c9fabbfaec528d3`, `--include-async --include-modules`, Проход 1 `--steps 1000000` + Проход 2 `--retry-budget --steps 250000000`, `test262.exe` SHA-256 `c0eab4aa...`):
  - **Итого: `65 484 / 65 951` режимов (`99,29%`)** по `33 879` файлам (`311` файлов с host hook `$262.*` пропущены).
  - **16 из 20 разделов — 100,00%**: `Array (6097/6097)`, `Boolean (99/99)`, `Date (1214/1214)`, `Error (176/176)`, `Function (867/867)`, `JSON (328/328)`, `Map (403/403)`, `Math (654/654)`, `Number (678/678)`, `Object (6800/6800)`, `Promise (1456/1456)`, `Reflect (306/306)`, `Set (762/762)`, `Symbol (158/158)`, `WeakMap (279/279)`, `WeakSet (168/168)`.
  - Оставшиеся 4 раздела: `language/statements` `17923/17960` (`99,79%`), `language/expressions` `21225/21369` (`99,33%`), `built-ins/String` `2335/2437` (`95,81%`), `built-ins/RegExp` `3556/3740` (`95,08%`).
- **Точечные прогоны после исправлений соответствия ECMA-262 (ветка `fix/ecma-conformance`, 16.12.2026)**:
  - `language/eval-code` `452/452` (100%), `annexB/language` `763/763` (100%), `annexB/built-ins/String` `208/210` (2 `instruction budget`), `annexB/built-ins/RegExp` `106/110` (4 `instruction budget`), `built-ins/WeakRef` + `FinalizationRegistry` `148/148`, `language/statements/class/{elements,subclass}` `3373/3373`, `language/identifier-resolution` `22/22`, `language/types/reference` `45/45`, целевой parser-набор `1903/1915` (12 `instruction budget`, 0 семантических провалов).
  - Полный прогон 20 базовых разделов на ветке (без чужих незакоммиченных правок main): `64 752 / 65 951` (98,18% до ретрая; 944 `instruction budget`); новых семантических регрессий в целевых наборах не выявлено.
  - Известные ограничения: 12 режимов `language/literals/regexp` и BMP-escape-тестов упираются в `instruction budget`/архитектурное ограничение UTF-8 парсера для lone surrogate; 5 файлов `property-escapes/generated` расходятся из-за Unicode 18.0 у движка против Unicode 17.0.0 в сгенерированных тестах Test262; `staging/` и `$262.*` host hooks не прогонялись.
- **WPT (15 закреплённых наборов)**:
  - 100% PASS: `webstorage` (`25/25`, `1253/0`), `IndexedDB` (`210/210`, `1558/0`), `fs` (`20/20`, `229/0`), `storage/buckets` (`7/7`, `94/0`), `service-workers/cache-storage` (`11/11`, `151/0`), `streams` (`2/2`, `248/0`), `streams/writable-streams` (`15/15`, `191/0`), `streams/piping` (`13/13`, `230/0`), `streams/transform-streams` (`11/11`, `133/0`), `streams/readable-byte-streams` (`10/10`, `248/0`).
  - Частичные: `xhr` (`73/74`, `581/1` — единственный fail намеренный RFC 9110 CTL), `fetch/api/request` (`20/21`, `344/1`), `fetch/api/response` (`23/25`, `229/1`, `1` incomplete), `fetch/api/headers` (`12/14`, `235/58`), `streams/readable-streams` (`15/18`, `346/12`).
