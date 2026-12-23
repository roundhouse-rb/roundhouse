#!/usr/bin/env python3
"""The store of binaries unchanged Spinel trees compiled to (tests/support/emit_and_run.rs `objects`), between runs."""

import argparse
import hashlib
import os
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path

# Not every entry ever made: a tree that changed leaves its binary behind for good, at about 13 MB each.
KEEP = 300
# Not a save for every run that only reused: each is a few hundred megabytes of the repository's cache. Past a day, the marks of what is still used are saved, so the store does not drop it as unused.
REFRESH_SECONDS = 24 * 60 * 60


def marked(store, what):
    directory = Path(store) / f".{what}"
    return sorted(p.name for p in directory.iterdir()) if directory.is_dir() else []


def pack(store, out):
    store, out = Path(store), Path(out)
    out.mkdir(parents=True, exist_ok=True)
    used, new = marked(store, "used"), marked(store, "new")
    for key in new:
        if (store / key / "contract").is_file():
            shutil.copytree(store / key, out / key, dirs_exist_ok=True)
    # Not the store's dot directories: upload-artifact leaves hidden files out.
    (out / "used.txt").write_text("".join(f"{key}\n" for key in used))
    return len(used) - len(new), len(new)


def add(store, added):
    store, added = Path(store), Path(added)
    store.mkdir(parents=True, exist_ok=True)
    moved = 0
    for entry in sorted(p for p in added.iterdir() if p.is_dir() and not p.name.startswith(".")) if added.is_dir() else []:
        if not (store / entry.name).exists():
            shutil.move(str(entry), str(store / entry.name))
            moved += 1
    return moved


def merge(store, shards, keep=KEEP, now=None, base=None):
    store = Path(store)
    store.mkdir(parents=True, exist_ok=True)

    def held(key):
        return base is not None and (Path(base) / key / "contract").is_file()

    # Not kept twice: once main's store holds an entry, a branch's copy of it is only size.
    for entry in [p for p in store.iterdir() if p.is_dir() and not p.name.startswith(".") and held(p.name)]:
        shutil.rmtree(entry)
    now = time.time() if now is None else now
    (store / ".used").mkdir(exist_ok=True)
    added = 0
    used = set()
    for shard in sorted(Path(shards).iterdir()) if Path(shards).is_dir() else []:
        listing = shard / "used.txt"
        used.update(listing.read_text().split() if listing.is_file() else [])
        for entry in sorted(p for p in shard.iterdir() if p.is_dir()):
            if not held(entry.name) and not (store / entry.name / "contract").is_file() and (entry / "contract").is_file():
                shutil.copytree(entry, store / entry.name, dirs_exist_ok=True)
                # Not left as the artifact gave it: its upload drops the executable bit.
                (store / entry.name / "contract").chmod(0o755)
                added += 1
    refreshed = False
    for key in used:
        if (store / key).is_dir():
            marker = store / ".used" / key
            refreshed = refreshed or (marker.is_file() and now - marker.stat().st_mtime > REFRESH_SECONDS)
            marker.write_text("")
            os.utime(marker, (now, now))
    shutil.rmtree(store / ".new", ignore_errors=True)
    entries = [p for p in store.iterdir() if p.is_dir() and not p.name.startswith(".")]

    def last_used(entry):
        marker = store / ".used" / entry.name
        return marker.stat().st_mtime if marker.is_file() else 0

    entries.sort(key=lambda e: (-last_used(e), e.name))
    for entry in entries[keep:]:
        shutil.rmtree(entry)
        (store / ".used" / entry.name).unlink(missing_ok=True)
    kept = {e.name for e in entries[:keep]}
    for marker in (store / ".used").iterdir():
        if marker.name not in kept:
            marker.unlink()
    reused = sum(1 for key in used if key in kept or held(key)) - added
    return {"reused": max(reused, 0), "added": added, "kept": len(kept), "dropped": len(entries) - len(kept), "refreshed": refreshed}


