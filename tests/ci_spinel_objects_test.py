"""The Spinel binaries kept between runs: what a shard sets aside, and what the store keeps."""

import importlib.util
import os
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).parents[1]
spec = importlib.util.spec_from_file_location("ci_spinel_objects", ROOT / "scripts/ci-spinel-objects.py")
objects = importlib.util.module_from_spec(spec)
spec.loader.exec_module(objects)


def entry(store, key, used=None, new=False):
    store = Path(store)
    (store / key).mkdir(parents=True)
    (store / key / "contract").write_text(key)
    (store / key / "compile.stdout").write_text("")
    (store / key / "compile.stderr").write_text("")
    if used is not None:
        (store / ".used").mkdir(exist_ok=True)
        (store / ".used" / key).write_text("")
        os.utime(store / ".used" / key, (used, used))
    if new:
        (store / ".new").mkdir(exist_ok=True)
        (store / ".new" / key).write_text("")


def names(directory):
    return sorted(p.name for p in Path(directory).iterdir() if p.is_dir() and not p.name.startswith("."))


class Pack(unittest.TestCase):
    def test_a_shard_sets_aside_what_it_compiled_and_lists_what_it_used(self):
        with tempfile.TemporaryDirectory() as directory:
            store, out = Path(directory) / "store", Path(directory) / "out"
            entry(store, "restored", used=1)
            entry(store, "compiled", used=2, new=True)
            entry(store, "idle")
            self.assertEqual(objects.pack(store, out), (1, 1))
            self.assertEqual(names(out), ["compiled"])
            self.assertEqual((out / "used.txt").read_text().split(), ["compiled", "restored"])
            self.assertEqual([p.name for p in out.iterdir() if p.name.startswith(".")], [], "upload-artifact leaves hidden files out")

    def test_a_shard_without_a_store_sets_aside_nothing(self):
        with tempfile.TemporaryDirectory() as directory:
            out = Path(directory) / "out"
            self.assertEqual(objects.pack(Path(directory) / "absent", out), (0, 0))
            self.assertEqual((out / "used.txt").read_text(), "")


