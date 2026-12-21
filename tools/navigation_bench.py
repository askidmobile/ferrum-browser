"""Compare navigation milestones in isolated headless browser processes.

The first visit per engine/site uses an empty browser profile. Later visits
restart that engine with the same disk profile. OS DNS and remote CDN caches
are shared. The browsers alternate order. No scripts are injected into a
site, and no user profile, debugging port or virtual clock is involved.

Chrome trace events and Ferrum's Performance timeline use their respective
navigation starts. firstPaint can include an empty background. It is not
first contentful paint, LCP, visual completeness or time to interactivity.
"""

import argparse
import html
import json
import os
from pathlib import Path
import re
import statistics
import subprocess
import tempfile
from urllib.parse import urlsplit

ROOT = Path(__file__).resolve().parents[1]
PAGES = {
    "apple": "https://www.apple.com/",
    "wikipedia": "https://www.wikipedia.org/",
    "rust": "https://www.rust-lang.org/",
    "market": "https://market.yandex.ru/",
    "youtube-home": "https://www.youtube.com/",
    "youtube": "https://www.youtube.com/watch?v=aqz-KE-bpKQ",
    "speedometer": "https://browserbench.org/Speedometer3.1/",
    "motionmark": "https://browserbench.org/MotionMark1.3/",
}
EVENTS = ("responseStart", "responseEnd", "firstPaint", "domContentLoadedEventEnd", "loadEventEnd")
CHALLENGE = re.compile(r"captcha|robot|unusual traffic|access denied|just a moment|"
                       r"вы не робот|подтвердите|доступ ограничен|consent|before you continue",
                       re.IGNORECASE)


def chrome_events(events, target):
    """Take events only from the main frame for this navigation."""
    host = urlsplit(target).hostname
    events = sorted((e for e in events if e.get("name") in (*EVENTS, "navigationStart")
                     and "ts" in e), key=lambda e: e["ts"])
    nav = None
    for event in events:
        if event["name"] != "navigationStart":
            continue
        args = event.get("args", {})
        data = args.get("data", {})
        url = data.get("documentLoaderURL", "")
        if not data.get("isOutermostMainFrame", data.get("isLoadingMainFrame", False)):
            continue
        if not url or urlsplit(url).hostname != host:
            continue
        nav = (event["ts"], args.get("frame") or data.get("frame"), data.get("navigationId"))
        break
    if not nav or not nav[1]:
        raise ValueError("main-frame navigation missing from trace")
    origin, frame, navigation = nav
    metrics = {}
    for event in events:
        if event["ts"] < origin:
            continue
        args = event.get("args", {})
        data = args.get("data", {})
        if (args.get("frame") or data.get("frame")) != frame:
            continue
        if event["name"] == "navigationStart":
            # A renderer change can create an empty provisional document
            # with the same frame ID before the requested URL commits.
            if event["ts"] > origin and data.get("documentLoaderURL"):
                break
            continue
        if navigation and data.get("navigationId") and data["navigationId"] != navigation:
            continue
        name = event["name"]
        elapsed = round((event["ts"] - origin) / 1000, 3)
        if name == "firstPaint":
            metrics.setdefault(name, elapsed)
        else:
            # User timing events may have only a frame ID. Keep the final
            # document's timestamps, not an intermediate empty document.
            metrics[name] = elapsed
    return metrics


def chrome(exe, url, profile, seconds):
    with tempfile.TemporaryDirectory(dir=profile.parent) as tmp:
        trace = Path(tmp) / "timing.json"
        args = [str(exe), "--headless", "--no-first-run", "--no-default-browser-check",
                "--disable-background-networking", "--disable-extensions", "--disable-sync",
                f"--user-data-dir={profile}", "--window-size=1308,748", "--hide-scrollbars",
                "--trace-startup=blink.user_timing,loading", "--trace-startup-format=json",
                "--trace-startup-duration=0", f"--trace-startup-file={trace}",
                f"--timeout={seconds * 1000}", "--dump-dom", url]
        run = subprocess.run(args, cwd=tmp, capture_output=True, timeout=seconds + 40, check=True)
        document = run.stdout.decode("utf-8", errors="replace")
        match = re.search(r"<title\b[^>]*>(.*?)</title>", document, re.IGNORECASE | re.DOTALL)
        title = html.unescape(match[1])[:128].strip() if match else ""
        if CHALLENGE.search(title):
            return {"title": title, "challenge": True}
        data = json.loads(trace.read_text(encoding="utf-8"))
        timings = chrome_events(data["traceEvents"], url)
        return {"title": title, "ms": timings}


