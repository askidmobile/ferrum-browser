"""Run a repeatable subset of the official Test262 Script and Module tests against Ferrum.

Build with cargo build --locked --example test262. Pass a local copy of
https://codeload.github.com/tc39/test262/zip/e4a5a93b463b02653ce963c58c9fabbfaec528d3
as the first argument. Nothing from the archive is unpacked or executed on
the host. Scripts are evaluated only by the Ferrum worker in a temporary
directory. The runner is diagnostic, not a conformance certificate.
"""
import argparse
import hashlib
from collections import Counter
from pathlib import Path
from urllib.parse import quote
import re
import subprocess
import sys
import tempfile
import zipfile

REVISION = "e4a5a93b463b02653ce963c58c9fabbfaec528d3"
SHA256 = "d751221242b67c4cd7d19c48f0552318bed1727b99251bf30df8a9578940afdd"
PREFIX = f"test262-{REVISION}/"
DEFAULT = (
    "built-ins/Array", "built-ins/Object", "built-ins/String", "built-ins/Map",
    "built-ins/Set", "built-ins/WeakMap", "built-ins/WeakSet", "built-ins/Number",
    "built-ins/Boolean", "built-ins/Math", "built-ins/JSON", "built-ins/RegExp",
    "built-ins/Reflect", "built-ins/Function", "built-ins/Promise",
    "built-ins/Date", "built-ins/Symbol", "built-ins/Error",
    "language/expressions", "language/statements",
)
WORKER = "test262.exe" if sys.platform == "win32" else "test262"
# The host object itself is supported (e.g. detachArrayBuffer.js checks
# its presence). Reject unknown members in tests and helpers alike.
UNSUPPORTED_HOST = re.compile(
    r"\$262\s*\.\s*(?!(?:agent|createRealm|detachArrayBuffer|evalScript|global)\b)\w"
)


def sequence(meta, key):
    # Upstream uses flow-style lists for these fields. Never silently
    # interpret a block sequence or unsupported spelling as an empty list.
    if not re.search(rf"(?m)^{key}:", meta):
        return []
    match = re.search(rf"(?m)^{key}:\s*\[([^\]]*)\]", meta)
    if not match:
        raise ValueError(key)
    return [s.strip().strip("'\"") for s in match[1].split(",") if s.strip()]


def metadata(source, include_async=False, include_modules=False):
    header = re.search(r"(?s)/\*---(.*?)---\*/", source)
    if not header:
        raise ValueError("no metadata")
    # Only normalize the metadata for Python's multiline anchors. The
    # original JS code units, including CR-only source, reach the lexer.
    meta = header[1].replace("\r\n", "\n").replace("\r", "\n")
    flags = set(sequence(meta, "flags"))
    asynchronous = "async" in flags
    module = "module" in flags
    if (module and not include_modules) or (asynchronous and not include_async):
        raise ValueError("async/module/blocking")
    if flags - {"module", "async", "generated", "noStrict", "onlyStrict", "raw", "CanBlockIsFalse", "CanBlockIsTrue", "non-deterministic"}:
        raise ValueError("unsupported flags")
    if len(source) > 256 * 1024:
        raise ValueError("source size")
    if re.search(r"(?m)^negative:", meta):
        try:
            phase = re.search(r"(?m)^\s+phase:\s*(\w+)", meta)[1]
            error = re.search(r"(?m)^\s+type:\s*(\w+)", meta)[1]
        except TypeError:
            raise ValueError("negative metadata") from None
        if phase not in {"parse", "runtime"} and not (module and phase == "resolution"):
            raise ValueError("negative phase")
    else:
        phase, error = "normal", "-"
    modes = ("strict",) if "onlyStrict" in flags else ("default",)
    if not flags & {"raw", "onlyStrict", "noStrict"}:
        modes = ("default", "strict")
    if module:
        modes = ("module",)
    # A parse-negative case never evaluates test or harness code. Generated
    # invalid syntax may still contain $DONE or references to host functions.
    if phase == "parse":
        return phase, error, [], modes
    if UNSUPPORTED_HOST.search(source) or ("$DONE" in source and not asynchronous):
        raise ValueError("host hook")
    includes = [] if "raw" in flags else ["assert.js", "sta.js", *sequence(meta, "includes")]
    if asynchronous:
        if "raw" in flags or phase != "normal":
            raise ValueError("unsupported async mode")
        if "doneprintHandle.js" not in includes:
            includes.append("doneprintHandle.js")
        phase = "async"
    if any(not re.fullmatch(r"[\w.-]+\.js", s, re.ASCII) for s in includes):
        raise ValueError("unsupported include")
    return phase, error, includes, modes


