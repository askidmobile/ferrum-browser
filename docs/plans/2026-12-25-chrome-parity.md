# План: Паритет Ferrum Browser с Chrome (1:1 или быстрее)

**Дата:** 2026-12-25
**Статус:** 📝 Планирование
**Приоритет:** P0
**Спецификация:** [docs/specs/2026-12-25-chrome-parity.md](../specs/2026-12-25-chrome-parity.md)

## Цель

Довести Ferrum Browser до отношения Ferrum/Chrome ≤ 1,0 на реальных страницах и тяжёлых сценариях, закрыть GC/память, таймеры/observers и визуально-функциональные дефекты; для JS-групп `js_bench` — закрыть `calls` раундом 3 без JIT и подготовить полный JS-паритет только после решений Q-001/Q-002.

## Текущее состояние

Рабочая база: `main fb24ddc` (25.12.2026), release-сборка `target/release/ferrum-browser.exe` от 25.12 07:23. Спецификация и этот план находятся в ветке `docs/chrome-parity-spec` (worktree `X:\BrowserRust\.zcode\worktrees\spec-chrome-parity`).

**Затронутые модули и текущие точки входа:**

- **Стили:** `crates/ferrum_css/src/style/reuse.rs` — `StyleCache::compute`, локальный дельта-путь `FAST_DELTA_MAX = 512`, `try_variable_delta` (не покрывает `body`/`:root`-переменные и `transition_color`), `Elements::prepare` (полный O(N) проход), `ChangedParts`, `StyleSummary`; `crates/ferrum_css/src/style.rs` (`has_active_motion`), `motion.rs`, `variables.rs`, `ua.rs`.
- **Вёрстка и инвалидация:** `crates/ferrum_layout/src/layout.rs` (`plan_update`, `collect_escaped_floats`), `box_model.rs` (`paint_bands`), `stacking.rs` (`PaintBandCache`), `paint_and_hit.rs`, `leading.rs`; `crates/ferrum_js/src/view/refresh.rs` (`pending_paint_styles`, paint-only fast-path, `plan_update`), `src/tab.rs` (`ensure_layout`, `refresh_animated_layers`).
- **Capture/paint:** `crates/ferrum_js/src/view.rs` (`View`), `view/refresh.rs` (дельта-`capture`), `crates/ferrum_render/src/lib.rs`, `crates/ferrum_layout/src/stacking.rs`.
- **GC/память/DOM:** `crates/ferrum_html/src/dom.rs` (`Document { nodes: Vec<Node> }`, `alloc_node`, `detach`; арена append-only), `crates/ferrum_js/src/web_apis.rs` (`dom_wrappers`, `wrap_dom_node`, `unwrap_dom_node`), `value.rs`/`value/arena.rs` (`HeapArena`), `vm.rs` (`collect_garbage_mode`, `collect_garbage_inner`, `maybe_collect_garbage`, `call_depth`, `TASK_STEP_BUDGET`), `vm/reclaim.rs` (очередь отложенного освобождения), `tests/js_gc_pause.rs`, `tests/js_gc_memory.rs`.
- **Таймеры/observers:** `crates/ferrum_js/src/vm.rs` (`run_timers_bounded`, `checkpoint_inner`), `vm/timers.rs` (`requestIdleCallback`, rAF/таймеры), `timers.rs`, `observers.rs` (`must_flush_callback`), `tests/js_scheduling.rs`, `tests/anim_motion_scroll.rs`.
- **JS calls:** `crates/ferrum_js/src/vm/quick.rs`, `vm/quick/compiler/loops.rs`, `vm/numeric_loop.rs`, `vm/numeric_loop/compiler/{table.rs,...}`, `vm/numeric_vm.rs`, `vm/numeric_fn.rs`, `crates/ferrum_platform/src/js_vm.rs`, `js_vm/asm_x64.rs`; инструменты `examples/js_bench.rs`, `tools/js_compare.py`; документы `docs/JS_ENGINE_V2_PLAN.md`, `docs/JS_PERF_BASELINE.md`.
- **Визуальная/функциональная совместимость:** `crates/ferrum_js/src/interfaces.rs`, `web_apis.rs`, `children.rs`, `forms.rs`, `crates/ferrum_render/src/canvas2d.rs` и `canvas2d/bitmap.rs`, `tools/css_reftests.py`, `tools/visual_qa.py`, `tools/visual_fixtures/`.
- **Измерения (сейчас в игнорируемом `target/`):** `target/agent-tools/chrome-compare/` (`chrome_measure.py`, `ferrum_measure.py`, `summarize.py`, `make_tables.py`, `verify_numbers.py`, `cdp_ws.py`), `target/agent-tools/perf-analysis/` (фикстуры), `examples/startup_metrics.rs`, `examples/page_probe.rs`; исторический отчёт `target/agent-tools/research/compare-chrome-ab3dffa.md`.

**Ближайшие разрывы, которые закрывает план:**

| Область | Сейчас | Цель |
|---|---|---|
| Wikipedia article style | ~244 мс против 43,3 мс Chrome (~5,6×) после #134 | ≤1,0× Chrome |
| Wikipedia layout | ~177–185 мс против 83,9 мс (~2,1×) | ≤1,0× Chrome |
| Тяжёлые фикстуры | layout paint-only 24–73 мс/4 с; style/кадр ~2,1–2,4× Chrome; `transition_color` 100% кадров >50 мс | layout ≤1,2×, style+layout ≤1,2×, >50 мс не больше Chrome |
| GC/память | burst 3,80 мс, но пик ~708–732 МиБ при многомиллионном синхронном вызове; DOM-арена растёт append-only | паузы ≤16 мс, peak в бюджете Q-004, DOM ≤1% роста |
| Таймеры/observers | setTimeout 2522 мс/20 с (Chrome 66 мс), due→start p95 96 мс (Chrome 14 мс), idle-колбэк до 697 мс | `m=base:2104`=0, сумма ≤1,25× Chrome, due→start ≤2× до JIT, observer style ≤1,25× |
| JS calls | 1,22× Chrome; overall 6,89×; groups 1,94–59,3× | calls ≤1,00× (условный P1); полный JS — после Q-001/Q-002 |

