#!/usr/bin/env python3
"""Whether a candidate Spinel may replace the pinned one (.github/spinel-revision)."""

import argparse
import datetime as dt
import json
import os
import re
import subprocess
import sys
from pathlib import Path

# Not every failure: each one is a compile of minutes on both revisions, and a shard that fails more than this is a broken tree, not a regression to name.
MAX_SUSPECTS = 8
# Not one limit for every shard: a compile is five to fifteen minutes on a runner and aasm's is forty, so fifteen minutes stopped both revisions alike.
MIN_LIMIT = 900
MAX_LIMIT = 3000
UNRECORDED_SECONDS = 600
# Not any growth: a tenth is what one Spinel change has cost before, and smaller steps are read from the pin's commit messages.
WORK_NOTICE = 1.03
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


STAMP = re.compile(r"^\d{4}-\d\d-\d\dT[\d:.]+Z ")
COLOUR = re.compile(r"\x1b\[[0-9;]*m")
SECOND_RUN = re.compile(r"^(?:##\[group\]|::group::)(?:toolchain|framework) on the (candidate|baseline) \(")


def said_by(log, kind, name, revision=None):
    path = Path(log)
    if not path.is_file():
        return ""
    lines = [STAMP.sub("", COLOUR.sub("", line)) for line in path.read_text(errors="replace").splitlines()]
    if revision:
        # Not the whole log for one revision: the job's own run is the candidate's, and the second runs name theirs.
        ran_on, kept = "candidate", []
        for line in lines:
            ran_on = (SECOND_RUN.match(line) or [None, ran_on])[1]
            if ran_on == revision:
                kept.append(line)
        lines = kept
    # Not the whole log: a shard runs many tests, and another one's refusal would be quoted for this one.
    if kind == "toolchain":
        starts = [i for i, line in enumerate(lines) if line.startswith(f"thread '{name}'")]
        # Not ended by the test's own result: beside other tests it is printed inside the panic's message, before what the program said.
        ends = lambda i: next((j for j in range(i + 1, len(lines)) if lines[j].startswith(("thread '", "test ")) and not lines[j].startswith(f"test {name} ... ")), len(lines))
    else:
        starts = [i for i, line in enumerate(lines) if line.strip() in (f"##[group]{name}", f"::group::{name}")]
        ends = lambda i: next((j for j in range(i + 1, len(lines)) if lines[j].startswith(("##[endgroup]", "::endgroup::"))), len(lines))
    for start in starts:
        # Not a block with nothing of the compiler's in it: a test that failed its own assertion has no sentence to quote.
        if quoted := said_in(lines[start + 1 : ends(start)], last=False):
            return quoted
    return ""


COMPARED = 200


def plain(line):
    # Not every word with a slash in it: `GET /users/new` and `GET /accounts/new` are two failures, and only a file's directory is the run's own.
    # Not to the end either: a quote is cut at 300 characters with its directory still in it, so two runs keep different lengths of one long sentence.
    # Not its numbers: a line added to this repository's runtime moves `relation.rb:4220` to `:4251` and every node after it, and the refusal is the same one.
    return re.sub(r"\d+", "0", re.sub(r"\S*/(?=[\w.+-]+:\d+)", "", line)[:COMPARED])


def both_said(candidate, baseline):
    if not candidate and not baseline:
        return "", False
    # Not compared as written: each run builds in a directory of its own, and its name is in the path.
    if plain(candidate) == plain(baseline):
        return candidate, False
    # Not the candidate's line alone: a failure both share can stop somewhere new on the candidate, and one line hides that.
    return f"on the candidate, {candidate or 'failed'}; on the pinned revision, {baseline or 'failed'}", True


