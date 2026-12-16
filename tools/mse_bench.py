"""Reproducible H.264 MediaSource playback on loopback, with no GUI control.

    cargo build --locked --release --example page_probe
    python -B tools/mse_bench.py --download --out target/mse-quick
    python -B tools/mse_bench.py --long --out target/mse-long
    python -B tools/mse_bench.py --serve --out target/mse-desktop
    python -B tools/mse_bench.py --out target/mse-desktop --trace ferrum-frames-PID.csv

Quick alternates 30 two-second WPT fragments at 2x. Long streams 300
fragments at 1x with rolling history eviction. --rate overrides either.
--serve prints a one-run URL and writes url.txt. Open it in a clean desktop
browser. For a Ferrum submission trace, set FERRUM_FRAME_TRACE=1 before
starting Ferrum, close the test window after playback, then use --trace.

Source and license URLs with SHA-256 hashes are in each report. Media and
the original BSD-3-Clause license (copyright web-platform-tests contributors)
are fetched from the pinned WPT revision into target/, never embedded in git.
https://github.com/web-platform-tests/wpt/tree/e4262470e942d456c363f674c6b5eec749845aca/media-source/mp4
https://github.com/web-platform-tests/wpt/blob/e4262470e942d456c363f674c6b5eec749845aca/LICENSE.md

The default result measures JS video callbacks. Only --trace measures D3D
submissions. Neither counts physical monitor scanout. A pass checks playback
completion and data integrity. Drops and timing are reported independently.
"""
import argparse
import csv
from hashlib import sha256
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from math import ceil, isfinite
import os
from pathlib import Path
import secrets
import subprocess
import sys
import threading
import time
from urllib.request import Request, urlopen

if __package__:
    from .frame_trace import read_frames
    from .wpt import BASE, REVISION, ROOT
else:
    from frame_trace import read_frames
    from wpt import BASE, REVISION, ROOT

LOW = "media-source/mp4/test-v-128k-320x240-30fps-10kfr.mp4"
HIGH = "media-source/mp4/test-v-128k-640x480-30fps-10kfr.mp4"
LICENSE = "LICENSE.md"
FILES = {LOW, HIGH, LICENSE}
LIMIT = 128 * 1024
FRAME_MASK = (1 << 40) - 1
REASONS = {"prepared", "playing", "pause", "seek", "waiting", "hidden", "sample", "ended", "done", "error"}


def fixtures(root, download):
    manifest = Path(__file__).with_name("wpt-mse.sha256")
    hashes = {name: digest for digest, name in (
        line.split(maxsplit=1) for line in manifest.read_text("ascii").splitlines()
    )}
    if hashes.keys() != FILES:
        raise ValueError("The WPT manifest and MSE fixture list differ")
    files = {}
    for name, digest in hashes.items():
        path = (root / name).resolve()
        if not path.is_relative_to(root):
            raise ValueError(f"Path outside fixture root: {path}")
        if not path.exists() and download:
            request = Request(BASE + name, headers={"User-Agent": "Ferrum-WPT"})
            with urlopen(request, timeout=30) as response:
                body = response.read(LIMIT + 1)
            if len(body) > LIMIT or sha256(body).hexdigest() != digest:
                raise ValueError(f"Unexpected response for {name} at {REVISION}")
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(body)
        if not path.is_file():
            raise ValueError(f"Missing {path}. Run with --download once.")
        with path.open("rb") as stream:
            body = stream.read(LIMIT + 1)
        if len(body) > LIMIT or sha256(body).hexdigest() != digest:
            raise ValueError(f"SHA-256 mismatch for {name} at {REVISION}")
        files[name] = body
    return files