**Проверочная база:** `css_reftests` 60/60 exact; workspace на #134 — 112 наборов `ok` с `-j 2`; `ferrum_js` 336/336 в обычном и `portable-kernels`; Test262 102 729/103 536; известные флейки `ferrum_net http2`, `tab_processes`, `anim_motion_scroll`. Chrome на машине — 159.0.8154.113.

## Архитектура решения

```mermaid
flowchart TD
    FIX[Фикстуры tools/perf_fixtures + manifest.sha256] --> HARNESS[tools/chrome_compare: CDP Chrome vs Ferrum]
    HARNESS --> REPORT[Сырые JSON, медианы, отчёт]
    REPORT --> GATES[Ворота фаз и приёмки]

    subgraph STYLE[Стили]
        S0[StyleCache::compute] --> S1[DeltaScope: body/:root vars, transitions, attr changes]
        S1 --> S2[try_variable_delta + ChangedParts]
        S2 -->|не доказано| SF[Полный pass / консервативный fallback]
        S2 --> S3[ComputedStyle map + Summary]
    end
    STYLE --> LAYOUT[Инкрементальный layout: plan_update + dirty reasons]
    LAYOUT -->|paint-only| PAINT[pending_paint_styles + update_paint_styles]
    LAYOUT -->|geometry| PAINT2[View::capture delta + PaintBandCache + damage]
    PAINT --> GATES
    PAINT2 --> GATES

    subgraph MEM[Память]
        DOM[Document slots + generation NodeId + free-list] --> GC[HeapArena / collect_garbage safe points / reclaim queue]
        GC --> METRICS[GC pauses, peak RSS, JS heap accounting]
    end
    MEM --> GATES

    subgraph LOOP[Event loop]
        T[run_timers_bounded / rAF / idle] --> O[observers flush budgets]
        T --> GATES
        O --> GATES
    end

    subgraph JSCALLS[Условный JS-трек]
        Q[Q-001/Q-002 gate] --> R3[Раунд 3 calls: numeric VM, quick, DR-1]
        R3 --> JSG[js_compare.py]
    end
    JSG --> GATES

    subgraph VIS[Визуально-функциональный трек]
        V1[SmartCaptcha fixtures/live] --> V2[VisualEditor editing APIs]
        V2 --> V3[Google legacy + visual_qa + css_reftests]
    end
    VIS --> GATES
```

**Поток данных измерения:** фикстура/страница → `chrome_measure.py` (CDP `Performance.getMetrics`, `TaskDuration`, longtasks) и `ferrum_measure.py` (`startup_metrics`/`page_probe` + внутренние счётчики) → `summarize.py`/`make_tables.py` → `verify_numbers.py` сверяет отчёт с сырыми JSON → гейт фазы.

## Реализация по слоям

### Слой 1: Измерения, фикстуры и ворота

**Файлы:**
- [ ] `tools/chrome_compare/README.md` — протокол замера (Load ≤20%, версия Chrome, batch/rounds, одинаковый режим p95, сырые JSON).
- [ ] `tools/chrome_compare/{cdp_ws.py,chrome_measure.py,ferrum_measure.py,summarize.py,make_tables.py,verify_numbers.py}` — перенести проверенные скрипты из `target/agent-tools/chrome-compare/` в отслеживаемые файлы; убрать зависимость от временных путей.
- [ ] `tools/chrome_compare/run.py` — единая команда прогона группы фикстур с записью `target/chrome-compare/raw/` и `summary.json`.
- [ ] `tools/perf_fixtures/` — отслеживаемые копии фикстур `raf_mutate`, `transition_color`, `raf_read_28k`, `raf_read_anim`, `raf_read_leaf`, `google_legacy_dark`, `wikipedia_article`, `wikipedia_main` (или загрузчик с фиксированным хэшем), `manifest.sha256`.
- [ ] `tools/fixtures/README.md` — происхождение, ревизия, SHA-256, допустимые отличия.
- [ ] `docs/JS_PERF_BASELINE.md` — зафиксировать текущие `main_r2_compare_20261224.txt` (6,89×, calls 1,22×, группы) и этап 0 (16,34×, calls 97,65×) с датой и версией Chrome; дальнейшие замеры дописываются сюда.
- [ ] `tools/js_compare.py` — убедиться, что протокол (batch=8, ≥3 раунда, медианы, обработка Chrome <0,05 мс) воспроизводим из чистой копии; при необходимости добавить `--load-guard`/запись версии Chrome в отчёт.

**Команды:**

| Команда | Вход | Выход | Назначение |
|---|---|---|---|
| `python tools/chrome_compare/run.py --group pages --browser <chrome.exe> --rounds 3` | фикстуры, Chrome | `summary.json`, таблица, отчёт | CDP-сравнение страниц |
| `python tools/chrome_compare/run.py --group heavy --browser <chrome.exe>` | 3 тяжёлые фикстуры | `summary.json` | paint-only/style/кадры |
| `python tools/js_compare.py --browser <chrome.exe> --batch 8 --rounds 3` | release `js_bench.exe` | группы/overall | JS-ворота |
| `python tools/css_reftests.py` | 60 эталонов | PASS/FAIL | CSS-регрессии |

