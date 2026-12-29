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
                ["compile work on real-blog grew 50.0% (most in an_fixpoint +7.00G, what no step counts +0.90G, an_cls_facts +0.10G)"],
            )
            # The steps count part of the work: where their sum falls and the whole grows, the growth is beside them.
            write_work(
                directory,
                candidate=18_288_670_032,
                baseline=15_705_063_891,
                candidate_steps={"an_desugar_register": 122_074_273, "an_post_fixpoint": 5_521_422_415, "an_new_step": 40_000_000},
                baseline_steps={"an_desugar_register": 100_000_000, "an_post_fixpoint": 5_828_726_041},
            )
            result, _ = self.verdict(directory, work=False)
            self.assertEqual(
                result["regressions"],
                ["compile work on real-blog grew 16.5% (most in what no step counts +2.83G, an_new_step +0.04G, an_desugar_register +0.02G)"],
            )

    def test_compile_work_that_grew_a_little_moves_the_pin_and_is_kept_to_say(self):
        with tempfile.TemporaryDirectory() as directory:
            self.shard(directory, "toolchain", 0, [], [], [], [])
            steps = {"an_x": 1_000_000_000}
            write_work(directory, candidate=16_750_000_000, baseline=15_890_000_000, candidate_steps={"an_x": 1_060_000_000}, baseline_steps=steps)
            result, _ = self.verdict(directory, work=False)
            self.assertTrue(result["advance"])
            self.assertEqual(result["grew"], {"percent": 5.4, "most": "what no step counts +0.80G, an_x +0.06G"})
            self.assertEqual(roll.grew_report({**result, "advance": False}, "https://example.com/run", commits=lambda good, bad: None), "")
            # Under three percent nothing is kept, and a count that was not taken is the verdict's to report.
            write_work(directory, candidate=16_300_000_000, baseline=15_890_000_000, candidate_steps=steps, baseline_steps=steps)
            self.assertIsNone(self.verdict(directory, work=False)[0]["grew"])
            write_work(directory, candidate=None, baseline=15_890_000_000)
            self.assertIsNone(roll.work_grew(directory))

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

    def roll(self, directory, issues=(), pinned=None, notes=(), changed=None, body="", items=None, grew=None, grown=(), **env):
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
            # Not the real client: what it reads is answered from files as `--jq` would print it, and every other call is only recorded.
            executable(
                directory / "bin/gh",
                f'#!/bin/sh\nif [ "$1 $2" = "$GH_FAILS" ]; then exit 1; fi\n'
                f'if [ "$1 $2" = "issue list" ]; then case "$*" in *"pin shares"*) cat "{directory}/notes" ;; *"real-blog grew"*) cat "{directory}/grew" ;;\n'
                f'  *) cat "{directory}/issues" ;; esac\n'
                f'elif [ "$1 $2" = "issue view" ]; then cat "{directory}/body"\n'
                f'elif [ "$1" = api ]; then cat "{directory}/commits"\n'
                f'else echo "$@" >> "{directory}/gh.log"; fi\n',
            )
        (directory / "issues").write_text("".join(f"{number}\n" for number in issues))
        (directory / "notes").write_text("".join(f"{number}\n" for number in notes))
        (directory / "grew").write_text("".join(f"{number}\n" for number in grown))
        (directory / "body").write_text(body)
        (directory / "commits").write_text("1fa6e47297 Split a splatted call on a boxed value\n2db9960964 Spread a splat pushed onto a built Array\n")
        if changed is not None or items is not None or grew is not None:
            (work / "spinel-roll-verdict").mkdir(exist_ok=True)
            (work / "spinel-roll-verdict/verdict.json").write_text(
                json.dumps({
                    "advance": env.get("ADVANCE") == "true", "candidate": self.CANDIDATE, "baseline": self.PINNED,
                    "work": "Compile work on real-blog: 15.89G to 16.75G units (+5.4%)." if grew else "",
                    "changed": changed or [], "items": items or [], "grew": grew,
                })
            )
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

    def test_a_roll_that_advances_over_a_shared_failure_that_changed_leaves_a_note(self):
        changed = ["Campfire's build: on the candidate, a; on the pinned revision, b"]
        with tempfile.TemporaryDirectory() as directory:
            done, calls, pin, _ = self.roll(directory, issues=[3006], changed=changed, ADVANCE="true")
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertEqual(pin, self.CANDIDATE)
            self.assertEqual([call.split()[:2] for call in calls], [["issue", "close"], ["issue", "create"]])
            self.assertIn("--title A failure the Spinel pin shares changed what it says", calls[1])
            body = (Path(directory) / "work/spinel-roll-verdict/changed.md").read_text()
            self.assertIn("- Campfire's build: on the candidate, a; on the pinned revision, b", body)
            self.assertIn("https://example.com/run", body)
            # A run again after the pin moved still writes the note, and a verdict that cannot be read is a warning, not a second issue.
            done, calls, _, _ = self.roll(directory, changed=changed, ADVANCE="true")
            self.assertEqual([call.split()[:2] for call in calls], [["issue", "create"]])
            (Path(directory) / "work/spinel-roll-verdict/verdict.json").write_text("{")
            done, calls, _, _ = self.roll(directory, ADVANCE="true")
            self.assertEqual((done.returncode, calls), (0, []), done.stderr)
            self.assertIn("::warning::the note on what changed", done.stdout)
        with tempfile.TemporaryDirectory() as directory:
            done, calls, _, _ = self.roll(directory, notes=[3200], changed=changed, ADVANCE="true")
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertEqual([call.split()[:3] for call in calls], [["issue", "edit", "3200"]])
        with tempfile.TemporaryDirectory() as directory:
            done, calls, _, _ = self.roll(directory, changed=[], ADVANCE="true")
            self.assertEqual((done.returncode, calls), (0, []), done.stderr)
        with tempfile.TemporaryDirectory() as directory:
            done, calls, pin, _ = self.roll(directory, changed=changed)
            self.assertEqual((done.returncode, pin), (1, self.PINNED))
            self.assertEqual([call.split()[:2] for call in calls], [["issue", "create"]])
            self.assertIn("--title Spinel roll is blocked", calls[0])

    def test_a_roll_that_holds_says_where_each_failure_starts_and_keeps_it_in_the_issue(self):
        earlier = "e" * 40
        items = [
            {"key": "toolchain:aasm::fires", "heading": "regressions", "line": "spinel: set.rb:637: no"},
            {"key": "toolchain:registry::runs", "heading": "regressions", "line": "contract.rb:621: error: passing"},
        ]
        kept = roll.starts_report(
            {"pin": self.PINNED, "whole": earlier, "unknown": {}, "starts": {"toolchain:aasm::fires": [{"good": self.PINNED, "bad": earlier, "line": "spinel: set.rb:637: no", "seen": earlier}]}},
            commits=lambda good, bad: None,
        )
        with tempfile.TemporaryDirectory() as directory:
            done, calls, _, _ = self.roll(directory, issues=[3133], body=f"## Spinel roll: blocked\n{kept}", items=items)
            self.assertEqual(done.returncode, 1, done.stderr)
            self.assertEqual([call.split()[:3] for call in calls], [["issue", "edit", "3133"]])
            self.assertIn("--body-file spinel-roll-verdict/report.md.issue", calls[0])
            report = (Path(directory) / "work/spinel-roll-verdict/report.md").read_text()
            self.assertEqual((Path(directory) / "work/spinel-roll-verdict/report.md.issue").read_text(), report)
            # The failure the issue already knew keeps its range; the new one starts after the roll before this one.
            self.assertIn(f"#### `{self.PINNED[:10]}...{earlier[:10]}`", report)
            self.assertIn("- `aasm::fires` (toolchain): spinel: set.rb:637: no", report)
            self.assertIn(f"#### `{earlier[:10]}...{self.CANDIDATE[:10]}`", report)
            self.assertIn("- `registry::runs` (toolchain): contract.rb:621: error: passing", report)
            self.assertIn("<details><summary>2 commits</summary>", report)
            self.assertIn("- `1fa6e47297` Split a splatted call on a boxed value", report)
            self.assertLess(report.index("### Where each failure starts"), report.index("[The run]"))
            state = roll.read_starts(report, self.PINNED)
            self.assertEqual(state["whole"], self.CANDIDATE)
            self.assertEqual(sorted(state["starts"]), ["toolchain:aasm::fires", "toolchain:registry::runs"])
        with tempfile.TemporaryDirectory() as directory:
            # A run that ended before its lanes were compared keeps what the issue had.
            done, _, _, _ = self.roll(directory, issues=[3133], body=f"## Spinel roll: blocked\n{kept}")
            report = (Path(directory) / "work/spinel-roll-verdict/report.md").read_text()
            self.assertIn("The run ended before its Spinel lanes were compared", report)
            self.assertEqual(roll.read_starts(report, self.PINNED)["whole"], earlier)
        with tempfile.TemporaryDirectory() as directory:
            done, calls, _, _ = self.roll(directory, issues=[3133], items=items, ADVANCE="true")
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertNotIn("Where each failure starts", (Path(directory) / "work/spinel-roll-verdict/report.md").read_text())

    def test_a_roll_that_moves_the_pin_onto_more_compile_work_says_so_in_an_issue_of_its_own(self):
        grew = {"percent": 5.4, "most": "what no step counts +0.80G, an_x +0.06G"}
        with tempfile.TemporaryDirectory() as directory:
            done, calls, pin, log = self.roll(directory, issues=[3310], grew=grew, ADVANCE="true")
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertEqual(pin, self.CANDIDATE)
            self.assertEqual([call.split()[:2] for call in calls], [["issue", "close"], ["issue", "create"]])
            self.assertIn("--title Compile work on real-blog grew with a Spinel roll", calls[1])
            body = (Path(directory) / "work/spinel-roll-verdict/grew.md").read_text()
            self.assertIn("compiling real-blog takes 5.4% more work on it", body)
            self.assertIn("Compile work on real-blog: 15.89G to 16.75G units (+5.4%).", body)
            self.assertIn("Most in what no step counts +0.80G, an_x +0.06G.", body)
            self.assertIn("<details><summary>2 commits</summary>", body)
            self.assertIn("https://example.com/run", body)
            self.assertIn("Compile work on real-blog: 15.89G to 16.75G units (+5.4%).", log)
        with tempfile.TemporaryDirectory() as directory:
            # The next roll that grew is one more comment: the range before it is still to be looked into.
            done, calls, _, _ = self.roll(directory, grown=[3400], grew=grew, ADVANCE="true")
            self.assertEqual([call.split()[:3] for call in calls], [["issue", "comment", "3400"]])
        with tempfile.TemporaryDirectory() as directory:
            # A roll that holds says it in its own issue, and one that did not grow says nothing.
            done, calls, _, _ = self.roll(directory, grew=grew)
            self.assertEqual([call.split()[:2] for call in calls], [["issue", "create"]])
            self.assertIn("--title Spinel roll is blocked", calls[0])
            done, calls, _, _ = self.roll(directory, grew=None, changed=[], ADVANCE="true")
            self.assertEqual(calls, [])

    def test_an_issue_that_cannot_be_read_is_not_written_over(self):
        items = [{"key": "toolchain:x", "heading": "regressions", "line": ""}]
        with tempfile.TemporaryDirectory() as directory:
            # The ranges the issue keeps would start over from the pin, so the roll stops before its edit.
            done, calls, _, _ = self.roll(directory, issues=[3133], items=items, GH_FAILS="issue view")
            self.assertEqual((done.returncode, calls), (1, []), done.stderr)
            self.assertIn("::error::issue #3133 was not read", done.stdout)
            done, calls, _, _ = self.roll(directory, issues=[3133], items=items, GH_FAILS="issue list")
            self.assertEqual((done.returncode, calls), (1, []), done.stderr)
            # A dry run writes nothing, so it still says what it found.
            for fails in ("issue view", "issue list"):
                done, calls, _, _ = self.roll(directory, issues=[3133], items=items, GH_FAILS=fails, WRITE="false")
                self.assertEqual((done.returncode, calls), (0, []), done.stderr)
                self.assertIn("dry run", done.stdout)
                self.assertIn("### Where each failure starts", (Path(directory) / "work/spinel-roll-verdict/report.md").read_text())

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


