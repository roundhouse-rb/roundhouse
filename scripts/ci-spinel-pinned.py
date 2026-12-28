#!/usr/bin/env python3
"""What a Full validation run's Spinel lanes failed on the pinned Spinel, for the issue that says so."""

import argparse
import importlib.util
import json
import os
import re
import subprocess
import sys
from pathlib import Path

# Not a copy of them: how a shard's records and its log are read is the roll's, and two readers would drift.
_spec = importlib.util.spec_from_file_location("ci_spinel_roll", Path(__file__).with_name("ci-spinel-roll.py"))
roll = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(roll)

TITLE = "Spinel lanes fail on the pinned revision"
STATE = "<!-- spinel-pinned: "
ARTIFACT = re.compile(r"spinel-timings-(toolchain|framework)-(\d+)$")
SHOWN_MERGES = 60
LISTED_RANGES = 3
NAMED_TESTS = 12
SHOWN_SENTENCES = 40
KEPT_CHARACTERS = 20000
NAMED_CHARACTERS = 45000
ISSUE_CHARACTERS = 60000


def read_state(body):
    # Not the first such comment: what the compiler said and a pull request's title are written above the state, and either may hold the marker.
    body = (body or "").rstrip()
    at = body.rfind(STATE)
    try:
        state = json.loads(body[at + len(STATE) : -len(" -->")]) if at >= 0 and body.endswith(" -->") else {}
    except ValueError:
        state = {}
    if not isinstance(state, dict):
        state = {}
    since = {}
    try:
        words = state.get("words") or []
        for key, (good, bad, line, old, new, *more) in (state.get("since") or {}).items():
            since[key] = {"good": words[good] if good >= 0 else "", "bad": words[bad], "line": words[line] if line >= 0 else ""}
            # (the commit of the last run that failed it; an issue written before this was kept has none)
            if more and more[0] >= 0:
                since[key]["seen"] = words[more[0]]
            if old >= 0:
                since[key]["pin_moved"] = [words[old], words[new]]
    except (IndexError, TypeError, ValueError):
        since = {}
    return {"head": state.get("head") or "", "pin": state.get("pin") or "", "since": since, **({"more": True} if state.get("more") is True else {})}


def kept(state):
    # Not each test's commits and sentence spelled out: a merge that breaks every test gives hundreds of entries with the same three, and an issue's body ends at 65,536 characters.
    def written(since, more=False):
        words, said = [], {}

        def at(word):
            if not word:
                return -1
            if word not in words:
                words.append(word)
            return words.index(word)

        def at_line(line):
            if not line:
                return -1
            # Not a word for each directory: fifty tests stopped by one sentence built it under fifty directories.
            if roll.plain(line) not in said:
                said[roll.plain(line)] = at(line)
            return said[roll.plain(line)]

        entries = {key: [at(e.get("good")), at(e["bad"]), at_line(e.get("line")), *map(at, e.get("pin_moved") or ("", "")), at(e.get("seen"))] for key, e in since.items()}
        kept = {"head": state["head"], "pin": state["pin"], "words": words, "since": entries, **({"more": True} if more else {})}
        return json.dumps(kept, separators=(",", ":")).replace("-->", "--\\u003e").replace("<!--", "\\u003c!--")

    more = state.get("more") is True
    text = written(state["since"], more)
    if len(text) <= KEPT_CHARACTERS:
        return text
    # Not the tests' names first: without them a later run that passes what it ran would close the issue over tests it never ran. Their sentences go first.
    text = written({key: dict(entry, line="") for key, entry in state["since"].items()}, more)
    # Not cut where it ends: half a state reads as none. What cannot be named is marked, and the issue is then not closed by a run.
    return text if len(text) <= NAMED_CHARACTERS else written({}, True)


def read_run(directory):
    ran = {}
    for path in sorted(Path(directory).glob("*/*.jsonl")):
        found = ARTIFACT.search(path.parent.name)
        if not found:
            continue
        kind, shard = found[1], found[2]
        for name, outcome in roll.outcomes(roll.read_records(path, kind)).items():
            key = f"{kind}:{name}"
            # Not the last shard's word: a test moved between shards by a rerun has two records, and it passed.
            if ran.get(key, {}).get("outcome") != "pass":
                ran[key] = {"outcome": outcome, "kind": kind, "shard": shard, "name": name}
    return ran


