#!/usr/bin/env bash
# usage: ci-spinel-roll-work.sh CANDIDATE BASELINE OUT
set -uo pipefail
candidate=$1 baseline=$2 out=$3
work=${RUNNER_TEMP:-${TMPDIR:-/tmp}}/spinel-roll-count
mkdir -p "$out" "$work"

"${ROUNDHOUSE_BIN:?}" --target spinel -o "$work/tree" fixtures/real-blog || exit 1
printf 'require_relative "boot"\n' > "$work/tree/contract.rb"
git clone -q --filter=blob:none https://github.com/matz/spinel "$work/spinel" || exit 1
# Not inside count: two worktree adds at once fight over the repository's lock.
git -C "$work/spinel" worktree add -q --detach "$work/candidate" "$candidate" || exit 1
git -C "$work/spinel" worktree add -q --detach "$work/baseline" "$baseline" || exit 1

count() {
  local name=$1
  # Not one tree for both: each compiler may leave files beside the program it reads.
  cp -R "$work/tree" "$work/tree-$name"
  {
    make -C "$work/$name" deps && make -C "$work/$name" -j2 build/spinel-work
  } > "$work/$name.build.log" 2>&1 || { tail -20 "$work/$name.build.log"; return 1; }
  # Not without setarch -R: with address randomization the count moves between runs (Spinel's own SPINEL_WORK_RUN).
  ( cd "$work/tree-$name" && setarch "$(uname -m)" -R "$work/$name/build/spinel-work" contract.rb -c -o "$work/$name.c" ) > "$work/$name.log" 2>&1 ||
    { grep -v '^spinel-work' "$work/$name.log" | tail -20; return 1; }
  # Not written where the verdict reads until the compile passed: the counting compiler prints its count at exit from a failed compile too.
  mv "$work/$name.log" "$out/$name.log"
}

count candidate &
first=$!
count baseline &
second=$!
wait "$first"
wait "$second"
# Not this script's status: a revision without a count is the verdict's to report, as undecided.
python3 scripts/ci-spinel-roll.py work --candidate-log "$out/candidate.log" --baseline-log "$out/baseline.log" --out "$out/work.json"
