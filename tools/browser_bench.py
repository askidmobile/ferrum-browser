"""Small loopback test for two desktop browsers, no external dependencies.

Run with python -B tools/browser_bench.py. Open the printed links one at a
time. Keep each window foreground until the page says Complete. The server
counts requests rather than trusting a browser's self-reported cache hits.
The first navigation to each URL has a different subresource namespace.
Subsequent navigations use the same URLs in the same top-level partition.
All measurements, including failed checks, are written to a local JSON file.
"""

import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import re
from statistics import median
import threading
import time
import uuid

ROOT = Path(__file__).resolve().parents[1]
PAGE = (ROOT / "tools/visual_fixtures/browser_bench.html").read_text(encoding="utf-8")
ASSETS = 12
LABEL = r"[a-z][a-z0-9_-]{0,31}"


def page(label, index, runs):
    files = []
    for i in range(ASSETS):
        path = f"/{label}/static/{i}"
        files.append(f'<link rel="stylesheet" href="{path}.css">')
        files.append(f'<script defer src="{path}.js"></script>')
    return (PAGE.replace("@@RESOURCES@@", "\n".join(files))
            .replace("@@LABEL@@", label).replace("@@RUNS@@", str(runs))
            .replace("@@INDEX@@", str(index)).replace("@@COUNT@@", str(ASSETS)))


def summary(values):
    return {
        name: median(row[name] for row in values)
        for name in ("paint_ms", "dom_ms", "layout_ms", "raf_ms", "requests", "server_ms")
        if values and all(type(row.get(name)) in (float, int) for row in values)
    }


class LoopbackServer(ThreadingHTTPServer):
    # Keep the listen queue larger than either browser's parallel fetches.
    request_queue_size = 64


class Bench(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    disable_nagle_algorithm = True

    def log_message(self, *args):
        pass

    def reply(self, data="", mime="text/plain", status=200, cache="no-store"):
        raw = data.encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", mime + "; charset=utf-8")
        self.send_header("Cache-Control", cache)
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        if raw:
            self.wfile.write(raw)

    def do_GET(self):
        bench = self.server
        if self.path == "/favicon.ico":
            return self.reply(status=204)
        m = re.fullmatch(rf"/({LABEL})/run/([0-9]+)", self.path)
        if m and m[1] in bench.labels and int(m[2]) < bench.runs:
            name, index = m[1], int(m[2])
            with bench.lock:
                bench.active[name] = (index, time.monotonic(), [])
            return self.reply(page(name, index, bench.runs), "text/html")
        m = re.fullmatch(rf"/({LABEL})/static/([0-9]+)\.(css|js)", self.path)
        if not m or m[1] not in bench.labels or int(m[2]) >= ASSETS:
            return self.reply(status=404)
        name, number, kind = m[1], int(m[2]), m[3]
        with bench.lock:
            if name in bench.active:
                bench.active[name][2].append((number, kind, self.client_address[1]))
        time.sleep(bench.delay)
        if kind == "css":
            body = f".sample{number}{{width:{40 + number}px}}"
            mime = "text/css"
        else:
            body = f"window.parts=window.parts||[];parts.push({number});"
            mime = "text/javascript"
        self.reply(body + "/*" + "x" * 4096 + "*/", mime, cache="public, max-age=3600")

    def do_POST(self):
        bench = self.server
        m = re.fullmatch(rf"/({LABEL})/results/([0-9]+)", self.path)
        if (not m or m[1] not in bench.labels or not self.headers.get("Content-Length", "").isdigit()
                or not 0 < int(self.headers["Content-Length"]) <= 65536
                or self.headers.get("Host") != bench.address
                or self.headers.get_content_type() != "application/json"):
            return self.reply(status=400)
        name, index = m[1], int(m[2])
        try:
            data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        except (ValueError, RecursionError):
            return self.reply(status=400)
        with bench.lock:
            if not isinstance(data, dict) or name not in bench.active or bench.active[name][0] != index:
                return self.reply(status=409)
            _, start, requests = bench.active.pop(name)
            data.update(index=index, requests=len(requests), connections=len({r[2] for r in requests}),
                        server_ms=round((time.monotonic() - start) * 1000, 3))
            rows = bench.records[name]
            rows.append(data)
            bench.out.write_text(json.dumps({
                "delay_ms": bench.delay * 1000, "runs": bench.runs,
                "results": bench.records,
                "warm_medians": {key: summary([row for row in values if row["index"]])
                                 for key, values in bench.records.items()},
            }, ensure_ascii=False, indent=2), encoding="utf-8")
            print(name, index + 1, "checks", data.get("checks"), "requests", len(requests),
                  "DOM", data.get("dom_ms"), "paint", data.get("paint_ms"), flush=True)
        self.reply("ok")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--labels", nargs="+", default=["base", "chrome", "ferrum"])
    parser.add_argument("--runs", type=int, default=6, choices=range(1, 31))
    parser.add_argument("--delay-ms", type=int, default=20)
    parser.add_argument("--out", type=Path,
                        default=ROOT / "target" / ("browser-bench-" + uuid.uuid4().hex[:8] + ".json"))
    opts = parser.parse_args()
    if any(not re.fullmatch(LABEL, label) for label in opts.labels) or not 0 <= opts.delay_ms <= 500:
        parser.error("invalid label or response delay")
    opts.out.parent.mkdir(exist_ok=True, parents=True)
    if opts.out.exists():
        parser.error("choose a new output file")
    with LoopbackServer(("127.0.0.1", 0), Bench) as server:
        server.address = f"127.0.0.1:{server.server_port}"
        server.labels = opts.labels
        server.records = {name: [] for name in opts.labels}
        server.active = {}
        server.runs = opts.runs
        server.out = opts.out
        server.delay = opts.delay_ms * .001
        server.lock = threading.Lock()
        print("Output", server.out, flush=True)
        for name in opts.labels:
            print(f"http://{server.address}/{name}/run/0", flush=True)
        server.timeout = 1
        while not all(any(row["index"] == opts.runs - 1 for row in rows)
                      for rows in server.records.values()):
            server.handle_request()


if __name__ == "__main__":
    main()
