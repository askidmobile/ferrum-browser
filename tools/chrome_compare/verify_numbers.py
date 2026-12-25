"""Verify report numbers against raw JSON: recompute -> summary.json -> markdown tables.

Usage:
  python verify_numbers.py [REPORT.md] [--raw-dir DIR] [--summary FILE]

Exit code 0 only if summary matches raw, ratios are consistent, and (when a
report is given) every data row of tables 1-5 in the report matches the
recomputed tables.
"""
import argparse
import json
from pathlib import Path
import re
import sys

SCRIPT_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPT_DIR))
import summarize  # noqa: E402
import make_tables  # noqa: E402


def data_lines(block):
    return [
        ln.rstrip()
        for ln in block.splitlines()
        if ln.startswith("|") and not re.match(r"^\|[-: |]+\|?$", ln)
    ]


def verify(raw_dir, summary_path, report_path=None):
    fresh = summarize.build_summary(raw_dir=raw_dir)
    if not fresh.get("scenarios"):
        print(f"FAIL: no chrome/ferrum raw pairs found in {raw_dir}")
        return 1
    with open(summary_path, encoding="utf-8") as f:
        stored = json.load(f)
    if json.dumps(fresh, sort_keys=True) != json.dumps(stored, sort_keys=True):
        print("FAIL: summary.json differs from recomputed raw data")
        return 1
    print("OK: summary.json matches recomputed raw data")

    bad = []
    for tag, s in fresh["scenarios"].items():
        c = s.get("chrome") or {}
        f = s.get("ferrum") or {}
        if not c.get("window_load") or not c.get("combined") or not f.get("total_ms"):
            continue
        cw = c["window_load"]
        cc = c["combined"]
        ft = f["total_ms"]
        checks = {
            "ratio_combined": {
                "style": summarize.ratio(ft["style_us"], cc["RecalcStyleDuration"]),
                "layout": summarize.ratio(ft["layout_us"], cc["LayoutDuration"]),
                "script": summarize.ratio(ft["js_us"], cc["ScriptDuration"]),
                "stages_vs_task": summarize.ratio(f.get("stages_sum_ms"), cc["TaskDuration"]),
            },
            "ratio_window": {
                "style": summarize.ratio(ft["style_us"], cw["RecalcStyleDuration"]),
                "layout": summarize.ratio(ft["layout_us"], cw["LayoutDuration"]),
                "script": summarize.ratio(ft["js_us"], cw["ScriptDuration"]),
            },
        }
        for group, values in checks.items():
            for k, v in values.items():
                if s.get(group, {}).get(k) != v:
                    bad.append((tag, group, k, v, s.get(group, {}).get(k)))
    if bad:
        print("FAIL: ratio mismatch", bad)
        return 1
    print("OK: ratios recomputed consistently")

    if report_path is None:
        default_report = Path(summary_path).parent / "report.md"
        if default_report.is_file():
            report_path = default_report
        else:
            print("OK: no report file given; skipped markdown table check")
            return 0
    with open(report_path, encoding="utf-8") as f:
        report = f.read()
    blocks = make_tables.render_tables(fresh).split("\n\n")
    all_ok = True
    table_no = 0
    for block in blocks:
        expected = data_lines(block)
        if len(expected) <= 1:
            continue
        table_no += 1
        missing = [ln for ln in expected if ln not in report]
        if missing:
            all_ok = False
            print(f"FAIL: table {table_no}: missing/changed rows:")
            for ln in missing:
                print("  ", ln)
        else:
            print(f"OK: table {table_no} matches recomputed values ({len(expected)-1} rows)")
    return 0 if all_ok else 1


def main(argv=None):
    ap = argparse.ArgumentParser(description="Verify report numbers against raw JSON.")
    ap.add_argument("report", nargs="?", default=None, help="Report markdown file (default: <summary-dir>/report.md if present)")
    ap.add_argument("--raw-dir", default=str(summarize.DEFAULT_RAW_DIR))
    ap.add_argument("--summary", default=None, help="Summary JSON path (default: <raw-dir>/../summary.json)")
    args = ap.parse_args(argv)
    raw_dir = Path(args.raw_dir)
    summary_path = Path(args.summary) if args.summary else raw_dir.parent / "summary.json"
    return verify(raw_dir, summary_path, args.report)


if __name__ == "__main__":
    sys.exit(main())
