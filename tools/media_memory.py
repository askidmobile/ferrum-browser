"""Sample a child page_probe independently of the JS and playback threads.

Requires Python 3.10+ with psutil. Build with cargo build --release --example
page_probe. Example (run from the repository root, no existing browser profile):

python -B tools/media_memory.py --output target/sample --seconds 120 --click 12,320,260 URL

Outputs memory.csv, events.log, and page.log. On Windows private is the private
committed memory; resident includes shared pages. Page faults include soft faults.
No memory is read from the target. Adjust the click position to the test page.
"""
from __future__ import annotations

import argparse
import csv
import os
from pathlib import Path
import subprocess
import sys
import time

import psutil


def measure(process: psutil.Process, started_ns: int) -> dict[str, int | float | str]:
    t_us = (time.perf_counter_ns() - started_ns) // 1000
    with process.oneshot():
        m = process.memory_info()
        cpu = process.cpu_times()
        return {
            "us": t_us,
            "unix_us": time.time_ns() // 1000,
            "rss": m.rss,
            "private": getattr(m, "private", ""),
            "peak_rss": getattr(m, "peak_wset", ""),
            "peak_commit": getattr(m, "peak_pagefile", ""),
            "faults": getattr(m, "num_page_faults", ""),
            "threads": process.num_threads(),
            "cpu_ms": round((cpu.user + cpu.system) * 1000, 3),
            "available_ram": psutil.virtual_memory().available,
        }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    suffix = ".exe" if os.name == "nt" else ""
    parser.add_argument("--probe", type=Path, default=Path("target/release/examples/page_probe" + suffix))
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--seconds", type=int, default=120)
    parser.add_argument("--interval-ms", type=int, default=50)
    parser.add_argument("--profile", help="isolated test profile name under target/probe-profiles")
    parser.add_argument("--click", help="optional seconds,x,y in content coordinates")
    parser.add_argument("url")
    args = parser.parse_args()
    if not 10 <= args.interval_ms <= 2000 or not 1 <= args.seconds <= 3600:
        parser.error("expected 10..2000 ms and 1..3600 s")
    args.output.mkdir(parents=True, exist_ok=False)
    env = {k: v for k, v in os.environ.items() if not k.startswith("FERRUM_PROBE_")}
    env["FERRUM_MEDIA_TRACE"] = "1"
    if args.profile:
        env["FERRUM_PROBE_PROFILE"] = args.profile
    if args.click:
        env["FERRUM_PROBE_CLICK"] = args.click
    command = [str(args.probe.resolve()), args.url, str(args.seconds), "1", "1308", "748",
               "video", ".ytp-error", ".ytp-time-current"]
    with ((args.output / "events.log").open("xb") as events,
          (args.output / "page.log").open("xb") as page,
          (args.output / "memory.csv").open("x", newline="", encoding="utf-8") as out):
        started_ns = time.perf_counter_ns()
        with subprocess.Popen(command, stdout=page, stderr=events, env=env) as child:
            writer = None
            try:
                proc = psutil.Process(child.pid)
                while child.poll() is None:
                    row = measure(proc, started_ns)
                    if writer is None:
                        writer = csv.DictWriter(out, fieldnames=row)
                        writer.writeheader()
                    writer.writerow(row)
                    try:
                        child.wait(timeout=args.interval_ms / 1000)
                    except subprocess.TimeoutExpired:
                        pass
            except psutil.NoSuchProcess:
                pass
            except BaseException:
                if child.poll() is None:
                    child.terminate()
                raise
            return child.wait()


if __name__ == "__main__":
    sys.exit(main())
