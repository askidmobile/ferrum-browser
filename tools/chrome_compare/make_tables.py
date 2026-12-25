"""Render markdown tables from summary.json for the report (stdlib only).

Usage:
  python make_tables.py [--summary FILE]
Default summary: <repo>/target/chrome-compare/summary.json.
"""
import argparse
import contextlib
import io
import json
from pathlib import Path
import sys

SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parents[1]
DEFAULT_SUMMARY = REPO_ROOT / "target" / "chrome-compare" / "summary.json"

ORDER = [
    "wikipedia_article",
    "wikipedia_main",
    "google_fixture_dark",
    "google_fixture_light",
    "heavy_raf_read_28k",
    "heavy_transition_color",
    "heavy_raf_mutate",
    "heavy_raf_read_anim",
    "heavy_raf_read_leaf",
    "wiki_article_live",
    "wiki_main_live",
    "google_live",
]
NAMES = {
    "wikipedia_article": "ru.wikipedia — статья «Яндекс Маркет» (фикстура)",
    "wikipedia_main": "ru.wikipedia — главная (фикстура)",
    "wiki_article_live": "ru.wikipedia — статья «Яндекс Маркет» (живая)",
    "wiki_main_live": "ru.wikipedia — главная (живая)",
    "google_live": "google.com?hl=ru (живая)",
    "google_fixture_dark": "Google fixture legacy dark (локально)",
    "google_fixture_light": "Google fixture legacy light (локально)",
    "heavy_raf_read_28k": "Фикстура raf_read_28k (~18k DOM, 6308 эл.)",
    "heavy_transition_color": "Фикстура transition_color (6308 эл.)",
    "heavy_raf_mutate": "Фикстура raf_mutate (6308 эл.)",
    "heavy_raf_read_anim": "Фикстура raf_read_anim (6308 эл.)",
    "heavy_raf_read_leaf": "Фикстура raf_read_leaf (6308 эл.)",
}


def _order(summary):
    scenarios = summary.get("scenarios", {})
    ordered = [tag for tag in ORDER if tag in scenarios]
    ordered.extend(sorted(tag for tag in scenarios if tag not in ORDER))
    complete = []
    for tag in ordered:
        s = scenarios[tag]
        if "total_ms" in (s.get("ferrum") or {}) and "combined" in (s.get("chrome") or {}):
            complete.append(tag)
    return complete


def _name(tag):
    return NAMES.get(tag, tag)


def fmt(x, nd=1):
    if x is None:
        return "—"
    if isinstance(x, str):
        return x
    return f"{x:.{nd}f}"


def num(x, nd=1):
    try:
        v = float(x)
        return fmt(v, nd)
    except (TypeError, ValueError):
        return "—"


def fmt_ms(us, nd=1):
    if us is None:
        return "—"
    return fmt(us / 1000.0, nd)


def fmt_ratio(x):
    if x is None:
        return "—"
    return str(x)


def fmt_over(over, total):
    if over is None or total is None:
        return "—"
    return f"{int(over)}/{int(total)}"


def table1(summary):
    S = summary["scenarios"]
    print("### Таблица 1. Суммарные рабочие стадии загрузка + 4 000 мс, медиана, мс\n")
    print("| Сценарий | F style | C RecalcStyle | F/C | F layout | C Layout | F/C | F JS | C Script | F/C | F Σстадий | C Task | F/C |")
    print("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|")
    for tag in _order(summary):
        s = S[tag]
        f = s["ferrum"]["total_ms"]
        c = s["chrome"]["combined"]
        r = s.get("ratio_combined", {})
        print(
            f"| {_name(tag)} | {fmt(f['style_us'])} | {fmt(c['RecalcStyleDuration'])} | {fmt_ratio(r.get('style'))} | "
            f"{fmt(f['layout_us'])} | {fmt(c['LayoutDuration'])} | {fmt_ratio(r.get('layout'))} | "
            f"{fmt(f['js_us'])} | {fmt(c['ScriptDuration'])} | {fmt_ratio(r.get('script'))} | "
            f"{fmt(s['ferrum']['stages_sum_ms'])} | {fmt(c['TaskDuration'])} | {fmt_ratio(r.get('stages_vs_task'))} |"
        )
    print()


def table2(summary):
    S = summary["scenarios"]
    print("### Таблица 2. Chrome: фаза загрузки и окно 4 с после load (медиана, мс)\n")
    print("| Сценарий | C load style | C load layout | C load script | C load task | C post-load style | C post-load layout | C post-load script | C post-load task | F total style | F total layout | F total JS | F total paint |")
    print("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|")
    for tag in _order(summary):
        s = S[tag]
        c = s["chrome"]
        lp = c["load_phase"]
        wl = c["window_load"]
        f = s["ferrum"]["total_ms"]
        print(
            f"| {_name(tag)} | {fmt(lp['RecalcStyleDuration'])} | {fmt(lp['LayoutDuration'])} | {fmt(lp['ScriptDuration'])} | {fmt(lp['TaskDuration'])} | "
            f"{fmt(wl['RecalcStyleDuration'])} | {fmt(wl['LayoutDuration'])} | {fmt(wl['ScriptDuration'])} | {fmt(wl['TaskDuration'])} | "
            f"{fmt(f['style_us'])} | {fmt(f['layout_us'])} | {fmt(f['js_us'])} | {fmt(f['paint_us'])} |"
        )
    print()


