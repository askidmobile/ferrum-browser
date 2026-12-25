"""Run Chrome vs Ferrum CDP page measurements for a fixture group (stdlib only).

Protocol and interpretation rules are in tools/chrome_compare/README.md:
  * idle machine: Win32_Processor LoadPercentage <= 20%;
  * reference Chrome 159.0.8154.113, headless=new via raw CDP;
  * >= 3 runs/rounds per scenario, medians; raw JSON is kept;
  * Chrome and Ferrum measure the same local fixture HTML from a temporary
    local HTTP server; p95/rAF tails are compared only in matching mode.

Usage:
  python tools/chrome_compare/run.py --group pages --browser "<chrome.exe>" --rounds 3
  python tools/chrome_compare/run.py --group heavy --browser "<chrome.exe>" --rounds 3
  python tools/chrome_compare/run.py --list

Outputs (default target/chrome-compare/):
  raw/chrome_<tag>.json, raw/ferrum_<tag>.json,
  summary.json, tables.md, report.md, meta.json, profiles/
"""
import argparse
from dataclasses import dataclass
import datetime
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import threading
import time

SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parents[1]
FIXTURES_ROOT = REPO_ROOT / "tools" / "perf_fixtures"
DEFAULT_OUT = REPO_ROOT / "target" / "chrome-compare"
EXPECTED_CHROME = "159.0.8154.113"
CHROME_WIDTH = 1308
CHROME_HEIGHT = 748

sys.path.insert(0, str(SCRIPT_DIR))
import make_tables  # noqa: E402
import serve_compare  # noqa: E402
import summarize  # noqa: E402


@dataclass(frozen=True)
class Scenario:
    tag: str
    path: str
    probe_seconds: int = 5


GROUPS = {
    "pages": [
        Scenario("google_fixture_dark", "/fixtures/google/legacy_dark.html", 5),
        Scenario("google_fixture_light", "/fixtures/google/legacy_light.html", 5),
        Scenario("wikipedia_article", "/fixtures/wikipedia/article.html", 6),
        Scenario("wikipedia_main", "/fixtures/wikipedia/main.html", 6),
    ],
    "heavy": [
        Scenario("heavy_raf_read_28k", "/fixtures/heavy/raf_read_28k.html", 5),
        Scenario("heavy_transition_color", "/fixtures/heavy/transition_color.html", 5),
        Scenario("heavy_raf_mutate", "/fixtures/heavy/raf_mutate.html", 5),
        Scenario("heavy_raf_read_anim", "/fixtures/heavy/raf_read_anim.html", 5),
        Scenario("heavy_raf_read_leaf", "/fixtures/heavy/raf_read_leaf.html", 5),
    ],
}


def default_browser():
    env = os.environ.get("CHROME_PATH")
    if env and os.path.isfile(env):
        return env
    candidates = [
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files\Chromium\Application\chrome.exe",
    ]
    for candidate in candidates:
        if os.path.isfile(candidate):
            return candidate
    for name in ("google-chrome", "google-chrome-stable", "chromium", "chromium-browser", "chrome"):
        found = shutil.which(name)
        if found:
            return found
    return None


def resolve_browser(path):
    candidate = path or default_browser()
    if candidate:
        found = shutil.which(candidate) or candidate
        if os.path.isfile(found):
            return str(Path(found).resolve())
    raise SystemExit(
        "Chrome/Chromium executable not found; pass --browser PATH or set CHROME_PATH"
    )


def example_path(repo, name):
    suffix = ".exe" if os.name == "nt" else ""
    return Path(repo) / "target" / "release" / "examples" / (name + suffix)


def resolve_ferrum_binaries(repo):
    repo = Path(repo)
    if not repo.is_dir():
        raise SystemExit(f"Ferrum checkout not found: {repo}")
    startup = example_path(repo, "startup_metrics")
    probe = example_path(repo, "page_probe")
    missing = [p for p in (startup, probe) if not p.is_file()]
    if missing:
        raise SystemExit(
            "Ferrum measurement binaries not found: "
            + ", ".join(str(p) for p in missing)
            + ". Build them with `cargo build --release --locked --example startup_metrics --example page_probe`"
            + " or pass --repo PATH of the checkout where they were built."
        )
    return str(startup), str(probe)


