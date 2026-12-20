# План ускорения JS-движка с SIMD и переноса на ARM64

> Первоначальный аудит от 16.12.2026 (`eef7c31`); актуализировано **17.12.2026** по состоянию `main` на коммите `bc80808` после выполнения этапов 0–3 ([PR №10](https://github.com/askidmobile/ferrum-browser/pull/10)–[PR №19](https://github.com/askidmobile/ferrum-browser/pull/19)). В приложении Б раздельно приведены итоговая приёмка на `bc80808`, историческая проверка после синхронизации и данные исходного аудита. Для поиска места правки приоритет имеет имя функции. Пути вида `vm/…`, `value/…`, `lexer.rs` даны от `crates/ferrum_js/src/`. Пути с `crates/`, `src/`, `tests/`, `docs/`, `tools/` и `examples/` даны от корня репозитория.

**Статус этапов 0–3 (§8).** Реализованы и приняты в `main` (`bc80808`):
- **Этап 0 (0.1–0.3):** зафиксирована база `15ef13d`, устранено расхождение `SeqDesc::defined` и добавлена матрица §4.5 ([PR №10](https://github.com/askidmobile/ferrum-browser/pull/10), `c5f4a19`), введён переносимый режим `ferrum_js/portable-kernels` / `ferrum_platform/portable-js-kernels`, изолированы сканеры и проверка AVX2 в `crates/ferrum_platform/src/js_kernels`, устранены все предупреждения на `aarch64-pc-windows-msvc` ([PR №11](https://github.com/askidmobile/ferrum-browser/pull/11), `4e33806`).
- **Этап 1 (A1–A11):** выполнены и подтверждены дифференциальными тестами §7.2, Test262 и тихими замерами §7.4 все кандидаты приоритета A — кодеки A7 ([PR №12](https://github.com/askidmobile/ferrum-browser/pull/12)), TypedArray A4–A6 ([PR №13](https://github.com/askidmobile/ferrum-browser/pull/13)), RegExp A8–A10 ([PR №14](https://github.com/askidmobile/ferrum-browser/pull/14)), UTF-16 A11 ([PR №16](https://github.com/askidmobile/ferrum-browser/pull/16)), блочные комментарии и JSON A1–A3 ([PR №17](https://github.com/askidmobile/ferrum-browser/pull/17)).
- **Этап 2 (ARM64 NEON):** выполнен аудит базового `--emit=asm` на `aarch64-pc-windows-msvc` (0/8 автовекторизованных сканеров) и добавлены 8 базовых ARMv8.0-A AdvSIMD NEON-сканеров в `crates/ferrum_platform/src/js_kernels/neon_aarch64.rs` с хост-доказательством nibble-маски на всех 65 536 комбинациях и проверкой `--emit=asm` ([PR №19](https://github.com/askidmobile/ferrum-browser/pull/19), `bc80808`). Нативное исполнение NEON-тестов и замеры скорости на ARM64 ожидают устройства/раннера ARM64 (заявлений об ускорении на ARM64 до нативных замеров нет).
- **Этап 3 (числовая VM — §4.6 и A12):** ABI и Win64 `global_asm!` числовой VM вынесены в `crates/ferrum_platform/src/js_vm` с SEH и panic-free `VmHelpers` ([PR №15](https://github.com/askidmobile/ferrum-browser/pull/15), `332def8`; в `crates/ferrum_js/src/` — **0** платформенно-зависимых конструкций), реализовано слияние хвостовых переходов A12 ([PR №18](https://github.com/askidmobile/ferrum-browser/pull/18), `98adaab`). На ARM64 и не-Win64 целях числовая VM остаётся на эталонном `exec_bytecode_portable` до нативной линковки и прохождения матрицы §4.5 по §4.6.
- **Открытый объём:** нативные тесты/замеры ARM64, порт ОС-подсистем (этап 4), релизные сборки по ОС (этап 5) и бэклог приоритетов B/C.

| Участок | Текущее состояние (`bc80808`) | Следующая задача |
|---|---|---|
| Числовая VM | ABI и Win64 `global_asm!` вынесены в `crates/ferrum_platform/src/js_vm` (PR №15), реализовано слияние хвостовых переходов A12 (`-54,82%` косвенных переходов, `+6,5–10,5%` на `js_bench`, `+96` Б `.text`, PR №18). В `ferrum_js/src/vm/numeric_vm.rs` — переносимый эталон `exec_bytecode_portable` с исправленным `SeqDesc::defined` (PR №10) и матрицей §4.5. | Нативный порт AArch64 `global_asm!` (и при необходимости SysV Intel Mac) только после линковки и прогона §4.5 на целевой ОС. |
| Сканеры JS и JSON | Все 8 сканеров (6 лексера включая A1 + `scan_json_ws` + `scan_json_string`) изолированы в `crates/ferrum_platform/src/js_kernels` (AVX2 `asm_x64.rs` + базовый ARMv8.0-A NEON `neon_aarch64.rs`, переключение через `KernelBackend::{Portable, Avx2, Neon}` и `portable-js-kernels`). В `ferrum_js` выполнены A1 (8-байтный SWAR), A2 (`quote` + `CTRL_ESCAPES`), A3 (`Reader::string` без повторного скана + строгий RFC 8259 `Reader::ws`). | Прогнать `direct_neon_kernels_verify_prefix_and_full_contracts` и замеры §7.4 на нативном устройстве ARM64. |
| TypedArray, кодеки и RegExp | Выполнены переносимые алгоритмы A4–A6 (`vm/binary.rs`, `vm/binary/operations.rs`), A7 (`ferrum_net/src/base64.rs`, `vm/binary/codec.rs`, `vm.rs`), A8–A10 (`regexp.rs`, `regexp/machine.rs`) — все подтверждены как KEEP без ручного SIMD в `ferrum_platform`. | Поддерживать дифф-тесты и регрессии; при необходимости возвращаться к бэклогу B/C по профилю. |
| Строки и DOM | Выполнено A11 (`value/string.rs` гибридный `utf16_len_str` с порогом 64 Б и автовекторизуемым SSE2/NEON-подсчётом + O(1) `JsString::utf16_len()` во всех горячих точках, 0 оставшихся `.encode_utf16().count()` в `ferrum_js/src`). | Поддерживать регрессии `encodeInto`/`KEY_BYTES`; бэклог B8/C при профильной необходимости. |
| ARM64 | `aarch64-pc-windows-msvc --workspace --all-targets` проходит с **0 предупреждений** в `default` и `portable-kernels`; `--emit=asm` подтвердил 8/8 чистых листовых NEON-ядер в `default` и 0 в `portable`. | Подготовить нативный комплект MSVC ARM64 / Linux ARM64 / Apple Silicon для линковки, исполнения тестов и замеров. |

### Сводка выполненных этапов 0–3 (PR №10–№19)

| Этап / ID | Pull Request | Merge SHA (`main`) | Итог и подтверждённый эффект (§7.4 на тихом хосте Windows x64) |
|---|---|---|---|
| 0.2 VM `defined` + §4.5 | [PR №10](https://github.com/askidmobile/ferrum-browser/pull/10) | `c5f4a19` | Исправлены `OP_LOAD_SEQ`, `OP_FORWARD_F64`, `OP_COMMIT_STORES` для `SeqDesc::defined` в `exec_bytecode_portable`; добавлена полная матрица §4.5 (36 опкодов, 9 `SEQ_*`, бюджеты, JS-регрессии). |
| 0.3 `portable-kernels` + изоляция | [PR №11](https://github.com/askidmobile/ferrum-browser/pull/11) | `4e33806` | Введены `ferrum_js/portable-kernels` и `ferrum_platform/portable-js-kernels`; вынесены AVX2-сканеры и `has_avx2()` в `ferrum_platform::js_kernels`; 0 предупреждений на ARM64; добавлены дифф-тесты §7.2 и тест `PAGE_NOACCESS`. |
| 1 / A7 Base64 и Hex | [PR №12](https://github.com/askidmobile/ferrum-browser/pull/12) | `620ba08` | Переносимый Rust (**KEEP**, ручной SIMD не требуется): `ferrum_net::base64` **1,5–17,8×** (`encode`/`decode`), `Uint8Array` `fromBase64` **20,5–24,2×** (2,5 ГБ/с), `fromHex` **8,8–11,1×**, `toHex` **2,1–3,0×**, `toBase64` **1,3–2,5×**, однопроходные `btoa`/`atob`. |
| 1 / A4–A6 TypedArray | [PR №13](https://github.com/askidmobile/ferrum-browser/pull/13) | `858edcb` | Переносимый Rust (**KEEP**, ручной SIMD не требуется): A4 конвертация **3–117×** (до **748×** на совместимых раскладках, 17–98 ГБ/с); A5 поиск **1,3–52,4×** (до **>39 000×** O(1) на непредставимых значениях, 0 регрессий на ранних совпадениях); A6 `reverse` **4,5–41,5×** (до 56 ГБ/с) и `toReversed` **2,6–17,4×**. |
| 1 / A8–A10 RegExp | [PR №14](https://github.com/askidmobile/ferrum-browser/pull/14) | `7cb26c6` | Переносимый Rust (**KEEP**, ручной SIMD не требуется): A8 `StartFilter` **1,5–24,2×** (до 27 ГБ/с, O(1) до **21 644×** для не-ASCII класса на ASCII); A9 жадный `Op::Scan` **2,9–220×** (O(1) до **24 345×** для `DotAll`); A10 `BackRef` **1,14–131×** (до 23 ГБ/с); 0 регрессий на ранних совпадениях и точный паритет бюджета. |
| 3.1 §4.6 Вынос VM ABI | [PR №15](https://github.com/askidmobile/ferrum-browser/pull/15) | `332def8` | ABI (`BcInst`/`SeqDesc`/`DeferredStore`/`VmHelpers`/`VmExecCtx`) и Win64 `global_asm!` с SEH вынесены в `crates/ferrum_platform/src/js_vm`; `vm/asm_x64.rs` заменён на нейтральный `vm/numeric_vm.rs`; **0** платформенно-зависимых токенов во всём `crates/ferrum_js/src/`. |
| 1 / A11 Длина UTF-16 | [PR №16](https://github.com/askidmobile/ferrum-browser/pull/16) | `c25a92f` | Переносимый Rust (**KEEP**, ручной SIMD не требуется): гибридный `utf16_len_str` (порог 64 Б + 64Б пропуск ASCII + безветвевой SSE2/NEON) даёт **8,8–25,8×** на не-ASCII (22–27,5 ГБ/с), **13,9–18,4×** на позднем не-ASCII (43,8–59,8 ГБ/с), **1,15–1,48×** на коротких ASCII-строках; убраны повторные обходы в DOM/encoding/keys. |
| 1 / A1–A3 Лексер и JSON | [PR №17](https://github.com/askidmobile/ferrum-browser/pull/17) | `62b6c4f` | **KEEP**: A1 блочные комментарии **1,1–16,3×** на AVX2 (до 36 ГБ/с, **4,1×** в `tokenize_js`) и **1,1–2,3×** в `portable-kernels` (8-байтный SWAR); A2 `quote` **3,6–99,9×** на AVX2 и **4,2–8,0×** в `portable-kernels` (**1,5–2,0×** на плотных escape); A3 `Reader::string` **1,5–5,6×** AVX2 / **1,05–1,55×** portable, `Reader::ws` **1,38–12,7×** на `>= 32` Б (28 ГБ/с) без регрессий на компактном/pretty JSON. |
| 3.2 / A12 Слияние VM | [PR №18](https://github.com/askidmobile/ferrum-browser/pull/18) | `98adaab` | **KEEP**: слияние хвостовых переходов `MOVE -> {MOVE, BACKEDGE}`, `ADD -> {ADD, MOVE}`, `(LT\|LE) -> TEST_EXIT` сократило косвенные переходы на **-54,82%** при `+96` Б кода (`.text`: `3 157 -> 3 253` Б) и ускорило все 7 числовых нагрузок `js_bench` на **+6,5–10,5%** (`1,069–1,117×`, 0% на контрольных нагрузках); добавлен тест терминаторов на `PAGE_NOACCESS`. |
| 2 / ARM64 NEON ядра | [PR №19](https://github.com/askidmobile/ferrum-browser/pull/19) | `bc80808` | 8 базовых ARMv8.0-A AdvSIMD NEON-сканеров в `crates/ferrum_platform/src/js_kernels/neon_aarch64.rs` + `KernelBackend::Neon` + исчерпывающий хост-тест nibble-маски (65 536 масок) + `--emit=asm` (8/8 листовых NEON-функций в `default`, 0 в `portable`). Нативное исполнение и замеры скорости на ARM64 ожидают железа ARM64. |

## Цель

Найти участки JavaScript-движка, где специализация для конкретного CPU даёт измеримый выигрыш. Для каждого участка указать место изменения, способ проверки семантики и метод замера. Предусмотреть Windows x64 и ARM64, Linux ARM64, macOS на Intel и Apple Silicon.

## 1. Границы работы

1. Ускорять измеренные участки. Для каждого кандидата A1–A12 в §5 есть место, гипотеза и проверки. Номера сохраняются при передаче задачи следующему агенту. Буква A означает готовность к эксперименту, размер выигрыша пока неизвестен.
2. Разделять три результата — более быстрый алгоритм на Rust, ускорение конкретного ядра на CPU и ускорение наблюдаемой операции JS. Сравнения для них разные (§7). Если обычный Rust уже даёт нужный результат, оставить одну реализацию.
3. Сохранить переносимый путь на всех пяти целях. Успешная проверка типов, генерация машинного кода, линковка, исполнение тестов и готовность браузера к выпуску отмечаются отдельно.
4. Соблюдать [AGENTS.md](../AGENTS.md) и [CONTRIBUTING.md](../CONTRIBUTING.md). Без внешних крейтов. Платформенно-зависимый код размещать только в `crates/ferrum_platform`. Ссылки на уже существующий asm в JS описывают исходную реализацию. При её переработке выделить платформенную часть по §4.1 и §4.6. Порт окна, сети, медиа и изоляции процессов — отдельная работа (§3, этап 4).

## 2. Отправная точка

### 2.1 Сборка

Стенд аудита — Windows x64, Intel Core i7-9700, `rustc` и `cargo` 1.100.0, LLVM 23.1.5. Установлены стандартные библиотеки для обеих целей Windows. В корневом `Cargo.toml` профиль release использует `opt-level = 3`, `lto = "thin"`, `codegen-units = 1`, dev — `opt-level = 2`. В `.cargo/config.toml` параметр линковщика `/STACK:8388608` задан только для `x86_64-pc-windows-msvc`. Глобального `target-cpu=native` в конфигурации проекта нет.

В `crates/ferrum_js/Cargo.toml` объявлены фичи `conformance` и `portable-kernels = ["ferrum_platform/portable-js-kernels"]`; в `crates/ferrum_platform/Cargo.toml` — независимые фичи `portable-pixels` и `portable-js-kernels`. Корневой пакет `ferrum-browser` включает `conformance` в dev-зависимости. Проверять и библиотеку отдельно (`-p ferrum_js --features portable-kernels`), и примеры с интеграционными тестами корневого пакета (`--features ferrum_js/portable-kernels`). Они могут собирать разные варианты `ferrum_js`.

### 2.2 Существующие ускорения

| Где | Что действительно исполняется (`bc80808`) |
|---|---|
| `lexer.rs`, `lexer/scanners.rs`, `crates/ferrum_platform/src/js_kernels{.rs,/asm_x64.rs,/neon_aarch64.rs}` | Шесть безопасных диспетчеров в `ferrum_js` сканируют пробелы, ASCII-идентификатор, строку, однострочный комментарий, шаблон и блочный комментарий (A1, с 8-байтным SWAR-эталоном), вызывая `ferrum_platform::js_kernels::try_scan_*_prefix` и дорабатывая хвост переносимым эталоном. Без `portable-js-kernels` на x86-64 от 32 Б при наличии AVX2 используются `asm!` в `asm_x64.rs`, на little-endian AArch64 от 16 Б — базовые NEON-интринсики в `neon_aarch64.rs`. |
| `vm/json.rs`, `crates/ferrum_platform/src/js_kernels{.rs,/asm_x64.rs,/neon_aarch64.rs}` | `scan_json_string` вызывает `ferrum_platform::js_kernels::try_scan_json_string` (AVX2 от 32 Б / NEON от 16 Б + скалярный хвост) с откатом на `scan_json_string_scalar`. `quote` (A2) копирует чистые участки через `scan_json_string` и статическую таблицу `CTRL_ESCAPES` (сохраняя ветку одиночных суррогатов `raw_units()`). `Reader::string` (A3) переиспользует уже найденный индекс `i` без повторного скана префикса, а `Reader::ws` использует 16-байтный скалярный префикс + `try_scan_json_ws_prefix` (строго `0x20`/`0x09`/`0x0A`/`0x0D` без VT/FF). |
| `vm.rs`, `vm/numeric_loop.rs`, `vm/numeric_vm.rs`, `crates/ferrum_platform/src/js_vm{.rs,/asm_x64.rs}` | Горячие числовые циклы проходят через `Plan` и байткод (`try_run_bytecode`). ABI-структуры и статическая Win64 `global_asm!`-машина с SEH и слиянием хвостовых переходов A12 вынесены в `crates/ferrum_platform/src/js_vm` (§4.6) и включаются на Windows x86-64 без `portable-kernels`/`portable-js-kernels` (независимо от AVX2). На ARM64, остальных целях и в переносимом режиме исполняется `exec_bytecode_portable` в `vm/numeric_vm.rs` (на том же байткоде, без отката на `Plan::one`). |
| `vm/binary.rs`, `vm/binary/operations.rs`, `vm/binary/codec.rs`, `crates/ferrum_net/src/base64.rs`, `regexp.rs`, `regexp/machine.rs`, `value/string.rs` | Переносимые алгоритмические ускорения этапа 1 без `unsafe` и без платформенных веток: специализация 100 пар конвертации TypedArray, 64-битный SWAR-поиск и 16-байтный разворот (A4–A6); блочные Base64/Hex-кодеки и однопроходные `btoa`/`atob` (A7); `AsciiSet` для `StartFilter` и `Op::Scan`, срезовое `BackRef` (A8–A10); гибридный 64-байтный `utf16_len_str` и O(1) `JsString::utf16_len()` (A11). |
| `crates/ferrum_platform/src/pixels.rs` и `pixels/asm_x64.rs` | Отдельная диспетчеризация растеризации. Фича `ferrum_platform/portable-pixels` не зависит от `portable-js-kernels`; `docs/BENCHMARKS.md` §1 даёт образец проверки результатов. |

### 2.3 Что показывает `js_bench`

`examples/js_bench.rs:8–47` вызывает `eval_script(setup)` и `parse_script(source)` до таймера. Внутри замера — `eval_parsed` и проверка числового результата. Девять нагрузок охватывают числовые циклы, индексацию ASCII, сборку строк, доступ к массивам и объектам. Они не меряют скорость лексера, JSON, RegExp, кодеков и методов TypedArray из A4–A6. По ним нельзя установить причину разрыва с Chrome. Для A1–A11 нужны отдельные нагрузки, для A12 — ещё и подтверждение, что сработал нужный обработчик.

К семи исходным задачам добавились `indexed ASCII` и `append characters`. Проверять набор через `js_bench --workloads`. В таблице сохранены данные старого запуска для семи общих нагрузок с batch 8. Сборка могла отличаться от текущего дерева. Значения Chrome из `docs/BENCHMARKS.md` относятся к другому прогону. Эти числа служат только для ориентира.

| Задача | Ferrum, мс | Chrome 158, мс |
|---|---:|---:|
| byte stream | 5,031 | 2,1875 |
| integer sum | 1,898 | 0,3500 |
| dense array | 1,566 | 0,6875 |
| typed array | 1,510 | 0,7250 |
| indexed object | 1,504 | 0,7125 |
| object literals | 16,902 | 1,3750 |
| property writes | 1,116 | 0,4625 |

## 3. Матрица целей

### 3.1 Что проверено

| Цель | Triple | Состояние на стенде (`bc80808`) | Следующая проверка |
|---|---|---|---|
| Windows x64 | `x86_64-pc-windows-msvc` | Прошла полная приёмка на `bc80808` в `default` и `portable-kernels` с **0 предупреждений**: workspace 1 203/1 202 + `tab_processes` 18/18, `ferrum_js --release` 125/125, WPT `IndexedDB` 210/210 (1 558 подтестов), Test262 11 774/11 954 (0 расхождений и 0 новых лимитов vs `15ef13d`), `js_bench` ускорен на 5,3–9,7% по 8 из 9 нагрузок (приложение Б). | Поддерживать прогоны при новых PR по бэклогу B/C. |
| Windows ARM64 | `aarch64-pc-windows-msvc` | `cargo check --locked --workspace --all-targets` проходит с **0 предупреждений** в `default` и `portable-kernels`; `--emit=asm` подтвердил 8/8 чистых листовых NEON-ядер в `ferrum_platform` (`default`) и 0 в `portable`. | Установленный комплект MSVC 14.44.35207 имеет `Hostx64` и библиотеки только для x86/x64. Подготовить комплект MSVC ARM64, слинковать, выполнить `direct_neon_kernels_verify_prefix_and_full_contracts` и замерить скорость на реальном Windows ARM64. |
| Linux ARM64 | `aarch64-unknown-linux-gnu` | На стенде проверены параметры цели `rustc`; код NEON в `neon_aarch64.rs` использует только базовый ARMv8.0-A AdvSIMD. | Проверить библиотеку, затем workspace. Линковка с GNU toolchain и sysroot, нативные тесты NEON на Linux ARM64 или под QEMU (замеры скорости — только на нативном CPU). |
| macOS Apple Silicon | `aarch64-apple-darwin` | На стенде проверены параметры цели `rustc`; код NEON использует только базовый AdvSIMD без Apple-only расширений. | Линковка с macOS SDK, нативные тесты и замеры на Apple Silicon. |
| macOS Intel | `x86_64-apple-darwin` | Здесь проверены только параметры цели `rustc`. | Линковка с macOS SDK, тесты на Intel Mac. Отдельно проверить x86-сканеры и переносимую VM (`exec_bytecode_portable`). |

Первые две строки относятся к текущему дереву без будущих фич. Для Linux и macOS на этом стенде нет std соответствующих целей. План проверки для подготовленных машин приведён в приложении А. `cargo check` не запускает тесты и не подтверждает ABI или наличие рабочих драйверов.

### 3.2 Какие части браузера зависят от ОС

| Область | Фактическая граница |
|---|---|
| Окно, ввод, вывод, шрифты | `crates/ferrum_platform/src/lib.rs:307–328,524–547,650–665`, `headless.rs`, `windows.rs`, `d3d11.rs`. Вне Windows предусмотрено окно с буфером в памяти. Нативный интерфейс macOS/Linux требует отдельной реализации. |
| TLS и QUIC | `crates/ferrum_platform/src/lib.rs:565–592`, `quic_crypto.rs:43–82`. Вне Windows подключение возвращает `Unsupported`. Сохранить явную ошибку до появления проверенного провайдера TLS. Подмена HTTPS открытым TCP недопустима. |
| Звук и видео | `crates/ferrum_platform/src/media.rs:4–18,150–206`, `media/timer.rs:107`. Уже есть альтернативные определения `Decoder`, `AudioOutput` и таймера. Декодер не заявляет поддержку, открытие устройств возвращает ошибку. |
| Процессы и общая память | `crates/ferrum_platform/src/lib.rs:18–25`, `src/tab/worker.rs:1701–1736`. `sandbox`, `shm` и запуск процесса ограничены Windows. Есть потоковый `Renderer::start`. Его запуск не подтверждает изоляцию вкладок. |
| Стек | `crates/ferrum_platform/src/lib.rs:75–85`, `vm.rs:3743–3745`. Вне Windows `stack_is_low()` возвращает `false`, но остаются программные пределы глубины, в частности 96 вызовов вместо 2048. Стек потока вкладки задан отдельно через `thread::Builder` в `src/tab/worker.rs:1728`. |
| Изображения | `crates/ferrum_image/src/lib.rs:12,96,127`, `wic.rs`. Проверять возможности каждого декодера отдельно от наличия Windows Imaging Component. |

Все пять целей 64-битные, little-endian. Это упрощает перенос структур данных. Зависимости `ferrum_js` включают `ferrum_platform`, `ferrum_net`, `ferrum_media` и другие крейты, поэтому даже `cargo check -p ferrum_js --lib` проверяет часть платформенного кода. Описание абстракций в `docs/CROSS_PLATFORM_PORTING.md` не заменяет отчёт о сборке и запуске.

## 4. Контракт реализации

### 4.1 Диспетчеризация и переносимый режим

У каждой операции одна безопасная точка входа. В `ferrum_js` оставить семантику операции и переносимый эталон. Аппаратные ядра, проверки возможностей CPU и условную компиляцию x86-64/AArch64 сосредоточить в `ferrum_platform`. Сравнивать оба пути на одинаковых данных. При выборе пути учитываются цель, возможности CPU, длина и ограничения операции. Длина блока зависит от ширины элемента и алгоритма.

| Вариант | Сканеры и новые ядра JS | Числовой байткод |
|---|---|---|
| Обычная сборка | Подходящее ядро в `ferrum_platform::js_kernels` (`KernelBackend::Avx2` на x86-64 с AVX2 от 32 Б; `KernelBackend::Neon` на little-endian AArch64 от 16 Б) или переносимая функция | На Windows x64 статическая `global_asm!` в `ferrum_platform::js_vm` (с A12), на ARM64 и остальных целях `exec_bytecode_portable` в `vm/numeric_vm.rs` до приёмки порта для конкретной ОС |
| Фича `ferrum_js/portable-kernels` (включает `ferrum_platform/portable-js-kernels`) | Отключает все 8 аппаратных сканеров (6 лексера + `scan_json_ws` + `scan_json_string`, AVX2 и NEON): только переносимые функции JS (`active_scanner_backend() == KernelBackend::Portable`) | Отключает Win64 `global_asm!` VM: `exec_bytecode_portable` на всех целях с тем же построением `Plan` и `BcInst` (`!uses_native_vm()`) |
| Только `ferrum_platform/portable-js-kernels` (без `ferrum_js/portable-kernels`) | Отключает платформенные сканеры JS (`has_avx2() == false`, `has_neon() == false`, `Portable`), не затрагивая `portable-pixels` | Отключает `ferrum_platform::js_vm::has_native_x64_vm()` — `ferrum_js` также переходит на `exec_bytecode_portable` |
| Дифференциальные тесты обычной сборки | Эталон, диспетчер и прямой вызов каждого доступного ядра с выполненными предусловиями | Две независимые копии состояния, явное подтверждение вызова выбранного бэкенда |

- **Вызов переносимого режима:** для пакета `ferrum_js` — `cargo test --locked -p ferrum_js --features portable-kernels`; для корневого workspace/интеграционных тестов — `cargo test --locked --features ferrum_js/portable-kernels ...`; только для платформенных JS-ядер — `cargo test --locked -p ferrum_platform --features portable-js-kernels`.
- Проверка `has_avx2()`, `has_neon()`, `has_simd_scanners()`, 7 префиксных сканеров (6 лексера + `scan_json_ws`) и полный сканер `scan_json_string` (AVX2 и базовый NEON) изолированы в `crates/ferrum_platform/src/js_kernels{.rs,/asm_x64.rs,/neon_aarch64.rs}`; `ferrum_js` (`lexer/scanners.rs`, `vm/json.rs`, `vm/numeric_vm.rs`, весь `crates/ferrum_js/src/`) не содержит `global_asm!`, `asm!`, `std::arch`, `core::arch`, `target_arch`, `extern "win64"` и макросов обнаружения CPU. Наблюдаемость выбора бэкенда доступна через `ferrum_js::{KernelBackend, active_scanner_backend, select_scanner_backend, NumericVmBackend, uses_native_vm, active_numeric_vm_backend, is_portable_kernels}`.
- В `crates/ferrum_platform/src/js_vm{.rs,/asm_x64.rs}` и `crates/ferrum_js/src/vm/numeric_vm.rs` согласованы условия `not(feature = "portable-js-kernels")` / `not(feature = "portable-kernels")` для `try_exec_native`, `uses_native_vm` и `exec_bytecode`. Пропуск `try_run_bytecode` не допускается — переносимый режим исполняет тот же байткод через `exec_bytecode_portable`.
- Переносимый режим отключает ручную специализацию. LLVM и стандартная библиотека по-прежнему могут применять SIMD. Пиксели (`ferrum_platform/portable-pixels`) и другие зависимости имеют свои настройки. Если сетевой крейт будет вызывать ядра из `ferrum_platform` (A7, B12), предусмотреть для них переносимый режим и передать соответствующую фичу через зависимости. Не создавать обратную зависимость от JS.
- Для изменений алгоритма без архитектурной развилки сохранить старую функцию в тестах и сравнить две ревизии. Одна и та же новая функция в двух режимах не доказывает эквивалентность.

### 4.2 С чего начинать эксперимент

| Форма цикла | Первый эксперимент | Когда нужна специализация |
|---|---|---|
| S — счёт или преобразование | Rust с фиксированным типом, без `match` на каждый элемент. Посмотреть код в release. | Если остаётся узкое место, измерить специализацию с `target_feature`. Проверять каждый тип и длину отдельно. |
| E — первый или последний подходящий байт | Сравнить с имеющимся циклом и поиском из std, где представление позволяет. | Блочная маска при выигрыше на реальном распределении позиций остановки. |
| L — классификация по таблице | Сначала небольшая переносимая таблица. | Для перестановок доказать диапазон индексов и порядок выходных байтов. |
| F — повторение шаблона | Стандартный `fill` или цикл с известной шириной шаблона. | Только после проверки сгенерированного кода и замеров. |

Автовекторизация счётных циклов и `reverse()` для `u8` наблюдалась в отдельных пробах на стенде аудита. Проверять код реальной функции и место вызова с ThinLTO по §7.5. Результат для `u8` нельзя переносить на произвольный `position`, таблицу и ширину элемента.

### 4.3 Возможности CPU

Проверять `rustc --print cfg --target <triple>` и флаги конкретной сборки. Для установленного rustc без дополнительных флагов получена следующая выборка.

| Цели | Среди включённых `target_feature` | Решение |
|---|---|---|
| Windows x64 | `sse2`, `sse3` | Для AVX2 проверять `is_x86_feature_detected!("avx2")`. |
| macOS Intel | `sse2`, `sse3`, `ssse3`, `sse4.1` | Та же проверка AVX2. Windows ABI здесь неприменим. |
| Windows ARM64, Linux ARM64 | `neon` | Можно опереться на NEON в рамках этих целей. Дополнительные расширения проверять отдельно. |
| macOS Apple Silicon | `neon`, `aes`, `crc`, `lse`, `dotprod`, `fp16`, `sha2` и другие | Набор этой цели не переносить на другие ARM64-сборки. |

Ограничить макросы обнаружения возможностей соответствующим `cfg(target_arch = …)`. На AArch64 для дополнительных расширений использовать `std::arch::is_aarch64_feature_detected!` там, где они доступны. Если проверка недоступна или вернула `false`, выбрать переносимый путь. Не включать AVX2 глобально. SVE и AVX-512 вне текущего объёма. Условия вызова функций с расширениями заданы в [Rust Reference](https://doc.rust-lang.org/reference/attributes/codegen.html#the-target_feature-attribute).

### 4.4 Память и точность результата

- До `unsafe` проверить диапазоны источника и приёмника, произведения длины на ширину, смещения, доступность расширений и отсутствие недопустимого наложения. Не образовывать выровненные ссылки из произвольного `&[u8]`. Использовать невыровненные загрузки или доказать выравнивание. Полный блок читать и писать только внутри среза. Остаток обрабатывать переносимым кодом.
- Описать, что возвращает низкоуровневая функция. В `crates/ferrum_platform/src/js_kernels/{asm_x64.rs,neon_aarch64.rs}` префиксные сканеры обрабатывают только целые SIMD-блоки (`len & !31` для AVX2, `len & !15` для NEON), хвост заканчивает диспетчер в `ferrum_js`. `scan_json_string_avx2` и `scan_json_string_neon` уже включают скалярный хвост. Сравнивать полный результат после сборки префикса и хвоста. Не терять флаги, абсолютные смещения и первый стоп-байт.
- В `asm!` указать все изменяемые регистры. Применять `lateout` лишь после последнего чтения входов, `readonly` только без записей во внешнюю память, `nostack` только без использования стека и red zone. Не объявлять `preserves_flags` при изменении флагов. Правила приведены в [Rust Reference по inline assembly](https://doc.rust-lang.org/reference/inline-assembly.html).
- Для копирования, перестановки и определённого байтового формата сверять все биты, включая содержимое NaN и знак нуля. Для числовой VM оставить существующую проверку `to_bits()` на одном стенде. Для арифметики с нефиксированным NaN отдельно проверить `is_nan()` и видимые JS-эффекты. [Rust не гарантирует сохранение битов NaN после арифметики](https://doc.rust-lang.org/std/primitive.f64.html#nan-bit-patterns). Расхождение разобрать до приёмки, без общего допуска по погрешности.
- Для TypedArray сохранить little-endian в соответствии с `value.rs`. Кодеки, хеши и протоколы сохраняют собственный порядок байтов. Весь путь через `Storage` для разделяемых буферов, порядок доступов и существующие проверки изменяемости оставлять без изменений.

### 4.5 Числовая VM — устранение расхождения (выполнено в PR №10, `c5f4a19`; перенесено в `vm/numeric_vm.rs` в PR №15, `332def8`)

**Исходное расхождение было подтверждено изолированной проверкой и устранено в PR №10.** `Plan::try_run_bytecode` (ранее `try_run_asm_x64`) в `vm/numeric_loop.rs` заменяет нечисловые элементы снимка нулями. Поле `SeqDesc::defined` либо равно нулю (все элементы числовые), либо указывает на битовую карту числовых элементов. Нулевой бит запрещает брать подставленный ноль как JS-число. При возврате в кучу копируются только отмеченные позиции.

| Действие | Windows x64 в `crates/ferrum_platform/src/js_vm/asm_x64.rs` | Исправление в переносимом пути `vm/numeric_vm.rs` (PR №10) |
|---|---|---|
| `OP_LOAD_SEQ` для `SEQ_F64` | Проверяет бит и выходит через `EXIT_DEOPT`, если его нет. | Исправлено: `load_seq_elem` проверяет бит `seq_f64_is_defined` после валидации индекса и до чтения значения. |
| `OP_FORWARD_F64` | Берёт последнюю подходящую отложенную запись и проверяет карту только при промахе. | Исправлено: при промахе проверяет карту `defined`; при попадании возвращает отложенное значение даже для исходно пустого слота, не меняя карту до фиксации. |
| `OP_COMMIT_STORES` | Записывает `f64` и выставляет бит, если есть карта. | Исправлено: `store_seq_elem` обновляет бит в карте `defined` при фиксации записи. |

**Минимальное воспроизведение на Windows x64.** Для каждой строки взять новый снимок из девяти нулевых `f64`, карту `[0xFF, 0x00]`, `kind = SEQ_F64`, `budget_iters = 1`, `iters_done = 0`, `completion_reg = -1`. Заканчивать программу `OP_BACKEDGE` с переходом на 0. Перед отложенной записью выполнить `OP_CHECK_INDEX`, после проверок — `OP_COMMIT_STORES`. Для `OP_FORWARD_F64` использовать маску 1. Наблюдения при вызове двух исполнителей одного и того же модуля приведены ниже.

| Сценарий | Ожидаемое поведение и результат x64 | Текущий `exec_bytecode_portable` |
|---|---|---|
| `LOAD_SEQ` по индексу 7 | Число 0, `EXIT_BUDGET`, 1 итерация | Совпадает |
| `LOAD_SEQ` по индексу 8 | `EXIT_DEOPT`, 0 итераций | Число 0, `EXIT_BUDGET`, 1 итерация |
| Отложить запись 42 по индексу 7, читать 8 через `FORWARD_F64` | `EXIT_DEOPT`, позиция 7 не меняется | Читает 0, записывает 42 в позицию 7 |
| Записать 42 по индексу 8 с чтением через `FORWARD_F64` или без него | В снимке 42, карта `[0xFF, 0x01]` | В снимке 42, карта осталась `[0xFF, 0x00]` |
| После попадания по индексу 8 выполнить истинный `SIDE_EXIT` до фиксации | Прочитано 42, `EXIT_DEOPT`, снимок и карта не изменены | Совпадает |

**Порядок исправления для исполнителя этапа 0**

1. Сначала показать расхождение тестом с явным ожидаемым результатом. Создать независимые снимки и карты для двух запусков. Проверить индексы 0, 7, 8 и последний, все биты изменяемого байта, соседние байты и вариант `defined == 0`. Отдельно проверить обычный ноль с выставленным битом.
2. Прочитать пропущенный слот через `LOAD_SEQ` и через промах `FORWARD_F64`. Ожидать `EXIT_DEOPT` до фиксации текущей итерации. Затем проверить попадание, несколько записей по одному индексу, `COMMIT_STORES`, чтение после него и выход до фиксации. Сравнить число завершённых итераций, регистры, память, карту и значение завершения.
3. В `tests/js_numeric.rs` добавить JS-сценарии с массивом фиксированной ненулевой длины до 8192, прогревом дольше `WARMUP` (сейчас 12) и обращением к пропуску, `undefined` или строке после прогрева. Проверить побочные эффекты, `i in a`, значения и поведение при повторном исполнении только незавершённой итерации. Подтвердить вход в байткод. Ориентиры — обычный JS-путь и `Sequence::load/save` в `vm/numeric_loop.rs:131–175`. Сравнение двух одинаково ошибающихся реализаций недостаточно.
4. Исправить поведение переносимого пути отдельной правкой (**выполнено в PR №10**). Проверка `offset_of!(SeqDesc, defined) == 24` добавлена к проверкам раскладки (ныне в `crates/ferrum_platform/src/js_vm.rs`). После этого переносимый режим используется как эталон для всех дальнейших ускорений.

**Матрица перед любым новым обработчиком (реализована в `vm/numeric_vm.rs` в PR №10)**

- Расширен `run_both` в `vm/numeric_vm.rs` (общий конструктор независимых состояний и сверка всех результатов, включая память, карты `defined` и отложенные записи). На цели без второго исполнителя явно отмечается пропуск сравнения машинного пути.
- Сопоставить все 36 констант `OP_DONE…OP_RETURN` с таблицей переходов и эталоном. Для `MOVE`, `DIV`, `BIT_OR/XOR`, `DEC`, переходов и `SIDE_EXIT` добавить явные случаи. Включить обе ветви предикатов, `NaN`, бесконечности, ±0, субнормальные, границы ±2³¹, ±2⁶³ и сдвиги 0/31/32. Проверять `EXIT_FINISHED`, `EXIT_RETURN`, `EXIT_DEOPT` и `EXIT_BUDGET`.
- Для всех девяти `SEQ_*` проверить чтение и допустимую запись, `SEQ_U8_CLAMPED` через помощник, индексы −1, −0, дробные, `len−1`, `len`, NaN и бесконечности. Отличать допустимый индекс от медленного преобразования записываемого значения. Проверить `completion_reg` со значением −1 и с действующим регистром.
- Проверить бюджет на 1, 2, 4095, 4096 и 4097 итераций, прерывание между порциями, `step_budget`, `iters_done`, `last`, `flush` и отсутствие повторных записей. Внешний цикл в `vm/numeric_loop.rs:556–600` не вызывает байткод с нулевым бюджетом. Нулевой бюджет проверять на этом уровне.
- Генерировать только корректные завершающиеся программы с фиксированным seed. Безопаснее получать их из `Plan`. Не передавать случайные байты в `unsafe exec_bytecode`. Доказать корректность опкодов, переходов, регистров (<128), индексов констант, указателей, масок и прав записи. У каждой отложенной записи индекс должен быть проверен на всех путях до фиксации. В `vm/numeric_loop/compiler.rs:779–801` проверку может выполнить и чтение для составного присваивания. Сохранять предел `MAX_STORES` (8) и ограничивать циклы через `BACKEDGE`.

### 4.6 Порт `global_asm!` и ABI (вынос Win64 выполнен в PR №15, `332def8`; порты AArch64/SysV — будущая работа на целевых ОС)

Общие `BcInst`, `SeqDesc`, `DeferredStore`, `VmHelpers`, `VmExecCtx`, номера опкодов и Win64 `global_asm!`-исполнитель вынесены в `crates/ferrum_platform/src/js_vm{.rs,/asm_x64.rs}` (без зависимости от `ferrum_js`, с compile-time проверками размеров/смещений, Win64 SEH-директивами и передачей panic-free `extern "C"` помощников `fmod`/`pow`/`store_slow` через таблицу указателей). В `vm.rs`, `vm/numeric_loop.rs` и `vm/numeric_vm.rs` оставлен нейтральный вход `try_run_bytecode` и переносимый исполнитель `exec_bytecode_portable`. Байткод остаётся данными без RWX-памяти. Для новых портов (AArch64 / SysV Intel Mac) действуют следующие требования:

| Цель | Что обязан проверить исполнитель |
|---|---|
| Windows x64 | Входной `ctx` в `rcx`, помощники `extern "win64"`, 32 байта shadow space и выравнивание стека перед вызовами. У `store_slow(seq, idx, val)` третий параметр находится в `xmm2`. Проверить сохранение регистров и информацию для раскрутки стека по [Win64 ABI](https://learn.microsoft.com/en-us/cpp/build/x64-calling-convention?view=msvc-170). |
| macOS Intel | Оставить переносимую VM до измеренного обоснования порта. Для отдельного SysV-варианта проверить `ctx` в `rdi`, передачу всех аргументов помощников через `extern "C"`, сохранность регистров через `call`, символы и релокации Mach-O. `rsi` и `rdi` нельзя считать сохранёнными вызываемой функцией. `options(att_syntax)` задаёт альтернативный синтаксис явно. Флаг вывода листинга не исправляет ошибки ABI. |
| AArch64 | Общая основа — [AAPCS64](https://github.com/ARM-software/abi-aa/blob/main/aapcs64/aapcs64.rst). Для невариадических помощников использовать ABI цели, `ctx` в `x0`, сохранять используемые `x19–x28`, SP выровнять на 16 байт. Сохранить адрес возврата `x30` до первого `bl`. У `v8–v15` гарантировано сохранение только младших 64 бит. Оставить `x18` свободным, соблюдать правила кадра `x29`, не рассчитывать на red zone. Отдельно сверить [требования Windows ARM64](https://learn.microsoft.com/en-us/cpp/build/arm64-windows-abi-conventions?view=msvc-170) и [Apple ARM64](https://developer.apple.com/documentation/xcode/writing-arm64-code-for-apple-platforms). |

**Сравнение с нулём на AArch64.** После `fcmp dN, #0.0` значение ±0 даёт `EQ`, NaN даёт `VS` (unordered, Z=0). Для ложного числового значения нужны обе проверки `b.eq` и `b.vs` до изменения флагов. Для `<`, `<=`, `>`, `>=` и равенства проверить NaN с обеих сторон по [таблице условий Arm](https://developer.arm.com/community/arm-community-blogs/b/architectures-and-processors-blog/posts/condition-codes-4-floating-point-comparisons-using-vfp). Для преобразований сначала явно проверять конечность и границы по `fast_to_i32` и `check_index`. Перенос сравнения результата `cvttsd2si` с `i64::MIN` на `fcvtzs` не воспроизводит условия выхода.

До включения каждого варианта проверить объектный формат (COFF, ELF или Mach-O), таблицу переходов, сохранение регистров, возврат из `REM`, `POW` и `store_slow`, раскрутку стека и требования защиты косвенных переходов для данной сборки. Помощники не должны паниковать через границу ABI. Подключать вариант по паре архитектура/ОС только после линковки и выполнения матрицы §4.5 на этой цели. Проба синтаксиса для одной ОС этого не гарантирует.

### 4.7 Ориентиры для проверки инструкций

| Задача | x86-64 | AArch64 |
|---|---|---|
| A1–A3, A5, A8–A10 | Сравнения, объединение масок и `vpmovmskb`, затем первая или последняя позиция. Для JSON учитывать беззнаковый диапазон 0…31. | `vceqq_u8`, `vcltq_u8` и редукция. Проверить соответствие позиции байта и номера бита отдельным тестом. |
| A4 | Расширение со знаком или без. [`_mm256_cvtepi32_pd`](https://doc.rust-lang.org/core/arch/x86_64/fn._mm256_cvtepi32_pd.html) работает со знаковыми i32. Для Uint32 отдельно проверить верхнюю половину диапазона. | Например, расширение u32 до u64 и [`vcvtq_f64_u64`](https://doc.rust-lang.org/core/arch/aarch64/fn.vcvtq_f64_u64.html). Для младших битов — [`vmovn_u16`](https://doc.rust-lang.org/core/arch/aarch64/fn.vmovn_u16.html) и аналоги. Сдвиг перед сужением потеряет младшие биты. |
| A6, A7, A9 | [`_mm256_shuffle_epi8`](https://doc.rust-lang.org/core/arch/x86_64/fn._mm256_shuffle_epi8.html) переставляет байты отдельно в каждой 128-битной половине. Для полного разворота проверить порядок половин. | `vrev64q_*` с перестановкой групп или [`vqtbl1q_u8`](https://doc.rust-lang.org/core/arch/aarch64/fn.vqtbl1q_u8.html) для 16-байтной таблицы. |
| A11, A12 | Для A11 проверить векторизацию суммы. Для A12 считать реально устранённые косвенные переходы. | Применить те же критерии независимо от конкретных мнемоник. |

## 5. Кандидаты ускорения

### Приоритет A

Каждый пункт — самостоятельный эксперимент. Сначала добавить воспроизводимый пример, дифференциальный тест и замер текущей функции. Список наборов Test262 ниже относится к префиксам `--suite` внутри `test/`. Общая приёмка описана в §7.

**A1. Блочные комментарии (E)** — **Выполнено ([PR №17](https://github.com/askidmobile/ferrum-browser/pull/17), `62b6c4f`; NEON — [PR №19](https://github.com/askidmobile/ferrum-browser/pull/19), `bc80808`)** — `lexer.rs`, `lexer/scanners.rs`, `crates/ferrum_platform/src/js_kernels/{asm_x64.rs,neon_aarch64.rs}`.

- Искать ближайший из `*`, LF, CR, `0xE2`. Проверять закрытие `*/` и полные последовательности U+2028/U+2029 у границы блока в вызывающем цикле. Продвигаться на непродуктивной звёздочке или другом символе с префиксом `0xE2`. Считать переводы строки только до конца комментария, сохраняя прежний `had_nl`.
- Сравнить токены, `start/end`, `had_newline_before` и ошибку на незакрытом комментарии. Нужны `/**/`, `/***/`, `/*/`, CRLF, разделители, `€`, перенос после закрытия и автоматическая вставка точки с запятой после `return`. Измерять токенизацию с короткими, длинными и отсутствующими комментариями. Наборы `language/comments`, `language/asi`, `language/line-terminators`, затем расширенный прогон §7.3.

**A2. Экранирование в `JSON.stringify` (E)** — **Выполнено ([PR №17](https://github.com/askidmobile/ferrum-browser/pull/17), `62b6c4f`)** — `vm/json.rs`, `quote_value`, `quote`, `quote_nonempty`, `CTRL_ESCAPES`.

- В `quote(&str)` использовать `scan_json_string` для копирования непустых промежутков через `push_str`. При остановке обработать ровно один специальный ASCII-байт и продвинуть позицию. Ветка `raw_units()` в `quote_value` продолжает обрабатывать одиночные суррогаты. Дополнительный asm на первом шаге не нужен.
- Сверить с исходным `quoted_char` кавычку, обратную косую черту, все C0, обычный `/`, U+2028/U+2029, UTF-8 на стыках, корректные пары и одиночные суррогаты. Проверить ключи и значения, пустые строки, частые и редкие escape-последовательности. Замерять и `quote`, и `JSON.stringify`. Запустить `built-ins/JSON` и `tests/engine_compatibility.rs::json_reviver_stringifier_and_invalid_input`.

**A3. Строки и пробелы в `JSON.parse` (E)** — **Выполнено ([PR №17](https://github.com/askidmobile/ferrum-browser/pull/17), `62b6c4f`; NEON — [PR №19](https://github.com/askidmobile/ferrum-browser/pull/19), `bc80808`)** — `vm/json.rs`, `Reader::ws`, `Reader::string`, `crates/ferrum_platform/src/js_kernels/{asm_x64.rs,neon_aarch64.rs}`.

- Использовать уже найденный `i` при переходе с быстрого пути. Один раз передать префикс `start..i` в `Wide::append`, сохранить `pos` и искать следующие промежутки после escape через тот же сканер. Сохранить позиции для reviver, ошибки и правила декодирования `\uXXXX`.
- Отдельно измерить `ws` на компактном и форматированном JSON. Допустимы ровно `20 09 0A 0D` в hex. Сканер пробелов JS принимает также VT и FF, напрямую применять его нельзя. Сверить некорректные пробелы, обрыв после обратной косой черты, C0, U+FFFD, суррогаты и `context.source`. Наборы как в A2.

**A4. Конвертация TypedArray (S)** — **Выполнено ([PR №13](https://github.com/askidmobile/ferrum-browser/pull/13), `858edcb`)** — `vm/binary.rs` (`copy_elements`, `construct_ta`), `vm/binary/operations.rs` (`slice`, `set`), `value.rs`.

- Вынести выбор пары типов за цикл. Сначала специализировать востребованные пары Number на локальных непересекающихся диапазонах. Одинаковые типы уже копируются байтами. Эталон конвертации — `read_elem` и `write_elem`. Целые используют `integer_bits` с усечением и переносом по модулю, `Uint8Clamped` — ограничение 0…255 и округление половин к чётному, `Float16` — прямой переход из f64. Неподдерживаемый блок обрабатывать прежним кодом.
- Сохранить порядок преобразования аргументов, вызова `Symbol.species`, повторной проверки длины, detached/immutable и исключений. При наложении [`set` берёт снимок источника](https://tc39.es/ecma262/multipage/indexed-collections.html#sec-settypedarrayfromtypedarray), а [`slice` копирует вперёд](https://tc39.es/ecma262/multipage/indexed-collections.html#sec-%typedarray%.prototype.slice). Пример для Uint8 — при источнике `[1,2,3,4]` и копировании первых трёх байтов на позицию 1 `set` даёт `[1,1,2,3]`, `slice` с возвращённым через species перекрывающимся видом даёт `[1,1,1,1]`. Сохранить последовательную ветку `slice`. Замена её на `copy_within` нарушит этот тест.
- У `TypedKind` **12 вариантов**. Проверять 12×12 пар на уровне публичной операции — 100 Number→Number, 4 BigInt→BigInt без f64 и 40 смешанных пар с `TypeError` при корректных прочих аргументах. Внутреннее числовое ядро проверять только на допустимых для него парах. Для `slice` выбрать целевой тип через species.
- Векторы — NaN, ±0, ±∞, 0.5/1.5/2.5/254.5/255.5, значения возле границ 8/16/32 бит, ±2³², субнормальные, `1.0004882812500002` для f16, предельные BigInt. Длины 0…70 и большие массивы. Произвольные сдвиги байтов допустимы для теста ядра, у JS-вида `byteOffset` кратен ширине элемента. Неверное выравнивание проверять как ошибку конструктора.

**A5. `indexOf`, `includes`, `lastIndexOf` (E)** — **Выполнено ([PR №13](https://github.com/askidmobile/ferrum-browser/pull/13), `858edcb`)** — `vm/binary/operations.rs`, `search`.

- Ускорять только поиск внутри допустимого диапазона после `fromIndex` и пересчёта `live`. Искомое значение не приводить к типу элемента. Сверять точную представимость для целых и f16/f32 либо сравнивать расширенные значения. Проверить `new Uint8Array([1])` с 257 и `new Float32Array([0.1])` с числом 0.1. Проверка BigInt остаётся до поиска.
- ±0 равны. Только `includes(NaN)` ищет NaN. Для `lastIndexOf` искать последнее совпадение. Проверить дубли на границе блока, пустой диапазон, отсутствие аргумента и явный `undefined`, отрицательные и бесконечные `fromIndex`, уменьшение или отсоединение буфера в `valueOf`, `includes(undefined)` при `live < n`. Измерять раннее, позднее и отсутствующее совпадение.

**A6. `reverse` и `toReversed` (S)** — **Выполнено ([PR №13](https://github.com/askidmobile/ferrum-browser/pull/13), `858edcb`)** — `vm/binary.rs`, `reverse`.

- Проверить специализации для ширины 1/2/4/8 байт. Переставлять элементы целиком без перестановки байтов внутри, например через срез массивов байтов фиксированной длины. Сохранить исходную ветку копирования для `toReversed`. Проверять нулевую и нечётную длину, центральный элемент, границы вида, исходный буфер, знак нуля и разные битовые представления NaN.
- Для A4–A6 запускать `tests/js_numeric.rs`, `tests/engine_compatibility.rs`, `built-ins/TypedArray`, `built-ins/TypedArrayConstructors`, `built-ins/ArrayBuffer`. Для тестов общих буферов добавить `built-ins/SharedArrayBuffer`. Измерять стоимость копирования отдельно от перестановки.

**A7. Base64 и hex (L)** — **Выполнено ([PR №12](https://github.com/askidmobile/ferrum-browser/pull/12), `620ba08`)** — `crates/ferrum_net/src/base64.rs`, `vm/binary/codec.rs`, `vm.rs` (`atob`/`btoa`).

- Разделить задачи по контракту. Сетевой `decode` принимает оба алфавита и пропускает `=` без учёта позиции. `atob` предварительно валидирует строку. `Uint8Array.fromBase64/setFromBase64` имеют собственные алфавиты, хвосты и правила ошибки. Не заменять три декодера одним без сохранения их внешних проверок.
- Сначала измерить выбор алфавита при записи вместо двух `replace`, однопроходную проверку Latin-1 в `btoa`, генерацию hex в заранее выделенный буфер. Специализировать только полные корректные блоки с достаточной ёмкостью выхода. На особом символе продолжить с начала необработанной группы скалярно, без повторной записи.
- Проверить векторы [RFC 4648](https://www.rfc-editor.org/rfc/rfc4648#section-10), длины 0…100, оба алфавита, пробелы, `omitPadding`, политики `loose`, `strict`, `stop-before-partial`, лишние биты, нечётный hex, символы вне Latin-1 и предел `MAX_CONCAT`. Для `setFrom*` сверять `read/written`, частичный результат при ошибке, нетронутый суффикс и resize/detach в геттерах опций. Запускать `built-ins/Uint8Array`, `tests/js_numeric.rs::uint8_codecs_check_partial_chunks_and_typed_view_bounds`, `tests/engine_compatibility.rs::legacy_codecs_handle_utf16_and_reject_invalid_base64` и тесты `ferrum_net` при изменении сетевого крейта.

**A8. RegExp, пропуск неподходящих начал (E)** — **Выполнено ([PR №14](https://github.com/askidmobile/ferrum-browser/pull/14), `7cb26c6`)** — `regexp/machine.rs`, `Program::start_filter`, `Matcher::find`.

- Фильтр уже реализован. При `sticky` пропуск запрещён. В остальных случаях `StartFilter::Beginning` ограничивает поиск началом текста, а `StartFilter::Ascii` проверяет два 64-битных слова маски. Следующий эксперимент — поиск одного байта для одноэлементной маски или блочная классификация на ASCII. Для `Input::Mapped` сохранить остановку на коде ≥128.
- Сохранить `pos..limit` с ограничением `remaining / miss_cost + 1` и `tick(skipped * miss_cost)`. Сравнивать варианты на том же бюджете, в том числе при раннем совпадении и длинном промахе. Расширить `skipping_rejected_starts_preserves_the_work_limit` и `filtered_and_unfiltered_search_have_identical_captures_and_offsets` на границы блоков.

**A9. RegExp, жадный `Op::Scan` (E, L)** — **Выполнено ([PR №14](https://github.com/askidmobile/ferrum-browser/pull/14), `7cb26c6`)** — `regexp/machine.rs`, `regexp.rs`.

- Начать с таблицы для простых классов на ASCII, построенной через текущий `class_item_matches` с теми же `Mode` и отрицанием. Измерить компиляцию и повторное выполнение раздельно. Для сложных множеств, Unicode и обратного направления сохранить прежний путь до отдельных тестов.
- Помимо внешнего `tick(1)` за опкод есть `tick(1)` за каждую попытку и плата за класс `items.len()`, иногда `set.cost()`. Включить неуспешную попытку на несовпадении или конце текста. При достижении `max` её нет. Ограничить объём поиска оставшимся бюджетом. Если полный блок нельзя оплатить, продолжить старым циклом с той же позиции. Сохранить `min`, направление, стек `choices`, `trail` и точки возврата.

**A10. RegExp, обратные ссылки (E)** — **Выполнено ([PR №14](https://github.com/askidmobile/ferrum-browser/pull/14), `7cb26c6`)** — `regexp/machine.rs`, `Node::BackRef`, `regexp.rs`.

- На ASCII сравнивать срезы через `==` или `eq_ignore_ascii_case` после проверки границ. Сохранить выбор участвующей группы, пустые и отсутствующие захваты, направление и порядок `tick(indices.len())`, `tick(count)`. У `Mapped` хранятся тройки смещений и значения. Сравнивать можно только значения по правилам `chars_eq`. Побайтовое сравнение троек не подходит.
- Для A8–A10 запускать `tests/js_regexp.rs`, `built-ins/RegExp` и `built-ins/String`. Сравнивать с прежним алгоритмом результат, позиции UTF-16, захваты, `lastIndex`, отказ по бюджету и его остаток. Проверить `\1`, `\k<name>`, lookbehind, пустые матчи, `i`, `u`, `v`, `y`, смену направления, длинный успешный префикс и провал в конце. Сверять поведение `RegExp.test` и `exec` с учётом `RegExp.lastMatch`, `RegExp.$1` и контекста совпадения. В тестах дополнительно отключать фильтр для проверки самого фильтра.

**A11. Длина в единицах UTF-16 (S)** — **Выполнено ([PR №16](https://github.com/askidmobile/ferrum-browser/pull/16), `c25a92f`)** — `value/string.rs`, `vm/strings.rs` и все места подсчёта (0 оставшихся `.encode_utf16().count()` в `ferrum_js/src`).

- Для готового `JsString` использовать `utf16_len()`. `Long` уже хранит длину, `Wide` хранит исходные единицы. Проверить `vm/objects.rs:186`. Для валидного `&str` измерить общий счётчик — число байтов вне `0x80..=0xBF` плюс число байтов ≥ `0xF0`. Сравнить вариант с предварительным `is_ascii()` и без него. На коротких строках проверить стоимость второго прохода.
- Места повторного подсчёта — `encoding.rs:59–68` (`encodeInto`, только записанный префикс), `web_apis.rs:2091,3655–3657,3842`, `dom_traversal_range.rs:56,979–990,1033,1163,1183,1298,1347`, `dom_traversal_range/geometry.rs:249`, `parser.rs:183`, `validity.rs:165`, `structured/keys.rs:35,66–67`. Подключать по результатам профиля. Сохранить проверку бюджета при создании ключа.
- Сравнить с `encode_utf16().count()` на валидном UTF-8, с `raw_units().len()` при одиночных суррогатах. Проверить BMP, дополнительные плоскости, U+FFFD, смешанные строки и границы буфера `encodeInto`. Запускать `built-ins/String`, `tests/js_numeric.rs`, `tests/js_dom_queries.rs`, `tests/engine_compatibility.rs`.

**A12. Слияние обработчиков VM** — **Выполнено на Windows x64 ([PR №18](https://github.com/askidmobile/ferrum-browser/pull/18), `98adaab`)** после §4.5 и §4.6 (`crates/ferrum_platform/src/js_vm/asm_x64.rs`, `crates/ferrum_js/src/vm/numeric_vm.rs`).

- `vm/numeric_loop/compiler.rs` переводит `++/--` в сложение с дельтой. `vm/numeric_loop.rs` формирует `OP_ADD`, при необходимости `OP_COMMIT_STORES`, переносы `OP_MOVE` и `OP_BACKEDGE`. Пара `OP_INC + OP_BACKEDGE` в тестах `vm/numeric_vm.rs` создана вручную; по телеметрии `js_bench` слияние реализовано для `MOVE -> {MOVE, BACKEDGE}`, `ADD -> {ADD, MOVE}` и `(LT|LE) -> TEST_EXIT` (`-54,82%` косвенных переходов, `+96` Б `.text`).
- Измерить частоты соседних опкодов на реально исполняемых путях, отдельно от замера скорости. Например, проверить `MOVE + BACKEDGE` и `LT + TEST_EXIT`. Выбрать пару с подтверждённым числом попаданий. Не читать следующую инструкцию за терминатором. Сохранить адреса входа в отдельные обработчики, записи в регистры, статус, бюджет, проверки и границу фиксации итерации.
- Проверить матрицу §4.5 и `tests/js_numeric.rs`, в частности `numeric_side_exits_cannot_duplicate_effects_or_skip_observers`. Сопоставить обычный путь до и после на `js_bench` и на отдельном горячем цикле. Показать число срабатываний, размер кода и изменение времени без диагностических счётчиков.

### Приоритет B

Эксперимент B1 от 21 декабря 2026 года на Core i7-9700 проверил совместный поиск `eval`, `\u`, `arguments` и `target`. Прототип AVX2 сравнивал пары байтов на чётных и нечётных позициях, затем проверял совпадения целиком. Для фрагментов длиной 120 байт суммарное время поиска в 8,7 МБ текста снизилось примерно с 4,0 до 2,7 мс. В двух сериях с обратным порядком запуска медианы полного разбора трёх сценариев YouTube размером 1,07–8,72 МБ выросли примерно на 3–5 % (локальная сборка `ferrum_js` с `opt-level=1`). Этого результата недостаточно для включения ядра. В парсере сохранён исходный поиск. Для следующего эксперимента стоит измерить индекс для перекрывающихся диапазонов вложенных функций и повторить сравнение полных сценариев в release.

Возвращаться к этим местам по профилю. Для каждого эксперимента применять §7. Задачи в соседних крейтах передавать отдельно.

| ID | Место и эксперимент | Обязательные проверки |
|---|---|---|
| B1 | `parser.rs:167–177`, `function_source`. Измерить до четырёх поисков по исходному тексту. Попробовать единый индекс для вложенных функций. | Вложенные стрелки, `arguments`, `eval`, `\u`, `new.target`, объём индекса. `tests/js_scopes.rs`, `language`. |
| B2 | `regexp.rs:364–443`, `Input::new`. Оценить повторное построение `Mapped`, раздельное хранение значений и смещений или ограниченный кэш. | Ключ учитывает Unicode-режим и исходные единицы UTF-16. Проверить память, пары суррогатов и смещения. Тесты A8–A10. |
| B3 | `regexp/properties.rs:52–81`, `contains_point`, `folded`. Сравнить бинарный поиск диапазонов с двухуровневой картой BMP. | `\p{…}`, `\P{…}`, `iu`, `iv`, небазовые плоскости и размер таблиц. |
| B4 | `regexp.rs:502–543`, `expand_replacement`, `lexer.rs:739–786`, `try_read_regex`. Копировать участки до специальных символов. | `$$`, группы, экранирование, классы и разделители строк. `built-ins/String/prototype/replace`, `language/literals`. |
| B5 | `vm.rs:6803–6855`, `format_with_radix`. Для степеней двойки сравнить с прямым извлечением битов. | Дробные, большие и субнормальные значения, знак, округление. `tests/js_numeric.rs`, `built-ins/Number`. |
| B6 | `vm/binary.rs:445–510`, `sort` без компаратора. Оценить специализированный ключ для стабильной сортировки. Для отрицательных float простого xor знака недостаточно. | −0 перед +0, NaN в конце, равные элементы, BigInt, лимит размера. Сохранить отдельный путь пользовательского компаратора. |
| B7 | `value/slots.rs:178–205`, `get`, `get_with_index`, `get_mut`. Измерить поиск в малых наборах и частоту перехода к индексу. | Порядок ключей, обновления и удаление, `tests/js_object_keys.rs`, `tests/engine_compatibility.rs::enumeration_respects_attributes_symbols_indices_order_and_accessors`, `built-ins/Object`. |
| B8 | `vm/strings.rs:116–136`, `value.rs:60–62`. `trim` уже использует `js_space` и сохраняет исходные единицы UTF-16. Измерить пропуск ASCII-пробелов по краям перед общим предикатом. | U+FEFF, U+0085, одиночные суррогаты, `trim`, `trimStart`, `trimEnd`, `tests/js_regexp.rs`. |
| B9 | `url_api.rs:167–185,199–237`, `encode`, `decode_units`. Таблица разрешённых байтов, копирование диапазонов и hex без `write!`. | Различия URI/компонента, неверный UTF-8, `URIError`. Наборы `built-ins/encodeURI`, `built-ins/encodeURIComponent`, `built-ins/decodeURI`, `built-ins/decodeURIComponent`, `tests/url_and_forms.rs`. |
| B10 | `intl/collation/table.rs:140–151`, `intl/collation/keys.rs:89–116,233–238`. Измерить повторное построение ключа и стоимость ограниченного кэша. | Опции Collator, локаль, лимит работы и памяти. `tests/js_intl.rs`, `intl402/Collator`. |
| B11 | `multipart.rs:67–93`, `xhr/response.rs:54–73`. Ускорить поиск границы, конца заголовков и `<`. | Ложные совпадения, CRLF, лимиты, XML. `tests/web_requests.rs`, WPT `xhr`. |
| B12 | `crates/ferrum_net/src/digest.rs:112–186`. Проверить вклад SHA-256 и только затем SHA-NI или расширение `sha2`. | Доступность функций CPU, `digests_match_reference_vectors_and_both_padding_cases`, длины возле границ блока, тесты `ferrum_net`. |
| B13 | `fastnum.rs:165–226`, `eval_ops`. Проверить, окупается ли перевод чистых выражений в `BcInst`. Учесть уже существующее встраивание `NumCode` в `vm/numeric_loop/compiler.rs`. | Только после §4.5. Ошибки, бюджет, стоимость подготовки, `tests/js_numeric.rs`. |
| B14 | `value/fxhash.rs:28–47`, `write`. Оценить длинные ключи и несколько аккумуляторов. | Сначала проверить долю длинных ключей и распределение коллизий. Изменение хеша — отдельное решение. `tests/engine_compatibility.rs::custom_object_keys_do_not_collide_and_arrays_can_contain_cycles`, Map/Set. |
| B15 | `vm/binary/operations.rs:156–168`, `fill` шириной 2/4/8. Проверить повторение шаблона фиксированной ширины. | Проверки A4–A6, повторное чтение длины после аргументов. Перекрытие в `slice` оставить по A4. |
| B16 | `vm/numeric_loop.rs:331–517` и компилятор плана. Рассмотреть векторизацию независимых итераций `a[i] = b[i] op c[i]`. | Требуется доказательство независимости, включая разные виды одного буфера, порядок проверок, бюджет, прерывания и точную границу фиксации. Без переупорядочивания арифметики. |
| B17 | `crates/ferrum_wasm/src/vm.rs:391–1367`, `crates/ferrum_wasm/src/decoder.rs:961`. Отдельно профилировать диспетчер и часто соседствующие операции. | `tests/js_webassembly.rs` и тесты `ferrum_wasm`. Поддержка новых опкодов Wasm SIMD — отдельная функциональность. |

### Приоритет C

| Область | Где и что проверять до специализации |
|---|---|
| Числа | `value/bigint.rs:395–416` — умножение, переносы и переполнение. `value/float16.rs:4–39` — прямое округление f64→f16, тест на двойное округление. `vm/json.rs:160–196` — `fast_integer`, длина, ведущие нули, −0, переход к общему разбору. |
| Ключи | `indexed/key.rs:26–33,89–99,127–134`, `structured/keys.rs:35,66–67`. Проверить повторный обход UTF-16, порядок ключей и неизменность формата. `tests/indexed_db.rs`, WPT `IndexedDB`. |
| Кодировки | `crates/ferrum_net/src/url.rs:887–932`, `url_api.rs:272–321`, `file_reader.rs:131–139`. Не смешивать правила URL query, legacy escape, Base64 и бинарных строк. `tests/url_and_forms.rs`, `tests/web_requests.rs`. |
| Строки | `web_apis.rs:5912–5926` — `camel_to_kebab`, `vm/strings.rs:297–318` — смещения поиска, `intl.rs:334–348` — отображение цифр. Сравнить короткие строки, Unicode и локали. |

## 6. Что вынести за рамки SIMD

- `web_apis.rs:2880–2882` — `get_css_rule_list_prop` повторно получает и разбирает текст стиля. Проверить кэширование с корректной инвалидизацией при изменениях DOM.
- `crates/ferrum_wasm/src/shared.rs:304–319` — запись в разделяемую память. Не менять атомарность, порядок памяти и гарантию наблюдаемости записей в рамках ускорения JS.
- `vm.rs:6857–6878`, `vm/numbers.rs:34–46,120–132` — раздельно измерять кратчайшую строку числа и `toFixed` с заданным округлением. У них разные контракты.
- `vm.rs:870–1376` — сборка мусора. Сначала отдельно измерить обход графа, очистку и повторное использование памяти.
- `parser.rs:433–466` — распознавание ключевых слов. Посмотреть сгенерированный код и долю в профиле до изменения формата токена.

## 7. Проверка результата

### 7.1 Зафиксировать входные данные

Команды далее выполняются из корня репозитория в PowerShell на Windows x64. Для каждого эксперимента выбрать отдельный каталог в `target/`. Записать HEAD, состояние изменённых и новых исходников, версию инструментов, CPU, ОС, target, фичи, профиль и хеши бинарников. Если параллельно менялись другие исходники или нагрузки, снять сопоставимую базу заново. Не откатывать чужие изменения для получения базы.

```powershell
git rev-parse HEAD
git status --short
rustc -Vv
cargo -V
rustup target list --installed
$run = 'target/js-asm/A2-before'
$dir = "$run/default"
cargo test --locked --target-dir $dir -p ferrum_js --lib
cargo test --locked --target-dir $dir --test js_numeric --test js_regexp --test js_scopes --test js_scheduling --test js_dom_queries --test js_object_keys --test ecma_conformance --test engine_compatibility
cargo build --locked --target-dir $dir --example test262 --example wpt
Get-FileHash "$dir/debug/examples/test262.exe"
```

Этот блок работает до этапа 0. При работе из другой ревизии проверить состав тестов. Для варианта после изменения выбрать новый `$run`, например `target/js-asm/A2-after`. Проверять код выхода каждой команды сборки перед запуском бинарника.

### 7.2 Дифференциальные тесты и две сборки

- Для байтовых сканеров дифференциальная матрица реализована в `lexer/scanners.rs`, `vm/json.rs` и `crates/ferrum_platform/src/js_kernels.rs`. Перебираются все 256 значений на каждой позиции 0…64 в буфере из 96 байт, длины 0…96 и смещения начала 0…31, несколько стоп-байтов, все или ни одного, границы 15/16, 31/32, 63/64. Для JSON проверяются также ненулевой `start`, `start == len` и стоп до начала. Генерировать произвольные байты только для байтового API, строки — из валидного UTF-8 или через UTF-16 API.
- Тестировать флаги до и после первой остановки, остаток после последнего полного блока и короткие входы. Для записи добавить защитные байты с двух сторон, сверять весь буфер. Для чтения отдельно проверять отсутствие выхода за границы, например на буфере у недоступной страницы в подходящем тестовом окружении. Защитные байты сами по себе не обнаруживают лишние чтения.
- Использовать воспроизводимые случайные данные без сторонних зависимостей. При ошибке указывать seed, вход, позицию, режим и фактически выполненный путь. Диспетчер на неподходящем CPU может вызвать эталон второй раз. Проверять выбор пути тестовым индикатором или явным вызовом с соблюдением всех предусловий. Никогда не подделывать наличие AVX2. Для отрицательной ветви выбора достаточно подставить отсутствие возможности в тест выбора. На реальном CPU без AVX2 провести отдельную проверку бинарника.

После появления фичи повторить следующий блок для исходной и новой ревизии, изменяя `$run`. Если исходная ревизия ещё без фичи, для неё использовать §7.1. При ошибке разобрать причину и явно отметить непройденные проверки. Общий `--workspace` запускать при приёмке этапа.

```powershell
foreach ($mode in 'default','portable') {
    $dir = "$run/$mode"
    $local = @()
    $workspace = @()
    if ($mode -eq 'portable') {
        $local = @('--features','portable-kernels')
        $workspace = @('--features','ferrum_js/portable-kernels')
    }
    cargo test --locked --target-dir $dir -p ferrum_js @local
    if ($LASTEXITCODE) { throw "ferrum_js $mode" }
    cargo test --locked --target-dir $dir -p ferrum_js --release @local
    if ($LASTEXITCODE) { throw "release $mode" }
    cargo test --locked --target-dir $dir @workspace --test js_numeric --test js_regexp --test js_scopes --test js_scheduling --test js_dom_queries --test js_object_keys --test ecma_conformance --test engine_compatibility
    if ($LASTEXITCODE) { throw "integration $mode" }
    cargo test --locked --target-dir $dir --workspace --no-fail-fast -j 4 @workspace
    if ($LASTEXITCODE) { throw "workspace $mode" }
    cargo build --locked --target-dir $dir @workspace --example test262 --example wpt
    if ($LASTEXITCODE) { throw "examples $mode" }
    Get-FileHash "$dir/debug/examples/test262.exe","$dir/debug/examples/wpt.exe"
}
```

### 7.3 Test262 и WPT

**Test262.** `tools/test262.py:20–31,139–170,220–256` сверяет SHA-256 [закреплённого архива](https://codeload.github.com/tc39/test262/zip/e4a5a93b463b02653ce963c58c9fabbfaec528d3). При отсутствии локальной копии положить ZIP этой ревизии в указанный путь. Без `--suite` используется ограниченный `DEFAULT`. Для конкретной задачи задать наборы из §5, а для приёмки лексера, общего диспетчера и VM выбрать все шесть разделов архива. Останутся штатные пропуски раннера, их нужно учитывать отдельно.

Пример для одной сборки. Повторить с явным `$dir` для каждой собранной версии. Для расширенного прогона выбрать `$selection = 'all'`. Для другой выборки заменить список и метку. Не переиспользовать имена файлов разных прогонов.

```powershell
$dir = "$run/default"
$zip = 'target/qa-ferrum/standards/test262-e4a5a93b463b02653ce963c58c9fabbfaec528d3.zip'
$selection = 'json'
$suites = @('built-ins/JSON')
if ($selection -eq 'all') {
    $suites = @('built-ins','language','annexB','intl402','staging','harness')
}
$filters = @()
foreach ($suite in $suites) {
    $filters += @('--suite', $suite)
}
$prefix = "$dir/$selection"
$worker = "$dir/debug/examples/test262.exe"
python -B -X utf8 tools/test262.py $zip --worker $worker --include-async --include-modules @filters --steps 1000000 --out "$prefix-1m.tsv"
$firstExit = $LASTEXITCODE
if (Select-String -LiteralPath "$prefix-1m.tsv" -Pattern '\tinstruction budget$' -Quiet) {
    python -B -X utf8 tools/test262.py $zip --worker $worker --include-async --include-modules --retry-budget "$prefix-1m.tsv" --steps 250000000 --out "$prefix-retry.tsv"
    $retryExit = $LASTEXITCODE
}
```

- Код 1 возможен при непройденных тестах, пустой выборке или ошибке запуска. Проверить завершение, сводку, непустой TSV, логи и хеш worker. Разобрать `worker exit`, `worker timeout`, аварии и ошибки входных данных. Код возврата сам по себе не даёт оценки регрессии.
- Второй проход должен содержать ровно пары `(path, mode)` со статусом `instruction budget` первого. Заменять только их. Не складывать суммарные PASS двух проходов или пересекающихся наборов. Отдельно сравнивать новые исчерпания бюджета на первом проходе, даже когда повтор удался.
- Сравнить до/после в одинаковом режиме, затем default/portable одной ревизии. Список различий получить по приложению В. Не принимать потерю пройденного режима. Новые пропуски и изменение множества входов расследовать до сравнения. Не компенсировать регрессию улучшением в другом файле. Старая сводка `docs/BENCHMARKS.md` §4 относится к 20 разделам, не использовать её как универсальный порог.

**WPT.** `tools/wpt.py:29–45,304–347` без параметра `--suite` проверяет только IndexedDB. Выбирать затронутые наборы отдельно. Для A7 и B11 могут понадобиться `xhr`, `fetch/api/request`, `fetch/api/response`, для ключей — `IndexedDB`. Проверять список файлов, непройденные подтесты и `incomplete`. Штатный раннер использует локальные HTTP-источники и Window. Он не проверяет нативный TLS или все варианты Worker.

```powershell
$root = 'target/qa-ferrum/standards/idb'
python -B -X utf8 tools/wpt.py --runner "$dir/debug/examples/wpt.exe" --root $root --suite IndexedDB > "$dir/wpt-IndexedDB.tsv"
```

Если файлов для набора нет, указать локальный каталог соответствующей ревизии либо один раз использовать `--download` с отдельным `--root`. Раннер проверяет закреплённые манифесты `tools/wpt-*.sha256`.

### 7.4 Как измерять ускорение

| Вопрос | Что сравнить |
|---|---|
| Помогло ли изменение алгоритма? | Две ревизии на одном стенде с одинаковой конфигурацией, входами, нагрузкой и компилятором. Для первой точки собрать свежий бинарник до редактирования. |
| Помогло ли конкретное ядро? | Старый цикл, переносимая реализация, ядро и диспетчер в одном процессе. Отдельно — два режима текущей ревизии. Общий переключатель может отключать несколько ускорений одновременно. |
| Видно ли изменение пользователю JS? | Вызов соответствующей операции из JS с проверяемым результатом. Для лексера включить токенизацию в интервал. Для RegExp измерять отдельно компиляцию и поиск. `js_bench` использовать по границам §2.3. |

Микробенчмарк оформлять как `#[ignore]` тест по образцу `conversion_benchmark` из `ferrum_platform`. Использовать `Instant` и `black_box`, подготовить входы за пределами таймера, сверить результаты до замера и не дать компилятору удалить работу. Для изменяемых буферов восстанавливать одинаковые входы. Пример запуска после добавления теста — `cargo test --locked --release -p ferrum_js имя_теста -- --ignored --nocapture --test-threads=1`. Проверить, что фильтр действительно выбрал тест.

**Начальный протокол для каждого размера и распределения данных**

1. Проверить малые размеры, порог диспетчера ±1, 16, 256, 4096 и 1 048 576 байтов или элементов. Подписать единицы и состав входа. Использовать пустые входы, раннюю остановку и длинные проходы. Для вычислений считать время на операцию, для полных проходов также пропускную способность.
2. Прогреть обе версии, откалибровать длину серии и снять как минимум 9 пар с чередованием AB/BA на свободной машине. Сохранить сырые времена, медиану и квартильный размах. Сравнить с разбросом двух запусков неизменённой версии. Не запускать сборку или другие нагрузочные тесты параллельно замеру.
3. До изменения выбрать основную нагрузку и контрольные случаи. Принять ускорение, когда медиана парного выигрыша превышает измеренный шум и результат повторяется в независимой серии. При устойчивом проигрыше на типичных или коротких входах подобрать порог и повторить измерения. При неопределённом результате оставить простой путь, записать отрицательный результат. Не переносить проценты выигрыша с x64 на ARM64.

Пример для A12. Первую сборку выполнить на исходном дереве. Между командами меняется только исследуемая реализация. Проверить идентичность вывода `--workloads` и контрольных сумм, включая названия всех девяти задач.

```powershell
cargo build --locked --release --example js_bench --target-dir target/js-asm/A12-before
# После правки
cargo build --locked --release --example js_bench --target-dir target/js-asm/A12-after
$before = 'target/js-asm/A12-before/release/examples/js_bench.exe'
$after = 'target/js-asm/A12-after/release/examples/js_bench.exe'
Compare-Object (& $before --workloads) (& $after --workloads)
$browser = 'C:\Program Files (x86)\Google\Chrome\Application\chrome.exe'
python -B -X utf8 tools/js_compare.py --before $before --bench $after --browser $browser --batch 8 --rounds 5
```

`tools/js_compare.py` требует установленный Chromium-браузер. Подставить фактический путь. Если браузера нет, запускать оба `js_bench` напрямую с одинаковым `FERRUM_BENCH_BATCH=8`, чередовать порядок и сохранять вывод. Для решения по оптимизации сравнивать Ferrum до и после.

### 7.5 Проверка машинного кода

```powershell
$d = 'target/js-asm/listings'
foreach ($triple in 'x86_64-pc-windows-msvc','aarch64-pc-windows-msvc') {
    cargo rustc --locked --release --target-dir $d --target $triple -p ferrum_js --lib -- --emit=asm
    if ($LASTEXITCODE) { throw $triple }
    $listing = @(Get-ChildItem -LiteralPath "$d/$triple/release" -Recurse -File -Filter 'ferrum_js*.s')
    if ($listing.Count -eq 0) { throw "No assembly for $triple" }
    $listing.FullName
}
```

Использовать отдельный каталог для каждой версии и набора фич. На Cargo 1.100.0 этого стенда листинг оказался в `release/build/ferrum_js/<hash>/out/` внутри каталога цели. Найти символ конкретной функции или код вызывающей функции после встраивания. Проверить условие диспетчеризации, шаг цикла, обработку хвоста и отсутствие инструкций расширения на пути без него. `vpcmpeqb`, `vpmovmskb`, `cmeq` и `tbl` где-либо в файле не доказывают использование ядра. Для спорных случаев сверить дизассемблированный релизный бинарник после линковки. Путь исполнения подтверждать тестом, ускорение — измерением.

## 8. Этапы и передача работы

| Этап | Зависимость и объём | Статус и критерий завершения (`bc80808`) |
|---|---|---|
| 0.1 База | Выполнить §7.1, сохранить контрольные результаты затрагиваемых тестов и данные до изменения. Проверить доступные цели по приложению А. | **Выполнено.** Зафиксирована база `15ef13d` (Test262, WPT `IndexedDB`, `js_bench`, предупреждения ARM64 и список доступных целей). |
| 0.2 Корректность VM | Исправление `SeqDesc::defined` в `exec_bytecode_portable`, матрица §4.5 и регрессии в `tests/js_numeric.rs`. | **Выполнено ([PR №10](https://github.com/askidmobile/ferrum-browser/pull/10), `c5f4a19`).** Ожидаемое поведение проверено на байткоде и в JS; исправленный эталон служит базой сравнения. |
| 0.3 Переносимый режим | Фичи `ferrum_js/portable-kernels` и `ferrum_platform/portable-js-kernels`, вынос AVX2-сканеров и `has_avx2()` в `ferrum_platform::js_kernels`, устранение предупреждений ARM64 в `pixels.rs` и `ferrum_js`, дифф-тесты §7.2 и тест границ `PAGE_NOACCESS`. | **Выполнено ([PR №11](https://github.com/askidmobile/ferrum-browser/pull/11), `4e33806`).** Обе сборки §7.2 выбирают ожидаемые пути и проходят workspace; `aarch64-pc-windows-msvc` компилируется с 0 предупреждений в обоих режимах. |
| 1. Эксперименты | Все пункты приоритета A (A1–A11): тесты, профильные нагрузки, замеры двух режимов и решения KEEP/REJECT по §7.4. | **Выполнено ([PR №12](https://github.com/askidmobile/ferrum-browser/pull/12)–[PR №14](https://github.com/askidmobile/ferrum-browser/pull/14), [PR №16](https://github.com/askidmobile/ferrum-browser/pull/16), [PR №17](https://github.com/askidmobile/ferrum-browser/pull/17)).** Все A1–A11 подтверждены как KEEP (A4–A11 — чистый переносимый Rust, A1–A3 — переносимый путь + AVX2 в `ferrum_platform`). |
| 2. ARM64 | Аудит `--emit=asm` переносимого Rust и 8 базовых NEON-сканеров лексера/JSON в `ferrum_platform::js_kernels`. | **Реализовано и проверено по кросс-сборке и `--emit=asm` ([PR №19](https://github.com/askidmobile/ferrum-browser/pull/19), `bc80808`).** Базовый аудит: 0/8 автовекторизованных; добавлены 8/8 листовых базовых NEON-ядер (`default`), 0 в `portable`, хост-доказательство nibble-маски (65 536 масок). Нативное исполнение тестов и замеры скорости ожидают устройства/раннера ARM64. |
| 3. Машина | Вынос ABI/Win64 VM в `ferrum_platform::js_vm` (§4.6), A12 tail-dispatch fusion, порт AArch64 по ОС и при необходимости SysV Intel Mac. | **Частично выполнено (§4.6 — [PR №15](https://github.com/askidmobile/ferrum-browser/pull/15) `332def8`; A12 — [PR №18](https://github.com/askidmobile/ferrum-browser/pull/18) `98adaab`).** В `crates/ferrum_js/src/` — 0 платформенных конструкций; A12 ускорил 7/7 числовых нагрузок `js_bench` на `+6,5–10,5%`. Нативные AArch64/SysV-порты `global_asm!` остаются на `exec_bytecode_portable` до линковки и прохождения §4.5 на целевых ОС. |
| 4. Платформы | Независимый проект по §3.2 (окно, ввод, шрифты, TLS/QUIC, медиа, изоляция, `shm`). | **Открытый проект.** Выполняется отдельно от SIMD-ускорения JS с синхронизацией `docs/CROSS_PLATFORM_PORTING.md`. |
| 5. Релиз | Линковка, запуск и приёмка релизного браузера на каждой целевой архитектуре/ОС. | **Открытый проект** (приоритеты B и C остаются в бэклоге по профилю). |

**Разделение ответственности**

Каждое изменение проходит через PR по [AGENTS.md](../AGENTS.md). После успешного ревью актуального коммита и выполнения всех условий слить PR через GitHub и безопасно синхронизировать локальную копию.

- Общие манифесты, переключатель и модули диспетчеризации закрепить за одним исполнителем этапа 0. В одном файле работы делать последовательно или заранее разделить участки. A2 и A3 затрагивают `vm/json.rs`, A8–A10 — `regexp.rs` и `regexp/machine.rs`, A4–A6 — `vm/binary.rs` и `vm/binary/operations.rs`. Для A7 и A11 согласовать затрагиваемые места перед объединением с правками VM и DOM.
- Переносимые алгоритмы можно проверять без устройства ARM64. Отсутствие SDK на одном стенде не блокирует независимые задачи. Незакрытые проверки по ОС передать на подходящий стенд до включения соответствующего машинного пути.
- Для каждой передачи записать ID, границы изменения и затронутые файлы, состояние дерева, команды и окружение, реально выбранный путь, seed, отчёты до/после, новые или исчезнувшие сбои, результаты замеров с разбросом, решение и оставшиеся проверки. Файлы в `target/` локальные и игнорируются Git. В сообщении следующему исполнителю указывать также команды воспроизведения.

## Приложение А. Проверка платформ

На подготовленном стенде использовать уже установленные std. При необходимости добавить недостающие цели через `rustup target add <triple>` на машине сборки. Это отдельное изменение окружения. Для `rustc --print cfg` установка std не требуется.

```powershell
$targets = @('x86_64-pc-windows-msvc','aarch64-pc-windows-msvc','aarch64-unknown-linux-gnu','aarch64-apple-darwin','x86_64-apple-darwin')
$installed = @(rustup target list --installed)
foreach ($triple in $targets) {
    Write-Output $triple
    rustc --print cfg --target $triple | Select-String 'target_feature|target_endian|target_pointer_width'
    if ($triple -notin $installed) {
        Write-Warning "Missing std for $triple"
        continue
    }
    cargo check --locked --target $triple -p ferrum_js --lib -j 4
    $jsExit = $LASTEXITCODE
    cargo check --locked --target $triple --workspace --all-targets -j 4
    $workspaceExit = $LASTEXITCODE
    Write-Output "$triple ferrum_js=$jsExit workspace=$workspaceExit"
}
```

После этапа 0.3 повторить первую команду `cargo check` с `--features portable-kernels`, вторую с `--features ferrum_js/portable-kernels`. Зафиксировать каждый ненулевой код. На новых целях отдельно разбирать ошибки зависимостей JS, оболочки, примеров и тестов.

**Линковка и запуск.** На подходящем стенде явно выбрать одну цель. Пример для Windows ARM64 после установки библиотек MSVC ARM64 и Windows SDK. `--no-run` проверяет сборку тестов. Последнюю команду запускать на соответствующем хосте либо с настроенным runner.

```powershell
$triple = 'aarch64-pc-windows-msvc'
cargo build --release --locked --target $triple -p ferrum-browser
cargo build --locked --target $triple --example test262 --example wpt
cargo test --locked --target $triple -p ferrum_js --lib --no-run
cargo test --locked --target $triple -p ferrum_js --lib
```

- До переноса стека на Windows ARM64 проверить глубину рекурсии в основном потоке и отдельном потоке вкладки. Если нужен тот же резерв, отдельно добавить `[target.aarch64-pc-windows-msvc]` с `/STACK:8388608` в `.cargo/config.toml`, проверить заголовок PE и повторить тесты. Не повышать лимиты интерпретатора на основании одной успешной сборки.
- Для Linux ARM64 использовать нативный хост либо кросс-линковщик и sysroot. Для macOS собирать обе архитектуры с подходящим SDK, проверять каждую отдельно до возможного объединения через `lipo`. Эмуляция пригодна для функциональных проверок. Оценивать производительность на нативном CPU.
- При явном `--target` стандартный каталог примеров — `target/<triple>/debug/examples/`. Для Test262 и WPT передать фактические пути через `--worker` и `--runner`. На Linux и macOS убрать суффикс `.exe`. Конфигурация Cargo runner не распространяется на отдельные вызовы процессов из Python.

## Приложение Б. Проверки и ограничения

### Итоговая приёмка этапов 0–3 на `bc80808` (17.12.2026)

Полная сквозная приёмка на чистом `main` (`bc80808764ea00e21ff99c859a81e8e6bfaf85c6`) в сравнении с базой `15ef13d` на стенде Windows x64 (без модификации отслеживаемых файлов; раздельные каталоги в `target/js-asm/final-acceptance/`):

| Проверка | Результат на `bc80808` |
|---|---|
| Изоляция платформ (`crates/ferrum_js/src`) | `git grep -E 'global_asm!\|asm!\|std::arch\|core::arch\|target_arch\|extern "win64"\|is_x86_feature_detected\|is_aarch64_feature_detected'`: **0 совпадений** |
| Внешние крейты (`Cargo.lock`) | `git diff --stat 15ef13d..bc80808 -- Cargo.lock`: **пусто** (0 внешних зависимостей) |
| `cargo check --locked --target x86_64-pc-windows-msvc --workspace --all-targets` | **PASS, 0 предупреждений** в `default` и `--features ferrum_js/portable-kernels` |
| `cargo check --locked --target aarch64-pc-windows-msvc --workspace --all-targets` | **PASS, 0 предупреждений** в `default` и `--features ferrum_js/portable-kernels` (было 11 предупреждений на `15ef13d`) |
| `cargo test --locked --workspace --no-fail-fast` (`default`) | **1 203 passed, 0 failed, 69 ignored** (83 набора) + **`tab_processes` 18/18 passed** |
| `cargo test --locked --workspace --no-fail-fast --features ferrum_js/portable-kernels` | **1 202 passed, 0 failed, 69 ignored** (83 набора; `-1` ожидаемый x86-only AVX2-тест отключён в `portable`) + **`tab_processes` 18/18 passed** |
| `cargo test --locked -p ferrum_js --release` (`default` и `portable-kernels`) | **125 passed, 0 failed, 14 ignored** (lib `116+13`, `canvas_batches` `9+1`) в обоих режимах |
| WPT `IndexedDB` (`default` и `portable-kernels`, разные бинарники `wpt.exe`) | **210/210 файлов, 1 558 пройденных подтестов, 0 ошибок, 0 неполных** в обоих режимах (построчное совпадение TSV 210/210) |
| Test262, 11 разделов (`e4a5a93`, разные бинарники `test262.exe`) | **11 774/11 954 PASS** (**11 568/11 748** по 10 базовым разделам + `SharedArrayBuffer` 206/206): 10 быстрых разделов (`JSON` 328/328, `comments/asi/line-terminators` 367/367, `ArrayBuffer` 440/440, `Uint8Array` 140/140, `TypedArray` 2 890/2 890, `TypedArrayConstructors` 1 406/1 406, `String` 2 437/2 437, `SharedArrayBuffer` 206/206) прошли `1M + 250M retry` в **обоих** режимах (`default` и `portable-kernels`); `built-ins/RegExp` прошёл `1M` в **обоих** режимах (`2 844/3 740`, `default == portable`, 0 расхождений с `15ef13d`) и `250M retry` на `bc80808` в `default` (`3 560/3 740`, все 180 исходных сбоев — предсуществующие `property-escapes`; 250M retry в `portable-kernels` подтверждён в PR №14). **0 расхождений и 0 новых лимитов бюджета** относительно базы `15ef13d`. |

**Сквозной тихий замер `js_bench` (`15ef13d` vs `bc80808`, `FERRUM_BENCH_BATCH=8`, 9 чередующихся пар AB/BA + `tools/js_compare.py` с Chrome `158.0.8127.108`, 5 раундов, 0 расхождений `--workloads` и контрольных сумм):**

| Нагрузка | `15ef13d` AB/BA медиана (IQR), мс | `bc80808` AB/BA медиана (IQR), мс | Дельта медианы (парная) | `js_compare` (`bc80808` / `15ef13d` / Chrome), мс |
|---|---:|---:|---:|---:|
| `byte stream` | 4,747 (0,020) | 4,436 (0,020) | **-6,55%** (-6,45%) | 4,4770 / 4,7760 / 0,6000 |
| `integer sum` | 1,712 (0,004) | 1,592 (0,006) | **-7,01%** (-6,95%) | 1,6060 / 1,7170 / 0,3625 |
| `indexed ASCII` | 0,817 (0,015) | 0,742 (0,014) | **-9,18%** (-9,24%) | 0,7450 / 0,8200 / 0,1750 |
| `append characters` | 0,665 (0,003) | 0,630 (0,001) | **-5,26%** (-5,26%) | 0,6350 / 0,6660 / 0,3500 |
| `dense array` | 1,410 (0,043) | 1,277 (0,006) | **-9,43%** (-9,08%) | 1,2920 / 1,4130 / 0,3125 |
| `typed array` | 1,417 (0,028) | 1,279 (0,014) | **-9,74%** (-9,80%) | 1,2910 / 1,4370 / 0,3375 |
| `indexed object` | 1,381 (0,008) | 1,276 (0,014) | **-7,60%** (-7,75%) | 1,3050 / 1,4100 / 0,3125 |
| `object literals` | 17,803 (0,222) | 17,827 (0,117) | +0,13% (-0,22%) | 18,1950 / 18,0260 / 1,4000 |
| `property writes` | 1,043 (0,016) | 0,957 (0,004) | **-8,25%** (-8,21%) | 0,9670 / 1,0380 / 0,4625 |

**Оставшиеся ограничения стенда:** нативная линковка и исполнение на реальном железе Windows ARM64, Linux ARM64, macOS Apple Silicon и macOS Intel (включая нативный запуск `direct_neon_kernels_verify_prefix_and_full_contracts` и замеры ускорения NEON), а также проверка на x86-64 CPU без AVX2 (отрицательная ветвь выбора проверена тестом без подделки AVX2) и полный прогон всех оставшихся разделов Test262/WPT.

### Проверки после синхронизации (историческая база до PR №10)

База для сравнения — `9de3828`, проверяемая версия — `ce670ee`. Содержимое проверяемой версии совпадает с результатом слияния `eef7c31`. Оба прогона относятся к Windows x64 и обычной конфигурации. `portable-kernels` и ручная реализация ARM64 остаются задачами плана. Изменения DOM, строк и RegExp проверены на уровне поведения. Измерений выигрыша SIMD в этом прогоне нет.

| Проверка | Результат |
|---|---|
| `cargo check --workspace --locked` | Успешно на Windows x64. Проверка `--all-targets` для Windows ARM64 прошла с предупреждениями §3.1. |
| `cargo test --workspace --locked --no-fail-fast -j 4` | 1 119 тестов прошли по стандартным сводкам, 56 отмечены `ignored`. Отдельный процессный набор `tab_processes` прошёл 18/18. |
| WPT `IndexedDB` | 210/210 файлов, 1 558 успешно выполненных подтестов и 0 неполных файлов. |
| Test262, 18 выбранных разделов | До изменений — 10 092/10 292, после — 10 288/10 292. Улучшений — 196, новых сбоев — 0. В обоих прогонах пропущены 36 файлов с ограничениями окружения. |

Оба запуска Test262 вернули код 1. Четыре режима в `annexB/built-ins/RegExp` не проходят в обеих сборках. В `RegExp-leading-escape-BMP.js` и `RegExp-trailing-escape-BMP.js` при вычислении литерала через `eval` свойство `RegExp.source` теряет исходную одиночную суррогатную единицу UTF-16. Сравнение проверяет отсутствие новых сбоев и не означает полного прохождения набора.

Для воспроизведения использовать ZIP из §7.3. Собрать пример `test262` отдельно на каждой ревизии через `cargo build --locked --example test262 --target-dir <каталог>`. В `$dirs` указать пути к двум полученным каталогам, в порядке «база, новая версия». В этом сравнении был один проход с бюджетом 30 млн шагов на режим. Отчёты не складывать с итогами 20 разделов из `docs/BENCHMARKS.md` или с исходным аудитом ниже.

```powershell
# Указать каталоги двух сборок и архив из §7.3
$dirs = @('target/js-asm/sync-before','target/js-asm/sync-after')
$zip = 'target/qa-ferrum/standards/test262-e4a5a93b463b02653ce963c58c9fabbfaec528d3.zip'
$suites = @(
    "language/expressions/assignment",
    "language/expressions/compound-assignment",
    "language/expressions/logical-assignment",
    "language/expressions/assignmenttargettype",
    "language/expressions/coalesce",
    "language/expressions/exponentiation",
    "language/expressions/object",
    "language/statements/with",
    "language/eval-code",
    "annexB/language/eval-code",
    "built-ins/RegExp/prototype",
    "built-ins/RegExp/regexp-modifiers",
    "built-ins/RegExp/named-groups",
    "built-ins/RegExp/unicodeSets",
    "annexB/built-ins/RegExp",
    "built-ins/String",
    "built-ins/JSON",
    "built-ins/Object/keys"
)
$filters = @()
foreach ($suite in $suites) {
    $filters += @('--suite', $suite)
}
foreach ($dir in $dirs) {
    python -B -X utf8 tools/test262.py $zip --worker "$dir/debug/examples/test262.exe" --include-async --include-modules @filters --steps 30000000 --out "$dir/sync-30m.tsv"
    Write-Output "$dir exit=$LASTEXITCODE"
}
```

Для сравнения этих файлов в приложении В использовать префиксы `target/js-asm/sync-before/sync` и `target/js-asm/sync-after/sync` с параметром `30m`.

### Исходный аудит

Исходный аудит выполнен 16.12.2026 на отдельной локальной сборке с дополнительными изменениями JS и тестов. В таблице зафиксированы исторические результаты. Для PR и каждого эксперимента на `main` собирать и тестировать заново по §7. Рабочие каталоги, бинарники и отчёты не публиковать.

| Проверка | Результат |
|---|---|
| `cargo check --locked --target <triple> --workspace --all-targets -j 4` | Обе цели Windows завершились с кодом 0. На ARM64 — предупреждения из §3.1. |
| `cargo rustc … --lib -- --emit=asm` по §7.5 | Получены два листинга `ferrum_js`. Символ `ferrum_js_vm_exec_x64` есть на Windows x64 и отсутствует на Windows ARM64. |
| `cargo test --locked -p ferrum_js --lib` | Windows x64, dev — 67 прошли, 2 проигнорированы. Существующие тесты VM не покрывают расхождение §4.5. |
| Корневые интеграционные тесты | `js_numeric` 24/24, `js_regexp` 11/11, 16/16 дополнительных локальных DOM-тестов, 4 выбранных теста `engine_compatibility` про JSON, кодеки и строки прошли. |
| Test262 `built-ins/JSON` | 328/328 режимов при 1 000 000 шагов, 2 файла пропущены из-за host hook. |
| Test262 после повторного прохода по §7.3 | `built-ins/ArrayBuffer` 440/440, `built-ins/String` 2437/2437, `built-ins/TypedArray` 2890/2890, `built-ins/TypedArrayConstructors` 1406/1406, `built-ins/Uint8Array` 140/140, `built-ins/RegExp` 3560/3740. |
| WPT `IndexedDB` | 210/210 файлов, 1558 прошедших подтестов, 0 неполных файлов. |

**Итог по семи непересекающимся разделам Test262 — 11 201/11 381 режимов.** Пропущены 42 файла из-за host hook. Все 180 непройденных режимов относятся к `built-ins/RegExp/property-escapes`. Это исходные сбои именно этой сборки. Сравнивать поимённо, не исключать весь раздел. Для шести разделов помимо JSON повторены все 904 режима с `instruction budget`, из них 728 прошли, 176 завершились с ошибкой. Ещё 4 ошибки были на первом проходе.

В §4.5 приведены результаты исторической пробы с `rustc --test` на исходном `vm/asm_x64.rs` (ныне разделённом на `crates/ferrum_platform/src/js_vm` и `crates/ferrum_js/src/vm/numeric_vm.rs`). Заглушки для возведения в степень и целочисленных преобразований в этих сценариях не вызывались. Проба проверяет два исполнителя байткода, но не прохождение JS-программы через компилятор плана. Отдельно через обычный x64 worker проверены перекрытия `set/slice`, 144 сочетания типов для `set` на одном элементе, примеры A5 и два цикла с пропуском в массиве. Эти локальные проверки не входят в статистику Test262 и не заменяют постоянные тесты.

При исходном аудите небольшие локальные пробы проверяли синтаксис и генерацию кода. Они не входят в репозиторий и не нужны для проверок §7. Успешная сборка фрагмента AArch64 не гарантирует корректное сохранение `x30` при вызове помощника или соответствие остальным требованиям ABI.

Эти прогоны не подтверждают линковку или исполнение на ARM64, сборку на Linux/macOS, запуск на x86-64 без AVX2 и ускорение от будущих оптимизаций. Прогон всех разделов Test262, остальных наборов WPT и сравнение двух режимов предстоят на соответствующих этапах.

## Приложение В. Сравнение отчётов Test262

Указать два префикса файлов из §7.3 без окончания `-1m.tsv`. Для отдельного диагностического прогона из приложения Б установить `$budget = '30m'` и указать его префиксы. Команда сверяет состав повторного прохода и печатает изменения по ключу `(path, mode)`. Для сравнения режимов взять каталоги `default` и `portable` одной ревизии. Отсутствие различий не подтверждает полноту самого набора, поэтому сверить также число режимов, пропуски и логи запусков.

```powershell
$old = 'target/js-asm/A2-before/default/json'
$new = 'target/js-asm/A2-after/default/json'
$budget = '1m'
@'
import sys

def read(path):
    rows = {}
    with open(path, encoding="utf-8") as f:
        if f.readline().rstrip("\n") != "path\tmode\tstatus":
            raise SystemExit(f"Invalid header in {path}")
        for line in f:
            test, mode, status = line.rstrip("\n").split("\t", 2)
            key = (test, mode)
            if key in rows or not status:
                raise SystemExit(f"Invalid record in {path} {key}")
            rows[key] = status
    return rows

def report(prefix):
    rows = read(prefix + "-" + sys.argv[3] + ".tsv")
    limited = {k for k, v in rows.items() if v == "instruction budget"}
    if limited and sys.argv[3] == '1m':
        retry = read(prefix + "-retry.tsv")
        if retry.keys() != limited:
            raise SystemExit(f"Retry set mismatch for {prefix}")
        rows.update(retry)
    total = sum(k[1] != "skip" for k in rows)
    if not total:
        raise SystemExit(f"Empty run for {prefix}")
    print(prefix, sum(v == "PASS" for v in rows.values()), "/", total,
          "skipped", len(rows) - total, "budget-limited", len(limited))
    return rows, limited

before, a = report(sys.argv[1])
after, b = report(sys.argv[2])
for k in sorted(b - a):
    print("NEW BUDGET", *k, sep="\t")
for k in sorted(before.keys() | after.keys()):
    if before.get(k) != after.get(k):
        print(*k, before.get(k), after.get(k), sep="\t")
'@ | python -B -X utf8 - $old $new $budget
```
