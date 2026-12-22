# Журнал разработки Ferrum Browser

Репозиторий: `X:\BrowserRust` (ветка `main`, базовый HEAD `d8b3a5e` + рабочие изменения от 14 декабря 2026 года).
Окружение: Windows x64, `rustc 1.100.0`, `cargo 1.100.0`, `Python 3.12.5`, Chrome `158.0.8127.108`.

---

## Этап 0. Сохранность исходников и базовый уровень (2026-12-14)
- **Резервный снимок исходников**: `target/qa-ferrum/backups/handoff-snapshot-20261214/` (`552` файла + `manifest.sha256`; исключены `browser_data/`, `target/`, `.git/`, `telegram-ferrum/`, `pi-session-*.html`).
- **Базовые тесты**:
  - `cargo check --workspace --locked -j 4`: PASS (`0`)
  - `ferrum_net` (`--lib`: 58 passed, 3 ignored; `cache_network`: 1 passed; `http2`: 5 passed, 2 ignored; `http3`: 0 passed, 2 ignored; `site_boundaries`: 4 passed): PASS (`0`)
  - Интеграционные: `fetch_streaming` (`11/11`), `web_requests` (`14/14`), `streams` (`8/8`), `js_webassembly` (`8/8`), `tab_processes` (`16/16`): PASS (`0`)
- **Базовый WPT** (`target/qa-ferrum/handoff-base-20261214/wpt.exe`, SHA-256 `4157ac12916d634eef7d628a02104e24133c1ee7aa4f849c72c84529104fc012`):
  - `xhr`: `71/74` файлов, `566` passed, `16` non-passing, `0` incomplete (`overridemimetype-unsent-state-force-shiftjis` — 1 fail, `send-data-sharedarraybuffer` — 14 fails, `getresponseheader` — 1 fail на `\x0b\x0c`).
  - `webstorage`: `25/25` файлов, `1253/1253` passed (`6` multi-context fixtures excluded).
- **Эталонный `js_bench-before.exe`**: `target/qa-ferrum/handoff-base-20261214/js_bench-before.exe`, SHA-256 `e95dc3e9c9d4855e2d4fc722a2576e733b38b7b81974240221e213008b814b14`.

---

## Этап 1. Кодировки WHATWG (Shift_JIS, CJK, однобайтовые) — ЗАВЕРШЁН
- Добавлен генератор `tools/encoding_tables.py` с проверкой SHA-256 `encodings.json` и `indexes.json` (WHATWG CC0, лицензия в `crates/ferrum_net/src/charset/data/LICENSE.txt`).
- Реализованы модули `crates/ferrum_net/src/charset/{tables.rs,decoders.rs}`, обновлён `crates/ferrum_net/src/charset.rs` и `crates/ferrum_js/src/encoding.rs` (`new TextDecoder("replacement")` бросает `RangeError`).
- Поддержаны: `Shift_JIS`, `EUC-JP`, `ISO-2022-JP`, `GBK`/`gb18030` (включая 4-байтовые диапазоны), `Big5` (включая двухсимвольные указатели), `EUC-KR`, все 27 однобайтовых таблиц (включая `KOI8-R`, `KOI8-U`, `IBM866`, `Windows-1250..1258`, `ISO-8859-2..16`, `x-mac-cyrillic`), `x-user-defined`, `replacement`.
- **Проверка**: `cargo test --locked -p ferrum_net --lib` (`59 passed, 0 failed`), `cargo test --locked -p ferrum_js --lib` (`38 passed, 0 failed`), 0 предупреждений.

---

## Этап 2. Общая память WebAssembly (`shared: true`), `SharedArrayBuffer`, `Atomics`, `Worker` — ЗАВЕРШЁН
- Создан `crates/ferrum_wasm/src/shared.rs` с постраничным потокобезопасным `SharedBlock` (`AtomicU64` слоты по 64 КиБ, глобальный лимит `MAX_SHARED_BYTES = 256 MiB`, атомарный `grow_pages`) и единым `WaitList`/`Waiter`.
- Обновлены `crates/ferrum_wasm/src/{types,decoder,validate,vm,lib}.rs`: `Limits.shared`, декодирование флага памяти `0x03`, декодирование/валидация/исполнение префикса `0xFE` (Wasm Threads / Atomics: `atomic.fence`, `memory.atomic.notify`, `wait32`, `wait64`, `atomic.load/store/rmw/cmpxchg` с проверкой естественного выравнивания и trap).
- Связаны `crates/ferrum_js/src/{value/backing.rs,vm/atomics.rs,vm/binary.rs,vm/buffers.rs,vm/wasm/objects.rs,vm/wasm/link.rs,vm.rs,structured.rs,structured/wire.rs}`:
  - `WebAssembly.Memory({ initial, maximum, shared: true }).buffer` возвращает кэшируемый `SharedArrayBuffer` фиксированной длины (`growable === false`); старые `SharedArrayBuffer` сохраняют прежний `byteLength` и живые данные после `mem.grow()`; GC сохраняет expando на буфере.
  - Интринзик `%SharedArrayBuffer.prototype%` доступен всегда (включая не-isolated контексты), при этом глобальный `SharedArrayBuffer` экспонируется только в cross-origin isolated контекстах.
  - Поддержано структурированное клонирование shared `WebAssembly.Memory` и `WebAssembly.Module` в `DedicatedWorker` (с запретом передачи через IPC/wire и `DataCloneError` вне изолированного кластера).
- **Проверка**: `ferrum_wasm` (`1` lib + `4` validation PASS), `tests/js_webassembly.rs` (`9/9` PASS), `tests/dedicated_workers.rs` (`11/11` PASS).

---

## Этап 3. Доработки XHR и прогон WPT — ЗАВЕРШЁН
- `crates/ferrum_js/src/requests/download.rs`: условная коалесценция раннего `upload.progress` только при активном коротком `deadline <= 100 ms` (при `timeout == 0` и длинных таймаутах уведомление приходит немедленно).
- `crates/ferrum_js/src/xhr/response.rs`, `crates/ferrum_js/src/xhr.rs`: реализованы `responseXML` и `responseType = "document"` (правила MIME XML/HTML, `<?xml encoding="..."?>`, проверка well-formedness XML, кэширование и трассировка `Document` в GC).
- Тесты: `tests/fetch_streaming.rs` (`11/11` PASS), `tests/web_requests.rs` (`15/15` PASS, включая новый `xhr_response_xml_and_document_parsing`).
- **Сводка WPT** (`target/qa-ferrum/wpt-step3-20261214/wpt.exe`, SHA-256 `e53140c0c5c15584f1b398cf7e4dcdca544ac30725ffe0d7e488a9332ac8b71c`):
  - `xhr`: **73/74 файлов**, `581` passed, `1` non-passing, `0` incomplete (единственный non-passing — `getresponseheader.any.js` на сырых CTL `\x0b\x0c`, намеренно сохранён строгий RFC 9110 check).
  - `webstorage`: **25/25 файлов**, `1253` passed, `0` non-passing (`6` multi-context excluded).
  - `fetch/api/headers`: `12/14` файлов, `235` passed, `58` non-passing, `0` incomplete.
  - `fetch/api/request`: `20/21` файлов, `344` passed, `1` non-passing, `0` incomplete (`1` proxy-only excluded).
  - `fetch/api/response`: `23/25` файлов, `229` passed, `1` non-passing, `1` incomplete.
  - `streams`: **2/2** (`248/0`), `streams/readable-streams`: `15/18` (`346/12`), `streams/writable-streams`: **15/15** (`191/0`), `streams/piping`: **13/13** (`230/0`), `streams/transform-streams`: **11/11** (`133/0`), `streams/readable-byte-streams`: **10/10** (`248/0`).

---

## Этап 4. Оптимизация JS VM и ручной ассемблер x86-64 (`asm!`) — ЗАВЕРШЁН
- **Ручной x86-64 AVX2 `asm!` (`crates/ferrum_platform/src/pixels/avx2.rs`)**:
  - `avx2::composite` переписан на ручной inline `asm!` (AVX2, один `vptest` с быстрыми ветками `jz` для `a==0` и `jc` для `a==255`, вычисление `255 - a` через `a ^ 0xFF`, 12 регистров `ymm`, `options(nostack)`, сохранение Windows x64 ABI).
  - Добавлен дифференциальный тест с guard-канарейками (`0xDEAD_BEEF`, длины `0..=300`, смешанные альфа-блоки и невыровненные смещения) в `crates/ferrum_platform/src/pixels.rs`.
  - Проверка: `cargo test --locked -p ferrum_platform pixels` (`6/6` PASS) и `--features portable-pixels` (`6/6` PASS).
  - `python tools/paint_compare.py --rounds 3` (все 6 пиксельных хешей побитово совпали между AVX2 и `portable-pixels`):
    - `opaque RGBA`: было `0.210 ms` (`10.74×`) -> стало **`0.192 ms` (`11.76×`, best `0.160 ms`)** против portable `2.256 ms` (хеш `4fe242ce485de829`).
    - `alpha RGBA`: `0.390 ms` (`5.79×`, best `0.347 ms` против `0.361 ms` ранее) против portable `2.257 ms` (хеш `d74d70628824991d`).
    - `alpha overlay` (существующий `asm!`): `0.162 ms` (`6.06×`) против portable `0.982 ms`.
    - `scaled RGBA`: `3.773 ms` (`6.63×`) против portable `24.998 ms`.
  - `conversion_benchmark` (NV12 `1920×1080`): noise scalar `7.7551 ms` vs AVX2 `1.5319 ms` (`5.06×`); gradient scalar `6.3519 ms` vs AVX2 `1.5165 ms` (`4.19×`).
- **Оптимизация JS VM (`crates/ferrum_js/src/{value/slots.rs,value.rs,vm.rs,vm/numeric_loop.rs,vm/numeric_loop/compiler.rs}`)**:
  - `Slots::insert_unique`, `reserve_small`, `with_small_capacity`, `is_small`, шаг роста `4 -> 8` вместо `1 -> 2 -> 4 -> 8`.
  - `JsObject::recycle` (в GC sweep) и `JsObject::reuse` (в `alloc_obj`) с сохранением ёмкости малых `props` и `LexEnv.bindings`, предварительное резервирование в `JsExpr::Object`.
  - Устранение `RefCell::borrow()`/`borrow_mut()` на каждую итерацию в `numeric_loop.rs` через однократное заимствование дедуплицированных буферов на весь цикл (`BorrowedBuf::Read`/`Write`, полностью safe Rust).
  - Проверка: `js_classes` (`13/13`), `js_iterators` (`8/8`), `js_numeric` (`20/20`), `js_promises` (`6/6`), `js_scopes` (`53/53`), `streams` (`8/8`) — все PASS, 0 предупреждений.
  - `python tools/js_compare.py --batch 8 --rounds 3` (`js_bench` SHA-256 `6bddca1f210df282d8cc41128e08f41e275bba88e8f9ac902a299240566b364b` vs `before` `e95dc3e9...` vs Chrome `158.0.8127.108`, все checksum совпали):
    - `object literals`: **`50.1710 ms` -> `40.1360 ms`** (**-20.0% / 1.25× быстрее**, Chrome `1.3750 ms`).
    - `integer sum`: `4.9810 ms` -> `4.8150 ms` (-3.3%, Chrome `0.3500 ms`).
    - `property writes`: `3.8120 ms` -> `3.7420 ms` (-1.8%, Chrome `0.4625 ms`).
    - `byte stream`: `20.8420 ms` -> `20.8690 ms` (нейтрально; узкое место теперь в пооперационном цикле `Vec<Op>` + `bigints::numeric`).
    - `dense array`: `4.7460 ms` -> `4.7790 ms`; `typed array`: `5.1270 ms` -> `5.1450 ms`; `indexed object`: `4.7020 ms` -> `4.7140 ms` (в пределах шума).

---

