"""Run pinned Web Platform Tests .any.js and .window.js fixtures in Ferrum's Window realm.

Build cargo build --locked --example wpt first. Pass --download once, or
supply a local checkout at REVISION with LF line endings. Scripts run as
ordinary web content. No Python from WPT is executed. The local server
emulates the used endpoints and exposes two HTTP loopback origins for
cross-origin requests. Coverage excludes TLS and worker variants.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import http.client
from http.cookies import SimpleCookie, CookieError
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import threading
import time
from urllib.parse import parse_qsl
from urllib.request import Request, urlopen

REVISION = "e4262470e942d456c363f674c6b5eec749845aca"
BASE = f"https://raw.githubusercontent.com/web-platform-tests/wpt/{REVISION}/"
ROOT = Path(__file__).resolve().parents[1]
SUITES = {
    "xhr": ("xhr", 74),
    "webstorage": ("webstorage", 31),
    "fetch/api/response": ("fetch-response", 25),
    "fetch/api/request": ("fetch-request", 22),
    "fetch/api/headers": ("fetch-headers", 14),
    "streams": ("streams", 2),
    "streams/readable-streams": ("readable-streams", 18),
    "streams/writable-streams": ("writable-streams", 15),
    "streams/piping": ("piping", 13),
    "streams/transform-streams": ("transform-streams", 11),
    "streams/readable-byte-streams": ("readable-byte-streams", 10),
    "fs": ("fs", 21),
    "IndexedDB": ("indexeddb", 210),
    "storage/buckets": ("buckets", 7),
    "service-workers/cache-storage": ("cache", 11),
}
MAX_FILE = 8 << 20
# WPT fetch/api/headers/header-values.any.js sends 253 custom headers plus defaults.
http.client._MAXHEADERS = 512


def fixtures(root, download, suite):
    label, expected = SUITES[suite]
    manifest = Path(__file__).with_name(f"wpt-{label}.sha256")

    def verify(line):
        digest, name = line.split(maxsplit=1)
        path = (root / name).resolve()
        if not path.is_relative_to(root):
            raise ValueError(name)
        if path.exists():
            if path.stat().st_size > MAX_FILE:
                raise ValueError(name)
            data = path.read_bytes()
        elif download:
            request = Request(BASE + name, headers={"User-Agent": "Ferrum-WPT"})
            with urlopen(request, timeout=30) as response:
                data = response.read(MAX_FILE + 1)
        else:
            raise FileNotFoundError(f"{path} missing, use --download")
        if len(data) > MAX_FILE or hashlib.sha256(data).hexdigest() != digest:
            raise ValueError(f"Wrong revision or modified fixture {name}. Expected {REVISION} with LF endings.")
        if not path.exists():
            path.parent.mkdir(parents=True, exist_ok=True)
            with path.open("xb") as dst:
                dst.write(data)
        return name

    with ThreadPoolExecutor(max_workers=4) as pool:
        names = set(pool.map(verify, manifest.read_text("ascii").splitlines()))
    pattern = "*.window.js" if suite == "webstorage" else "*.any.js"
    selected = {p.relative_to(root).as_posix() for p in (root / suite).glob(pattern)}
    if len(selected) != expected or not selected.issubset(names):
        raise ValueError("Unexpected WPT selection")
    return {"/" + n: (root / n).read_bytes() for n in names if n.endswith((".idl", ".txt", ".html", ".any.js", ".json", ".xml", ".asis"))}


class Handler(BaseHTTPRequestHandler):
    """Local, bounded equivalents of the fixture endpoints."""

    def log_message(self, *args):
        pass

    def reply(self, data, mime, headers=None, status=200):
        self.send_response(status)
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        for key, value in (headers or {}).items():
            self.send_header(key, value)
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(data)

    def do_GET(self):
        if self.headers.get("Host") not in self.server.hosts or len(self.path) > 4096:
            self.send_error(400)
            return
        path, _, query = self.path.partition("?")
        options = dict(parse_qsl(query, keep_blank_values=True))
        self.connection.settimeout(5)
        try:
            if self.server.xhr and path == "/common/blank.html" and options.get("pipe") == "trickle(d1)":
                time.sleep(1)
                return self.reply(self.server.inputs[path], "text/html")
            if self.server.xhr and (path.startswith("/xhr/resources/") or
                                    path.startswith("/fetch/api/resources/")) and (
                    path.endswith((".py", ".asis")) or "pipe" in options):
                import wpt_xhr
                return wpt_xhr.serve(self, path, query)
            if self.server.fetch:
                if path == "/fetch/api/request/resources/cache.py":
                    return self.request_cache(options)
                if path.startswith("/fetch/api/resources/") and path.endswith(".py"):
                    return self.fetch_api(path.rsplit("/", 1)[-1], options)
            if path.startswith("/fetch/api/resources/") and self.server.cache:
                return self.streaming(path.rsplit("/", 1)[-1], options)
            if path.startswith("/service-workers/cache-storage/resources/") and self.server.cache:
                if path.endswith("/fetch-status.py") and options.get("status") in ("200", "206", "500"):
                    return self.reply(b"", "text/plain", status=int(options["status"]))
                if path.endswith("/vary.py"):
                    return self.vary(options)
            data = self.server.inputs.get(path)
            if data is None:
                self.send_error(404)
                return
            mime = "text/html" if path.endswith(".html") else "text/plain;charset=utf-8"
            if path.endswith(".json"):
                mime = "application/json"
            pipe = options.get("pipe", "")
            if not pipe:
                return self.reply(data, mime)
            if path.endswith("blank.html") and pipe == (
                "status(206)|header(Content-Type,)|header(Content-Range, bytes 0-1/41)|slice(null, 1)"
            ):
                return self.reply(data[:1], "", {"Content-Range": "bytes 0-1/41"}, status=206)
            if path.endswith("simple.txt") and pipe == (
                "header(access-control-allow-origin,*)|header(access-control-expose-headers,*)|"
                "header(foo,bar)|header(set-cookie,X)"
            ):
                return self.reply(data, mime, {"Access-Control-Allow-Origin": "*",
                                  "Access-Control-Expose-Headers": "*", "Foo": "bar", "Set-Cookie": "X"})
            self.send_error(400)
        except (ConnectionError, TimeoutError):
            pass  # Page aborted a fetch.
        except (ValueError, UnicodeError):
            self.send_error(400)

    def vary(self, options):
        name = "vary-value-override"
        cookie = SimpleCookie()
        try:
            cookie.load(self.headers.get("Cookie", ""))
        except CookieError:
            self.send_error(400)
            return
        if "clear-vary-value-override-cookie" in options:
            return self.reply(b"vary cookie cleared", "text/plain", {"Set-Cookie": name + "=; Max-Age=0"})
        new = options.get("set-vary-value-override-cookie", "")
        vary = cookie[name].value if name in cookie else options.get("vary", "")
        if not all(re.fullmatch("[a-zA-Z0-9*-]{0,128}", v) for v in (new, vary)):
            self.send_error(400)
            return
        if new:
            return self.reply(b"vary cookie set", "text/plain", {"Set-Cookie": name + "=" + new})
        return self.reply(b"vary response", "text/plain", {"Vary": vary} if vary else {})

    def fetch_api(self, name, options):
        if name == "trickle.py":
            try:
                delay = int(options.get("ms", 500))
                count = int(options.get("count", 50))
            except ValueError:
                return self.send_error(400)
            if not 0 <= delay <= 500 or not 0 <= count <= 100 or count * delay > 5000:
                return self.send_error(400)
            time.sleep(delay / 1000)
            self.send_response(200)
            self.send_header("Content-Type", "text/plain")
            self.end_headers()
            time.sleep(delay / 1000)
            for _ in range(count):
                self.wfile.write(b"TEST_TRICKLE\n")
                time.sleep(delay / 1000)
            return
        names = options.get("headers", "").rstrip("|").split("|")
        if not all(re.fullmatch(r"[a-zA-Z0-9_-]{1,96}", n) for n in names):
            return self.send_error(400)
        if name == "echo-header-bytes.py":
            values = [n + ": " + self.headers.get(n, "").encode("latin1").hex() for n in names]
            return self.reply("\n".join(values).encode("ascii"), "text/plain")
        if name == "inspect-headers.py":
            headers = {"x-request-" + n: self.headers[n] for n in names if n in self.headers}
            return self.reply(b"", "text/plain", headers)
        self.send_error(404)

    def request_cache(self, options):
        token = options.get("token")
        if not token or len(self.server.stash) > 256 or any(
                not v.isascii() or not v.isprintable() for v in options.values()):
            return self.send_error(400)
        if "querystate" in options:
            return self.reply(json.dumps(self.server.stash.pop(token, None)).encode(), "text/plain")
        watch = ("If-None-Match", "If-Modified-Since", "Pragma", "Cache-Control")
        recorded = {k: self.headers[k] for k in watch if k in self.headers}
        state = self.server.stash.setdefault(token, [])
        if len(state) >= 64:
            return self.send_error(400)
        state.append({} if "ignore" in options else recorded)
        etag = '"' + options["tag"] + '"' if "tag" in options else None
        date = options.get("date")
        redirect = options.get("redirect")
        if redirect and not any(redirect.startswith(f"http://{host}/") for host in self.server.hosts):
            return self.send_error(400)
        not_modified = (etag and recorded.get("If-None-Match") == etag or
                        date and recorded.get("If-Modified-Since") == date)
        status = 302 if redirect else 304 if not_modified else 200
        data = options.get("content", "").encode("ascii") if status == 200 else b""
        self.send_response(status)
        for k, v in [("Location", redirect), ("ETag", etag), ("Last-Modified", date),
                     ("Expires", options.get("expires")), ("Vary", options.get("vary")),
                     ("Cache-Control", options.get("cache_control"))]:
            if v:
                self.send_header(k, v)
        self.send_header("Access-Control-Allow-Origin", "*")
        if status == 200:
            self.send_header("Content-Type", "text/plain")
        if status != 304:
            self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def streaming(self, name, options):
        # Only the token-based subset used by cache-abort. Bound both
        # storage and transfer time even when a test fails mid-stream.
        state = self.server.stash
        key = options.get("key")
        if name == "stash-take.py" and key:
            value = state.pop(key, None)
            return self.reply(json.dumps(value).encode(), "application/json")
        if name == "stash-put.py" and key and len(state) < 128:
            state[key] = options.get("value", "")
            return self.reply(b"", "text/plain")
        key = options.get("stateKey")
        stop = options.get("abortKey")
        if name != "infinite-slow-response.py" or not key or not stop or len(state) >= 128:
            self.send_error(400)
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/plain")
        self.end_headers()
        self.wfile.write(b"." * 2048)
        state[key] = "open"
        try:
            for _ in range(500):
                if state.pop(stop, None):
                    break
                self.wfile.write(b".")
                time.sleep(0.01)
        finally:
            state[key] = "closed"

    def xhr_method(self):
        if self.server.xhr and self.path.startswith(("/xhr/resources/", "/fetch/api/resources/")):
            return self.do_GET()
        self.send_error(405)

    do_HEAD = do_PUT = do_OPTIONS = do_XMETHOD = do_FOO = do_YO = xhr_method

    def do_POST(self):
        if self.server.xhr:
            return self.xhr_method()
        if self.headers.get("Host") not in self.server.hosts or len(self.path) > 4096:
            self.send_error(400)
            return
        path, _, query = self.path.partition("?")
        self.connection.settimeout(5)
        try:
            if self.server.fetch and path == "/fetch/api/resources/inspect-headers.py":
                length = self.headers.get("Content-Length", "0")
                if not re.fullmatch("[0-9]{1,8}", length) or int(length) > MAX_FILE:
                    self.send_error(413)
                    return
                if int(length):
                    self.rfile.read(int(length))
                options = dict(parse_qsl(query, keep_blank_values=True))
                return self.fetch_api("inspect-headers.py", options)
            # The no-query form of WPT xhr/resources/content.py. Echo bytes
            # actually sent by Ferrum and observed request headers verbatim.
            if self.path != "/xhr/resources/content.py":
                self.send_error(404)
                return
            length = self.headers.get("Content-Length", "")
            mime = self.headers.get("Content-Type", "NO")
            if not re.fullmatch("[0-9]{1,8}", length) or int(length) > MAX_FILE:
                self.send_error(413)
                return
            if not re.fullmatch("[ -~]{1,256}", mime):
                self.send_error(400)
                return
            payload = self.rfile.read(int(length))
            self.reply(payload, "text/plain", {
                "X-Request-Method": self.command,
                "X-Request-Query": "NO",
                "X-Request-Content-Length": length,
                "X-Request-Content-Type": mime,
            })
        except (ConnectionError, TimeoutError):
            pass  # Page aborted a fetch.
        except (ValueError, UnicodeError):
            self.send_error(400)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("prefix", nargs="*")
    parser.add_argument("--root", type=Path, default=ROOT / "target" / "wpt-idb")
    parser.add_argument("--suite", choices=SUITES, default="IndexedDB")
    parser.add_argument("--download", action="store_true")
    parser.add_argument("--runner", type=Path, default=ROOT / "target" / "debug" /
                        "examples" / ("wpt.exe" if os.name == "nt" else "wpt"))
    parser.add_argument("--timeout-ms", type=int, default=30000)
    options = parser.parse_args()
    root = options.root.resolve()
    inputs = fixtures(root, options.download, options.suite)
    args = [str(options.runner.resolve()), str(root), options.suite, *options.prefix]
    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server, tempfile.TemporaryDirectory() as cwd:
        server.inputs = inputs
        server.xhr = options.suite == "xhr"
        server.fetch = options.suite.startswith("fetch/api/")
        server.cache = options.suite == "service-workers/cache-storage"
        server.hosts = {f"{host}:{server.server_port}" for host in ("127.0.0.1", "localhost")}
        server.stash = {}
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            env = dict(os.environ, WPT_LOCAL_PORT=str(server.server_port),
                       WPT_TIMEOUT_MS=str(options.timeout_ms))
            result = subprocess.run(args, env=env, cwd=cwd, capture_output=True)
            sys.stdout.buffer.write(result.stdout)
            sys.stderr.buffer.write(result.stderr)
            passed = failed = missing = 0
            # U+0085/U+2028 in an unescaped JS string are data, not
            # record separators. The runner writes exactly one LF per file.
            for line in result.stdout.decode("utf-8").split("\n"):
                fields = line.split("\t", 2)
                if len(fields) != 3:
                    continue
                try:
                    tests, _ = json.JSONDecoder().raw_decode(fields[-1])
                except ValueError:
                    missing += 1
                    continue
                missing += int(not any(t[0] == "suite" for t in tests))
                passed += sum(t[0] == 0 for t in tests)
                failed += sum(t[0] not in (0, "suite") for t in tests)
            print(f"{passed} subtests passed, {failed} non-passing, {missing} incomplete files", file=sys.stderr)
            return result.returncode or int(bool(failed or missing))
        finally:
            server.shutdown()
            thread.join()


if __name__ == "__main__":
    raise SystemExit(main())