**Структуры (псевдокод):**

```pseudo
PerfFixture {
    id: String,
    html: Path,
    sha256: String,
    viewport: (u32, u32),
    duration_ms: u32,
    scenario: Page | Heavy | JsBench,
}

RunReport {
    chrome_version: String,
    host_load: f32,
    runs: Vec<Run>,
    medians_ms: Metrics,
    notes: Vec<String>,
}

Metrics {
    style_ms, layout_ms, js_ms, paint_ms, task_ms,
    p50_ms, p95_ms, over_50ms,
    gc_pauses_ms: Vec<f32>,
    peak_rss_mib: f32,
}
```

### Слой 2: Стили реальных страниц

**Файлы:**
- [ ] `crates/ferrum_css/src/style/reuse.rs` — расширить `try_variable_delta` на `body`/`:root` custom properties и transition-значения; убрать O(N) `Elements::prepare` для attribute-only/переменных изменений, передавать в дельту точный список изменённых корней; добавить `is_transition_only`/`transition_color` в `ChangedParts`.
- [ ] `crates/ferrum_css/src/style/reuse.rs` — расширить `ChangedParts` и `part_match_can_change` на псевдоклассы/селекторы, реально зависящие от изменённых атрибутов; при недоказуемости — возвращать `None` и полный pass (без эвристического риска).
- [ ] `crates/ferrum_css/src/style.rs`, `variables.rs`, `motion.rs` — единый источник сведений о переменных/анимациях для дельты; не ослаблять `has_active_motion`.
- [ ] `crates/ferrum_css/src/style/wide.rs`, `lib.rs` — проверить публичные входы `compute`/`compute_one`, чтобы дельта не обходилась при `style()`-запросах.
- [ ] `crates/ferrum_css/src/style/reuse.rs` (тесты модуля), `tests/cssom_shorthands_and_grid_cascade.rs` — регрессии: `body`/`:root` var, `transition_color`, смена class/id/attr, псевдоклассы, sibling/relational, shadow/container.
- [ ] `crates/ferrum_js/src/view/refresh.rs` — убедиться, что `StyleCache` получает события transition-переменных из анимаций без полного O(N) прохода.

**API / контракты:**

| Вход | Выход | Условие |
|---|---|---|
| `StyleCache::compute(doc, sheets, viewport, interaction)` | `HashMap<NodeId, ComputedStyle>` | публичный вход без изменений |
| `try_variable_delta(..., StyleDelta)` | `Option<map>` | `Some` только при доказанной зависимости; иначе полный pass |
| `ChangedParts::build(doc, changed)` | `Option<ChangedParts>` | классы/id/attrs; расширяется безопасно |

**Структуры (псевдокод):**

```pseudo
StyleDelta {
    changed_roots: Vec<(NodeId, ElementData)>,
    variable_roots: Vec<NodeId>,          // body/:root с изменёнными custom props
    transition_nodes: Vec<NodeId>,        // transition_color и родственные анимации
    structural_changed: bool,
    other_own_changes: bool,
}

DeltaDecision {
    scope: RecomputedSet,                 // точный набор узлов
    proven: bool,                         // false -> полный pass
}
```

### Слой 3: Инкрементальная вёрстка

**Файлы:**
- [ ] `crates/ferrum_layout/src/layout.rs` — расширить `plan_update`/инвалидацию на layout-анимации, `@container`, `ch`, float и inline-relative; сохранить консервативный full-layout при неизвестных зависимостях.
- [ ] `crates/ferrum_layout/src/box_model.rs` — обновление `paint_bands` только для затронутых узлов/полос; не пересобирать bands при paint-only.
- [ ] `crates/ferrum_layout/src/stacking.rs` — проверить инвалидацию `PaintBandCache` и stacking-контекстов при частичном обновлении.
- [ ] `crates/ferrum_layout/src/paint_and_hit.rs`, `leading.rs` — согласовать hit-test/baseline/leading с частичным layout.
- [ ] `crates/ferrum_js/src/view/refresh.rs` — расширить paint-only fast-path на случаи, где меняется только paint (без геометрии); `pending_paint_styles` не должен приводить к `plan_update`.
- [ ] `src/tab.rs` — `ensure_layout`/`refresh_animated_layers`: не запускать полный layout для анимаций, которые меняют только paint/compositor-свойства.
- [ ] `tests/anim_motion_scroll.rs`, `tests/js_gc_memory.rs` (или новый `tests/layout_incremental.rs`) — проверки инвалидации: animation, container query, `ch`, float, inline-relative, paint-only.

**Контракт инвалидации:**

```pseudo
LayoutDirty {
    nodes: Vec<NodeId>,
    reasons: BitSet<{Style, Text, Tree, Media, Animation, Container, Ch, Float, InlineRelative}>,
    paint_only: bool,
}

plan_update(tree, ctx, fingerprint, prev_styles) -> Result<LayoutPlan, FullLayoutFallback>
```

### Слой 4: Capture/paint и пространственный кэш

**Файлы:**
- [ ] `crates/ferrum_js/src/view.rs`, `view/refresh.rs` — дельта-`View::capture`: захватывать только изменившиеся/повреждённые области, не клонировать весь layout при paint-only.
- [ ] `crates/ferrum_layout/src/stacking.rs` — пространственный/band-кэш placements: ключ по узлу/полосе, инвалидация по damage; переиспользование между кадрами.
- [ ] `crates/ferrum_render/src/lib.rs` — частичный paint по damage-регионам; не менять семантику композитинга/слоёв.
- [ ] `src/tab.rs` — сбор `pending_damage_nodes`, объединение damage-прямоугольников, сброс после present.
- [ ] `tests/anim_motion_scroll.rs`, `tools/visual_qa.py` — регрессии отрисовки и совпадение с эталоном.

