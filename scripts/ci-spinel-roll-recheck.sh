#!/usr/bin/env bash
# usage: ci-spinel-roll-recheck.sh toolchain|framework SHARD RECORDS < the shard's planned tests
set -uo pipefail
kind=$1 shard=$2 records=$3
out=${CI_SPINEL_ROLL_OUT:?}
candidate=${CI_SPINEL_ROLL_CANDIDATE:?}
baseline=${CI_SPINEL_ROLL_BASELINE:?}
work=${RUNNER_TEMP:-${TMPDIR:-/tmp}}/spinel-roll-work
summary="$out/$kind-$shard.json"
mkdir -p "$out" "$work"

python3 scripts/ci-spinel-roll.py plan --kind "$kind" --shard "$shard" --records "$records" --out "$summary"
# Not read as a shard with nothing to run again: without its summary the verdict counts this shard as undecided.
[ -s "$summary" ] || exit 1
limit=${CI_SPINEL_ROLL_LIMIT:-$(python3 scripts/ci-spinel-roll.py limit --summary "$summary")}
# Not a limit per run alone: the plan adds the steps' limits to the job's, and a suite run apart from the others is one more run inside them.
ends=$(( $(date +%s) + ${CI_SPINEL_ROLL_TOTAL:-$(python3 scripts/ci-spinel-roll.py total)} ))

budget() {
  local left=$(( ends - $(date +%s) ))
  echo $(( left < limit ? left : limit ))
}

names_for() {
  python3 scripts/ci-spinel-roll.py names --summary "$summary" --step "$1" \
    --baseline-records "$out/$kind-$shard-baseline.jsonl" --candidate-records "$out/$kind-$shard-candidate.jsonl" > "$work/names.txt"
  [ -s "$work/names.txt" ]
}

if ! names_for failed-on-baseline && ! names_for candidate; then
  echo "every planned $kind test passed: nothing runs again"
  exit 0
fi

# Not the bare compiler: the job put the candidate behind the slots wrapper, and the pinned one must wait its turn the same way.
chmod +x "$baseline/spinel" "$baseline/spin" "$baseline/spinel_rbs_extract" "$baseline/spinel-cext-build" || exit 1
if [ ! -e "$baseline/spinel-real" ]; then
  mv "$baseline/spinel" "$baseline/spinel-real" && cp scripts/spinel-slots "$baseline/spinel" || exit 1
fi

# Not the job's PATH: its candidate compiler and -O0 shim would answer for the pinned revision too.
rest=$(printf '%s' "$PATH" | tr ':' '\n' | grep -v -x -F -e "$candidate" -e "${RUNNER_TEMP:-}/spinel-shim" | paste -sd: -)

run_on() {
  local revision=$1 dist=$2 path
  path="$dist:$rest"
  if [ "$kind" = toolchain ]; then
    mkdir -p "$work/shim-$revision"
    printf '#!/bin/sh\nexec "%s" -O0 "$@"\n' "$dist/spinel" > "$work/shim-$revision/spinel"
    chmod +x "$work/shim-$revision/spinel"
    path="$work/shim-$revision:$path"
  fi
  if [ "$(budget)" -le 0 ]; then
    echo "::error::no time left for the $revision: $(tr '\n' ' ' < "$work/names.txt")"
    return
  fi
  echo "::group::$kind on the $revision ($(cat "$dist/revision.txt" 2> /dev/null)), $(budget)s: $(tr '\n' ' ' < "$work/names.txt")"
  (
    export PATH="$path" SPINEL_SLOTS_REAL="$dist/spinel-real" CI_SPINEL_TIMINGS_OUT="$out/$kind-$shard-$revision.jsonl"
    unset RH_SPINEL_BUNDLE RH_SPINEL_BUNDLE_COLLECT RH_SPINEL_BUNDLE_OUT
    # Not the job's store on the pin: its binaries are named for the candidate's compiler.
    [ "$revision" = candidate ] || unset RH_SPINEL_OBJECTS RH_SPINEL_OBJECTS_KEY
    echo "spinel is $(command -v spinel), and compiles with $SPINEL_SLOTS_REAL"
    if [ "$kind" = toolchain ]; then
      export CI_SPINEL_DEADLINE=$(( $(date +%s) + $(budget) ))
      tiny=
      # Not after the others: one long compile before it used up the limit, and tiny_api never started.
      if grep -q -x tiny_api "$work/names.txt"; then
        # Not through the suite binary: tiny_api is another binary, and --exact with a name it lacks runs nothing and passes.
        python3 scripts/ci-plan.py timed --kind toolchain --name tiny_api -- \
          "$TINY_API_BIN" --ignored --nocapture spinel_gate_ &
        tiny=$!
      fi
      grep -v -x tiny_api "$work/names.txt" > "$work/suite.txt"
      if [ -s "$work/suite.txt" ]; then
        python3 scripts/ci-plan.py run-tests --kind toolchain --parallel "$(getconf _NPROCESSORS_ONLN)" -- \
          "$SPINEL_TOOLCHAIN_BIN" --ignored --nocapture --exact < "$work/suite.txt"
      fi
      [ -z "$tiny" ] || wait "$tiny"
    else
      # Not one budget for all: the script runs spinel_pg_db alone after the others, and a 48-minute suite before it left it 90 seconds of the limit.
      grep -v -x spinel_pg_db "$work/names.txt" > "$work/beside.txt"
      grep -x spinel_pg_db "$work/names.txt" > "$work/alone.txt"
      for group in beside alone; do
        [ -s "$work/$group.txt" ] && [ "$(budget)" -gt 0 ] || continue
        # Not the job's RUNNER_TEMP: the script keeps its shared builds there, and the other revision's would be reused.
        tmp=$(mktemp -d "$work/tmp-$revision-XXXXXX")
        RUNNER_TEMP="$tmp" TESTS="$(tr '\n' ' ' < "$work/$group.txt")" CI_SPINEL_FRAMEWORK_BUDGET="$(budget)" \
          "${CI_SPINEL_FRAMEWORK_SCRIPT:-scripts/ci-spinel-framework.sh}"
      done
    fi
  ) || true
  echo "::endgroup::"
}

# Not one pass per revision: what the candidate runs again depends on the pin's answer for what failed, and what the pin runs last on the candidate's.
if names_for failed-on-baseline; then run_on baseline "$baseline"; fi
if names_for candidate; then run_on candidate "$candidate"; fi
if names_for unsettled-on-baseline; then run_on baseline "$baseline"; fi