def batch(cases, worker, cwd, headers):
    requested = sorted({name for case in cases for name in case[4]})
    # Virtual test files are supplied as bytes. The worker never opens a
    # path from a script or uses an HTTP fallback for missing modules.
    records = [headers[None]] if any(
        case[1] == "module" or b"import" in case[-1] for case in cases
    ) else []
    for name in requested:
        b = headers[name]
        records.extend((f"include {len(b)} {name}\n".encode(), b))
    for i, case in enumerate(cases):
        path, mode, phase, error, includes, b = case
        names = ",".join(includes) or "-"
        records.extend((f"{i} {len(b)} {phase} {error} {names} {mode} {quote(path)}\n".encode(), b))
    # A synchronous write to a full stdin pipe can prevent Python's
    # Windows communicate() from reaching its timeout. Seekable input lets
    # the parent start waiting immediately. Preserve complete output records
    # even if an expensive case exceeds the wall-clock limit.
    timeout = max(6, len(cases) * max(1, int(worker[1]) / 1_000_000) / 4)
    with (tempfile.TemporaryFile(dir=cwd) as payload,
          tempfile.TemporaryFile(dir=cwd) as results):
        payload.writelines(records)
        payload.seek(0)
        try:
            done = subprocess.run(worker, stdin=payload, stdout=results, cwd=cwd,
                                  stderr=subprocess.PIPE, timeout=timeout)
            if done.returncode == 78:
                raise SystemExit(done.stderr.decode("utf-8", "replace"))
            # Opt-in worker diagnostics (FERRUM_QUICK_COVERAGE summaries) and
            # any other stderr notes must reach the user even on success.
            if done.stderr and done.returncode == 0:
                sys.stderr.buffer.write(done.stderr)
                sys.stderr.flush()
            failure = f"worker exit {done.returncode}"
        except subprocess.TimeoutExpired:
            failure = "worker timeout"
        results.seek(0)
        data = results.read()
    rows = {}
    for raw in data.splitlines():
        key, _, status = raw.partition(b"\t")
        if key.isdigit() and status:
            rows[int(key)] = status.decode("utf-8", "replace")
    for i, case in enumerate(cases):
        if i not in rows:
            # A failed or timed-out process is a failure for the current
            # test. Restart the remaining cases in a fresh worker.
            yield case, failure
            rest = cases[i + 1:]
            if rest:
                yield from batch(rest, worker, cwd, headers)
            return
        yield case, rows[i]