### Слой 5: GC, память и DOM-арена

**Файлы:**
- [ ] `crates/ferrum_html/src/dom.rs` — ввести переиспользование слотов: `free_slots`/`NodeSlot` + поколение в `NodeId` (или эквивалентная generation-проверка), чтобы повторное использование индекса не делало stale-ссылку валидной на новый узел; `Document::get`/`as_element` проверяют поколение.
- [ ] `crates/ferrum_html/src/dom.rs` — освобождение откреплённых поддеревьев без живых JS-обёрток/наблюдателей/слушателей: очистка `owner_doc`-ссылок, `canvas_surfaces`, `media_elements`, `id_index`, `mutations`, `doc_meta`, прочих per-node таблиц.
- [ ] `crates/ferrum_js/src/web_apis.rs` — `dom_wrappers` и кэши (`attribute_maps`, `attributes`, `dom_collections`, `node_listeners`, `canvas_contexts`, `style_sheets`) используют generation-NodeId; при sweep GC удалять записи обёрток для освобождённых узлов.
- [ ] `crates/ferrum_js/src/vm.rs` — GC-хук: после sweep обёрток собирать откреплённые недостижимые поддеревья и возвращать слоты в `Document::free_slots`; не освобождать узлы, достижимые из документа/child realm/frames.
- [ ] `crates/ferrum_js/src/vm.rs`, `vm/reclaim.rs` — точки сбора при `call_depth > 0`: сначала аудит root-set (кадры, env, native-временные значения), затем GC только в доказанно безопасных точках (loop backedge/JS-call boundary без host-заимствований); при отсутствии безопасной точки — снижать пик за счёт уменьшения временных аллокаций в горячих builtins/хеш-сценарии.
- [ ] `crates/ferrum_js/src/value.rs`, `value/arena.rs` — расширить статистику `gc_stats`/`HeapArena` (live objects, bytes, peak during call, deferred queue) для отчётов и «Кучи JS».
- [ ] `tests/js_gc_memory.rs`, `tests/js_gc_pause.rs`, новый тест DOM-арены — 100 циклов create/remove `textContent` (≤1% роста после стабилизации), stale wrapper после reuse, паузы GC, пик памяти.
- [ ] `docs/JS_ENGINE_V2_PLAN.md`/отчёт — зафиксировать замеры до/после (только фактами, без изменения целей).

**Контракты:**

```pseudo
NodeId { index: u32, generation: u32 }
NodeSlot { node: Node, generation: u32, alive: bool }
Document { nodes: Vec<NodeSlot>, free_slots: Vec<u32>, ... }

Document::alloc_node(kind) -> NodeId      // переиспользует free_slot, увеличивая generation
Document::free_subtree(root) -> Vec<NodeId> // только для доказанно недостижимых узлов

GcBudget {
    max_pause_ms: 16,
    deferred_bytes: usize,                // вне GC-паузы
    peak_rss_limit_mib: Option<u32>,      // из Q-004
}
```

### Слой 6: Таймеры, rAF, idle и observers

**Файлы:**
- [ ] `crates/ferrum_js/src/vm/timers.rs` — `run_timers_bounded`: проверка бюджета кадра до запуска следующего колбэка; не прерывать уже начатый JS-колбэк; для `requestIdleCallback` передавать корректный `deadline.timeRemaining()` и не запускать следующий idle-колбэк после исчерпания бюджета.
- [ ] `crates/ferrum_js/src/vm.rs` — `checkpoint_inner`/`run_timers_bounded`: единая политика budget/starved между таймерами, rAF и microtasks; не ломать `checkpoint_unbounded` для синхронных скриптов.
- [ ] `crates/ferrum_js/src/observers.rs` — observer flush: бюджет между колбэками, `must_flush_callback` только при необходимости; не запускать observer-очередь после исчерпания бюджета кадра.
- [ ] `crates/ferrum_js/src/timers.rs` — диагностика/телеметрия длительности одиночных колбэков и due→start; совместимость с `FERRUM_TIMER_TRACE`.
- [ ] `src/tab.rs` — согласование кадрового бюджета с `ensure_layout`/present; не ставить `observers.dirty` на paint-only.
- [ ] `tests/js_scheduling.rs`, `tests/anim_motion_scroll.rs`, новый тест — frame budget, idle после бюджета, starvation, observer storm, due→start.

**Контракт планировщика:**

```pseudo
FrameBudget { interactive_ms: 8, loading_ms: 12, rAF_ms: 0.5..4 }
SchedulerDecision {
    run: Vec<TaskId>,
    deferred: Vec<TaskId>,
    reason: BudgetExhausted | Starved | Priority,
}
```

### Слой 7: JS calls — условный трек (после решения владельца)

**Файлы:**
- [ ] `crates/ferrum_js/src/vm/numeric_loop/compiler/table.rs` (DR-1) — второй проход для dependent reads, если выбран по Q-001/решению о возобновлении.
- [ ] `crates/ferrum_js/src/vm/quick.rs`, `vm/quick/compiler/loops.rs` — `OP_SWITCH`/таблица классов для полиморфных методов, статический инлайн d=2–3, супер-инструкции для mono/try/call short fn.
- [ ] `crates/ferrum_js/src/vm/numeric_vm.rs`, `vm/numeric_fn.rs`, `crates/ferrum_platform/src/js_vm/asm_x64.rs` — только при необходимости новых опкодов/ABI; portable-путь остаётся семантическим эталоном.
- [ ] `examples/js_bench.rs`, `tools/js_compare.py`, `docs/JS_PERF_BASELINE.md` — замеры до/после и фиксация результата.
- [ ] `tests/js_*`, `test262` — без семантических расхождений; новые специализации проверяются на переименованных/перестроенных нагрузках.