class Starts(unittest.TestCase):
    PIN, A, B, C = "0" * 40, "a" * 40, "b" * 40, "c" * 40

    def after(self, state, candidate, *items):
        return roll.next_starts(state, {"candidate": candidate, "items": [dict(zip(("key", "heading", "line"), item)) for item in items]})

    def fresh(self):
        return roll.read_starts("", self.PIN)

    def test_a_failure_starts_between_the_roll_before_and_the_roll_that_saw_it(self):
        state = self.after(self.fresh(), self.A, ("toolchain:x", "regressions", "spinel: a.rb:1: no"))
        self.assertEqual(state["starts"]["toolchain:x"], [{"good": self.PIN, "bad": self.A, "line": "spinel: a.rb:1: no", "seen": self.A}])
        state = self.after(state, self.B, ("toolchain:x", "regressions", "spinel: a.rb:1: no"), ("framework:y", "regressions", ""))
        # The range of the first does not grow, and the second starts after the roll that did not have it.
        self.assertEqual((state["starts"]["toolchain:x"][0]["good"], state["starts"]["toolchain:x"][0]["bad"]), (self.PIN, self.A))
        self.assertEqual((state["starts"]["framework:y"][0]["good"], state["starts"]["framework:y"][0]["bad"]), (self.A, self.B))
        state = self.after(state, self.C, ("framework:y", "regressions", "spinel: b.rb:2: no"))
        # A failure that is gone is forgotten, and a sentence learned later fills in the range it already had.
        self.assertEqual(state["starts"], {"framework:y": [{"good": self.A, "bad": self.B, "line": "spinel: b.rb:2: no", "seen": self.C}]})

    def test_a_candidate_heavier_than_the_lightest_of_this_pin_is_said_with_the_commits_between(self):
        def rolled(state, candidate, units):
            return roll.next_starts(state, {"candidate": candidate, "units": units, "items": [{"key": "campfire", "heading": "regressions", "line": "spinel: no"}]})

        state = rolled(self.fresh(), self.A, 13_320_000_000)
        self.assertNotIn("since the lightest", roll.starts_report(state, commits=lambda good, bad: None))
        # 1.1% over the roll before, then 4.4%: neither step alone, and the two together, against the lightest.
        state = rolled(state, self.B, 13_600_000_000)
        self.assertNotIn("since the lightest", roll.starts_report(state, commits=lambda good, bad: None))
        state = rolled(state, self.C, 14_210_000_000)
        report = roll.starts_report(state, commits=lambda good, bad: None)
        self.assertIn("takes 14.21G units on this candidate, 6.7% more than on `aaaaaaaaaa` (13.32G)", report)
        self.assertIn(f"compare/{self.A}...{self.C}", report)
        # What the issue kept is what the next roll reads, and a lighter candidate is the new one to compare with.
        state = roll.read_starts(report, self.PIN)
        self.assertEqual((state["light"], state["last"]), ({"units": 13_320_000_000, "at": self.A}, {"units": 14_210_000_000, "at": self.C}))
        state = rolled(state, "d" * 40, 13_000_000_000)
        self.assertEqual(state["light"]["at"], "d" * 40)
        self.assertNotIn("since the lightest", roll.starts_report(state, commits=lambda good, bad: None))
        # A roll that counted nothing says nothing and keeps the lightest; another pin starts over.
        state = rolled(state, "e" * 40, None)
        self.assertEqual((state["light"]["at"], state["last"]), ("d" * 40, None))
        self.assertNotIn("since the lightest", roll.starts_report(state, commits=lambda good, bad: None))
        self.assertIsNone(roll.read_starts(roll.starts_report(state, commits=lambda good, bad: None), "9" * 40)["light"])
        self.assertIsNone(roll.read_starts('<!-- spinel-roll-starts: {"pin":"' + self.PIN + '","whole":"' + self.PIN + '","words":[],"starts":{},"unknown":{},"light":["x",3]} -->', self.PIN)["light"])

    def test_another_sentence_is_a_second_start_after_the_roll_that_last_said_the_first(self):
        state = self.after(self.fresh(), self.A, ("toolchain:x", "regressions", "spinel: /tmp/1/a.rb:1: no"))
        state = self.after(state, self.B, ("toolchain:x", "regressions", "spinel: /tmp/2/a.rb:1: no"))
        self.assertEqual(len(state["starts"]["toolchain:x"]), 1)
        state = self.after(state, self.C, ("toolchain:x", "regressions", "LLVM ERROR: out of memory"))
        self.assertEqual([(e["good"], e["bad"]) for e in state["starts"]["toolchain:x"]], [(self.PIN, self.A), (self.B, self.C)])
        for candidate in ("d" * 40, "e" * 40, "f" * 40):
            state = self.after(state, candidate, ("toolchain:x", "regressions", f"spinel: another sentence at {candidate[0]}"))
        # The first start is kept however many follow.
        self.assertEqual(len(state["starts"]["toolchain:x"]), roll.KEPT_STARTS)
        self.assertEqual(state["starts"]["toolchain:x"][0]["bad"], self.A)

    def test_a_sentence_whose_numbers_moved_is_the_same_sentence(self):
        first = "spinel: runtime/active_record/relation.rb:4220: unsupported call: node 395753 (CallNode `find`) recv=ConstantReadNode/ty48 argc=0"
        moved = "spinel: runtime/active_record/relation.rb:4251: unsupported call: node 396829 (CallNode `find`) recv=ConstantReadNode/ty48 argc=0"
        state = self.after(self.fresh(), self.A, ("toolchain:x", "regressions", first), ("toolchain:y", "regressions", moved.replace("396829", "1")))
        state = self.after(state, self.B, ("toolchain:x", "regressions", moved), ("toolchain:y", "regressions", moved))
        self.assertEqual([(e["good"], e["bad"]) for e in state["starts"]["toolchain:x"]], [(self.PIN, self.A)])
        report = roll.starts_report(state, commits=lambda good, bad: None)
        self.assertIn("- 2 tests: spinel: runtime/active_record/relation.rb:4220: unsupported call: node 395753 (CallNode `find`)", report)
        self.assertEqual(roll.both_said("/tmp/spinel_out_6802_0.c:29859: error: use of undeclared identifier 'gv___spinel_ver_3074'", "/tmp/spinel_out_7238_0.c:29908: error: use of undeclared identifier 'gv___spinel_ver_3092'")[1], False)
        self.assertEqual(roll.both_said(first, first.replace("find", "warn"))[1], True)
        # An issue written while the numbers counted keeps the same sentence twice: the second goes, and the first range stays.
        twice = {"pin": self.PIN, "whole": self.B, "unknown": {}, "starts": {"toolchain:x": [
            {"good": self.PIN, "bad": self.A, "line": first, "seen": self.A},
            {"good": self.A, "bad": self.B, "line": moved, "seen": self.B},
        ]}}
        again = self.after(twice, self.C, ("toolchain:x", "regressions", moved.replace("4251", "4260")))
        self.assertEqual([(e["good"], e["bad"], e["seen"]) for e in again["starts"]["toolchain:x"]], [(self.PIN, self.A, self.C)])

    def test_what_a_roll_could_not_decide_keeps_the_last_roll_that_could(self):
        state = self.after(self.fresh(), self.A, ("toolchain:x", "undetermined", ""))
        self.assertEqual((state["unknown"], state["whole"]), ({"toolchain:x": self.PIN}, self.A))
        state = self.after(state, self.B, ("toolchain:x", "regressions", ""))
        self.assertEqual((state["starts"]["toolchain:x"][0]["good"], state["starts"]["toolchain:x"][0]["bad"]), (self.PIN, self.B))
        # A shard without a result names none of its tests: theirs are kept, and the next failure starts after the last whole roll.
        gap = roll.next_starts(state, {"candidate": self.C, "items": [{"key": "shard:toolchain-2", "heading": "undetermined", "gap": True}]})
        self.assertEqual((gap["starts"], gap["whole"]), (state["starts"], self.B))
        late = self.after(gap, "d" * 40, ("toolchain:x", "regressions", ""), ("toolchain:z", "regressions", ""))
        self.assertEqual(late["starts"]["toolchain:z"][0]["good"], self.B)
        # What the roll with a shard missing did decide is not kept: the test passed when run again, or fails on the pin too.
        for heading in ("recovered", "shared"):
            named = roll.next_starts(
                state,
                {"candidate": self.C, "items": [{"key": "shard:toolchain-2", "heading": "undetermined", "gap": True}, {"key": "toolchain:x", "heading": heading, "line": ""}]},
            )
            self.assertEqual(named["starts"], {})

    def test_the_starts_of_another_pin_are_not_read(self):
        state = self.after(self.fresh(), self.A, ("campfire", "regressions", "spinel: h.rb:32: --rbs seed --> contradicted"))
        report = roll.starts_report(state, commits=lambda good, bad: ["1fa6e47297 Split a splatted call"] * (roll.SHOWN_COMMITS + 2))
        self.assertIn("- Campfire's build: spinel: h.rb:32: --rbs seed --> contradicted", report)
        self.assertIn(f"<details><summary>{roll.SHOWN_COMMITS + 2} commits</summary>", report)
        self.assertIn("- and 2 more", report)
        # The sentence's own arrow does not end the comment that keeps the state.
        self.assertEqual(roll.read_starts(report, self.PIN), state)
        self.assertEqual(roll.read_starts(report, self.A), {"pin": self.A, "whole": self.A, "unknown": {}, "starts": {}, "light": None, "last": None})
        self.assertEqual(roll.read_starts("<!-- spinel-roll-starts: {not json -->", self.PIN), self.fresh())
        self.assertNotIn("Where each failure starts", roll.starts_report(self.fresh()))
        for n, candidate in enumerate("bcde"):
            state = self.after(state, candidate * 40, *((f"toolchain:t{i}", "regressions", "") for i in range(n + 1)), ("campfire", "regressions", ""))
        many = roll.starts_report(state, commits=lambda good, bad: ["1fa6e47297 Split a splatted call"])
        self.assertEqual((many.count("#### `"), many.count("<details>")), (5, roll.LISTED_RANGES))

    def test_one_sentence_that_stops_many_tests_is_said_once(self):
        items = [(f"toolchain:t{i:02d}", "regressions", f"spinel: /tmp/{i}/headers.rb:32: --rbs seed contradicted") for i in range(roll.NAMED_TESTS + 3)]
        state = self.after(self.fresh(), self.A, *items, ("toolchain:alone", "regressions", "LLVM ERROR: out of memory"), ("framework:q1", "regressions", ""), ("framework:q2", "regressions", ""))
        report = roll.starts_report(state, commits=lambda good, bad: None)
        self.assertIn(f"- {roll.NAMED_TESTS + 3} tests: spinel: /tmp/0/headers.rb:32: --rbs seed contradicted\n  - `t00` (toolchain), `t01` (toolchain)", report)
        self.assertIn("`t11` (toolchain), and 3 more\n", report)
        self.assertIn("- `alone` (toolchain): LLVM ERROR: out of memory", report)
        self.assertIn("- 2 tests, with no sentence quoted\n  - `q1` (framework), `q2` (framework)", report)
        self.assertEqual(report.count("headers.rb:32"), 2)
        # The directory of the first is kept for all: it was the run's own, and the sentence is what is compared.
        kept = roll.read_starts(report, self.PIN)
        self.assertEqual(kept["starts"]["toolchain:t05"][0]["line"], "spinel: /tmp/0/headers.rb:32: --rbs seed contradicted")
        self.assertEqual({key: [dict(e, line="") for e in entries] for key, entries in kept["starts"].items()}, {key: [dict(e, line="") for e in entries] for key, entries in state["starts"].items()})
        self.assertEqual(len(self.after(kept, self.B, *items)["starts"]["toolchain:t05"]), 1)

    def test_what_is_kept_and_what_is_written_fit_an_issue(self):
        word = lambda i: "".join(chr(97 + int(digit)) for digit in str(i))
        many = [(f"toolchain:{'t' * 60}{i:04d}", "regressions", f"spinel: a.rb:1: a sentence of its own, {word(i)} {'x' * 200}") for i in range(40)]
        unknown = [(f"toolchain:{'u' * 60}{i:04d}", "undetermined", "") for i in range(400)]
        state = self.after(self.fresh(), self.A, *many, *unknown)
        self.assertEqual((len(state["starts"]), len(state["unknown"])), (40, 400))
        kept = roll.read_starts(roll.starts_report(state, commits=lambda good, bad: None), self.PIN)
        # What was not decided is let go first: its tests start again from the last whole roll.
        self.assertEqual((kept["starts"], kept["unknown"], kept["whole"]), (state["starts"], {}, self.A))
        huge = self.after(self.fresh(), self.A, *((f"toolchain:{'t' * 60}{i:04d}", "regressions", f"spinel: a.rb:1: {word(i)} {'x' * 250}") for i in range(300)))
        self.assertLessEqual(len(roll.kept_starts(huge)), roll.KEPT_CHARACTERS)
        self.assertEqual(roll.read_starts(roll.starts_report(huge, commits=lambda good, bad: None), self.PIN)["starts"], {})
        tail = roll.starts_report(self.after(self.fresh(), self.A, ("toolchain:x", "regressions", "spinel: a.rb:1: no")), commits=lambda good, bad: None) + "\n[The run](https://example.com/run)\n"
        head = "## Spinel roll: blocked\n\nCandidate `c`, pinned `b`.\n\n### Fail on the candidate, pass on the pinned revision\n\n" + "".join(f"- `t{i}` (toolchain shard 1): {'y' * 300}\n" for i in range(150))
        head += "\n### Not decided\n\n" + "".join(f"- `u{i}` (toolchain shard 2): not run again\n" for i in range(250))
        fitted = roll.fit(head + tail)
        self.assertLessEqual(len(fitted), roll.ISSUE_CHARACTERS)
        self.assertTrue(fitted.endswith(tail))
        self.assertIn("### Not decided\n\n- `u0` (toolchain shard 2): not run again\n", fitted)
        self.assertRegex(fitted, r"- and \d+ more: the run's summary names them all\n\n### Not decided")
        self.assertEqual(roll.fit("## Spinel roll: blocked\n\n- one\n" + tail), "## Spinel roll: blocked\n\n- one\n" + tail)

    def test_the_verdict_names_what_each_item_is(self):
        with tempfile.TemporaryDirectory() as directory:
            directory = Path(directory)
            write_work(directory)
            (directory / "toolchain-0.json").write_text(json.dumps({"failed": ["x"], "unsettled": [], "unchecked": ["u"]}))
            write_records(directory / "toolchain-0-baseline.jsonl", [record("x", True)])
            write_records(directory / "toolchain-0-candidate.jsonl", [record("x", False)])
            result, _ = roll.verdict(directory, [("toolchain", 0), ("toolchain", 1)], [("spinel-build", "failure")], "c" * 40, "b" * 40)
            self.assertEqual(
                result["items"],
                [
                    {"key": "lane:spinel-build", "heading": "undetermined", "gap": True},
                    {"key": "toolchain:x", "heading": "regressions", "line": ""},
                    {"key": "toolchain:u", "heading": "undetermined", "line": ""},
                    {"key": "shard:toolchain-1", "heading": "undetermined", "gap": True},
                ],
            )


