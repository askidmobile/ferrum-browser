"""Render a pinned set of WPT CSS pages and their references at equal size.

Run python -B tools/css_reftests.py --download after building page_probe.
The optional --chrome path runs the same checks with installed Chrome. No
browser profile is reused. Only verified test HTML, references and assets are
served, on loopback. The same engine renders both documents of each pair.
Install Pillow to measure differences and apply the pinned WPT fuzzy limits.
Without it only byte-identical PNGs pass. Both counts are reported separately.
"""
import argparse
import functools
from hashlib import sha256
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import threading
from urllib.request import urlopen

from wpt import BASE, ROOT, REVISION

try:
    from PIL import Image
except ImportError:
    Image = None


SQUARE = "css/reference/ref-filled-green-100px-square-only.html"
NO_RED = "css/reference/ref-filled-green-100px-square.xht"
GRID = "css/css-grid/"
POSITION = "css/css-position/"
PAIRS = {
    POSITION + "nested-inline-abspos-child.html": SQUARE,
    POSITION + "nested-inline-abspos-child-with-siblings.html": SQUARE,
    POSITION + "position-absolute-dynamic-static-position-inline.html": SQUARE,
    POSITION + "position-absolute-dynamic-static-position-flex.html": NO_RED,
    GRID + "grid-container-as-flex-item-001.html": NO_RED,
    GRID + "grid-item-non-auto-height-stretch-001.html": GRID + "grid-item-non-auto-height-stretch-ref.html",
    **{GRID + name + ".html": GRID + name + "-ref.html" for name in (
        "anonymous-grid-items-002", "grid-calc-margin", "grid-flexible-track-fractional-flex-factor",
        "grid-flexible-track-free-space-distribution",
    )},
}
MODULES = {
    "flexbox": (
        "auto-margins-001", "flex-basis-011", "flexbox-min-width-auto-001",
        "flexbox-min-width-auto-003", "flexbox-with-pseudo-elements-002",
        "flexbox_align-content-spacebetween", "flexbox_align-items-baseline",
        "flexbox_align-self-center", "flexbox_justifycontent-spacebetween-only", "gap-001-ltr",
        "gap-003-ltr",
    ),
    "grid": (
        "grid-flex-spanning-items-001", "min-size-auto-overflow-clip", "grid-overflow-001",
        "nested-grid-item-block-size-001", "child-border-box-and-max-content-001",
    ),
    "inline": (
        "br-line-height", "br-font-size", "br-line-height-zero", "empty-span-size-001",
        "empty-span-height", "empty-text-node-001",
    ),
    "position": (
        "position-absolute-in-inline-005", "position-absolute-in-inline-009",
        "position-absolute-in-inline-012", "position-absolute-large-negative-inset",
        "absolute-pos-box-inside-fixed-pos-box-with-changing-height",
    ),
    "sizing": (
        "block-fit-content-as-initial", "border-box-and-max-content-003",
        "intrinsic-height-abspos-percentage-child", "intrinsic-percent-non-replaced-002",
        "intrinsic-size-min-content-box-sizing",
    ),
    "tables": (
        "table-colspan-percent-auto", "row-margin-border-padding", "zero-rowspan-002",
        "display-contents-001", "border-collapse-rowspan-cell",
    ),
    "transforms": (
        "translate", "transform-matrix-001", "transform-matrix-004", "transform-origin-007",
        "transform-table-001",
    ),
    "overflow": (
        "clip-001", "clip-004", "dynamic-visible-to-clip-002",
        "abspos-shrink-to-fit-with-scrollable-descendant",
        "flex-container-with-scrollable-descendant",
    ),
    "backgrounds": (
        "box-shadow-currentcolor", "background-repeat-space-4", "background-size-cover-003",
    ),
}
for module, cases in MODULES.items():
    for case in cases:
        base = f"css/css-{module}/{case}"
        PAIRS[base + ".html"] = base + "-ref.html"

FILES = set(PAIRS) | set(PAIRS.values()) | {
    "fonts/Ahem.ttf", "fonts/ahem.css",
    "css/css-flexbox/support/flexbox.css",
    "css/css-grid/support/colors-8x16.png",
    "css/support/60x60-green.png",
    "css/css-backgrounds/support/aqua-yellow-32x32.png",
    "images/green-100x50.png",
}