class Merge(unittest.TestCase):
    def shard(self, shards, name, used, new=()):
        directory = Path(shards) / name
        directory.mkdir(parents=True)
        for key in new:
            entry(directory, key)
        (directory / "used.txt").write_text("".join(f"{key}\n" for key in used))

    def test_the_store_takes_what_the_shards_compiled(self):
        with tempfile.TemporaryDirectory() as directory:
            store, shards = Path(directory) / "store", Path(directory) / "shards"
            entry(store, "old", used=100)
            self.shard(shards, "spinel-objects-toolchain-0", ["old", "a"], new=["a"])
            self.shard(shards, "spinel-objects-toolchain-1", ["b"], new=["b"])
            result = objects.merge(store, shards, now=200)
            self.assertEqual(result, {"reused": 1, "added": 2, "kept": 3, "dropped": 0, "refreshed": False})
            self.assertEqual(names(store), ["a", "b", "old"])
            self.assertEqual((store / "a" / "contract").read_text(), "a")
            self.assertTrue(os.access(store / "a" / "contract", os.X_OK), "an artifact's upload drops the executable bit")
            self.assertEqual((store / ".used" / "old").stat().st_mtime, 200)
            self.assertFalse((store / ".new").exists())

    def test_past_its_size_the_store_drops_what_was_used_longest_ago(self):
        with tempfile.TemporaryDirectory() as directory:
            store, shards = Path(directory) / "store", Path(directory) / "shards"
            entry(store, "last-week", used=100)
            entry(store, "yesterday", used=500)
            entry(store, "never-marked")
            self.shard(shards, "spinel-objects-toolchain-0", ["today"], new=["today"])
            result = objects.merge(store, shards, keep=2, now=900)
            self.assertEqual(names(store), ["today", "yesterday"])
            self.assertEqual(result["dropped"], 2)
            self.assertEqual(sorted(p.name for p in (store / ".used").iterdir()), ["today", "yesterday"])

    def test_a_run_that_compiled_nothing_and_dropped_nothing_leaves_the_store_unsaved(self):
        with tempfile.TemporaryDirectory() as directory:
            store, shards = Path(directory) / "store", Path(directory) / "shards"
            entry(store, "old", used=time.time() - 60)
            self.shard(shards, "spinel-objects-toolchain-0", ["old"])
            output = Path(directory) / "output"
            subprocess.run(
                ["python3", "-B", objects.__file__, "merge", "--store", str(store), "--shards", str(shards)],
                env={**os.environ, "GITHUB_OUTPUT": str(output)},
                check=True,
                capture_output=True,
            )
            self.assertEqual(output.read_text(), "changed=false\n")
            self.shard(shards, "spinel-objects-toolchain-1", ["fresh"], new=["fresh"])
            output.write_text("")
            subprocess.run(
                ["python3", "-B", objects.__file__, "merge", "--store", str(store), "--shards", str(shards)],
                env={**os.environ, "GITHUB_OUTPUT": str(output)},
                check=True,
                capture_output=True,
            )
            self.assertEqual(output.read_text(), "changed=true\n")

    def test_a_run_that_only_reused_saves_its_marks_once_they_are_a_day_old(self):
        with tempfile.TemporaryDirectory() as directory:
            store, shards = Path(directory) / "store", Path(directory) / "shards"
            entry(store, "old", used=1000)
            self.shard(shards, "spinel-objects-toolchain-0", ["old"])
            self.assertFalse(objects.merge(store, shards, now=1000 + objects.REFRESH_SECONDS - 1)["refreshed"])
            os.utime(store / ".used" / "old", (1000, 1000))
            self.assertTrue(objects.merge(store, shards, now=1000 + objects.REFRESH_SECONDS + 1)["refreshed"])

    def test_a_branch_keeps_only_what_main_does_not_hold(self):
        with tempfile.TemporaryDirectory() as directory:
            base, added, shards = Path(directory) / "base", Path(directory) / "added", Path(directory) / "shards"
            entry(base, "mains", used=100)
            entry(base, "landed", used=100)
            entry(added, "landed", used=100)
            entry(added, "earlier", used=100)
            self.shard(shards, "spinel-objects-toolchain-0", ["mains", "earlier", "fresh", "mains-too"], new=["fresh", "mains-too"])
            entry(base, "mains-too")
            result = objects.merge(added, shards, now=200, base=base)
            self.assertEqual(result, {"reused": 3, "added": 1, "kept": 2, "dropped": 0, "refreshed": False})
            self.assertEqual(names(added), ["earlier", "fresh"])
            self.assertEqual(names(base), ["landed", "mains", "mains-too"], "main's store is read, not written")
            self.assertEqual((base / ".used" / "mains").stat().st_mtime, 100)

    def test_a_shard_reads_what_its_branch_added_beside_mains(self):
        with tempfile.TemporaryDirectory() as directory:
            store, added = Path(directory) / "store", Path(directory) / "added"
            entry(store, "mains")
            entry(store, "both")
            entry(added, "both", used=100)
            entry(added, "branch", used=100)
            (added / "both" / "contract").write_text("the branch's copy")
            self.assertEqual(objects.add(store, added), 1)
            self.assertEqual(names(store), ["both", "branch", "mains"])
            self.assertEqual((store / "both" / "contract").read_text(), "both")
            self.assertFalse((store / ".used").exists(), "the branch's marks are not this shard's")
            self.assertEqual(objects.add(store, Path(directory) / "absent"), 0)

    def test_without_shards_or_a_restored_store_there_is_nothing_to_keep(self):
        with tempfile.TemporaryDirectory() as directory:
            result = objects.merge(Path(directory) / "store", Path(directory) / "absent")
            self.assertEqual(result, {"reused": 0, "added": 0, "kept": 0, "dropped": 0, "refreshed": False})