## Этап 5. Release-сборка, визуальная проверка Яндекс Маркета и диагностика YouTube — ЗАВЕРШЁН
- **5.1 Release-сборка и PE Subsystem**:
  - `cargo build --release --locked --bin ferrum-browser -j 4`: PASS (`0`, 0 предупреждений, 2m 40s).
  - Файл: `target/release/ferrum-browser.exe`, размер `27 959 808` Б, время `2026-12-14T03:23:13.9325836+03:00`, SHA-256 `f58980dd2fa80240b45368b2b4145e014decf24291c2f72e7730d9f910ffcf6e`, PE OptionalHeader `Subsystem = 2 (WINDOWS_GUI)`.
- **5.2 Офлайн-сравнение Яндекс Маркета с эталонами Chrome** (`target/qa-ferrum/market-check-20261214/`, `dark_mode = false`, `0` сетевых запросов, `0` ошибок загрузки локальных `file:`/`data:` ресурсов):
  - `local-before.html` (`grid`, `1320×860` -> обрезка `1308×748` vs `grid-chrome.png`): **`MEAN_ABS_RGB = 4.529`**, **`PCT_GT_24 = 5.35%`** (`52 373 / 978 384` px) — побитовое совпадение с историческим `grid12.png` (`4.529 / 5.35%`).
  - `local-list.html` (`list`, `1320×860` -> обрезка `1308×748` vs `list-chrome.png`): **`MEAN_ABS_RGB = 3.868`**, **`PCT_GT_24 = 4.51%`** (`44 140 / 978 384` px) — побитовое совпадение с историческим `lst3.png` (`3.868 / 4.51%`).
  - `market21/local-font-start.html` (`1500×1041` -> обрезка `1488×929` vs `market-chrome.png`): **`MEAN_ABS_RGB = 2.370`**, **`PCT_GT_24 = 2.62%`** (`36 171 / 1 382 352` px) — побитовое совпадение с историческим `sma28.png` (`2.370 / 2.62%`).
  - Подтверждено отсутствие регрессий рендера и битовая идентичность ручного AVX2 `asm!` композитора на реальных тяжёлых страницах.
- **5.3 Санитизированная диагностика YouTube** (`target/qa-ferrum/yt-check-20261214/`, временный тест `tests/_qa_step5_diag.rs` удалён после прогона):
  - `jNQXAC9IVRw`: декодирование `av01` + `opus`, `320×240`, `buf=[0.00-19.01]`, `MS.endOfStream ok`, `err=none`, `frames=20/0`, но после `t=1.11s` YouTube переводит плеер в цикл `MEDIA.pause()` из-за открытого модального окна согласия cookie (`SE`: «Прежде чем перейти к YouTube»).
  - `5C_HPTJg5ek`: поток **SABR/UMP** (`POST /videoplayback?alr=yes&sabr=1`, `application/vnd.yt-ump`): `rn=1` (`1 296 365` Б) и `rn=2` (`352 823` Б) успешно декодируют `1280×720 AV1 + Opus` (`buf=[0.00-24.62]`, `frames=44/0`, `err=none`), `rn=3` вернул короткий `HTTP 200` `192` Б (`application/vnd.yt-ump`).
  - **Найден критический дефект движка JS / Custom Elements**: на всех страницах YouTube (`watch` и `results`) массово падают `<yt-button-view-model>`, `<yt-button-shape>`, `<yt-searchbox>`, `<yt-ghost-comments>` и `Timer Error` с **`RangeError: Maximum call stack size exceeded`**. Из-за этого 5 кнопок внутри `ytd-consent-bump-v2-lightbox` рендерятся пустыми (`btns=5 texts=[]`), пользователь не может закрыть баннер согласия cookie, а на `/results?search_query=rust+language` ссылки выдачи не отображаются под баннером.

---

## Этап 6. Оставшиеся закреплённые наборы WPT — ЗАВЕРШЁН
- Исполнитель: `target/qa-ferrum/wpt-step3-20261214/wpt.exe` (SHA-256 `e53140c0c5c15584f1b398cf7e4dcdca544ac30725ffe0d7e488a9332ac8b71c`), логи в `target/qa-ferrum/wpt-step3-20261214/`:
  - `fs`: **20/20** файлов, **229** passed, **0** non-passing, **0** incomplete (`1` non-Window fixture excluded).
  - `storage/buckets`: **7/7** файлов, **94** passed, **0** non-passing, **0** incomplete.
  - `service-workers/cache-storage`: `7/11` файлов, `134` passed, `17` non-passing, `0` incomplete.
  - `IndexedDB`: **210/210** файлов, **1558** passed, **0** non-passing, **0** incomplete.

---

## Этапы 8–11. Восстановление `media src`, 8-МиБ диагностика YouTube, инкрементальная распаковка HTTP и 96-МиБ кэш с `If-Range` — ЗАВЕРШЕНЫ
- **Этап 8 (Восстановление `<audio>`/`<video>` при `setAttribute("src")` и 8-МиБ диагностика YouTube)**:
  - Исправлен дефект в `crates/ferrum_js/src/media.rs` (`attr_changed` + `select`) и `crates/ferrum_js/src/web_apis.rs`: изменение/удаление атрибута `src` через `setAttribute`/`removeAttribute` теперь синхронно сбрасывает прежнюю ошибку (в т.ч. после пустого `src=""`) и разрешает немедленный `play()`. Добавлен тест `empty_src_error_recovers_on_set_attribute` в `tests/media_playback.rs` (`6/6` PASS, 0 предупреждений).
  - Прогон 8-МиБ диагностики YouTube (`target/qa-ferrum/yt-check-20261214/8m-*.{log,png}`, временный тест удалён): **`stack_errs = 0`** на всех 3 сценариях (подтверждено, что прежние `RangeError: Maximum call stack size exceeded` были вызваны 2-МиБ стеком `cargo test`, тогда как в релизном `ferrum-browser.exe` потоки вкладок и воркеров имеют стек 8 МиБ). В `search -> watch` баннер согласия отрендерил 8 кнопок, закрылся по «Отклонить все», клик по `5C_HPTJg5ek` выполнил SPA-переход (`hist_len=2`) без чёрного экрана, подключил `MediaSource` и декодировал `1280×720 AV1 + Opus` (`buf=[0.00-19.49]`, `err=none`).
- **Этап 9 (Инкрементальная потоковая распаковка HTTP и устранение дублирующего буфера)**:
  - `crates/ferrum_net/src/deflate.rs`: добавлены IEEE 802.3 `crc32`, проверка `CRC32` + `ISIZE` и многочастный GZIP (multi-member), потоковые декодеры `DeflateStream`, `GzipStream`, `HttpDeflateStream` с 32 КиБ окном и жёстким лимитом `MAX_DECOMPRESSED_BYTES = 64 MiB`.
  - `crates/ferrum_net/src/brotli.rs`: добавлен инкрементальный мета-блочный декодер `BrotliStream` с немедленной проверкой лимита по заголовку мета-блока.
  - `crates/ferrum_net/src/coding.rs`: цепочка `ContentDecoder` до 8 слоёв (`gzip`/`x-gzip`, `deflate`, `br`, `identity`).
  - `crates/ferrum_net/src/{lib.rs,progress.rs,transport.rs,progress/multiplex.rs,cache.rs}`: включена потоковая распаковка для HTTP/1.x, HTTP/2 и HTTP/3 без накопления второй полной копии `raw`, сохранён запрет выдачи данных до проверки SRI (`!req.integrity.is_empty()`), добавлена защита `Download::skip_cache()` от сохранения в кэш `no-store` и ответов `> 16 MiB`.
  - Тесты: `ferrum_net --lib` (`62/62` PASS), `tests/fetch_streaming.rs` (`14/14` PASS, включая phased-тесты потоковой доставки `gzip`, `deflate`, `br`, `br, gzip`, обрыва, лимита zip-бомбы и отказа SRI), `tests/web_requests.rs` (`15/15` PASS), 0 предупреждений.
- **Этап 10 (`If-Range` в `HttpCache`/`Remote` и тест файла 96 МиБ)**:
  - `crates/ferrum_net/src/cache.rs`: поддержка `If-Range` для однодиапазонных `GET`-запросов (исключён из хеша ключа, валидация строгого `ETag` / `Last-Modified`, инвалидация устаревших диапазонов при `200 OK`).
  - `crates/ferrum_media/src/remote.rs`: отправка `If-Range` на последующих 256-КиБ блоках только когда это не вызывает CORS `OPTIONS` preflight (по спецификации Fetch).
  - `crates/ferrum_net/tests/cache_network.rs`: добавлен тест `large_96mib_ranges_if_range_eviction_restart_and_416` (виртуальный файл 96 МиБ, передано 18 МиБ << 96 МиБ, вытеснение RAM `<= 16 MiB`, сохранность `>= 18 MiB` на диске, 0 сетевых запросов после перезапуска кэша с `If-Range`, ротация `ETag`, `304`, некэшируемый `416`). Тесты `cache_network` (`2/2` PASS) и `ferrum_media` (`4/4` lib + `range_playback` `1/1` PASS).
- **Этап 11.1 (Регрессионный WPT после инкрементальной распаковки)**:
  - `target/qa-ferrum/wpt-step11-20261214/wpt.exe` (SHA-256 `40f2e4b00beffdc9b28d1f3cfa4eab45b4fd03bd4e9b70a1e89bb9930f957498`, 0 предупреждений):
    - `xhr`: **73/74** файлов (`581` passed, `1` намеренный RFC 9110 CTL, `0` incomplete) — без регрессий.
    - `fetch/api/response`: `23/25` файлов (`229` passed, `1` non-passing, `1` incomplete) — без регрессий.

---

## Этап 12. Полный прогон workspace-тестов, реальных кодеков WPT и исправление `Cache.add`/`addAll` — ЗАВЕРШЁН
- **12.1 Реальные кодеки WPT (`FERRUM_WPT_MEDIA=target/qa-ferrum/media-wpt-20261214`)**:
  - Распакованы 9 медиа-фикстур из `target/qa-ferrum/standards/*.b64`.
  - `cargo test --locked -j 4 -p ferrum_media -- --ignored`: **`8/8` PASS**.
  - `cargo test --locked -j 4 --test media_playback -- --ignored`: **`3/3` PASS**.
- **12.2 Исправление потокового чтения `Response` в `Cache.add` / `Cache.addAll` (Этап 12B)**:
  - В `tests/cache_storage.rs` добавлен `stream.set_nonblocking(false)` для принятых сокетов Windows (устранён `WouldBlock` / `Os 10035`).
  - В `crates/ferrum_js/src/streams/consume.rs` добавлен `Target::Bytes(Rc<Cell<Option<Vec<u8>>>>, Option<ObjId>)` с поддержкой `AbortSignal` и GC-трассировки.
  - В `crates/ferrum_js/src/indexed/cache.rs` конвейер `Batch` переведён на трёхфазный `Stage` (`Fetch` -> `Body` через `streams::consume` -> `Done`) с сохранением FIFO-порядка и немедленным отказом при ошибке/отмене любого запроса; в `crates/ferrum_js/src/body/cache.rs` удалён неиспользуемый `Reply::capture`.
  - `cargo test --locked -j 4 --test cache_storage`: **`6/6` PASS**, 0 предупреждений.
  - `cargo test --locked -j 4 --test tab_processes`: **все 16 межпроцессных сценариев PASS** (`Ctrl+T to new omnibox 85.4µs`, `Navigation interrupt to new frame 52.4971ms`).
  - Пересобран `target/qa-ferrum/wpt-step12-20261214/wpt.exe` (SHA-256 `4a8847e28c5f42d080d43532f44dec7f69cd0402c02771df2224809f3e29482e`, 0 предупреждений); повторный прогон WPT `service-workers/cache-storage`: **`11/11` файлов, `151` passed, `0` non-passing, `0` incomplete** (было `7/11`, `134/17`).

---