def shard_verdict(directory, kind, shard, logs=None):
    found = {key: [] for key in (*HEADINGS, "changed", "items")}
    label = f"{kind} shard {shard}"
    summary_path = Path(directory) / f"{kind}-{shard}.json"
    if not summary_path.is_file():
        found["undetermined"].append(f"{label}: no result (the shard did not reach its second run)")
        found["items"].append({"key": f"shard:{kind}-{shard}", "heading": "undetermined", "gap": True})
        return found
    summary = json.loads(summary_path.read_text())
    candidate, baseline = (
        outcomes(read_records(Path(directory) / f"{kind}-{shard}-{revision}.jsonl", kind)) for revision in REVISIONS
    )
    for name in summary["failed"] + summary["unsettled"]:
        key, note = judge(name in summary["failed"], candidate.get(name), baseline.get(name))
        # Not the name alone: what the compiler refused is what says whether the change is Spinel's to make or this repository's.
        log = Path(logs) / f"{kind}-{shard}.log" if logs else None
        line = ""
        if key == "regressions" and note == "failed" and log and (quoted := said_by(log, kind, name, "candidate")):
            note = line = quoted
        found["items"].append({"key": f"{kind}:{name}", "heading": key, "line": line})
        if key == "shared" and log:
            note, changed = both_said(said_by(log, kind, name, "candidate"), said_by(log, kind, name, "baseline"))
            if changed:
                found["changed"].append(f"`{name}` ({label}): {note}")
        found[key].append(f"`{name}` ({label})" + (f": {note}" if note else ""))
    for name in summary["unchecked"]:
        found["undetermined"].append(f"`{name}` ({label}): not run again, more than {MAX_SUSPECTS} failed in this shard")
        found["items"].append({"key": f"{kind}:{name}", "heading": "undetermined", "line": ""})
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
    # Not held by it: nothing ships without its signatures. Said, since a test that compiles without them takes this much longer.
    bare = [((work.get("bare") or {}).get(revision) or {}).get("units") for revision in REVISIONS]
    if all(bare):
        line += f" Without its signatures: {giga(bare[1])} to {giga(bare[0])} units ({(bare[0] / bare[1] - 1) * 100:+.1f}%)."
    if ratio <= WORK_GROWTH_LIMIT:
        return None, "", line
    most = work_most(candidate, baseline)
    return "regressions", f"compile work on real-blog grew {(ratio - 1) * 100:.1f}%" + (f" (most in {most})" if most else ""), line


def work_most(candidate, baseline):
    # Not the named steps alone: they count under half of the work, and a growth of 2.58G once showed as three steps of 0.02G
    # while the steps' own sum fell. What no step counts is one more row, and a step only one revision names is one too.
    steps = {*baseline["steps"], *candidate["steps"]}
    uncounted = lambda work: work["units"] - sum(work["steps"].values())
    grown = sorted(
        [
            *((candidate["steps"].get(step, 0) - baseline["steps"].get(step, 0), step) for step in steps),
            (uncounted(candidate) - uncounted(baseline), "what no step counts"),
        ],
        reverse=True,
    )[:3]
    return ", ".join(f"{step} +{giga(delta)}" for delta, step in grown if delta > 0)


def work_units(directory):
    path = Path(directory) / "work.json"
    work = json.loads(path.read_text()) if path.is_file() else {}
    return (work.get("candidate") or {}).get("units") or None


def work_grew(directory):
    path = Path(directory) / "work.json"
    work = json.loads(path.read_text()) if path.is_file() else {}
    candidate, baseline = ((work.get(revision) or {}) for revision in REVISIONS)
    if not candidate.get("units") or not baseline.get("units") or candidate["units"] / baseline["units"] < WORK_NOTICE:
        return None
    return {"percent": round((candidate["units"] / baseline["units"] - 1) * 100, 1), "most": work_most(candidate, baseline)}


def said(log):
    path = Path(log)
    return said_in(path.read_text(errors="replace").splitlines() if path.is_file() else [])


# Not any line with "error" in it: a test's own assertion prints what it expected, and a response body may hold the word.
TOOL_ERROR = re.compile(r"^(LLVM ERROR|error:|fatal error:)|\b(clang|gcc|cc|cc1|ld|collect2)(\+\+)?(-\d+)?: (fatal )?error:|: fatal error: ")


