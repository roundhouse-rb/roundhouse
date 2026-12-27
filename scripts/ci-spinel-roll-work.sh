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

compile() {
  local name=$1 log=$2
  shift 2
  # Not one tree for every compile: each compiler may leave files beside the program it reads.
  rm -rf "$work/tree-$log"
  cp -R "$work/tree" "$work/tree-$log"
  # Not without setarch -R: with address randomization the count moves between runs (Spinel's own SPINEL_WORK_RUN).
  ( cd "$work/tree-$log" && setarch "$(uname -m)" -R "$work/$name/build/spinel-work" "$@" contract.rb -c -o "$work/$log.c" ) > "$work/$log.log" 2>&1 ||
    { grep -v '^spinel-work' "$work/$log.log" | tail -20; return 1; }
  # Not a count of the shipped build: Spinel warns and compiles on without the signatures when their reader is not beside it,
  # and that count stood in for this one once, a hair off the bare one.
  if [ "${1:-}" = --rbs ] && grep -q 'type seeds are unavailable' "$work/$log.log"; then
    grep 'type seeds are unavailable' "$work/$log.log"
    return 1
  fi
  # Not written where the verdict reads until the compile passed: the counting compiler prints its count at exit from a failed compile too.
  mv "$work/$log.log" "$out/$log.log"
}

count() {
  local name=$1
  {
    # Not the counting compiler alone: `--rbs` reads the signatures through spinel_rbs_extract, which it looks for beside itself.
    make -C "$work/$name" deps && make -C "$work/$name" -j2 build/spinel-work build/spinel_rbs_extract
  } > "$work/$name.build.log" 2>&1 || { tail -20 "$work/$name.build.log"; return 1; }
  # Not the bare compile for the verdict: the emitted Makefile builds with `--rbs .`, and without the signatures a Spinel that is
  # lighter on the shipped build counted a sixth heavier. The bare count is kept beside it, for what compiles without them.
  compile "$name" "$name" --rbs . || return 1
  compile "$name" "$name-bare" || true
}

count candidate &
first=$!
count baseline &
second=$!
wait "$first"
wait "$second"
# Not this script's status: a revision without a count is the verdict's to report, as undecided.
python3 scripts/ci-spinel-roll.py work --candidate-log "$out/candidate.log" --baseline-log "$out/baseline.log" \
  --candidate-bare-log "$out/candidate-bare.log" --baseline-bare-log "$out/baseline-bare.log" --out "$out/work.json"
