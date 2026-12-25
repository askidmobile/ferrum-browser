"""Measure Chrome (headless=new) via raw CDP: Performance metrics + rAF/longtask stats.

Usage:
  python chrome_measure.py --url URL --tag TAG --out FILE [--runs N] --browser PATH

Paths are resolved from the repository root, not from the current directory.
The browser profile is created in target/chrome-compare/profiles/ and removed
after the run unless --keep-profiles is given.
"""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
import uuid

SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parents[1]
DEFAULT_WORK_DIR = REPO_ROOT / "target" / "chrome-compare" / "profiles"

sys.path.insert(0, str(SCRIPT_DIR))
import cdp_ws  # noqa: E402
import win_mem  # noqa: E402

UA = (
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 "
    "(KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36"
)

CUMULATIVE = {
    "TaskDuration",
    "ScriptDuration",
    "LayoutDuration",
    "RecalcStyleDuration",
    "LayoutCount",
    "RecalcStyleCount",
    "JSEventListeners",
}
GAUGES = {
    "Nodes",
    "Documents",
    "Frames",
    "JSHeapUsedSize",
    "JSHeapTotalSize",
    "LayoutObjects",
}
SECONDS = {"TaskDuration", "ScriptDuration", "LayoutDuration", "RecalcStyleDuration"}

INJECT_JS = """
(() => {
  try {
    const st = { t0: performance.now(), samples: [] };
    window.__ferrumCompareRaf = st;
    const tick = (t) => { st.samples.push(t); requestAnimationFrame(tick); };
    requestAnimationFrame(tick);
  } catch (e) {}
  try {
    window.__ferrumCompareLong = [];
    new PerformanceObserver((list) => {
      for (const e of list.getEntries()) {
        window.__ferrumCompareLong.push({ start: e.startTime, duration: e.duration });
      }
    }).observe({ entryTypes: ['longtask'] });
  } catch (e) {}
})();
"""

EVAL_JS = r"""
(function(){
  function pct(sorted, q) {
    if (!sorted.length) return null;
    const i = Math.min(sorted.length - 1, Math.ceil(sorted.length * q) - 1);
    return Math.round(sorted[Math.max(0, i)] * 100) / 100;
  }
  function calc(arr) {
    if (!arr || arr.length < 2) return null;
    const d = [];
    for (let i = 1; i < arr.length; i++) d.push(arr[i] - arr[i - 1]);
    d.sort((a, b) => a - b);
    return {
      intervals: d.length,
      p50_ms: pct(d, 0.5),
      p95_ms: pct(d, 0.95),
      p99_ms: pct(d, 0.99),
      max_ms: Math.round(d[d.length - 1] * 100) / 100,
      over_50ms: d.filter(x => x > 50).length
    };
  }
  const st = window.__ferrumCompareRaf || { samples: [] };
  const samples = st.samples || [];
  let first4 = samples;
  if (samples.length) {
    const first = samples[0];
    first4 = samples.filter(x => x - first <= 4000);
  }
  const lt = (window.__ferrumCompareLong || []).map(x => x.duration).sort((a, b) => a - b);
  const longStats = lt.length ? {
    count: lt.length,
    total_ms: Math.round(lt.reduce((a, b) => a + b, 0) * 100) / 100,
    p50_ms: pct(lt, 0.5),
    p95_ms: pct(lt, 0.95),
    max_ms: Math.round(lt[lt.length - 1] * 100) / 100,
    over_50ms: lt.filter(x => x > 50).length
  } : { count: 0, total_ms: 0, p50_ms: null, p95_ms: null, max_ms: null, over_50ms: 0 };
  return JSON.stringify({
    title: document.title,
    readyState: document.readyState,
    url: location.href,
    innerWidth: innerWidth,
    innerHeight: innerHeight,
    clientWidth: document.documentElement ? document.documentElement.clientWidth : null,
    clientHeight: document.documentElement ? document.documentElement.clientHeight : null,
    dpr: devicePixelRatio,
    ua: navigator.userAgent,
    elements: document.getElementsByTagName('*').length,
    images: document.images.length,
    scripts: document.scripts.length,
    raf: { samples: samples.length, first4_samples: first4.length, all: calc(samples), first4s: calc(first4) },
    longtasks: longStats,
    perfNow: Math.round(performance.now() * 10) / 10
  });
})()
"""


def detect_browser():
    """Return a Chrome/Chromium executable path from env or standard locations."""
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
    if not path:
        path = detect_browser()
    if path:
        found = shutil.which(path) or path
        if os.path.isfile(found):
            return found
    raise SystemExit(
        "Chrome/Chromium executable not found; pass --browser PATH or set CHROME_PATH"
    )