def ferrum(exe, url, profile, seconds):
    env = {k: v for k, v in os.environ.items() if not k.startswith("FERRUM_PROBE_")}
    env["FERRUM_PROBE_PROFILE"] = profile.name
    run = subprocess.run([str(exe), url, str(seconds), "1", "1308", "748"], cwd=ROOT,
                         capture_output=True, timeout=seconds + 40, check=True, env=env)
    text = run.stdout.decode("utf-8", errors="replace").replace("\r\n", "\n")
    title = re.search(r'^document .*? title="(.*)"$', text, re.M)
    title = title[1][:128] if title else ""
    if CHALLENGE.search(title):
        return {"title": title, "challenge": True}
    line = re.search(r"^navigation_ms (.*)$", text, re.M)
    if not line:
        raise ValueError("navigation_ms missing from page_probe")
    timings = {k: float(v) for k, v in re.findall(r"(\w+)=([\d.]+)", line[1]) if k in EVENTS}
    net = re.search("^network (.*)$", text, re.M)
    counts = {k: int(v) for k, v in re.findall(r"(\w+)=(\d+)", net[1])} if net else {}
    return {"title": title, "ms": timings, "network": counts}


def summary(rows):
    groups = {}
    for row in rows:
        if not row.get("ms") or not row["title"] or row.get("challenge") or row.get("problem"):
            continue
        group = groups.setdefault((row["page"], row["engine"], row["visit"]), {})
        for key, value in row["ms"].items():
            group.setdefault(key, []).append(value)
    return [{"page": page, "engine": engine, "visit": visit,
             "median_ms": {k: round(statistics.median(v), 3) for k, v in group.items()},
             "samples": {k: len(v) for k, v in group.items()}}
            for (page, engine, visit), group in groups.items()]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--chrome", type=Path, required=True)
    parser.add_argument("--probe", type=Path, default=ROOT / "target/release/examples/page_probe.exe")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--pages", nargs="+", choices=PAGES, default=["apple", "wikipedia"])
    parser.add_argument("--visits", type=int, choices=range(1, 11), default=4)
    parser.add_argument("--seconds", type=int, default=15)
    opts = parser.parse_args()
    if not 2 <= opts.seconds <= 120:
        parser.error("--seconds must be between 2 and 120")
    if opts.out.exists():
        parser.error("pick a new --out path to preserve the previous run")
    engines = [("chrome", chrome, opts.chrome.resolve()), ("ferrum", ferrum, opts.probe.resolve())]
    for _, _, exe in engines:
        if not exe.is_file():
            parser.error(f"missing executable {exe}")
    opts.out.parent.mkdir(exist_ok=True, parents=True)
    profiles = ROOT / "target/probe-profiles"
    profiles.mkdir(exist_ok=True, parents=True)
    rows = []
    for page, name in enumerate(opts.pages):
        with (tempfile.TemporaryDirectory(prefix="nav-", dir=profiles) as folder,
              tempfile.TemporaryDirectory(dir=profiles) as tmp):
            for i in range(opts.visits):
                blocked = False
                order = engines if (i + page) % 2 == 0 else engines[::-1]
                for engine, run, exe in order:
                    row = {"page": name, "engine": engine, "index": i,
                           "visit": "cold" if i == 0 else "disk"}
                    try:
                        profile = Path(folder) if engine == "ferrum" else Path(tmp) / "chrome"
                        row.update(run(exe, PAGES[name], profile, opts.seconds))
                        blocked |= bool(row.get("challenge"))
                        if not row.get("title") or not row.get("ms"):
                            row["problem"] = "no usable document or milestone"
                    except (OSError, ValueError, KeyError, subprocess.SubprocessError) as exc:
                        row["problem"] = f"{type(exc).__name__}: {str(exc)[:180]}"
                    rows.append(row)
                    print(json.dumps(row, ensure_ascii=False), flush=True)
                    opts.out.write_text(json.dumps({"rows": rows, "summary": summary(rows)},
                                                   ensure_ascii=False, indent=2) + "\n", "utf-8")
                    if blocked:
                        break
                if blocked:
                    break
    return int(any(row.get("problem") for row in rows))


if __name__ == "__main__":
    raise SystemExit(main())