# Not every flag: one that writes a second file, or prints instead of compiling, has outputs this store does not keep.
PLAIN_SWITCHES = {"--strict-require", "--debug", "-g", "--no-line-map", "--defer-refusals", "--no-inline-hot", "-w", "--warn-widen", "--check-stores"}
VALUE_FLAGS = {"-I", "--rbs", "--link", "-D", "-O", "--cc", "--file-prefix-map"}
VALUE_PREFIXES = ("--jobs=", "--cc=", "--int-overflow=", "--string-repr=", "-O", "-I", "-D")


def compile_shape(argv):
    entry = output = None
    signatures = []
    i = 0
    while i < len(argv):
        arg = argv[i]
        if arg == "-o" or arg in VALUE_FLAGS:
            if i + 1 >= len(argv):
                return None
            if arg == "-o":
                output = argv[i + 1]
            elif arg == "--rbs":
                signatures.append(argv[i + 1])
            i += 2
            continue
        if arg in PLAIN_SWITCHES or arg.startswith(VALUE_PREFIXES):
            i += 1
            continue
        if arg.startswith("-") or entry is not None or not arg.endswith(".rb"):
            return None
        entry = arg
        i += 1
    # Not a relative entry: the harness names those builds itself, by a tree that may stand anywhere (`objects` in harness.rs).
    if entry is None or output is None or not os.path.isabs(entry):
        return None
    return entry, output, signatures


def sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def compile_name(real, argv, toolchain, cwd, environ):
    shape = compile_shape(argv)
    if shape is None or not toolchain.strip():
        return None
    _, output, signatures = shape
    asked = [a for i, a in enumerate(argv) if a != "-o" and (i == 0 or argv[i - 1] != "-o")]
    graph = subprocess.run([real, *asked, "--dump-load-graph"], cwd=cwd, capture_output=True, text=True)
    if graph.returncode != 0:
        return None
    files = [line.split(" ", 2)[2] for line in graph.stdout.splitlines() if line.startswith("file ") and line.count(" ") >= 2]
    if not files:
        return None
    for directory in signatures:
        root = Path(cwd, directory)
        files += sorted(str(p) for p in root.rglob("*.rbs")) if root.is_dir() else []
    switches = sorted(
        (name, value)
        for name, value in environ.items()
        if (name.startswith(("SPINEL_", "SP_")) or name in ("CC", "CFLAGS", "CPPFLAGS", "LDFLAGS"))
        and name not in ("SPINEL_SLOTS", "SPINEL_SLOTS_DIR", "SPINEL_SLOTS_REAL")
    )
    digest = hashlib.sha256()
    listing = [f"toolchain  {toolchain}", f"flags  {' '.join(asked)}", "inputs  the load graph, in place"]

    def field(text):
        data = text.encode()
        digest.update(len(data).to_bytes(8, "little"))
        digest.update(data)

    # Not the tree's place taken out, as the harness does: these builds name their sources by where they stand, so another place is another binary.
    # Not where the binary is written: nothing in it says so, and a suite that writes to a directory named for its process would never take one.
    for text in (toolchain, str(cwd), *asked, graph.stdout):
        field(text)
    for name, value in switches:
        field(name)
        field(value)
        listing.append(f"{hashlib.sha256(value.encode()).hexdigest()}  env {name}")
    for path in files:
        try:
            content = sha256(path)
        except OSError:
            return None
        field(path)
        field(content)
        listing.append(f"{content}  {path}")
    return digest.hexdigest(), "\n".join(listing) + "\n"


def mark(store, what, key):
    directory = Path(store) / f".{what}"
    directory.mkdir(parents=True, exist_ok=True)
    (directory / key).write_text("")


def take(store, real, argv, pending, toolchain, cwd=None, environ=None):
    cwd = cwd or os.getcwd()
    named = compile_name(real, argv, toolchain, cwd, os.environ if environ is None else environ)
    if named is None:
        return 4
    key, listing = named
    entry = Path(store) / key
    asked = compile_shape(argv)[1]
    output = Path(cwd, asked)
    if (entry / "contract").is_file():
        output.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(entry / "contract", output)
        output.chmod(0o755)
        # Not the kept text as it is: the compiler says where it wrote, and that was the first build's output.
        first = (entry / "output").read_text() if (entry / "output").is_file() else asked
        sys.stdout.write((entry / "compile.stdout").read_text(errors="replace").replace(first, asked))
        sys.stderr.write((entry / "compile.stderr").read_text(errors="replace").replace(first, asked))
        sys.stderr.write(f"spinel objects: reused {key}\n")
        mark(store, "used", key)
        return 0
    Path(pending).write_text(f"{key}\n{listing}")
    return 3


