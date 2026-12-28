"""What Full validation's Spinel lanes fail on the pinned Spinel, and the issue that says so, without GitHub or a compiler."""

import importlib.util
import json
import os
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).parents[1]
spec = importlib.util.spec_from_file_location("ci_spinel_pinned", ROOT / "scripts/ci-spinel-pinned.py")
pinned = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pinned)

PIN, A, B, C = "9" * 40, "a" * 40, "b" * 40, "c" * 40
AASM = "aasm::fires_natively"
LOG = f"""thread '{AASM}' (7) panicked at tests/spinel_toolchain/aasm.rs:25:5:
spinel: runtime/tep/app.rb:122: warning: uninitialized constant Main
spinel: runtime/i18n_locale.rb:417: a general Array is passed to `decode_opaque_map`'s parameter `cursor`
test {AASM} ... FAILED
"""


def shard(directory, kind, number, records):
    path = Path(directory) / f"spinel-timings-{kind}-{number}"
    path.mkdir(parents=True, exist_ok=True)
    (path / f"{kind}-{number}.jsonl").write_text(
        "".join(json.dumps({"kind": kind, "name": name, "seconds": 1, "ok": ok, **more}) + "\n" for name, ok, more in records)
    )


def executable(path, text):
    path = Path(path)
    path.write_text(text)
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return path