## Этап 13. 30-минутный MSE ABR стресс-тест и живая проверка YouTube — ЗАВЕРШЁН
- **13.1 Постоянный 30+ минутный стресс-тест MSE + ABR + Eviction (`tests/media_playback.rs`)**:
  - Добавлен тест `media_source_thirty_minute_abr_eviction_seek_and_controls` (`FERRUM_WPT_MEDIA=target/qa-ferrum/media-wpt-20261214`): **PASS за 1,19 с**, 0 предупреждений.
  - Фактические метрики: `920` парных сегментов (AVC `320×240 <-> 640×480` + AAC), шкала **`1840` с видео / `1880` с аудио (> 30,6 мин)**, прокачано **`42 МиБ`**, удержано в RAM после скользящего `SourceBuffer.remove()` **`1909 КиБ` (`1,86 МиБ` < 4 МиБ)**, `0` ошибок, проверены `pause`/`play`/`muted`/`volume=0.5`/`playbackRate=1.5`/`resize`, перемотка в вытесненный `t=900` с + ре-append и полное освобождение `mse_retained = 0` после `drop(rt)`.
- **13.2 Живая проверка YouTube на 8-МиБ стеке (`target/qa-ferrum/yt-final-20261214/`, временный тест `tests/_qa_step13_scenarios.rs` удалён)**:
  - `jNQXAC9IVRw` (`Me at the zoo`, `0:19`): **`3/3` полных прогона до конца** (`18,82 с`, `19,01 с ended=true`, `18,93 с`), `320×240 AV1+Opus`, `0` пропущенных кадров (`df=409/0`, `286/0`, `286/0`), `stack_errs=0`, `verr=0`, подтверждены пауза (`8,09 -> 8,09`), звук, скорость `1,5×`, перемотка назад и закрытие прокручиваемого GDPR-диалога («Отклонить все»). Скриншоты: `zoo-start.png`, `zoo-ended.png`, эталон Chrome 158: `zoo-chrome.png`.
  - `5C_HPTJg5ek` (`Rust in 100 Seconds`, `2:28`): воспроизведение `1280×720 HD AV1+Opus` (`1281+` кадров, `0` пропущенных, буфер `0.00–59.99`, `max_t = 44,55 с`, **`stack_errs=0`, `js_errs=0`, `verr=0`**), скриншот `5c-15s.png`. Далее сервер `googlevideo.com` закрыл неаутентифицированный SABR/UMP поток (`rn=10..19` по `170` Б `application/vnd.yt-ump`, fallback `itag=18` -> `HTTP 403`), после чего плеер YouTube показал штатный баннер ошибки без ошибок движка.
  - Поиск -> клик -> SPA `watch` -> `Back`/`Forward` (`results?search_query=rust+language`): реальный клик мышью -> SPA-переход на `/watch` (`history.length = 2`, `1280×720`, `t = 6,20 с`, без чёрного экрана, `stack_errs = 0`), `history.back()` -> `/results`, `history.forward()` -> `/watch`. Скриншоты: `yt-search-results.png`, `yt-search-watch.png`.
  - Длинное видео `>= 10` мин (`aqz-KE-bpKQ`, Big Buck Bunny `634,6 с = 10:34`): `1280×720 60fps`, `t = 25,13 с`, `1512` кадров, буфер `0.00–59.99`, `stack_errs = 0`; перемотка на `t = 300 с` за пределы стартового буфера упирается в то же серверное ограничение неаутентифицированного SABR.

---

## Этап 14. Живые проверки Google / Яндекс Маркет и постоянный тест автодополнения — ЗАВЕРШЁН
- **14.1 Живые проверки (`target/qa-ferrum/google-check-20261214/`)**:
  - `https://www.google.com/` (`1320×860`): главная, закрытие GDPR-баннера («Отклонить все»), ввод `rust lang` -> живые AJAX-подсказки (`opts=23`, скриншот `google-typed-ferrum.png`, `stack_errs = 0`), эталон Chrome 158: `google-home-chrome.png`. При отправке `Enter` Google перенаправил на `/sorry/index` (CAPTCHA) — проверка немедленно остановлена без обхода (`google-serp-ferrum.png`). Также проверена `about:home` (`has_search_input=true`).
  - `https://market.yandex.ru/` (`1320×860`): открылся полноценно без SmartCaptcha (`market-live-ferrum.png`, `title = "Яндекс Маркет — покупки с быстрой доставкой"`, `stack_errs = 0`), в дополнение к побитово проверенным офлайн-снимкам Этапа 5.2.
  - Временный `tests/_qa_step13_scenarios.rs` удалён, `git status --short` проверен.
- **14.2 Постоянный детерминированный тест (`tests/page_input.rs`)**:
  - Добавлен `search_autocomplete_race_cancellation_keyboard_unicode_and_back` (гонка `q=rus` 140 мс vs `q=rust lang` 5 мс + `AbortController`, `ArrowDown`/`ArrowUp`/`Enter`, `go_back`, кириллица + `c++ & rust` с кодированием `%2B%2B`/`%26`, клик по popup поверх ссылки, очистка поля).
  - `cargo test --locked -j 4 --test page_input search_autocomplete_race_cancellation_keyboard_unicode_and_back`: **PASS за 0,49 с**, 0 предупреждений.

---

## Этап 15. Версия `0.3.0`, релизная сборка и живой аудит Windows GUI — ЗАВЕРШЁН
- Версия пакета `ferrum-browser` обновлена до `0.3.0` в `Cargo.toml` и синхронно в `Cargo.lock`.
- `cargo build --release --locked --bin ferrum-browser -j 4`: PASS (0 предупреждений), размер `28 004 864` Б, SHA-256 `ad771fb94f6ed70f18128af4419b28fe7f530cb09807d7c667b5e81f833111c6`, `PE_MAGIC=0x20b`, `SUBSYSTEM=2 (WINDOWS_GUI)`.
- Изолированный Win32 GUI-аудит (`target/qa-ferrum/gui-audit-20261214/gui-audit.json`, запуск через `.lnk` + `ShellExecuteW`, `cwd = gui-audit-20261214`):
  - Консольных окон (`ConsoleWindowClass`): **`0`** на всех фазах (старт, 20 вкладок, убийство рендерера, закрытие).
  - Холодный старт: **`39,9 мс`**, тёплый старт: **`58,2 мс`**; закрытие `WM_CLOSE` для 22 процессов: **`159,9 мс`**, процессов-сирот: **`0`**.
  - Потребление памяти и изоляция AppContainer-рендереров (родитель + N дочерних процессов):
    - `1` вкладка (`2` процесса): Working Set **`62,1 МиБ`**, Private **`40,1 МиБ`**, idle CPU **`0,0%`** (`gui-1tab.png`).
    - `5` вкладок (`6` процессов): Working Set **`199,9 МиБ`**, Private **`144,3 МиБ`**.
    - `10` вкладок (`11` процессов): Working Set **`372,3 МиБ`**, Private **`275,6 МиБ`**, idle CPU **`0,0%`** (`gui-10tabs.png`).
    - `20` вкладок (`21` процесс): Working Set **`717,1 МиБ`**, Private **`538,1 МиБ`**, idle CPU **`0,0%`** (`gui-20tabs.png`).
  - Прокрутка `WM_MOUSEWHEEL` (12 шагов): `304,9 мс`; переключение с тяжёлой JS-вкладки: мгновенно; принудительное завершение рендерера (`PID 37728`): родительский процесс выжил (`parent_survived=true`, `gui-crash.png` / `gui-recovered.png`); `./browser_data` создана строго внутри `gui-audit-20261214\browser_data`.

---

## Этап 16. Прогон официального набора Test262 — ЗАВЕРШЁН
- Собраны debug и release `examples/test262` (0 предупреждений), release `target/qa-ferrum/test262-20261214/test262.exe` SHA-256 `c0eab4aa99f70dfca6136a63e9446597b3ed44057ed82cbe896518b7420e3ac7`.
- Проход 1 (`--include-async --include-modules --steps 1000000`): `33 879` файлов, `65 951` режимов, `64 716` PASS, `944` остановлены по `instruction budget`, `311` файлов пропущено (`host hook`).
- Проход 2 (`--retry-budget --steps 250000000`): `768 / 944` прошли PASS (`0` падений по `instruction budget`).
- **Сводный итог Test262 (`target/qa-ferrum/test262-20261214/summary.txt`)**: **`65 484 / 65 951` режимов (`99,29%`)**, **16 из 20 разделов на 100,00%** (`Array`, `Boolean`, `Date`, `Error`, `Function`, `JSON`, `Map`, `Math`, `Number`, `Object`, `Promise`, `Reflect`, `Set`, `Symbol`, `WeakMap`, `WeakSet`), `language/statements` `17923/17960` (`99,79%`), `language/expressions` `21225/21369` (`99,33%`), `built-ins/String` `2335/2437` (`95,81%`), `built-ins/RegExp` `3556/3740` (`95,08%`).

---

## Этап 17. Документация, финальный предрелизный чеклист и релизный ZIP Windows x64 — ЗАВЕРШЁН
- Создан `THIRD_PARTY_NOTICES.md`, обновлены `CHANGELOG.md` (`[0.3.0] - 2026-12-14`), `README.md`, `docs/BENCHMARKS.md` и `docs/WORKLOG.md`.
- Аудит зависимостей и исходников: `12` `Cargo.toml` / `12` пакетов в `Cargo.lock`, **`0` внешних Rust-крейтов**, `0` персональных путей, `0` временных тестовых файлов `tests/_qa_*`.
- Последовательный предрелизный чеклист (`target/qa-ferrum/prerelease-check-20261214.log`, все этапы `exit 0`):
  - `cargo check --workspace --locked -j 4`: PASS.
  - `cargo test --workspace --locked --no-fail-fast -j 4`: **`718 passed; 0 failed; 41 ignored`** + **`16/16` межпроцессных сценариев `tab_processes` PASS**.
  - `FERRUM_WPT_MEDIA=...` `--ignored`: **`8/8` `ferrum_media` PASS**, **`4/4` `media_playback` PASS** (итого `12/12`, `0 failed`).
  - Release-тесты (`fetch_streaming`, `web_requests`, `media_playback`, `tab_processes`, `production_security_and_behavior`): **`49 passed; 0 failed`** + **`16/16` `tab_processes` PASS**.
  - `cargo build --release --locked --bin ferrum-browser -j 4`: PASS, `target/release/ferrum-browser.exe`, размер `28 004 864` Б, SHA-256 `ad771fb94f6ed70f18128af4419b28fe7f530cb09807d7c667b5e81f833111c6`, `PE_MAGIC=0x20b`, `SUBSYSTEM=2 (WINDOWS_GUI)`.
  - `git diff --check`: PASS (`0`).
- **Релизный ZIP Windows x64**: `target/qa-ferrum/release/ferrum-browser-0.3.0-windows-x64.zip` (`10 983 470` Б, SHA-256 `ac95ec663aa5c554bd91b16ef76c54c5889f7fbb8c68231cfb3d7449d901d7d1`, ровно 6 чистых файлов: `ferrum-browser.exe`, `README.md`, `CHANGELOG.md`, `LICENSE`, `THIRD_PARTY_NOTICES.md`, `QUICKSTART_RU.txt`).
- **Проверка распакованного архива (`target/qa-ferrum/release-unpack-verify/`)**: SHA-256 распакованного `ferrum-browser.exe` побитово совпал (`ad771fb94f6ed70f18128af4419b28fe7f530cb09807d7c667b5e81f833111c6`), запуск через `ShellExecuteW` прошёл за `41,0 мс` (`1320×860`, `non_blank=true`, `console_windows=0`, `WM_CLOSE` за `88,7 мс`, `orphans=0`, локальный профиль создан рядом).

---