def said_in(lines, last=True):
    # Not the last line: make's own "Error 1" follows the compiler's sentence, which is what says what to change.
    # Not the first line Spinel wrote either: its warnings come before a refusal, and a build that passes prints them too.
    said_lines = [line.strip() for line in lines if "warning:" not in line and "the generated C is kept at" not in line]
    told = [line for line in said_lines if "spinel: " in line]
    at_a_line = [line for line in told if re.search(r"spinel: \S+:\d+: ", line)]
    # Not "spinel: C compilation failed" before it: the C compiler's own line names the Ruby line the C came from.
    c_errors = [line for line in said_lines if re.search(r"\S+:\d+: error: ", line)]
    # Not make's "Error 1", nor Spinel's "C compilation failed" before the C compiler's own word: "LLVM ERROR: out of memory" is the one that says why.
    errors = [line for line in said_lines if TOOL_ERROR.search(line)]
    # Not before the compiler's lines: a program that was built and then failed its tests has none of them, and its first failure is all there is.
    failures = [line for line in said_lines if re.match(r"FAIL \S+#\S+: ", line)]
    # Not left as "failed": a program that raised before any test of its own ran says only this, the exception with its class at the end.
    raised = [line for line in said_lines if re.search(r" \((?:[A-Z]\w*::)*[A-Z]\w*\)$", line)]
    for found in (at_a_line, c_errors, errors, failures, raised, told):
        if found:
            return found[0][:300]
    # Not for a test: its last line is its own, or a warning, and "failed" says more than either.
    if not last:
        return ""
    return (lines[-1].strip()[:300] if lines else "no output")


def read_campfire(directory):
    directory = Path(directory)

    def status(name):
        path = directory / f"{name}.status"
        text = path.read_text().strip() if path.is_file() else ""
        return int(text) if text.lstrip("-").isdigit() else None

    def seconds(name):
        path = directory / f"{name}.seconds"
        text = path.read_text().strip() if path.is_file() else ""
        return int(text) if text.isdigit() else None

    built = {}
    for revision in REVISIONS:
        code = status(revision)
        # Not a failure: timeout(1) ends a build at its limit with 124, or 137 once it has to kill it, and a build that was stopped has not said whether it builds.
        stopped = code in (124, 137)
        built[revision] = None if code is None else {"ok": code == 0, "stopped": stopped, "said": "" if code == 0 else "stopped at the build's limit" if stopped else said(directory / f"{revision}.log")}
    for revision in REVISIONS:
        if built[revision] is not None:
            built[revision]["seconds"] = seconds(revision)
    emitted = status("emit")
    return {"emitted": None if emitted is None else emitted == 0, "emit_said": "" if emitted in (None, 0) else said(directory / "emit.log"), **built}


def campfire_seconds(directory):
    path = Path(directory) / "campfire.json"
    candidate = (json.loads(path.read_text()) if path.is_file() else {}).get("candidate") or {}
    return candidate.get("seconds") if candidate.get("ok") else None


def campfire_verdict(directory):
    return campfire_judged(directory)[:2]


def campfire_ended(logs):
    path = Path(logs) / "campfire-job.json" if logs else None
    try:
        job = json.loads(path.read_text()) if path and path.is_file() and path.read_text().strip() else None
    except ValueError:
        job = None
    if not isinstance(job, dict) or not job.get("conclusion"):
        return ""
    step = next((item for item in job.get("steps") or [] if item.get("conclusion") not in ("success", "skipped", None)), None)
    took = ""
    if step and step.get("started_at") and step.get("completed_at"):
        began, ended = (dt.datetime.fromisoformat(step[key].replace("Z", "+00:00")) for key in ("started_at", "completed_at"))
        took = f" after {round((ended - began).total_seconds() / 60)} min"
    log = Path(logs) / "campfire.log"
    # Not said(): that reads what a compiler says of a test, and a runner that is shut down says it in the job's own error line.
    lines = [line.split("##[error]", 1)[1].strip() for line in log.read_text(errors="replace").splitlines() if "##[error]" in line] if log.is_file() else []
    where = f" in \"{step['name']}\"" if step and step.get("name") else ""
    return f"its job ended as {job['conclusion']}{where}{took}" + (f": {lines[0][:200]}" if lines else "")