class Slots(unittest.TestCase):
    """scripts/spinel-slots with a compiler that reports the memory it may take."""

    def limit(self, **env):
        with tempfile.TemporaryDirectory() as directory:
            tmp = Path(directory)
            (tmp / "bin").mkdir()
            flock = tmp / "bin" / "flock"
            # Not the system's: macOS has none, and the wrapper only needs it to succeed here.
            flock.write_text("#!/bin/sh\nexit 0\n")
            flock.chmod(0o755)
            real = tmp / "spinel-real"
            real.write_text("#!/bin/sh\nulimit -v\n")
            real.chmod(0o755)
            result = subprocess.run(
                ["sh", str(ROOT / "scripts/spinel-slots"), "contract.rb", "-o", "contract"],
                env={
                    # Not the caller's slots: an exported SPINEL_SLOTS_KB would be read as the default.
                    **{k: v for k, v in os.environ.items() if not k.startswith("SPINEL_SLOTS")},
                    "PATH": f"{tmp / 'bin'}:{os.environ['PATH']}",
                    "SPINEL_SLOTS_REAL": str(real),
                    "SPINEL_SLOTS_DIR": str(tmp / "slots"),
                    **env,
                },
                capture_output=True,
                text=True,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            return result.stdout.strip()

    @unittest.skipUnless(sys.platform.startswith("linux"), "the shell sets no address-space limit off Linux")
    def test_one_compile_may_take_thirteen_gigabytes_not_the_runner(self):
        self.assertEqual(self.limit(), str(13 * 1024 * 1024))
        self.assertEqual(self.limit(SPINEL_SLOTS_KB="2097152"), "2097152")

    def test_a_shell_that_cannot_set_the_limit_still_compiles(self):
        self.assertIn(self.limit(), {str(13 * 1024 * 1024), "unlimited"})


class Wrapper(unittest.TestCase):
    """scripts/spinel-slots with the store: a compiler that counts its runs and says what its entry loads."""

    COMPILER = """#!/bin/sh
entry=; out=; dump=; prev=
for arg; do
  case "$arg" in
    --dump-load-graph) dump=1 ;;
    *.rb) [ -n "$entry" ] || entry=$arg ;;
  esac
  [ "$prev" = -o ] && out=$arg
  prev=$arg
done
if [ -n "$dump" ]; then
  echo "load graph: 2 files, 1 sites"
  echo "file 0 $entry"
  echo "file 1 $(dirname "$entry")/lib.rb"
  exit 0
fi
echo run >> "$RUNS"
[ -f "$(dirname "$entry")/refuse" ] && { echo refused >&2; exit 1; }
[ -f "$(dirname "$entry")/slow" ] && { echo $$ > "$RUNS.pid"; exec sleep 60; }
mkdir -p "$(dirname "$out")"
cat "$entry" "$(dirname "$entry")/lib.rb" > "$out"
echo compiled
echo warned >&2
echo "wrote $out" >&2
"""

    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.tmp = Path(self.directory.name).resolve()
        (self.tmp / "bin").mkdir()
        flock = self.tmp / "bin" / "flock"
        flock.write_text("#!/bin/sh\nexit 0\n")
        flock.chmod(0o755)
        self.real = self.tmp / "spinel-real"
        self.real.write_text(self.COMPILER)
        self.real.chmod(0o755)
        self.app = self.tmp / "app"
        (self.app / "bin").mkdir(parents=True)
        (self.app / "bin" / "blog.rb").write_text("require_relative 'lib'\n")
        (self.app / "bin" / "lib.rb").write_text("X = 1\n")
        self.entry = str(self.app / "bin" / "blog.rb")
        self.out = self.app / "build" / "bin" / "blog"

    def tearDown(self):
        self.directory.cleanup()

    def compile(self, *argv, store=True, **env):
        return subprocess.run(
            ["sh", str(ROOT / "scripts/spinel-slots"), *argv],
            cwd=self.app,
            env={
                **{k: v for k, v in os.environ.items() if not k.startswith(("SPINEL_", "RH_SPINEL_"))},
                "PATH": f"{self.tmp / 'bin'}:{os.environ['PATH']}",
                "SPINEL_SLOTS_REAL": str(self.real),
                "SPINEL_SLOTS_DIR": str(self.tmp / "slots"),
                "RUNS": str(self.tmp / "runs"),
                **({"RH_SPINEL_OBJECTS_TOOL": str(ROOT / "scripts/ci-spinel-objects.py"), "RH_SPINEL_OBJECTS": str(self.tmp / "store"), "RH_SPINEL_OBJECTS_KEY": "rev-a image"} if store else {}),
                **env,
            },
            capture_output=True,
            text=True,
        )

    def runs(self):
        path = self.tmp / "runs"
        return len(path.read_text().splitlines()) if path.is_file() else 0

    def build(self, **more):
        return self.compile(self.entry, "--strict-require", "-I", str(self.app), "-o", str(self.out), **more)

    def test_a_build_in_the_same_place_from_the_same_files_takes_the_kept_binary(self):
        first = self.build()
        self.assertEqual((first.returncode, first.stdout, self.runs()), (0, "compiled\n", 1), first.stderr)
        self.out.unlink()
        second = self.build()
        self.assertEqual((second.returncode, second.stdout, self.runs()), (0, "compiled\n", 1), second.stderr)
        self.assertEqual(self.out.read_text(), "require_relative 'lib'\nX = 1\n")
        self.assertTrue(os.access(self.out, os.X_OK))
        self.assertIn("warned\n", second.stderr)
        self.assertRegex(second.stderr, r"spinel objects: reused [0-9a-f]{64}\n")
        store = self.tmp / "store"
        self.assertEqual((len(objects.marked(store, "used")), len(objects.marked(store, "new"))), (1, 1))
        kept = next(p for p in store.iterdir() if (p / "contract").is_file())
        self.assertIn("inputs  the load graph, in place\n", (kept / "listing.txt").read_text())

    def test_a_build_written_elsewhere_takes_the_kept_binary_and_says_where_it_wrote(self):
        self.build()
        elsewhere = self.tmp / f"out-{os.getpid()}" / "blog"
        again = self.compile(self.entry, "--strict-require", "-I", str(self.app), "-o", str(elsewhere))
        self.assertEqual((again.returncode, self.runs()), (0, 1), again.stderr)
        self.assertEqual(elsewhere.read_text(), "require_relative 'lib'\nX = 1\n")
        self.assertIn(f"wrote {elsewhere}\n", again.stderr)
        self.assertNotIn(str(self.out), again.stderr)

    def test_a_loaded_file_a_flag_a_toolchain_or_another_place_compiles_again(self):
        self.build()
        (self.app / "bin" / "lib.rb").write_text("X = 2\n")
        self.build()
        self.assertEqual(self.runs(), 2, "a loaded file changed")
        self.compile(self.entry, "-I", str(self.app), "-o", str(self.out))
        self.assertEqual(self.runs(), 3, "a flag changed")
        self.build(RH_SPINEL_OBJECTS_KEY="rev-b image")
        self.assertEqual(self.runs(), 4, "the compiler changed")
        moved = self.tmp / "elsewhere"
        shutil.copytree(self.app, moved)
        subprocess.run(
            ["sh", str(ROOT / "scripts/spinel-slots"), str(moved / "bin/blog.rb"), "--strict-require", "-I", str(moved), "-o", str(moved / "build/bin/blog")],
            cwd=moved,
            env={**os.environ, "PATH": f"{self.tmp / 'bin'}:{os.environ['PATH']}", "SPINEL_SLOTS_REAL": str(self.real), "SPINEL_SLOTS_DIR": str(self.tmp / "slots"), "RUNS": str(self.tmp / "runs"), "RH_SPINEL_OBJECTS_TOOL": str(ROOT / "scripts/ci-spinel-objects.py"), "RH_SPINEL_OBJECTS": str(self.tmp / "store"), "RH_SPINEL_OBJECTS_KEY": "rev-b image"},
            capture_output=True,
        )
        self.assertEqual(self.runs(), 5, "these builds name their sources by where they stand")
        self.build(RH_SPINEL_OBJECTS_KEY="rev-b image")
        self.assertEqual(self.runs(), 5)

    def test_a_file_the_entry_does_not_load_changes_nothing(self):
        self.build()
        (self.app / "test_helper.rb").write_text("# changed\n")
        self.build()
        self.assertEqual(self.runs(), 1)

    def test_what_this_store_does_not_keep_compiles_each_time(self):
        for label, argv in [
            ("a relative entry is the harness's to name", ["bin/blog.rb", "-o", "build/bin/blog"]),
            ("a flag that may write another file", [self.entry, "--emit-types", "-o", str(self.out)]),
            ("no output named", [self.entry]),
        ]:
            with self.subTest(label):
                before = self.runs()
                self.compile(*argv)
                self.compile(*argv)
                self.assertEqual(self.runs(), before + 2)
        self.assertFalse((self.tmp / "store").exists() and any((p / "contract").is_file() for p in (self.tmp / "store").iterdir()))

    def test_a_failed_compile_is_not_kept(self):
        (self.app / "bin" / "refuse").write_text("")
        refused = self.build()
        self.assertEqual((refused.returncode, refused.stderr), (1, "refused\n"))
        self.build()
        self.assertEqual(self.runs(), 2)

    def test_a_signal_to_the_wrapper_stops_the_compile(self):
        (self.app / "bin" / "slow").write_text("")
        env = {
            **{k: v for k, v in os.environ.items() if not k.startswith(("SPINEL_", "RH_SPINEL_"))},
            "PATH": f"{self.tmp / 'bin'}:{os.environ['PATH']}",
            "SPINEL_SLOTS_REAL": str(self.real),
            "SPINEL_SLOTS_DIR": str(self.tmp / "slots"),
            "RUNS": str(self.tmp / "runs"),
            "RH_SPINEL_OBJECTS_TOOL": str(ROOT / "scripts/ci-spinel-objects.py"),
            "RH_SPINEL_OBJECTS": str(self.tmp / "store"),
            "RH_SPINEL_OBJECTS_KEY": "rev-a image",
        }
        wrapper = subprocess.Popen(
            ["sh", str(ROOT / "scripts/spinel-slots"), self.entry, "--strict-require", "-I", str(self.app), "-o", str(self.out)],
            cwd=self.app, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )
        started = self.tmp / "runs.pid"
        deadline = time.time() + 20
        while not (started.is_file() and started.read_text().strip()) and time.time() < deadline:
            time.sleep(0.05)
        compiler = int(started.read_text())
        wrapper.terminate()
        wrapper.communicate(timeout=20)
        self.assertEqual(wrapper.returncode, 128 + 15)
        with self.assertRaises(ProcessLookupError, msg="the compile outlived the wrapper"):
            for _ in range(100):
                os.kill(compiler, 0)
                time.sleep(0.05)
        self.assertFalse((self.tmp / "store").is_dir() and any((p / "contract").is_file() for p in (self.tmp / "store").iterdir()))

    def test_without_the_store_every_compile_runs(self):
        self.build(store=False)
        self.build(store=False)
        self.assertEqual(self.runs(), 2)
        self.assertFalse((self.tmp / "store").exists())


if __name__ == "__main__":
    unittest.main()