**Условие старта:** отдельное решение владельца о возобновлении JS-ускорения; при отказе фаза не выполняется, цель по calls остаётся открытой в отчёте.

### Слой 8: Визуальная и функциональная совместимость

**Файлы:**
- [ ] `crates/ferrum_js/src/interfaces.rs`, `web_apis.rs`, `children.rs` — довести `contentEditable`/`designMode`/редактирование до рабочего VisualEditor (включая `execCommand`/недостающие editing API, если они понадобятся на незаблокированной сети).
- [ ] `crates/ferrum_js/src/forms.rs` — проверить формы/таблицы/UA-дефолты на Google legacy-фикстуре; изменения только по подтверждённым расхождениям.
- [ ] `crates/ferrum_render/src/canvas2d.rs`, `canvas2d/bitmap.rs` — регрессии `TaskImage`/Porter-Duff; живая SmartCaptcha проверяется при доступном URL/сессии (Q-003), без обхода/авторешения капчи.
- [ ] `tools/visual_qa.py`, `tools/css_reftests.py`, `tools/visual_fixtures/` — эталоны и регрессии; живая часть SmartCaptcha/VE остаётся открытой до Q-003.
- [ ] `src/app/site_info.rs` — не менять честный UA (`Ferrum/<версия>`).

### Слой 9: Надёжность тестов и финальные ворота

**Файлы:**
- [ ] `crates/ferrum_net/tests/http2.rs` — изолировать/стабилизировать флейк `ferrum_net --test http2`.
- [ ] `tests/tab_processes.rs`, `tests/anim_motion_scroll.rs` — устранить зависимость от порядка/нагрузки; не маскировать реальные дефекты.
- [ ] `docs/JS_PERF_BASELINE.md`, `CHANGELOG.md` — итоговые числа и записи по PR.
- [ ] Финальный отчёт `target/agent-tools/research/final-chrome-parity.md` — сырые JSON, медианы, версии, Load, выводы по каждому сценарию.

## Фазы реализации

> Оценки — в часах одного инженера; с учётом нескольких агентов (до 5) календарное время может быть меньше, но тяжёлая сборка — одна через `with-build-lock.sh`. Каждая фаза заканчивается измеримым инкрементом и отдельным PR.

### Phase 1: Измерения, фикстуры и базовая линия (оценка: 6–8 ч)

- [ ] [P] Перенести `chrome_compare` скрипты в `tools/chrome_compare/` и проверить запуск из чистого дерева.
- [ ] [P] Собрать `tools/perf_fixtures/` + `manifest.sha256`; проверить, что все 8 фикстур воспроизводятся без `target/`.
- [ ] Обновить `docs/JS_PERF_BASELINE.md` числами `main_r2_compare_20261224.txt` и зафиксировать Chrome 159.0.8154.113.
- [ ] Снять baseline на незагруженной машине (Load ≤20%) и сохранить сырые JSON/отчёт.
- **Independent check:** `python tools/chrome_compare/run.py --group pages --help` и повторный baseline дают одинаковый набор метрик/версий в отчёте; `verify_numbers.py` подтверждает таблицу; `git status` не содержит зависимостей от `target/` в скриптах/фикстурах.

### Phase 2: Стили реальных страниц (оценка: 16–24 ч)

- [ ] [P] Расширить `StyleCache::try_variable_delta` для `body`/`:root` custom properties и `transition_color` (`crates/ferrum_css/src/style/reuse.rs`, `variables.rs`, `motion.rs`).
- [ ] [P] Убрать O(N) `Elements::prepare` на attribute-only/переменных изменениях; передавать точный `StyleDelta` из `view/refresh.rs`/`style` API.
- [ ] Расширить `ChangedParts`/`part_match_can_change` для зависимостей от атрибутов и псевдоклассов; сохранить строгий `None` fallback.
- [ ] Добавить модульные и интеграционные регрессии по CSS-дельтам (`style/reuse.rs`, `tests/cssom_shorthands_and_grid_cascade.rs`).
- **Independent check:** `cargo test -p ferrum_css --lib --locked` и `python tools/css_reftests.py` — 60/60 exact; на Wikipedia article/главной style на обновление ≤1,25× Chrome и суммарный style ≤1,0× цели (промежуточно фиксировать до/после в отчёте).

### Phase 3: Инкрементальная вёрстка (оценка: 16–24 ч)

- [ ] [P] Расширить `plan_update`/инвалидацию на layout-анимации, `@container`, `ch`, float, inline-relative (`crates/ferrum_layout/src/layout.rs`, `leading.rs`).
- [ ] [P] Убрать лишний `plan_update`/`ensure_layout` на paint-only (`crates/ferrum_js/src/view/refresh.rs`, `src/tab.rs`, `box_model.rs`).
- [ ] Проверить stacking/hit-test/baseline после частичного layout (`stacking.rs`, `paint_and_hit.rs`).
- [ ] Добавить регрессии на каждый новый случай инвалидации (`tests/anim_motion_scroll.rs`, новый `tests/layout_incremental.rs`).
- **Independent check:** на `raf_mutate`/`transition_color`/`raf_read_28k` layout paint-only ≤1,2× Chrome, отсутствие >5% регрессий на остальных сценариях; `cargo test -p ferrum_layout --lib --locked` зелёный.

### Phase 4: Capture/paint и пространственный кэш (оценка: 8–12 ч)

