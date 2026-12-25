# Задачи Ferrum Browser

## 🚀 Active tasks

| ID | Дата | Задача | План | Статус |
|----|------|--------|------|--------|
| T-001 | 2026-12-25 | Phase 1: chrome-compare harness, fixtures и baseline | [`2026-12-25-chrome-parity.md`](docs/plans/2026-12-25-chrome-parity.md) | 🔄 In progress — harness/fixtures/baseline doc merged (PR #137); полный Chrome/Ferrum baseline ждёт незагруженную машину |
| T-002 | 2026-12-25 | Phase 2: дельта-каскад стилей (body/:root vars, transition_color, без O(N) prepare) | [`2026-12-25-chrome-parity.md`](docs/plans/2026-12-25-chrome-parity.md) | ✅ Done (PR #144) |
| T-003 | 2026-12-25 | Phase 3: инкрементальная вёрстка (анимации, @container, ch, float, inline-relative, paint-only) | [`2026-12-25-chrome-parity.md`](docs/plans/2026-12-25-chrome-parity.md) | ✅ Done (PR #138) |
| T-004 | 2026-12-25 | Phase 4: дельта capture/paint и пространственный кэш | [`2026-12-25-chrome-parity.md`](docs/plans/2026-12-25-chrome-parity.md) | ✅ Done (PR #142) |
| T-005 | 2026-12-25 | Phase 5a: DOM-арена — generation NodeId, free-list, сборка откреплённых поддеревьев | [`2026-12-25-chrome-parity.md`](docs/plans/2026-12-25-chrome-parity.md) | ✅ Done (PR #140) |
| T-006 | 2026-12-25 | Phase 5b: GC/память — учёт, безопасные точки при call_depth>0, пик SmartCaptcha | [`2026-12-25-chrome-parity.md`](docs/plans/2026-12-25-chrome-parity.md) | 🔄 In progress — точный учёт и аудит root-set готовы; merge main + retest; снижение пика выделено в T-011 |
| T-007 | 2026-12-25 | Phase 6: таймеры/rAF/idle/observers — бюджеты кадра и observer storm | [`2026-12-25-chrome-parity.md`](docs/plans/2026-12-25-chrome-parity.md) | ✅ Done (PR #139) |
| T-008 | 2026-12-25 | Phase 7: визуальная/функциональная совместимость (VE editing API, SmartCaptcha, Google legacy) | [`2026-12-25-chrome-parity.md`](docs/plans/2026-12-25-chrome-parity.md) | 🔄 In progress — T-008a (PR #141), T-008b (PR #143) слиты; T-008a2 и T-008c1 в работе; T-008c2 впереди |
| T-009 | 2026-12-25 | Phase 9: стабилизация флейков и финальные ворота | [`2026-12-25-chrome-parity.md`](docs/plans/2026-12-25-chrome-parity.md) | 🔄 In progress — T-009a флейки в работе |
| T-011 | 2026-12-25 | T-006b: снижение пика памяти синхронного вызова (компактные числовые массивы / безопасные точки GC) | [`2026-12-25-chrome-parity.md`](docs/plans/2026-12-25-chrome-parity.md) | 📝 Planning |
| T-012 | 2026-12-25 | T-008c2: ClipboardEvent/DataTransfer и execCommand/queryCommand* | [`2026-12-25-chrome-parity.md`](docs/plans/2026-12-25-chrome-parity.md) | 📝 Planning |

## 📦 Backlog

| ID | Дата | Задача | План | Заметка |
|----|------|--------|------|---------|
| T-010 | 2026-12-25 | Phase 8: JS calls round 3 (calls ≤1.00×, без JIT) | [`2026-12-25-chrome-parity.md`](docs/plans/2026-12-25-chrome-parity.md) | Условная: ждёт решения владельца и Q-001/Q-002 |
