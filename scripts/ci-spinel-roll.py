#!/usr/bin/env python3
"""Whether a candidate Spinel may replace the pinned one (.github/spinel-revision)."""

import argparse
import json
import os
import sys
from pathlib import Path

# Not every failure: each one is a compile of minutes on both revisions, and a shard that fails more than this is a broken tree, not a regression to name.
MAX_SUSPECTS = 8
# Not one limit for every shard: a compile is five to fifteen minutes on a runner and aasm's is forty, so fifteen minutes stopped both revisions alike.
MIN_LIMIT = 900
MAX_LIMIT = 3000
UNRECORDED_SECONDS = 600
# Not any growth: a tenth is what one Spinel change has cost before, and smaller steps are read from the pin's commit messages.
WORK_GROWTH_LIMIT = 1.10
REVISIONS = ("candidate", "baseline")
# Not both revisions for every test: a failure the pin shares needs no second candidate run, and a test the deadline cut that passes on the candidate needs no run on the pin.
STEPS = ("failed-on-baseline", "candidate", "unsettled-on-baseline")
HEADINGS = {
    "regressions": "Fail on the candidate, pass on the pinned revision",
    "undetermined": "Not decided",
    "shared": "Fail on both revisions",
    "recovered": "Passed when run again on the candidate",
}


def read_records(path, kind):
    path = Path(path)
    if not path.is_file():
        return []
    records = []
    for line in path.read_text().splitlines():
        try:
            record = json.loads(line)
        except ValueError:
            continue
        if isinstance(record, dict) and record.get("kind") == kind and isinstance(record.get("name"), str):
            records.append(record)
    return records


def outcomes(records):
    seen = {}
    for record in records:
        name = record["name"]
        # Not the last record: a test that failed beside a shared build and passed alone has both, and it passed.
        if record.get("ok") is True:
            seen[name] = "pass"
        elif seen.get(name) != "pass":
            seen[name] = "timeout" if record.get("timed_out") is True or seen.get(name) == "timeout" else "fail"
    return seen


def plan(planned, records, recorded=None, limit=MAX_SUSPECTS):
    seen = outcomes(records)
    failing = [t for t in planned if seen.get(t) != "pass"]
    # Not in the plan's order: a test with an answer is worth a slot before one the deadline kept from finishing.
    failing.sort(key=lambda t: {"fail": 0, "timeout": 1, None: 2}[seen.get(t)])
    chosen, unchecked = failing[:limit], failing[limit:]
    seconds = {r["name"]: r["seconds"] for r in records if isinstance(r.get("seconds"), (int, float))}
    longest = max((seconds.get(t) or (recorded or {}).get(t) or UNRECORDED_SECONDS for t in chosen), default=0)
    return {
        "failed": [t for t in chosen if seen.get(t) == "fail"],
        "unsettled": [t for t in chosen if seen.get(t) != "fail"],
        "unchecked": unchecked,
        "limit": min(max(2 * round(longest), MIN_LIMIT), MAX_LIMIT),
    }


def step_names(summary, step, baseline_records=(), candidate_records=()):
    if step == "failed-on-baseline":
        return summary["failed"]
    if step == "candidate":
        on_baseline = outcomes(baseline_records)
        return summary["unsettled"] + [t for t in summary["failed"] if on_baseline.get(t) == "pass"]
    on_candidate = outcomes(candidate_records)
    return [t for t in summary["unsettled"] if on_candidate.get(t) != "pass"]


def judge(failed_before, on_candidate, on_baseline):
    if on_candidate == "pass":
        return "recovered", ""
    if on_baseline is None:
        return "undetermined", "not run on the pinned revision"
    if failed_before and on_baseline == "fail":
        return "shared", ""
    if on_baseline == "timeout":
        # Not shared: a limit that stops the pinned revision says nothing about either.
        return "undetermined", "stopped at the limit on the pinned revision"
    if on_candidate is None:
        return "undetermined", "not run on the candidate"
    if on_baseline == "pass":
        return "regressions", "stopped at the limit" if on_candidate == "timeout" else "failed"
    return "shared", ""


def shard_verdict(directory, kind, shard):
    found = {key: [] for key in HEADINGS}
    label = f"{kind} shard {shard}"
    summary_path = Path(directory) / f"{kind}-{shard}.json"
    if not summary_path.is_file():
        found["undetermined"].append(f"{label}: no result (the shard did not reach its second run)")
        return found
    summary = json.loads(summary_path.read_text())
    candidate, baseline = (
        outcomes(read_records(Path(directory) / f"{kind}-{shard}-{revision}.jsonl", kind)) for revision in REVISIONS
    )
    for name in summary["failed"] + summary["unsettled"]:
        key, note = judge(name in summary["failed"], candidate.get(name), baseline.get(name))
        found[key].append(f"`{name}` ({label})" + (f": {note}" if note else ""))
    for name in summary["unchecked"]:
        found["undetermined"].append(f"`{name}` ({label}): not run again, more than {MAX_SUSPECTS} failed in this shard")
    return found


def read_work(log):
    units, steps = None, {}
    path = Path(log)
    for line in path.read_text(errors="replace").splitlines() if path.is_file() else []:
        fields = line.split()
        if len(fields) == 2 and fields[0] == "spinel-work:" and fields[1].isdigit():
            units = int(fields[1])
        elif len(fields) == 3 and fields[0] == "spinel-work-step:" and fields[2].isdigit():
            steps[fields[1]] = steps.get(fields[1], 0) + int(fields[2])
    return {"units": units, "steps": steps}