- [ ] [P] Дельта-`View::capture` и damage-регионы (`crates/ferrum_js/src/view.rs`, `view/refresh.rs`).
- [ ] [P] Пространственный/band-кэш placements и частичный paint (`crates/ferrum_layout/src/stacking.rs`, `crates/ferrum_render/src/lib.rs`, `src/tab.rs`).
- [ ] Добавить проверки отсутствия визуальных регрессий и роста memory на кэш.
- **Independent check:** `python tools/visual_qa.py` сценарии без регрессий; на тяжёлых фикстурах `style+layout` и время обновления кадра ≤1,2× Chrome; `PaintBandCache` не растёт между кадрами.

### Phase 5: GC, память и DOM-арена (оценка: 20–30 ч)

- [ ] [P] Профилирование и учёт памяти (`HeapArena`/`gc_stats`/пик на синхронном вызове, SmartCaptcha-сценарий); зафиксировать базовые числа.
- [ ] [P] Generation-NodeId и `free_slots` в `ferrum_html/src/dom.rs`; очистка per-node таблиц; тесты stale-обёрток.
- [ ] [P] GC-хук освобождения недостижимых откреплённых DOM-поддеревьев (`web_apis.rs`, `vm.rs`).
- [ ] Безопасные точки сбора при `call_depth > 0` (root-set аудит) или снижение временных аллокаций в горячем хеш-сценарии; не ослаблять семантику JS.
- [ ] Регрессии DOM-арены (100 циклов ≤1% роста), паузы GC ≤16 мс, burst ≤5 мс, пик в бюджете Q-004.
- **Independent check:** `cargo test --test js_gc_memory --test js_gc_pause --locked` + новый DOM-тест; SmartCaptcha/YouTube телеметрия: паузы ≤16 мс, burst ≤5 мс; DOM-арена после стабилизации ≤1% роста; пик RSS сопоставлен с Q-004.

### Phase 6: Таймеры, rAF, idle и observers (оценка: 12–16 ч)

- [ ] [P] Единый frame/starved budget для таймеров/rAF/microtasks (`vm/timers.rs`, `vm.rs`).
- [ ] [P] Idle-колбэки: корректный deadline и запрет запуска после бюджета, без прерывания начатого JS (`vm/timers.rs`, `timers.rs`).
- [ ] Observer flush: бюджет между колбэками, без штормов и лишних `observers.dirty` (`observers.rs`, `src/tab.rs`).
- [ ] Регрессии `tests/js_scheduling.rs`, `tests/anim_motion_scroll.rs`, новый idle/starved тест.
- **Independent check:** YouTube/таймерная фикстура: `m=base:2104`=0, setTimeout суммарно ≤1,25× Chrome, due→start p95 ≤2× Chrome; observer style ≤1,25× Chrome; на фикстуре без тяжёлого JS одиночный колбэк ≤1,25× Chrome.

### Phase 7: Визуальная и функциональная совместимость (оценка: 8–16 ч + ожидание Q-003)

- [ ] [P] VisualEditor: недостающие editing API/поведение contenteditable на незаблокированной сети (`interfaces.rs`, `web_apis.rs`, `children.rs`).
- [ ] [P] Google legacy: формы/таблицы/отступы в пределах 1 px на фикстуре; честный UA не менять (`forms.rs`, `tools/visual_qa.py`).
- [ ] [P] SmartCaptcha: регрессии `TaskImage`/Porter-Duff; при доступном URL/сессии — живая проверка человеком (не обход/не авторешение капчи); при недоступности — статус «открыто до Q-003».
- [ ] Расширенная матрица визуальных фикстур и фиксация расхождений.
- **Independent check:** `python tools/css_reftests.py` 60/60 exact; `visual_qa` без новых регрессий; Google legacy-размеры ±1 px; VE/живая капча проверены, если доступны (иначе явно отмечено).

### Phase 8: JS calls — условный раунд 3 (оценка: 24–40 ч, только по решению владельца)

- [ ] [P] `OP_SWITCH`/таблица классов и супер-инструкции (`vm/quick.rs`, `vm/quick/compiler/loops.rs`).
- [ ] [P] Второй проход DR-1 для dependent reads (`vm/numeric_loop/compiler/table.rs`).
- [ ] [P] Статический инлайн d=2–3 для recursion/try/call short fn (`vm/numeric_vm.rs`, `vm/numeric_fn.rs`, при необходимости `js_vm/asm_x64.rs`).
- [ ] Замеры до/после, проверка generality на переименованных нагрузках; обновить `docs/JS_PERF_BASELINE.md`.
- **Independent check:** `tools/js_compare.py` calls geomean ≤1,00× Chrome, other groups без регрессий >5%, Test262/`ferrum_js` оба режима/workspace зелёные. **Гейт:** без отдельного решения фаза не стартует и не считается выполненной.

### Phase 9: Надёжность тестов и финальные ворота (оценка: 6–10 ч)

- [ ] [P] Изолировать/стабилизировать `ferrum_net http2`, `tab_processes`, `anim_motion_scroll`.
- [ ] [P] Финальный chrome-compare на незагруженной машине; сырые JSON/пересчёт; итоговый отчёт.
- [ ] Полный набор проверок: `cargo check --workspace --locked`, `cargo test --workspace --locked --no-fail-fast` (при необходимости `-j 2`), `ferrum_js --lib` (обычный и `portable-kernels`), Test262-диффы, `css_reftests` 60/60.
- [ ] Обновить `docs/JS_PERF_BASELINE.md`, `CHANGELOG.md`, чек-листы спецификации; зафиксировать незакрытые пункты (Q-001/Q-002/Q-003/Q-004).
- **Independent check:** отчёт по каждому сценарию с числами, 0 failed в workspace (кроме изолированно подтверждённых внешних флейков); `chrome-compare` и `verify_numbers.py` подтверждают итоговые таблицы.

