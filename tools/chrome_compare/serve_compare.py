"""Local static HTTP server for tracked perf fixtures (stdlib only).

Usage:
  python serve_compare.py [PORT] [PIDFILE] [--root DIR]

URL prefixes:
  /fixtures/ -> <root> (default: <repo>/tools/perf_fixtures)
  /perf/     -> <root>/heavy
  /google/   -> <root>/google
  /wiki/     -> <root>/wikipedia
"""
import argparse
import http.server
from pathlib import Path
import socketserver
import sys
from urllib.parse import unquote, urlsplit

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_ROOT = REPO_ROOT / "tools" / "perf_fixtures"
PREFIX_DIRS = {
    "/fixtures/": "",
    "/perf/": "heavy",
    "/google/": "google",
    "/wiki/": "wikipedia",
}
CONTENT_TYPES = {
    ".html": "text/html; charset=utf-8",
    ".htm": "text/html; charset=utf-8",
    ".css": "text/css; charset=utf-8",
    ".js": "application/javascript; charset=utf-8",
    ".json": "application/json; charset=utf-8",
    ".png": "image/png",
    ".jpg": "image/jpeg",
    ".jpeg": "image/jpeg",
    ".gif": "image/gif",
    ".webp": "image/webp",
    ".svg": "image/svg+xml",
    ".ico": "image/x-icon",
}


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def _resolve(self):
        root = Path(self.server.fixture_root).resolve()
        path = unquote(urlsplit(self.path).path)
        for prefix, subdir in PREFIX_DIRS.items():
            if not path.startswith(prefix):
                continue
            rel = path[len(prefix):].replace("\\", "/")
            parts = [p for p in rel.split("/") if p]
            if any(p in (".", "..") for p in parts):
                return None, 400
            base = root / subdir if subdir else root
            full = base.joinpath(*parts) if parts else base
            try:
                full = full.resolve()
                full.relative_to(root)
            except (OSError, ValueError):
                return None, 400
            if not full.is_file():
                return None, 404
            return full, 200
        return None, 404

    def do_GET(self):
        full, status = self._resolve()
        if full is None:
            self.send_error(status)
            return
        ext = full.suffix.lower()
        ctype = CONTENT_TYPES.get(ext, "application/octet-stream")
        data = full.read_bytes()
        self.send_response(200)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(data)

    def do_HEAD(self):
        full, status = self._resolve()
        if full is None:
            self.send_error(status)
            return
        ext = full.suffix.lower()
        self.send_response(200)
        self.send_header("Content-Type", CONTENT_TYPES.get(ext, "application/octet-stream"))
        self.send_header("Content-Length", str(full.stat().st_size))
        self.end_headers()


class Server(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True
    fixture_root = str(DEFAULT_ROOT)


def make_server(root=None, port=0):
    """Create a bound (not started) fixture HTTP server; returns (server, port)."""
    server = Server(("127.0.0.1", port), Handler)
    server.fixture_root = str(Path(root).resolve() if root else DEFAULT_ROOT)
    return server, server.server_address[1]


def main(argv=None):
    ap = argparse.ArgumentParser(description="Serve tracked perf fixtures over HTTP on 127.0.0.1.")
    ap.add_argument("port", nargs="?", type=int, default=18995)
    ap.add_argument("pidfile", nargs="?", default=None)
    ap.add_argument("--root", default=str(DEFAULT_ROOT), help="Fixtures root (default: tools/perf_fixtures)")
    args = ap.parse_args(argv)
    root = Path(args.root).resolve()
    if not root.is_dir():
        raise SystemExit(f"Fixtures root not found: {root}")
    server, port = make_server(root, args.port)
    if args.pidfile:
        Path(args.pidfile).write_text(str(__import__("os").getpid()), encoding="utf-8")
    print(f"serving {port} root={root}", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()


if __name__ == "__main__":
    sys.exit(main())