class Handler(SimpleHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        if self.path == "/favicon.ico":
            self.send_response(204)
            self.end_headers()
            return
        if self.path[1:] not in FILES:
            return self.send_error(404)
        super().do_GET()

    def do_HEAD(self):
        self.send_error(405)

    def guess_type(self, path):
        if path.endswith(".xht"):
            return "application/xhtml+xml"
        return super().guess_type(path)


def verify(root, download):
    manifest = Path(__file__).with_name("wpt-css.sha256")
    recorded = {name: digest for digest, name in (
        line.split(maxsplit=1) for line in manifest.read_text(encoding="ascii").splitlines()
    )}
    if recorded.keys() != FILES:
        raise ValueError("CSS test manifest and test list differ")
    for name in sorted(FILES):
        path = root / name
        if not path.is_file() and download:
            with urlopen(BASE + name, timeout=30) as response:
                body = response.read(256 * 1024)
            if sha256(body).hexdigest() != recorded[name]:
                raise ValueError(f"Unexpected contents of {name}")
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(body)
        if not path.is_file() or sha256(path.read_bytes()).hexdigest() != recorded[name]:
            raise ValueError(f"Missing or changed {name} at {REVISION} (use --download)")


def capture(name, args, server, folder, engine, profile):
    url = f"http://127.0.0.1:{server.server_port}/{name}"
    prefix = folder / (engine + "-" + Path(name).stem)
    png = prefix.with_suffix(".png")
    env = {k: v for k, v in os.environ.items() if not k.startswith("FERRUM_PROBE_")}
    if engine == "Chrome":
        cmd = [args.chrome, "--headless", "--no-first-run", "--disable-sync",
               "--disable-background-networking", "--no-default-browser-check",
               "--user-data-dir=" + profile, "--window-size=800,600", "--hide-scrollbars",
               "--virtual-time-budget=1200", "--screenshot=" + str(png), url]
    else:
        env["FERRUM_PROBE_PNG"] = str(prefix)
        cmd = [args.probe, url, "1", "1", "800", "600"]
    result = subprocess.run(cmd, capture_output=True, env=env, timeout=45, check=True,
                            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    if engine != "Chrome":
        log = result.stdout.decode("utf-8", "replace")
        if not all(tag in log for tag in (" pending=0 errors=0 ", " failed=0 ", "first_layout_ms=Some(")):
            raise RuntimeError(f"Failed to finish loading {name}\n{log[:500]}")
        Path(str(prefix) + "-1.png").replace(png)
    if png.stat().st_size < 128:
        raise RuntimeError(f"No screenshot for {name}")
    return sha256(png.read_bytes()).hexdigest()


def limits(path):
    # Only two tests in this manifest declare a tolerance. Never infer
    # tolerance from the reference browser or from a particular run.
    text = path.read_text(encoding="utf-8-sig")
    match = re.search(r'<meta\s+name="fuzzy"\s+content="maxDifference=0-(\d+);\s*totalPixels=0-(\d+)"', text)
    if not match:
        return (0, 0)
    return tuple(map(int, match.groups()))


def pixel_error(actual, reference):
    with Image.open(actual) as a, Image.open(reference) as b:
        if a.size != b.size or a.mode != b.mode or a.mode not in ("RGB", "RGBA"):
            raise ValueError("incompatible PNG dimensions or channels")
        largest = count = 0
        for x, y in zip(a.getdata(), b.getdata()):
            if x != y:
                largest = max(largest, *(abs(i - j) for i, j in zip(x, y)))
                count += 1
        return largest, count


def compare(root, folder, engine, pairs, hashes):
    results, details = {}, {}
    for name, ref in pairs.items():
        if name not in hashes or ref not in hashes:
            results[name] = False
            details[name] = {"error": "capture failed"}
            continue
        maximum, allowed = limits(root / name)
        delta = pixels = 0
        if hashes[name] != hashes[ref]:
            if not Image:
                results[name] = False
                details[name] = {"error": "hash mismatch and Pillow unavailable"}
                continue
            files = [folder / f"{engine}-{Path(item).stem}.png" for item in (name, ref)]
            delta, pixels = pixel_error(*files)
        details[name] = {"maxDifference": delta, "totalPixels": pixels,
                         "limits": [maximum, allowed], "exact": pixels == 0}
        results[name] = delta <= maximum and pixels <= allowed
    return results, details


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--probe", type=Path, default=ROOT / "target" / "release" / "examples" /
                        ("page_probe.exe" if os.name == "nt" else "page_probe"))
    parser.add_argument("--chrome", type=Path)
    parser.add_argument("--root", type=Path, default=ROOT / "target" / ("wpt-css-" + REVISION))
    parser.add_argument("--out", type=Path, default=ROOT / "target" / "css-reftests")
    parser.add_argument("--download", action="store_true")
    parser.add_argument("--match", action="append", help="limit to test paths containing this string")
    args = parser.parse_args()
    pairs = {name: ref for name, ref in PAIRS.items()
             if not args.match or any(part in name for part in args.match)}
    if not pairs:
        parser.error("No test matches --match")
    verify(args.root, args.download)
    folder = args.out.resolve()
    folder.mkdir(parents=True, exist_ok=True)
    results = {}
    details = {}
    handler = functools.partial(Handler, directory=str(args.root))
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            for engine in (["Ferrum", "Chrome"] if args.chrome else ["Ferrum"]):
                with tempfile.TemporaryDirectory(prefix="wpt-compare-") as profile:
                    hashes = {}
                    for name in sorted(set(pairs) | set(pairs.values())):
                        try:
                            hashes[name] = capture(name, args, server, folder, engine, profile)
                        except (RuntimeError, OSError, subprocess.SubprocessError) as exc:
                            print(engine, "ERROR", name, exc, flush=True)
                results[engine], details[engine] = compare(args.root, folder, engine, pairs, hashes)
                for name, ok in results[engine].items():
                    print(engine, "PASS" if ok else "FAIL", name, flush=True)
                exact = sum(row.get("exact", False) for row in details[engine].values())
                print(engine, f"{sum(results[engine].values())}/{len(pairs)} passed, {exact} exact")
        finally:
            server.shutdown()
            thread.join()
    (folder / "results.json").write_text(json.dumps({"revision": REVISION, "results": results, "details": details},
                                                   indent=2), encoding="utf-8")
    return int(any(not all(run.values()) for run in results.values()))


if __name__ == "__main__":
    sys.exit(main())