## Этап 18. Пост-релизные исправления движка (CSS Grid, `background-size`, `blob:`/CSS URL, DOM, Canvas 2D, JS budget) — ЗАВЕРШЁН
- **Диагностика и исправление 6 дефектов веб-движка** (по репортам пользователя о невидимых элементах сетки/спрайтов и ошибках консоли `.isEqualNode`, `.strokeText`, `Script execution budget exceeded`):
  1. **CSS Grid (`crates/ferrum_layout/src/layout/grid.rs`, `grid/sizing.rs`)**: `align_child` повторно вызывает `layout_grid_item` для растянутых (`align-items: stretch`, `height: auto`) и процентных по высоте (`height: 100%`) элементов сетки после вычисления итоговых высот строк, устраняя нулевую высоту у вложенных потомков (`height: 100%`, `position: absolute; inset: 0`).
  2. **Полная поддержка `background-size` (`crates/ferrum_css/src/lib.rs`, `style.rs`, `style/wide.rs`, `crates/ferrum_layout/src/paint_and_hit.rs`)**: `background_size_fit: bool` заменён на `BgSize` (`Auto`, `Cover`, `Contain`, `Dims(BgDim, BgDim)`), реализован парсинг `/ <bg-size>` в shorthand `background`, longhand `background-position-x/y` и корректная отрисовка спрайтов (в том числе `300% 300%` и отрицательных смещений `-100px -200px / 300px 300px`).
  3. **`blob:`-изображения и относительные `url(...)` во внешнем CSS (`crates/ferrum_js/src/vm.rs`, `src/tab/images.rs`, `src/tab.rs`)**: добавлен `JsRuntime::lookup_blob_bytes`, синхронное декодирование `blob:` для `<img>`, CSS `background-image`/`mask-image` и `<object data>` без отправки в сетевой воркер, а также переписывание относительных `url(...)` в загруженных внешних таблицах стилей относительно `resp.final_url`.
  4. **DOM `Node.prototype.isEqualNode` / `isSameNode` (`crates/ferrum_html/src/dom.rs`, `crates/ferrum_js/src/web_apis.rs`)**: реализован итеративный `Document::is_equal_node` (сравнение типов узлов, namespace/prefix/localName, неупорядоченного набора атрибутов и дочернего дерева) и привязки `isEqualNode`/`isSameNode` на прототипе `Node` (с обработкой `null`/`undefined` и `TypeError` на не-`Node`).
  5. **Canvas 2D `strokeText` (`crates/ferrum_render/src/canvas2d.rs`, `crates/ferrum_js/src/web_apis.rs`)**: реализован `Canvas2D::stroke_text` (полый сглаженный контур глифа по `stroke_style` и `line_width`, включая `lineWidth <= 1`, и сжатие по `maxWidth`) и привязка `CanvasRenderingContext2D.prototype.strokeText`.
  6. **Лимит шагов исполнения JS (`crates/ferrum_js/src/vm.rs`, `events.rs`, `workers.rs`, `vm/timers.rs` и планировщики задач)**: введён `TASK_STEP_BUDGET = 150_000_000` для задач, обработчиков событий (`events::call` пополняет бюджет при `call_depth == 0 && !draining`), таймеров, `rAF` и воркеров (`check_budget` проверяет `self.workers.closing()`); `eval_script` использует `SCRIPT_STEP_BUDGET = 60_000_000`.
- **Локальные синтетические регрессионные тесты (`tests/page_input.rs`)**: добавлены 5 детерминированных тестов (`css_grid_stretched_descendants_and_sprite_background_size_paint_all_nine_tiles`, `blob_images_and_external_css_relative_urls_paint_pixels`, `node_is_equal_node_and_is_same_node_follow_dom_spec`, `canvas2d_stroke_text_renders_hollow_contour_and_honors_max_width`, `heavy_dom_event_listener_exceeds_old_30m_step_budget_without_error`) — все **`5/5` PASS** (проверка реальных пикселей кадрового буфера, DOM и JS без обращения к внешним CAPTCHA-страницам).
- **Полная верификация и обновлённая релизная сборка**:
  - `cargo test --locked -j 4 --test production_security_and_behavior --test tab_processes`: **`14/14` + `16/16` PASS**.
  - `cargo test --workspace --locked --no-fail-fast -j 4`: **`723 passed; 0 failed; 41 ignored; 0 warnings`**.
  - `cargo build --release --locked --bin ferrum-browser -j 4`: PASS (0 предупреждений), `target/release/ferrum-browser.exe`, размер **`28 043 776` Б**, SHA-256 `fcd0a21255b1f8a5613330c4aa9a28f870f7d9d587d2c3f3d1afe13efeaf1080`, `PE_MAGIC=0x20b`, `SUBSYSTEM=2 (WINDOWS_GUI)`.
  - Обновлённый ZIP: `target/qa-ferrum/release/ferrum-browser-0.3.0-windows-x64.zip`, размер **`10 954 239` Б**, SHA-256 `3a07d1fea1641fffdc89ca41fe2c0c16f9f8f7f9934bdf97de421931118aff54` (6 файлов под `ferrum-browser-0.3.0-windows-x64/`).
  - Проверка распакованного архива (`target/qa-ferrum/release-unpack-verify/ferrum-browser-0.3.0-windows-x64/ferrum-browser.exe`): побитовое совпадение SHA-256, запуск через `ShellExecuteW` за `67,5 мс` (`1320×860`, `non_blank=true`, `console_windows=0`, `WM_CLOSE` за `47,9 мс`, `orphans=0`, локальный профиль создан).

---

## Этап 19. Полный WHATWG `console`, прототипы `Image`/`Audio`/`Option`, AppContainer `<picture>`/WIC и диагностика подресурсов — ЗАВЕРШЁН
- **Исправления движка**:
  1. **Полный WHATWG `console` API (`crates/ferrum_js/src/vm.rs`, `crates/ferrum_js/src/web_apis.rs`)**: добавлены `console.assert` (устраняет `TypeError: .assert is not a function`), `debug`, `trace`, `dir`, `dirxml`, `table`, `group`, `groupCollapsed`, `groupEnd`, `count`/`countReset`, `time`/`timeLog`/`timeEnd`, `timeStamp`, `profile`/`profileEnd` для `Window` и `DedicatedWorker`.
  2. **Прототипы `Image`, `Audio`, `Option` (`crates/ferrum_js/src/web_apis.rs`)**: привязаны к `HTMLImageElement`, `HTMLAudioElement` и `HTMLOptionElement` в `dom_interfaces` (`new Image() instanceof Image === true` и наследование `.decode()`).
  3. **AppContainer `<picture>` AVIF и WIC-резерв (`crates/ferrum_layout/src/responsive.rs`, `crates/ferrum_image/src/lib.rs`)**: удалён `"image/avif"` из `responsive::supported` (в zero-capability AppContainer Store-кодеки `WindowsApps` недоступны, поэтому `<picture>` теперь выбирает WebP/JPEG/PNG); добавлен Windows WIC fallback при ошибках встроенных декодеров PNG/JPEG/GIF/BMP/ICO для буферов `>= 64` Б.
  4. **Диагностика подресурсов и CSP в DevTools (`src/tab.rs`, `src/tab/images.rs`)**: неудавшиеся загрузки стилей, скриптов, шрифтов и изображений, ошибки декодирования картинок и блокировки CSP `img-src` записываются в `net_logs` (`status: 0`) и `console` (`LogLevel::Warn`).
- **Тесты и обновлённые артефакты**:
  - Новые тесты: `responsive::tests::picture_skips_avif_for_webp_fallback` и `page_input::console_methods_and_image_constructor_prototype_work` — **PASS**.
  - `cargo test --locked -j 4 --test production_security_and_behavior --test tab_processes`: **`14/14` + `16/16` PASS**.
  - `cargo test --workspace --locked --no-fail-fast -j 4`: **`725 passed; 0 failed; 41 ignored; 0 warnings`**.
  - `cargo build --release --locked --bin ferrum-browser -j 4`: PASS (0 предупреждений), `target/release/ferrum-browser.exe`, размер **`28 061 696` Б**, SHA-256 `2763179701897424932b51be25c980581c7773a38ee64913470593d0d2e6cef2`, `PE_MAGIC=0x20b`, `SUBSYSTEM=2 (WINDOWS_GUI)`.
  - Обновлённый ZIP: `target/qa-ferrum/release/ferrum-browser-0.3.0-windows-x64.zip`, размер **`10 960 703` Б**, SHA-256 `ce2ff265bb18649e287b68e0b3e2c53734ea61dcd34a3e2b235e1c84788d15a9` (6 файлов); проверка распакованного EXE через `ShellExecuteW`: побитовое совпадение SHA-256, старт `85,7 мс`, `1320×860`, `non_blank=true`, `console_windows=0`, `WM_CLOSE` `50,2 мс`, `orphans=0`.

---

## Этап 20. Шортхенды `grid-template`/`grid` и `calc()` с процентами в `background-size`/`background-position` — ЗАВЕРШЁН
- **Исправления движка**:
  1. **Полные шортхенды CSS Grid `grid-template` и `grid` (`crates/ferrum_css/src/style.rs`, `crates/ferrum_css/src/style/wide.rs`)**: реализован разбор `none`, `<rows> / <cols>` (включая треки без кавычек `grid-template-areas`), `<areas> / <cols>` и `auto-flow [dense]`, а также CSS-wide сбросы/наследование (`initial`/`inherit`/`unset`/`revert`). Ранее `grid-template: <rows> / <cols>` без `grid-template-areas` не задавал `grid-template-rows`, оставляя строки с нулевой высотой.
  2. **Корректный разбор `<length-percentage>` и `calc(...)` в `background-size`, `background-position` и `background-position-x/y` (`crates/ferrum_css/src/style.rs`, `crates/ferrum_layout/src/paint_and_hit.rs`)**: убран преждевременный вызов `parse_px` (который вычислял проценты внутри `calc(100% * 3)` и `calc(100% / 2)` относительно `font-size: 16px` как `48px` и `8px`); добавлен прямой разбор через `parse_length` (`parse_bg_pos_length` и обновлённый `parse_bg_dim`) и поддержка смешанных выражений `BgPos::Calc { px, ratio }` / `BgDim::Calc { px, percent }` при отрисовке фоновых спрайтов.
- **Тесты и обновлённые артефакты**:
  - Новый синтетический регрессионный тест: `page_input::grid_template_and_grid_shorthand_rows_and_calc_background_render_tiles` — **PASS** (попиксельная проверка сетки 3×3 с `grid-template` / `grid` и спрайтом через `calc(100% * 3)` / `calc(100% / 2)`).
  - `cargo test --workspace --locked --no-fail-fast -j 4`: **`726 passed; 0 failed; 41 ignored; 0 warnings`**.
  - `cargo build --release --locked --bin ferrum-browser -j 4`: PASS (0 предупреждений), `target/release/ferrum-browser.exe`, размер **`28 074 496` Б**, SHA-256 `933bf0a3073a7e3fb1e4ceedcdfc7c94a1b447a3fd38aa6df609e5383ecc8aa8`, `PE_MAGIC=0x20b`, `SUBSYSTEM=2 (WINDOWS_GUI)`.
  - Обновлённый ZIP: `target/qa-ferrum/release/ferrum-browser-0.3.0-windows-x64.zip`, размер **`10 965 034` Б**, SHA-256 `c422a32e0a1daa8c5b5875be5802305f6157672bccd789befc74cacca4aa6c18` (6 файлов); проверка распакованного EXE через `ShellExecuteW`: побитовое совпадение SHA-256, старт `66,7 мс`, `1320×860`, `non_blank=true`, `console_windows=0`, `WM_CLOSE` `46,9 мс`, `orphans=0`, локальный профиль создан.

---

## Этап 21. Комплексное ускорение рендеринга/прокрутки, исправление звука/видео YouTube, совместимости веб-рендеринга (WebP, `<canvas>`, `<iframe>`, CSS) и десктопный Visual QA — ЗАВЕРШЁН
- **Десктопный Win32 Visual QA-стенд (`tools/visual_qa.py`, `tools/visual_fixtures/`)**:
  - Автоматизированный Zero-dependency Python/Win32-харнесс с реальным вводом (клики, колесо мыши, `F12`), захватом окна через `PrintWindow`, COM-зондом WASAPI (`active_ratio`, `dropout_transitions`, пики громкости по PID дочернего воркера), локальными фикстурами (`compat.html`, `compat_tier1.html`, `scroll_stress.html`) и 6-секундным профилированием видео/аудио на YouTube (без обращения к CAPTCHA-страницам).
