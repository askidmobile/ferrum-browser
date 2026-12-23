"""Differential bench for the Ferrum execution tiers.

Runs tools/test262.py (or the examples/js_run corpus worker) once per
configured mode, aligns the outcomes by test name and reports any difference
against the reference mode. Modes are name -> environment assignments, so a
future tier plugs in without touching this tool; the reference is the mode
where everything runs through the AST interpreter. The quick bytecode must be
bit for bit identical to the AST path, so every mismatch is a bug in the
faster tier, not a flake. Only worker timeouts and exits depend on machine
load rather than tier semantics; those are labelled `infra` so a rerun can
clear them, while `instruction budget` outcomes must match across modes.

Subcommands:
  test262  run Test262 suites per mode and compare the TSV reports.
  corpus   compare a directory of .js scripts; an optional <name>.out file
           holds the expected first line of the runner output.

Examples:
  python -B -X utf8 tools/js_diff.py test262 <archive.zip> \\
      --worker target/debug/examples/test262.exe --suite language
  python -B -X utf8 tools/js_diff.py corpus qa/diff-corpus \\
      --worker target/debug/examples/js_run.exe
  # A future v2 tier joins the same comparison without code changes here:
  python -B -X utf8 tools/js_diff.py test262 <archive.zip> \\
      --mode off:FERRUM_QUICK_MODE=off \\
      --mode v2:FERRUM_QUICK_MODE=off,FERRUM_V2=on --reference off
"""
import argparse
import os
import re
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
# Outcome kinds that depend on machine load rather than tier semantics.
INFRA = re.compile(r"worker (timeout|exit|interrupt)|runner exit")
DEFAULT_WORKER = "test262.exe" if sys.platform == "win32" else "test262"
DEFAULT_CORPUS_WORKER = "js_run.exe" if sys.platform == "win32" else "js_run"
DEFAULT_MODES = (
    "auto:FERRUM_QUICK_MODE=auto",
    "off:FERRUM_QUICK_MODE=off",
    "force:FERRUM_QUICK_MODE=force",
)


def parse_mode(value):
    """Parse NAME:VAR=VALUE[,VAR=VALUE...] into a (name, env) pair."""
    name, separator, assignments = value.partition(":")
    if not separator or not name.strip():
        raise argparse.ArgumentTypeError("mode must be NAME:VAR=VALUE[,VAR=VALUE...]")
    env = {}
    for part in assignments.split(","):
        var, sign, val = part.partition("=")
        if not sign or not var.strip():
            raise argparse.ArgumentTypeError(f"bad assignment {part!r} in mode {name!r}")
        env[var.strip()] = val
    if not env:
        raise argparse.ArgumentTypeError(f"mode {name!r} has no environment assignments")
    return name.strip(), env


def modes_table(values):
    modes = {}
    for name, env in values:
        if name in modes:
            raise argparse.ArgumentTypeError(f"duplicate mode name {name!r}")
        modes[name] = env
    return modes


def worker_env(assignments, coverage):
    env = dict(os.environ)
    env.update(assignments)
    if coverage:
        env["FERRUM_QUICK_COVERAGE"] = "1"
    return env


def run_test262(name, assignments, args):
    tsv = args.out_dir / f"{name}.tsv"
    # A fatal runner error (bad archive, bad spelling) can exit before the
    # report is opened; a leftover file from an earlier run would then pass
    # the comparison with stale outcomes.
    if tsv.exists():
        tsv.unlink()
    command = [
        sys.executable, "-B", "-X", "utf8", str(REPO / "tools" / "test262.py"),
        str(args.archive), "--worker", str(args.worker.resolve()),
        "--out", str(tsv.resolve()), "--steps", str(args.steps),
    ]
    if args.include_async:
        command.append("--include-async")
    if args.include_modules:
        command.append("--include-modules")
    for suite in args.suite or []:
        command.extend(("--suite", suite))
    if args.limit:
        command.extend(("--limit", str(args.limit)))
    print(f"[js_diff] Test262 mode {name}: {' '.join(command)}", flush=True)
    done = subprocess.run(command, env=worker_env(assignments, args.coverage))
    if done.returncode not in (0, 1):
        raise SystemExit(f"test262.py failed in mode {name} with code {done.returncode}")
    if not tsv.exists():
        raise SystemExit(
            f"test262.py in mode {name} produced no report (exit {done.returncode}); "
            "a comparison would use stale outcomes"
        )
    return read_tsv(tsv)


def read_tsv(path):
    rows = {}
    with path.open(encoding="utf-8") as handle:
        for line in handle:
            fields = line.rstrip("\r\n").split("\t")
            if len(fields) == 3 and fields[0] != "path":
                rows[(fields[0], fields[1])] = fields[2]
    return rows