def host_load_percent():
    """Return Win32_Processor LoadPercentage (Windows), getloadavg fallback, or None."""
    if os.name == "nt":
        try:
            cmd = [
                "powershell.exe",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "(Get-CimInstance Win32_Processor | Measure-Object -Property LoadPercentage -Average).Average",
            ]
            res = subprocess.run(cmd, capture_output=True, text=True, timeout=25)
            if res.returncode == 0:
                lines = [ln.strip() for ln in res.stdout.splitlines() if ln.strip()]
                if lines:
                    return round(float(lines[-1].replace(",", ".")), 1)
        except Exception:
            pass
    try:
        load = os.getloadavg()[0] / max(1, os.cpu_count() or 1) * 100.0
        return round(load, 1)
    except (AttributeError, OSError):
        return None


def verify_manifest(root):
    manifest = Path(root) / "manifest.sha256"
    if not manifest.is_file():
        return [f"manifest not found: {manifest}"]
    problems = []
    for raw_line in manifest.read_text(encoding="utf-8").splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split(None, 1)
        if len(parts) != 2:
            problems.append(f"bad manifest line: {raw_line!r}")
            continue
        expected, rel = parts[0].lower(), parts[1].lstrip("*").strip()
        if rel.startswith("./"):
            rel = rel[2:]
        target = (Path(root) / rel).resolve()
        try:
            target.relative_to(Path(root).resolve())
        except ValueError:
            problems.append(f"path escapes fixtures root: {rel}")
            continue
        if not target.is_file():
            problems.append(f"missing fixture: {rel}")
            continue
        actual = hashlib.sha256(target.read_bytes()).hexdigest().lower()
        if actual != expected:
            problems.append(f"sha256 mismatch: {rel} (manifest {expected}, actual {actual})")
    return problems


def run_cmd(cmd):
    print("+ " + subprocess.list2cmdline([str(c) for c in cmd]), flush=True)
    return subprocess.run(cmd).returncode


def collect_chrome_versions(raw_dir, scenarios):
    versions = set()
    for scenario in scenarios:
        path = Path(raw_dir) / f"chrome_{scenario.tag}.json"
        if not path.is_file():
            continue
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
        except Exception:
            continue
        for run in data.get("runs", []):
            version = run.get("browser")
            if version:
                versions.add(version)
    return sorted(versions)


def validate_chrome_raw(path, rounds):
    try:
        data = json.loads(Path(path).read_text(encoding="utf-8"))
    except Exception as exc:
        return f"cannot read {path}: {exc}"
    runs = data.get("runs", [])
    if len(runs) != rounds:
        return f"{path}: expected {rounds} runs, got {len(runs)}"
    problems = []
    for run in runs:
        label = f"run {run.get('run')}"
        if not run.get("ok"):
            problems.append(f"{label}: {run.get('error', 'not ok')}")
        elif not run.get("load_event"):
            problems.append(f"{label}: loadEventFired timeout")
    return "; ".join(problems) if problems else None


def validate_ferrum_raw(path, rounds, need_probe=True):
    try:
        data = json.loads(Path(path).read_text(encoding="utf-8"))
    except Exception as exc:
        return f"cannot read {path}: {exc}"
    runs = data.get("runs", [])
    if len(runs) != rounds:
        return f"{path}: expected {rounds} runs, got {len(runs)}"
    problems = []
    for run in runs:
        label = f"run {run.get('run')}"
        if not run.get("startup"):
            problems.append(f"{label}: no startup JSON (exit={run.get('exit_code')})")
        elif run.get("exit_code") != 0:
            problems.append(f"{label}: exit_code={run.get('exit_code')}")
    if need_probe:
        probe = data.get("probe")
        if not probe:
            problems.append("probe result missing")
        elif probe.get("exit_code") != 0:
            problems.append(f"probe exit_code={probe.get('exit_code')}")
    return "; ".join(problems) if problems else None