def read_earlier(directory):
    # The runs before this one, newest first, each `<nn>-<commit>` with that run's records under it.
    path = Path(directory) if directory else None
    found = []
    for sub in sorted(path.iterdir()) if path and path.is_dir() else []:
        number, _, commit = sub.name.partition("-")
        if sub.is_dir() and number.isdigit() and commit:
            found.append((commit, read_run(sub)))
    return found


def last_pass(key, earlier):
    for commit, ran in earlier:
        if ran.get(key, {}).get("outcome") == "pass":
            return commit
    return ""


def order(reference, head):
    repository = os.environ.get("GITHUB_REPOSITORY") or "roundhouse-rb/roundhouse"
    try:
        done = subprocess.run(
            ["gh", "api", f"repos/{repository}/compare/{reference}...{head}", "--jq", ".status"], capture_output=True, text=True, timeout=60
        )
    except (OSError, subprocess.SubprocessError):
        return ""
    return done.stdout.strip() if done.returncode == 0 else ""


def stale(state, head, before="", order=order):
    # Not every run in the order it ends: one run again by hand carries an older commit, and would close the issue over a newer failure or set its ranges backwards.
    reference = state["head"] or before
    # Not fresh when GitHub gave no order: an older run would then write over the issue, and the next run asks again.
    return bool(reference) and reference != head and order(reference, head) not in ("ahead", "identical")


def next_state(state, ran, head, pin, before="", logs=None, before_pin="", earlier=None):
    # Not read as a run where everything passed: with no record no Spinel lane ran, and what failed before still does for all this run knows.
    if not ran:
        return state
    since = {}
    for key, test in ran.items():
        if test["outcome"] != "fail":
            continue
        # Not the run before as it is: a test its shard's limit stopped there did not fail and did not pass, and a range from that run
        # named eight merges for a test that had not passed in three runs. The last run with a pass on record is where it starts.
        good = (state["head"] or before) if earlier is None else last_pass(key, earlier)
        entry = dict(state["since"].get(key) or {"good": good, "bad": head, "line": ""})
        # Not the issue's pin alone: with no issue open the run before left none, and its pin is read from its commit.
        pinned_before = state["pin"] or before_pin
        if key not in state["since"] and pinned_before and pinned_before != pin:
            entry["pin_moved"] = [pinned_before, pin]
        log = Path(logs) / f"{test['kind']}-{test['shard']}.log" if logs else None
        entry["line"] = (roll.said_by(log, test["kind"], test["name"]) if log else "") or entry["line"]
        entry["seen"] = head
        since[key] = entry
    for key, entry in state["since"].items():
        # Not dropped: a test the limit stopped, or one whose shard left no record, has not passed.
        if ran.get(key, {}).get("outcome") in (None, "timeout"):
            # Not as if this run failed it: an issue rewritten with this run's commit read as "still failing" for a test two runs never started.
            # (an issue written before this was kept: the run that opened it is the one known to have failed it)
            since[key] = {**entry, "seen": entry.get("seen") or entry["bad"]}
    return {"head": head, "pin": pin, "since": since, **({"more": True} if state.get("more") is True else {})}


def undecided(state):
    return {key for key, entry in state["since"].items() if (entry.get("seen") or state["head"]) != state["head"]}