def compare(reference_rows, rows, modes, label, max_report):
    """Diff every mode against the reference; returns semantic/infra/missing.

    Each reference-versus-mode pair is classified independently: an
    infrastructure failure in one mode must not mask a semantic regression
    found in another mode for the same test.
    """
    keys = set()
    for mode_rows in rows.values():
        keys |= set(mode_rows)
    keys |= set(reference_rows)
    semantic, infra, missing = [], [], []
    for key in sorted(keys):
        reference = reference_rows.get(key)
        for name in modes:
            status = rows[name].get(key)
            if reference is None or status is None:
                missing.append((key, {"reference": reference, name: status}))
                continue
            if status == reference:
                continue
            if INFRA.search(status) or INFRA.search(reference):
                infra.append((key, {"reference": reference, name: status}))
            else:
                semantic.append((key, {"reference": reference, name: status}))
    for entries, kind in ((semantic, "semantic"), (infra, "infra"), (missing, "missing")):
        for key, outcomes in entries[:max_report]:
            detail = " ".join(f"{name}={status}" for name, status in outcomes.items())
            print(f"MISMATCH[{kind}] {label} {key[0]} [{key[1]}]: {detail}")
        if len(entries) > max_report:
            print(f"... {len(entries) - max_report} more {kind} mismatches")
    return semantic, infra, missing


def command_test262(args):
    modes = args.modes
    if args.reference not in modes:
        parser_error(f"--reference {args.reference!r} is not among the selected modes")
    args.out_dir.mkdir(parents=True, exist_ok=True)
    reference_name = args.reference
    reference = run_test262(reference_name, modes[reference_name], args)
    results = {
        name: run_test262(name, assignments, args)
        for name, assignments in modes.items()
        if name != reference_name
    }
    if not results:
        results = {reference_name: reference}
    print_summary(reference_name, reference, results)
    semantic, infra, missing = compare(
        reference, results, [name for name in modes if name != reference_name],
        "test262", args.max_report,
    )
    print(
        f"[js_diff] test262 mismatches vs {reference_name}: "
        f"semantic={len(semantic)} infra={len(infra)} missing={len(missing)}"
    )
    return 1 if (semantic or missing) else 0


def run_corpus(name, assignments, args):
    outcomes = {}
    for script in sorted(args.dir.glob("*.js")):
        done = subprocess.run(
            [str(args.worker.resolve()), str(script), str(args.steps)],
            capture_output=True, text=True, encoding="utf-8", errors="replace",
            env=worker_env(assignments, args.coverage),
        )
        # Exit 78 is the worker's deliberate rejection of a bad mode
        # configuration: fatal, never an infrastructure outcome.
        if done.returncode == 78:
            raise SystemExit(
                f"worker rejected mode {name!r} configuration: {done.stderr.strip()}"
            )
        # Opt-in worker diagnostics (FERRUM_QUICK_COVERAGE summaries).
        if args.coverage and done.returncode == 0 and done.stderr:
            sys.stderr.write(done.stderr)
        lines = done.stdout.splitlines()
        result = lines[0] if lines else ""
        if done.returncode != 0:
            result = f"runner exit {done.returncode}: {result or done.stderr.strip()}"
        outcomes[script.name] = (result, tuple(lines[1:]))
    return outcomes


def parse_tsv_pair(value):
    name, sign, path = value.partition("=")
    if not sign or not name.strip():
        raise argparse.ArgumentTypeError("--tsv must be NAME=PATH")
    return name.strip(), Path(path)


def print_summary(reference_name, reference, results):
    for name in (reference_name, *results):
        rows = reference if name == reference_name else results[name]
        passed = sum(1 for status in rows.values() if status == "PASS")
        print(f"[js_diff] {name}: pass {passed}/{len(rows)}")


def command_compare(args):
    """Compare already produced TSV reports against the reference mode."""
    modes = modes_table(args.tsvs)
    if args.reference not in modes:
        parser_error(f"--reference {args.reference!r} is not among the reports")
    reference = read_tsv(modes.pop(args.reference))
    results = {name: read_tsv(path) for name, path in modes.items()}
    print_summary(args.reference, reference, results)
    semantic, infra, missing = compare(
        reference, results, list(results), "tsv", args.max_report,
    )
    print(
        f"[js_diff] tsv mismatches vs {args.reference}: "
        f"semantic={len(semantic)} infra={len(infra)} missing={len(missing)}"
    )
    return 1 if (semantic or missing) else 0