def campfire_judged(directory, logs=None):
    path = Path(directory) / "campfire.json"
    if not path.is_file():
        # Not the bare "no result": a runner shut down 48 minutes into the build left no artifact, and the issue did not say the job had died (2026-12-29).
        ended = campfire_ended(logs)
        return "undetermined", "Campfire's build: no result" + (f", {ended}" if ended else ""), False
    built = json.loads(path.read_text())
    if built.get("emitted") is None:
        return "undetermined", "Campfire's build: the emit left no result", False
    if built["emitted"] is not True:
        # Not the candidate's: the tree is roundhouse's to emit, before either compiler reads it.
        return "shared", f"Campfire was not emitted, so neither revision built it: {built.get('emit_said') or 'no result'}", False
    candidate, baseline = built.get("candidate"), built.get("baseline")
    if candidate is None:
        return "undetermined", "Campfire's build: no result on the candidate", False
    if candidate["ok"]:
        return None, "", False
    # Not shared: a pinned revision's build that was stopped, or never ran, has not shown that it fails too.
    if baseline is None or baseline.get("stopped"):
        why = "was not built" if baseline is None else "was stopped at the build's limit"
        return "undetermined", f"Campfire does not build on the candidate, and {why} on the pinned revision: {candidate['said']}", False
    if baseline["ok"]:
        return "regressions", f"Campfire's build: {candidate['said']}", False
    note, changed = both_said(candidate["said"], baseline.get("said") or "")
    return "shared", f"Campfire's build: {note}", changed


def verdict(directory, shards, lanes, candidate, baseline, campfire=False, logs=None):
    found = {key: [] for key in (*HEADINGS, "changed", "items")}
    key, note, work_line = work_verdict(directory)
    if key:
        found[key].append(note)
        found["items"].append({"key": "work", "heading": key, "line": ""})
    # Not in every verdict: a roll before this job existed, and the tests of the rest, have no Campfire build to read.
    if campfire:
        # Not only pass or fail: Campfire's compile grew by half between two candidates that both built it, and nothing said so.
        took = campfire_seconds(directory)
        if took:
            work_line = f"{work_line} Campfire built in {round(took / 60)} min on the candidate.".strip()
        key, note, changed = campfire_judged(directory, logs)
        if key:
            found[key].append(note)
            # Not without a sentence where the build was stopped: the issue went on quoting a refusal that was fixed, under a build its limit had stopped (2026-12-29).
            found["items"].append({"key": "campfire", "heading": key, "line": "" if key != "regressions" else note.removeprefix("Campfire's build: ")})
        if changed:
            found["changed"].append(note)
    for lane, result in lanes:
        if result != "success":
            # Not a regression: these lanes have no run on the pinned revision to be compared with.
            found["undetermined"].append(f"{lane}: {result or 'no result'}")
            found["items"].append({"key": f"lane:{lane}", "heading": "undetermined", "gap": True})
    for kind, shard in shards:
        for key, items in shard_verdict(directory, kind, shard, logs).items():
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
    return {"advance": advance, "candidate": candidate, "baseline": baseline, "work": work_line, "grew": work_grew(directory), "units": work_units(directory), **found}, "\n".join(lines) + "\n"


STARTS = re.compile(r"<!-- spinel-roll-starts: (.*?) -->", re.S)
KEPT_STARTS = 3
NAMED_TESTS = 12
ISSUE_CHARACTERS = 60000
KEPT_CHARACTERS = 20000
ITEM_CHARACTERS = 400
# Not every commit of every range: an issue's body ends at 65,536 characters, and the state the next roll reads is its last line.
SHOWN_COMMITS = 150
LISTED_RANGES = 3


def read_starts(body, baseline):
    found = STARTS.search(body or "")
    try:
        state = json.loads(found[1]) if found else {}
    except ValueError:
        state = {}
    # Not the starts kept under another pin: each range in them lies between two of that pin's rolls.
    if not isinstance(state, dict) or state.get("pin") != baseline:
        state = {}
    try:
        words = state.get("words") or []
        unknown = {key: words[at] for key, at in (state.get("unknown") or {}).items()}
        starts = {
            key: [{"good": words[good], "bad": words[bad], "line": words[line] if line >= 0 else "", "seen": words[seen]} for good, bad, line, seen in kept]
            for key, kept in (state.get("starts") or {}).items()
        }
    except (IndexError, TypeError, ValueError):
        return {"pin": baseline, "whole": baseline, "unknown": {}, "starts": {}, "light": None, "last": None}
    return {"pin": baseline, "whole": state.get("whole") or baseline, "unknown": unknown, "starts": starts, **{key: counted(state.get(key)) for key in ("light", "last")}}


def counted(kept):
    # (units, the candidate they were counted on), or nothing where the issue holds something else
    if isinstance(kept, list) and len(kept) == 2 and isinstance(kept[0], int) and kept[0] > 0 and isinstance(kept[1], str):
        return {"units": kept[0], "at": kept[1]}
    return None


