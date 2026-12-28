#!/usr/bin/env bash
# The last job of full-ci.yml: HEAD, WRITE and RUN_URL are its inputs, and spinel-timings/ holds the shards' records.
set -euo pipefail
title="Spinel lanes fail on the pinned revision"
here=$(cd "$(dirname "$0")" && pwd)
out=spinel-pinned
mkdir -p "$out/logs"
pin=$(cat .github/spinel-revision)

issues=$(gh issue list --state open --search "\"$title\" in:title" --limit 100 --json number,title \
  --jq ".[] | select(.title == \"$title\") | .number" | sort -n)
issue=$(printf '%s\n' "$issues" | head -n 1)
: > "$out/previous.md"
[ -z "$issue" ] || gh issue view "$issue" --json body --jq .body > "$out/previous.md"

# Not a run that was cancelled: it compared nothing, and a range that starts at its commit leaves out the merges before it.
gh api "repos/$GITHUB_REPOSITORY/actions/workflows/full-ci.yml/runs?branch=main&status=completed&per_page=20" \
  --jq "[.workflow_runs[] | select(.id != ${GITHUB_RUN_ID:-0}) | select(.conclusion == \"success\" or .conclusion == \"failure\")][0:5][] | \"\(.id) \(.head_sha)\"" \
  > "$out/earlier.txt" || : > "$out/earlier.txt"
before=$(head -n 1 "$out/earlier.txt" | cut -d' ' -f2)

# Not every shard's log: a shard that passed has nothing to quote, and each log is tens of megabytes.
gh api --paginate "repos/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID/attempts/${GITHUB_RUN_ATTEMPT:-1}/jobs?per_page=100" \
  --jq '.jobs[] | select(.conclusion == "failure") | select(.name | test("spinel-(toolchain|framework) \\(suite, [0-9]+\\)$")) | "\(.id) \(.name | capture("spinel-(?<kind>toolchain|framework) \\(suite, (?<shard>[0-9]+)\\)$") | "\(.kind)-\(.shard)")"' \
  | while read -r id shard; do
    # Not `gh api`: it refuses a response with terminal colours in it unless given a flag older versions do not have.
    curl -fsSL -H "Authorization: Bearer $GH_TOKEN" -H "Accept: application/vnd.github+json" \
      "https://api.github.com/repos/$GITHUB_REPOSITORY/actions/jobs/$id/logs" -o "$out/logs/$shard.log" || rm -f "$out/logs/$shard.log"
  done || echo "::warning::the failed shards' logs were not read: the tests are named without what the compiler said"

# Not left out: with no issue open nothing else says which Spinel the run before compiled with, and a failure that came with a new pin may be Spinel's.
before_pin=
[ -z "$before" ] || before_pin=$(gh api "repos/$GITHUB_REPOSITORY/contents/.github/spinel-revision?ref=$before" --jq '.content | @base64d' | tr -d '[:space:]' || true)

# Not for a run whose shards all passed: no test of it can start failing, and these are fifteen artifacts a run.
earlier=()
if [ -n "$(ls "$out/logs" 2> /dev/null)" ] && [ -s "$out/earlier.txt" ]; then
  nth=0
  while read -r id commit; do
    # Not half of them: a run whose records did not arrive would read as one where nothing passed.
    gh run download "$id" --pattern 'spinel-timings-*' --dir "$out/earlier/$(printf '%02d' "$nth")-$commit" > /dev/null 2>&1 || { rm -rf "$out/earlier"; break; }
    nth=$((nth + 1))
  done < "$out/earlier.txt"
  [ ! -d "$out/earlier" ] || earlier=(--earlier "$out/earlier")
fi

python3 "$here/ci-spinel-pinned.py" --records spinel-timings --logs "$out/logs" --previous "$out/previous.md" \
  --head "$HEAD" --pin "$pin" --before "$before" --before-pin "$before_pin" "${earlier[@]}" --run "$RUN_URL" --out "$out"
status=$(cat "$out/status")
cat "$out/report.md" >> "${GITHUB_STEP_SUMMARY:-/dev/null}"

if [ "${WRITE:-false}" != true ]; then
  cat "$out/report.md"
  echo "dry run: the issue is left as it is"
  exit 0
fi

case "$status" in
  fails)
    # Not a comment each time: a run every three hours would bury the latest answer.
    if [ -n "$issue" ]; then
      gh issue edit "$issue" --body-file "$out/report.md"
      for other in $(printf '%s\n' "$issues" | tail -n +2); do
        gh issue close "$other" --comment "The latest answer is kept in #$issue."
      done
    else
      gh issue create --title "$title" --body-file "$out/report.md"
    fi
    ;;
  passes)
    for open in $issues; do
      gh issue close "$open" --comment "Every Spinel test that ran passed at \`$HEAD\` ($RUN_URL)."
    done
    ;;
  kept)
    echo "the issue could not name every failing test, so this run does not close it: it is left as it is"
    ;;
  stale)
    echo "this run's commit is older than the one the issue was last written for: the issue is left as it is"
    ;;
  *)
    # Not closed: a run whose Spinel lanes left no record has not shown that anything passes.
    echo "no Spinel lane left a record: the issue is left as it is"
    ;;
esac
