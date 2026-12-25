"""Summarize raw chrome/ferrum measurements into medians and ratios (stdlib only).

Reads <raw-dir>/chrome_<tag>.json and <raw-dir>/ferrum_<tag>.json, writes
<raw-dir>/../summary.json (or --out). Default raw dir:
<repo>/target/chrome-compare/raw.

Usage:
  python summarize.py [--raw-dir DIR] [--out FILE] [--tags TAG ...]
"""
import argparse
import json
import os
from pathlib import Path
import statistics
import sys

SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parents[1]
DEFAULT_RUN_DIR = REPO_ROOT / "target" / "chrome-compare"
DEFAULT_RAW_DIR = DEFAULT_RUN_DIR / "raw"

ALL_SCENARIOS = [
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
SCENARIOS = ALL_SCENARIOS
STAGE_KEYS = ("TaskDuration", "ScriptDuration", "LayoutDuration", "RecalcStyleDuration")
COUNT_KEYS = ("LayoutCount", "RecalcStyleCount")


def med(values):
    vals = [v for v in values if v is not None]
    return statistics.median(vals) if vals else None


def load_chrome(tag, raw_dir=None):
    path = Path(raw_dir or DEFAULT_RAW_DIR) / f"chrome_{tag}.json"
    with open(path, encoding="utf-8") as f:
        return json.load(f)


def load_ferrum(tag, raw_dir=None):
    path = Path(raw_dir or DEFAULT_RAW_DIR) / f"ferrum_{tag}.json"
    with open(path, encoding="utf-8") as f:
        return json.load(f)


def delta_ms(before, after, key):
    if not before or not after or key not in before or key not in after:
        return None
    return (after[key] - before[key]) * 1000.0


def delta_count(before, after, key):
    if not before or not after or key not in before or key not in after:
        return None
    return after[key] - before[key]


def summarize_chrome(d):
    runs = [r for r in d["runs"] if r.get("ok")]
    out = {"runs": len(runs), "titles": sorted({(r.get("page") or {}).get("title", "") for r in runs})}
    if not runs:
        return out
    out["load_ms"] = med([r.get("nav_to_load_ms") for r in runs])
    out["dcl_ms"] = med([r.get("nav_to_domcontentloaded_ms") for r in runs])
    out["window_ms"] = med([r.get("window_load_ms") for r in runs])
    out["load_ms_runs"] = [r.get("nav_to_load_ms") for r in runs]
    out["browsers"] = sorted({r.get("browser") or "" for r in runs if r.get("browser")})

    # Post-load 4 s window (s_load -> s_load4).
    wl = [r.get("window_load") or {} for r in runs]
    out["window_load"] = {
        k: med([w.get(k) for w in wl])
        for k in (
            "RecalcStyleDuration",
            "LayoutDuration",
            "ScriptDuration",
            "TaskDuration",
            "RecalcStyleCount",
            "LayoutCount",
            "Nodes",
            "LayoutObjects",
            "JSHeapUsedSize",
            "Documents",
            "Frames",
            "window_ms",
        )
    }
    # Load phase (s0 -> s_load) and full nav -> load+4s (s0 -> s_load4).
    lp, combined = [], []
    per_refresh = []
    busy = []
    for r in runs:
        s0 = r.get("metrics_before_nav") or {}
        sl = r.get("metrics_at_load") or {}
        s4 = r.get("metrics_load4") or {}
        lp.append({k: delta_ms(s0, sl, k) for k in STAGE_KEYS} | {k: delta_count(s0, sl, k) for k in COUNT_KEYS})
        row = {k: delta_ms(s0, s4, k) for k in STAGE_KEYS}
        row |= {k: delta_count(s0, s4, k) for k in COUNT_KEYS}
        row["Nodes"] = s4.get("Nodes")
        row["LayoutObjects"] = s4.get("LayoutObjects")
        row["JSHeapUsedSize"] = s4.get("JSHeapUsedSize")
        row["Documents"] = s4.get("Documents")
        row["Frames"] = s4.get("Frames")
        combined.append(row)
        w = r.get("window_load") or {}
        rc = w.get("RecalcStyleCount") or 0
        lc = w.get("LayoutCount") or 0
        per_refresh.append(
            {
                "style_per_recalc": (w.get("RecalcStyleDuration", 0.0) / rc) if rc > 0 else None,
                "layout_per_layout": (w.get("LayoutDuration", 0.0) / lc) if lc > 0 else 0.0,
                "recalc_count": rc,
                "layout_count": lc,
            }
        )
        wm = w.get("window_ms") or r.get("window_load_ms")
        if wm:
            busy.append(w.get("TaskDuration", 0.0) / wm * 100.0)
    out["load_phase"] = {k: med([p.get(k) for p in lp]) for k in list(STAGE_KEYS) + list(COUNT_KEYS)}
    out["combined"] = {
        k: med([c.get(k) for c in combined])
        for k in list(STAGE_KEYS)
        + list(COUNT_KEYS)
        + ["Nodes", "LayoutObjects", "JSHeapUsedSize", "Documents", "Frames"]
    }
    out["per_recalc"] = {k: med([p.get(k) for p in per_refresh]) for k in per_refresh[0]}
    out["task_busy_pct"] = med(busy)

    pages = [r.get("page") or {} for r in runs]
    out["elements"] = med([p.get("elements") for p in pages])
    out["images"] = med([p.get("images") for p in pages])
    raf = [((p.get("raf") or {}).get("first4s") or {}) for p in pages]
    out["raf"] = {
        k: med([x.get(k) for x in raf])
        for k in ("intervals", "p50_ms", "p95_ms", "p99_ms", "max_ms", "over_50ms")
    }
    lt = [p.get("longtasks") or {} for p in pages]
    counts = [x.get("count", 0) or 0 for x in lt]
    out["longtasks"] = {
        "count": med(counts),
        "count_min": min(counts),
        "count_max": max(counts),
        "total_ms": med([x.get("total_ms", 0) or 0 for x in lt]),
        "max_ms": max([x.get("max_ms") or 0 for x in lt]),
        "over_50ms": med([x.get("over_50ms", 0) or 0 for x in lt]),
    }
    out["heap_mb"] = med([
        (r.get("window_load") or {}).get("JSHeapUsedSize", 0) / 1048576.0 for r in runs
    ])
    out["tree_ws_mb"] = med([
        (r.get("process_tree") or {}).get("working_set", 0) / 1048576.0 for r in runs
    ])
    out["tree_processes"] = med([(r.get("process_tree") or {}).get("processes") for r in runs])
    out["renderer_ws_mb"] = med([
        (r.get("renderer_memory") or {}).get("working_set", 0) / 1048576.0 for r in runs
    ])
    out["renderer_count"] = med([(r.get("renderer_memory") or {}).get("count") for r in runs])
    out["run_values"] = {
        "load_ms": [r.get("nav_to_load_ms") for r in runs],
        "task_ms": [(r.get("window_load") or {}).get("TaskDuration") for r in runs],
        "recalc_ms": [(r.get("window_load") or {}).get("RecalcStyleDuration") for r in runs],
        "layout_ms": [(r.get("window_load") or {}).get("LayoutDuration") for r in runs],
        "script_ms": [(r.get("window_load") or {}).get("ScriptDuration") for r in runs],
    }
    return out


def summarize_ferrum(d):
    runs = [r for r in d["runs"] if r.get("startup")]
    out = {"runs": len(runs), "probe": d.get("probe")}
    if not runs:
        return out

    def tot(run, key):
        return run["startup"]["total"][key] / 1000.0

    out["total_ms"] = {
        "js_us": med([tot(r, "js_us") for r in runs]),
        "style_us": med([tot(r, "style_us") for r in runs]),
        "layout_us": med([tot(r, "layout_us") for r in runs]),
        "paint_us": med([tot(r, "paint_us") for r in runs]),
        "elapsed": med([r["startup"]["total"]["elapsed_us"] / 1000.0 for r in runs]),
    }
    out["stages_sum_ms"] = med([
        tot(r, "js_us") + tot(r, "style_us") + tot(r, "layout_us") + tot(r, "paint_us")
        for r in runs
    ])
    per_sample = []
    for r in runs:
        tel = r["startup"]["telemetry"]
        n = tel.get("samples") or 0
        per_sample.append(
            {
                "samples": n,
                "intervals": tel.get("intervals"),
                "style_per_sample": (tot(r, "style_us") / n) if n else None,
                "layout_per_sample": (tot(r, "layout_us") / n) if n else None,
                "js_per_sample": (tot(r, "js_us") / n) if n else None,
                "stages_per_sample": ((tot(r, "style_us") + tot(r, "layout_us") + tot(r, "js_us") + tot(r, "paint_us")) / n) if n else None,
                "over50_ratio": (tel.get("over_50ms") / tel.get("intervals")) if tel.get("intervals") else None,
                "busy_pct": (
                    (tot(r, "style_us") + tot(r, "layout_us") + tot(r, "js_us") + tot(r, "paint_us"))
                    / r["startup"]["total"]["elapsed_us"]
                    * 100.0
                ),
            }
        )
    out["per_sample"] = {k: med([p.get(k) for p in per_sample]) for k in per_sample[0]}
    tel = [r["startup"]["telemetry"] for r in runs]
    out["telemetry"] = {
        k: med([t.get(k) for t in tel])
        for k in ("samples", "intervals", "p50_us", "p95_us", "p99_us", "max_us", "over_50ms", "tail_us")
    }
    ready = [r["startup"].get("ready") for r in runs]
    out["ready_ms"] = med([(rd["elapsed_us"] / 1000.0) if rd else None for rd in ready])
    out["peak_ws_mb"] = med([r["peak_working_set"] / 1048576.0 for r in runs])
    probe = d.get("probe") or {}
    out["probe_summary"] = {
        "elements": (probe.get("document") or {}).get("elements"),
        "images": (probe.get("document") or {}).get("images"),
        "errors": (probe.get("document") or {}).get("errors"),
        "title": (probe.get("document") or {}).get("title"),
        "paints": probe.get("paints"),
        "tick_ms": probe.get("tick_ms"),
        "paint_ms": probe.get("paint_ms"),
        "longest_tick_ms": probe.get("longest_tick_ms"),
        "longest_paint_ms": probe.get("longest_paint_ms"),
        "first_layout_ms": probe.get("first_layout_ms"),
        "first_idle_ms": probe.get("first_idle_ms"),
        "long_ticks": probe.get("long_tick_stats"),
        "network_line": probe.get("network_line"),
        "navigation_ms": probe.get("navigation_ms"),
    }
    out["run_values"] = {
        "style_ms": [tot(r, "style_us") for r in runs],
        "layout_ms": [tot(r, "layout_us") for r in runs],
        "js_ms": [tot(r, "js_us") for r in runs],
        "paint_ms": [tot(r, "paint_us") for r in runs],
        "p50_ms": [r["startup"]["telemetry"]["p50_us"] / 1000.0 for r in runs],
        "p95_ms": [r["startup"]["telemetry"]["p95_us"] / 1000.0 for r in runs],
        "over_50ms": [r["startup"]["telemetry"]["over_50ms"] for r in runs],
    }
    return out


def ratio(a, b):
    if a is None or b is None or b == 0:
        return None
    return round(a / b, 2)


def discover_tags(raw_dir):
    raw_dir = Path(raw_dir)
    found = set()
    for chrome_path in raw_dir.glob("chrome_*.json"):
        tag = chrome_path.name[len("chrome_"):-len(".json")]
        if (raw_dir / f"ferrum_{tag}.json").is_file():
            found.add(tag)
    ordered = [tag for tag in ALL_SCENARIOS if tag in found]
    ordered.extend(sorted(found - set(ordered)))
    return ordered


def build_summary(tags=None, raw_dir=None):
    raw_dir = Path(raw_dir or DEFAULT_RAW_DIR)
    wanted = list(tags) if tags else discover_tags(raw_dir)
    summary = {"scenarios": {}}
    for tag in wanted:
        chrome_path = raw_dir / f"chrome_{tag}.json"
        ferrum_path = raw_dir / f"ferrum_{tag}.json"
        if not chrome_path.is_file() or not ferrum_path.is_file():
            continue
        c = summarize_chrome(load_chrome(tag, raw_dir))
        f = summarize_ferrum(load_ferrum(tag, raw_dir))
        s = {"chrome": c, "ferrum": f}
        if c.get("combined") and f.get("total_ms"):
            s["ratio_combined"] = {
                "style": ratio(f["total_ms"]["style_us"], c["combined"]["RecalcStyleDuration"]),
                "layout": ratio(f["total_ms"]["layout_us"], c["combined"]["LayoutDuration"]),
                "script": ratio(f["total_ms"]["js_us"], c["combined"]["ScriptDuration"]),
                "stages_vs_task": ratio(f["stages_sum_ms"], c["combined"]["TaskDuration"]),
            }
        if c.get("window_load") and f.get("total_ms"):
            s["ratio_window"] = {
                "style": ratio(f["total_ms"]["style_us"], c["window_load"]["RecalcStyleDuration"]),
                "layout": ratio(f["total_ms"]["layout_us"], c["window_load"]["LayoutDuration"]),
                "script": ratio(f["total_ms"]["js_us"], c["window_load"]["ScriptDuration"]),
            }
        summary["scenarios"][tag] = s
    return summary


def main(argv=None):
    ap = argparse.ArgumentParser(description="Summarize raw Chrome/Ferrum measurements into medians and ratios.")
    ap.add_argument("--raw-dir", default=str(DEFAULT_RAW_DIR))
    ap.add_argument("--out", default=None, help="Summary JSON path (default: <raw-dir>/../summary.json)")
    ap.add_argument("--tags", nargs="*", default=None)
    args = ap.parse_args(argv)
    raw_dir = Path(args.raw_dir)
    out_path = Path(args.out) if args.out else raw_dir.parent / "summary.json"
    summary = build_summary(args.tags, raw_dir)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    with open(out_path, "w", encoding="utf-8") as fp:
        json.dump(summary, fp, ensure_ascii=False, indent=1)
    print(json.dumps(summary, ensure_ascii=False, indent=1))
    return 0


if __name__ == "__main__":
    sys.exit(main())
