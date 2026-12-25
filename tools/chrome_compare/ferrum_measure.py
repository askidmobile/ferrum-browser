"""Measure Ferrum: startup_metrics (4 s) + page_probe (ticks/title/network) + peak WS.

Usage:
  python ferrum_measure.py --url URL --tag TAG --out FILE [--runs N] [--repo PATH]

By default the measurement binaries are expected in <repo>/target/release/examples/
of this checkout. Use --repo to point at the checkout where they were built.
"""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time

SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parents[1]

sys.path.insert(0, str(SCRIPT_DIR))
import win_mem  # noqa: E402


def binary_suffix():
    return ".exe" if os.name == "nt" else ""


def default_example(repo, name):
    return Path(repo) / "target" / "release" / "examples" / (name + binary_suffix())


def resolve_example(explicit, repo, name):
    path = Path(explicit) if explicit else default_example(repo, name)
    if not path.is_file():
        raise SystemExit(
            f"Ferrum measurement binary not found: {path}. "
            f"Build with `cargo build --release --locked --example {name}` or pass --repo/--{name}."
        )
    return str(path)


def run_startup(startup_exe, repo, url, run, width, height, duration_ms, dark):
    args = [
        startup_exe,
        url,
        "--runs",
        "1",
        "--width",
        str(width),
        "--height",
        str(height),
        "--duration-ms",
        str(duration_ms),
    ]
    if dark:
        args.append("--dark")
    out_file = tempfile.TemporaryFile(mode="w+", encoding="utf-8", errors="replace")
    err_file = tempfile.TemporaryFile(mode="w+", encoding="utf-8", errors="replace")
    proc = subprocess.Popen(args, cwd=str(repo), stdout=out_file, stderr=err_file, text=True)
    peak_ws = 0
    peak_private = 0
    last_mem = None
    deadline = time.monotonic() + duration_ms / 1000.0 + 30.0
    while proc.poll() is None:
        mem = win_mem.process_mem(proc.pid)
        if mem:
            last_mem = mem
            peak_ws = max(peak_ws, mem["peak_working_set"], mem["working_set"])
            peak_private = max(peak_private, mem["peak_private"], mem["private"])
        if time.monotonic() > deadline:
            proc.kill()
            break
        time.sleep(0.05)
    proc.wait(timeout=10)
    out_file.seek(0)
    err_file.seek(0)
    out = out_file.read()
    err = err_file.read()
    out_file.close()
    err_file.close()
    if last_mem is None:
        last_mem = win_mem.process_mem(proc.pid)
    parsed = None
    for line in out.splitlines():
        line = line.strip()
        if line.startswith("{"):
            try:
                rec = json.loads(line)
                if rec.get("run") == 1:
                    parsed = rec
            except Exception:
                pass
    return {
        "run": run,
        "exit_code": proc.returncode,
        "stderr": err[-500:] if err else "",
        "startup": parsed,
        "peak_working_set": peak_ws,
        "peak_private": peak_private,
        "last_mem": last_mem,
    }


