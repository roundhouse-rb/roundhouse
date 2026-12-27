"""Which emit_and_run tests the nightly Spinel run takes, how it splits them and what it reports."""

import importlib.util
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).parents[1]
SCRIPT = ROOT / "scripts/ci-spinel-emit.py"
spec = importlib.util.spec_from_file_location("ci_spinel_emit", SCRIPT)
emit = importlib.util.module_from_spec(spec)
spec.loader.exec_module(emit)


def run(*args):
    return subprocess.run([sys.executable, SCRIPT, *map(str, args)], check=True, capture_output=True, text=True).stdout


class SpinelEmit(unittest.TestCase):
    def test_a_note_of_an_open_gap_is_not_a_spinel_test(self):
        names = emit.named(ROOT / "tests")
        self.assertIn("keyword_arguments_round_trip_on_spinel", names)
        source = '#[test]\n#[ignore = "fork spec: Spinel routes"]\nfn a() {}\n#[test]\n#[ignore = "requires the Spinel toolchain"]\nfn b() {}\n'
        self.assertEqual(emit.NEEDS_SPINEL.findall(source), ["b"])

    def test_the_shards_hold_every_test_once_and_a_unit_together(self):
        with tempfile.TemporaryDirectory() as tmp:
            plan = Path(tmp, "plan")
            (plan / "bundle-all").mkdir(parents=True)
            tests = [f"m::t{i}" for i in range(9)]
            (plan / "tests.txt").write_text("\n".join(tests))
            (plan / "bundle-plan.json").write_text(json.dumps([tests[:3], tests[3:5]]))
            for t in tests:
                (plan / "bundle-all" / f"{t[-1]}.json").write_text(json.dumps({"test": t}))
            held = []
            for n in range(3):
                out = Path(tmp, f"o{n}")
                run("shard", "--plan", plan, "--shard", n, "--of", 3, "--out", out)
                shared, alone = ((out / f"{k}.txt").read_text().split() for k in ("shared", "alone"))
                for unit in (tests[:3], tests[3:5]):
                    self.assertIn(len(set(unit) & set(shared)), (0, len(unit)))
                self.assertEqual(len(list((out / "cases").iterdir())), len(shared) + len(alone))
                held += shared + alone
            self.assertEqual(sorted(held), tests)

    def test_a_lost_shard_is_not_a_pass(self):
        with tempfile.TemporaryDirectory() as tmp:
            plan, results = Path(tmp, "plan"), Path(tmp, "results", "spinel-emit-0")
            plan.mkdir()
            results.mkdir(parents=True)
            (plan / "tests.txt").write_text("m::a\nm::b\n")

            def report(lines):
                (results / "results.txt").write_text(lines)
                status = run("report", "--plan", plan, "--results", results.parent, "--head", "h", "--pin", "p", "--run", "u", "--out", Path(tmp, "r.md"))
                return status.strip(), Path(tmp, "r.md").read_text()

            self.assertEqual(report("0 1 m::a\n0 1 m::b\n")[0], "passes")
            self.assertEqual(report("0 1 m::a\n")[0], "unknown")
            (results / "m__b.log").write_text("x\n=== stderr ===\nwarning: --rbs: a seed is ignored\nundefined method 'x' for nil\n")
            status, text = report("0 1 m::a\n101 1 m::b\n")
            self.assertEqual(status, "fails")
            self.assertIn("- `m::b`: `undefined method 'x' for nil`", text)


if __name__ == "__main__":
    unittest.main()