def build_report(meta, summary, tables):
    lines = [
        f"# Chrome vs Ferrum: группа `{meta['group']}`",
        "",
        f"- Дата: {meta['timestamp']}",
        f"- Chrome: {', '.join(meta['chrome_versions']) or '—'} (протокол: {EXPECTED_CHROME})",
        f"- Load (Win32_Processor.LoadPercentage): старт {meta['load_start']}, конец {meta['load_end']}; порог ≤{meta['max_load']}%"
        + (" (--allow-high-load)" if meta.get("allow_high_load") else ""),
        f"- Прогонов на сценарий: {meta['rounds']}; медианы; окно Ferrum {meta['duration_ms']} мс, Chrome `s_load4 - s0` (загрузка + 4 с после load)",
        f"- Chrome viewport: {CHROME_WIDTH}x{CHROME_HEIGHT}, DPR 1, `--headless=new`; Ferrum окно 1320x860, страница 1308x748",
        f"- Браузер: `{meta['browser']}`",
        f"- Ferrum checkout: `{meta['repo']}`",
        "",
        "## Сценарии",
        "",
        "| tag | fixture URL | probe, с |",
        "|---|---|---:|",
    ]
    for scenario in meta["scenarios"]:
        lines.append(f"| {scenario['tag']} | `{scenario['url_path']}` | {scenario['probe_seconds']} |")
    lines.extend(["", tables.rstrip(), "", "## Примечания", ""])
    lines.extend(
        [
            "- Ferrum суммирует собственные стадии (`style_us`/`layout_us`/`js_us`/`paint_us`); Chrome — `Performance.getMetrics` (`RecalcStyleDuration`/`LayoutDuration`/`ScriptDuration`/`TaskDuration`). Сравниваются стадия со стадией, `Σ стадий` с `TaskDuration` — как порядок величины.",
            "- Chrome-окно `window_load` — 4 с после load; суммарная таблица 1 включает фазу загрузки (`s_load4 - s0`) и сопоставима с 4-секундным окном Ferrum от начала навигации.",
            "- rAF в headless Chrome на этом хосте тикает с шагом ~31 мс (≈32 Гц); p50/p95 rAF сравнимы только в одинаковом режиме и не являются абсолютной частотой кадров. В разных режимах использовать `TaskDuration`/longtask.",
            "- Память Chrome (дерево процессов и сумма renderer) и пик рабочего набора одного процесса Ferrum напрямую несопоставимы.",
            "- Google сравнивается только на локальных legacy-фикстурах (живой Google отдаёт Ferrum другой контент из-за честного UA).",
            "- Wikipedia-фикстуры — закреплённые HTML-снимки (`<base href=\"https://ru.wikipedia.org/\">`); CSS/JS/изображения загружаются с live-хоста, поэтому нужна сеть. HTML одинаков для обоих браузеров.",
            "- Сырые JSON: `raw/chrome_<tag>.json`, `raw/ferrum_<tag>.json`; `summary.json` и таблицы пересчитываются `verify_numbers.py`.",
        ]
    )
    return "\n".join(lines) + "\n"