## Трассируемость: требования → фазы и задачи

| Требование | Фаза | Задачи |
|---|---|---|
| FR-001 (calls round 3, условный) | Phase 8 (гейт) | `OP_SWITCH`, DR-1 pass 2, inline, супер-инструкции, js_compare/Test262 |
| FR-002 (style real pages) | Phase 2 | `style/reuse.rs`, `variables.rs`, `motion.rs`, `view/refresh.rs`, CSS-тесты |
| FR-003 (layout real pages) | Phase 3 | `layout.rs`, `box_model.rs`, `stacking.rs`, `leading.rs`, `ensure_layout` |
| FR-004 (capture/paint) | Phase 4 | `view/refresh.rs`, `stacking.rs`, `ferrum_render`, damage/present |
| FR-005 (GC/memory/DOM) | Phase 5 | `dom.rs` generation/free-list, `web_apis.rs`, `vm.rs`, `reclaim.rs`, GC-тесты |
| FR-006 (timers/observers) | Phase 6 | `vm/timers.rs`, `vm.rs`, `observers.rs`, scheduling-тесты |
| FR-007 (chrome-compare gate) | Phase 1 | `tools/chrome_compare/`, `tools/perf_fixtures/`, протокол, baseline/отчёт |
| FR-008 (correctness gates) | Все фазы + Phase 9 | `cargo check/test`, `ferrum_js`, `css_reftests`, Test262-диффы |
| FR-010 (JIT/new core, Q-001/Q-002) | Не запланировано (deferred) | Старт только после Q-001/Q-002; вне этого плана |
| FR-011 (microtasks/async) | Не запланировано (deferred) | Входит в JS-трек после Q-001/Q-002 |
| FR-012 (builtins/strings/etc.) | Не запланировано (deferred) | Входит в JS-трек после Q-001/Q-002 |
| FR-013 (visual/functional) | Phase 7 | VE editing API, SmartCaptcha, Google legacy, visual_qa |
| FR-014 (memory accounting) | Phase 5 | `HeapArena`/`gc_stats`, учёт «Кучи JS», бюджеты кэшей |
| FR-015 (test reliability) | Phase 9 | `http2`, `tab_processes`, `anim_motion_scroll` |
| FR-020/FR-021 (nice) | Бэклог | Не входят в текущий объём; AArch64/WPT/автоматизация очистки |

## Сложность и отклонения от принципов

| Отклонение | Принцип / более простой путь | Почему оправдано |
|---|---|---|
| Generation-tagged `NodeId` + free-list в `Document` | Принцип минимальных изменений: можно было бы оставить append-only `Vec<Node>` | Требование FR-005/Scenario 3 (≤1% роста DOM-арены) нельзя выполнить без переиспользования слотов; generation защищает от stale-ссылок обёрток и внутренних таблиц. |
| Безопасный сбор GC при `call_depth > 0` | Текущий инвариант: автоматический GC только на `call_depth == 0` | Без этого пик памяти на одном многомиллионном синхронном вызове не снизить; сначала root-set аудит и только доказанно безопасные точки, иначе — снижение временных аллокаций. |
| Отдельный план не включает FR-010 (JIT/новое ядро) | Спецификация требует полный JS-паритет | Q-001/Q-002 ещё не решены; реализация JIT/нового ядра без решения владельца запрещена (D-001/spec Q-001). |
| Chrome используется как эталон измерений | Zero External Crates | Chrome не входит в продукт и не линкуется; это внешний измерительный инструмент из ТЗ; собственный код/зависимости не добавляются. |

## Риски и меры

| Риск | Вероятность | Влияние | Мера |
|---|---|---|---|
| Нет решения Q-001/Q-002 — JS-группы кроме calls не закрываются | High | High | Не обещать полный JS-паритет в этом плане; Phase 8 условна; Q-001/Q-002 — явный гейт; в отчёте фиксировать остаточный разрыв. |
| Дельта CSS даёт неверную вёрстку на редких селекторах/переменных | Medium | High | `None` fallback на полный pass при любом сомнении; `css_reftests` 60/60; визуальные фикстуры; регрессионные тесты на каждый вид зависимости. |
| Частичный layout ломает stacking/hit-test/scroll | Medium | High | Сохранять полный путь при неизвестных зависимостях; тесты `anim_motion_scroll`, `layout_incremental`, `visual_qa`; отдельные PR на каждый случай. |
| Generation-NodeId затрагивает много мест и риск регрессий | Medium | High | Поэтапный рефакторинг с компилятором и тестами; stale-wrapper тесты; не смешивать с другими изменениями в одном PR. |
| GC при `call_depth > 0` небезопасен (незакреплённые временные значения) | High | High | Сначала аудит root-set и безопасные точки; при малейшем риске — не включать, снижать пик аллокациями; паузы/пик мерить до/после. |
| Шумные замеры на загруженной машине | Medium | Medium | Load ≤20%, ≥3 прогона/раунда, сырые JSON, `verify_numbers.py`, фиксированная версия Chrome; иначе повторить. |
| Live SmartCaptcha/VisualEditor недоступны (Q-003) | High | Medium | Фикстуры как промежуточное доказательство; живая часть явно остаётся открытой; не считать фикстуру полным закрытием. |
| Codex-ревью недоступно, растёт риск незамеченных регрессий | Medium | Medium | Малые PR, полные локальные ворота, D-005 с истечением срока, ретро-ревью после восстановления лимитов. |
| Флейки тестов создают ложные красные/зелёные результаты | Medium | Medium | Изоляция и повторный прогон, фиксация в отчёте, не маскировать реальные дефекты; FR-015. |
| Параллельные агенты конфликтуют за файлы/сборку | Medium | Medium | Отдельные worktree/ветки, `with-build-lock.sh`, `with-visual-lock.sh`, явные списки файлов, последовательное слияние PR. |