def delta_metrics(before, after):
    out = {}
    for name in sorted(set(before) | set(after)):
        if name in CUMULATIVE and name in before and name in after:
            d = after[name] - before[name]
            out[name] = round(d * 1000.0, 3) if name in SECONDS else round(d, 3)
        elif name in GAUGES and name in after:
            out[name] = round(after[name], 3)
        elif name in ("Timestamp",) and name in before and name in after:
            out["window_ms"] = round((after[name] - before[name]) * 1000.0, 1)
    return out


def kill_tree(pid):
    subprocess.run(
        ["taskkill", "/PID", str(pid), "/T", "/F"],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        check=False,
    )


def run_once(url, tag, run, width, height, load_timeout, browser, work_dir, keep_profile=False):
    browser = str(browser)
    os.makedirs(work_dir, exist_ok=True)
    port = cdp_ws.free_port()
    profile = tempfile.mkdtemp(prefix=f"{tag}-{run}-", dir=str(work_dir))
    proc = cdp_ws.launch_chrome(browser, port, profile)
    result = {
        "run": run,
        "tag": tag,
        "url": url,
        "port": port,
        "browser_exe": browser,
        "chrome_pid": proc.pid,
        "profile": profile,
    }
    cdp = None
    try:
        version = cdp_ws.wait_devtools(port, timeout=25.0)
        result["browser"] = version.get("Browser")
        result["protocol"] = version.get("Protocol-Version")
        target = cdp_ws.page_target(port)
        result["target_id"] = target.get("id")
        cdp = cdp_ws.CDP(target["webSocketDebuggerUrl"], timeout=30.0)
        cdp.call("Performance.enable")
        cdp.call("Page.enable")
        cdp.call("Runtime.enable")
        cdp.call("Network.enable")
        cdp.call(
            "Network.setUserAgentOverride",
            {"userAgent": UA, "acceptLanguage": "ru-RU,ru;q=0.9,en;q=0.8", "platform": "Win32"},
        )
        cdp.call(
            "Emulation.setDeviceMetricsOverride",
            {
                "width": width,
                "height": height,
                "deviceScaleFactor": 1,
                "mobile": False,
                "screenWidth": 1320,
                "screenHeight": 860,
            },
        )
        cdp.call("Page.addScriptToEvaluateOnNewDocument", {"source": INJECT_JS})
        time.sleep(0.1)
        cdp.drain_events(0.05)
        s0 = cdp_ws.snapshot_metrics(cdp)
        result["metrics_before_nav"] = {k: round(v, 6) for k, v in s0.items()}
        since = len(cdp.events)
        t0 = time.monotonic()
        nav = cdp.call("Page.navigate", {"url": url}, timeout=30.0)
        result["navigate_response"] = nav
        t_nav = time.monotonic()
        result["nav_call_ms"] = round((t_nav - t0) * 1000.0, 1)
        try:
            load_ev, idx = cdp.wait_event("Page.loadEventFired", timeout=load_timeout, since=since)
            t_load = load_ev.get("__recv__", time.monotonic())
            result["load_event"] = True
        except TimeoutError:
            t_load = None
            result["load_event"] = False
            load_ev = None
        result["nav_to_load_ms"] = round((t_load - t0) * 1000.0, 1) if t_load else None
        # Find DOMContentLoaded event after navigate.
        dcl = None
        for ev in cdp.events[since:]:
            if ev.get("method") == "Page.domContentEventFired":
                dcl = ev.get("__recv__")
                break
        result["nav_to_domcontentloaded_ms"] = round((dcl - t0) * 1000.0, 1) if dcl else None
        s_load = cdp_ws.snapshot_metrics(cdp) if t_load else None
        result["metrics_at_load"] = {k: round(v, 6) for k, v in s_load.items()} if s_load else None
        # Snapshot at nav_start + 4000 ms (comparable to Ferrum total window).
        s_nav4 = None
        if t_load is not None:
            target_nav4 = t0 + 4.0
            if target_nav4 > time.monotonic():
                time.sleep(max(0.0, target_nav4 - time.monotonic()))
            if time.monotonic() >= target_nav4 - 0.05:
                s_nav4 = cdp_ws.snapshot_metrics(cdp)
        result["metrics_nav4"] = {k: round(v, 6) for k, v in s_nav4.items()} if s_nav4 else None
        # Snapshot 4 s after load event.
        s_load4 = None
        if t_load is not None:
            target_load4 = t_load + 4.0
            if target_load4 > time.monotonic():
                time.sleep(max(0.0, target_load4 - time.monotonic()))
            s_load4 = cdp_ws.snapshot_metrics(cdp)
        result["metrics_load4"] = {k: round(v, 6) for k, v in s_load4.items()} if s_load4 else None
        result["window_load_ms"] = (
            round((s_load4["Timestamp"] - s_load["Timestamp"]) * 1000.0, 1)
            if s_load and s_load4 and "Timestamp" in s_load and "Timestamp" in s_load4
            else None
        )
        result["window_nav_ms"] = (
            round((s_nav4["Timestamp"] - s0["Timestamp"]) * 1000.0, 1)
            if s_nav4 and "Timestamp" in s0 and "Timestamp" in s_nav4
            else None
        )
        if s_load and s_load4:
            result["window_load"] = delta_metrics(s_load, s_load4)
        if s_nav4:
            result["window_nav"] = delta_metrics(s0, s_nav4)
        # Runtime state / rAF / longtasks.
        try:
            raw = cdp_ws.js_value(cdp, EVAL_JS, timeout=30.0)
            result["page"] = json.loads(raw) if isinstance(raw, str) else raw
        except Exception as exc:  # noqa: BLE001
            result["page"] = {"__error__": str(exc)}
        # Memory snapshot of our Chrome process tree.
        try:
            tree = win_mem.tree_memory(proc.pid)
            result["process_tree"] = tree
            types = {}
            ws_url = version.get("webSocketDebuggerUrl")
            if ws_url:
                bcdp = cdp_ws.CDP(ws_url, timeout=10.0)
                try:
                    info = bcdp.call("SystemInfo.getProcessInfo", timeout=10.0)
                    for p in info.get("processInfo", []):
                        types[int(p["id"])] = p.get("type")
                finally:
                    bcdp.close()
            detail = []
            table = win_mem.process_table()
            for pid in win_mem.tree_pids(proc.pid):
                mem = win_mem.process_mem(pid)
                if mem:
                    detail.append(
                        {
                            "pid": pid,
                            "name": table.get(pid, (0, "?"))[1],
                            "type": types.get(pid),
                            "working_set": mem["working_set"],
                            "private": mem["private"],
                        }
                    )
            result["process_detail"] = detail
            renderers = [d for d in detail if d["type"] == "renderer"]
            result["renderer_memory"] = {
                "count": len(renderers),
                "working_set": sum(d["working_set"] for d in renderers),
                "private": sum(d["private"] for d in renderers),
            }
        except Exception as exc:  # noqa: BLE001
            result["process_tree"] = {"__error__": str(exc)}
        result["elapsed_total_ms"] = round((time.monotonic() - t0) * 1000.0, 1)
        result["ok"] = True
    except Exception as exc:  # noqa: BLE001
        result["ok"] = False
        result["error"] = f"{type(exc).__name__}: {exc}"
    finally:
        if cdp is not None:
            try:
                cdp.close()
            except Exception:
                pass
        pids = []
        try:
            pids = win_mem.tree_pids(proc.pid)
        except Exception:
            pids = [proc.pid]
        kill_tree(proc.pid)
        for pid in pids:
            if pid == proc.pid:
                continue
            # Ensure children from our tree are gone too (only PIDs recorded just now).
            try:
                if win_mem.process_mem(pid) is not None:
                    subprocess.run(
                        ["taskkill", "/PID", str(pid), "/F"],
                        stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL,
                        check=False,
                    )
            except Exception:
                pass
        try:
            proc.wait(timeout=5)
        except Exception:
            pass
        if not keep_profile:
            shutil.rmtree(profile, ignore_errors=True)
    return result