class Campfire(unittest.TestCase):
    REFUSAL = "spinel: app/controllers/messages_controller.rb:29: a typed Hash is passed to `create_with_attachment!`"

    def built(self, directory, emit=0, candidate=None, baseline=None, said=REFUSAL, pinned_said=None):
        directory = Path(directory)
        (directory / "emit.status").write_text(f"{emit}\n")
        (directory / "emit.log").write_text("roundhouse: error: no such app\n")
        for name, code in (("candidate", candidate), ("baseline", baseline)):
            if code is not None:
                (directory / f"{name}.status").write_text(f"{code}\n")
                (directory / f"{name}.log").write_text(
                    "spin build\n"
                    "spinel: warning: --rbs ivar pin @id dropped on Account: ancestor ApplicationRecord holds it as poly\n"
                    f"{pinned_said if name == 'baseline' and pinned_said else said}\n"
                    "spinel: 1 refusal, nothing written\nspinel: the generated C is kept at /tmp/x.c\nmake: *** [build] Error 1\n"
                )
        (directory / "campfire.json").write_text(json.dumps(roll.read_campfire(directory)))
        return roll.campfire_verdict(directory)

    def test_a_build_the_candidate_passes_holds_nothing(self):
        with tempfile.TemporaryDirectory() as directory:
            self.assertEqual(self.built(directory, candidate=0), (None, ""))

    def test_a_build_only_the_candidate_fails_is_a_regression_and_says_what_was_refused(self):
        with tempfile.TemporaryDirectory() as directory:
            self.assertEqual(self.built(directory, candidate=2, baseline=0), ("regressions", f"Campfire's build: {self.REFUSAL}"))

    def test_a_campfire_job_that_left_no_result_says_how_it_ended(self):
        step = "Build Campfire with the candidate, and with the pinned Spinel if that fails"
        job = {
            "id": 7,
            "conclusion": "failure",
            "steps": [
                {"name": "Set up job", "conclusion": "success", "started_at": "2026-12-29T10:01:00Z", "completed_at": "2026-12-29T10:01:01Z"},
                {"name": step, "conclusion": "failure", "started_at": "2026-12-29T10:01:30Z", "completed_at": "2026-12-29T10:49:37Z"},
                {"name": "Run actions/upload-artifact@v7", "conclusion": "skipped", "started_at": None, "completed_at": None},
            ],
        }
        shut = "The runner has received a shutdown signal. This can happen when the runner service is stopped."
        with tempfile.TemporaryDirectory() as directory:
            directory = Path(directory)
            logs = directory / "logs"
            logs.mkdir()
            # No job on record: the bare sentence, as before.
            self.assertEqual(roll.campfire_judged(directory, logs)[1], "Campfire's build: no result")
            (logs / "campfire-job.json").write_text("")
            self.assertEqual(roll.campfire_judged(directory, logs)[1], "Campfire's build: no result")
            (logs / "campfire-job.json").write_text("{not json")
            self.assertEqual(roll.campfire_judged(directory, logs)[1], "Campfire's build: no result")
            (logs / "campfire-job.json").write_text(json.dumps(job))
            ended = f'Campfire\'s build: no result, its job ended as failure in "{step}" after 48 min'
            self.assertEqual(roll.campfire_judged(directory, logs), ("undetermined", ended, False))
            (logs / "campfire.log").write_text(f"2026-12-29T10:49:37.1Z ##[error]{shut}\n2026-12-29T10:49:37.2Z ##[error]Process completed with exit code 143.\n")
            self.assertEqual(roll.campfire_judged(directory, logs)[1], f"{ended}: {shut}")
            # It is not decided, and holds the pin.
            write_work(directory)
            result, report = roll.verdict(directory, [], [], "c" * 40, "b" * 40, campfire=True, logs=logs)
            self.assertFalse(result["advance"])
            self.assertIn(f"- {ended}: {shut}", report)
            # A job its limit cancelled, with no step that failed and no log.
            (logs / "campfire.log").unlink()
            (logs / "campfire-job.json").write_text(json.dumps({"id": 7, "conclusion": "cancelled", "steps": [dict(job["steps"][1], conclusion="cancelled")]}))
            self.assertEqual(roll.campfire_judged(directory, logs)[1], f'Campfire\'s build: no result, its job ended as cancelled in "{step}" after 48 min')
            (logs / "campfire-job.json").write_text(json.dumps({"id": 7, "conclusion": "skipped", "steps": []}))
            self.assertEqual(roll.campfire_judged(directory, logs)[1], "Campfire's build: no result, its job ended as skipped")
            # A result the build left is read as before, whatever the job said.
            (logs / "campfire-job.json").write_text(json.dumps(job))
            self.built(directory, candidate=2, baseline=0)
            self.assertEqual(roll.campfire_judged(directory, logs)[0], "regressions")

    def test_a_build_both_revisions_fail_is_not_the_candidates(self):
        with tempfile.TemporaryDirectory() as directory:
            self.assertEqual(self.built(directory, candidate=2, baseline=2)[0], "shared")

    def test_a_build_both_fail_for_another_reason_says_both_and_is_marked(self):
        seed = "spinel: /tmp/a/runtime/action_dispatch/headers.rb:32: --rbs seed contradicted: Headers#[] is declared to return String"
        with tempfile.TemporaryDirectory() as directory:
            self.assertEqual(roll.campfire_judged(Path(directory)), ("undetermined", "Campfire's build: no result", False))
            self.built(directory, candidate=2, baseline=2)
            self.assertEqual(roll.campfire_judged(directory), ("shared", f"Campfire's build: {self.REFUSAL}", False))
            self.built(directory, candidate=2, baseline=2, said=seed, pinned_said=self.REFUSAL)
            self.assertEqual(
                roll.campfire_judged(directory),
                ("shared", f"Campfire's build: on the candidate, {seed}; on the pinned revision, {self.REFUSAL}", True),
            )
            # The same sentence under another build directory is the same reason.
            self.built(directory, candidate=2, baseline=2, said=seed, pinned_said=seed.replace("/tmp/a/", "/tmp/b/"))
            self.assertEqual(roll.campfire_judged(directory), ("shared", f"Campfire's build: {seed}", False))
            # A path that is the program's own word, not a file's directory, still tells two failures apart.
            self.assertEqual(roll.both_said("FAIL S#c: GET /users/new/edit returned 500", "FAIL S#c: GET /accounts/new/edit returned 500")[1], True)
            self.assertEqual(roll.both_said("/tmp/a/set.rb:637: error: x", "/home/b/set.rb:637: error: x")[1], False)
            # One long sentence under two directories is cut at two places, and is still one sentence.
            long = "set.rb:637: error: " + "a general Array is passed " * 20
            self.assertEqual(roll.both_said(("spinel-dist/" + long)[:300], ("spinel-dist-baseline/" + long)[:300])[1], False)
            self.assertEqual(roll.both_said(("spinel-dist/" + long)[:300], ("spinel-dist-baseline/" + long.replace("Array", "Hash"))[:300])[1], True)
            write_work(Path(directory))
            self.built(directory, candidate=2, baseline=2, said=seed, pinned_said=self.REFUSAL)
            result, _ = roll.verdict(directory, [], [], "c" * 40, "b" * 40, campfire=True)
            self.assertTrue(result["advance"])
            self.assertEqual(len(result["changed"]), 1)
            self.assertIn("- Campfire's build: on the candidate, ", roll.changed_report(result, "https://example.com/run"))
            self.assertEqual(roll.changed_report({**result, "changed": []}, "https://example.com/run"), "")

    def test_an_emit_that_fails_is_not_the_candidates(self):
        with tempfile.TemporaryDirectory() as directory:
            key, note = self.built(directory, emit=1)
            self.assertEqual(key, "shared")
            self.assertIn("no such app", note)

    def test_what_is_quoted_is_the_refusal_not_a_warning_before_it_nor_makes_last_word(self):
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory) / "build.log"
            log.write_text("spinel: warning: a seed is ignored\nspinel: 2 refusals, nothing written\nmake: *** [build] Error 1\n")
            self.assertEqual(roll.said(log), "spinel: 2 refusals, nothing written")
            log.write_text("cc -c app.c\napp.c:12:3: error: use of undeclared identifier 'x'\nwarning: unused\nmake: *** [build] Error 1\n")
            self.assertEqual(roll.said(log), "app.c:12:3: error: use of undeclared identifier 'x'")
            log.write_text("Killed\n")
            self.assertEqual(roll.said(log), "Killed")
            self.assertEqual(roll.said(Path(directory) / "absent.log"), "no output")

    def test_a_build_without_an_answer_holds_the_pin(self):
        with tempfile.TemporaryDirectory() as directory:
            self.assertEqual(roll.campfire_verdict(directory), ("undetermined", "Campfire's build: no result"))
            self.assertEqual(self.built(directory)[0], "undetermined")
            self.assertEqual(self.built(directory, candidate=124)[0], "undetermined")

    def test_a_pinned_build_that_was_stopped_has_not_shown_it_fails_too(self):
        for code in (124, 137):
            with tempfile.TemporaryDirectory() as directory:
                key, note = self.built(directory, candidate=2, baseline=code)
                self.assertEqual(key, "undetermined", f"exit {code} is timeout(1)'s, not the build's")
                self.assertIn("was stopped at the build's limit on the pinned revision", note)
                self.assertIn(self.REFUSAL, note)

    def test_a_candidate_stopped_at_the_limit_that_the_pinned_revision_builds_within_is_held(self):
        with tempfile.TemporaryDirectory() as directory:
            self.assertEqual(self.built(directory, candidate=124, baseline=0), ("regressions", "Campfire's build: stopped at the build's limit"))
            # The stop is the item's sentence: a refusal fixed since is not what the issue goes on quoting for it.
            write_work(Path(directory))
            result, _ = roll.verdict(directory, [], [], "c" * 40, "b" * 40, campfire=True)
            self.assertEqual([item["line"] for item in result["items"] if item["key"] == "campfire"], ["stopped at the build's limit"])
            starts = {"pin": "b" * 40, "whole": "1" * 40, "unknown": {}, "light": None, "last": None,
                      "starts": {"campfire": [{"good": "b" * 40, "bad": "1" * 40, "line": "spinel: unsupported a splat", "seen": "2" * 40}]}}
            kept = roll.next_starts(starts, result)["starts"]["campfire"]
            self.assertEqual([(entry["good"], entry["bad"], entry["line"]) for entry in kept],
                             [("b" * 40, "1" * 40, "spinel: unsupported a splat"), ("2" * 40, "c" * 40, "stopped at the build's limit")])

    def test_an_emit_without_a_result_is_not_read_as_a_failure_both_share(self):
        with tempfile.TemporaryDirectory() as directory:
            (Path(directory) / "campfire.json").write_text(json.dumps(roll.read_campfire(directory)))
            self.assertEqual(roll.campfire_verdict(directory), ("undetermined", "Campfire's build: the emit left no result"))

    def test_the_verdict_reads_campfire_only_where_it_was_built(self):
        with tempfile.TemporaryDirectory() as directory:
            write_work(directory)
            result, _ = roll.verdict(directory, [], [], "c" * 40, "b" * 40)
            self.assertTrue(result["advance"])
            result, report = roll.verdict(directory, [], [], "c" * 40, "b" * 40, campfire=True)
            self.assertFalse(result["advance"])
            self.assertIn("Campfire's build: no result", report)
            self.built(directory, candidate=2, baseline=0)
            result, report = roll.verdict(directory, [], [], "c" * 40, "b" * 40, campfire=True)
            self.assertFalse(result["advance"])
            self.assertIn(f"- Campfire's build: {self.REFUSAL}", report)
            self.built(directory, candidate=0)
            self.assertTrue(roll.verdict(directory, [], [], "c" * 40, "b" * 40, campfire=True)[0]["advance"])

    def test_a_campfire_build_that_passed_says_how_long_it_took(self):
        with tempfile.TemporaryDirectory() as directory:
            write_work(directory)

            def judged(candidate, baseline=None):
                self.built(directory, candidate=candidate, baseline=baseline)
                (Path(directory) / "candidate.seconds").write_text("1380\n")
                (Path(directory) / "campfire.json").write_text(json.dumps(roll.read_campfire(directory)))
                return roll.verdict(directory, [], [], "c" * 40, "b" * 40, campfire=True)[0]

            passed = judged(0)
            self.assertTrue(passed["advance"])
            self.assertTrue(passed["work"].endswith(" Campfire built in 23 min on the candidate."), passed["work"])
            # Not for a build that failed: its time is the time to where it stopped.
            self.assertNotIn("Campfire built in", judged(2, baseline=0)["work"])
            # Nor where Campfire was not built at all.
            self.assertNotIn("Campfire built in", roll.verdict(directory, [], [], "c" * 40, "b" * 40)[0]["work"])

    @unittest.skipUnless(shutil.which("timeout"), "the build step runs under timeout(1)")
    def test_the_step_builds_on_the_pinned_revision_only_when_the_candidate_fails(self):
        for candidate_code, expected in ((0, {"candidate": True, "baseline": None}), (2, {"candidate": False, "baseline": True})):
            with tempfile.TemporaryDirectory() as directory:
                directory = Path(directory)
                emitter = executable(
                    directory / "roundhouse",
                    '#!/bin/sh\nwhile [ "$1" != -o ]; do shift; done\nmkdir -p "$2/app" "$2/test"\n: > "$2/main.rb"; : > "$2/app/a.rb"; : > "$2/test/t.rb"\necho emitted\n',
                )
                for name, code in (("candidate", candidate_code), ("baseline", 0)):
                    (directory / name).mkdir()
                    for tool in ("spinel", "spin", "spinel_rbs_extract", "spinel-cext-build"):
                        executable(directory / name / tool, "#!/bin/sh\nexit 0\n")
                    executable(directory / name / "make", f'#!/bin/sh\necho "spinel: refused by {name}"\nexit {code}\n')
                # What an earlier run left where this one writes: a tree and an answer that are not this run's.
                (directory / "tmp/spinel-roll-campfire-work/tree-candidate/stale").mkdir(parents=True)
                (directory / "out").mkdir()
                (directory / "out/baseline.status").write_text("2\n")
                done = subprocess.run(
                    ["bash", str(ROOT / "scripts/ci-spinel-roll-campfire.sh"), str(directory / "app"), str(directory / "candidate"), str(directory / "baseline"), str(directory / "out")],
                    cwd=ROOT,
                    env={**os.environ, "ROUNDHOUSE_BIN": str(emitter), "RUNNER_TEMP": str(directory / "tmp")},
                    capture_output=True,
                    text=True,
                )
                self.assertEqual(done.returncode, 0, done.stderr)
                built = json.loads((directory / "out/campfire.json").read_text())
                self.assertTrue(built["emitted"])
                self.assertEqual({k: (None if built[k] is None else built[k]["ok"]) for k in ("candidate", "baseline")}, expected)
                # How long each build took is kept beside its answer.
                self.assertEqual({k: (None if built[k] is None else isinstance(built[k]["seconds"], int)) for k in ("candidate", "baseline")}, expected and {k: (None if v is None else True) for k, v in expected.items()})
                if candidate_code:
                    self.assertEqual(built["candidate"]["said"], "spinel: refused by candidate")
                self.assertFalse((directory / "tmp/spinel-roll-campfire-work/tree-candidate/stale").exists())
                # The tree a failed candidate was given goes with the logs, without its tests; a build that passed keeps none.
                kept = sorted(str(path.relative_to(directory / "out/sources")) for path in (directory / "out/sources").rglob("*") if path.is_file())
                self.assertEqual(kept, ["app/a.rb", "main.rb"] if candidate_code else [])


