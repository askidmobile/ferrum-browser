"""Compare runtime SIMD with the portable rasterizer, checking every pixel hash.

Run from any working directory with Python 3.10+ and the project toolchain.
No network, browser profiles or external packages are used.
"""
import argparse
import json
from pathlib import Path
import re
import shutil
from statistics import median
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def build(directory, name):
    cmd = ["cargo", "build", "--release", "--locked", "-p", "ferrum_render",
           "--example", "paint_bench", "--message-format=json"]
    if name == "portable":
        cmd += ["--features", "ferrum_platform/portable-pixels"]
    result = subprocess.run(cmd, cwd=ROOT, stdout=subprocess.PIPE, check=True)
    for line in result.stdout.splitlines():
        item = json.loads(line)
        path = item.get("executable")
        if path and item["target"]["name"] == "paint_bench":
            return shutil.copy2(path, directory / (name + Path(path).suffix))
    raise RuntimeError("Cargo did not report a paint_bench executable")


def measure(path):
    output = subprocess.check_output([path], cwd=ROOT, timeout=120, text=True)
    backend = re.search(r"^Backend (\w+)", output, flags=re.M)[1]
    records = re.findall(r"^(.+?) +median +([\d.]+) ms p90 +[\d.]+ ms pixels ([\da-f]{16})",
                         output, flags=re.M)
    if not records:
        raise RuntimeError(output)
    return backend, {key: float(t) for key, t, _ in records}, {key: h for key, _, h in records}


def compare(directory, rounds):
    executables = {k: build(directory, k) for k in ("portable", "native")}
    baseline = None
    results = {k: [] for k in executables}
    backends = {}
    for index in range(rounds):
        order = list(executables)
        if index % 2:
            order.reverse()
        for name in order:
            backend, samples, hashes = measure(executables[name])
            if name == "portable" and backend != name:
                raise RuntimeError("Portable backend unexpectedly enabled a SIMD kernel")
            if baseline is None:
                baseline = hashes
            if hashes != baseline:
                raise RuntimeError(f"{name} produced different pixels: {hashes} vs {baseline}")
            results[name].append(samples)
            backends[name] = backend
            print(index + 1, name, backend, *samples.values(), flush=True)
    print("Median milliseconds per frame (lower is faster)")
    print("workload", "portable", "native (" + backends["native"] + ")", "speedup", "pixels", sep="\t")
    for label, digest in baseline.items():
        p, n = (median(r[label] for r in results[k]) for k in ("portable", "native"))
        print(label, f"{p:.3f}", f"{n:.3f}", f"{p/n:.2f}" if n else "-", digest, sep="\t")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rounds", type=int, choices=range(1, 16), default=3, metavar="1..15")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="ferrum-paint-") as tmp:
        compare(Path(tmp), args.rounds)
