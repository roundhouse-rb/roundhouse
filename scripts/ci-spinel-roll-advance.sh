#!/usr/bin/env bash
# The last step of spinel-roll.yml: ADVANCE, BASELINE, CANDIDATE, WRITE and RUN_URL are its inputs.
set -euo pipefail
pin=.github/spinel-revision
title="Spinel roll is blocked"
report=spinel-roll-verdict/report.md
mkdir -p "$(dirname "$report")"
# shellcheck disable=SC2016
[ -s "$report" ] || printf '## Spinel roll: blocked\n\nCandidate `%s`, pinned `%s`. The run ended before its Spinel lanes were compared.\n' "$CANDIDATE" "$BASELINE" > "$report"
printf '\n[The run](%s)\n' "$RUN_URL" >> "$report"
cat "$report" >> "${GITHUB_STEP_SUMMARY:-/dev/null}"

if [ "${WRITE:-false}" != true ]; then
  # Not red when the candidate is held: a dry run checks the roll, and Spinel's head is not the pull request's to fix.
  echo "dry run: the pin and the issue are left as they are"
  exit 0
fi

# Not the first one alone: one opened by hand, or by two rolls that each found none, would stay open after the pin moved.
issues=$(gh issue list --state open --search "\"$title\" in:title" --limit 100 --json number,title \
  --jq ".[] | select(.title == \"$title\") | .number" | sort -n)
issue=$(printf '%s\n' "$issues" | head -n 1)

if [ "${ADVANCE:-}" != true ]; then
  # Not a comment each time: a roll every three hours would bury the latest answer.
  if [ -n "$issue" ]; then
    gh issue edit "$issue" --body-file "$report"
    for other in $(printf '%s\n' "$issues" | tail -n +2); do
      gh issue close "$other" --comment "The roll's latest answer is kept in #$issue."
    done
  else
    gh issue create --title "$title" --body-file "$report"
  fi
  exit 1
fi

close_issue() {
  for open in $issues; do
    gh issue close "$open" --comment "The pin moved to \`$CANDIDATE\` ($RUN_URL)."
  done
}

git config user.name "github-actions[bot]"
git config user.email "41898282+github-actions[bot]@users.noreply.github.com"
for _ in 1 2 3; do
  git fetch -q origin main
  git checkout -q --detach origin/main
  current=$(cat "$pin")
  # Not skipped as a pin someone else moved: a rerun after the push went through still has the issue to close.
  if [ "$current" = "$CANDIDATE" ]; then
    close_issue
    exit 0
  fi
  # Not over a newer pin: a pull request that needed its own revision moved it while this roll ran.
  if [ "$current" != "$BASELINE" ]; then
    echo "the pin moved to $current during this roll: left as it is"
    exit 0
  fi
  echo "$CANDIDATE" > "$pin"
  # Not the report alone: the pin's log is then the record of how compile work moved, roll by roll.
  work=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1])).get("work") or "")' spinel-roll-verdict/verdict.json 2> /dev/null || true)
  git commit -q -m "Roll Spinel to ${CANDIDATE:0:12}" \
    -m "matz/spinel ${BASELINE:0:12}...${CANDIDATE:0:12}: no test fails on it that passes on the pinned revision. $RUN_URL" \
    ${work:+-m "$work"} "$pin"
  if git push -q origin HEAD:main; then
    close_issue
    exit 0
  fi
done
echo "::error::main moved three times while the pin was pushed"
exit 1