class State(unittest.TestCase):
    def ran(self, *records, kind="toolchain", number=0):
        with tempfile.TemporaryDirectory() as directory:
            shard(directory, kind, number, [(name, ok, more) for name, ok, *rest in records for more in [rest[0] if rest else {}]])
            return pinned.read_run(directory)

    def fresh(self):
        return pinned.read_state("")

    def test_a_failure_starts_after_the_run_before_this_one(self):
        state = pinned.next_state(self.fresh(), self.ran((AASM, False), ("other", True)), B, PIN, before=A)
        self.assertEqual(state["since"], {f"toolchain:{AASM}": {"good": A, "bad": B, "line": "", "seen": B}})
        self.assertEqual((state["head"], state["pin"]), (B, PIN))
        # The range does not grow with the runs that follow, and a second failure starts after the run the issue remembers.
        state = pinned.next_state(state, self.ran((AASM, False), ("other", False)), C, PIN, before="unused")
        self.assertEqual((state["since"][f"toolchain:{AASM}"]["good"], state["since"][f"toolchain:{AASM}"]["bad"]), (A, B))
        self.assertEqual(state["since"]["toolchain:other"], {"good": B, "bad": C, "line": "", "seen": C})
        # What passes again is forgotten.
        state = pinned.next_state(state, self.ran((AASM, True), ("other", False)), "d" * 40, PIN)
        self.assertEqual(list(state["since"]), ["toolchain:other"])

    def test_a_test_the_run_did_not_decide_is_kept(self):
        state = pinned.next_state(self.fresh(), self.ran((AASM, False), ("slow", False)), B, PIN, before=A)
        # Stopped at the limit, or in a shard that left no record: neither has passed.
        later = pinned.next_state(state, self.ran((AASM, False, {"timed_out": True}), ("other", True)), C, PIN)
        self.assertEqual(later["since"], state["since"])
        # A test only the limit ever stopped is not a failure.
        self.assertEqual(pinned.next_state(self.fresh(), self.ran(("slow", False, {"timed_out": True})), B, PIN)["since"], {})
        # A run with no record at all leaves everything as it was.
        self.assertEqual(pinned.next_state(state, {}, C, PIN), state)

    def test_a_test_this_run_did_not_answer_is_not_said_to_fail_in_it(self):
        key = f"toolchain:{AASM}"
        state = pinned.next_state(self.fresh(), self.ran((AASM, False), ("other", False)), B, PIN, before=A)
        # Two runs later neither has started it; the other still fails.
        for head in (C, "d" * 40):
            state = pinned.next_state(state, self.ran(("other", False)), head, PIN)
        self.assertEqual((state["head"], state["since"][key]["seen"], state["since"]["toolchain:other"]["seen"]), ("d" * 40, B, "d" * 40))
        self.assertEqual(pinned.undecided(state), {key})
        report = pinned.report(state, "https://example.com/run", listed=lambda good, bad: None)
        self.assertIn("1 of the 2 below got no answer in this run", report)
        self.assertIn(f"`{AASM}` (toolchain), not answered in this run, last failed at `{B[:10]}`", report)
        self.assertIn("- `other` (toolchain)", report)
        self.assertNotIn("`other` (toolchain), not answered", report)
        # The issue carries it, and a run that fails it again says so plainly.
        again = pinned.read_state(report)
        self.assertEqual(again["since"][key]["seen"], B)
        again = pinned.next_state(again, self.ran((AASM, False), ("other", False)), "e" * 40, PIN)
        self.assertEqual(pinned.undecided(again), set())
        self.assertNotIn("got no answer", pinned.report(again, "https://example.com/run", listed=lambda good, bad: None))
        # An issue written before this was kept takes the commit it was last written for.
        old = pinned.read_state('<!-- spinel-pinned: {"head":"' + B + '","pin":"' + PIN + '","words":["' + A + '","' + B + '"],"since":{"' + key + '":[0,1,-1,-1,-1]}} -->')
        self.assertNotIn("seen", old["since"][key])
        self.assertEqual(pinned.next_state(old, self.ran(("other", True)), C, PIN)["since"][key]["seen"], B)

    def test_a_pin_that_moved_in_the_range_is_said(self):
        state = pinned.next_state(self.fresh(), self.ran(("other", True)), A, "8" * 40)
        state = pinned.next_state(state, self.ran((AASM, False)), B, PIN)
        self.assertEqual(state["since"][f"toolchain:{AASM}"]["pin_moved"], ["8" * 40, PIN])
        # With no issue open, the pin of the run before comes from its commit.
        first = pinned.next_state(self.fresh(), self.ran((AASM, False)), B, PIN, before=A, before_pin="8" * 40)
        self.assertEqual(first["since"][f"toolchain:{AASM}"]["pin_moved"], ["8" * 40, PIN])
        self.assertNotIn("pin_moved", pinned.next_state(self.fresh(), self.ran((AASM, False)), B, PIN, before=A, before_pin=PIN)["since"][f"toolchain:{AASM}"])
        text = pinned.report(state, "https://example.com/run", listed=lambda good, bad: None)
        self.assertIn(f"The pin moved in this range, from `{'8' * 12}` to `{PIN[:12]}`", text)
        # A failure that came with the pin unmoved says nothing of it, also after the pin moves later.
        state = pinned.next_state(pinned.next_state(self.fresh(), self.ran((AASM, False)), A, PIN), self.ran((AASM, False)), B, "7" * 40)
        self.assertNotIn("pin_moved", state["since"][f"toolchain:{AASM}"])

    def test_the_log_gives_what_the_compiler_said_and_the_issue_carries_it(self):
        with tempfile.TemporaryDirectory() as directory:
            directory = Path(directory)
            (directory / "toolchain-0.log").write_text(LOG)
            state = pinned.next_state(self.fresh(), self.ran((AASM, False)), B, PIN, before=A, logs=directory)
            line = "spinel: runtime/i18n_locale.rb:417: a general Array is passed to `decode_opaque_map`'s parameter `cursor`"
            self.assertEqual(state["since"][f"toolchain:{AASM}"]["line"], line)
            text = pinned.report(state, "https://example.com/run", listed=lambda good, bad: ["a7c855e0a7 Merge pull request #3169 from x/y: Support Turbo"])
            self.assertIn(f"### Since `{A[:10]}...{B[:10]}`", text)
            self.assertIn(f"- `{AASM}` (toolchain): {line}", text)
            self.assertIn("<details><summary>1 merged pull requests</summary>", text)
            self.assertIn("- `a7c855e0a7` Merge pull request #3169 from x/y: Support Turbo", text)
            self.assertEqual(pinned.read_state(text), state)
            # A later run without the log keeps the sentence the issue had.
            later = pinned.next_state(pinned.read_state(text), self.ran((AASM, False)), C, PIN)
            self.assertEqual(later["since"][f"toolchain:{AASM}"]["line"], line)

    def test_one_sentence_that_stops_many_tests_is_said_once_and_the_body_fits_an_issue(self):
        since = {f"toolchain:t{i:03d}": {"good": A, "bad": B, "line": f"spinel: /tmp/{i}/headers.rb:32: --rbs seed contradicted"} for i in range(pinned.NAMED_TESTS + 3)}
        since["framework:alone"] = {"good": A, "bad": B, "line": "LLVM ERROR: out of memory"}
        state = {"head": B, "pin": PIN, "since": since}
        text = pinned.report(state, "https://example.com/run", listed=lambda good, bad: None)
        self.assertIn(f"- {pinned.NAMED_TESTS + 3} tests: spinel: /tmp/0/headers.rb:32: --rbs seed contradicted\n  - `t000` (toolchain), `t001` (toolchain)", text)
        self.assertIn("`t011` (toolchain), and 3 more\n", text)
        self.assertIn("- `alone` (framework): LLVM ERROR: out of memory", text)
        self.assertEqual(text.count("headers.rb:32"), 2)
        read = pinned.read_state(text)
        self.assertEqual({key: (e["good"], e["bad"]) for key, e in read["since"].items()}, {key: (A, B) for key in since})
        # A merge that breaks every test in a way of its own: the body still fits, and the state is let go rather than cut.
        # Not a number of its own: sentences are compared with their numbers left out, and these would be one sentence.
        word = lambda i: "".join(chr(97 + int(digit)) for digit in str(i))
        every = {f"toolchain:{'t' * 60}{i:04d}": {"good": A, "bad": B, "line": f"spinel: a.rb:1: {word(i)} {'x' * 250}"} for i in range(400)}
        text = pinned.report({"head": B, "pin": PIN, "since": every}, "https://example.com/run", listed=lambda good, bad: ["a7c855e0a7 Merge pull request #1 from x/y: t"] * 500)
        self.assertLessEqual(len(text), pinned.ISSUE_CHARACTERS + 1)
        self.assertIn(f"- and {400 - pinned.SHOWN_SENTENCES} more sentences: the shards' logs have them", text)
        # The sentences are let go before the names: a later run must still know which tests have not passed.
        read = pinned.read_state(text)
        self.assertEqual({key: (e["good"], e["bad"], e["line"]) for key, e in read["since"].items()}, {key: (A, B, "") for key in every})
        self.assertTrue(text.rstrip().endswith("-->"))
        later = pinned.next_state(read, self.ran(("other", True)), C, PIN)
        self.assertEqual(sorted(later["since"]), sorted(every))
        # Past what the names take, the issue says so and is not closed by a run.
        countless = {f"toolchain:{'t' * 80}{i:05d}": {"good": A, "bad": B, "line": ""} for i in range(900)}
        text = pinned.report({"head": B, "pin": PIN, "since": countless}, "https://example.com/run", listed=lambda good, bad: None)
        self.assertLessEqual(len(text), pinned.ISSUE_CHARACTERS + 1)
        self.assertIn("close it by hand once the lanes pass", text)
        read = pinned.read_state(text)
        self.assertEqual(read, {"head": B, "pin": PIN, "since": {}, "more": True})
        self.assertEqual(pinned.next_state(read, self.ran(("other", True)), C, PIN), {"head": C, "pin": PIN, "since": {}, "more": True})

    def test_the_state_is_the_last_comment_and_an_older_commit_is_stale(self):
        line = "spinel: a.rb:1: `<!-- spinel-pinned: {} -->` is not a method"
        state = {"head": B, "pin": PIN, "since": {f"toolchain:{AASM}": {"good": A, "bad": B, "line": line}}}
        text = pinned.report(state, "https://example.com/run", listed=lambda good, bad: ["a7c855e0a7 Merge pull request #1 from x/y: <!-- spinel-pinned: {} -->"])
        self.assertEqual(pinned.read_state(text), state)
        self.assertEqual(pinned.read_state(text + "trailing words"), self.fresh())
        asked = []
        order = lambda reference, head: asked.append((reference, head)) or "behind"
        self.assertTrue(pinned.stale(state, A, order=order))
        self.assertTrue(pinned.stale(self.fresh(), A, before=B, order=order))
        self.assertEqual(asked, [(B, A), (B, A)])
        self.assertFalse(pinned.stale(state, C, order=lambda reference, head: "ahead"))
        self.assertTrue(pinned.stale(state, C, order=lambda reference, head: "diverged"))
        # The same commit again, or no run before: the run is taken as it is. An order GitHub did not give leaves the issue for the next run.
        self.assertFalse(pinned.stale(state, B, order=lambda reference, head: self.fail("same commit")))
        self.assertFalse(pinned.stale(self.fresh(), B, order=lambda reference, head: self.fail("nothing to compare")))
        self.assertFalse(pinned.stale(state, C, order=lambda reference, head: "identical"))
        self.assertTrue(pinned.stale(state, C, order=lambda reference, head: ""))
        self.assertIn("where to look first", text)

    def test_a_failure_with_no_run_before_it_names_the_run_that_saw_it(self):
        state = pinned.next_state(self.fresh(), self.ran((AASM, False)), B, PIN)
        text = pinned.report(state, "https://example.com/run", listed=lambda good, bad: self.fail("no range to list"))
        self.assertIn(f"### Failing at `{B[:10]}`, with no earlier run on record that passed", text)
        self.assertEqual(pinned.read_state("<!-- spinel-pinned: {not json -->"), self.fresh())

    def test_a_failure_starts_after_the_last_run_that_passed_it_not_the_run_before(self):
        key = f"toolchain:{AASM}"
        # Newest first: its shard's limit stopped it, then it failed, and three runs back it passed.
        earlier = [(C, self.ran((AASM, False, {"timed_out": True}))), (A, self.ran((AASM, False))), ("d" * 40, self.ran((AASM, True)))]
        state = pinned.next_state(self.fresh(), self.ran((AASM, False)), B, PIN, before=C, earlier=earlier)
        self.assertEqual(state["since"][key], {"good": "d" * 40, "bad": B, "line": "", "seen": B})
        # No run on record passed it: the range is not known, and the issue says so in place of naming one.
        state = pinned.next_state(self.fresh(), self.ran((AASM, False)), B, PIN, before=C, earlier=earlier[:2])
        self.assertEqual(state["since"][key]["good"], "")
        report = pinned.report(state, "https://example.com/run", listed=lambda good, bad: self.fail("no range to list"))
        self.assertIn(f"### Failing at `{B[:10]}`, with no earlier run on record that passed", report)
        self.assertNotIn("### Since", report)
        # A test the issue already holds keeps the range it has.
        held = pinned.next_state(state, self.ran((AASM, False)), "e" * 40, PIN, earlier=[(B, self.ran((AASM, True)))])
        self.assertEqual((held["since"][key]["good"], held["since"][key]["bad"]), ("", B))
        # With no records of the runs before, the run before is the start, as it was.
        self.assertEqual(pinned.next_state(self.fresh(), self.ran((AASM, False)), B, PIN, before=C)["since"][key]["good"], C)

    def test_a_test_that_passed_in_another_shard_passed(self):
        with tempfile.TemporaryDirectory() as directory:
            shard(directory, "toolchain", 0, [(AASM, False, {}), ("early", True, {})])
            shard(directory, "toolchain", 1, [(AASM, True, {}), ("early", False, {})])
            shard(directory, "framework", 0, [("suite", False, {})])
            (Path(directory) / "unit-build-timings-1").mkdir()
            ran = pinned.read_run(directory)
            self.assertEqual(
                {key: test["outcome"] for key, test in ran.items()},
                {f"toolchain:{AASM}": "pass", "toolchain:early": "pass", "framework:suite": "fail"},
            )
            self.assertEqual(ran["framework:suite"]["shard"], "0")