class Said(unittest.TestCase):
    TOOLCHAIN = """2026-12-24T08:01:02.1234567Z test other::passes_natively ... ok
2026-12-24T08:01:03.1234567Z thread 'other::fails_its_own_assertion' (11) panicked at tests/spinel_toolchain/other.rs:9:5:
2026-12-24T08:01:03.2234567Z assertion `left == right` failed
2026-12-24T08:01:04.1234567Z thread 'aasm::aasm_fires_events_and_persists_the_state_natively' (2518) panicked at tests/spinel_toolchain/aasm.rs:25:5:
2026-12-24T08:01:04.2234567Z exit status: 1 (exited non-zero)
2026-12-24T08:01:04.3234567Z spinel: runtime/rack_request.rb:87: warning: uninitialized constant CgiIo: defined nowhere in the program
2026-12-24T08:01:04.4234567Z /home/runner/work/roundhouse/roundhouse/spinel-dist/packages/set/set.rb:637: error: assigning to 'volatile sp_RbVal' from incompatible type 'int'
2026-12-24T08:01:04.5234567Z spinel: C compilation failed
2026-12-24T08:01:04.6234567Z spinel: the generated C is kept at /tmp/spinel_out_8975_0.c
2026-12-24T08:01:05.1234567Z test aasm::aasm_fires_events_and_persists_the_state_natively ... FAILED
2026-12-24T08:01:06.1234567Z thread 'time_change_usec::a_time_changes_integer_microseconds_natively' (12148) panicked at tests/support/emit_and_run/harness.rs:844:9:
2026-12-24T08:01:06.2234567Z spinel: runtime/active_support_ext.rb:74: JSON is provided by the bundled json library, which this program does not require: add `require "json"`.
"""
    FRAMEWORK = """2026-12-24T08:01:02.1234567Z ##[group]quiet_suite
2026-12-24T08:01:02.2234567Z test result: ok. 1 passed
2026-12-24T08:01:02.3234567Z ##[endgroup]
2026-12-24T08:01:03.1234567Z ##[group]untyped_key_conversion
2026-12-24T08:01:03.2234567Z thread 'native_keyword_splats_match_rails' (21028) panicked at tests/untyped_key_conversion.rs:304:5:
2026-12-24T08:01:03.3234567Z --rbs app/models: spinel: runtime/active_support_ext.rb:74: JSON is provided by the bundled json library, which this program does not require
2026-12-24T08:01:03.4234567Z ##[endgroup]
2026-12-24T08:01:04.1234567Z ##[error]untyped_key_conversion failed
"""

    RUN_TIME = """thread 'real_blog_spinel_tests_pass' (3230) panicked at tests/spinel_toolchain.rs:955:9:
build/test/all_spinel_tests failed
test real_blog_spinel_tests_pass ... FAILED
=== stdout ===
ArticleTest: 4 tests passed
FAIL ArticlesControllerTest#test_should_get_index: wrong argument type Hash (expected Hash)
FAIL ArticlesControllerTest#test_should_get_new: wrong argument type Hash (expected Hash)
test another::runs_natively ... ok
FAIL OtherTest#test_of_another_program: not this test's
##[group]toolchain on the baseline (bbbb), 3000s: real_blog_spinel_tests_pass
thread 'real_blog_spinel_tests_pass' (38426) panicked at tests/spinel_toolchain.rs:955:9:
spinel: real-blog/app/models/article.rb:3: a typed Hash is passed to `create!`
##[endgroup]
"""

    def quoted(self, text, kind, name, revision=None):
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory) / "shard.log"
            log.write_text(text)
            return roll.said_by(log, kind, name, revision)

    def test_a_program_that_was_built_and_failed_is_quoted_from_its_first_failure(self):
        first = "FAIL ArticlesControllerTest#test_should_get_index: wrong argument type Hash (expected Hash)"
        self.assertEqual(self.quoted(self.RUN_TIME, "toolchain", "real_blog_spinel_tests_pass", "candidate"), first)
        self.assertEqual(self.quoted(self.RUN_TIME, "toolchain", "real_blog_spinel_tests_pass"), first)

    RAISED = """test other::passes_natively ... ok
thread 'aasm::aasm_fires_events_and_persists_the_state_natively' (2735) panicked at tests/spinel_toolchain/aasm.rs:25:5:
exit status: 1 (exited non-zero)
undefined method 'permit' for nil (NoMethodError)
test aasm::aasm_fires_events_and_persists_the_state_natively ... FAILED
"""

    def test_a_program_that_raised_is_quoted_from_its_exception(self):
        name = "aasm::aasm_fires_events_and_persists_the_state_natively"
        self.assertEqual(self.quoted(self.RAISED, "toolchain", name), "undefined method 'permit' for nil (NoMethodError)")
        # A failure of one of its tests, or the compiler's own sentence, still comes first.
        failed = self.RAISED.replace("exit status: 1 (exited non-zero)", "FAIL OrderTest#test_ships: expected shipped")
        self.assertEqual(self.quoted(failed, "toolchain", name), "FAIL OrderTest#test_ships: expected shipped")
        refused = self.RAISED.replace("exit status: 1 (exited non-zero)", "spinel: app/models/order.rb:3: a typed Hash is passed to `create!`")
        self.assertEqual(self.quoted(refused, "toolchain", name), "spinel: app/models/order.rb:3: a typed Hash is passed to `create!`")
        self.assertEqual(self.quoted(self.RAISED.replace(" (NoMethodError)", ""), "toolchain", name), "")

    def test_each_revision_is_quoted_from_its_own_run(self):
        self.assertEqual(
            self.quoted(self.RUN_TIME, "toolchain", "real_blog_spinel_tests_pass", "baseline"),
            "spinel: real-blog/app/models/article.rb:3: a typed Hash is passed to `create!`",
        )
        self.assertEqual(self.quoted(self.TOOLCHAIN, "toolchain", "aasm::aasm_fires_events_and_persists_the_state_natively", "baseline"), "")

    def test_a_failure_both_share_says_what_each_revision_said(self):
        with tempfile.TemporaryDirectory() as directory:
            directory = Path(directory)
            name = "real_blog_spinel_tests_pass"
            write_work(directory)
            (directory / "toolchain-0.json").write_text(json.dumps({"failed": [name], "unsettled": [], "unchecked": []}))
            write_records(directory / "toolchain-0-baseline.jsonl", [record(name, False)])
            (directory / "logs").mkdir()
            (directory / "logs/toolchain-0.log").write_text(self.RUN_TIME)
            result, report = roll.verdict(directory, [("toolchain", 0)], [], "c" * 40, "b" * 40, logs=directory / "logs")
            line = (
                f"`{name}` (toolchain shard 0): on the candidate, FAIL ArticlesControllerTest#test_should_get_index: wrong argument type Hash (expected Hash); "
                "on the pinned revision, spinel: real-blog/app/models/article.rb:3: a typed Hash is passed to `create!`"
            )
            self.assertIn(f"### Fail on both revisions\n\n- {line}", report)
            self.assertEqual((result["advance"], result["changed"]), (True, [line]))
            # Without the log the name stands alone, and nothing is said to have changed.
            result, report = roll.verdict(directory, [("toolchain", 0)], [], "c" * 40, "b" * 40)
            self.assertIn(f"- `{name}` (toolchain shard 0)\n", report)
            self.assertEqual(result["changed"], [])

    def test_a_test_is_quoted_from_its_own_lines_and_not_a_warning(self):
        self.assertEqual(
            self.quoted(self.TOOLCHAIN, "toolchain", "aasm::aasm_fires_events_and_persists_the_state_natively"),
            "/home/runner/work/roundhouse/roundhouse/spinel-dist/packages/set/set.rb:637: error: assigning to 'volatile sp_RbVal' from incompatible type 'int'",
        )
        self.assertIn("JSON is provided by the bundled json library", self.quoted(self.TOOLCHAIN, "toolchain", "time_change_usec::a_time_changes_integer_microseconds_natively"))

    def test_a_compiler_that_ran_out_of_memory_is_quoted_before_spinels_summary(self):
        log = (
            "thread 'aasm::aasm_fires_events_and_persists_the_state_natively' (2726) panicked at tests/spinel_toolchain/aasm.rs:25:5:\n"
            "spinel: runtime/tep/app.rb:122: warning: uninitialized constant Main\n"
            "LLVM ERROR: out of memory\n"
            "Allocation failed\n"
            "spinel: C compilation failed\n"
            "test aasm::aasm_fires_events_and_persists_the_state_natively ... FAILED\n"
        )
        self.assertEqual(self.quoted(log, "toolchain", "aasm::aasm_fires_events_and_persists_the_state_natively"), "LLVM ERROR: out of memory")

    def test_a_test_that_failed_its_own_assertion_has_nothing_of_the_compilers_to_quote(self):
        self.assertEqual(self.quoted(self.TOOLCHAIN, "toolchain", "other::fails_its_own_assertion"), "")
        self.assertEqual(self.quoted(self.TOOLCHAIN, "toolchain", "absent::test"), "")
        self.assertEqual(roll.said_by(Path("no/such.log"), "toolchain", "x"), "")

    def test_an_assertion_that_prints_the_word_error_is_not_the_compilers(self):
        log = (
            "thread 'api_parity_round3::api_parity_round3_fixes_run_on_spinel' (7) panicked at tests/spinel_toolchain/api_parity_round3.rs:169:5:\n"
            "assertion `left == right` failed\n"
            '  left: "{\\"error\\":\\"not found\\"}"\n'
            ' right: "{\\"error\\":\\"missing\\"}"\n'
            "test api_parity_round3::api_parity_round3_fixes_run_on_spinel ... FAILED\n"
        )
        self.assertEqual(self.quoted(log, "toolchain", "api_parity_round3::api_parity_round3_fixes_run_on_spinel"), "")

    def test_a_test_with_only_warnings_keeps_the_plain_word(self):
        log = (
            "thread 'quiet::runs_natively' (7) panicked at tests/spinel_toolchain/quiet.rs:9:5:\n"
            "spinel: runtime/tep/app.rb:122: warning: uninitialized constant Main\n"
            "spinel: warning: --rbs ivar pin @id dropped on Account\n"
            "test quiet::runs_natively ... FAILED\n"
        )
        self.assertEqual(self.quoted(log, "toolchain", "quiet::runs_natively"), "")

    def test_a_suite_is_quoted_from_its_own_group(self):
        self.assertIn("runtime/active_support_ext.rb:74: JSON is provided", self.quoted(self.FRAMEWORK, "framework", "untyped_key_conversion"))
        self.assertEqual(self.quoted(self.FRAMEWORK, "framework", "quiet_suite"), "")

    def test_the_report_quotes_a_regression_where_the_shards_log_is_there(self):
        with tempfile.TemporaryDirectory() as directory:
            directory = Path(directory)
            name = "aasm::aasm_fires_events_and_persists_the_state_natively"
            write_work(directory)
            (directory / "toolchain-0.json").write_text(json.dumps({"failed": [name], "unsettled": [], "unchecked": []}))
            write_records(directory / "toolchain-0-baseline.jsonl", [record(name, True)])
            write_records(directory / "toolchain-0-candidate.jsonl", [record(name, False)])
            _, bare = roll.verdict(directory, [("toolchain", 0)], [], "c" * 40, "b" * 40)
            self.assertIn(f"- `{name}` (toolchain shard 0): failed", bare)
            (directory / "logs").mkdir()
            (directory / "logs/toolchain-0.log").write_text(self.TOOLCHAIN)
            _, quoted = roll.verdict(directory, [("toolchain", 0)], [], "c" * 40, "b" * 40, logs=directory / "logs")
            self.assertIn(f"- `{name}` (toolchain shard 0): /home/runner/work/roundhouse/roundhouse/spinel-dist/packages/set/set.rb:637: error: assigning", quoted)


