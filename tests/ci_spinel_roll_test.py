"""The Spinel roll's suspects, verdict and second run, without GitHub or a compiler."""

import importlib.util
import json
import os
import shutil
import stat
import subprocess
import tempfile
import unittest
import unittest.mock
from pathlib import Path

ROOT = Path(__file__).parents[1]
spec = importlib.util.spec_from_file_location("ci_spinel_roll", ROOT / "scripts/ci-spinel-roll.py")
roll = importlib.util.module_from_spec(spec)
spec.loader.exec_module(roll)


def record(name, ok, kind="toolchain", **more):
    return {"kind": kind, "name": name, "seconds": 1, "ok": ok, **more}


def write_records(path, records):
    Path(path).write_text("".join(json.dumps(r) + "\n" for r in records))


def write_work(directory, candidate=100, baseline=100, candidate_steps=None, baseline_steps=None):
    (Path(directory) / "work.json").write_text(
        json.dumps(
            {
                "candidate": {"units": candidate, "steps": candidate_steps or {}},
                "baseline": {"units": baseline, "steps": baseline_steps or {}},
            }
        )
    )


def executable(path, text):
    path = Path(path)
    path.write_text(text)
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return path


class Plan(unittest.TestCase):
    def test_a_test_that_passed_alone_after_failing_beside_a_shared_build_is_not_run_again(self):
        records = [record("a", False), record("a", True), record("b", True), record("c", False)]
        summary = roll.plan(["a", "b", "c"], records)
        self.assertEqual((summary["failed"], summary["unsettled"], summary["unchecked"]), (["c"], [], []))

    def test_a_stopped_test_and_one_without_a_record_are_unsettled(self):
        records = [record("stopped", False, timed_out=True), record("failed", False)]
        summary = roll.plan(["unstarted", "stopped", "failed"], records)
        self.assertEqual(summary["failed"], ["failed"])
        self.assertEqual(summary["unsettled"], ["stopped", "unstarted"])

    def test_failures_past_the_limit_are_named_as_unchecked_after_those_with_an_answer(self):
        planned = [f"t{i}" for i in range(roll.MAX_SUSPECTS + 2)]
        summary = roll.plan(planned, [record(planned[-1], False)])
        self.assertEqual(summary["failed"], [planned[-1]])
        self.assertEqual(summary["unsettled"], planned[: roll.MAX_SUSPECTS - 1])
        self.assertEqual(summary["unchecked"], planned[roll.MAX_SUSPECTS - 1 : -1])

    def test_the_limit_is_twice_the_longest_test_inside_its_bounds(self):
        def limit(records, planned, recorded=None):
            return roll.plan(planned, records, recorded)["limit"]

        self.assertEqual(limit([record("a", False, seconds=100)], ["a"]), roll.MIN_LIMIT)
        self.assertEqual(limit([record("a", False, seconds=700)], ["a"]), 1400)
        self.assertEqual(limit([record("a", False, seconds=2402)], ["a"]), roll.MAX_LIMIT)
        self.assertEqual(limit([], ["a"], {"a": 800}), 1600)
        self.assertEqual(limit([], ["a"]), max(2 * roll.UNRECORDED_SECONDS, roll.MIN_LIMIT))

    def test_each_step_runs_only_what_the_steps_before_it_left_open(self):
        summary = {"failed": ["ours", "theirs"], "unsettled": ["stopped", "slow"]}
        self.assertEqual(roll.step_names(summary, "failed-on-baseline"), ["ours", "theirs"])
        baseline = [record("ours", False), record("theirs", True)]
        self.assertEqual(roll.step_names(summary, "candidate", baseline), ["stopped", "slow", "theirs"])
        candidate = [record("stopped", True), record("slow", False), record("theirs", False)]
        self.assertEqual(roll.step_names(summary, "unsettled-on-baseline", baseline, candidate), ["slow"])

    def test_another_kinds_record_does_not_answer_for_a_test(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "records.jsonl"
            write_records(path, [record("a", True, kind="framework")])
            self.assertEqual(roll.read_records(path, "toolchain"), [])

    def test_the_longest_second_run_fits_the_minutes_the_plan_adds_to_a_shard(self):
        spec = importlib.util.spec_from_file_location("ci_plan", ROOT / "scripts/ci-plan.py")
        ci = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(ci)
        self.assertEqual(ci.SPINEL_ROLL_RECHECK_SECONDS, roll.MAX_LIMIT)
        self.assertEqual(ci.SPINEL_ROLL_RECHECK_STEPS, len(roll.STEPS))
        total = subprocess.run(["python3", "-B", roll.__file__, "total"], check=True, capture_output=True, text=True).stdout
        self.assertEqual(int(total), ci.SPINEL_ROLL_RECHECK_STEPS * ci.SPINEL_ROLL_RECHECK_SECONDS)
        with unittest.mock.patch.dict(os.environ, {"CI_SPINEL_BASELINE": "b" * 40}):
            self.assertEqual(ci.spinel_roll_minutes() * 60, int(total) + ci.SPINEL_ROLL_SETUP_MINUTES * 60)


class Judge(unittest.TestCase):
    def test_every_pair_of_outcomes(self):
        for failed_before, candidate, baseline, expected in [
            (True, None, "fail", "shared"),
            (True, None, "timeout", "undetermined"),
            (True, None, None, "undetermined"),
            (True, None, "pass", "undetermined"),
            (True, "fail", "pass", "regressions"),
            (True, "timeout", "pass", "regressions"),
            (True, "pass", "pass", "recovered"),
            (False, "pass", None, "recovered"),
            (False, "pass", "pass", "recovered"),
            (False, "pass", "timeout", "recovered"),
            (False, "pass", "fail", "recovered"),
            (False, "fail", "pass", "regressions"),
            (False, "timeout", "pass", "regressions"),
            (False, "fail", "fail", "shared"),
            (False, "timeout", "fail", "shared"),
            (False, "fail", "timeout", "undetermined"),
            (False, "timeout", "timeout", "undetermined"),
            (False, None, "pass", "undetermined"),
            (False, "fail", None, "undetermined"),
        ]:
            with self.subTest(failed_before=failed_before, candidate=candidate, baseline=baseline):
                self.assertEqual(roll.judge(failed_before, candidate, baseline)[0], expected)


class Verdict(unittest.TestCase):
    def shard(self, directory, kind, shard, failed, unsettled, candidate, baseline, unchecked=()):
        directory = Path(directory)
        (directory / f"{kind}-{shard}.json").write_text(
            json.dumps({"kind": kind, "shard": shard, "planned": [], "failed": failed, "unsettled": unsettled, "unchecked": list(unchecked), "limit": 900})
        )
        write_records(directory / f"{kind}-{shard}-candidate.jsonl", candidate)
        write_records(directory / f"{kind}-{shard}-baseline.jsonl", baseline)

    def verdict(self, directory, shards=(("toolchain", 0),), lanes=(("spinel-build", "success"),), work=True):
        if work:
            write_work(directory)
        return roll.verdict(directory, list(shards), list(lanes), "c" * 40, "b" * 40)

    def test_compile_work_within_a_tenth_is_reported_and_does_not_hold_the_pin(self):
        with tempfile.TemporaryDirectory() as directory:
            self.shard(directory, "toolchain", 0, [], [], [], [])
            write_work(directory, candidate=17_883_618_224, baseline=16_903_972_759)
            result, report = self.verdict(directory, work=False)
            self.assertTrue(result["advance"])
            self.assertEqual(result["work"], "Compile work on real-blog: 16.90G to 17.88G units (+5.8%).")
            self.assertIn(result["work"], report)

    def test_compile_work_that_grew_more_than_a_tenth_holds_the_pin_and_names_the_steps(self):
        with tempfile.TemporaryDirectory() as directory:
            self.shard(directory, "toolchain", 0, [], [], [], [])
            write_work(
                directory,
                candidate=24_000_000_000,
                baseline=16_000_000_000,
                candidate_steps={"an_fixpoint": 9_000_000_000, "cg_methods": 1_000_000_000, "an_cls_facts": 900_000_000},
                baseline_steps={"an_fixpoint": 2_000_000_000, "cg_methods": 1_000_000_000, "an_cls_facts": 800_000_000},
            )
            result, _ = self.verdict(directory, work=False)
            self.assertFalse(result["advance"])
            self.assertEqual(
                result["regressions"],
                ["compile work on real-blog grew 50.0% (most in an_fixpoint +7.00G, an_cls_facts +0.10G)"],
            )

    def test_compile_work_that_was_not_counted_leaves_the_roll_undecided(self):
        with tempfile.TemporaryDirectory() as directory:
            self.shard(directory, "toolchain", 0, [], [], [], [])
            result, _ = self.verdict(directory, work=False)
            self.assertFalse(result["advance"])
            self.assertEqual(result["undetermined"], ["compile work on real-blog: not counted on the candidate and the pinned revision"])
            (Path(directory) / "work.json").write_text(json.dumps({"candidate": {"units": 5, "steps": {}}, "baseline": {"units": None, "steps": {}}}))
            result, _ = self.verdict(directory, work=False)
            self.assertEqual(result["undetermined"], ["compile work on real-blog: not counted on the pinned revision"])

    def test_the_counting_compilers_log_is_read_for_its_total_and_its_steps(self):
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory) / "candidate.log"
            log.write_text("spinel: warning: x\nspinel-work-step: an_fixpoint 5\nspinel-work-step: an_fixpoint 7\nspinel-work-step: cg 3\nspinel-work: 15\n")
            self.assertEqual(roll.read_work(log), {"units": 15, "steps": {"an_fixpoint": 12, "cg": 3}})
            self.assertEqual(roll.read_work(Path(directory) / "absent.log"), {"units": None, "steps": {}})
            out = Path(directory) / "work.json"
            subprocess.run(
                ["python3", "-B", roll.__file__, "work", "--candidate-log", str(log), "--baseline-log", str(Path(directory) / "absent.log"), "--out", str(out)],
                check=True,
                capture_output=True,
            )
            self.assertEqual(json.loads(out.read_text())["baseline"]["units"], None)

    def test_a_shard_with_no_failures_lets_the_pin_move(self):
        with tempfile.TemporaryDirectory() as directory:
            self.shard(directory, "toolchain", 0, [], [], [], [])
            result, report = self.verdict(directory)
            self.assertTrue(result["advance"])
            self.assertIn("Spinel roll: advance", report)
            self.assertIn(f"compare/{'b' * 40}...{'c' * 40}", report)

    def test_a_failure_the_pinned_revision_passes_holds_the_pin(self):
        with tempfile.TemporaryDirectory() as directory:
            self.shard(
                directory,
                "toolchain",
                0,
                ["broke"],
                ["slow"],
                [record("broke", False), record("slow", False, timed_out=True)],
                [record("broke", True), record("slow", True)],
            )
            result, report = self.verdict(directory)
            self.assertFalse(result["advance"])
            self.assertEqual(
                result["regressions"],
                ["`broke` (toolchain shard 0): failed", "`slow` (toolchain shard 0): stopped at the limit"],
            )
            self.assertIn("Fail on the candidate, pass on the pinned revision", report)

    def test_a_failure_on_both_revisions_or_a_pass_on_the_second_run_does_not_hold_it(self):
        with tempfile.TemporaryDirectory() as directory:
            self.shard(
                directory,
                "framework",
                2,
                ["ours"],
                ["flaky"],
                [record("flaky", True, "framework")],
                [record("ours", False, "framework"), record("flaky", True, "framework")],
            )
            result, _ = self.verdict(directory, shards=[("framework", 2)])
            self.assertTrue(result["advance"])
            self.assertEqual(result["shared"], ["`ours` (framework shard 2)"])
            self.assertEqual(result["recovered"], ["`flaky` (framework shard 2)"])

    def test_a_limit_that_stops_both_revisions_leaves_the_test_undecided(self):
        with tempfile.TemporaryDirectory() as directory:
            self.shard(
                directory,
                "framework",
                4,
                [],
                ["long"],
                [record("long", False, "framework", timed_out=True)],
                [record("long", False, "framework", timed_out=True)],
            )
            result, _ = self.verdict(directory, shards=[("framework", 4)])
            self.assertFalse(result["advance"])
            self.assertEqual(result["undetermined"], ["`long` (framework shard 4): stopped at the limit on the pinned revision"])

    def test_what_was_not_run_on_both_revisions_holds_the_pin_as_undecided(self):
        with tempfile.TemporaryDirectory() as directory:
            self.shard(directory, "toolchain", 0, ["no_baseline"], [], [], [], unchecked=["ninth"])
            result, _ = self.verdict(directory, shards=[("toolchain", 0), ("toolchain", 1)])
            self.assertFalse(result["advance"])
            self.assertEqual(result["regressions"], [])
            self.assertEqual(len(result["undetermined"]), 3)
            self.assertIn("not run on the pinned revision", result["undetermined"][0])
            self.assertIn("more than", result["undetermined"][1])
            self.assertIn("toolchain shard 1: no result", result["undetermined"][2])

    def test_a_lane_without_a_second_run_holds_the_pin_when_it_fails(self):
        with tempfile.TemporaryDirectory() as directory:
            self.shard(directory, "toolchain", 0, [], [], [], [])
            result, _ = self.verdict(directory, lanes=[("spinel-build", "success"), ("spinel-compare", "failure"), ("spinel-build (pinned compiler)", "")])
            self.assertFalse(result["advance"])
            self.assertEqual(result["undetermined"], ["spinel-compare: failure", "spinel-build (pinned compiler): no result"])

    def test_the_command_writes_the_verdict_the_report_and_the_output(self):
        with tempfile.TemporaryDirectory() as directory:
            directory = Path(directory)
            records = directory / "records"
            records.mkdir()
            for shard in range(2):
                self.shard(records, "toolchain", shard, [], [], [], [])
            self.shard(records, "framework", 0, [], [], [], [])
            write_work(records)
            output = directory / "output"
            subprocess.run(
                [
                    "python3", "-B", roll.__file__, "verdict", "--dir", str(records), "--toolchain-shards", "2",
                    "--framework-shards", json.dumps([{"shard": 0, "tests": ["x"]}]), "--lane", "spinel-build=success",
                    "--candidate", "c" * 40, "--baseline", "b" * 40, "--out", str(directory / "out"),
                ],
                env={**os.environ, "GITHUB_OUTPUT": str(output)},
                check=True,
                capture_output=True,
            )
            self.assertEqual(output.read_text(), "advance=true\n")
            self.assertTrue(json.loads((directory / "out/verdict.json").read_text())["advance"])
            self.assertIn("Spinel roll: advance", (directory / "out/report.md").read_text())