def kept_starts(state):
    # Not each test's commits and sentence spelled out: a Spinel that breaks every test gives hundreds of entries with the same three, and an issue's body ends at 65,536 characters.
    def written(unknown, starts):
        words, said = [], {}

        def at(word):
            if word not in words:
                words.append(word)
            return words.index(word)

        def at_line(line):
            # Not a word for each directory: fifty tests stopped by one sentence built it under fifty directories.
            if not line:
                return -1
            if plain(line) not in said:
                said[plain(line)] = at(line)
            return said[plain(line)]

        kept = {
            "starts": {key: [[at(e["good"]), at(e["bad"]), at_line(e["line"]), at(e["seen"])] for e in entries] for key, entries in starts.items()},
            "unknown": {key: at(good) for key, good in unknown.items()},
        }
        work = {key: [state[key]["units"], state[key]["at"]] for key in ("light", "last") if state.get(key)}
        return json.dumps({"pin": state["pin"], "whole": state["whole"], "words": words, **kept, **work}, separators=(",", ":")).replace("-->", "--\\u003e")

    for unknown, starts in ((state["unknown"], state["starts"]), ({}, state["starts"]), ({}, {})):
        text = written(unknown, starts)
        # Not past the room left for it: what does not fit starts again from the last whole roll, which is wider and still true.
        if len(text) <= KEPT_CHARACTERS:
            break
    return text


def next_starts(state, result):
    candidate, items = result["candidate"], result.get("items", [])
    gap = any(item.get("gap") for item in items)
    starts, unknown = {}, {}
    for item in items:
        key = item["key"]
        if item.get("gap"):
            continue
        if item["heading"] == "regressions":
            kept, line = [dict(entry) for entry in state["starts"].get(key, [])], item.get("line", "")
            # Not every entry an issue holds: one written while numbers counted as a change has the same sentence twice, and the first is where it started.
            kept = [entry for at, entry in enumerate(kept) if at == 0 or not entry["line"] or plain(entry["line"]) != plain(kept[at - 1]["line"])]
            if not kept:
                # Not from the pin: the roll before this one ran the test on its candidate and did not hold it.
                kept = [{"good": state["unknown"].get(key, state["whole"]), "bad": candidate, "line": line, "seen": candidate}]
            elif line and kept[-1]["line"] and plain(line) != plain(kept[-1]["line"]):
                # Not the first range again: a new sentence is a second stop, and it began after the roll that last quoted the old one.
                kept.append({"good": kept[-1]["seen"], "bad": candidate, "line": line, "seen": candidate})
                kept = kept[:1] + kept[1:][1 - KEPT_STARTS :]
            elif line or not kept[-1]["line"]:
                kept[-1].update(line=kept[-1]["line"] or line, seen=candidate)
            starts[key] = kept
        elif item["heading"] == "undetermined":
            if key in state["starts"]:
                starts[key] = state["starts"][key]
            else:
                unknown[key] = state["unknown"].get(key, state["whole"])
    if gap:
        # Not dropped: a shard without a result names none of its tests, and theirs would start again from a wider range.
        # Not one this roll named either: a test it found recovered, or failing on both revisions, was decided.
        named = {item["key"] for item in items}
        for key, kept in state["starts"].items():
            if key not in named:
                starts[key] = kept
        for key, good in state["unknown"].items():
            if key not in named:
                unknown[key] = good
    # Not the roll before alone: four rolls of 1 to 4% each were 11% together, and none of them was a step worth a line.
    units, light = result.get("units"), state.get("light")
    last = {"units": units, "at": candidate} if units else None
    if last and (not light or units < light["units"]):
        light = last
    return {"pin": state["pin"], "whole": state["whole"] if gap else candidate, "unknown": unknown, "starts": starts, "light": light, "last": last}