- **Совместимость веб-рендеринга и изображений (`crates/ferrum_image/**`, `crates/ferrum_net/**`, `crates/ferrum_css/**`, `crates/ferrum_js/src/{frames,web_apis}.rs`, `crates/ferrum_layout/**`, `src/tab/{frames,images,inspector}.rs`, `src/tab.rs`)**:
  1. **Чистый Rust-декодер WebP (`crates/ferrum_image/src/webp*`)**: полная реализация без внешних крейтов для RIFF `WEBP` (`VP8L` lossless со всеми 4 трансформациями, color cache, meta-prefix и LZ77 2D distance map; RFC 6386 `VP8 ` keyframe lossy с loop-фильтром; `VP8X` + `ALPH` + первый кадр `ANMF`), вызываемая до Windows WIC — WebP-миниатюры и спрайты теперь декодируются внутри zero-capability AppContainer.
  2. **SVG и URL/сеть**: UTF-8-безопасный сниффинг SVG с BOM / `<?xml?>` / `<!-- -->` / `<!DOCTYPE svg>`, рендеринг `<image href="data:...">` и `<text>`/`<tspan>` (ASCII + Latin-1/Кириллица); `Url::parse_subresource`/`join_subresource` и многострочные `data:`-URI по WHATWG URL §4.3 (с сохранением защиты от HTTP CRLF), пробелы в `; base64`, MIME `webp`/`avif`/`apng` и профильный заголовок `Accept` для `ResourceKind::Image` (без `image/avif`).
  3. **`<canvas>` и `<iframe>`**: `sync_canvas2d_to_dom` и `sync_webgl_to_dom` выставляют `rt.dom_mutated = true` (асинхронные `img.onload` и отрисовка по клику всегда перерисовывают холст); включено исполнение скриптов в `<iframe sandbox="allow-scripts">` с изолированными cookies/cache/sessionStorage и без доступа к parent VM/storage/channels; поддержка `about:blank` `iframe.contentDocument.open()/write()/close()` через дочерний `Tab`; исправлен триггер первичной отрисовки iframe и сбор логов консоли/сети вложенных `<iframe>` в `Inspector::collect`.
  4. **CSS и Layout**: поднят лимит `var(--...)` (`64 КиБ -> 4 МиБ`), добавлены CSS Nesting (`&`, вложенные правила и `@media`/`@supports`/`@container`/`@layer`) и `@scope`, экранированные `)` и `image-set()` в `extract_css_url`/`rewrite_stylesheet_urls`, многослойный `background-image` (`BackgroundLayer` + послойная отрисовка снизу вверх), дефолт `center` по CSS Backgrounds §3.6 для однокомпонентного `background-position`, `repeat(auto-fit/fill, <track>)` и `calc()`/`%` в `minmax()`, `<input type="image">` (UA-сброс, размеры и отрисовка), `appearance: none` для checkbox/radio, `content: url(...)` и непустые `::before`/`::after` `inline-block`/`flex`/`grid`-блоки, расчёт собственной ширины CSS Grid (`measure_grid_intrinsic_width`), расширенный `CSS.supports` (`is_supported_css_prop`) и безопасное кеширование light-DOM-узлов в `StyleCache` при наличии Shadow DOM (`reuse.rs`).
- **Аудио и видео YouTube (`crates/ferrum_platform/src/media/**`, `crates/ferrum_media/**`, `crates/ferrum_js/src/media*`, `src/tab/worker/**`)**:
  - Вынесен выделенный поток `ferrum-audio`, полностью отвязанный от декодирования видео; буфер WASAPI увеличен `100 мс -> 250 мс`; добавлены `IAudioClock::GetPosition`, автоматический fallback на `IAudioClient::GetMixFormat()` (32-bit float + линейный ресемплер), бесщелчковая рампа громкости `submit_scaled` без `Stop`/`Reset` и автовосстановление при `AUDCLNT_E_DEVICE_INVALIDATED` (вместо вечного `silent = true`).
  - Реализовано бесшовное продолжение MSE-потоков `Track::find_continuation` через `SourceBuffer.remove()` и хвостовые дозагрузки без сброса декодеров/аудио, расширен допуск склейки `track_ranges`, исправлены флаги ключевых кадров fMP4 (`mp4.rs:631`), добавлена 3-кадровая очередь NV12 с пулингом RGBA/NV12-буферов (`Decoder::receive_into`), высокоточный `Waiter` (`CreateWaitableTimerExW`), мгновенный `Player::set_frame_waker` (`JsRuntime::set_media_waker`/`take_dirty_media_nodes`/`has_playing_media`), отсечка лишних 20 Hz и MSE-перерисовок без `controls` и сохранение `user_activated` при навигации внутри той же вкладки.
- **Производительность рендеринга/прокрутки и `F12` DevTools (`crates/ferrum_render/**`, `crates/ferrum_platform/src/{pixels*,windows,sandbox}.rs`, `crates/ferrum_layout/**`, `src/tab/pointer.rs`, `src/tab.rs`, `src/tab/worker*`, `src/app.rs`, `src/main.rs`)**:
  - Ускорена растеризация: пропуск внутренней области в `draw_box_shadow` и `stroke_rounded_border` (4-rect fast path + AVX2 `fill_span`), AVX2 `composite_premul`, умножение на обратную величину в box-blur, кеш `resolve_primary_slot` и заимствование глифов без `Arc::clone`, переиспользуемые буферы `Painter` и кеш SVG-путей.
  - Ускорен вывод и IPC: постоянный `CreateDIBSection` + `BitBlt` (`present_rows`), `WindowWaker` (`PostMessageW(WM_APP_WAKE)`), буфер pipe `64 КиБ -> 4 МиБ` и односистемная пакетная пересылка dirty-полос (`Delta::send`/`receive` + double-buffered dirty copy).
  - Ускорены скролл и перерисовка: `PlacementCache` + `cull_y_min/max`, быстрый путь `:hover` (`apply_hover_styles` + `update_paint_styles`), дебаунс `Pointer::defer_retest` (120 мс при непрерывном скролле), частичная перерисовка грязного прямоугольника видео (`paint_webpage_clipped` + `node_viewport_rect`), 16 мс тайм-слайсинг гидратации при активном медиа и исправление `Frame::present` (якорение к верхнему левому углу без ~100 px чёрной полосы и искажения пропорций при открытии/закрытии `F12` DevTools).
- **Полная верификация и финальные релизные артефакты**:
  - `cargo check --workspace --tests --locked -j 4`: **0 ошибок, 0 предупреждений**.
  - `cargo test --workspace --locked --no-fail-fast -j 4`: **`757 passed; 0 failed; 41 ignored; 0 warnings`**.
  - `cargo test --locked -j 4 --test tab_processes`: **`16 passed; 0 failed`**.
  - `git diff --check`: **clean (0 замечаний)**.
  - **Живой Visual QA (Baseline -> Phase 5 Final)**:
    - `compat.html` + `compat_tier1.html`: **`8/8` багов исправлены** (WebP VP8L/VP8X в AppContainer, async & click `<canvas>`, `<iframe sandbox="allow-scripts">`, `about:blank` `contentDocument.write`, `<input type="image">`, `appearance: none`, multi-layer `background-image`, `>64 KiB var()`, CSS Nesting, `repeat(auto-fit, 80px)`, центрированный `width: auto` Grid, SVG `<image>`/`<text>`/комментарии, логи дочерних iframe в DevTools Console).
    - `F12` DevTools resize (YouTube и `compat_tier1`): **`0` чёрных верхних строк** (`zero_black_top_gap_ok=true`), 0 ошибок консоли YouTube.
    - `scroll_stress.html`: `14,6 FPS` (`p50 62,5 мс`, импульс `99,7 / 163,4 мс`) -> **`23,30 FPS`** (`p50 31,4 мс`, `max 63,6 мс`, импульс **`70,4 / 79,2 мс`**).
    - `en.wikipedia.org/wiki/Rust_(programming_language)`: `p50` кадра улучшился до **`32,2 мс`**, медианный импульс колеса `193,6 мс` -> **`163,0 мс`** (периодические спайки при длительном burst-скролле отмечены отдельно).
    - YouTube 6s WASAPI Audio (`aqz-KE-bpKQ`): обрывы до `state=0, peak=0.0` -> **`56/56` активных замеров за 12 с (`active_ratio=1.0`, `0` обрывов, `peak 0,066–0,477`)** + кросс-навигационный autoplay; все WebP-миниатюры сайдбара отображаются чётко.
    - YouTube 6s Video (`aqz-KE-bpKQ`): `0,76–1,62 FPS` (замирания `>2 с` / `5,06 с` на гидратации) -> макс. задержка при гидратации снижена в **7×** (`max 719 мс`, `p50 60,2 мс`), в установившемся режиме до **`~19 FPS`** (`31–64 мс`).
  - Финальный бинарник: `target/release/ferrum-browser.exe`, размер **`28 494 336` Б**, SHA-256 `1C6ED62C7E0B7D07EC2156344DD5869D85636D59F4AA4D48082C69E4F246223E`, `PE_MAGIC=0x20b`, `SUBSYSTEM=2 (WINDOWS_GUI)`.
  - Финальный ZIP: `target/qa-ferrum/release/ferrum-browser-0.3.0-windows-x64.zip`, размер **`11 182 887` Б**, SHA-256 `EB458F2A9F4A054B6DAC7AC5BDCBA73EA9D0A01869243D9B2E936D0274237B8A` (6 файлов под `ferrum-browser-0.3.0-windows-x64/`).
  - Распакованная проверка (`gui_audit.py --verify-unpacked`): побитовое совпадение SHA-256, `start_ms=44.5`, `window_size=[1320, 860]`, `non_blank=true`, `console_windows=0`, `close_ms=83.8`, `orphans=0`, `local_profile_created=true`.

---

## Этап 23. Покрытие байткода по профилю отказов — PR
- Ветка `perf/js-bytecode-coverage` (worktree `.zcode/worktrees/perf-js`, база `origin/main` fe64a58; влит актуальный `main` c PR1). Режим `js_bench --profile` (`examples/js_bench.rs`; вывод `--workloads` не менялся) снимает `take_function_profile` по нагрузкам и микроформам: замыкания, ветвления, вызовы методов, try/catch, вложенные стрелки.
- **Профиль отказов (до)**: `Statement` — `try/catch/finally` (микроформа «обёртка вокруг бросающей функции»: 496 мс интерпретатора на окно 40 прогонов + 233 мс `Expression` от `new Error`); `Call` — вызов по вычисляемому индексу (`dependent reads`: тело `batch` целиком в интерпретаторе, 1029 мс на окно). Отказы `Loop` на числовых циклах — намеренные (отдельная числовая ВМ). Уже покрыты байткодом: замыкания, ветвления с `continue`/`break` и метками, `for-of` по массивам, вложенные стрелки, вызовы методов по константе.
- **Расширения** (`vm/quick.rs`, `vm/quick/compiler.rs`, `compiler/loops.rs`): вызов по вычисляемому индексу (`Op::MethodDynamic`, получатель — сам объект) и `try`/`catch`/`finally` с идентификатором или без привязки: таблица обработчиков в `Program` (`start/end/target`, слот привязки, скрытый слот pending-ошибки), `Op::TryPush/TryPop/ThrowSlot`; перехват восстанавливает стек операндов, отложенные ссылки, снимок TDZ и закрывает итераторы (исходное исключение приоритетно); `finally` записан дважды (нормальный путь и переброс); abrupt-завершения (`break`/`continue`/`return`) через границу `try/finally` отклоняют компиляцию целиком. Функции без обработчиков исполняются прежним циклом диспетчеризации (регрессия dispatch-цикла от обёртки была измерена и устранена разделением путей: `branching loops` 4,2→7,7 мс на обёрнутом цикле → 4,0–4,2 мс после разделения).
- **Тесты**: `try_catch_finally_and_computed_callees_match_the_interpreter` — 9 форм против интерпретатора с контролем остатка бюджета (привязка, `finally` на обоих путях, ошибка внутри `catch`, замена pending-ошибки, `for-of`+`break` через обработчик, `continue`, вычисляемый вызов с получателем/аргументами, сообщение о не-функции, хойстинг `var`). Сверка с V8 (Node.js) для спорной формы вложенных `try`.
- **Профиль (после)**: `dependent reads` — интерпретатор 1029 мс → 0 (весь `batch` на байткоде); отказ `Statement` в «обёртке try/catch» исчез (остался только `Expression` от `new Error` — конструкторы отклоняются по дизайну).
- **Замеры**: парные прогоны `js_bench` (3 тройки AB/BA): `dependent reads` 92,3 → 81,3 мс (−11,9%), остальные — в пределах шума. `js_compare --batch 8 --rounds 3` (before `fe64a58`): `dependent reads` 93,2 → 84,0 мс, контрольные суммы всех нагрузок совпали, регрессий нет.
- **Верификация**: `cargo test -p ferrum_js` — 259 passed; Test262 (`language/statements/try`, `language/expressions/call`, `language/statements/for-of`, `built-ins/Array`) — своды побайтно совпадают с базовой ревизией `fe64a58` (той же сборкой); `cargo check --workspace --locked` — PASS.
- **Ограничение**: деструктуризация в `catch (…)`, `try` внутри выражений и abrupt через `try/finally` остаются на интерпретаторе (отклонение компиляции без частичного байткода); `new` в телах try продолжает отклонять функцию (конструкторы вне дизайна quick).