def command_corpus(args):
    modes = args.modes
    if args.reference not in modes:
        parser_error(f"--reference {args.reference!r} is not among the selected modes")
    reference_name = args.reference
    reference = run_corpus(reference_name, modes[reference_name], args)
    results = {
        name: run_corpus(name, assignments, args)
        for name, assignments in modes.items()
        if name != reference_name
    }
    if not results:
        results = {reference_name: reference}
    names = sorted({key for rows in results.values() for key in rows})
    semantic, infra, missing = [], [], []
    for name in names:
        expected = reference.get(name)
        for mode_name in results:
            got = results[mode_name].get(name)
            if expected is None or got is None:
                missing.append((name, {"reference": expected, mode_name: got}))
                continue
            if got == expected:
                continue
            entry = (name, {"reference": expected, mode_name: got})
            if any(INFRA.search(status) for status, _ in (expected, got)):
                infra.append(entry)
            else:
                semantic.append(entry)
    for entries, kind in ((semantic, "semantic"), (infra, "infra"), (missing, "missing")):
        for name, outcomes in entries[:args.max_report]:
            for mode_name, outcome in outcomes.items():
                status = outcome[0] if isinstance(outcome, tuple) else outcome
                logs = outcome[1] if isinstance(outcome, tuple) else ()
                suffix = f" logs={len(logs)}" if logs else ""
                print(f"MISMATCH[{kind}] corpus {name}: {mode_name}={status}{suffix}")
    expected_fail = 0
    for script in sorted(args.dir.glob("*.js")):
        out_file = script.with_suffix(".out")
        if not out_file.exists():
            continue
        want = out_file.read_text(encoding="utf-8").splitlines()[0].strip()
        for mode_name, rows in {reference_name: reference, **results}.items():
            got = rows[script.name][0]
            if got != want:
                print(
                    f"EXPECTED-FAIL corpus {script.name}: mode {mode_name} "
                    f"want '{want}' got '{got}'"
                )
                expected_fail += 1
    for mode_name in {reference_name, *results}:
        rows = reference if mode_name == reference_name else results[mode_name]
        passed = sum(1 for result, _ in rows.values() if result.startswith("ok"))
        print(f"[js_diff] {mode_name}: ok {passed}/{len(rows)}")
    print(
        f"[js_diff] corpus scripts={len(names)} mismatches vs {reference_name}: "
        f"semantic={len(semantic)} infra={len(infra)} missing={len(missing)} "
        f"expected-fail={expected_fail}"
    )
    return 1 if (semantic or missing or expected_fail) else 0


def parser_error(message):
    raise SystemExit(f"js_diff: {message}")


def add_common_arguments(parser):
    parser.add_argument(
        "--mode", dest="modes", type=parse_mode, action="append",
        metavar="NAME:VAR=VALUE[,VAR=VALUE...]",
        help="mode definition, repeatable; replaces the default set %s"
             % " ".join(DEFAULT_MODES),
    )
    parser.add_argument("--reference", default="off",
                        help="name of the AST reference mode (default: off)")
    parser.add_argument("--coverage", action="store_true",
                        help="set FERRUM_QUICK_COVERAGE=1 for the worker summary")
    parser.add_argument("--max-report", type=int, default=50,
                        help="print at most this many mismatches per kind")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="command", required=True)

    test262 = sub.add_parser("test262", help="compare Test262 outcomes per mode")
    test262.add_argument("archive", type=Path, help="pinned Test262 zip")
    test262.add_argument("--worker", type=Path,
                         default=Path("target/debug/examples") / DEFAULT_WORKER)
    test262.add_argument("--suite", action="append", help="path below test/, repeatable")
    test262.add_argument("--out-dir", type=Path, default=Path("target/js-diff"))
    test262.add_argument("--limit", type=int)
    test262.add_argument("--steps", type=int, default=1_000_000)
    test262.add_argument("--include-async", action="store_true")
    test262.add_argument("--include-modules", action="store_true")
    add_common_arguments(test262)
    test262.set_defaults(func=command_test262)

    comp = sub.add_parser("compare", help="compare already produced TSV reports")
    comp.add_argument("--tsv", dest="tsvs", type=parse_tsv_pair, action="append",
                      required=True, metavar="NAME=PATH", help="report, repeatable")
    comp.add_argument("--reference", default="off",
                      help="name of the AST reference mode (default: off)")
    comp.add_argument("--max-report", type=int, default=50,
                      help="print at most this many mismatches per kind")
    comp.set_defaults(func=command_compare)

    corpus = sub.add_parser("corpus", help="compare a directory of .js scripts per mode")
    corpus.add_argument("dir", type=Path,
                        help="directory with scripts and optional .out files")
    corpus.add_argument("--worker", type=Path,
                        default=Path("target/debug/examples") / DEFAULT_CORPUS_WORKER)
    corpus.add_argument("--steps", type=int, default=10_000_000)
    add_common_arguments(corpus)
    corpus.set_defaults(func=command_corpus)

    args = parser.parse_args()
    if hasattr(args, "modes"):
        args.modes = modes_table(
            args.modes if args.modes is not None
            else [parse_mode(value) for value in DEFAULT_MODES]
        )
    if args.command == "test262" and not args.archive.exists():
        parser.error(f"archive not found: {args.archive}")
    if args.command == "corpus" and not args.dir.is_dir():
        parser.error(f"corpus directory not found: {args.dir}")
    return args.func(args)


if __name__ == "__main__":
    raise SystemExit(main())