def spinel_commits(good, bad):
    # Not the merges: "Merge branch 'x'" names a branch, and the commits under it say what changed.
    query = '.commits[] | select((.parents | length) == 1) | "\\(.sha[0:10]) \\(.commit.message | split("\\n")[0])"'
    try:
        done = subprocess.run(
            ["gh", "api", f"repos/matz/spinel/compare/{good}...{bad}?per_page=100", "--paginate", "--jq", query],
            capture_output=True, text=True, timeout=120,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    return [line for line in done.stdout.splitlines() if line.strip()] if done.returncode == 0 else None


def starts_report(state, commits=spinel_commits):
    groups = {}
    for key, kept in state["starts"].items():
        kind, _, name = key.partition(":")
        label = {"campfire": "Campfire's build", "work": "compile work on real-blog"}.get(key) or f"`{name}` ({kind})"
        for entry in kept:
            groups.setdefault((entry["good"], entry["bad"]), {}).setdefault(plain(entry["line"]), []).append((label, entry["line"]))
    lines = []
    if groups:
        lines += ["", "### Where each failure starts", "", "The roll that first saw it, and the roll before: the commit is among those between the two."]
    for nth, ((good, bad), said) in enumerate(groups.items()):
        lines += ["", f"#### `{good[:10]}...{bad[:10]}` ([compare](https://github.com/matz/spinel/compare/{good}...{bad}))", ""]
        for labelled in said.values():
            line, labels = labelled[0][1], [label for label, _ in labelled]
            if len(labels) == 1:
                lines.append(f"- {labels[0]}" + (f": {line}" if line else ""))
                continue
            # Not a line each: one sentence that stops fifty tests is one finding, and fifty copies of it bury the others.
            more = f", and {len(labels) - NAMED_TESTS} more" if len(labels) > NAMED_TESTS else ""
            lines.append(f"- {len(labels)} tests" + (f": {line}" if line else ", with no sentence quoted"))
            lines.append(f"  - {', '.join(labels[:NAMED_TESTS])}{more}")
        listed = commits(good, bad) if nth < LISTED_RANGES else None
        if listed:
            more = [f"- and {len(listed) - SHOWN_COMMITS} more"] if len(listed) > SHOWN_COMMITS else []
            shown = [f"- `{sha}` {subject}" for sha, _, subject in (line.partition(" ") for line in listed[:SHOWN_COMMITS])]
            lines += ["", f"<details><summary>{len(listed)} commits</summary>", "", *shown, *more, "", "</details>"]
    light, last = state.get("light"), state.get("last")
    if light and last and last["at"] != light["at"] and last["units"] / light["units"] >= WORK_NOTICE:
        # Not held by it: the pin holds from a tenth over the pinned revision, and this candidate may still be under that.
        lines += [
            "",
            "### Compile work since the lightest candidate",
            "",
            f"Compiling real-blog takes {giga(last['units'])} units on this candidate, {(last['units'] / light['units'] - 1) * 100:.1f}% more than on "
            f"`{light['at'][:10]}` ({giga(light['units'])}), the lightest this pin has been rolled against: "
            f"[the commits between the two](https://github.com/matz/spinel/compare/{light['at']}...{last['at']}).",
        ]
    # Not a file of the run: the next roll is another run, and the issue is what it can read.
    return "\n".join([*lines, "", f"<!-- spinel-roll-starts: {kept_starts(state)} -->", ""])


def fit(text, limit=ISSUE_CHARACTERS):
    # Not the report as written: GitHub refuses a body past 65,536 characters, and the roll would then leave the issue as the roll before wrote it.
    head, mark, tail = text.partition("\n### Where each failure starts")
    if not mark:
        head, mark, tail = text.partition("\n<!-- spinel-roll-starts:")
    blocks = head.split("\n### ")
    for shown in (None, 60, 30, 15, 8, 3):
        fitted = []
        for block in blocks:
            rows = block.split("\n")
            items = [row for row in rows if row.startswith("- ")]
            if shown is not None and len(items) > shown:
                last = max(i for i, row in enumerate(rows) if row.startswith("- "))
                kept = [row for row in rows[: last + 1] if not row.startswith("- ")] + [row[:ITEM_CHARACTERS] for row in items[:shown]]
                rows = kept + [f"- and {len(items) - shown} more: the run's summary names them all"] + rows[last + 1 :]
            fitted.append("\n".join(rows))
        whole = "\n### ".join(fitted) + mark + tail
        if len(whole) <= limit:
            return whole
    return whole[:limit]


def grew_report(result, run, commits=spinel_commits):
    grew = result.get("grew")
    # Not for a roll that holds: its issue already carries the count, and the range there is the failure's.
    if not grew or not result.get("advance"):
        return ""
    candidate, baseline = result["candidate"], result["baseline"]
    lines = [
        f"The pin moved from `{baseline}` to `{candidate}` ([changes](https://github.com/matz/spinel/compare/{baseline}...{candidate})), "
        f"and compiling real-blog takes {grew['percent']}% more work on it.",
        "",
        result.get("work") or "",
        *(["", f"Most in {grew['most']}."] if grew.get("most") else []),
        "",
        # Not from a tenth, where it holds: a change that weighs far more on a larger app has been a few percent here.
        f"Under a tenth, so it did not hold the pin. A roll says so from {round((WORK_NOTICE - 1) * 100)}% up.",
    ]
    listed = commits(baseline, candidate)
    if listed:
        more = [f"- and {len(listed) - SHOWN_COMMITS} more"] if len(listed) > SHOWN_COMMITS else []
        shown = [f"- `{sha}` {subject}" for sha, _, subject in (line.partition(" ") for line in listed[:SHOWN_COMMITS])]
        lines += ["", f"<details><summary>{len(listed)} commits</summary>", "", *shown, *more, "", "</details>"]
    return "\n".join([*lines, "", f"[The run]({run})", ""])


def changed_report(result, run):
    if not result.get("changed"):
        return ""
    candidate, baseline = result["candidate"], result["baseline"]
    return "\n".join(
        [
            f"The pin moved from `{baseline}` to `{candidate}` ([changes](https://github.com/matz/spinel/compare/{baseline}...{candidate})).",
            "",
            "These fail on both revisions, so they did not hold the pin. What each revision says is not the same, though: "
            "the candidate may stop somewhere new, before the failure both share.",
            "",
            *(f"- {item}" for item in result["changed"]),
            "",
            f"[The run]({run})",
            "",
        ]
    )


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
    wor.add_argument("--candidate-bare-log")
    wor.add_argument("--baseline-bare-log")
    wor.add_argument("--out", required=True)
    cam = sub.add_parser("campfire")
    cam.add_argument("--dir", required=True)
    fits = sub.add_parser("fit")
    fits.add_argument("--report", required=True)
    sta = sub.add_parser("starts")
    sta.add_argument("--verdict", required=True)
    sta.add_argument("--previous", required=True)
    sta.add_argument("--baseline", required=True)
    gre = sub.add_parser("grew")
    gre.add_argument("--verdict", required=True)
    gre.add_argument("--run", required=True)
    cha = sub.add_parser("changed")
    cha.add_argument("--verdict", required=True)
    cha.add_argument("--run", required=True)
    ver = sub.add_parser("verdict")
    ver.add_argument("--dir", required=True)
    ver.add_argument("--toolchain-shards", type=int, required=True)
    ver.add_argument("--framework-shards", required=True)
    ver.add_argument("--lane", action="append", default=[])
    ver.add_argument("--campfire", action="store_true")
    ver.add_argument("--logs")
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
        if args.candidate_bare_log and args.baseline_bare_log:
            counted["bare"] = {"candidate": read_work(args.candidate_bare_log), "baseline": read_work(args.baseline_bare_log)}
        Path(args.out).write_text(json.dumps(counted))
        for revision in REVISIONS:
            print(f"{revision}: {counted[revision]['units']} units")
        return 0
    if args.command == "fit":
        sys.stdout.write(fit(Path(args.report).read_text()))
        return 0
    if args.command == "starts":
        previous, path = Path(args.previous), Path(args.verdict)
        state = read_starts(previous.read_text() if previous.is_file() else "", args.baseline)
        # Not started over: a run that ended before its lanes were compared has nothing to add, and the next roll still needs what was kept.
        sys.stdout.write(starts_report(next_starts(state, json.loads(path.read_text())) if path.is_file() else state))
        return 0
    if args.command == "grew":
        path = Path(args.verdict)
        sys.stdout.write(grew_report(json.loads(path.read_text()), args.run) if path.is_file() else "")
        return 0
    if args.command == "changed":
        path = Path(args.verdict)
        sys.stdout.write(changed_report(json.loads(path.read_text()), args.run) if path.is_file() else "")
        return 0
    if args.command == "campfire":
        built = read_campfire(args.dir)
        (Path(args.dir) / "campfire.json").write_text(json.dumps(built))
        print(json.dumps(built))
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
    result, report = verdict(args.dir, shards, lanes, args.candidate, args.baseline, campfire=args.campfire, logs=args.logs)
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