def timing(rows):
    """Rows are (playback epoch, microseconds, frame number, width, height).

    Never time the poster, preparation, or gaps crossing a pause, seek,
    wait, visibility change or new source. Preserve every stall *inside*
    a playing period, including intervals longer than one second.
    """
    gaps, windows = [], []
    previous = None
    skipped = at_switch = reversed_count = repeats = switches = count = 0
    resolutions = set()
    for period, when, frame, width, height in rows:
        if period <= 0 or frame <= 1:
            previous = None
            continue
        if previous and previous[0] == period and previous[2] == frame:
            repeats += 1
            continue
        count += 1
        resolutions.add(f"{width}x{height}")
        if previous is not None and previous[0] == period:
            elapsed = when - previous[1]
            if elapsed < 0:
                raise ValueError("Non-monotonic wall timestamp")
            gaps.append(elapsed)
            lost = max(0, frame - previous[2] - 1)
            skipped += lost
            reversed_count += int(frame < previous[2])
            if (width, height) != previous[3:]:
                switches += 1
                at_switch += lost
            windows[-1]["last"] = frame
        else:
            windows.append({"period": period, "first": frame, "last": frame})
        previous = (period, when, frame, width, height)
    gaps.sort()
    elapsed = sum(gaps)
    return {
        "frames": count,
        "intervals": len(gaps),
        "active_interval_s": round(elapsed / 1e6, 6),
        "fps": round(len(gaps) * 1e6 / elapsed, 3) if elapsed else None,
        "interval_ms": {f"p{p}": gaps[ceil(len(gaps) * p / 100) - 1] / 1000
                        for p in (50, 95, 99, 100)} if gaps else {},
        "gaps_over_ms": {str(ms): sum(t > ms * 1000 for t in gaps)
                         for ms in (25, 50, 100, 250, 1000)},
        "serial_skipped": skipped, "serial_skipped_at_resize": at_switch,
        "serial_reversed": reversed_count, "repeats": repeats,
        "resolutions": sorted(resolutions), "resolution_switches": switches, "windows": windows,
    }


def playback_times(events):
    """Preserve interruptions separately from the frame-interval histogram."""
    durations = dict.fromkeys(("playing", "waiting", "pause", "seek", "hidden"), 0.)
    current = None
    since = first = None
    for event in events:
        reason = event["reason"]
        if reason in ("sample", "prepared", "done"):
            continue
        wall = event["wall"]
        if first is None:
            if reason != "playing":
                continue
            first = wall
        if current is not None:
            durations[current] += wall - since
        if reason in ("ended", "error"):
            break
        current, since = reason, wall
    return {"first_playing_ms": round(first, 3) if first is not None else None,
            **{key + "_ms": round(val, 3) for key, val in durations.items()}}


def callback_minutes(rows):
    """Per-minute stability on the media timeline, using whole active intervals."""
    groups = {}
    for period, when, media_us, frame, width, height in rows:
        minute = media_us // 60_000_000
        groups.setdefault(minute, []).append((period, when, frame, width, height))
    result = []
    for minute, frames in sorted(groups.items()):
        stats = timing(frames)
        result.append({"media_start_s": minute * 60, **{k: stats[k] for k in (
            "frames", "intervals", "fps", "interval_ms", "serial_skipped", "resolution_switches"
        )}})
    return result


def quality(event):
    total = event.get("total", 0)
    dropped = event.get("dropped", 0)
    return {"total": total, "dropped": dropped, "corrupted": event.get("corrupt", 0),
            "dropped_percent": round(dropped * 100 / total, 4) if total else None}


def save(path, data):
    path.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def trace_report(folder, path, source):
    report = json.loads((folder / "report.json").read_text("utf-8"))
    windows = report["video_callbacks"]["windows"]
    frames = list(read_frames(path))
    sources = sorted({serial >> 40 for _, (serial, _, _), _ in frames})
    if source is None and len(sources) == 1:
        source = sources[0]
    if source not in sources:
        raise ValueError(f"Select one --source from this trace: {sources}")
    # The two processes have independent wall-clock origins. The low 40
    # serial bits and rVFC.presentedFrames share the media publication count.
    rows = []
    for when, (serial, width, height), _ in frames:
        if serial >> 40 != source:
            continue
        frame = serial & FRAME_MASK
        for window in windows:
            if window["first"] <= frame <= window["last"]:
                rows.append((window["period"], when, frame, width, height))
                break
    stats = timing(rows)
    if not stats["intervals"]:
        raise ValueError("No matching playback intervals in the trace")
    # Reject an unrelated recording that happens to use the same player ID.
    captures = folder / "callbacks.csv"
    if captures.is_file():
        with captures.open(encoding="ascii", newline="") as stream:
            sizes = {int(row["serial"]): (int(row["width"]), int(row["height"]))
                     for row in csv.DictReader(stream)}
        matching = [(w, h, sizes[n]) for _, _, n, w, h in rows if n in sizes]
        if not matching or any((w, h) != expected for w, h, expected in matching):
            raise ValueError("Frame dimensions disagree with callbacks.csv. Check the run and --source.")
        stats["callbacks_matched"] = len(matching)
    stats.update(source=source, kind="D3D submission", trace=str(path),
                 video_quality=quality(report.get("final", {})))
    save(folder / "submissions.json", stats)
    print(json.dumps(stats, indent=2))
    return int(stats["serial_reversed"] != 0)