---

## Этап 22. Wave 2: CSS Stacking Contexts / Appendix E, Direct3D 11 GPU-презентер + NV12-композитор, Zero-Copy SHM, x86-64 AVX2 `asm!`, DXVA и скролл/видео на уровне Chrome 158 — ЗАВЕРШЁН
- **CSS Stacking Contexts, порядок отрисовки Appendix E, UA-контролы, фоны и декодеры JPEG/PNG (`crates/ferrum_css/src/{style.rs,style/wide.rs,ua.rs}`, `crates/ferrum_layout/src/{stacking.rs,paint_and_hit.rs}`, `crates/ferrum_image/src/{jpeg.rs,png.rs}`)**:
  1. **Контексты наложения и containing blocks**: добавлены парсинг и CSS-wide сбросы (`initial`/`inherit`/`unset`) для `backdrop-filter` / `-webkit-backdrop-filter`, `clip-path` / `-webkit-clip-path`, `mix-blend-mode`, `perspective` / `-webkit-perspective`, `transform-style: preserve-3d`, `contain` (`layout`/`paint`/`content`/`strict`), `will-change` и математических выражений `z-index: calc(...)`/`min`/`max`/`clamp`; `StyleData::{creates_stacking_context, establishes_containing_block, stacking_context_flags}` подключены в `stacking.rs` и `layout.rs` (в соответствии с W3C CSS Containment 3 / Chrome 158, `container-type: inline-size` не создаёт layout containment).
  2. **Appendix E, фон `<body>`, `appearance: none` и слои фона**: убран непрозрачный UA-фон с `html` и реализована пропагация фона `<body>` (цвет/градиент/изображение) на корневой холст до отрисовки `Layer::Negative(-1)` по CSS Backgrounds 3 §2.11.2; UA `<input type="checkbox">` / `<input type="radio">` переведены на `background-color: transparent; border: none` (нативная отрисовка только при `!appearance_none`); для блочных замещаемых элементов (`img { display: block }`) добавлена фаза `Phase::Replaced` в `Layer::Inline` (Appendix E шаг 7 поверх фонов соседних блоков, согласована с `visit_hits`); исправлены `ensure_bg_layer_slots` (сохранение одиночного `background-image` при многозначных `background-size`/`position`/`repeat`), 3/4-значный `background-position`, скруглённый клип `paint_bg_image_layer`, `mask-image: linear-gradient(...)` и позиционированный `::after` через `after_block`; добавлены `LayoutTree::{fixed_or_sticky_rects, has_fixed_background}`.
  3. **Декодеры изображений**: в `jpeg.rs` исправлен пропуск байт-стаффинга `0xFF 0x00` между прогрессивными сканами (`SOF2`), поддержаны многоскановые неинтерливные baseline-JPEG (`Ns == 1`), 4-компонентные Adobe CMYK/YCCK и 3-компонентные RGB (`APP14`), остановка `reset_for_restart` на не-RST маркерах, fallback на стандартные таблицы Хаффмана ITU-T T.81 Annex K, проверка 8-bit `SOF`, расширение деквантования до `i64` и кеш таблицы косинусов IDCT через `OnceLock`; в `png.rs` исправлено точное 16-битное сопоставление `tRNS` для grayscale и RGB + безопасная проверка границ чанков.
- **Direct3D 11 Hardware Presenter, GPU NV12-композитор и Zero-Copy AppContainer SHM (`crates/ferrum_platform/src/{d3d11*,shm.rs,windows.rs,sandbox.rs,lib.rs}`, `src/tab/worker/**`, `src/app.rs`, `src/main.rs`)**:
  - Нативный zero-crate D3D11 + DXGI Flip-Model (`DXGI_SWAP_EFFECT_FLIP_DISCARD`, `B8G8R8A8_UNORM`, tearing через `IDXGIFactory5`, fallback `Hardware -> WARP -> GDI DibBackbuffer` + восстановление при `DXGI_ERROR_DEVICE_REMOVED`/`RESET`), загрузка только грязных строк `[y0, y1)` через `UpdateSubresource`, 2-проходный GPU-композитинг с HLSL-шейдером NV12->BGRA (BT.709/BT.601, аппаратный bilinear, `RSSetScissorRects`) и наложением premultiplied UI-текстуры (`ONE / INV_SRC_ALPHA`) с сохранением HTML-контролов YouTube, субтитров и скруглённых углов `border-radius: 12px`.
  - 3-слотовый zero-copy транспорт кадров и NV12-видео (`FrameShm` + `VideoShm`) на `CreateFileMappingW` + `DuplicateHandle` без расширения прав AppContainer (с автоматическим fallback на pipe `Delta`), видео-only fast path (`present_video_only`) в обход перерисовки UI и хрома.
- **10 нативных x86-64 AVX2 `core::arch::asm!` ядер и оптимизация растеризации (`crates/ferrum_platform/src/pixels/asm_x64.rs`, `pixels.rs`, `media/color.rs`, `crates/ferrum_render/src/{canvas*,text*}`, `crates/ferrum_layout/src/effects/{filter,surface}.rs`)**:
  - Реализованы и подключены `fill_solid_u32_avx2_asm` (128 Б/итер), `fill_alpha_span_avx2_asm`, `composite_rgba_avx2_asm`, `composite_premul_avx2_asm`, `scale_premul_row_avx2_asm`, 2D `glyph_blend_avx2_asm` (глифы и вертикальные полосы теней), `resample_row_bilinear_avx2_asm`, overlap-safe `scroll_shift_rows_avx2_asm` (`shift_rows`/`shift_rect_rows`), 8-колоночный `box_blur_vertical_8cols_avx2_asm` и 32 пкс/итер `nv12_pair_rows_avx2_asm` с `vpmaddwd` (0-LSB bit-exact для BT.601/BT.709).
  - Добавлены `FxHasher` в `FontSystem`/`shape::Cache` (без `Arc::clone` глифов), `inner_clip_span` для скруглённых клипов, `Painter::scroll_rect_y` и `punch_transparent_rect`/`punch_transparent_rounded_rect` с `(1 - cov)` AA-углами для D3D11 Pass 2.
- **DXVA/D3D11 аппаратное декодирование, быстрый `:hover` и scroll-blit (`crates/ferrum_platform/src/media/{com,dxva,transform}.rs`, `crates/ferrum_media/**`, `crates/ferrum_js/src/media.rs`, `crates/ferrum_css/src/style/reuse.rs`, `crates/ferrum_layout/src/{layout,media}.rs`, `src/tab/{pointer.rs}`, `src/tab.rs`)**:
  - Подключён `IMFDXGIDeviceManager` + `MFT_MESSAGE_SET_D3D_MANAGER` с пулингом staging-текстур и автоматическим software fallback; сквозная передача `Nv12Frame` в GPU-оверлей без CPU-конвертации RGBA (`MediaSurface.gpu_overlay`, `Picture::to_rgba()` лениво).
  - Устранена причина 400 мс спайков на Wikipedia: в `reuse.rs` добавлен `HoverIndex` + локализованный `O(|changed_path|)` `StyleCache::compute_hover_delta` без каскадной инвалидации соседних поддеревьев + 250 мс/200 мс дебаунс при непрерывной прокрутке.
  - Реализован retained vertical scroll-blit (`RetainedScrollBuf` + `Painter::scroll_rect_y` + докраска только открывшейся полосы и `fixed_or_sticky_rects`) и 6 мс видео-приоритетный тайм-слайсинг гидратации.
- **Верификация, сравнение с Chrome 158 и релизные артефакты**:
  - `cargo check --workspace --tests --locked -j 4`: **0 ошибок, 0 предупреждений**.
  - `cargo test --workspace --locked --no-fail-fast -j 4`: **`788 passed; 0 failed; 41 ignored; 0 warnings`** (+31 новый тест Wave 2).
  - `cargo test --locked -j 4 --test tab_processes`: **`16/16 passed; 0 failed`** (AppContainer + zero-copy SHM).
  - `git diff --check`: **clean (0 замечаний)**.
  - **Живой Visual QA и сравнение с Chrome 158 (`tools/visual_qa.py --compare-chrome`, `1320×860`, потолок захвата `PrintWindow` ~32–34 Гц, без CAPTCHA URL)**:
    - `layers_compat.html`: **`6/6` карточек PASS** (включая ранее сломанные `1B will-change: transform`, `1C contain: layout paint`, `3D clip-path`, `3E backdrop-filter` и новую `6A/6B`: 3×3 сетка `appearance: none` `<input type="checkbox">` поверх картинки и `<body> #fff` vs `z-index: -1`), визуально совпадает с Chrome 158.
    - `compat_tier1.html`: **`8/8` карточек PASS** (`click_canvas_turned_green=true`, `zero_black_top_gap_ok=true`, чистые логи iframe).
    - `scroll_stress.html`: **`30,68 FPS`** (`p50 31,3 мс`, `p95 33,4 мс`, импульс `40,0 мс`) — **опережает Chrome 158** (`27,07 FPS`, `p50 31,2 мс`, старт `384,3 мс` против `1299,2 мс` у Chrome — **в 3,4× быстрее**).
    - `en.wikipedia.org/wiki/Rust_(programming_language)`: `2,79 FPS` (`p50 344,0 мс`, `max 531,0 мс`) -> **`22,07 FPS`** (**ускорение в 7,9×**), `p50` **`31,4 мс`** (на уровне Chrome `31,2 мс`), `max` снижен на 59% (`219,0 мс`).
    - YouTube 6s (`aqz-KE-bpKQ&t=15s`): в установившемся режиме **`22,19 FPS`** (`p50 31,6 мс`, на уровне Chrome `31,2 мс`), чистые BT.709-цвета, AA-углы `border-radius: 12px` и HTML-контролы поверх D3D11 NV12-оверлея, WASAPI аудио **`56/56` (`100%`, 0 обрывов)**, `F12` DevTools `zero_black_top_gap_ok=true`, 0 ошибок консоли.
  - **Артефакты релиза**:
    - Собранный Wave 2 EXE: `target/release/ferrum-browser-wave2.exe` (**`28 773 888` Б**, SHA-256 `C18AFFAE46344875C5AD4230B22FEBA1CD10525C3FA6B3FDC434879523C71339`, `PE_MAGIC=0x20b`, `SUBSYSTEM=2`; штатный `target/release/ferrum-browser.exe` был занят открытой сессией пользователя PID `5244` и не прерывался).
    - Релизный ZIP: `target/qa-ferrum/release/ferrum-browser-0.3.0-windows-x64.zip` (**`11 241 501` Б**, SHA-256 `9D812BB0529A2D33ADEF7D55E9B8C4BC2B955F880A1AD8152708612A85019DE8`, ровно 6 файлов под `ferrum-browser-0.3.0-windows-x64/` с `ferrum-browser.exe` = Wave 2 EXE).
    - Проверка распакованного EXE (`gui_audit.py --verify-unpacked`): побитовое совпадение SHA-256, `start_ms=107.2`, `window_size=[1320, 860]`, `non_blank=true`, `console_windows=0`, `close_ms=90.9`, `orphans=0`, `local_profile_created=true`.