def main():
    ap = argparse.ArgumentParser(
        description="Measure Chrome (headless=new) via CDP: Performance metrics + rAF/longtask stats."
    )
    ap.add_argument("--url", required=True)
    ap.add_argument("--tag", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--runs", type=int, default=1)
    ap.add_argument("--browser", default=None, help="Path to chrome.exe/chromium (default: CHROME_PATH or auto-detect)")
    ap.add_argument("--width", type=int, default=1308)
    ap.add_argument("--height", type=int, default=748)
    ap.add_argument("--load-timeout", type=float, default=35.0)
    ap.add_argument("--work-dir", default=str(DEFAULT_WORK_DIR), help="Directory for temporary Chrome profiles")
    ap.add_argument("--keep-profiles", action="store_true", help="Keep temporary Chrome profiles after each run")
    args = ap.parse_args()
    browser = resolve_browser(args.browser)
    out_dir = os.path.dirname(os.path.abspath(args.out))
    os.makedirs(out_dir, exist_ok=True)
    results = []
    for run in range(1, args.runs + 1):
        res = run_once(
            args.url,
            args.tag,
            run,
            args.width,
            args.height,
            args.load_timeout,
            browser,
            args.work_dir,
            args.keep_profiles,
        )
        results.append(res)
        with open(args.out, "w", encoding="utf-8") as f:
            json.dump({"tag": args.tag, "url": args.url, "runs": results}, f, ensure_ascii=False, indent=1)
        print(
            f"{args.tag} run {run}: ok={res.get('ok')} load={res.get('nav_to_load_ms')}ms "
            f"win_load={res.get('window_load_ms')}ms err={res.get('error', '')}",
            flush=True,
        )


if __name__ == "__main__":
    main()