class Issue(unittest.TestCase):
    def run_job(self, directory, records, issues=(), body="", earlier=((AASM, True), ("other", True)), **env):
        directory = Path(directory)
        work = directory / "work"
        if not work.exists():
            (work / ".github").mkdir(parents=True)
            (work / ".github/spinel-revision").write_text(PIN + "\n")
            (directory / "bin").mkdir()
            # Not the real clients: what they read is answered from files as `--jq` would print it, and every other call is only recorded.
            executable(
                directory / "bin/gh",
                f'#!/bin/sh\nif [ "$1 $2" = "issue list" ]; then cat "{directory}/issues"\n'
                f'elif [ "$1 $2" = "issue view" ]; then cat "{directory}/body"\n'
                # The run before this one, and its records where a test asks for them.
                f'elif [ "$1 $2" = "run download" ]; then while [ "$1" != --dir ]; do shift; done; mkdir -p "$2"; cp -R "{directory}/earlier/." "$2/"\n'
                f'elif [ "$1" = api ]; then case "$*" in *workflows/full-ci.yml*) echo "7 {A}" ;; */jobs*) echo "101 toolchain-0" ;;\n'
                f'  *spinel-revision*) echo "${{GH_BEFORE_PIN:-{PIN}}}" ;; *.status*) echo "${{GH_ORDER:-ahead}}" ;; *) cat "{directory}/merges" ;; esac\n'
                f'else echo "$@" >> "{directory}/gh.log"; fi\n',
            )
            executable(directory / "bin/curl", f'#!/bin/sh\nwhile [ "$1" != -o ]; do shift; done\ncp "{directory}/shard.log" "$2"\n')
            (directory / "shard.log").write_text(LOG)
            (directory / "merges").write_text("a7c855e0a7 Merge pull request #3169 from x/y: Support Turbo\n")
        timings = work / "spinel-timings"
        if timings.exists():
            subprocess.run(["rm", "-rf", str(timings)], check=True)
        if records is not None:
            shard(timings, "toolchain", 0, [(name, ok, {}) for name, ok in records])
        if (directory / "earlier").exists():
            subprocess.run(["rm", "-rf", str(directory / "earlier")], check=True)
        (directory / "earlier").mkdir()
        if earlier:
            shard(directory / "earlier", "toolchain", 0, [(name, ok, {} if ok is not None else {"timed_out": True}) for name, ok in earlier])
        (directory / "issues").write_text("".join(f"{number}\n" for number in issues))
        (directory / "body").write_text(body)
        (directory / "gh.log").write_text("")
        done = subprocess.run(
            ["bash", str(ROOT / "scripts/ci-spinel-pinned.sh")],
            cwd=work,
            env={
                **os.environ,
                "PATH": f"{directory / 'bin'}:{os.environ['PATH']}",
                "GH_TOKEN": "t",
                "GITHUB_REPOSITORY": "roundhouse-rb/roundhouse",
                "GITHUB_RUN_ID": "1",
                "HEAD": B,
                "RUN_URL": "https://example.com/run",
                "WRITE": "true",
                **env,
            },
            capture_output=True,
            text=True,
        )
        calls = (directory / "gh.log").read_text().splitlines()
        report = work / "spinel-pinned/report.md"
        return done, calls, report.read_text() if report.is_file() else ""

    def test_a_failure_opens_the_issue_with_its_range_its_sentence_and_the_merges(self):
        with tempfile.TemporaryDirectory() as directory:
            done, calls, report = self.run_job(directory, [(AASM, False), ("other", True)])
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertEqual([call.split()[:2] for call in calls], [["issue", "create"]])
            self.assertIn("--title Spinel lanes fail on the pinned revision", calls[0])
            self.assertIn(f"### Since `{A[:10]}...{B[:10]}`", report)
            self.assertIn("decode_opaque_map", report)
            self.assertIn("- `a7c855e0a7` Merge pull request #3169", report)
            self.assertNotIn("The pin moved", report)
            # The next run rewrites the one issue, closes a second one, and keeps the range the first run found.
            done, calls, again = self.run_job(directory, [(AASM, False)], issues=[3200, 3201], body=report, HEAD=C)
            self.assertEqual([call.split()[:3] for call in calls], [["issue", "edit", "3200"], ["issue", "close", "3201"]])
            self.assertIn(f"### Since `{A[:10]}...{B[:10]}`", again)
            self.assertEqual(pinned.read_state(again)["head"], C)

    def test_a_test_the_run_before_did_not_pass_is_not_given_that_run_as_its_start(self):
        with tempfile.TemporaryDirectory() as directory:
            # The run before stopped it at its shard's limit: that is no pass, and the merges since it are not where to look.
            done, calls, report = self.run_job(directory, [(AASM, False), ("other", True)], earlier=((AASM, None), ("other", True)))
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertEqual([call.split()[:2] for call in calls], [["issue", "create"]])
            self.assertIn(f"### Failing at `{B[:10]}`, with no earlier run on record that passed", report)
            self.assertNotIn("### Since", report)
            self.assertNotIn("merged pull requests", report)

    def test_a_run_of_an_older_commit_leaves_the_issue(self):
        with tempfile.TemporaryDirectory() as directory:
            _, _, report = self.run_job(directory, [(AASM, False)])
            # Run again by hand, an older run would close the issue over the newer failure, or set its range backwards.
            for records in ([(AASM, True)], [(AASM, False), ("other", False)]):
                done, calls, _ = self.run_job(directory, records, issues=[3200], body=report, HEAD=A, GH_ORDER="behind")
                self.assertEqual((done.returncode, calls), (0, []), done.stderr)
                self.assertIn("older than the one the issue was last written for", done.stdout)
            done, calls, _ = self.run_job(directory, [(AASM, True)], issues=[3200], body=report, HEAD=C, GH_ORDER="ahead")
            self.assertEqual([call.split()[:3] for call in calls], [["issue", "close", "3200"]])

    def test_a_first_failure_after_the_pin_moved_says_so(self):
        with tempfile.TemporaryDirectory() as directory:
            done, _, report = self.run_job(directory, [(AASM, False)], GH_BEFORE_PIN="8" * 40)
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertIn(f"The pin moved in this range, from `{'8' * 12}` to `{PIN[:12]}`", report)

    def test_a_run_where_everything_passes_closes_the_issue(self):
        with tempfile.TemporaryDirectory() as directory:
            done, calls, report = self.run_job(directory, [(AASM, True)], issues=[3200], body="<!-- spinel-pinned: {} -->")
            self.assertEqual((done.returncode, report), (0, ""), done.stderr)
            self.assertEqual([call.split()[:3] for call in calls], [["issue", "close", "3200"]])
            done, calls, _ = self.run_job(directory, [(AASM, True)])
            self.assertEqual((done.returncode, calls), (0, []), done.stderr)

    def test_an_issue_that_could_not_name_every_test_is_not_closed_by_a_run(self):
        with tempfile.TemporaryDirectory() as directory:
            body = pinned.report({"head": A, "pin": PIN, "since": {f"toolchain:{'t' * 80}{i:05d}": {"good": A, "bad": A, "line": ""} for i in range(900)}}, "https://example.com/run", listed=lambda good, bad: None)
            done, calls, _ = self.run_job(directory, [(AASM, True)], issues=[3200], body=body)
            self.assertEqual((done.returncode, calls), (0, []), done.stderr)
            self.assertIn("could not name every failing test", done.stdout)

    def test_a_run_without_a_record_leaves_the_issue(self):
        with tempfile.TemporaryDirectory() as directory:
            done, calls, _ = self.run_job(directory, None, issues=[3200], body="kept")
            self.assertEqual((done.returncode, calls), (0, []), done.stderr)
            self.assertIn("no Spinel lane left a record", done.stdout)

    def test_a_dry_run_prints_the_report_and_writes_nothing(self):
        with tempfile.TemporaryDirectory() as directory:
            done, calls, report = self.run_job(directory, [(AASM, False)], issues=[3200], WRITE="false")
            self.assertEqual((done.returncode, calls), (0, []), done.stderr)
            self.assertIn("## Spinel lanes fail on the pinned revision", done.stdout)
            self.assertIn("dry run", done.stdout)


if __name__ == "__main__":
    unittest.main()
