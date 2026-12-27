#!/usr/bin/env bash
# The last step of spinel-roll.yml: ADVANCE, BASELINE, CANDIDATE, WRITE and RUN_URL are its inputs.
set -euo pipefail
pin=.github/spinel-revision
title="Spinel roll is blocked"
changed_title="A failure the Spinel pin shares changed what it says"
grew_title="Compile work on real-blog grew with a Spinel roll"
here=$(cd "$(dirname "$0")" && pwd)
report=spinel-roll-verdict/report.md
mkdir -p "$(dirname "$report")"
# shellcheck disable=SC2016
[ -s "$report" ] || printf '## Spinel roll: blocked\n\nCandidate `%s`, pinned `%s`. The run ended before its Spinel lanes were compared.\n' "$CANDIDATE" "$BASELINE" > "$report"

# Not the first one alone: one opened by hand, or by two rolls that each found none, would stay open after the pin moved.
if ! issues=$(gh issue list --state open --search "\"$title\" in:title" --limit 100 --json number,title \
  --jq ".[] | select(.title == \"$title\") | .number" | sort -n); then
  # Not fatal in a dry run: it writes nothing, and only the roll that writes needs the issue.
  [ "${WRITE:-false}" != true ] || exit 1
  echo "::warning::the open issues were not listed: where each failure starts is counted from the pin"
  issues=
fi
issue=$(printf '%s\n' "$issues" | head -n 1)

if [ "${ADVANCE:-}" != true ]; then
  # Not from the pin each time: the range grows with every roll that holds, and the issue's last body knows the roll that first saw each failure.
  previous=spinel-roll-verdict/previous.md
  : > "$previous"
  if [ -n "$issue" ] && ! gh issue view "$issue" --json body --jq .body > "$previous"; then
    # Not read as an issue with nothing kept: the ranges would start over from the pin, and the edit below would write that over what the issue holds.
    echo "::error::issue #$issue was not read: it is left as it is, with the ranges it keeps"
    [ "${WRITE:-false}" != true ] || exit 1
    : > "$previous"
  fi
  python3 "$here/ci-spinel-roll.py" starts --verdict spinel-roll-verdict/verdict.json --previous "$previous" --baseline "$BASELINE" >> "$report" \
    || echo "::warning::where each failure starts was not written"
fi
printf '\n[The run](%s)\n' "$RUN_URL" >> "$report"
cat "$report" >> "${GITHUB_STEP_SUMMARY:-/dev/null}"

if [ "${WRITE:-false}" != true ]; then
  # Not red when the candidate is held: a dry run checks the roll, and Spinel's head is not the pull request's to fix.
  echo "dry run: the pin and the issue are left as they are"
  exit 0
fi

if [ "${ADVANCE:-}" != true ]; then
  # Not the report itself: the run's summary takes all of it, and an issue's body does not.
  python3 "$here/ci-spinel-roll.py" fit --report "$report" > "$report.issue" || cp "$report" "$report.issue"
  report=$report.issue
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

note_changed() {
  local body=spinel-roll-verdict/changed.md open
  # Not left to `set -e`: called before `||` the shell does not stop at a failure in here, and an empty answer would read as nothing to note.
  python3 "$here/ci-spinel-roll.py" changed --verdict spinel-roll-verdict/verdict.json --run "$RUN_URL" > "$body" || return 1
  [ -s "$body" ] || return 0
  # Not one issue per roll: a sentence that differs every time, such as one with an address in it, would open eight a day.
  open=$(gh issue list --state open --search "\"$changed_title\" in:title" --limit 100 --json number,title \
    --jq ".[] | select(.title == \"$changed_title\") | .number" | sort -n | head -n 1) || return 1
  if [ -n "$open" ]; then
    gh issue edit "$open" --body-file "$body"
  else
    gh issue create --title "$changed_title" --body-file "$body"
  fi
}

note_grew() {
  local body=spinel-roll-verdict/grew.md open
  python3 "$here/ci-spinel-roll.py" grew --verdict spinel-roll-verdict/verdict.json --run "$RUN_URL" > "$body" || return 1
  [ -s "$body" ] || return 0
  open=$(gh issue list --state open --search "\"$grew_title\" in:title" --limit 100 --json number,title \
    --jq ".[] | select(.title == \"$grew_title\") | .number" | sort -n | head -n 1) || return 1
  # Not the body rewritten: each roll that grew is a range of its own, and the one before is still to be looked into.
  if [ -n "$open" ]; then
    gh issue comment "$open" --body-file "$body"
  else
    gh issue create --title "$grew_title" --body-file "$body"
  fi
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
    # Not only after the push: a run whose note failed is run again, and finds the pin already moved.
    note_changed || echo "::warning::the note on what changed in a shared failure was not written"
    note_grew || echo "::warning::the note on compile work that grew was not written"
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
    # Not left in the run's summary: once the pin moves no issue holds the report, and a new stop behind a shared failure would go unread.
    note_changed || echo "::warning::the note on what changed in a shared failure was not written"
    note_grew || echo "::warning::the note on compile work that grew was not written"
    exit 0
  fi
done
echo "::error::main moved three times while the pin was pushed"
exit 1