class SecondRun(unittest.TestCase):
    """ci-spinel-roll-recheck.sh on a toolchain shard, with a compiler that only names its revision."""

    FAILS = {"candidate": {"regressed", "shared", "tiny_api"}, "baseline": {"shared"}}

    def dist(self, path, revision, staged):
        path.mkdir(parents=True)
        real = "spinel-real" if staged else "spinel"
        executable(path / real, f"#!/bin/sh\necho {revision}\n")
        if staged:
            shutil.copy(ROOT / "scripts/spinel-slots", path / "spinel")
        for name in ["spin", "spinel_rbs_extract", "spinel-cext-build"]:
            (path / name).write_text("")
        (path / "revision.txt").write_text(revision + "\n")
        return path

    def test_each_suspect_is_judged_by_the_compiler_of_its_revision(self):
        with tempfile.TemporaryDirectory() as directory:
            tmp = Path(directory).resolve()
            candidate = self.dist(tmp / "spinel-dist", "candidate", staged=True)
            baseline = self.dist(tmp / "spinel-dist-baseline", "baseline", staged=False)
            bins = tmp / "bin"
            bins.mkdir()
            # Not the system's: macOS has no flock, and the slots wrapper only needs it to succeed here.
            executable(bins / "flock", "#!/bin/sh\nexit 0\n")
            shim = tmp / "spinel-shim"
            shim.mkdir()
            executable(shim / "spinel", f'#!/bin/sh\nexec "{candidate}/spinel" -O0 "$@"\n')
            fails = " ".join(f"{revision}:{name}" for revision, names in self.FAILS.items() for name in names)
            suite = executable(
                tmp / "suite",
                "#!/bin/sh\n"
                'for name; do :; done\n'
                '[ "$TINY" = 1 ] && name=tiny_api\n'
                'revision=$(spinel --version) || exit 3\n'
                f'echo "$revision ${{RH_SPINEL_OBJECTS:-none}}" >> "{tmp}/stores.txt"\n'
                f'for fail in {fails}; do [ "$fail" = "$revision:$name" ] && exit 1; done\n'
                "exit 0\n",
            )
            tiny = executable(tmp / "tiny", f'#!/bin/sh\nTINY=1 exec "{suite}" "$@"\n')
            records = tmp / "toolchain-4.jsonl"
            write_records(records, [record("passing", True), record("regressed", False), record("shared", False), record("flaky", False), record("tiny_api", False)])
            out = tmp / "spinel-roll"
            result = subprocess.run(
                ["bash", "scripts/ci-spinel-roll-recheck.sh", "toolchain", "4", str(records)],
                cwd=ROOT,
                input="passing\nregressed\nshared\nflaky\nunstarted\ntiny_api\n",
                text=True,
                capture_output=True,
                env={
                    **{k: v for k, v in os.environ.items() if not k.startswith(("CI_SPINEL_", "RH_SPINEL_", "GITHUB_"))},
                    "PATH": f"{shim}:{candidate}:{bins}:{os.environ['PATH']}",
                    "RUNNER_TEMP": str(tmp),
                    "SPINEL_SLOTS_REAL": str(candidate / "spinel-real"),
                    "SPINEL_SLOTS_DIR": str(tmp / "slots"),
                    "SPINEL_TOOLCHAIN_BIN": str(suite),
                    "TINY_API_BIN": str(tiny),
                    "CI_SPINEL_ROLL_OUT": str(out),
                    "CI_SPINEL_ROLL_CANDIDATE": str(candidate),
                    "CI_SPINEL_ROLL_BASELINE": str(baseline),
                    "CI_SPINEL_ROLL_LIMIT": "60",
                    "RH_SPINEL_OBJECTS": "store",
                    "RH_SPINEL_OBJECTS_KEY": "candidate image -O0",
                },
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            summary = json.loads((out / "toolchain-4.json").read_text())
            self.assertEqual(summary["failed"], ["regressed", "shared", "flaky", "tiny_api"])
            self.assertEqual(summary["unsettled"], ["unstarted"])
            again = {r["name"] for r in roll.read_records(out / "toolchain-4-candidate.jsonl", "toolchain")}
            self.assertEqual(again, {"regressed", "flaky", "tiny_api", "unstarted"}, "what the pinned revision fails too is settled")
            self.assertEqual(
                set((tmp / "stores.txt").read_text().splitlines()),
                {"candidate store", "baseline none"},
                "the job's store holds the candidate's binaries, so the pin compiles its own",
            )
            on_pin = {r["name"] for r in roll.read_records(out / "toolchain-4-baseline.jsonl", "toolchain")}
            self.assertEqual(on_pin, {"regressed", "shared", "flaky", "tiny_api"}, "what passed on the candidate needs no run on the pin")
            self.assertIn(f"spinel is {tmp}/spinel-roll-work/shim-baseline/spinel, and compiles with {baseline}/spinel-real", result.stdout)
            write_work(out)
            verdict, _ = roll.verdict(out, [("toolchain", 4)], [], "c" * 40, "b" * 40)
            self.assertEqual(
                verdict["regressions"],
                ["`regressed` (toolchain shard 4): failed", "`tiny_api` (toolchain shard 4): failed"],
            )
            self.assertEqual(verdict["shared"], ["`shared` (toolchain shard 4)"])
            self.assertEqual(verdict["recovered"], ["`flaky` (toolchain shard 4)", "`unstarted` (toolchain shard 4)"])
            self.assertEqual(verdict["undetermined"], [])

    def test_a_shard_that_passed_runs_nothing_again_and_still_reports(self):
        with tempfile.TemporaryDirectory() as directory:
            tmp = Path(directory).resolve()
            records = tmp / "toolchain-0.jsonl"
            write_records(records, [record("passing", True)])
            out = tmp / "spinel-roll"
            result = subprocess.run(
                ["bash", "scripts/ci-spinel-roll-recheck.sh", "toolchain", "0", str(records)],
                cwd=ROOT,
                input="passing\n",
                text=True,
                capture_output=True,
                env={
                    **os.environ,
                    "RUNNER_TEMP": str(tmp),
                    "CI_SPINEL_ROLL_OUT": str(out),
                    "CI_SPINEL_ROLL_CANDIDATE": str(tmp / "absent"),
                    "CI_SPINEL_ROLL_BASELINE": str(tmp / "absent-too"),
                },
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            write_work(out)
            verdict, _ = roll.verdict(out, [("toolchain", 0)], [], "c" * 40, "b" * 40)
            self.assertTrue(verdict["advance"])


class FrameworkSecondRun(unittest.TestCase):
    """ci-spinel-roll-recheck.sh on a framework shard, with a suite runner that records what it was asked for."""

    def second_run(self, tmp, **env):
        candidate = tmp / "spinel-dist"
        baseline = tmp / "spinel-dist-baseline"
        for dist, revision in ((candidate, "candidate"), (baseline, "baseline")):
            dist.mkdir()
            for name in ["spinel", "spin", "spinel_rbs_extract", "spinel-cext-build"]:
                executable(dist / name, f"#!/bin/sh\necho {revision}\n")
            (dist / "revision.txt").write_text(revision + "\n")
        shutil.copy(candidate / "spinel", candidate / "spinel-real")
        calls = tmp / "calls.txt"
        # Every suite passes; `long_suite` fails on the candidate alone.
        runner = executable(
            tmp / "framework",
            "#!/bin/sh\n"
            f'revision=$("$SPINEL_SLOTS_REAL")\n'
            f'echo "$revision budget=$CI_SPINEL_FRAMEWORK_BUDGET tests=$TESTS" >> "{calls}"\n'
            "for t in $TESTS; do\n"
            '  ok=true; [ "$revision:$t" = candidate:long_suite ] && ok=false\n'
            '  printf \'{"kind": "framework", "name": "%s", "seconds": 5, "ok": %s}\\n\' "$t" "$ok" >> "$CI_SPINEL_TIMINGS_OUT"\n'
            "done\n",
        )
        records = tmp / "framework-3.jsonl"
        write_records(records, [record("long_suite", False, "framework", timed_out=True, seconds=1200), record("spinel_pg_db", False, "framework", timed_out=True, seconds=90)])
        out = tmp / "spinel-roll"
        result = subprocess.run(
            ["bash", "scripts/ci-spinel-roll-recheck.sh", "framework", "3", str(records)],
            cwd=ROOT,
            input="long_suite\nspinel_pg_db\n",
            text=True,
            capture_output=True,
            env={
                **{k: v for k, v in os.environ.items() if not k.startswith(("CI_SPINEL_", "RH_SPINEL_", "GITHUB_"))},
                "PATH": f"{candidate}:{os.environ['PATH']}",
                "RUNNER_TEMP": str(tmp),
                "CI_SPINEL_FRAMEWORK_SCRIPT": str(runner),
                "CI_SPINEL_ROLL_OUT": str(out),
                "CI_SPINEL_ROLL_CANDIDATE": str(candidate),
                "CI_SPINEL_ROLL_BASELINE": str(baseline),
                **env,
            },
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        write_work(out)
        verdict, _ = roll.verdict(out, [("framework", 3)], [], "c" * 40, "b" * 40)
        return (calls.read_text().splitlines() if calls.is_file() else []), verdict

    def test_the_suite_that_runs_alone_gets_a_limit_of_its_own(self):
        with tempfile.TemporaryDirectory() as directory:
            calls, verdict = self.second_run(Path(directory).resolve())
            self.assertEqual(
                calls,
                [
                    "candidate budget=2400 tests=long_suite ",
                    "candidate budget=2400 tests=spinel_pg_db ",
                    "baseline budget=2400 tests=long_suite ",
                ],
                "the candidate runs what the deadline cut, each group on a full limit; the pin only what did not pass there",
            )
            self.assertEqual(verdict["regressions"], ["`long_suite` (framework shard 3): failed"])
            self.assertEqual(verdict["recovered"], ["`spinel_pg_db` (framework shard 3)"])

    def test_no_run_starts_past_the_time_the_plan_added_to_the_job(self):
        with tempfile.TemporaryDirectory() as directory:
            calls, verdict = self.second_run(Path(directory).resolve(), CI_SPINEL_ROLL_TOTAL="0")
            self.assertEqual(calls, [])
            self.assertEqual(verdict["regressions"], [])
            self.assertEqual(len(verdict["undetermined"]), 2)


class Advance(unittest.TestCase):
    PINNED, CANDIDATE = "a" * 40, "b" * 40

    def roll(self, directory, issues=(), pinned=None, **env):
        directory = Path(directory)
        quiet = {**os.environ, "GIT_CONFIG_COUNT": "1", "GIT_CONFIG_KEY_0": "commit.gpgsign", "GIT_CONFIG_VALUE_0": "false"}

        def git(*args, cwd):
            subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@example.com", *args], cwd=cwd, env=quiet, check=True, capture_output=True)

        origin, work = directory / "origin.git", directory / "work"
        if not origin.exists():
            git("init", "-q", "--bare", "-b", "main", str(origin), cwd=directory)
            git("clone", "-q", str(origin), str(work), cwd=directory)
            (work / ".github").mkdir()
            (work / ".github/spinel-revision").write_text((pinned or self.PINNED) + "\n")
            git("add", ".", cwd=work)
            git("commit", "-q", "-m", "pin", cwd=work)
            git("push", "-q", "origin", "HEAD:main", cwd=work)
            (directory / "bin").mkdir()
            # Not the real client: `issue list` answers what `--jq` would print, and every other call is only recorded.
            executable(
                directory / "bin/gh",
                f'#!/bin/sh\nif [ "$1 $2" = "issue list" ]; then cat "{directory}/issues"; else echo "$@" >> "{directory}/gh.log"; fi\n',
            )
        (directory / "issues").write_text("".join(f"{number}\n" for number in issues))
        (directory / "gh.log").write_text("")
        done = subprocess.run(
            ["bash", str(ROOT / "scripts/ci-spinel-roll-advance.sh")],
            cwd=work,
            env={
                **quiet,
                "PATH": f"{directory / 'bin'}:{os.environ['PATH']}",
                "BASELINE": self.PINNED,
                "CANDIDATE": self.CANDIDATE,
                "RUN_URL": "https://example.com/run",
                "WRITE": "true",
                **env,
            },
            capture_output=True,
            text=True,
        )
        calls = (directory / "gh.log").read_text().splitlines()
        log = subprocess.run(["git", "log", "--format=%s%n%b", "main"], cwd=origin, capture_output=True, text=True).stdout
        pin = subprocess.run(["git", "show", "main:.github/spinel-revision"], cwd=origin, capture_output=True, text=True).stdout.strip()
        return done, calls, pin, log

    def test_a_roll_that_holds_writes_one_issue_and_closes_the_others(self):
        with tempfile.TemporaryDirectory() as directory:
            done, calls, pin, _ = self.roll(directory)
            self.assertEqual(done.returncode, 1)
            self.assertEqual([call.split()[:2] for call in calls], [["issue", "create"]])
            self.assertEqual(pin, self.PINNED)
            done, calls, _, _ = self.roll(directory, issues=[3010, 3006])
            self.assertEqual(done.returncode, 1)
            self.assertEqual([call.split()[:3] for call in calls], [["issue", "edit", "3006"], ["issue", "close", "3010"]])

    def test_a_roll_that_advances_pushes_the_pin_and_closes_every_issue(self):
        with tempfile.TemporaryDirectory() as directory:
            done, calls, pin, log = self.roll(directory, issues=[3006, 3010], ADVANCE="true")
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertEqual(pin, self.CANDIDATE)
            self.assertIn(f"Roll Spinel to {self.CANDIDATE[:12]}", log)
            self.assertIn("https://example.com/run", log)
            self.assertEqual([call.split()[:3] for call in calls], [["issue", "close", "3006"], ["issue", "close", "3010"]])
            # A rerun after the push went through still has the issues to close, and no second commit to make.
            done, calls, pin, again = self.roll(directory, issues=[3006], ADVANCE="true")
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertEqual([call.split()[:3] for call in calls], [["issue", "close", "3006"]])
            self.assertEqual(again, log)

    def test_a_pin_moved_during_the_roll_is_left_with_its_issues(self):
        with tempfile.TemporaryDirectory() as directory:
            done, calls, pin, log = self.roll(directory, issues=[3006], pinned="c" * 40, ADVANCE="true")
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertEqual(pin, "c" * 40)
            self.assertEqual(calls, [])
            self.assertNotIn("Roll Spinel", log)

    def test_a_dry_run_writes_nothing(self):
        with tempfile.TemporaryDirectory() as directory:
            done, calls, pin, _ = self.roll(directory, issues=[3006], ADVANCE="true", WRITE="false")
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertEqual((calls, pin), ([], self.PINNED))


class WorkCount(unittest.TestCase):
    """ci-spinel-roll-work.sh with a git, make and setarch that only lay out files, and a counting compiler that prints a count."""

    def run_count(self, candidate_status):
        with tempfile.TemporaryDirectory() as directory:
            tmp = Path(directory).resolve()
            bins = tmp / "bin"
            bins.mkdir()
            executable(bins / "roundhouse", '#!/bin/sh\nmkdir -p "$4"\n')
            executable(
                bins / "git",
                "#!/bin/sh\n"
                'case "$1" in\n'
                '  clone) for last; do :; done; mkdir -p "$last" ;;\n'
                '  -C) mkdir -p "$7" ;;\n'
                "esac\n",
            )
            executable(
                bins / "make",
                "#!/bin/sh\n"
                'dir=$2; for last; do :; done\n'
                '[ "$last" = build/spinel-work ] || exit 0\n'
                'mkdir -p "$dir/build"\n'
                'case "$dir" in *candidate) units=110; status=%d ;; *) units=100; status=0 ;; esac\n'
                'printf \'#!/bin/sh\\necho "spinel-work-step: an_x 3"\\necho "spinel-work: %%s"\\nexit %%s\\n\' "$units" "$status" > "$dir/build/spinel-work"\n'
                'chmod +x "$dir/build/spinel-work"\n' % candidate_status,
            )
            executable(bins / "setarch", '#!/bin/sh\nshift 2\nexec "$@"\n')
            out = tmp / "out"
            result = subprocess.run(
                ["bash", "scripts/ci-spinel-roll-work.sh", "c" * 40, "b" * 40, str(out)],
                cwd=ROOT,
                text=True,
                capture_output=True,
                env={**os.environ, "PATH": f"{bins}:{os.environ['PATH']}", "RUNNER_TEMP": str(tmp), "ROUNDHOUSE_BIN": str(bins / "roundhouse")},
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            return json.loads((out / "work.json").read_text())

    def test_both_revisions_are_counted(self):
        work = self.run_count(0)
        self.assertEqual((work["candidate"]["units"], work["baseline"]["units"]), (110, 100))
        self.assertEqual(work["candidate"]["steps"], {"an_x": 3})

    def test_a_count_printed_by_a_compile_that_failed_is_not_taken(self):
        work = self.run_count(1)
        self.assertEqual((work["candidate"]["units"], work["baseline"]["units"]), (None, 100))


if __name__ == "__main__":
    unittest.main()