---

## Этап 23. Wave 3: Ускорение JS в x86-64 `asm!` (ACG-safe), глубокая вложенность JS, независимый GPU-насос видео 60 FPS, `TabPool`, `adoptedStyleSheets` и CSS/Layout-совместимость — ЗАВЕРШЁН
- **JavaScript-движок и ACG-совместимое ускорение на x86-64 `asm!` (`crates/ferrum_js/**`)**:
  1. **Устранение `Maximum JavaScript nesting depth exceeded` и `Binary expression too deep`**: `MAX_NESTING_DEPTH = 1024`, итеративные цепочки `if / else if`, тернарных, бинарных, логических, унарных, присваивания, запятой, member/optional-chain в лексере, парсере, hoisting, VM, компиляторе корутин и итеративном `Drop` для `JsExpr`/`JsStmt`; холодные ветки помечены `#[inline(never)]` для безопасного прохождения 300+ истинной вложенности выражений и IIFE.
  2. **100% ACG-совместимые x86-64 `asm!`-ускорители (без RWX-страниц и без ослабления AppContainer)**:
     - **AVX2 `asm!` JS-лексер** (`lexer/asm_x64.rs`, 32 Б/итер с runtime AVX2-диспетчеризацией и скалярным fallback) для быстрого сканирования идентификаторов, строк, пробелов и однострочных комментариев.
     - **Win64 `global_asm!` Direct-Threaded Bytecode VM** (`vm/asm_x64.rs`, 36 инструкций, PIC-таблица переходов, побитово точный переносимый fallback), подключённая в `vm/numeric_loop.rs` (`for`/`while`, `TypedArray`, плотные массивы, запись свойств).
  3. **VM/GC, многопоточный предпарсинг и Web APIs**: нулевые внешние крейты `FxHashMap` (`value/fxhash.rs`), Object Shapes + monomorphic `MemberIc`, быстрые пути `ObjectKind::Ordinary`, вызовы функций без клонирования параметров, ускорение GC (250 мс шаг), потокобезопасный `Send + Sync` `ferrum_js::pre_parse_script` (`PreParsedScript`, `eval_pre_parsed`), `new CSSStyleSheet()` (`replaceSync`/`replace`/`insertRule`/`deleteRule`), `Document`/`ShadowRoot.adoptedStyleSheets`, `HTMLDialogElement.{showModal,show,close}`, `ErrorEvent` на `window` при неперехваченных ошибках.
  4. **`cargo run --release --locked --example js_bench`**: `byte stream 5.019 ms`, `integer sum 1.756 ms`, `dense array 1.404 ms`, `typed array 1.442 ms`, `indexed object 1.398 ms`, `object literals 34.944 ms`, `property writes 1.110 ms`.
- **Независимый GPU-насос видео, пул воркеров `TabPool` и предкомпиляция DXBC (`crates/ferrum_platform/src/d3d11*`, `crates/ferrum_media/src/playback.rs`, `src/tab/{pool.rs,worker/**}`, `src/tab.rs`, `src/app.rs`, `src/main.rs`)**:
  - `DirectVideoPump` + `VIDEO_FRAME` (tag 12) + `DirectVideoPacket` + `Host::direct_video` с атомарной защитой `epoch` отправляют свежие кадры `Nv12Frame` напрямую в `VideoShm` -> `D3d11Presenter::present_video_only()` в обход пауз JS-гидратации (сохраняя `#![forbid(unsafe_code)]` и 100% независимый WASAPI-поток).
  - Многопоточный `TabPool` (`min(available_parallelism, 4).max(2)`): фоновое декодирование изображений/иконок/веб-шрифтов, парсинг внешнего CSS и переписывание URL, `pre_parse_script` для JS, параллельный парсинг `<style>`, декодирование `data:`/`blob:` CSS-картинок и полосной `Delta::between` / `Frame::present_dirty`.
  - Предкомпилированы `vs_main.dxbc`, `ps_ui.dxbc`, `ps_nv12.dxbc` (`fxc /O3`, `include_bytes!` + compile-time FNV-1a проверка, ленивая загрузка `d3dcompiler_47.dll` только при fallback и `d3d11::prewarm()` на старте `main()`).
  - Устранены ложные инвалидации `RetainedScrollBuf` от мигания каретки без фокуса и пустых JS-тиков, добавлен локальный clipped `:hover` repaint (`pending_hover_nodes`) и 120 мс дебаунс колеса.
- **CSS Layout, Grid-перекрытия, `<dialog>` Top-Layer, Shadow DOM и Google `data:image` (`crates/ferrum_{html,css,layout}`, `src/tab/images.rs`)**:
  - `<button>` выведен из `intrinsic_replaced_size` (с сохранением вертикального центрирования текста при избыточном `line-height`), исправлены растяжение кнопок в перекрывающихся 3×3 CSS Grid (`grid-column: 1 / -1`) и `position: absolute; inset: ...`, расчёт отрицательных линий и распределение ширин в `grid.rs`, `Display::InlineGrid`.
  - Переписан `place_absolute` для полного горизонтального и вертикального центрирования `inset: 0; margin: auto` (включая `fit-content`/`max-*`/`<img>`), добавлен `Layer::TopLayer` для `<dialog:modal>` и UA-правила `dialog`/`[popover]`, исправлен `record_bounds` (`in_fixed` и `overflow_hidden` клипы).
  - Исправлено декодирование CSS Syntax 3 hex-экранирований и сбалансированных скобок в `data:` URL (устранены все 7 ошибок `CSS data: image decode failed` на `google.com`), реализованы `clip: rect(...)` / `clip-path: inset(...)`, `accent-color` для чекбоксов, `Document::{set,all}_adopted_stylesheets` и синхронное декодирование `data:` `<img>` на первом кадре.
