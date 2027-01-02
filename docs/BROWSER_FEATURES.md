# Матрица возможностей Ferrum Browser

Живой перечень возможностей браузера (Web Platform API, движок JS, вёрстка, сеть, оболочка) со статусами.
Нужен, чтобы не искать заново, что уже сделано, а что нет, и вести работу по списку.

**Срез аудита:** 2026-12-30, основная ветка `main` (после #187/#188/#189, аудит по коду и тестам на базе `6f978ec` и ветки #182).
**Как обновлять:** в PR, который реализует или меняет возможность, поменяйте `Статус` в её строке (и при необходимости `Где/комментарий`), не меняя `ID`. Новые возможности добавляйте в конец подходящего раздела с новым ID. При переходе `🟡 частично → ✅` перечислите в комментарии, что именно добавлено; при `❌ → 🟡` — что осталось.

**Легенда статусов:**

- ✅ **есть** — API/поведение реализованы и покрыты тестами (могут быть точечные расхождения, отмеченные в комментарии).
- 🟡 **частично** — базовая часть работает, но часть методов/режимов/платформ отсутствует или является заглушкой.
- ❌ **нет** — не реализовано / не найдено в коде и тестах.
- ➖ **не применимо** — не относится к браузерному движку или сознательно не поддерживается.

> Документ — обзорная карта, а не замена `TASKS.md`, `CHANGELOG.md` и `docs/`. Технические детали и доказательства — в `docs/ARCHITECTURE.md`, `docs/JS_WASM_WEBGL.md`, `docs/NETWORKING_AND_SECURITY.md`, `docs/RENDERING_AND_LAYOUT.md`, `docs/BENCHMARKS.md`.

---

## 1. JavaScript-движок (`crates/ferrum_js`)

| ID | Возможность | Статус | Где / комментарий |
|---|---|---|---|
| JS-01 | ECMAScript 2024+ и новые builtins (`Float16Array`, `Math.sumPrecise`, Set-методы, `Object/Map.groupBy`, `Iterator.zipKeyed`, `using`/`await using`, `RegExp.escape`, `Promise.try`) | ✅ есть | `tests/js_numeric.rs`, `js_scopes.rs`, `js_iterators.rs`, `js_resources.rs` |
| JS-02 | ESM, `import()`, import maps, top-level await, import attributes | ✅ есть | `tests/javascript_modules.rs` |
| JS-03 | `import.meta.url` | ✅ есть | `crates/ferrum_js/src/vm/modules.rs` |
| JS-04 | `import.meta.resolve()` | ❌ нет | в `import.meta` только `url` |
| JS-05 | `async/await`, генераторы, async-генераторы, `for await`, Promise-комбинаторы | ✅ есть | `tests/js_async_iterators.rs`, `tests/js_promises.rs` |
| JS-06 | Классы, private fields, static blocks, decorators, auto-accessors | ✅ есть | `tests/js_classes.rs`, `docs/JS_WASM_WEBGL.md` |
| JS-07 | Proxy/Reflect, Symbol, BigInt | ✅ есть | `tests/ecma_conformance.rs`, `js_iterators.rs` |
| JS-08 | `Intl.*` (NumberFormat, DateTimeFormat, Collator, PluralRules, RelativeTimeFormat, ListFormat, DisplayNames, Segmenter, DurationFormat) | ✅ есть | `crates/ferrum_js/src/intl.rs`, `tests/js_intl.rs` |
| JS-09 | `Temporal` | ✅ есть | `crates/ferrum_js/src/temporal/`, `tests/js_temporal.rs` |
| JS-10 | RegExp: `dgimsuvy`, lookbehind, named groups, `v`-sets, modifiers, `RegExp.escape` | ✅ есть | `tests/js_regexp.rs`; 12 режимов упираются в instruction budget / lone surrogate |
| JS-11 | TypedArray/DataView/ArrayBuffer/SharedArrayBuffer/Atomics, resizable/growable/transfer | ✅ есть | `tests/ecma_conformance.rs`, `js_numeric.rs`, `js_webassembly.rs` |
| JS-12 | WeakRef / FinalizationRegistry (включая вызов cleanup-колбэков) | ✅ есть | `tests/ecma_conformance.rs`, `vm/weak.rs::run_cleanups`, `vm.rs`; `automatic_collection_resolves_weak_edges_before_reusing_slots` в `vm/reclaim/tests.rs` проверяет получение held value |
| JS-13 | `Error.cause`, AggregateError, SuppressedError, `Error.isError`, JSON, `structuredClone` | ✅ есть | `tests/js_promises.rs`, `crates/ferrum_js/src/errors.rs` |
| JS-14 | Iterator helpers, `Array.fromAsync`, resource management | ✅ есть | `tests/js_iterators.rs`, `js_resources.rs` |
| JS-15 | AST → quick bytecode → numeric-loop VM; v2 register bytecode за `FERRUM_V2=on` | ✅ есть | `docs/ARCHITECTURE.md`, `crates/ferrum_js/src/vm/` |
| JS-16 | JIT / оптимизирующий компилятор | ❌ нет | только план `docs/JS_ENGINE_V2_PLAN.md` |
| JS-17 | GC: mark-and-sweep, paged heap, weak/finalization, deferred reclaim | ✅ есть | `vm/reclaim.rs`, `docs/ARCHITECTURE.md`; stop-the-world, не собирает при `call_depth > 0` |
| JS-18 | Поколенческий/инкрементальный GC, точные stack maps | ❌ нет | план `docs/JS_ENGINE_V2_PLAN.md` |
| JS-19 | Бюджет памяти, AST-бюджет, step budget, дедлайны, прерывания | ✅ есть | `src/tab.rs`, `crates/ferrum_js/src/vm.rs`, `interrupt.rs` |
| JS-20 | Test262 (официальный прогон) | 🟡 частично | `docs/BENCHMARKS.md`: 65 484 / 65 951 (99,29%), 20 базовых разделов; 311 файлов с `$262.*` и `staging/` не прогонялись |
| JS-21 | WPT-наборы JS/Web API (`tools/wpt.py`) | 🟡 частично | 15 наборов: 10 на 100%, частичные xhr/fetch/streams; TLS/workers-варианты вне охвата |
| JS-22 | Property-based / JSON-лимиты, защита от переполнений | ✅ есть | `CHANGELOG.md` (JSON 256 МиБ / 16 млн значений / глубина 256) |

---

## 2. HTML, DOM, Web Components

| ID | Возможность | Статус | Где / комментарий |
|---|---|---|---|
| DOM-01 | Node/Element/Document/DocumentFragment/Text/Comment/CDATA/PI/Attr | ✅ есть | `interfaces.rs`, `web_apis.rs`, `tests/wpt_dom_and_scripts.rs` |
| DOM-02 | `querySelector(All)`/`matches`/`closest` | ✅ есть | `ferrum_css/src/selector.rs`, `web_apis/selectors.rs`, `tests/js_dom_queries.rs` |
| DOM-03 | NodeIterator / TreeWalker / NodeFilter | ✅ есть | `dom_traversal_range.rs`, `tests/js_dom_queries.rs` |
| DOM-04 | Range / Selection (`cloneRange`, `extract`, `surround`, `createContextualFragment`) | ✅ есть | `dom_traversal_range.rs`, `selection.rs`; `Selection.modify`/`deleteFromDocument` не найдены |
| DOM-05 | MutationObserver | ✅ есть | `mutations.rs`, `tests/observers.rs` |
| DOM-06 | Custom Elements (реакции, upgrade, customized built-ins, disabledFeatures) | 🟡 частично | `components.rs`; scoped registries (`new CustomElementRegistry()`) отсутствуют |
| DOM-07 | Shadow DOM (`attachShadow`, open/closed, delegatesFocus, slotAssignment, serializable, clonable, adoptedStyleSheets) | ✅ есть | `components/shadow.rs`, `tests/web_components.rs`; `::theme` нет |
| DOM-08 | Declarative Shadow DOM (`template[shadowrootmode]`) | ✅ есть | `dom.rs`, `component.rs`, `tests/web_components.rs` |
| DOM-09 | `template` / `slot` / `slotchange` | ✅ есть | `component.rs`, `components/shadow.rs`, `tests/web_components.rs`; `slotchange` после колбэков `MutationObserver` и раньше их промисов (`tests/event_composition.rs`) |
| DOM-10 | `iframe`: same-origin, `srcdoc`, `sandbox`, cross-origin | ✅ есть | `realms.rs`, `tests/frames.rs`, `tests/iframe_realms.rs` |
| DOM-11 | `window.open` / popup / browsing contexts | ✅ есть | `popup.rs`, `web_apis.rs`, `src/app.rs`, `tests/page_input.rs` |
| DOM-12 | History API (`pushState`, `replaceState`, `popstate`, `scrollRestoration`) | ✅ есть | `history.rs`, `tests/page_input.rs`, `tests/bfcache.rs` |
| DOM-13 | Location API | ✅ есть | `web_apis.rs`, `frames.rs`, `tests/iframe_realms.rs` |
| DOM-14 | DOMParser / XMLSerializer | ✅ есть | `web_apis.rs`: валидация XML, пространства имён, экранирование, рекурсивные `xmlns` |
| DOM-15 | `innerHTML` / `outerHTML` / `insertAdjacentHTML` / `setHTMLUnsafe` | ✅ есть | `web_apis.rs`, `components/shadow.rs`; `parseHTMLUnsafe` не найден |
| DOM-16 | Sanitizer API (`Sanitizer`, `sanitizeFor`, `setHTMLUnsafe({sanitizer})`) | ❌ нет | `setHTMLUnsafe` с санитайзером отклоняется `NotSupportedError` |
| DOM-17 | Trusted Types | ✅ есть | `trusted.rs`, `tests/trusted_types.rs` |
| DOM-18 | Popover API (`popover`, `showPopover`, `hidePopover`, `togglePopover`, `:popover-open`, light-dismiss) | ❌ нет | только UA-заглушка `[popover]:not(:popover-open)` |
| DOM-19 | `<dialog>` / `showModal` / `show` / `close` | 🟡 частично | `interfaces.rs`, `dom.rs`, `forms.rs`; есть `beforetoggle`/`toggle`/`close`/`cancel`, `requestClose()` и Esc (замеры Chrome 159, `tests/event_composition.rs`); нет `::backdrop`, `form method=dialog`, focus-trap/inert фона |
| DOM-20 | `inert` | 🟡 частично | учитывается в фокусе/интерактивности (`focus.rs`); IDL-свойство `element.inert` не найдено |
| DOM-21 | Fullscreen API | ✅ есть | `fullscreen.rs`, `src/app/fullscreen.rs`, `tests/page_input.rs` |
| DOM-22 | CSS Highlights API (`Highlight`, `::highlight`) | ❌ нет | не найдено |
| DOM-23 | Custom Elements scoped registries | ❌ нет | `CustomElementRegistry` нелегальный конструктор (`components.rs`) |
| DOM-24 | ElementInternals / form-associated custom elements | ❌ нет | см. раздел форм |
| DOM-25 | Selectionchange / CharacterData (`normalize`, `splitText`) | ✅ есть | `selection.rs`, `character_data.rs`, `tests/js_selection_and_character_data.rs` |
| DOM-26 | Contenteditable / editing host / designMode / execCommand | ✅ есть | `content_editable.rs`, `editing.rs`, `tests/content_editable.rs` |
| DOM-27 | HTML-токенизатор/построитель (EOF, foreign content, tables, frameset, CDATA, PI, XMLSerializer, CR-нормализация) | 🟡 частично | `crates/ferrum_html`, 25 кругов #187; реализованы foster parenting, реконструкция активных элементов форматирования, adoption agency и табличные режимы вставки (отложенных случаев в `count_deferred.py` — 0; ранее отложенные 95 случаев перенесены в тесты); остаток: сохранено прежнее поведение Ferrum для чужого содержимого открытого `colgroup` (`span`/`div`/текст остаются внутри таблицы, как ждут регрессионные тесты, в отличие от Chrome); CR-нормализация реализована (`cr_newline_normalization_follows_chrome_159`) |

---

## 3. Формы и элементы ввода

| ID | Возможность | Статус | Где / комментарий |
|---|---|---|---|
| FORM-01 | Ассоциация с form, `form.elements`, disabled fieldset/legend | ✅ есть | `forms.rs`, `tests/shadow_forms_activation.rs` |
| FORM-02 | FormData (+ событие `formdata`), URLSearchParams | ✅ есть | `pairs.rs`, `tests/url_and_forms.rs` |
| FORM-03 | input: text/search/email/url/tel/number/range/checkbox/radio/file/hidden/submit/reset/button/image/color | ✅ есть | `control.rs`, `web_apis.rs`, `tests/interactive_controls.rs` |
| FORM-04 | input: `date`/`time`/`month`/`week`/`datetime-local`, `valueAsDate`, `indeterminate` | ✅ есть | `control.rs`, `web_apis.rs`, `selector.rs`, `src/tab/input.rs`; санитайзеры, `valueAsDate`/`valueAsNumber`, сегментная клавиатура, `validity`, `indeterminate` (Chrome 159, `tests/input_number_datetime.rs`); без календарных/временных popup-пикеров |
| FORM-05 | `valueAsNumber`, `stepUp`/`stepDown`, санитайз значений | ✅ есть | `control.rs`, `web_apis.rs`; `number`/`range`/`date`/`time`/`datetime-local`/`month`/`week`, десятичная арифметика шага, `step="any"`, `badInput`/`stepMismatch` (Chrome 159, `tests/input_number_datetime.rs`); без spin-кнопок |
| FORM-06 | select/option/optgroup: `multiple`, `selectedIndex`, `value`, `add`, `remove` | ✅ есть | `forms.rs`, `web_apis.rs`, `tests/interactive_controls.rs` |
| FORM-07 | textarea: `value`, `selectionStart/End/Direction`, `setSelectionRange`, `select`, `setRangeText` | ✅ есть | `forms.rs`, `web_apis.rs`, `dom.rs` (`sync_textarea_value`/`textarea_raw_value`), `defaultValue` (textarea/input), тесты `url_and_forms::{textarea_raw_value_follows_text_children_like_chrome_159, textarea_default_value_is_the_raw_value_like_chrome_159}` |
| FORM-08 | button: активация, submit/reset, disabled, value/type | 🟡 частично | `forms.rs`; `formAction`/`formMethod`/`formEnctype` не отражены |
| FORM-09 | label: клик активирует control; `label.control`, `element.labels` | ✅ есть | `forms.rs`, `web_apis.rs`, `interfaces.rs`; `label.control` (первый labelable-потомок / элемент с `for`), `element.labels` (живой `NodeList` своего дерева), `label.form`, клик по label; Chrome 159 (`tests/shadow_forms_activation.rs`, unit `labels_and_label_control_match_chrome_159`) |
| FORM-10 | fieldset/legend disabled | ✅ есть | `forms.rs`, тесты |
| FORM-11 | datalist: options, исключение из валидации, скрытие | 🟡 частично | UI-выпадашки нет |
| FORM-12 | constraint validation (validity-флаги, `checkValidity`, `reportValidity`, `setCustomValidity`, `validationMessage`) | ✅ есть | `validity.rs`, `forms.rs`, `tests/url_and_forms.rs` |
| FORM-13 | `output`: интерфейс, value/htmlFor | ✅ есть | `web_apis.rs`, `forms.rs`, `interfaces.rs`, `collections.rs`; `value`/`defaultValue`/`htmlFor` (`DOMTokenList`)/`form`/`labels`/`type`/`name`, `reset()`/`FormData` по Chrome 159 (`tests/output_progress_meter.rs`) |
| FORM-14 | `progress` (`value`, `max`, `position`, отрисовка) | ✅ есть | `control.rs`, `web_apis.rs`, `forms.rs`, `ua.rs`, `layout/controls.rs`, `paint_and_hit.rs`; IDL/санитайзинг, UA-стили, `:indeterminate`, `::-webkit-progress-*`, нативная отрисовка/анимация 60 Гц, fallback (`tests/output_progress_meter.rs`) |
| FORM-15 | `meter` (`value/min/max/low/high/optimum`, отрисовка) | ✅ есть | `control.rs`, `web_apis.rs`, `forms.rs`, `ua.rs`, `layout/controls.rs`; IDL, регионы optimum/suboptimum/even-less-good, `::-webkit-meter-*`, нативная отрисовка/fallback (`tests/output_progress_meter.rs`) |
| FORM-16 | CSS-псевдоклассы форм: `:valid`, `:invalid`, `:required`, `:optional`, `:indeterminate`, `:in-range`, `:out-of-range`, `:read-only`, `:read-write`, `:user-invalid` | 🟡 частично | `selector.rs`, `style/reuse.rs`; добавлены `:valid`/`:invalid`/`:required`/`:optional`/`:in-range`/`:out-of-range`/`:indeterminate` по состоянию валидации с инвалидацией кэша стилей (Chrome 159); нет `:read-only`, `:read-write`, `:user-invalid` |
| FORM-17 | Form-associated custom elements / ElementInternals / `attachInternals`, `setFormValue`, `setValidity` | ❌ нет | не найдено |
| FORM-18 | `dialog`-формы (`method=dialog`) | ❌ нет | `forms.rs` возвращает `None` |
| FORM-19 | Autofill / менеджер паролей | ❌ нет | вне задачи браузерного движка; отдельный план |

---

## 4. События, ввод и жизненный цикл страницы

| ID | Возможность | Статус | Где / комментарий |
|---|---|---|---|
| EV-01 | EventTarget/Event/CustomEvent, `addEventListener` options (`capture/once/passive/signal`) | ✅ есть | `events.rs`, `tests/dom_events.rs`; `composed`/`bubbles` доверенных событий по замерам Chrome 159, `ToggleEvent` (`details`/`dialog`), событие `select` (`tests/event_composition.rs`) |
| EV-02 | Mouse, pointer, keyboard, wheel, scroll, input, change, submit, focus/blur/focusin/focusout | ✅ есть | `events.rs`, `src/tab/input.rs`, `tests/page_input.rs` |
| EV-03 | Pointer capture (`setPointerCapture` и др.) | ✅ есть | `web_apis.rs`, `tests/interactive_controls.rs` |
| EV-04 | Touch Events (`TouchEvent`, `TouchList`, `Touch`) | ❌ нет | `maxTouchPoints = 0`; только Pointer Events |
| EV-05 | Drag and Drop (`DragEvent`, `dragstart/dragover/drop`, файлы) | ❌ нет | `DataTransfer` есть только для clipboard |
| EV-06 | Clipboard events / async Clipboard | 🟡 частично | события и текст `readText/writeText`; нет `ClipboardItem`/изображений |
| EV-07 | Composition events / IME | ✅ есть | `events.rs`, `content_editable.rs`, тесты |
| EV-08 | `beforeinput` / `input` / `selectionchange` | ✅ есть | `editing.rs`, `content_editable.rs`, `tests/content_editable.rs` |
| EV-09 | ResizeObserver / IntersectionObserver / MutationObserver | ✅ есть | `observers.rs`, `mutations.rs`, `tests/observers.rs` |
| EV-10 | PerformanceObserver (`mark`, `measure`, `navigation`, `resource`, `paint`) | ✅ есть | `performance.rs`; нет `longtask`/LCP/CLS/event-timing |
| EV-11 | `requestAnimationFrame` / `requestIdleCallback` / timers | ✅ есть | `vm/timers.rs`, `tests/js_scheduling.rs` |
| EV-12 | MessageEvent / MessageChannel / MessagePort / BroadcastChannel | ✅ есть | `channels.rs`, `events.rs`, `tests/iframe_messaging_and_policy.rs` |
| EV-13 | Storage events | ✅ есть | `events/web_storage.rs`, `tests/storage_events.rs` |
| EV-14 | `hashchange` / `popstate` | ✅ есть | `history.rs`, `tests/page_input.rs` |
| EV-15 | `pageshow` / `pagehide` | ✅ есть | `bfcache.rs`, `src/tab/bfcache.rs`, `tests/bfcache.rs` |
| EV-16 | `beforeunload` / `unload` | ❌ нет | имена `on*` есть в `web_apis.rs`, диспетчеризация не найдена |
| EV-17 | `ReportingObserver` | ❌ нет | не найдено |
| EV-18 | `online`/`offline` (Network Information), `visibilitychange` | 🟡 частично | `visibility.rs` есть; `navigator.connection` — статическая заглушка, `onLine` всегда true |

---

## 5. CSS и вёрстка

| ID | Возможность | Статус | Где / комментарий |
|---|---|---|---|
| CSS-01 | Парсер CSS, каскад, специфичность, CSSOM | ✅ есть | `crates/ferrum_css/src/parser.rs`, `selector.rs`, `style.rs` |
| CSS-02 | Custom properties, `var()`, `env()`, `calc/min/max/clamp`, `color-mix` | ✅ есть | `variables.rs`, тесты |
| CSS-03 | Селекторы: attr, `:is/:where/:not/:has`, `:nth-*`, `:dir` | ✅ есть | `selector.rs` |
| CSS-04 | Media queries (width/height/color/DPI/prefers-color-scheme/reduced-motion/hover/pointer/orientation) | 🟡 частично | `parser.rs`; `print` всегда false, нет `aspect-ratio`, `resolution`, `prefers-contrast`, `forced-colors`, `scripting`; hover/pointer захардкожены |
| CSS-05 | Container queries | ✅ есть | `container.rs`, тесты |
| CSS-06 | Cascade layers (`@layer`, `revert-layer`) | ✅ есть | `style/layers.rs`, тесты |
| CSS-07 | CSS nesting | ✅ есть | `parser.rs`, тесты |
| CSS-08 | Flexbox | ✅ есть | `ferrum_layout/src/flex.rs` |
| CSS-09 | Grid + subgrid | ✅ есть | `layout/grid/` |
| CSS-10 | Таблицы (fixed/auto, colspan/rowspan, caption) | ✅ есть | `layout/table.rs` (T-025) |
| CSS-11 | Floats, positioning (static/relative/absolute/fixed/sticky), stacking | ✅ есть | `layout.rs`, `stacking.rs` |
| CSS-12 | Transforms, transitions, animations, keyframes | ✅ есть | `transform.rs`, `motion.rs`, `animations.rs` |
| CSS-13 | Градиенты (linear/radial/conic/repeating) | ✅ есть | `gradient.rs` |
| CSS-14 | Borders/radius/shadows/backgrounds | ✅ есть | `style.rs`, `canvas.rs` |
| CSS-15 | Шрифты TrueType/WOFF/WOFF2, `@font-face`, font features | ✅ есть | `ttf.rs`, `woff.rs`, `src/tab/fonts.rs`, `tests/web_fonts.rs` |
| CSS-16 | Text layout: `white-space`, `text-wrap: balance`, `letter-spacing`, `line-height`, `line-clamp`, ellipsis | ✅ есть | `style.rs`, `layout.rs` |
| CSS-17 | `word-break`, `overflow-wrap`, `hyphens`, `line-break` | 🟡 частично | `style.rs`, `validate.rs`, `layout.rs`, `declarations.rs`; парсинг/computed/наследование, `word-break` normal/break-all/keep-all/break-word, `overflow-wrap`/`word-wrap` normal/anywhere/break-word (anywhere меняет min-content, break-word — нет), `hyphens` none/manual/auto (`manual` рвёт по `-`/`‐` и `&shy;`, `none` отключает `&shy;`), `line-break` auto/loose/normal/strict/anywhere; ограничения: `hyphens:auto` работает как `manual` без словаря, дефис переноса не рисуется, неполный UAX #14 |
| CSS-18 | RTL / `direction` / `unicode-bidi` / `:dir()` | ✅ есть | `style.rs`, `selector.rs` |
| CSS-19 | `writing-mode`, `text-orientation` | 🟡 частично | `style.rs`, `layout.rs`, `layout/vertical.rs`, `layout/grid/vertical.rs`, `layout/multicol.rs`, `layout/table.rs`, `box_model.rs`, `canvas.rs`, `declarations.rs`; парсинг/computed/наследование `horizontal-tb`/`vertical-rl`/`vertical-lr` (и `sideways-*`/legacy-алиасы), `text-orientation` mixed/upright/sideways; логические размеры/отступы/границы/scroll-*, вертикальные блоки (block flow rl/lr), текстовые колонки с поворотом глифов, вертикальная блочная ширина (`measure_vertical_block_width`), вертикальное выравнивание ячеек `table` (block-axis `cell_align` + inline-axis `text_align`), вертикальный `grid` (обмен осей `columns`/`rows`, `block_rtl`, `grid_extent`/`horizontal_scroll_limit`), `block_rtl` статическая позиция abspos, вертикальный `multicol` (`Columns::new_vertical`) с `inline_rtl`-выравниванием и фрагментированными `inline_pieces`; ограничения: floats, разворот осей `flex` с несколькими элементами, инлайн-элементы со своим `writing-mode`, вертикальные выделение/каретка/корневой скролл и отрицательный `scroll_y` ограничены |
| CSS-20 | Page zoom 50–300% | ✅ есть | `src/tab.rs`; CSS-свойство `zoom` не найдено |
| CSS-21 | Overflow, hit-testing, sticky | ✅ есть | `style.rs`, `stacking.rs` |
| CSS-22 | Scrollbars (нативные/кастомные, `scrollbar-color/width/gutter`, `::-webkit-scrollbar*`) | 🟡 частично | `paint_scrollbars`, `Dimensions::scrollbar`; цвет/толщина/`none`/`thin`/`gutter stable/both-edges`/`color-scheme`/RTL/уголок, WebKit thumb/track/corner; overlay-режим по умолчанию, classic-резервирование только при `gutter`/явном WebKit-размере; нет стрелок, hover-состояний и classic-резервирования `overflow:auto` без `gutter` |
| CSS-23 | `filter` (blur, brightness, drop-shadow и др.) | ✅ есть | `effects.rs`, `effects/filter.rs` |
| CSS-24 | `backdrop-filter` | ✅ есть | `effects/backdrop.rs`, `paint_and_hit.rs`, `effects.rs`; blur/матричные/drop-shadow/opacity по уже нарисованному фону с clip border-box/радиус/ancestor и записью в display-list; без `url()`-ссылок; `transform`/`opacity`-слои — приближённо (фон фильтруется на родительской поверхности) |
| CSS-25 | SVG/CSS presentation properties | ✅ есть | `style.rs` |
| CSS-26 | UA-стили форм и контролов | ✅ есть | `ua.rs`, `controls.rs` |
| CSS-27 | Псевдоэлементы `::before`/`::after`/`::placeholder`/`::first-line`/`::first-letter` | ✅ есть | `selector.rs`, `style.rs`, `leading.rs` |
| CSS-28 | `::marker`, `::selection`, `::backdrop` | ❌ нет | не поддержаны |
| CSS-29 | `@media print`, `@page`, `window.print` | ❌ нет | print-пайплайна нет |
| CSS-30 | View Transitions API | 🟡 частично | `view_transition.rs` (ferrum_js), `style.rs`/`selector.rs`/`ua.rs`, `tab.rs`: same-document `document.startViewTransition()` с `ViewTransition` (`updateCallbackDone`/`ready`/`finished`/`skipTransition`/`types`), реальные растровые снимки старого и нового состояния (весь viewport и элементы с `view-transition-name`/`auto`/`none`/`view-transition-class`), псевдодерево `::view-transition`, `::view-transition-group(*)`, `::view-transition-image-pair(*)`, `::view-transition-old(*)`, `::view-transition-new(*)` (парсинг селекторов, каскад, UA-стили и `@keyframes`, кроссфейд и transform в paint), дубликаты имён с `InvalidStateError`, ошибки callback, `prefers-reduced-motion` (мгновенный пропуск), тесты `tests/view_transitions.rs`. Ограничения: нет cross-document переходов (`@view-transition { navigation: auto }`), `:active-view-transition`/`:active-view-transition-type` и типов в селекторах, `view-transition-group`/`scope` свойства, встроенного в worker/process renderer paint, снимки обрезаются по видимому вьюпорту, псевдоэлементы не видны в `getComputedStyle` |
| CSS-31 | Scroll-driven animations (`animation-timeline`, `scroll()/view()`) | 🟡 частично | `timeline.rs` (ferrum_css/ferrum_js), `motion.rs`, `animations.rs`, `animations/css.rs`, `view.rs`: `animation-timeline` (`auto`/`none`/`scroll()`/`view()`/`--name`), `scroll-timeline`/`scroll-timeline-name/axis`, `view-timeline`/`view-timeline-name/axis/inset`, `animation-range`/`-start`/`-end` (`normal`/`cover`/`contain`/`entry`/`exit`/`entry-crossing`/`exit-crossing`/`<length-percentage>`), scroller `root`/`auto`/`nearest`/`self`/`--name`, прогресс от скролла viewport/элемента и видимости view-timeline, computed-`animation`/`transform`/`opacity` и перерисовка при прокрутке, события `animationstart`/`iteration`/`end`/`cancel`, `@supports`/`CSS.supports`, сосуществование с time-based анимациями, тесты `tests/scroll_animations.rs`. Ограничения: нет JS-интерфейсов `ScrollTimeline`/`ViewTimeline`/`AnimationTimeline` и `timeline-scope`, `view()` прогресс ограничен 0..1 и упрощён для трансформированных/вложенных скроллпортов (без subpixel и RTL-нюансов), нет композиторного потока для scroll-driven анимаций |
| CSS-32 | CSS Typed OM / Houdini (`CSS.registerProperty`, `CSS.paint`, worklets) | 🟡 частично | `crates/ferrum_js/src/typed_om.rs`, `crates/ferrum_css/src/registered.rs`: Typed OM Level 1 (`CSSStyleValue`, `CSSKeywordValue`, `CSSUnitValue`, `CSSNumericValue`, `CSSMath*`, `CSSVariableReferenceValue`, `CSSUnparsedValue`, `CSSImageValue`, `CSSPositionValue`, `CSSTransformValue` + transform-компоненты), `attributeStyleMap`/`computedStyleMap()`, `@property` (парсер `ferrum_css/parser.rs`, `CSSPropertyRule` в CSSOM) и `CSS.registerProperty` с syntax/inherits/initial-value, валидацией вычисленных значений, наследованием и анимациями custom properties; нет Houdini worklets/`CSS.paint`/`registerPaint` (`CSS.paintWorklet` отсутствует), typed-преобразование покрывает основные свойства (для остальных — CSSStyleValue/plain), `computedStyleMap()` перечисляет поддерживаемый движком набор свойств, `@property` внутри `@media`/`@container` не учитывает условие группы, а вычисленный `transform` в `computedStyleMap()` представлен одним `CSSMatrixComponent` из матрицы движка |
| CSS-33 | MathML DOM/вёрстка | ❌ нет | только namespace в парсере |
| CSS-34 | `scroll-snap`, `overscroll-behavior` | 🟡 частично | `style.rs`, `validate.rs`, `shorthand.rs`, `layout/scroll_snap.rs`, `paint_and_hit.rs`, `src/tab.rs`, `crates/ferrum_js/src/view.rs`; `scroll-snap-type` (none/x/y/block/inline/both + mandatory/proximity), `scroll-snap-align` (start/end/center по осям), `scroll-snap-stop`, `scroll-padding-*`/`scroll-margin-*`, `overscroll-behavior(-x/-y/-block/-inline)`; снап колесом/`scroll_by`/`scrollTo`/smooth-scroll для контейнеров и viewport (padding/margin, proximity 1/2 snapport, mandatory nearest), цепочка колеса блокируется `contain`/`none`; ограничения: нет `scrollend`, drag/тач-fling, `scrollIntoView` без снапа, `scroll-snap-stop:always` не останавливает колесо/скрипт (как в замере Chrome 159) |
| CSS-35 | CSS anchor positioning / `popover` UA-стили | 🟡 частично | только UA-правило `[popover]:not(:popover-open)` |

---

## 6. Графика, медиа, WebAssembly

| ID | Возможность | Статус | Где / комментарий |
|---|---|---|---|
| MED-01 | Canvas 2D (пути, заливка, градиенты, текст, `drawImage`, `ImageData`, clip, composite) | 🟡 частично | `canvas2d.rs`, `web_apis.rs`; нет `Path2D`, `createPattern`, `createConicGradient`, `isPointInPath`, `roundRect`, теней/фильтров, полных text metrics, реальных `lineCap/lineJoin` |
| MED-02 | OffscreenCanvas | ❌ нет | не найдено |
| MED-03 | ImageBitmap / `createImageBitmap` | ❌ нет | не найдено |
| MED-04 | WebGL 1.0 / 2.0 | 🟡 частично | `ferrum_webgl`; программный растеризатор; нет stencil, UBO, transform feedback, queries/sync, MRT/blit, 3D/cube/array-текстур, samplerCube, context loss; 4 расширения |
| MED-05 | GLSL ES 1.00 / 3.00 | 🟡 частично | `glsl.rs`; uniform blocks и часть GLSL ES 3.00 не поддержаны |
| MED-06 | WebGPU | ❌ нет | `navigator.gpu` отсутствует |
| MED-07 | SVG DOM / SMIL | 🟡 частично | `SVGElement/SVGSVGElement/SVGRect/SVGLength`; нет `SVGPathElement`, `getTotalLength`, `SVGMatrix`, SMIL |
| MED-08 | HTMLMediaElement `<video>/<audio>`, события, `requestVideoFrameCallback` | ✅ есть | `media.rs`, `tests/media_playback.rs`, вывод звука через WASAPI; сверено с Chrome 159 на W3C `mediaevents.html` (загрузка `<source>`, `load()`, `currentSrc`/`networkState`, `abort`/`emptied`/`suspend`, `volume` double, `width`/`height`, `textTracks` как пустой `TextTrackList` (EventTarget)); нет `<track>`/`addTextTrack`/cues |
| MED-09 | Media Source Extensions (MSE) | ✅ есть | `media/mse.rs`, `tests/media_playback.rs`; ограничения Ogg MSE, многоканальный Vorbis |
| MED-10 | Кодеки: MP4/fMP4, WebM, Ogg, WAV/MP3/AAC-ADTS, FLAC/Vorbis | 🟡 частично | `ferrum_media`; H.264/HEVC/AV1/VP8/VP9/AAC/AC-3/MP3/Opus через Windows Media Foundation; на не-Windows платформенных декодеров нет |
| MED-11 | WebCodecs (`EncodedVideoChunk`, `VideoDecoder`, `VideoFrame`) | 🟡 частично | `web_apis/codecs.rs`; нет encoder, audio, обрезки/конвертации/передачи кадров |
| MED-12 | Web Audio API | 🟡 частично | `web_apis/audio.rs`; реальный DSP в OfflineAudioContext/decodeAudioData; live-вывод, AudioWorklet, MediaStream/MediaElementSource и часть нод отсутствуют |
| MED-13 | MediaRecorder | ❌ нет | `typeof MediaRecorder === "undefined"` |
| MED-14 | getUserMedia / getDisplayMedia / MediaStreamTrack | ❌ нет | только заглушки конструкторов MediaStream |
| MED-15 | Picture-in-Picture | ❌ нет | `pictureInPictureEnabled === false` |
| MED-16 | EME / DRM | ❌ нет | не найдено (сознательно не обходить) |
| MED-17 | Media Session / Media Capabilities | ✅ есть | `media_session.rs`, `tests/media_web_apis.rs` |
| MED-18 | WebAssembly 1.0 Core (декодер, валидатор, VM) | ✅ есть | `crates/ferrum_wasm`; лимит 4096 страниц = 256 МиБ |
| MED-19 | Wasm Threads/Atomics, shared memory | ✅ есть | `ferrum_wasm/src/shared.rs`, `tests/js_webassembly.rs` |
| MED-20 | Wasm reference types / externref | 🟡 частично | `FuncRef/ExternRef`; полного GC/funcref-подтипирования нет |
| MED-21 | Wasm SIMD, GC, exceptions, tail calls, memory64, multi-memory | ❌ нет | `types.rs`/`decoder.rs` отклоняют |
| MED-22 | JS API WebAssembly (`Module/Instance/Memory/Table/Global`, streaming) | ✅ есть | `vm/wasm/`, `tests/js_webassembly.rs`; нет `Tag/Exception/JSPI` |
| MED-23 | MathML | ❌ нет | только namespace |
| MED-24 | WebRTC / ORTC | ❌ нет | не найдено; см. раздел 7 |

---

## 7. Сеть и real-time

| ID | Возможность | Статус | Где / комментарий |
|---|---|---|---|
| NET-01 | `fetch`, Request/Response/Headers/Body/FormData | ✅ есть | `requests.rs`, `body.rs`, `tests/fetch_streaming.rs` |
| NET-02 | AbortController / AbortSignal | ✅ есть | `events.rs`, `tests/fetch_streaming.rs` |
| NET-03 | XMLHttpRequest | ✅ есть | `xhr.rs`, `tests/web_requests.rs` |
| NET-04 | WebSocket | ✅ есть | `realtime.rs`, `ferrum_net/src/realtime/websocket.rs`, `tests/realtime.rs` |
| NET-05 | EventSource | ✅ есть | `realtime.rs`, `ferrum_net/src/realtime/event_source.rs`, `tests/realtime.rs` |
| NET-06 | `navigator.sendBeacon` | ✅ есть | `requests.rs`, `tests/web_requests.rs` |
| NET-07 | WebTransport | ❌ нет | API не найден (HTTP/3-клиент в сети есть) |
| NET-08 | WebRTC: RTCPeerConnection, RTCDataChannel, RTCCertificate, RTCSessionDescription, RTCIceCandidate, media tracks | ❌ нет | не найдено в коде/тестах |
| NET-09 | HTTP/1.1, keep-alive, chunked | ✅ есть | `ferrum_net/src/http1.rs`, тесты |
| NET-10 | HTTP/2 (HPACK, flow control, мультиплексирование) | ✅ есть | `http2.rs`, `tests/http2.rs` |
| NET-11 | HTTP/3 / QUIC | ✅ есть | `http3.rs`, Alt-Svc, QPACK; live-тесты `#[ignore]` |
| NET-12 | TLS 1.2 / 1.3 (Windows Schannel) | ✅ есть | `docs/NETWORKING_AND_SECURITY.md`; на не-Windows TLS-бэкенда нет |
| NET-13 | HTTP-кэш | ✅ есть | `ferrum_net/src/cache.rs`; RAM/диск, LRU, revalidation, Range, Vary |
| NET-14 | Cookies (RFC 6265bis, SameSite, `__Host-`/`__Secure-`, PSL) | ✅ есть | `ferrum_net/src/cookie.rs`, тесты |
| NET-15 | Referrer Policy | ✅ есть | `referrer.rs` |
| NET-16 | DNS (системный резолвер, TTL-кэш) | ✅ есть | `resolver.rs`; DoH/DNSSEC нет |
| NET-17 | Прокси / PAC / SOCKS / VPN | ❌ нет | настроек и proxy-клиента нет |
| NET-18 | gzip/deflate/Brotli | ✅ есть | `deflate.rs`, `brotli.rs` |
| NET-19 | Compression Streams API | ❌ нет | gzip/deflate/brotli есть только внутри сети |
| NET-20 | Preload / resource hints (`preload`, `modulepreload`, `preconnect`) | 🟡 частично | `link_preload` тесты; `preloader-link-media` исправлен в ветке; полного набора hint-ов нет |
| NET-21 | Service Worker / Push / Background Sync | ❌ нет | `navigator.serviceWorker` отсутствует; CacheStorage отдельно есть |
| NET-22 | Web Locks | 🟡 частично | заглушка: callback игнорируется, очереди/взаимного исключения нет |
| NET-23 | BroadcastChannel / MessageChannel / MessagePort / structuredClone | ✅ есть | `channels.rs`, `structured.rs`, тесты |
| NET-24 | Dedicated Worker (classic/module, importScripts, Blob/data, transferables) | ✅ есть | `workers.rs`, `tests/dedicated_workers.rs` |
| NET-25 | SharedWorker | ❌ нет | не найдено |
| NET-26 | Worklets (Audio/Paint/Layout/Animation) | ❌ нет | не найдено |

---

## 8. Хранилища, файлы, URL

| ID | Возможность | Статус | Где / комментарий |
|---|---|---|---|
| STO-01 | `localStorage` / `sessionStorage`, storage events, персистентность | ✅ есть | `storage.rs`, `tests/storage_events.rs`, `storage_restart.rs` |
| STO-02 | IndexedDB | ✅ есть | `indexed.rs`, `tests/indexed_db.rs`, WPT 210/210 |
| STO-03 | Cache Storage (`caches`) | ✅ есть | `indexed/cache.rs`, `tests/cache_storage.rs`, WPT 11/11 |
| STO-04 | Storage API (`estimate`, `quota`, `persisted`, `persist`) | ✅ есть | `indexed/buckets.rs`, тесты |
| STO-05 | Storage Buckets (`navigator.storageBuckets`) | ✅ есть | `indexed/buckets.rs`, WPT buckets 7/7 |
| STO-06 | Cookies / `document.cookie` | ✅ есть | `web_apis.rs`, `ferrum_net/src/cookie.rs` |
| STO-07 | CookieStore API | ❌ нет | не найдено |
| STO-08 | File API: Blob / File / FileReader / object URLs | ✅ есть | `blob.rs`, `file_reader.rs`, тесты |
| STO-09 | OPFS (`navigator.storage.getDirectory`, FileSystemFileHandle/DirectoryHandle, writable/sync, FileSystemObserver) | ✅ есть | `indexed/files.rs`, `tests/origin_files.rs`, WPT fs 20/20 |
| STO-10 | File System Access pickers (`showOpenFilePicker`, `showSaveFilePicker`, `showDirectoryPicker`) | ❌ нет | не найдено |
| STO-11 | URL / URLSearchParams | ✅ есть | `url_api.rs`, `pairs.rs`, `tests/url_and_forms.rs` |
| STO-12 | URLPattern | ❌ нет | не найдено |
| STO-13 | Storage Access / SharedStorage / FedCM | ❌ нет | не найдено |

---

## 9. Крипто и безопасность

| ID | Возможность | Статус | Где / комментарий |
|---|---|---|---|
| SEC-01 | WebCrypto: SHA-1/256/384/512, HMAC, AES-CTR/CBC/GCM/KW, PBKDF2, HKDF, ECDSA/ECDH P-256/P-384 | 🟡 частично | `webcrypto.rs`, `tests/webcrypto.rs`; нет RSA, Ed25519/X25519 |
| SEC-02 | `crypto.getRandomValues`, `randomUUID`, `subtle` | ✅ есть | `webcrypto.rs`, тесты |
| SEC-03 | Credential Management (`PasswordCredential`, `FederatedCredential`) | 🟡 частично | `navigator.credentials` — заглушка; классов нет |
| SEC-04 | WebAuthn / PublicKeyCredential / passkeys | ❌ нет | не найдено |
| SEC-05 | Permissions API | 🟡 частично | `query` возвращает фиктивный `prompt`; `onchange` и реальные состояния отсутствуют |
| SEC-06 | CSP | 🟡 частично | `ferrum_net/src/security/csp.rs`: директивы, nonce/hash, strict-dynamic, trusted-types; нет Report-Only, `securitypolicyviolation`, полноценного sandbox |
| SEC-07 | SRI | ✅ есть | `integrity.rs`, тесты |
| SEC-08 | CORS / preflight | ✅ есть | `web_request.rs`, `preflight.rs`, тесты |
| SEC-09 | COEP / COOP / CORP | ✅ есть | `resource/embedder.rs`, `src/tab.rs`, тесты |
| SEC-10 | Permissions-Policy | 🟡 частично | парсер и наследование есть; реально применяется к fullscreen/clipboard/gamepad/COI; для отсутствующих API не покрыта |
| SEC-11 | Trusted Types | ✅ есть | `trusted.rs`, `tests/trusted_types.rs` |
| SEC-12 | Reporting API (`ReportingObserver`, Report-To/Reporting-Endpoints) | ❌ нет | не найдено |
| SEC-13 | HSTS | ✅ есть | `ferrum_net/src/security.rs` |
| SEC-14 | User Activation / Transient Activation | ✅ есть | `fullscreen.rs`, `tests/page_input.rs` |
| SEC-15 | Mixed content protection (блокировка HTTP-субресурсов/запросов на HTTPS-страницах) | ✅ есть | `ferrum_net/src/resource.rs::mixed_content()`, `web_request.rs::check_url` |
| SEC-17 | Safe Browsing / фишинг / malware / репутация загрузок | ❌ нет | проверок и списков репутации нет |
| SEC-16 | Изоляция процессов (Windows AppContainer) и Job Object-лимиты | ✅ есть | `src/tab/worker/process/`, `docs/NETWORKING_AND_SECURITY.md`; на не-Windows — поток/in-process |

---

## 10. Устройства и прочие Web API

| ID | Возможность | Статус | Где / комментарий |
|---|---|---|---|
| DEV-01 | Geolocation | ❌ нет | `docs/ARCHITECTURE.md`, тест проверяет отсутствие |
| DEV-02 | Notifications | ❌ нет | не найдено |
| DEV-03 | Push API / PushManager | ❌ нет | не найдено |
| DEV-04 | Vibration (`navigator.vibrate`) | 🟡 частично | заглушка, всегда `false` |
| DEV-05 | Battery Status (`getBattery`) | 🟡 частично | статический объект без событий и BatteryManager |
| DEV-06 | Gamepad API | 🟡 частично | `web_apis/gamepad.rs`: Windows + XInput, до 4 контроллеров; нет вибрации и других платформ |
| DEV-07 | Screen Orientation (`type`, `angle`, `change`, `lock`) | 🟡 частично | `media_query.rs`; `lock()` отклоняется `NotSupportedError` |
| DEV-08 | Wake Lock | 🟡 частично | заглушка, фиктивный lock |
| DEV-09 | Clipboard API (`readText/writeText`) | 🟡 частично | `web_apis/clipboard.rs`: только текст через IPC и trusted gesture; нет `ClipboardItem`/изображений |
| DEV-10 | EyeDropper | ❌ нет | не найдено |
| DEV-11 | Web Bluetooth / WebUSB / WebSerial / WebHID / WebNFC / WebMIDI | ❌ нет | не найдено |
| DEV-12 | Ambient Light / Gyroscope / Accelerometer | ❌ нет | не найдено |
| DEV-13 | DeviceMotion / DeviceOrientation | ❌ нет | только имена `on*` в `trusted.rs` |
| DEV-14 | Touch Events | ❌ нет | см. EV-04 |
| DEV-15 | Pointer Lock | ❌ нет | не найдено |
| DEV-16 | Screen Capture (`getDisplayMedia`) | ❌ нет | не найдено |
| DEV-17 | Selection API (DOM Selection) | ✅ есть | `selection.rs`, `tests/js_selection_and_character_data.rs` |
| DEV-18 | Fullscreen | ✅ есть | см. DOM-21 |
| DEV-19 | Picture-in-Picture | ❌ нет | `pictureInPictureEnabled === false` |
| DEV-20 | Payment Request / PaymentHandler | ❌ нет | не найдено |
| DEV-21 | WebXR | ❌ нет | `navigator.xr` отсутствует |
| DEV-22 | SpeechRecognition | ❌ нет | не найдено |
| DEV-23 | SpeechSynthesis | 🟡 частично | заглушка: `speak/cancel/...` — no-op, `getVoices() === []`; `SpeechSynthesisUtterance` не найден |
| DEV-24 | Idle Detection / Local Font Access / Compute Pressure | ❌ нет | не найдено |
| DEV-25 | Network Information (`navigator.connection`) | 🟡 частично | статический объект, событий/класса нет; `onLine` всегда `true` |
| DEV-26 | Web Share / Keyboard Lock+Map | 🟡 частично | заглушки (`share` → undefined, `canShare` → false, `getLayoutMap` → {}) |
| DEV-27 | User Activation / Trusted Types | ✅ есть | см. SEC-11, SEC-14 |
| DEV-28 | Media Session / Media Capabilities | ✅ есть | `web_apis/media_session.rs`, `tests/media_web_apis.rs` |
| DEV-29 | Web Bluetooth/USB/Serial/HID device pickers | ❌ нет | не найдено |

---

## 11. Оболочка браузера и инфраструктура (`src/`)

| ID | Возможность | Статус | Где / комментарий |
|---|---|---|---|
| APP-01 | Вкладки (открытие/закрытие/восстановление/переключение) | ✅ есть | `src/app.rs`, `tests/tab_processes.rs` |
| APP-02 | Навигация, история, омнибокс, back/forward | ✅ есть | `src/tab/history.rs`, `src/app.rs` |
| APP-03 | Закладки и панель закладок | ✅ есть | `src/storage.rs`, `about:bookmarks`; папок/импорта нет |
| APP-04 | Настройки (тема, home, поисковик, JS, zoom, язык, reduced motion) | ✅ есть | `src/storage.rs`, `about:settings` |
| APP-05 | Встроенные страницы `about:` и `view-source:` | ✅ есть | `src/pages.rs` (home, demo, webgl, wasm, bookmarks, history, downloads, cache, settings, ferrum, help, blank, invalid-url) |
| APP-06 | Менеджер загрузок | 🟡 частично | `about:downloads`, сохранение завершённых attachment; нет прогресса/pause/resume |
| APP-07 | HTTP-кэш | ✅ есть | `ferrum_net/src/cache.rs` |
| APP-08 | Кэш обработанных ресурсов L1/L2 | 🟡 частично | L1 256 МиБ/1024; L2 host-store и кодеки AST/изображений/шрифтов добавлены, в загрузке страниц L2 ещё не участвует |
| APP-09 | bfcache (back/forward cache) | 🟡 частично | `tests/bfcache.rs` 35/35 для in-process; Windows process-per-document не использует `Tab::bfcache` и не шлёт `pagehide` при навигации |
| APP-10 | Process-renderer, sandbox, восстановление после crash | ✅ есть | Windows AppContainer на документ, Job Object-лимит 2–8 ГиБ |
| APP-11 | DevTools (Elements/Console/Network/Performance) | 🟡 частично | `src/ui.rs`; нет Sources/debugger/breakpoints/source maps/Application/A11y/RDP |
| APP-12 | Профили и изоляция данных | 🟡 частично | один профиль `browser_data/`, site-info/очистка, эфемерные cache-scope; multi-profile/аккаунтов нет |
| APP-13 | Safe Browsing / фишинг / malware | ❌ нет | не найдено |
| APP-14 | Автообновление и релиз-каналы | ❌ нет | ручной ZIP, подписи/updater нет |
| APP-15 | Доступность (A11y tree, UIA, screen reader) | ❌ нет | A11y-дерева/UIA нет |
| APP-16 | Печать / print preview / `window.print` | ❌ нет | не найдено |
| APP-17 | Поиск по странице, масштаб | ✅ есть | `src/tab.rs`, `Ctrl+F`, `Ctrl+/-/0` |
| APP-18 | Клавиатурные сокращения | ✅ есть | `src/app.rs`, README |
| APP-19 | Жесты / touch / pinch | 🟡 частично | колесо/трекпад-скролл; touch/pinch/swipe нет |
| APP-20 | Менеджер паролей / autofill | ❌ нет | не найдено |
| APP-21 | Расширения / WebExtensions | ❌ нет | не найдено |
| APP-22 | Пользовательские скрипты (userscripts) | ❌ нет | не найдено |
| APP-23 | Приватный режим / incognito | ❌ нет | нет отдельного профиля/режима |
| APP-24 | PDF-просмотрщик | ❌ нет | `navigator.pdfViewerEnabled === false` |
| APP-25 | i18n (36 языков), fullscreen, site-info | ✅ есть | `src/i18n.rs`, `src/app/fullscreen.rs`, `src/ui/site_info.rs` |
| APP-26 | Spellcheck в полях/contenteditable | ❌ нет | не найдено |
| APP-27 | Расширенное управление вкладками (pin/mute/duplicate/vertical/tab groups/сессии) | ❌ нет | не найдено |
| APP-28 | Прокси / PAC / VPN, DoH/DNSSEC | ❌ нет | не найдено |
| APP-29 | Кроссплатформенность (Linux/macOS/ARM64) | 🟡 частично | Windows x64 — основной; Linux/macOS только headless-окно; ARM64 без нативного прогона |
| APP-30 | WPT-инфраструктура (`tools/wpt.py`, `tools/test262.py`, `css_reftests.py`) | ✅ есть | 15 WPT-наборов, Test262 20 разделов, CSS 60/60 |

---

## 12. Приоритетный план по матрице

Отметки: `[x]` — закрыто, `[ ]` — открыто; после выполнения задачи меняйте статус соответствующей строки матрицы и отмечайте пункт здесь. Крупные направления ведутся отдельными PR по процессу проекта.

### P0 — фундамент полноценного браузера

- [ ] **P0-01 JIT и оптимизирующие tiers** (JS-16) — план `docs/JS_ENGINE_V2_PLAN.md`; сейчас только AST/quick bytecode/numeric VM.
- [ ] **P0-02 Поколенческий/инкрементальный GC и точные stack maps** (JS-18).
- [ ] **P0-03 Service Worker + Push + Background Sync** (NET-21, DEV-03) — есть CacheStorage/IndexedDB/OPFS; без ServiceWorker нет PWA/offline.
- [ ] **P0-04 OOPIF/site isolation и bfcache в production-пути Windows** (APP-09, APP-10).
- [ ] **P0-05 Полноценный DevTools debugger** (APP-11).
- [ ] **P0-06 WebRTC / ORTC** (NET-08, MED-14) — `RTCPeerConnection`, `RTCDataChannel`, `RTCCertificate`, ICE/DTLS/SRTP, tracks; крупная отдельная подсистема.
- [ ] **P0-07 Захват и запись медиа** (MED-13, MED-14, MED-15) — getUserMedia/getDisplayMedia/MediaRecorder/PiP.
- [ ] **P0-08 WebGL 2 / WebGPU / GPU-растеризация** (MED-04, MED-06).
- [ ] **P0-09 Wasm-предложения: SIMD, GC, exceptions, tail calls, memory64, multi-memory; Wasm JIT** (MED-21).
- [ ] **P0-10 Менеджер паролей, autofill, WebAuthn/passkeys** (FORM-19, SEC-03, SEC-04).
- [ ] **P0-11 Safe Browsing** (APP-13, SEC-17).
- [ ] **P0-12 Расширения/WebExtensions и userscripts** (APP-21, APP-22).

### P1 — пользовательская и платформенная полнота

- [ ] **P1-01 CSS-псевдоклассы валидации форм** (FORM-16) — сделаны `:valid/:invalid/:required/:optional/:in-range/:out-of-range/:indeterminate`; остаются `:read-only/:read-write/:user-invalid`.
- [ ] **P1-02 Form-associated custom elements / ElementInternals** (DOM-24, FORM-17).
- [ ] **P1-03 Датовые input-типы, `valueAsDate`, `stepUp/stepDown` для number, `indeterminate`, `defaultValue`** (FORM-04, FORM-05, FORM-07).
- [ ] **P1-04 Popover API** (DOM-18).
- [ ] **P1-05 Полнота `<dialog>`** (DOM-19) — `::backdrop`, `form method=dialog`, focus-trap/inert (события `cancel`/Esc и `beforetoggle`/`toggle`/`close` уже есть).
- [ ] **P1-06 Sanitizer API и parseHTMLUnsafe** (DOM-16).
- [ ] **P1-07 Drag & Drop API** (EV-05).
- [ ] **P1-08 Touch Events и touch-жесты** (EV-04, APP-19).
- [ ] **P1-09 beforeunload/unload** (EV-16).
- [ ] **P1-10 Scoped custom element registries** (DOM-06, DOM-23).
- [ ] **P1-11 CSS Typed OM / Houdini / worklets** (CSS-32, NET-26) — Typed OM, `StylePropertyMap`, `@property`/`CSS.registerProperty` и анимации custom properties реализованы; Houdini worklets и `CSS.paint()` остаются.
- [ ] **P1-12 View Transitions и scroll-driven animations** (CSS-30, CSS-31) — same-document View Transitions и CSS scroll-driven анимации реализованы; остаются cross-document переходы, селекторы типов/активных переходов и JS-интерфейсы `ScrollTimeline`/`ViewTimeline`.
- [ ] **P1-13 CSS writing modes и переносы текста** (CSS-17, CSS-19) — ядро переносов и вертикальной раскладки текста/блоков/grid/table/multicol с логическими свойствами и фрагментированными `inline_pieces` реализовано (CSS-17/19 🟡 частично); остаётся словарь `hyphens:auto`/UAX #14, floats, разворот осей `flex` с несколькими элементами, вертикальные выделение/каретка/корневой скролл и отрицательный `scroll_y`.
- [ ] **P1-14 Псевдоэлементы `::selection`, `::marker`, `::backdrop`** (CSS-28).
- [ ] **P1-15 Media Queries: print/aspect-ratio/resolution/prefers-contrast/forced-colors/scripting** (CSS-04, CSS-29, APP-16).
- [ ] **P1-16 backdrop-filter, scrollbars, scroll-snap, overscroll-behavior** (CSS-24, CSS-22, CSS-34) — `backdrop-filter`, базовые scrollbars (`scrollbar-color/width/gutter`, `::-webkit-scrollbar*`, `color-scheme`), `scroll-snap` и `overscroll-behavior` реализованы; остаются `scrollend`, drag/тач-fling и жестовый `scroll-snap-stop:always`, а также ограничения `backdrop-filter` (`url(...)`, offscreen-слои) и scrollbars (кнопки-стрелки, `:hover` WebKit-псевдоэлементов, внешняя полоса окна).
- [ ] **P1-17 OffscreenCanvas / ImageBitmap / createImageBitmap / ImageDecoder** (MED-02, MED-03).
- [ ] **P1-18 SVG DOM и SMIL** (MED-07).
- [ ] **P1-19 MathML DOM и вёрстка** (CSS-33, MED-23).
- [ ] **P1-20 ReportingObserver и расширенные PerformanceObserver-типы** (EV-17, EV-10).
- [ ] **P1-21 HTMLProgressElement/HTMLMeterElement, label.control/labels, datalist UI** (FORM-09, FORM-13, FORM-14, FORM-15): `output`/`progress`/`meter` (FORM-13/14/15 ✅) и `label.control`/`labels` (FORM-09 ✅) закрыты; остаётся datalist UI.
- [ ] **P1-22 Canvas 2D: Path2D, patterns, roundRect, isPointInPath, shadows/filters, text metrics** (MED-01).
- [ ] **P1-23 CSS zoom и print (`window.print`, `@media print`, `@page`)** (CSS-20, CSS-29, APP-16).
- [ ] **P1-24 Accessibility tree/UIA, multi-profile/incognito, downloads pause/resume, автообновление, PDF viewer** (APP-15, APP-12, APP-06, APP-14, APP-24).
- [ ] **P1-25 Прокси/PAC/VPN, DoH/DNSSEC, Web Locks, Compression Streams, URLPattern, CookieStore** (NET-17, NET-16, NET-22, NET-19, STO-12, STO-07).
- [ ] **P1-26 Device APIs: Geolocation, Notifications, File System Access pickers, Clipboard полностью, Screen Orientation lock, Battery/Vibration/Wake Lock/NetworkInformation, аппаратные API, WebXR, Payment, Speech, WebTransport** (DEV-01…DEV-29, NET-07).
- [ ] **P1-27 Медиа-покрытие: WebCodecs encoder/audio, Web Audio live/AudioWorklet, кодеки на не-Windows** (MED-10, MED-11, MED-12).
- [ ] **P1-28 Остаточные Test262/WPT-пробелы** (JS-20, JS-21; DOM-27 — режимы вставки HTML закрыты, остаётся поведение `colgroup` из регрессионных тестов).
- [ ] **P1-29 Touch/pinch/swipe, spellcheck, расширенное управление вкладками, кроссплатформенность** (APP-19, APP-26, APP-27, APP-29).
- [x] **P1-30 Медиа-страница W3C `mediaevents.html` — приёмочная сверка с Chrome 159** (MED-08): сверено 2026-12-30 на шести этапах (`initial`, `load()`, `play()`, `pause()`, seek/rate/volume, `switchVideo`); остаётся `<track>`/`addTextTrack`.

### P2 — поддержание матрицы

- [ ] **P2-01** После каждого PR, закрывающего возможность, обновлять статус строки и отметку плана в этом документе.
- [ ] **P2-02** При добавлении новой подсистемы (например WebRTC/SharedWorker/ServiceWorker) выделять отдельный подраздел/ID и фиксировать этапы (интерфейсы → протокол → интеграция с ОС → WPT/замеры → релиз).
- [ ] **P2-03** Раз в волну сверять матрицу с `TASKS.md` и `CHANGELOG.md`, чтобы статусы не расходились с кодом.