def merges(good, bad):
    repository = os.environ.get("GITHUB_REPOSITORY") or "roundhouse-rb/roundhouse"
    # Not every commit: a pull request's own commits are in the range too, and its merge is what names it.
    query = (
        '.commits[] | select(.commit.message | startswith("Merge pull request")) '
        '| "\\(.sha[0:10]) \\(.commit.message | split("\\n") | [.[0], (.[2] // "")] | map(select(. != "")) | join(": "))"'
    )
    try:
        done = subprocess.run(
            ["gh", "api", f"repos/{repository}/compare/{good}...{bad}?per_page=100", "--paginate", "--jq", query],
            capture_output=True, text=True, timeout=120,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    return [line for line in done.stdout.splitlines() if line.strip()] if done.returncode == 0 else None


def report(state, run, listed=merges):
    repository = os.environ.get("GITHUB_REPOSITORY") or "roundhouse-rb/roundhouse"
    groups = {}
    unanswered = undecided(state)
    for key, entry in state["since"].items():
        kind, _, name = key.partition(":")
        group = (entry.get("good") or "", entry["bad"], tuple(entry.get("pin_moved") or ()))
        label = f"`{name}` ({kind})" + (f", not answered in this run, last failed at `{entry['seen'][:10]}`" if key in unanswered else "")
        groups.setdefault(group, {}).setdefault(roll.plain(entry.get("line") or ""), []).append((label, entry.get("line") or ""))
    lines = [
        f"## {TITLE}",
        "",
        f"Main `{state['head']}`, Spinel `{state['pin']}`. The compiler does not move between two runs on one pin, "
        "so the merges between the two are where to look first. They are not the only thing that moves: "
        "each run also takes the packages and the runner image of its day. "
        "The Spinel lanes are advisory on main, and the run stays green.",
    ]
    if unanswered:
        lines += [
            "",
            f"{len(unanswered)} of the {len(state['since'])} below got no answer in this run: a shard's limit stopped them, or they left no record. "
            "They are kept as they last failed and marked; this run does not say they still fail.",
        ]
    if kept(state).endswith('"more":true}'):
        lines += ["", "More tests fail than this issue can keep the names of, so a later run does not close it: close it by hand once the lanes pass."]
    for nth, ((good, bad, moved), said) in enumerate(groups.items()):
        if good:
            lines += ["", f"### Since `{good[:10]}...{bad[:10]}` ([compare](https://github.com/{repository}/compare/{good}...{bad}))", ""]
        else:
            lines += ["", f"### Failing at `{bad[:10]}`, with no earlier run on record that passed", "", "The runs before it failed these too, or stopped them at a shard's limit before they answered.", ""]
        for labelled in list(said.values())[:SHOWN_SENTENCES]:
            line, labels = labelled[0][1], [label for label, _ in labelled]
            if len(labels) == 1:
                lines.append(f"- {labels[0]}" + (f": {line}" if line else ""))
                continue
            # Not a line each: one sentence that stops fifty tests is one finding, and fifty copies of it bury the others.
            more = f", and {len(labels) - NAMED_TESTS} more" if len(labels) > NAMED_TESTS else ""
            lines.append(f"- {len(labels)} tests" + (f": {line}" if line else ", with no sentence quoted"))
            lines.append(f"  - {', '.join(labels[:NAMED_TESTS])}{more}")
        if len(said) > SHOWN_SENTENCES:
            lines.append(f"- and {len(said) - SHOWN_SENTENCES} more sentences: the shards' logs have them")
        if moved:
            lines += ["", f"The pin moved in this range, from `{moved[0][:12]}` to `{moved[1][:12]}` ([Spinel's changes](https://github.com/matz/spinel/compare/{moved[0]}...{moved[1]})), so the change may be Spinel's."]
        found = listed(good, bad) if good and nth < LISTED_RANGES else None
        if found:
            more = [f"- and {len(found) - SHOWN_MERGES} more"] if len(found) > SHOWN_MERGES else []
            shown = [f"- `{sha}` {subject}" for sha, _, subject in (line.partition(" ") for line in found[:SHOWN_MERGES])]
            lines += ["", f"<details><summary>{len(found)} merged pull requests</summary>", "", *shown, *more, "", "</details>"]
    tail = "\n".join(["", f"[The run]({run})", "", f"<!-- spinel-pinned: {kept(state)} -->", ""])
    # Not the list of merges before the state: GitHub refuses a body past 65,536 characters, and the next run reads the last line.
    return "\n".join(lines)[: ISSUE_CHARACTERS - len(tail)] + "\n" + tail


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--records", required=True)
    parser.add_argument("--logs")
    parser.add_argument("--previous", required=True)
    parser.add_argument("--head", required=True)
    parser.add_argument("--pin", required=True)
    parser.add_argument("--before", default="")
    parser.add_argument("--before-pin", default="")
    parser.add_argument("--earlier")
    parser.add_argument("--run", required=True)
    parser.add_argument("--out", required=True)
    args = parser.parse_args()
    previous = Path(args.previous)
    state = read_state(previous.read_text() if previous.is_file() else "")
    ran = read_run(args.records)
    old = bool(ran) and stale(state, args.head, args.before)
    if not old:
        state = next_state(state, ran, args.head, args.pin, args.before, args.logs, args.before_pin, read_earlier(args.earlier) if args.earlier else None)
    # Not closed by a run: an issue that could not name every failing test cannot tell whether this run ran them.
    status = "none" if not ran else "stale" if old else "fails" if state["since"] else "kept" if state.get("more") else "passes"
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    (out / "status").write_text(status + "\n")
    (out / "report.md").write_text(report(state, args.run) if status == "fails" else "")
    waiting = len(undecided(state))
    print(f"{status}: {len(ran)} tests ran, {len(state['since']) - waiting} fail on the pinned Spinel, {waiting} kept without an answer")
    return 0


if __name__ == "__main__":
    sys.exit(main())