## Зависимости

### Пакеты и библиотеки

- Новых нет: **Zero External Crates**; скрипты `tools/chrome_compare` — только стандартная библиотека Python; Rust — только workspace.
- Внешний инструмент измерения: установленный Chrome `C:\Program Files (x86)\Google\Chrome\Application\chrome.exe` версии 159.0.8154.113 (не зависимость продукта).

### Связанные задачи и решения

- Спецификация: `docs/specs/2026-12-25-chrome-parity.md` (D-001…D-008, Q-001…Q-004).
- Существующие инструменты: `tools/js_compare.py`, `tools/css_reftests.py`, `tools/visual_qa.py`, `examples/startup_metrics.rs`, `examples/page_probe.rs`, `examples/js_bench.rs`.
- Документы: `docs/JS_ENGINE_V2_PLAN.md`, `docs/JS_PERF_BASELINE.md`, `docs/RENDERING_AND_LAYOUT.md`, `docs/ARCHITECTURE.md`.
- Процесс: `AGENTS.md` (PR, Codex/локальные ворота), D-005/D-006; лимит 5 агентов; build/visual locks.

## Отложенные вопросы

| Вопрос | Почему отложен | Когда нужен ответ | Кто решает |
|---|---|---|---|
| Q-001: разрешён ли собственный JIT (baseline/SSA) и включён ли по умолчанию? | Влияет на FR-010/Scenario 5 и весь JS-трек; текущие Phase 1–7 от него не зависят. | До старта Phase 8 (если calls исчерпает потолок) и до планирования FR-010/Scenario 5. | Пользователь |
| Q-002: новое байткод-ядро + JIT-лестница или JIT поверх существующих тиров? | Зависит от Q-001; не блокирует Phase 1–7 и условный Phase 8. | До планирования FR-010–FR-012 / Scenario 5. | Пользователь (с рекомендацией архитектора) |
| Q-003: доступны ли URL/сессия или незаблокированная сеть для живой SmartCaptcha и VisualEditor? | На машине Wikimedia API блокирует IP (`BlockedHosting`), Яндекс не выдаёт advanced-капчу; фикстуры уже проверяют точный `TaskImage`. | До финальной приёмки Phase 7 (Scenario 4). | Пользователь / окружение |
| Q-004: целевой бюджет памяти вкладки/пика (≤300 МиБ, паритет с renderer Chrome или иной предел)? | Не влияет на архитектуру переиспользования DOM слотов и безопасных точек GC, но задаёт порог приёмки Phase 5. | До завершения Phase 5 (реализацию можно начинать с промежуточным ориентиром ≤300 МиБ `[ASSUMPTION]`). | Пользователь |

## Решения плана

| # | Вопрос | Решение | Дата |
|---|---|---|---|
| PD-001 | Где хранить harness и фикстуры для chrome-compare? | В отслеживаемых `tools/chrome_compare/` и `tools/perf_fixtures/` с `manifest.sha256`; `target/` — только для сырых результатов. | 2026-12-25 |
| PD-002 | Расширять существующий CSS-кэш или писать новый? | Расширять `StyleCache`/`try_variable_delta`/`ChangedParts` в `crates/ferrum_css/src/style/reuse.rs`; при недоказуемости — полный pass. | 2026-12-25 |
| PD-003 | Как делать инкрементальный layout и paint? | Развивать существующие `plan_update`, `pending_paint_styles`, `PaintBandCache`, дельта-`capture` в `ferrum_layout`/`ferrum_js/src/view`; без второго дерева вёрстки. | 2026-12-25 |
| PD-004 | Как безопасно переиспользовать слоты DOM-арены? | Generation-tagged `NodeId` + `free_slots`; освобождать только доказанно недостижимые откреплённые поддеревья после очистки обёрток и per-node таблиц. | 2026-12-25 |
| PD-005 | Как снижать пик памяти при `call_depth > 0`? | Сначала учёт/профиль и безопасные точки GC (root-set аудит), затем снижение временных аллокаций; не ослаблять семантику JS; порог — Q-004. | 2026-12-25 |
| PD-006 | Включать ли JIT/новое ядро в этот план? | Нет: FR-010–FR-012 отложены до Q-001/Q-002; Phase 8 (calls round 3) условна и стартует только по отдельному решению владельца. | 2026-12-25 |
| PD-007 | Какие зависимости допустимы для harness? | Никаких внешних Rust-крейтов; Python-скрипты только на stdlib; Chrome — внешний эталон измерений, не зависимость продукта. | 2026-12-25 |
| PD-008 | Порядок и параллелизм фаз? | Phase 1 → Phase 2/3 (частично параллельно по файлам) → Phase 4 → Phase 5/6 → Phase 7 → Phase 8 (условно) → Phase 9; до 5 агентов, одна тяжёлая сборка, отдельные worktree/PR. | 2026-12-25 |
| PD-009 | Как фиксировать результаты и документацию? | Каждая фаза — отдельный PR с замером до/после и сырыми данными; обновлять `docs/JS_PERF_BASELINE.md`, `CHANGELOG.md` (при необходимости) и `docs/RENDERING_AND_LAYOUT.md`. | 2026-12-25 |

## Технический долг

| # | Описание | Фаза | Приоритет |
|---|---|---|---|
| — | Заполняется в `create-spec-implement` по итогам ревью фаз; сейчас записей нет. | — | — |
