#!/usr/bin/env python3
"""The Spinel tests of tests/emit_and_run: which they are, how they are split, and what a run of them says."""

import argparse
import json
import re
import shutil
import sys
from pathlib import Path

# Not "Spinel" anywhere in the reason: a `fork spec: …` is a note of what does not work yet, and fails by design.
NEEDS_SPINEL = re.compile(r'#\[ignore = "requires (?:the Spinel toolchain|the native Spinel compiler|spin and spinel)[^"]*"\]\s*(?:#\[[^\]]*\]\s*)*fn (\w+)')
# Not yet: a spin build of the whole tree for each of these takes longer than a job may.
TOO_LONG = re.compile(r"^devise")
SHOWN = 12


def named(tests):
    names = set()
    for path in [tests / "emit_and_run.rs", *sorted((tests / "emit_and_run").rglob("*.rs"))]:
        names.update(NEEDS_SPINEL.findall(path.read_text()))
    return names


def select(args):
    names = named(Path(args.tests))
    listed = [line.removesuffix(": test") for line in sys.stdin.read().splitlines() if line.endswith(": test")]
    chosen = [t for t in listed if t.rsplit("::", 1)[-1] in names and not TOO_LONG.match(t) and not t.startswith("spinel_bundle_")]
    # Not an empty list: a changed wording of the reason would pass having run nothing.
    if len(chosen) < 100:
        sys.exit(f"only {len(chosen)} Spinel tests of {len(names)} named were found")
    print("\n".join(chosen))


def shard(args):
    tests = Path(args.plan, "tests.txt").read_text().split()
    units = [[t for t in unit if t in tests] for unit in json.loads(Path(args.plan, "bundle-plan.json").read_text())]
    shared = {t for unit in units for t in unit}
    # Not by the number of tests: a build costs about ten runs.
    jobs = sorted([u for u in units if u] + [[t] for t in tests if t not in shared], key=lambda job: (-(10 + len(job)), job))
    loads, mine = [0] * args.of, []
    for job in jobs:
        at = loads.index(min(loads))
        loads[at] += 10 + len(job)
        if at == args.shard:
            mine.append(job)
    out = Path(args.out)
    (out / "cases").mkdir(parents=True)
    (out / "shared.txt").write_text("".join(f"{t}\n" for job in mine for t in job if t in shared))
    (out / "alone.txt").write_text("".join(f"{t}\n" for job in mine for t in job if t not in shared))
    names = {t for job in mine for t in job}
    for case in Path(args.plan, "bundle-all").glob("*.json"):
        if json.loads(case.read_text()).get("test") in names:
            shutil.copy(case, out / "cases" / case.name)
    print(f"{len(names)} tests in {len(mine)} builds")


def said(log):
    if not log.exists():
        return ""
    lines = [line.strip() for line in log.read_text(errors="replace").splitlines()]
    for mark in ("=== stderr ===", "analysis or emit reports errors"):
        at = next((i for i, line in enumerate(lines) if line.startswith(mark)), None)
        if at is not None:
            return next((line for line in lines[at + 1 :] if line and not line.startswith(("warning:", "spinel: runtime/"))), "")[:300]
    return next((lines[i + 1] for i, line in enumerate(lines[:-1]) if " panicked at " in line), "")[:300]


def report(args):
    planned = Path(args.plan, "tests.txt").read_text().split()
    ran = {}
    for results in sorted(Path(args.results).glob("*/results.txt")):
        for line in results.read_text().splitlines():
            code, _seconds, name = line.split(" ", 2)
            ran[name] = (code, results.parent / f"{name.replace(':', '_')}.log")
    failed = {name: log for name, (code, log) in ran.items() if code not in ("0", "124")}
    unfinished = [t for t in planned if ran.get(t, ("124",))[0] == "124"]
    out = [f"{len(ran) - len(failed) - sum(c == '124' for c, _ in ran.values())} of {len(planned)} passed at `{args.head}` with Spinel `{args.pin}` ({args.run})."]
    if failed:
        out += ["", f"## {len(failed)} fail", ""]
        for name, log in sorted(failed.items()):
            text = said(log).replace("`", "'")
            out.append(f"- `{name}`" + (f": `{text}`" if text else ""))
    if unfinished:
        more = f" and {len(unfinished) - SHOWN} more" if len(unfinished) > SHOWN else ""
        out += ["", f"{len(unfinished)} did not finish: " + ", ".join(f"`{t}`" for t in unfinished[:SHOWN]) + more + "."]
    Path(args.out).write_text("\n".join(out) + "\n")
    # Not "passes" where a shard was lost: what it held is unknown.
    print("fails" if failed else "unknown" if unfinished else "passes")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(required=True)
    command = commands.add_parser("select", help="libtest's --ignored --list on stdin, the tests to run on stdout")
    command.add_argument("--tests", default="tests")
    command.set_defaults(call=select)
    command = commands.add_parser("shard")
    command.add_argument("--plan", required=True)
    command.add_argument("--shard", type=int, required=True)
    command.add_argument("--of", type=int, required=True)
    command.add_argument("--out", required=True)
    command.set_defaults(call=shard)
    command = commands.add_parser("report")
    for name in ("plan", "results", "head", "pin", "run", "out"):
        command.add_argument(f"--{name}", required=True)
    command.set_defaults(call=report)
    args = parser.parse_args()
    args.call(args)


if __name__ == "__main__":
    main()