def main(argv=None):
    ap = argparse.ArgumentParser(
        description="Run Chrome vs Ferrum CDP page measurements for tracked perf fixtures.",
        epilog="See tools/chrome_compare/README.md for the measurement protocol.",
    )
    ap.add_argument("--group", choices=("pages", "heavy"), help="Fixture group to measure")
    ap.add_argument("--browser", default=None, help="Path to chrome.exe/Chromium (default: CHROME_PATH or auto-detect)")
    ap.add_argument("--rounds", type=int, default=3, help="Runs per scenario (default: 3)")
    ap.add_argument("--out", default=str(DEFAULT_OUT), help="Output directory (default: target/chrome-compare)")
    ap.add_argument("--repo", default=str(REPO_ROOT), help="Checkout with built release examples for Ferrum")
    ap.add_argument("--max-load", type=float, default=20.0, help="Maximum host LoadPercentage (default: 20)")
    ap.add_argument("--allow-high-load", action="store_true", help="Proceed even if host load exceeds --max-load (recorded in report)")
    ap.add_argument("--duration-ms", type=int, default=4000, help="Ferrum measurement window (default: 4000)")
    ap.add_argument("--chrome-load-timeout", type=float, default=40.0, help="CDP load timeout for Chrome (default: 40 s)")
    ap.add_argument("--keep-profiles", action="store_true", help="Keep temporary Chrome profiles")
    ap.add_argument("--skip-manifest-check", action="store_true", help="Skip tools/perf_fixtures/manifest.sha256 verification")
    ap.add_argument("--list", action="store_true", help="List fixture groups and exit")
    args = ap.parse_args(argv)

    if args.list:
        for group, scenarios in GROUPS.items():
            print(f"{group}:")
            for scenario in scenarios:
                print(f"  {scenario.tag:24s} {scenario.path}")
        return 0
    if not args.group:
        ap.error("--group is required (pages or heavy)")
    if args.rounds < 1:
        ap.error("--rounds must be >= 1")

    if not args.skip_manifest_check:
        problems = verify_manifest(FIXTURES_ROOT)
        if problems:
            print("Fixture manifest check FAILED:", file=sys.stderr)
            for problem in problems:
                print(f"  - {problem}", file=sys.stderr)
            return 2
        print(f"Fixtures manifest OK ({FIXTURES_ROOT})")

    browser = resolve_browser(args.browser)
    startup_exe, probe_exe = resolve_ferrum_binaries(args.repo)
    print(f"Chrome: {browser}")
    print(f"Ferrum: {startup_exe}, {probe_exe}")

    load_start = host_load_percent()
    print(f"Host load at start: {load_start}")
    if load_start is not None and load_start > args.max_load and not args.allow_high_load:
        print(
            f"Host load {load_start}% exceeds protocol threshold {args.max_load}%; "
            "wait for an idle machine or pass --allow-high-load for a diagnostic run.",
            file=sys.stderr,
        )
        return 2

    out_dir = Path(args.out).resolve()
    raw_dir = out_dir / "raw"
    profiles_dir = out_dir / "profiles"
    raw_dir.mkdir(parents=True, exist_ok=True)
    profiles_dir.mkdir(parents=True, exist_ok=True)

    scenarios = GROUPS[args.group]
    server, port = serve_compare.make_server(FIXTURES_ROOT, port=0)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    base_url = f"http://127.0.0.1:{port}"
    print(f"Fixtures server: {base_url} -> {FIXTURES_ROOT}")
    meta = {
        "group": args.group,
        "timestamp": datetime.datetime.now().astimezone().isoformat(timespec="seconds"),
        "chrome_versions": [],
        "expected_chrome": EXPECTED_CHROME,
        "load_start": load_start,
        "load_end": None,
        "load_samples": [],
        "max_load": args.max_load,
        "allow_high_load": args.allow_high_load,
        "rounds": args.rounds,
        "duration_ms": args.duration_ms,
        "width": CHROME_WIDTH,
        "height": CHROME_HEIGHT,
        "browser": browser,
        "repo": str(Path(args.repo).resolve()),
        "ferrum_binaries": {"startup_metrics": startup_exe, "page_probe": probe_exe},
        "scenarios": [],
    }
    had_error = False
    try:
        for scenario in scenarios:
            load_now = host_load_percent()
            meta["load_samples"].append({"tag": scenario.tag, "load": load_now})
            if load_now is not None and load_now > args.max_load and not args.allow_high_load:
                print(
                    f"Host load {load_now}% before {scenario.tag} exceeds {args.max_load}%; "
                    "aborting (use --allow-high-load for diagnostics).",
                    file=sys.stderr,
                )
                had_error = True
                break
            url = base_url + scenario.path
            chrome_out = raw_dir / f"chrome_{scenario.tag}.json"
            ferrum_out = raw_dir / f"ferrum_{scenario.tag}.json"
            meta["scenarios"].append(
                {"tag": scenario.tag, "url_path": scenario.path, "probe_seconds": scenario.probe_seconds}
            )
            print(f"\n=== {scenario.tag}: {url}", flush=True)
            chrome_cmd = [
                sys.executable, "-X", "utf8", str(SCRIPT_DIR / "chrome_measure.py"),
                "--url", url, "--tag", scenario.tag, "--out", str(chrome_out),
                "--runs", str(args.rounds), "--browser", browser,
                "--load-timeout", str(args.chrome_load_timeout),
                "--work-dir", str(profiles_dir),
            ]
            if args.keep_profiles:
                chrome_cmd.append("--keep-profiles")
            if run_cmd(chrome_cmd) != 0:
                had_error = True
                break
            chrome_problem = validate_chrome_raw(chrome_out, args.rounds)
            if chrome_problem:
                print(f"Chrome measurement invalid: {chrome_problem}", file=sys.stderr)
                had_error = True
                break
            ferrum_cmd = [
                sys.executable, "-X", "utf8", str(SCRIPT_DIR / "ferrum_measure.py"),
                "--url", url, "--tag", scenario.tag, "--out", str(ferrum_out),
                "--runs", str(args.rounds), "--repo", str(Path(args.repo).resolve()),
                "--startup", startup_exe, "--probe", probe_exe,
                "--duration-ms", str(args.duration_ms),
                "--probe-seconds", str(scenario.probe_seconds),
            ]
            if run_cmd(ferrum_cmd) != 0:
                had_error = True
                break
            ferrum_problem = validate_ferrum_raw(ferrum_out, args.rounds)
            if ferrum_problem:
                print(f"Ferrum measurement invalid: {ferrum_problem}", file=sys.stderr)
                had_error = True
                break
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=2)

    meta["load_end"] = host_load_percent()
    meta["chrome_versions"] = collect_chrome_versions(raw_dir, scenarios)
    meta["finished"] = datetime.datetime.now().astimezone().isoformat(timespec="seconds")
    meta["error"] = had_error

    if had_error:
        meta_path = out_dir / "meta.json"
        meta_path.write_text(json.dumps(meta, ensure_ascii=False, indent=1), encoding="utf-8")
        print("Measurement failed; partial raw files kept in", raw_dir, file=sys.stderr)
        return 1

    expected_actual = [v for v in meta["chrome_versions"] if v.endswith(EXPECTED_CHROME)]
    if not expected_actual:
        print(
            f"WARNING: measured Chrome version {meta['chrome_versions']} differs from protocol {EXPECTED_CHROME}",
            file=sys.stderr,
        )
    if meta["load_end"] is not None and meta["load_end"] > args.max_load:
        print(
            f"WARNING: host load at end {meta['load_end']}% exceeds {args.max_load}%",
            file=sys.stderr,
        )

    summary = summarize.build_summary(raw_dir=raw_dir)
    if not summary["scenarios"]:
        print("No scenarios summarized; check raw JSON files.", file=sys.stderr)
        return 1
    summary_path = out_dir / "summary.json"
    summary_path.write_text(json.dumps(summary, ensure_ascii=False, indent=1), encoding="utf-8")
    tables = make_tables.render_tables(summary)
    (out_dir / "tables.md").write_text(tables, encoding="utf-8")
    report = build_report(meta, summary, tables)
    report_path = out_dir / "report.md"
    report_path.write_text(report, encoding="utf-8")
    meta["summary"] = str(summary_path)
    meta["report"] = str(report_path)
    meta["raw_dir"] = str(raw_dir)
    (out_dir / "meta.json").write_text(json.dumps(meta, ensure_ascii=False, indent=1), encoding="utf-8")
    print(f"\nWrote {summary_path}, {out_dir / 'tables.md'}, {report_path}, {out_dir / 'meta.json'}")

    verify_cmd = [
        sys.executable, "-X", "utf8", str(SCRIPT_DIR / "verify_numbers.py"),
        str(report_path), "--raw-dir", str(raw_dir), "--summary", str(summary_path),
    ]
    if run_cmd(verify_cmd) != 0:
        print("verify_numbers.py FAILED", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