class WorkCount(unittest.TestCase):
    """ci-spinel-roll-work.sh with a git, make and setarch that only lay out files, and a counting compiler that prints a count."""

    def run_count(self, candidate_status, reader=True):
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
                'case " $* " in *" build/spinel-work "*) ;; *) exit 0 ;; esac\n'
                'mkdir -p "$dir/build"\n'
                # The signatures' reader is built where the script asks for it by name, and only then.
                'case " $* " in *" build/spinel_rbs_extract "*) [ "%s" = True ] && : > "$dir/build/spinel_rbs_extract" ;; esac\n'
                'case "$dir" in *candidate) units=110; status=%d ;; *) units=100; status=0 ;; esac\n'
                # With the signatures it counts what it is given; without them, nine times that.
                # Without the reader beside it, Spinel warns and counts the bare compile, as the real one does.
                'printf \'#!/bin/sh\\nn=%%s\\nif [ "$1 $2" = "--rbs ." ]; then if [ -e "$(dirname "$0")/spinel_rbs_extract" ]; then n=%%s; else echo "spinel: warning: --rbs . requested but spinel_rbs_extract was not found beside the compiler; .rbs type seeds are unavailable"; fi; fi\\necho "spinel-work-step: an_x 3"\\necho "spinel-work: $n"\\nexit %%s\\n\' "$((units * 9))" "$units" "$status" > "$dir/build/spinel-work"\n'
                'chmod +x "$dir/build/spinel-work"\n' % (reader, candidate_status),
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

    def test_the_count_that_holds_the_pin_is_the_shipped_builds_and_the_bare_one_is_kept_beside_it(self):
        work = self.run_count(0)
        # `--rbs .`, as the emitted Makefile compiles; the compile without the signatures is counted too.
        self.assertEqual((work["candidate"]["units"], work["baseline"]["units"]), (110, 100))
        self.assertEqual((work["bare"]["candidate"]["units"], work["bare"]["baseline"]["units"]), (990, 900))
        with tempfile.TemporaryDirectory() as directory:
            directory = Path(directory)
            (directory / "work.json").write_text(json.dumps({
                "candidate": {"units": 16_940_000_000, "steps": {}}, "baseline": {"units": 17_540_000_000, "steps": {}},
                "bare": {"candidate": {"units": 15_720_000_000, "steps": {}}, "baseline": {"units": 14_170_000_000, "steps": {}}},
            }))
            # Lighter as it ships and a tenth heavier bare: the pin is not held, and both are said.
            self.assertEqual(
                roll.work_verdict(directory),
                (None, "", "Compile work on real-blog: 17.54G to 16.94G units (-3.4%). Without its signatures: 14.17G to 15.72G units (+10.9%)."),
            )
            (directory / "work.json").write_text(json.dumps({"candidate": {"units": 110, "steps": {}}, "baseline": {"units": 100, "steps": {}}, "bare": {"candidate": {"units": None, "steps": {}}, "baseline": {"units": 900, "steps": {}}}}))
            self.assertNotIn("Without its signatures", roll.work_verdict(directory)[2])

    def test_a_compile_that_went_on_without_the_signatures_is_not_the_shipped_builds_count(self):
        work = self.run_count(0, reader=False)
        # Spinel warned and compiled bare: that is not the count the pin is held by, and it is not taken for it.
        self.assertEqual((work["candidate"]["units"], work["baseline"]["units"]), (None, None))
        with tempfile.TemporaryDirectory() as directory:
            (Path(directory) / "work.json").write_text(json.dumps(work))
            self.assertEqual(roll.work_verdict(directory)[0], "undetermined")

    def test_a_count_printed_by_a_compile_that_failed_is_not_taken(self):
        work = self.run_count(1)
        self.assertEqual((work["candidate"]["units"], work["baseline"]["units"]), (None, 100))
        self.assertEqual((work["bare"]["candidate"]["units"], work["bare"]["baseline"]["units"]), (None, 900))


if __name__ == "__main__":
    unittest.main()
