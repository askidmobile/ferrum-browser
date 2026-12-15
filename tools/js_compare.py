"""Compare the same checked JS workloads in Ferrum and an installed Chromium browser.

Build 'cargo build --release --locked --example js_bench' first. All inputs
are local. The browser gets an isolated temporary profile. This measures hot
JS loops, not page rendering, browser startup, or end-to-end site latency.
"""
import argparse
import html
import json
import os
from pathlib import Path
import re
from statistics import median
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
SUFFIX = ".exe" if os.name == "nt" else ""
BENCH = ROOT / "target" / "release" / "examples" / ("js_bench" + SUFFIX)


def run(command, **kwargs):
    proc = subprocess.run(command, capture_output=True, timeout=600,
                          creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0), **kwargs)
    if proc.returncode:
        raise RuntimeError(proc.stderr.decode("utf-8", "replace")[-1800:])
    return proc.stdout.decode("utf-8")


def browser(path, workloads, batch):
    # Each workload runs in a clean Window, using the same global script
    # and numeric result as Ferrum. Do not enable virtual time.
    data = json.dumps(workloads).replace("<", r"\u003c")
    page = """<!doctype html><meta charset="utf-8"><body><script>
    const rows = [];
    for (const [label, setup, source, expected] of WORKLOADS) {
        const doc = document.createElement("iframe");
        document.body.append(doc);
        const execute = doc.contentWindow.eval;
        execute(setup);
        const ms = [];
        for (let t = 0; t < 11; t++) {
            const begin = performance.now();
            for (let i = 0; i < BATCH; i++) {
                const value = execute(source);
                if (value !== expected) throw new Error(label + " checksum " + value);
            }
            const dt = (performance.now() - begin) / BATCH;
            if (t >= 2) ms.push(dt);
        }
        rows.push([label, ms, expected]);
        doc.remove();
    }
    document.body.textContent = JSON.stringify(rows);
    </script>""".replace("BATCH", str(batch)).replace("WORKLOADS", data)
    with tempfile.TemporaryDirectory(prefix="ferrum-js-") as tmp:
        fixture = Path(tmp, "bench.html")
        fixture.write_text(page, encoding="utf-8")
        output = run([path, "--headless", "--user-data-dir=" + str(Path(tmp, "profile")),
                      "--disable-background-networking", "--disable-component-update",
                      "--disable-extensions", "--disable-sync", "--no-default-browser-check",
                      "--no-first-run", "--disable-gpu", "--dump-dom", fixture.as_uri()])
    result = re.search(r"<body>(\[.*?\])</body>", output, re.S)
    if result is None:
        raise RuntimeError("Reference run did not complete the checksum checks")
    return {label: (median(ms), check) for label, ms, check in json.loads(html.unescape(result[1]))}


def ferrum(path, batch):
    output = run([path], env=dict(os.environ, FERRUM_BENCH_BATCH=str(batch)))
    matches = re.findall(r"^(.+?) +median= *([\d.]+)ms .*checksum=([\d.]+)", output, re.M)
    return {label: (float(ms), float(check)) for label, ms, check in matches}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--browser", required=True, type=Path)
    parser.add_argument("--bench", type=Path, default=BENCH)
    parser.add_argument("--before", type=Path, help="Optional earlier build of the same benchmarks")
    parser.add_argument("--batch", type=int, default=8, choices=range(1, 65), metavar="1..64")
    parser.add_argument("--rounds", type=int, default=3, choices=range(1, 12), metavar="1..11")
    args = parser.parse_args()
    workloads = [json.loads(s) for s in run([args.bench, "--workloads"]).splitlines()]
    expected = {k: checksum for k, _, _, checksum in workloads}
    if not expected:
        raise RuntimeError("Missing workloads")
    methods = {
        "Ferrum": lambda: ferrum(args.bench, args.batch),
        "Chrome": lambda: browser(args.browser, workloads, args.batch),
    }
    if args.before:
        methods["before"] = lambda: ferrum(args.before, args.batch)
    values = {m: {k: [] for k in expected} for m in methods}
    order = list(methods)
    for index in range(args.rounds):
        for name in order:
            rows = methods[name]()
            if {k: v[1] for k, v in rows.items()} != expected:
                raise RuntimeError(f"{name}: benchmark inputs or checksums differ")
            for label, (ms, _) in rows.items():
                values[name][label].append(ms)
            print(index + 1, name, *(f"{m[0]:.4f}" for m in rows.values()), flush=True)
        order = order[1:] + order[:1]
    print(f"Median milliseconds per execution, batch={args.batch}, rounds={args.rounds}")
    print("workload", *methods, "checksum", sep="\t")
    for label, checksum in expected.items():
        print(label, *(f"{median(m[label]):.4f}" for m in values.values()), checksum, sep="\t")


if __name__ == "__main__":
    main()