class Run:
    def __init__(self, folder, seconds, rate, rolling, files):
        self.folder = folder
        self.seconds = seconds
        self.rate = rate
        self.rolling = rolling
        self.files = files
        self.events = []
        self.rows = []
        self.lock = threading.Lock()
        self.finished = threading.Event()
        self.prefix = "/" + secrets.token_hex(12) + "/"
        page = Path(__file__).with_suffix(".html").read_text("utf-8")
        self.page = (page.replace("__SECONDS__", str(seconds)).replace("__RATE__", str(rate))
                     .replace("__ROLLING__", json.dumps(rolling))).encode("utf-8")

    def record(self, payload):
        if not isinstance(payload, dict) or payload.get("reason") not in REASONS:
            raise ValueError("Invalid sample")
        rows = payload.pop("frames", None)
        if not isinstance(rows, list) or len(rows) > 400:
            raise ValueError("Invalid frame batch")
        for key in ("seq", "wall", "position", "period", "total", "dropped", "corrupt",
                    "changes", "waits", "appended", "removals", "buffered"):
            value = payload.get(key)
            if type(value) not in (int, float) or not isfinite(value) or value < 0:
                raise ValueError("Invalid numeric sample")
        for row in rows:
            if (not isinstance(row, list) or len(row) != 6
                    or not all(type(v) is int and 0 <= v < 2**53 for v in row)
                    or row[0] != payload["period"]):
                raise ValueError("Invalid frame")
        with self.lock:
            if (payload["seq"] != len(self.events) or self.finished.is_set()
                    or (self.events and payload["wall"] < self.events[-1]["wall"])
                    or len(self.events) >= 8192 or len(self.rows) + len(rows) > 100_000):
                raise ValueError("Duplicate, missing or excessive samples")
            self.events.append(payload)
            self.rows.extend(rows)
            with (self.folder / "samples.jsonl").open("a", encoding="utf-8") as log:
                log.write(json.dumps(payload, ensure_ascii=False) + "\n")
            with (self.folder / "callbacks.csv").open("a", encoding="ascii", newline="") as log:
                csv.writer(log).writerows(rows)
            print(f'{payload["reason"]}  media={payload["position"]:.3f}s  '
                  f'buffer={payload["buffered"]:.3f}s  total={payload["total"]}  '
                  f'dropped={payload["dropped"]}  callbacks={len(self.rows)}', flush=True)
            return payload["reason"] in ("done", "error")

    def report(self, probe_error):
        callbacks = timing((period, when, ordinal, w, h)
                           for period, when, _, ordinal, w, h in self.rows)
        last = self.events[-1] if self.events else {}
        problems = []
        if probe_error:
            problems.append(probe_error)
        if last.get("reason") != "done" or not any(e["reason"] == "ended" for e in self.events):
            problems.append(last.get("error") or "Playback did not finish")
        if abs(last.get("position", 0) - self.seconds) > 0.1:
            problems.append("Incomplete media timeline")
        if last.get("appended") != self.seconds // 2:
            problems.append("Not all fragments were appended")
        if self.rolling and not last.get("removals"):
            problems.append("No history eviction during the rolling run")
        if not callbacks["intervals"] or set(callbacks["resolutions"]) != {"320x240", "640x480"}:
            problems.append("Missing video callbacks or resolution switches")
        if callbacks["serial_reversed"] or last.get("dropped", 0) > last.get("total", 0):
            problems.append("Invalid video counters")
        if last.get("corrupt"):
            problems.append("Corrupted video frames")
        if not last.get("manual") and abs(last.get("total", 0) - self.seconds * 30) > 1:
            problems.append("Unexpected frame count")
        report = {
            "passed": not problems, "problems": problems, "media_seconds": self.seconds,
            "rate": self.rate, "target_fps": self.rate * 30, "rolling": self.rolling,
            "expected_frames": self.seconds * 30, "final": last,
            "playback": playback_times(self.events), "video_callbacks": callbacks,
            "video_quality": quality(last), "callback_minutes": callback_minutes(self.rows),
            "measurement": "JS requestVideoFrameCallback during active playback. "
                           "Skipped callbacks are independent of video playback quality counters.",
            "wpt_revision": REVISION,
            "license": "BSD-3-Clause, copyright web-platform-tests contributors",
            "sources": {name: {"url": BASE + name, "sha256": sha256(data).hexdigest()}
                        for name, data in self.files.items()},
        }
        save(self.folder / "report.json", report)
        print(json.dumps({k: report[k] for k in (
            "passed", "problems", "playback", "video_quality", "video_callbacks"
        )}, indent=2))
        return int(bool(problems))


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def allowed(self):
        host = f"127.0.0.1:{self.server.server_port}"
        return self.headers.get("Host") == host and self.headers.get("Origin", "http://" + host) == "http://" + host

    def reply(self, status, content_type="text/plain", body=b""):
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("Referrer-Policy", "no-referrer")
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        run = self.server.run
        routes = {
            run.prefix: ("text/html; charset=utf-8", run.page),
            run.prefix + "low.mp4": ("video/mp4", run.files[LOW]),
            run.prefix + "high.mp4": ("video/mp4", run.files[HIGH]),
            run.prefix + LICENSE: ("text/plain; charset=utf-8", run.files[LICENSE]),
        }
        if not self.allowed():
            return self.reply(403)
        if self.path == "/favicon.ico":
            return self.reply(204)
        if self.path not in routes:
            return self.reply(404)
        self.reply(200, *routes[self.path])

    def do_POST(self):
        run = self.server.run
        if not self.allowed() or self.path != run.prefix + "report":
            return self.reply(403)
        try:
            size = int(self.headers.get("Content-Length", "0"))
            if not 0 < size <= LIMIT:
                return self.reply(413)
            self.connection.settimeout(5)
            done = run.record(json.loads(self.rfile.read(size)))
        except (ValueError, TypeError, OverflowError, OSError):
            return self.reply(400)
        self.reply(204)
        if done:
            run.finished.set()