def table3(summary):
    S = summary["scenarios"]
    print("### Таблица 3. Интенсивность: на обновление/кадр и длинные задачи, медиана\n")
    print("| Сценарий | F samples | F style/сэмпл | F layout/сэмпл | F Σ/сэмпл | F p50 | F p95 | F >50 (шт/инт.) | C rAF инт. | C style/пересчёт | C layout/пересчёт | C rAF p50 | C rAF p95 | C rAF >50 (шт/инт.) | C longtasks (шт/Σмс/max) | F probe long_tick (шт/Σмс/max) |")
    print("|---|---:|---:|---:|---:|---:|---:|---|---:|---:|---:|---:|---:|---|---|---|")
    for tag in _order(summary):
        s = S[tag]
        f = s["ferrum"]
        c = s["chrome"]
        ps = f["per_sample"]
        ft = f["telemetry"]
        pr = (f.get("probe_summary") or {}).get("long_ticks") or {}
        cr = c["raf"]
        cl = c["longtasks"]
        rc = c["per_recalc"]
        cmin, cmax = cl.get("count_min"), cl.get("count_max")
        if cmin is not None and cmin != cmax:
            lt_count = f"{fmt(cl.get('count'),0)} ({int(cmin)}–{int(cmax)})"
        else:
            lt_count = fmt(cl.get("count"), 0)
        print(
            f"| {_name(tag)} | {fmt(ps.get('samples'),0)} | {fmt(ps.get('style_per_sample'))} | {fmt(ps.get('layout_per_sample'))} | {fmt(ps.get('stages_per_sample'))} | "
            f"{fmt_ms(ft.get('p50_us'))} | {fmt_ms(ft.get('p95_us'))} | {fmt_over(ft.get('over_50ms'), ft.get('intervals'))} | "
            f"{fmt(cr.get('intervals'),0)} | {fmt(rc.get('style_per_recalc'))} | {fmt(rc.get('layout_per_layout'))} | "
            f"{fmt(cr.get('p50_ms'))} | {fmt(cr.get('p95_ms'))} | {fmt_over(cr.get('over_50ms'), cr.get('intervals'))} | "
            f"{lt_count} / {fmt(cl.get('total_ms'))} / {fmt(cl.get('max_ms'))} | "
            f"{fmt(pr.get('count'),0)} / {fmt(pr.get('total_ms'))} / {fmt(pr.get('max_ms'))} |"
        )
    print()


def table4(summary):
    S = summary["scenarios"]
    print("### Таблица 4. DOM, боксы, память, медиана\n")
    print("| Сценарий | F boxes (probe) | C elements | C Nodes | C LayoutObjects | F peak WS, МиБ | C JSHeapUsed, МиБ | C tree WS, МиБ (проц.) | C renderer WS, МиБ (проц.) |")
    print("|---|---:|---:|---:|---:|---:|---:|---:|---:|")
    for tag in _order(summary):
        s = S[tag]
        f = s["ferrum"]
        c = s["chrome"]
        ps = f.get("probe_summary") or {}
        print(
            f"| {_name(tag)} | {num(ps.get('elements'),0)} | {num(c.get('elements'),0)} | {fmt(c['combined'].get('Nodes'),0)} | "
            f"{fmt(c['combined'].get('LayoutObjects'),0)} | {fmt(f.get('peak_ws_mb'))} | {fmt(c.get('heap_mb'),2)} | "
            f"{fmt(c.get('tree_ws_mb'))} ({fmt(c.get('tree_processes'),0)}) | {fmt(c.get('renderer_ws_mb'))} ({fmt(c.get('renderer_count'),0)}) |"
        )
    print()


def table5(summary):
    S = summary["scenarios"]
    print("### Таблица 5. Загрузка (wall) и заголовки, медиана\n")
    print("| Сценарий | F ready, мс | F probe loadEventEnd, мс | C DCL, мс | C load, мс | C load-phase Task, мс | C title |")
    print("|---|---:|---:|---:|---:|---:|---|")
    for tag in _order(summary):
        s = S[tag]
        c = s["chrome"]
        f = s["ferrum"]
        nav = (f.get("probe_summary") or {}).get("navigation_ms") or {}
        le = nav.get("loadEventEnd")
        titles = "; ".join(c.get("titles", []))
        print(
            f"| {_name(tag)} | {fmt(f.get('ready_ms'))} | {fmt(le)} | {fmt(c.get('dcl_ms'))} | {fmt(c.get('load_ms'))} | "
            f"{fmt(c['load_phase'].get('TaskDuration'))} | {titles} |"
        )
    print()


def render_tables(summary):
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        table1(summary)
        table2(summary)
        table3(summary)
        table4(summary)
        table5(summary)
    return out.getvalue()


def load_summary(path):
    with open(path, encoding="utf-8") as f:
        return json.load(f)


def main(argv=None):
    ap = argparse.ArgumentParser(description="Render markdown tables from summary.json.")
    ap.add_argument("--summary", default=str(DEFAULT_SUMMARY), help="Path to summary.json")
    args = ap.parse_args(argv)
    summary = load_summary(args.summary)
    sys.stdout.write(render_tables(summary))
    return 0


if __name__ == "__main__":
    sys.exit(main())