def run_probe(probe_exe, repo, url, seconds, width, height, dark):
    env = os.environ.copy()
    env["FERRUM_PROBE_NETWORK"] = "1"
    if dark:
        env["FERRUM_PROBE_THEME"] = "dark"
    args = [probe_exe, url, str(seconds), "1", str(width), str(height)]
    out_file = tempfile.TemporaryFile(mode="w+", encoding="utf-8", errors="replace")
    err_file = tempfile.TemporaryFile(mode="w+", encoding="utf-8", errors="replace")
    proc = subprocess.Popen(args, cwd=str(repo), env=env, stdout=out_file, stderr=err_file, text=True)
    peak_ws = 0
    deadline = time.monotonic() + seconds + 30.0
    while proc.poll() is None:
        mem = win_mem.process_mem(proc.pid)
        if mem:
            peak_ws = max(peak_ws, mem["peak_working_set"], mem["working_set"])
        if time.monotonic() > deadline:
            proc.kill()
            break
        time.sleep(0.05)
    proc.wait(timeout=10)
    out_file.seek(0)
    err_file.seek(0)
    out = out_file.read()
    err = err_file.read()
    out_file.close()
    err_file.close()
    res = {
        "exit_code": proc.returncode,
        "stderr": err[-500:] if err else "",
        "peak_working_set": peak_ws,
        "long_ticks": [],
    }
    for line in out.splitlines():
        if line.startswith("pass="):
            for m in re.finditer(r"(\w+)=([^\s]+)", line):
                k, v = m.group(1), m.group(2)
                res[k] = v
        elif line.startswith("document "):
            m = re.search(r"elements=(\d+) images=(\d+) pending=(\d+) errors=(\d+) title=\"(.*)\"$", line)
            if m:
                res["document"] = {
                    "elements": int(m.group(1)),
                    "images": int(m.group(2)),
                    "pending": int(m.group(3)),
                    "errors": int(m.group(4)),
                    "title": m.group(5),
                }
            else:
                res["document_line"] = line
        elif line.startswith("navigation_ms"):
            res["navigation_ms"] = {}
            for m in re.finditer(r"(\w+)=([\d.]+)", line):
                res["navigation_ms"][m.group(1)] = float(m.group(2))
        elif line.startswith("network "):
            res["network_line"] = line
        elif line.startswith("long_tick "):
            m = re.search(r"cost_ms=(\d+)", line)
            if m:
                res["long_ticks"].append(int(m.group(1)))
    if res["long_ticks"]:
        lt = sorted(res["long_ticks"])
        def pct(q):
            return lt[min(len(lt) - 1, max(0, int(-(-len(lt) * q // 1)) - 1))]
        res["long_tick_stats"] = {
            "count": len(lt),
            "total_ms": sum(lt),
            "p50_ms": pct(0.5),
            "p95_ms": pct(0.95),
            "max_ms": lt[-1],
            "over_50ms": len(lt),
        }
    else:
        res["long_tick_stats"] = {
            "count": 0,
            "total_ms": 0,
            "p50_ms": None,
            "p95_ms": None,
            "max_ms": None,
            "over_50ms": 0,
        }
    return res


def main():
    ap = argparse.ArgumentParser(
        description="Measure Ferrum: startup_metrics (4 s) + page_probe (ticks/title/network) + peak WS."
    )
    ap.add_argument("--url", required=True)
    ap.add_argument("--tag", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--runs", type=int, default=3)
    ap.add_argument("--repo", default=str(REPO_ROOT), help="Checkout with built release examples")
    ap.add_argument("--startup", default=None, help="Path to startup_metrics binary (default: <repo>/target/release/examples)")
    ap.add_argument("--probe", default=None, help="Path to page_probe binary (default: <repo>/target/release/examples)")
    ap.add_argument("--width", type=int, default=1320)
    ap.add_argument("--height", type=int, default=860)
    ap.add_argument("--duration-ms", type=int, default=4000)
    ap.add_argument("--probe-seconds", type=int, default=5)
    ap.add_argument("--no-probe", action="store_true")
    ap.add_argument("--dark", action="store_true")
    args = ap.parse_args()
    repo = Path(args.repo)
    if not repo.is_dir():
        raise SystemExit(f"Repository checkout not found: {repo}")
    startup_exe = resolve_example(args.startup, repo, "startup_metrics")
    probe_exe = None if args.no_probe else resolve_example(args.probe, repo, "page_probe")
    out_dir = os.path.dirname(os.path.abspath(args.out))
    os.makedirs(out_dir, exist_ok=True)
    result = {
        "tag": args.tag,
        "url": args.url,
        "repo": str(repo),
        "startup_exe": startup_exe,
        "probe_exe": probe_exe,
        "width": args.width,
        "height": args.height,
        "duration_ms": args.duration_ms,
        "dark": args.dark,
        "runs": [],
        "probe": None,
    }
    for run in range(1, args.runs + 1):
        r = run_startup(startup_exe, repo, args.url, run, args.width, args.height, args.duration_ms, args.dark)
        result["runs"].append(r)
        with open(args.out, "w", encoding="utf-8") as f:
            json.dump(result, f, ensure_ascii=False, indent=1)
        print(
            f"{args.tag} run {run}: exit={r['exit_code']} peak_ws_mb={r['peak_working_set']/1048576:.1f} "
            f"total={r['startup']['total'] if r['startup'] else None}",
            flush=True,
        )
    if not args.no_probe:
        probe = run_probe(
            probe_exe,
            repo,
            args.url,
            args.probe_seconds,
            args.width - 12,
            args.height - 112,
            args.dark,
        )
        result["probe"] = probe
        with open(args.out, "w", encoding="utf-8") as f:
            json.dump(result, f, ensure_ascii=False, indent=1)
        print(
            f"{args.tag} probe: exit={probe['exit_code']} pass={ {k: probe.get(k) for k in ['first_layout_ms','first_idle_ms','paints','longest_tick_ms','longest_paint_ms']} } "
            f"long_ticks={probe['long_tick_stats']} doc={probe.get('document')}",
            flush=True,
        )


if __name__ == "__main__":
    main()