def keep(store, real, argv, pending, cwd=None):
    cwd = cwd or os.getcwd()
    key, _, listing = Path(pending).read_text().partition("\n")
    Path(pending).unlink(missing_ok=True)
    compiler = subprocess.Popen([real, *argv], cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    # Not left to run on: without the store the wrapper is the compiler itself, so whatever stops a test (its budget, a cancelled job) stops the compile.
    for number in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(number, lambda received, _frame: compiler.send_signal(received))
    stdout, stderr = compiler.communicate()
    sys.stdout.buffer.write(stdout)
    sys.stderr.buffer.write(stderr)
    # Not a negative status: the shell reports a signalled command as 128 and the signal.
    done = subprocess.CompletedProcess(compiler.args, compiler.returncode if compiler.returncode >= 0 else 128 - compiler.returncode, stdout, stderr)
    output = Path(cwd, compile_shape(argv)[1])
    # Not a failed compile: a compiler the runner stopped for memory exits as a refusal does, and would be kept as one.
    if done.returncode == 0 and key and output.is_file():
        store = Path(store)
        partial = store / f".partial-{os.getpid()}-{key}"
        try:
            partial.mkdir(parents=True)
            shutil.copyfile(output, partial / "contract")
            (partial / "compile.stdout").write_bytes(done.stdout)
            (partial / "compile.stderr").write_bytes(done.stderr)
            (partial / "listing.txt").write_text(listing)
            (partial / "output").write_text(compile_shape(argv)[1])
            # Not written in place: another compile of the same command would take a binary half copied.
            partial.rename(store / key)
            mark(store, "new", key)
        except OSError:
            shutil.rmtree(partial, ignore_errors=True)
        mark(store, "used", key)
    return done.returncode


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    pac = sub.add_parser("pack")
    pac.add_argument("--store", required=True)
    pac.add_argument("--out", required=True)
    mer = sub.add_parser("merge")
    mer.add_argument("--store", required=True)
    mer.add_argument("--shards", required=True)
    mer.add_argument("--keep", type=int, default=KEEP)
    mer.add_argument("--base")
    joi = sub.add_parser("add")
    joi.add_argument("--store", required=True)
    joi.add_argument("--added", required=True)
    for name in ("take", "keep"):
        one = sub.add_parser(name)
        one.add_argument("--real", required=True)
        one.add_argument("--pending", required=True)
    argv = sys.argv[1:]
    split = argv.index("--") if "--" in argv else len(argv)
    args = parser.parse_args(argv[:split])
    command = argv[split + 1 :]
    if args.command in ("take", "keep"):
        store = os.environ.get("RH_SPINEL_OBJECTS", "")
        if not store:
            return 4
        if args.command == "take":
            return take(store, args.real, command, args.pending, os.environ.get("RH_SPINEL_OBJECTS_KEY", ""))
        return keep(store, args.real, command, args.pending)
    if args.command == "pack":
        reused, compiled = pack(args.store, args.out)
        print(f"{reused} compiles took a kept binary, {compiled} ran")
        return 0
    if args.command == "add":
        print(f"{add(args.store, args.added)} binaries this branch added")
        return 0
    result = merge(args.store, args.shards, args.keep, base=args.base)
    print(
        f"Spinel binaries: {result['reused']} compiles took a kept binary, {result['added']} ran and were kept; "
        f"{'what this branch added' if args.base else 'the store'} holds {result['kept']} ({result['dropped']} dropped)."
    )
    if path := os.environ.get("GITHUB_OUTPUT"):
        with open(path, "a") as f:
            # Not saved again unchanged: each save is a few hundred megabytes of the repository's cache.
            f.write(f"changed={'true' if result['added'] or result['dropped'] or result['refreshed'] else 'false'}\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