def probe(run, executable, url):
    seconds = ceil(run.seconds / run.rate) + 12
    env = {k: v for k, v in os.environ.items() if not k.startswith("FERRUM_PROBE_")}
    env["FERRUM_PROBE_PNG"] = str(run.folder / "viewport")
    result = subprocess.run([str(executable), url, str(seconds), "1", "1024", "768", "video"],
                            env=env, capture_output=True, timeout=seconds + 45,
                            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    text = (result.stdout + result.stderr).decode("utf-8", "replace")
    (run.folder / "probe.log").write_text(text, encoding="utf-8")
    if result.returncode or " pending=0 errors=0 " not in text or " failed=0 " not in text:
        return "Probe failed or logged errors. See probe.log."
    return None


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    action = parser.add_mutually_exclusive_group()
    action.add_argument("--serve", action="store_true", help="serve once, without launching a browser")
    action.add_argument("--verify-only", action="store_true")
    action.add_argument("--trace", type=Path, help="analyze an existing Ferrum desktop trace against --out")
    parser.add_argument("--source", type=int, help="upper 24 serial bits for a multi-player trace")
    parser.add_argument("--long", action="store_true", help="ten minutes of media, rolling buffer")
    parser.add_argument("--rate", type=int, choices=(1, 2))
    parser.add_argument("--root", type=Path, default=ROOT / "target" / ("wpt-mse-" + REVISION))
    parser.add_argument("--download", action="store_true", help="download missing pinned WPT assets")
    parser.add_argument("--out", type=Path)
    parser.add_argument("--probe", type=Path, default=ROOT / "target" / "release" / "examples" /
                        ("page_probe.exe" if os.name == "nt" else "page_probe"))
    args = parser.parse_args()
    if args.trace:
        if not args.out:
            parser.error("--trace requires the output folder from the same run")
        return trace_report(args.out, args.trace, args.source)
    files = fixtures(args.root.resolve(), args.download)
    if args.verify_only:
        print(f"Verified {len(files)} files from WPT {REVISION}")
        return 0
    if not args.serve and not args.probe.is_file():
        parser.error("Build page_probe first, or specify --probe PATH")
    folder = (args.out or ROOT / "target" / "mse-bench" / time.strftime("%Y%m%d-%H%M%S")).resolve()
    folder.mkdir(exist_ok=True, parents=True)
    if (folder / "samples.jsonl").exists() or (folder / "report.json").exists():
        parser.error(f"Use a new output directory to preserve the previous run in {folder}")
    run = Run(folder, 600 if args.long else 60, args.rate or (1 if args.long else 2), args.long, files)
    (folder / "callbacks.csv").write_text("period,now_us,media_us,serial,width,height\n", encoding="ascii")
    error = None
    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        server.run = run
        url = f"http://127.0.0.1:{server.server_port}{run.prefix}"
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            (folder / "url.txt").write_text(url + "\n", encoding="ascii")
            print(f"URL={url}\nOutput={folder}", flush=True)
            if args.serve:
                if not run.finished.wait(timeout=run.seconds / run.rate + 180):
                    error = "Timed out waiting for browser playback"
            else:
                error = probe(run, args.probe.resolve(), url)
        except (KeyboardInterrupt, subprocess.TimeoutExpired) as exc:
            error = type(exc).__name__
        finally:
            server.shutdown()
            worker.join()
    return run.report(error)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError) as exc:
        sys.exit(str(exc))