- **Верификация, сравнение Chrome 158 vs Wave 2 vs Wave 3 и релизные артефакты**:
  - `cargo test --workspace --locked --no-fail-fast -j 4`: **`853 passed; 0 failed; 41 ignored; 0 warnings`** (+65 новых тестов Wave 3).
  - `cargo test --locked -j 4 --test tab_processes`: **`16/16 passed; 0 failed`** (AppContainer + ACG + SHM + GPU video pump).
  - `git diff --check`: **clean (0 замечаний)**.
  - **Живой Visual QA и сравнение с Chrome 158 (`tools/visual_qa.py --compare-chrome`, `1320×860`, без CAPTCHA URL)**:
    - `wave3_compat.html` + `F12`: **4/4 карточек PASS, 0 ошибок консоли** (побитово совпадает с Chrome 158: `DEEP JS OK 4/4`, клик по перекрытой 3×3 кнопке #5 `Grid=1 (5)`, растянутая кнопка `inset: 34px 18px` + `pointer-events: none` `CLICK OK!`, `adoptedStyleSheets: ACTIVE (OK)` с загрузкой `/tile/5.png`, `<dialog open>` поверх `z:20` сайдбара, `accent-color` зелёный, `display: contents` 3×2 и центрированный `inset: 0; margin: auto`).
    - `layers_compat.html`: **6/6 PASS**, 0 регрессий.
    - Живая `https://www.google.com` (обычная главная, без CAPTCHA): все **7 иконок** GDPR-окна отображаются чётко, **0 ошибок консоли** (в Wave 2 было 7× `CSS data: image decode failed`), чистая главная после «Отклонить все» (честно отмечено: сильный оверскролл внутреннего контейнера GDPR и 14 px полоса трека справа на непереполненной странице остаются минорными задачами).
    - **Холодный старт**: `about:blank -> Window` **`299,5 мс`** (быстрее Chrome `316,4 мс`); `scroll_stress.html -> First Non-Blank Paint` **`329,3 мс`** против `384,3 мс` в Wave 2 и `1332,4 мс` у Chrome (**в 4,05× быстрее Chrome**).
    - **`scroll_stress.html`**: **`31,33 FPS`**, `p50/p95/max` **`31,3 / 32,6 / 32,8 мс`**, импульс **`37,3 / 38,4 мс`** — **быстрее Chrome 158** (`27,09 FPS`, `31,1 / 35,0 / 35,8 мс`, `38,8 / 41,4 мс`).
    - **Wikipedia (`Rust`)**: `p50` **`31,5 мс`** (на уровне Chrome `31,2 мс`), `max` снижен до **`156,4 мс`** (против `219,0 мс` в Wave 2), `18,54 FPS`, медианный импульс `190,1 мс` (против `39,0 мс` у Chrome — честно отмечено как оставшийся резерв оптимизации).
    - **YouTube 6s (`aqz-KE-bpKQ&t=15s`)**: на начальной гидратации **`31,51 FPS`** (`p50/p95/max` **`31,3 / 34,5 / 62,4 мс`**, джиттер `4,3 мс`, WASAPI **`28/28 = 100%`** — 5-секундное замирание гидратации полностью устранено, паритет с Chrome `32,01 FPS`); в установившемся режиме **`31,32 FPS`** (`31,4 / 34,3 / 64,7 мс`, джиттер `4,9 мс`, WASAPI **`28/28 = 100%`** — паритет с Chrome `31,67 FPS`, рост с `22,19 FPS` / `408 мс max` в Wave 2), скруглённые углы, WebP-миниатюры, `F12` `zero_black_top_gap_ok=true`, 0 ошибок консоли.
  - **Артефакты релиза**:
    - Финальный бинарник: `target/release/ferrum-browser.exe` (идентичная копия `target/release/ferrum-browser-wave3.exe`), размер **`29 127 680` Б**, SHA-256 `5347E44D5A5D0BC057863339AC709191C5D934A3A2545402B820F056ECA13359`, `PE_MAGIC=0x20b`, `SUBSYSTEM=2 (WINDOWS_GUI)`.
    - Финальный ZIP: `target/qa-ferrum/release/ferrum-browser-0.3.0-windows-x64.zip`, размер **`11 371 022` Б**, SHA-256 `56F363ED5804C871DFE23A417C5DA4F9F9EA4D4739EA7F9CDED6365BC1AE8E8A` (ровно 6 файлов под `ferrum-browser-0.3.0-windows-x64/`).
    - Проверка распакованного EXE (`gui_audit.py --verify-unpacked`): побитовое совпадение SHA-256, `start_ms=75.6`, `window_size=[1320, 860]`, `non_blank=true`, `console_windows=0`, `close_ms=84.2`, `orphans=0`, `local_profile_created=true`.

---

## Этап 20. Исправление соответствия ECMA-262 по итогам Test262-аудита — ЗАВЕРШЁН
- Работа велась в ветке `fix/ecma-conformance` (worktree `.zcode/worktrees/ecma-conformance`, база `main` 85fcf8d); основное дерево с чужими незакоммиченными правками не изменялось.
- **Annex B String** (`crates/ferrum_js/src/vm/strings.rs`, `vm.rs`): 13 legacy HTML-методов `String.prototype` по `CreateHTML` (`anchor`, `big`, `blink`, `bold`, `fixed`, `fontcolor`, `fontsize`, `italics`, `link`, `small`, `strike`, `sub`, `sup`) с `length`/`name`/дескрипторами; алиасы `trimLeft`/`trimRight` разделяют функции с `trimStart`/`trimEnd`.
- **Annex B RegExp** (`crates/ferrum_js/src/vm/patterns.rs`, `regexp.rs`): legacy-аксессоры `RegExp.input`/`$_`, `lastMatch`/`$&`, `lastParen`/`$+`, `leftContext`/``$` ``, `rightContext`/`$'`, `$1`..`$9` с проверкой receiver `%RegExp%`; `RegExp.prototype.compile` отклоняет подклассы; исправлены невалидные `\c`-экранирования.
- **Eval и Annex B.3.3** (`crates/ferrum_js/src/vm.rs`, `vm/scopes.rs`, `value.rs`): реализованы `EvalDeclarationInstantiation` (глобальные/локальные декларации, `CanDeclareGlobalVar`/`CanDeclareGlobalFunction`, deletable-привязки, сохранение дескрипторов) и web-legacy хойстинг блочных function declarations для eval/function/global code.
- **Лексер/парсер** (`lexer.rs`, `parser.rs`, `parser/{classes,modules,targets}.rs`): HashbangComment в Script/Module/eval (LF/CR/LS/PS и без завершающего перевода), early errors для экранированных keywords/`new.target`/меток, унарного основания `**`, strict legacy-экранирований; исправлен разбор `/` после объектного литерала (`2n / {...}`).
- **Runtime-края** (`vm/intrinsics.rs`, `vm/primitives.rs`, `vm/classes.rs`, `vm.rs`, `vm/assignment.rs`): дескрипторы и `newTarget.prototype` у `WeakRef`/`FinalizationRegistry`; запрет приватных элементов на non-extensible объектах; `PutValue` через `ToObject` для примитивной базы; резолв идентификатора до RHS простого присваивания (strict unresolvable -> `ReferenceError`).
- **Верификация**:
  - `cargo build --locked --example test262` — PASS, 0 предупреждений.
  - Test262: `language/eval-code` 452/452, `annexB/language` 763/763, `annexB/built-ins/String` 208/210 (2 `instruction budget`), `annexB/built-ins/RegExp` 106/110 (4 `instruction budget`), `built-ins/WeakRef` + `FinalizationRegistry` 148/148, `language/statements/class/{elements,subclass}` 3373/3373, `language/identifier-resolution` 22/22, `language/types/reference` 45/45, целевой parser-набор 1903/1915 (12 `instruction budget`, 0 семантических провалов).
  - Полный прогон 20 базовых разделов на ветке: `64 752 / 65 951` до ретрая (944 `instruction budget`); новых семантических регрессий в целевых наборах не выявлено.
  - Репозиторные JS-тесты (`ecma_conformance`, `js_classes`, `js_regexp`, `js_scopes`, `js_promises`, `js_iterators`, `js_async_iterators`, `js_intl`, `js_temporal`): **126 passed; 0 failed**.
  - Ограничения: 12 режимов lone-surrogate/BMP упираются в бюджет/UTF-8 парсер; 5 файлов `property-escapes/generated` — расхождение Unicode 18.0 vs Test262 17.0.0; `staging/` и `$262.*` host hooks не прогонялись.

---

## Этап 21. WebIDL-окружение событий и DOM для аттестации BotGuard — PR
- Работа велась в ветке `fix/js-webidl-botguard-env` (worktree `.zcode/worktrees/yt-fix`, PR #6); в ветку влит актуальный `origin/main` fa95798, изменения оформлены отдельным PR без снимка RC10 и временной диагностики.
- **События** (`crates/ferrum_js/src/events.rs`, `vm/objects.rs`, `vm/proxy_object.rs`): WebIDL-дефолты полей (`metaKey=false`, нулевые координаты, `relatedTarget=null` и т. д.), `getModifierState`, `initMouseEvent`, `initKeyboardEvent`, `initMessageEvent`; подклассы событий наследуют инициализацию базового интерфейса через цепочку прототипов; прототипы получили перечислимые WebIDL-члены в порядке Chromium; собственные поля экземпляра скрыты из `Object.keys`/`for..in`/`Object.getOwnPropertyNames`/`hasOwnProperty`/дескрипторов (кроме `isTrusted`), включая запросы через `Proxy`; явно определённые через `Object.defineProperty` свойства остаются отражаемыми, а обновления при `dispatch` сохраняют дескрипторы (`relatedTarget` у замороженных/запечатанных событий); `getModifierState` пробрасывает ошибки преобразования DOMString; `MessageEvent.ports` по умолчанию — пустой массив, переданная последовательность портов валидируется поэлементно во время итерации с закрытием итератора при ошибке, преобразуется в массив и копируется; числовые аргументы legacy-инициализаторов приводятся к WebIDL `long`/`short`/`unsigned long` с сохранением исключений преобразования; brand интерфейса фиксируется при создании события и не зависит от последующей смены прототипа; инициализаторы и `getModifierState` проверяют brand своего интерфейса (включая подклассы) до преобразования аргументов и изменения состояния, а удаление скрытых полей не стирает внутренние данные; проверка `Object.defineProperty` и `Object.isFrozen`/`isSealed` учитывает только видимые скрипту свойства события.
- **DOM/CSS/Navigator** (`interfaces.rs`, `web_apis.rs`): `@@toStringTag` для DOM-интерфейсов; распознавание стандартных CSS-свойств для атрибутов `CSSStyleDeclaration` (включая `vector-effect`, `position-anchor`, `line-clamp`, `webkit-*`) отделено от фактического набора `CSS.supports()`; WebIDL-геттеры `Navigator.prototype` (`plugins`, `mimeTypes`, `permissions`, `webdriver`); `Permissions.prototype.query` без жёсткой проверки receiver; `HTMLMediaElement.prototype.canPlayType` с brand-check.
- **JS-семантика** (`vm.rs`, `lexer.rs`, `vm/*.rs`): V8-совместимые сообщения о чтении/записи/удалении свойств `null`/`undefined`, `toString(radix)`, незавершённых строках, `Function.prototype.toString`; уточнён порядок вычисления ключа и `delete`; исправлен дедлайн `requestIdleCallback` от `start`.
- **Тесты**: добавлен `tests/webidl_environment.rs` (22 регрессии, включая отражение пользовательских и явно определённых свойств событий, скрытие внутренних полей через `Proxy`, подклассы событий, аргументы legacy-инициализаторов, преобразование аргумента `getModifierState`, порты `MessageEvent` и их поэлементное sequence-преобразование с закрытием итератора, WebIDL-преобразование чисел, brand-check инициализаторов и `getModifierState`, устойчивость brand к смене прототипа, удаление скрытых полей без потери состояния, сохранение целостности frozen/sealed-событий при `dispatch` и через `Proxy`, запрет определения скрытых полей на нерасширяемом событии).
- **Верификация**:
  - `cargo check --workspace --locked` — PASS.
  - `cargo test --workspace --locked` — PASS (1141 passed, 0 failed, 83 test-бинарника/doc-теста).
  - Test262 (`built-ins/Proxy`, `built-ins/Object/defineProperty`, `built-ins/Object/defineProperties`, `built-ins/Object/freeze`, `built-ins/Object/seal`, `built-ins/Object/isFrozen`, `built-ins/Object/isSealed`, `built-ins/Reflect/defineProperty`): 4546/4546 режимов passed (2288 файлов; 37 файлов пропущено — host hook).
  - Ранее на базе b04057a релевантные наборы (`language/expressions/assignment`, `language/types/reference`, `language/expressions/delete`, `language/expressions/optional-chaining`, `built-ins/Function/prototype/toString`, `language/statements/for-in`, `language/expressions/call`): 1586/1598 режимов passed (903 файла); 8 `instruction budget`, 4 известных несвязанных падения (`assignment-operator-calls-putvalue-lref` и duplicate `__proto__` в парсере), 9 файлов пропущено (host hook/async-module).
- **Ограничение**: полное устранение остановки YouTube в этом PR не заявляется; изменения — часть расследования отклонения BotGuard/PoToken-аттестации, следующий агент продолжит проверку по логу `integrityToken`/`webResponse`.

---

## Этап 22. Ленивое формирование стека ошибок JavaScript — PR
- Работа ведётся в ветке `perf/js-iteration-and-error-stack` (worktree `.zcode/worktrees/perf-js`, база `main` a1cdc9d). Тема исполнителя C: скорость ferrum_js; пункт 1 задания (безобъектный итератор `for-of` по массивам) уже был реализован в базовой ревизии (`RecordState::FastArray` в `vm/iteration.rs`: без `{value, done}`-объекта на шаг и без строковых ключей, с материализацией при первом внешнем обращении) — дополнительной правки не требует, подтверждено отсутствием регрессий в `js_compare`.
- **Ленивый стек** (`crates/ferrum_js/src/errors.rs`, `value.rs`, `lib.rs`): `ErrorData.trace` хранит `Rc<Trace>` — снимок кадров вместо готовой строки. Каждый кадр — только разрешённые в момент броска данные: имя (`JsString`), адрес (`JsString`), строка/колонка (`u32`), признак `new`, варианты native/wasm/script; ссылок на `ScriptOrigin`, тексты исходников и окружения исполнения нет (замечание ревью снято: удержанные ошибки не продлевают жизнь исходников). Повторяющиеся адреса и имена рекурсивных стеков интернируются в билдере. Текст `\n    at …` строится при первом чтении `.stack` и кэшируется (`OnceCell<Rc<str>>`); 1–2 кадра хранятся инлайн (`TraceEntries::One/Two`), глубокие стеки — `Vec` с сохранением ёмкости (амортизированно линейно, замечание ревью снято). URL документа по умолчанию вычисляется только когда кадру без собственного адреса он нужен. Правила отбора кадров сохранены дословно (пропуск конструктора Error на вершине, `captureStackTrace(target, omit)`, лимит 32 кадров, санитизация 128/512). Имена фиксируются в момент броска — последующее переименование функции не меняет текст (тест `stack_snapshot_freezes_names_at_creation`).
- **Тесты**: `crates/ferrum_js/tests/js_error_stack.rs` — 3 теста семантики снимка + `#[ignore]`-бенчмарк создания ошибок; ошибка создаётся внутри рекурсии на заявленной глубине (замечание ревью снято). Медианы 9 прогонов, пары AB/BA: `shallow new Error` −22,8% (257,7→198,9 мс), `throw+catch depth 12` −37,5% (248,2→155,2), `depth 32` −36,1% (257,2→164,3), с чтением `.stack` −30,8% (259,3→179,4); 35/36 парных сравнений в пользу новой версии.
- **Верификация**:
  - `cargo check --workspace --locked` — PASS, 0 предупреждений.
  - `cargo test --workspace --locked --no-fail-fast` — 110 бинарников, 2147 passed; единственный провал — флак `ferrum_net http2 large_upload…` (os error 10054 на loopback под полной нагрузкой четырёх агентов), изолированно 20/20 и 1/1 PASS; к ferrum_js отношения не имеет. Дополнительно `webidl_stack_and_yt_conformance` 14/14, `ecma_conformance` 64/64, `engine_compatibility` 10/10.
  - Test262 (`built-ins/Error`, `language/statements/for-of`, `built-ins/Array`; worker из a1cdc9d против финальной версии): TSV побайтно идентичны, 186/186, 1442/1442, 6103/6129; `annexB/built-ins/Error` в закреплённой ревизии архива отсутствует.
  - `js_compare --batch 8 --rounds 3` (before abf9fa2 → после): контрольные суммы всех 15 нагрузок совпали, расхождения медиан в обе стороны в пределах шума (±10–20% между раундами).
- **Ограничение**: чтение `.stack` при первом обращении форматирует снимок (дальше из кэша) — на нагрузке «с чтением» это перекрыто экономией создания; путь `Error.captureStackTrace` для обычных объектов по-прежнему форматирует сразу (явное намерение пользователя).






