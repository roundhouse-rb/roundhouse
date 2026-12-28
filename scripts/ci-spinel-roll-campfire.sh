#!/usr/bin/env bash
# usage: ci-spinel-roll-campfire.sh APP CANDIDATE_DIST BASELINE_DIST OUT
set -uo pipefail
app=$1 candidate=$2 baseline=$3 out=$4
work=${RUNNER_TEMP:-${TMPDIR:-/tmp}}/spinel-roll-campfire-work
# Not what an earlier run left: `cp -R` into a tree that is there copies beside it, and an old status would be read as this run's.
rm -rf "$out" "$work"
mkdir -p "$out" "$work"

"${ROUNDHOUSE_BIN:?}" --target spinel "$app" -o "$work/tree" --allow-unsupported > "$out/emit.log" 2>&1
echo $? > "$out/emit.status"

build() {
  local name=$1 dist=$2
  [ -x "$dist/spinel" ] || chmod +x "$dist/spinel" "$dist/spin" "$dist/spinel_rbs_extract" "$dist/spinel-cext-build" 2> /dev/null || return 0
  # Not one tree for both: a build leaves its outputs beside the sources, and the second compiler would find the first one's.
  cp -R "$work/tree" "$work/tree-$name"
  # Not without a limit: the verdict needs this job's answer, and one build that hangs would hold the pin as undecided at the job's own timeout.
  local began=$SECONDS
  # Not 50 minutes: the pinned revision itself took 40 and 43 here, and the same build has been half again as long on another runner.
  PATH="$dist:$PATH" timeout -k 30 "${CI_SPINEL_ROLL_CAMPFIRE_SECONDS:-3600}" make -C "$work/tree-$name" build > "$out/$name.log" 2>&1
  echo $? > "$out/$name.status"
  # Not left to the job's own length: that has apt and a second build in it, and a compile half again as slow passes as it did.
  echo $((SECONDS - began)) > "$out/$name.seconds"
  tail -5 "$out/$name.log"
}

if [ "$(cat "$out/emit.status")" = 0 ]; then
  build candidate "$candidate"
  # Not on every roll: the pinned revision's answer only matters when the candidate's is a failure.
  if [ "$(cat "$out/candidate.status" 2> /dev/null)" != 0 ]; then
    build baseline "$baseline"
    # Not the logs alone: finding the Spinel commit needs the tree it refuses, and an emit made elsewhere reads that machine's gems.
    mkdir -p "$out/sources"
    for entry in main.rb boot.rb spin.toml Makefile bin app config lib runtime sig vendor; do
      [ ! -e "$work/tree/$entry" ] || cp -R "$work/tree/$entry" "$out/sources/"
    done
  fi
else
  tail -20 "$out/emit.log"
fi
# Not this script's status: what each revision did is the verdict's to read.
python3 scripts/ci-spinel-roll.py campfire --dir "$out"