def retry_selection(report, skipped_files):
    # A skipped file has no recorded modes. Recompute them from the archive
    # metadata, including strict-only, noStrict and module restrictions.
    selected = {}
    for line in report:
        fields = line.rstrip("\r\n").split("\t", 2)
        if len(fields) != 3:
            continue
        path, mode, status = fields
        if skipped_files and mode == "skip":
            selected[path] = None
        elif not skipped_files and status == "instruction budget":
            selected.setdefault(path, set()).add(mode)
    return selected


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("--suite", action="append", help="path below test/, repeatable")
    parser.add_argument("--worker", type=Path, default=Path("target/debug/examples") / WORKER)
    parser.add_argument("--out", type=Path, default=Path("target/test262.tsv"))
    parser.add_argument("--limit", type=int)
    retries = parser.add_mutually_exclusive_group()
    retries.add_argument("--retry-budget", type=Path, metavar="TSV",
                         help="retry only modes previously stopped by the instruction budget")
    retries.add_argument("--retry-skipped", type=Path, metavar="TSV",
                         help="retry all applicable modes of files skipped in a previous report")
    parser.add_argument("--include-modules", action="store_true",
                        help="include module-mode tests and their in-memory fixture graph")
    parser.add_argument("--include-async", action="store_true",
                        help="include async scripts and require explicit harness completion")
    parser.add_argument("--steps", type=int, default=1_000_000, help="per-script instruction limit (default 1000000)")
    args = parser.parse_args()
    if not 1 <= args.steps <= 250_000_000:
        parser.error("--steps must be between 1 and 250000000")
    worker = [args.worker.resolve(strict=True), str(args.steps)]
    print("steps", args.steps)
    if hashlib.sha256(args.archive.read_bytes()).hexdigest() != SHA256:
        raise SystemExit("This runner requires the exact documented Test262 revision")
    paths = tuple(p.rstrip("/") for p in (args.suite or DEFAULT))
    retry = None
    report = args.retry_budget or args.retry_skipped
    if report:
        if report.resolve() == args.out.resolve() or (args.out.exists() and report.samefile(args.out)):
            parser.error("choose a separate --out for the retry report")
        with report.open(encoding="utf-8") as previous:
            retry = retry_selection(previous, args.retry_skipped is not None)
        if args.retry_skipped:
            print("retrying", len(retry), "previously skipped files")
        else:
            print("retrying", sum(map(len, retry.values())), "modes stopped by instruction budget")

    counts = Counter()
    skipped = Counter()
    failures = Counter()
    suites = Counter()
    totals = Counter()
    with (zipfile.ZipFile(args.archive) as z,
          tempfile.TemporaryDirectory(prefix="ferrum-262-") as work,
          args.out.open("w", encoding="utf-8", newline="\n") as out):
        def read(path):
            return z.read(PREFIX + path)
        fixtures = bytearray()
        # Cycles may refer back to a sibling test (not itself named
        # _FIXTURE). Keep dependencies inside the pinned virtual archive.
        members = {name[len(PREFIX + "test/"):] for name in z.namelist()
                   if name.startswith(PREFIX + "test/") and not name.endswith("/")}
        mount = {name for name in members if "_FIXTURE" in name}
        for name in sorted(mount):
            if name.endswith(".js"):
                source = read("test/" + name).decode("utf-8", errors="replace")
                for rel in re.findall(r"""['"]\./([^/'"]+\.js)['"]""", source):
                    path = name.rsplit("/", 1)[0] + "/" + rel
                    if path in members:
                        mount.add(path)
        for name in sorted(mount):
            payload = read("test/" + name)
            fixtures.extend(f"fixture {len(payload)} {quote(name)}\n".encode())
            fixtures.extend(payload)
        headers = {None: bytes(fixtures)}
        pending = []
        # Exhaustive Unicode / URI sweeps are kept in individual workers.
        batch_size = 1 if args.steps > 30_000_000 else min(128, max(6, 128_000_000 // args.steps))
        print("path\tmode\tstatus", file=out)

        def flush():
            for case, status in batch(pending, worker, work, headers):
                path, mode = case[:2]
                suite = "/".join(path.split("/")[:2])
                totals[suite] += 1
                counts["modes"] += 1
                if status == "PASS":
                    counts["pass"] += 1
                    suites[suite] += 1
                else:
                    failures[status[:96]] += 1
                print(path, mode, status, sep="\t", file=out)
            pending.clear()
            out.flush()

        for member in sorted(z.namelist()):
            if not member.startswith(PREFIX + "test/") or not member.endswith(".js") or "_FIXTURE" in member:
                continue
            path = member[len(PREFIX + "test/"):]
            if retry is not None and path not in retry:
                continue
            if (args.suite or retry is None) and not any(path == p or path.startswith(p + "/") for p in paths):
                continue
            if args.limit and counts["files"] >= args.limit:
                break
            b = read("test/" + path)
            try:
                phase, error, includes, modes = metadata(b.decode("utf-8"), args.include_async, args.include_modules)
                for name in includes:
                    if name not in headers:
                        headers[name] = read("harness/" + name)
                    if UNSUPPORTED_HOST.search(headers[name].decode("utf-8")):
                        raise ValueError("host hook in harness")
            except (ValueError, KeyError) as exc:
                skipped[str(exc)] += 1
                print(path, "skip", str(exc), sep="\t", file=out)
                continue
            counts["files"] += 1
            for mode in modes:
                if retry is not None and retry[path] is not None and mode not in retry[path]:
                    continue
                payload = b'"use strict";\n' + b if mode == "strict" else b
                pending.append((path, mode, phase, error, includes, payload))
            if len(pending) >= batch_size:
                flush()
        if pending:
            flush()
    for suite in sorted(totals):
        print(f"{suite} {suites[suite]}/{totals[suite]}")
    print(dict(counts), "skipped files", sum(skipped.values()), dict(skipped))
    print("Frequent failures", failures.most_common(8))
    if args.retry_skipped:
        if skipped:
            return 1
        if not args.suite and args.limit is None and counts["files"] != len(retry):
            print("Some previously skipped files were not found in the test archive")
            return 1
    return 0 if counts["pass"] == counts["modes"] and counts["modes"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