def giga(units):
    return f"{units / 1e9:.2f}G"


def work_verdict(directory):
    path = Path(directory) / "work.json"
    work = json.loads(path.read_text()) if path.is_file() else {}
    candidate, baseline = ((work.get(revision) or {}) for revision in REVISIONS)
    if not candidate.get("units") or not baseline.get("units"):
        missing = " and ".join(name for name, w in (("the candidate", candidate), ("the pinned revision", baseline)) if not w.get("units"))
        return "undetermined", f"compile work on real-blog: not counted on {missing}", ""
    ratio = candidate["units"] / baseline["units"]
    line = f"Compile work on real-blog: {giga(baseline['units'])} to {giga(candidate['units'])} units ({(ratio - 1) * 100:+.1f}%)."
    if ratio <= WORK_GROWTH_LIMIT:
        return None, "", line
    grown = sorted(
        ((candidate["steps"].get(step, 0) - units, step) for step, units in baseline["steps"].items()),
        reverse=True,
    )[:3]
    most = ", ".join(f"{step} +{giga(delta)}" for delta, step in grown if delta > 0)
    return "regressions", f"compile work on real-blog grew {(ratio - 1) * 100:.1f}%" + (f" (most in {most})" if most else ""), line


def verdict(directory, shards, lanes, candidate, baseline):
    found = {key: [] for key in HEADINGS}
    key, note, work_line = work_verdict(directory)
    if key:
        found[key].append(note)
    for lane, result in lanes:
        if result != "success":
            # Not a regression: these lanes have no run on the pinned revision to be compared with.
            found["undetermined"].append(f"{lane}: {result or 'no result'}")
    for kind, shard in shards:
        for key, items in shard_verdict(directory, kind, shard).items():
            found[key].extend(items)
    advance = not found["regressions"] and not found["undetermined"]
    lines = [
        f"## Spinel roll: {'advance' if advance else 'blocked'}",
        "",
        f"Candidate `{candidate}`, pinned `{baseline}` "
        f"([changes](https://github.com/matz/spinel/compare/{baseline}...{candidate})).",
        *(["", work_line] if work_line else []),
    ]
    for key, heading in HEADINGS.items():
        if found[key]:
            lines += ["", f"### {heading}", "", *(f"- {item}" for item in found[key])]
    return {"advance": advance, "candidate": candidate, "baseline": baseline, "work": work_line, **found}, "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    pla = sub.add_parser("plan")
    pla.add_argument("--kind", required=True)
    pla.add_argument("--shard", required=True)
    pla.add_argument("--records", required=True)
    pla.add_argument("--out", required=True)
    nam = sub.add_parser("names")
    nam.add_argument("--summary", required=True)
    nam.add_argument("--step", choices=STEPS, required=True)
    nam.add_argument("--baseline-records")
    nam.add_argument("--candidate-records")
    lim = sub.add_parser("limit")
    lim.add_argument("--summary", required=True)
    sub.add_parser("total")
    wor = sub.add_parser("work")
    wor.add_argument("--candidate-log", required=True)
    wor.add_argument("--baseline-log", required=True)
    wor.add_argument("--out", required=True)
    ver = sub.add_parser("verdict")
    ver.add_argument("--dir", required=True)
    ver.add_argument("--toolchain-shards", type=int, required=True)
    ver.add_argument("--framework-shards", required=True)
    ver.add_argument("--lane", action="append", default=[])
    ver.add_argument("--candidate", required=True)
    ver.add_argument("--baseline", required=True)
    ver.add_argument("--out", required=True)
    args = parser.parse_args()
    if args.command == "plan":
        planned = [line.strip() for line in sys.stdin if line.strip()]
        try:
            recorded = json.loads(os.environ.get("CI_SPINEL_TIMINGS") or "{}").get(args.kind, {})
        except ValueError:
            recorded = {}
        summary = plan(planned, read_records(args.records, args.kind), recorded)
        out = Path(args.out)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps({"kind": args.kind, "shard": args.shard, "planned": planned, **summary}))
        return 0
    if args.command == "total":
        print(len(STEPS) * MAX_LIMIT)
        return 0
    if args.command == "work":
        counted = {"candidate": read_work(args.candidate_log), "baseline": read_work(args.baseline_log)}
        Path(args.out).write_text(json.dumps(counted))
        for revision in REVISIONS:
            print(f"{revision}: {counted[revision]['units']} units")
        return 0
    if args.command in ("names", "limit"):
        summary = json.loads(Path(args.summary).read_text())
        if args.command == "limit":
            print(summary["limit"])
            return 0
        baseline, candidate = (
            read_records(path, summary["kind"]) if path else [] for path in (args.baseline_records, args.candidate_records)
        )
        # Not an empty line for none: the caller would read it as one test with no name.
        if names := step_names(summary, args.step, baseline, candidate):
            print("\n".join(names))
        return 0
    shards = [("toolchain", i) for i in range(args.toolchain_shards)]
    shards += [("framework", shard["shard"]) for shard in json.loads(args.framework_shards)]
    lanes = [tuple(lane.split("=", 1)) for lane in args.lane]
    result, report = verdict(args.dir, shards, lanes, args.candidate, args.baseline)
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    (out / "verdict.json").write_text(json.dumps(result))
    (out / "report.md").write_text(report)
    print(report)
    if path := os.environ.get("GITHUB_OUTPUT"):
        with open(path, "a") as f:
            f.write(f"advance={'true' if result['advance'] else 'false'}\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
