"""Compare the same checked JS workloads in Ferrum and an installed Chromium browser.

Build 'cargo build --release --locked --example js_bench' first. All inputs
are local. The browser gets an isolated temporary profile. This measures hot
JS loops, not page rendering, browser startup, or end-to-end site latency.

Workload labels map to groups (numbers, objects, strings, calls, builtins,
typed, syntax, micro, mixed). After the per-workload table the script prints
per-group geometric means of the Ferrum/Chrome time ratio plus an overall
geomean, so engine gates can be checked with a single number per group.
Old workload labels are stable: past runs compare by name.
"""
import argparse
from math import exp, log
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

# Historical labels keep their groups; new workloads extend the map.
GROUPS = {
    "dependent reads": "calls",
    "branching loops": "numbers",
    "nested for-of": "syntax",
    "repeated loops": "numbers",
    "short typed loops": "typed",
    "byte reduction": "numbers",
    "byte stream": "numbers",
    "integer sum": "numbers",
    "indexed ASCII": "strings",
    "append characters": "strings",
    "dense array": "numbers",
    "typed array": "typed",
    "indexed object": "numbers",
    "object literals": "objects",
    "property writes": "numbers",
    "obj field mono": "objects",
    "obj field poly2": "objects",
    "obj field poly5": "objects",
    "obj add fields": "objects",
    "method mono": "calls",
    "method mega": "calls",
    "obj getters": "objects",
    "proto super": "objects",
    "call short fn": "calls",
    "closures": "calls",
    "recursion": "calls",
    "try catch hot": "calls",
    "throw catch": "calls",
    "str concat": "strings",
    "str charcode wide": "strings",
    "str indexof": "strings",
    "str split join": "strings",
    "num to str": "strings",
    "str to num": "strings",
    "regexp exec": "builtins",
    "json small objs": "builtins",
    "map insert get": "builtins",
    "set add has": "builtins",
    "array filter": "builtins",
    "obj array sumfield": "builtins",
    "date utc": "builtins",
    "i32 sum": "typed",
    "f64 sum": "typed",
    "ta mul": "typed",
    "ta threshold": "typed",
    "forof array": "syntax",
    "forof map": "syntax",
    "destructure": "syntax",
    "spread": "syntax",
    "promise await": "micro",
    "page workload": "mixed",
}


def geomean(values):
    return exp(sum(log(v) for v in values) / len(values))


def run(command, **kwargs):
    proc = subprocess.run(command, capture_output=True, timeout=600,
                          creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0), **kwargs)
    if proc.returncode:
        raise RuntimeError(proc.stderr.decode("utf-8", "replace")[-1800:])
    return proc.stdout.decode("utf-8")


def browser(path, workloads, batch):
    # Each workload runs in a clean Window, using the same global script
    # and numeric result as Ferrum. Do not enable virtual time. Evals are
    # awaited so async workloads settle inside the timed window, matching
    # the microtask drain the Ferrum runner performs.
    data = json.dumps(workloads).replace("<", r"\u003c")
    page = """<!doctype html><meta charset="utf-8"><body><script>
    (async () => {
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
                const value = await execute(source);
                if (value !== expected) throw new Error(label + " checksum " + value);
            }
            const dt = (performance.now() - begin) / BATCH;
            if (t >= 2) ms.push(dt);
        }
        rows.push([label, ms, expected]);
        doc.remove();
    }
    document.body.textContent = JSON.stringify(rows);
    })();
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
            if name == "before":
                # A historical binary only shares the workloads that existed
                # at its commit; validate the overlap and ignore the rest.
                unknown = rows.keys() - expected.keys()
                if unknown:
                    raise RuntimeError(f"before: unknown workloads {sorted(unknown)}")
                stale = [k for k, v in rows.items() if v[1] != expected[k]]
                if stale:
                    raise RuntimeError(f"before: checksums differ for {sorted(stale)}")
            elif {k: v[1] for k, v in rows.items()} != expected:
                raise RuntimeError(f"{name}: benchmark inputs or checksums differ")
            for label, (ms, _) in rows.items():
                values[name][label].append(ms)
            print(index + 1, name, *(f"{m[0]:.4f}" for m in rows.values()), flush=True)
        order = order[1:] + order[:1]
    print(f"Median milliseconds per execution, batch={args.batch}, rounds={args.rounds}")
    print("workload", *methods, "checksum", sep="\t")
    for label, checksum in expected.items():
        cells = ["-" if not m[label] else f"{median(m[label]):.4f}" for m in values.values()]
        print(label, *cells, checksum, sep="\t")

    # Geometric means of the Ferrum/Chrome ratio per workload group. A value
    # of 1.0 is parity; 26.0 means Ferrum takes 26 times as long.
    ferrum_ms = {k: median(values["Ferrum"][k]) for k in expected}
    chrome_ms = {k: median(values["Chrome"][k]) for k in expected}
    order = ["numbers", "typed", "objects", "strings", "calls", "builtins",
             "syntax", "micro", "mixed"]
    grouped = {}
    for label in expected:
        grouped.setdefault(GROUPS.get(label, "other"), []).append(label)
    print("group geomean of Ferrum/Chrome ratio (1.0 = parity)")
    print("group", "ferrum_ms", "chrome_ms", "ratio", "count", sep="\t")
    ratios = []
    for group in order + sorted(k for k in grouped if k not in order):
        labels = grouped.get(group)
        if not labels:
            continue
        per = [max(ferrum_ms[l], 1e-3) / max(chrome_ms[l], 1e-3) for l in labels]
        ratios.extend(per)
        f_med = geomean([max(ferrum_ms[l], 1e-3) for l in labels])
        c_med = geomean([max(chrome_ms[l], 1e-3) for l in labels])
        print(group, f"{f_med:.4f}", f"{c_med:.4f}", f"{geomean(per):.2f}", len(labels), sep="\t")
    if ratios:
        print("overall", f"{geomean(ratios):.2f}", len(ratios), sep="\t")


if __name__ == "__main__":
    main()
