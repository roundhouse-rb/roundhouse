# CI for contributors

Use this page to understand a PR's checks, request broader validation, or
read a failure. Local commands live in [development/testing.md](../development/testing.md).
The workflows and their tests own implementation details, not this handbook.

## What runs

Coverage is a ladder with **two gates**. The planner (`scripts/ci-plan.py`)
chooses jobs from labels and changed paths; draft and ready PRs use the same
policy. Strategic priority: **Ruby first, then Spinel**; the seven extra
languages are async ledger work.

| Gate | What must be green | What may stay red |
|---|---|---|
| **Merge-gate** | Ruby floor (`BASE`) plus any lanes a **focus label** made required for that run | Extra-language ledger, advisory Spinel on main/Full, unselected skips |
| **Ledger / Full** | Honest visibility of every selected target | Does **not** hold merge by itself — `compare-extra` / `smoke-extra` are advisory unless focused |

A green merge-gate is **not** proof that Crystal/Go/Swift/… all pass. Read
advisory jobs and the scheduled Full cycle for the multi-target ledger.

| State | What runs |
|---|---|
| **Draft or ready**, no special label | Path-selected coverage on the Ruby floor |
| **Draft or ready** + `ci:spinel` | Ruby floor plus the **CORE** Spinel lane (required for that run) |
| **Draft or ready** + `ci:gems` | As `ci:spinel`, plus the gem-specific Spinel suites the other plans leave to Full validation |
| **Draft or ready** + focus label(s) | Ruby floor plus **only** the selected focus lanes (required) |
| **Draft or ready** + `ci:full` | Full validation (all targets, WASM, Spinel); extras stay advisory |
| **Push to canonical `main`** | Ruby floor plus **path-owned** lanes (Spinel when the diff owns it); no always-on full Spinel suite. Extra-language SDKs and broad Spinel wait for Full |
| **Push to `main`** with a `[ci full]` line in a pushed commit's message | Full validation, as `ci:full` would plan it; extras stay advisory |
| **Scheduled / manual Full validation** | Full validation (extra-language ledger, broad Spinel suite, publication cycle) |

PRs without a special label run a Ruby floor: fixture preparation, unit
tests, Store analysis, the CRuby comparison against Rails (on `MRI_RUBY`, the
supported minimum, with its runtime gates repeated on `MRI_RUBY_NEXT` in
`compare-ruby-next`), and Campfire
conformance/comparison. Campfire conformance is pinned (`CAMPFIRE_SHA`)
and blocking. Tip drift against basecamp/once-campfire `main` is not a
standing CI job; survey tip only when deliberately bumping that pin.
Writebook conformance (`WRITEBOOK_SHA`, the second pinned app) runs on the
same floor with its own test and green-file floors, so the claim does not
rest on one app's codebase.
`unit-build` compiles one archive of all library, binary, and integration
tests. Eight unit shards partition the active cases; ignored integrations
still need selected toolchain lanes. Framework and toolchain suites also
run inside comparison jobs. compare-ruby and compare-ruby-next run
their CRuby gates (`framework_tests_ruby`, `uuid_key_ruby`, tiny_api's
`cruby_gate_` cases, `roda_toolchain`) from that archive with
`ci-unit-tests.py select`, and compare-ruby emits with build-roundhouse's
binary, so neither compiles Roundhouse; they wait for those builds, not for
the unit shards. compare and compare-extra do the same for every target's
toolchain, framework, and `emit_and_run` cases: each step selects its cases
from the archive (`suite::name` for one case, as `cargo test --exact` did),
and `scripts/compare` runs the archive's `emit_preview` through
`ROUNDHOUSE_EMIT_PREVIEW`. They wait for unit-build instead of each leg
compiling Roundhouse for 4 to 5 minutes. **Spinel is not part of `BASE`.**

That floor is the merge claim for ordinary analyzer, lowerer, and runtime
work: the Ruby shape runs, and Campfire still matches Rails. Crystal, Go,
Swift, Kotlin, C#, Elixir, Python, Rust, TypeScript, WASM, and the broad
Spinel suite do **not** start on that path unless the diff owns them or a
maintainer applies `ci:full` (or a main push carries `[ci full]`). When path
ownership or Full selects the seven extras, their `compare-extra` /
`smoke-extra` jobs are **advisory** (visible, not merge-blocking) unless a
focus label made them required. JRuby stays with Ruby-family path ownership
(`src/emit/ruby.rs`, interpreter-only runtime files, proven `src/project.rs`
bodies) or `ci:jruby`. Spinel starts when the diff owns it, via `ci:spinel`
(CORE, required), or via Full / unknown-input fallback (full suite, mostly
advisory). Extra-language and broad-Spinel failures after an unrelated merge
are a scheduled-ledger item, not a reason to block the next Ruby PR.

Selected lanes start once their inputs are ready, without waiting for unit
tests to pass. Campfire consumes an independently built same-run debug compiler.
Speculative work may therefore finish even when a unit shard fails; the final
gate still requires all selected non-advisory checks, including the unit matrix.

Additional checks are selected from the changed inputs. Target-specific
changes select owning lanes. Shared emit (`src/emit/shared/`), the compare
harness, and the smoke harness still select every extra target they own.
CI files, Cargo manifests, `src/project.rs`, and unknown changed inputs do
**not** fan out extra-language SDKs — they stay on the Ruby floor (unknown
inputs keep Spinel too). Apply `ci:full` when a workflow edit must prove
`compare-extra` / `smoke` steps. Changes only to CI contract tests retain
the Ruby floor. Analyzer/lowerer changes do not automatically select every
target. A pull request that changes `runtime/ruby/` or `src/lower/` does run
`strict-compile` (required): real-blog is emitted for Rust, Swift and Elixir and
compiled, without the HTTP comparison or framework suites, and Rust is
left out where the required `compare` already builds it (`compare-extra` is
advisory, so its targets are not). Pushes to main and focus labels do not
select it. CLI help and other `src/bin/roundhouse.rs` edits stay on the Ruby
floor.
The planner diffs the PR merge tree (or the PR head) against its base,
includes both sides of a rename, and does not expand to extra SDKs when
the trees cannot be identified. A newer main than the event's `base.sha`
is not unknown input.
See the run's **plan** job for its selected jobs and reasons.

Changing draft status does not restart checks or change coverage. `ci:draft`
has no effect. Stacked labels prefer the broader lane:
`ci:full` > any focus labels (`ci:<lang>` / `ci:extras` / `ci:jruby` /
`ci:spinel`, unioned on `BASE`) > path ownership. Documentation-only PRs
still receive checks; changes to the rendered user guide also select
site/browser coverage.

### Unit test execution

`unit-build` creates a same-run Nextest archive and a complete case inventory.
The test jobs download its exact artifact ID, including on failed-job reruns.
They retain the fixture, Ruby gems, system libraries, and Rust toolchain needed
by test bodies, but do not rebuild the workspace.

The unit producer builds the library and the CLI at the test profile's
`opt-level` and the test crates at `opt-level=0`
(`scripts/ci-rustc-test-opt0`). Local test defaults and production profiles
stay unchanged. Documentation tests, which Nextest does not run, are checked
by `build-roundhouse` against the debug library it has already compiled.

Each job checks the source SHA, archive digest, workspace paths, case identities,
and ignored states before execution. The hash partitions must be disjoint
and cover every active case. An empty combined suite or incomplete inventory
fails the job. Build artifacts are shared; test results are never reused.

On a pull request each job keeps one Ruby with the emitted app's libraries
loaded, and `run_ruby` scripts run in children of it
(`tests/support/emit_and_run/ruby_server.rb`). An app that does not itself
require those libraries, or does not boot, is left to a Ruby of its own. `main`
starts a Ruby for every script, which also finds a library used before it is
required.

Producer and consumer workspace paths stay identical because existing tests
embed source and executable paths. Test binaries retain embedded backtrace line
data. Documentation tests use the same CI package override, so they reuse
the producer's library build.

`store-check` builds `emit_preview` with the unoptimized `dev` profile and
runs the nine-target bench gate. The steps run even when Store analysis
reuses a prior result. They reuse the Store library build when it exists.
The bench gate stays required but does not delay the test archive.

The producer and every unit shard remain required. Per-attempt timing, resource,
coverage, and test-result artifacts retain failure evidence without matrix
output races. The runner and its contracts are
[`ci-unit-tests.py`](../../scripts/ci-unit-tests.py) and
[`ci_unit_tests_test.py`](../../tests/ci_unit_tests_test.py).
Listing the archive's tests is stopped after four minutes and run once more; the
log then shows where each stuck thread waited.

### Focus labels (narrow fix rounds)

When Full validation (or a `ci:full` PR) shows red lanes, apply focus labels
so fix rounds only queue the lanes under repair — and those lanes are
**required** (not advisory) for that run:

| Label | Selects (required while focused) |
|---|---|
| `ci:crystal` … `ci:python` | That language's `compare-extra` **and** `smoke-extra` (+ `build-site` / archives / `archive-results`) |
| `ci:rust` / `ci:typescript` | That language's `compare` and floor `smoke` (+ `build-site` / archives). Each label is its own leg |
| `ci:extras` | All seven of the above |
| `ci:jruby` | `compare-jruby` + floor `smoke` jruby (+ site/archives) |
| `ci:spinel` | CORE Spinel (`spinel-build`, `spinel-toolchain`, `spinel-compare`) + `spinel-framework` (+ site/archives). Not the heavy Campfire Spinel suite (`campfire-spinel-*`); not folded into `ci:extras`. |
| `ci:gems` | `ci:spinel`, with the gem-specific Spinel suites (`GEM_SPINEL_TESTS` / `GEM_TOOLCHAIN_PREFIXES` in `scripts/ci-plan.py`: solid_queue, view_component, pundit, jbuilder, addressable, aasm, dry-*, …). Only Full validation and this label run them. The source-gem mechanism's own suites (`gem_reopen_source`, `auto_source_gem`, …) run in every Spinel plan. |

**Narrow semantics:** with any focus label set and `ci:full` **not** set, the
plan is the Ruby floor (`BASE`) plus only the selected focus lanes. Path
ownership does not expand the plan. Unrelated extras / WASM / full
Spinel suite stay off, and rust·ts `compare` stays off unless `ci:rust` or
`ci:typescript` is set. `ci:full` still wins as the
full ledger (extras remain advisory there).

**Rust vs TypeScript:** selecting one no longer forces both `compare` matrix
legs — each rides an independent plan `compare` list.

**Flow:** Full red → set focus label(s) → fix rounds → remove focus labels →
Full again. Do not treat a focus-green PR as multi-target support without a
subsequent Full (or `ci:full`) pass.

The focus `ci:*` labels are defined on the GitHub repo; if a fork is missing
them, create labels with those exact names (color may match other `ci:*`
labels) so applying them on a PR is possible.

### Fork PRs and “Approve and run”

In-repo CI uses ordinary `pull_request` (not `pull_request_target`) with a
read-only `GITHUB_TOKEN` (`contents: read`). There is **no** workflow `if:`
that skips forks or first-time contributors; fork PRs take the same plan path
as same-repo PRs. Secrets are not passed to untrusted fork code.

If Actions still shows **Approve and run** / waiting for approval on a fork
PR, that gate is a **GitHub org or repo Actions setting**, not workflow logic.
A maintainer with admin access turns it down under:

**Settings → Actions → General → Fork pull request workflows from outside collaborators**

Choose **Require approval for first-time contributors only** or **Don't
require approval for all outside collaborators** (org owners may also set
this at the organization Actions policy). Workflow edits cannot remove that
prompt.

Pushes to canonical `main` run the Ruby floor plus any **path-owned**
lanes (including Spinel when the diff owns it). A run that has started
finishes; see below for a push that arrives meanwhile. They do **not** force
the full Spinel suite, Crystal, Go, Swift, Kotlin, C#, Elixir, Python, Rust, TypeScript, WASM, or the
extra-language smoke matrix. Broad Spinel and extra-target red are
follow-up work on the three-hour scheduled Full validation cycle, not a
merge gate for later unrelated Ruby PRs. That schedule remains the
extra-language ledger, broad Spinel suite (on the pinned revision, below),
and publication path.

### The Spinel revision

Every run builds the `matz/spinel` commit that `.github/spinel-revision`
names. A red Spinel check is then about the change under test, not about
what Spinel merged in the meantime.

`Spinel roll` (`.github/workflows/spinel-roll.yml`) moves the pin. Every
three hours, or started by hand (with a `revision`, or the head of
Spinel's `master`), it runs the Spinel lanes of `ci:gems` on the candidate.
A roll's shards get twice their usual budget, so that few suites end
without an answer. Each `spinel-toolchain` and `spinel-framework` shard then
runs again, up to eight tests per shard: on the pinned revision what failed,
on the candidate what was left unfinished or passed on the pin, and on the
pinned revision again what was left unfinished and did not pass on the
candidate. The limit for each of these is twice the longest of the tests,
between 15 and 50 minutes; `spinel_pg_db`, which runs after the other suites
and alone, gets a limit of its own; and the three together get 150 minutes. The pin moves, by a commit to `main`, when
both hold:

- no test fails on the candidate that passes on the pinned revision;
- Campfire builds on the candidate, or does not build on the pinned
  revision either (`spinel-roll (Campfire build)`, which builds it on the
  pinned revision only when the candidate's build fails, and then keeps
  the emitted tree in the `spinel-roll-campfire` artifact, under `sources/`,
  to try other Spinel commits on);
- compiling real-blog does not take over a tenth more work on the candidate,
  in the units of Spinel's counting compiler (`build/spinel-work`), which do
  not depend on the runner. It is counted as the emitted Makefile compiles,
  with `--rbs .`; the count without the signatures is reported beside it
  and holds nothing. A roll that moves the pin onto 3% more work or over
  says so in the issue "Compile work on real-blog grew with a Spinel roll",
  with the Spinel commits of that roll, one comment a roll. While the pin
  is held, the issue that says why also says when a candidate takes 3% more
  than the lightest candidate that pin was rolled against, with the commits
  between the two. A roll whose candidate builds Campfire adds how long the
  build took to the same line, which the pin's log then keeps;
- nothing is left undecided: a shard that did not report, a ninth failure in
  one shard, a test the limit stopped on the pinned revision that did not
  pass on the candidate either, compile work that was not counted, a Campfire build without an answer, or a failed `spinel-build` or `spinel-compare` (those
  two have no second run). A Campfire job that left no result, as one whose
  runner was shut down, is named with how it ended: its conclusion, the step,
  the minutes and the job's first error line.

A test that fails on both revisions does not hold the pin: the failure is
Roundhouse's, or one Spinel already had. The report quotes what each
revision said where the shard's log has it: the compiler's refusal, or the
first `FAIL` line of a program that was built and failed its tests. Where
the two sentences differ, the candidate may stop somewhere new before the
failure both share. That does not hold the pin either, but a roll that
moves it then writes the pair to the issue "A failure the Spinel pin shares
changed what it says", which stays open until someone closes it.

Otherwise the pin stays, the run
is red, and the issue "Spinel roll is blocked" is rewritten with the tests
and a link to the Spinel commits in between. The roll that moves the pin
closes it, and its commit message records the compile work on both revisions.

The roll does not judge the Campfire Spinel lanes, `spinel-smoke` or
`sidekiq-live`, so a roll can turn those red. It does not search the range
for the commit either, but it keeps the range short. From the pin to the
candidate grows with every roll that holds, so under "Where each failure
starts" the issue names, for each failure, the candidate of the roll that
first saw it and of the roll before, with the Spinel commits between the
two. A sentence that changes later gets a range of its own. The issue's
body carries this from one roll to the next (its last line, a comment), so
closing the issue by hand starts the ranges again from the pin.

A PR that needs a newer Spinel edits `.github/spinel-revision` itself and
takes `ci:spinel` or `ci:gems`, so its own run is the check. A PR that
changes the roll (`spinel-roll.yml`, `scripts/ci-spinel-roll*`) runs it as
a dry run: nothing is pushed and no issue is touched.

### A failure on the pinned Spinel

The Spinel lanes are advisory on main and in Full validation: a failure
there does not turn the run red. With the compiler pinned, the merges
between two runs are the first place to look for a test that starts to
fail (not the only one: each run also takes the packages and the runner
image of its day), so the last job of Full validation (`spinel-pinned`,
`scripts/ci-spinel-pinned.sh`) writes the issue "Spinel lanes fail on the
pinned revision": each failing test, what the compiler said in the shard's
log, the commit of the last run that passed it and of this one, and the
pull requests merged between the two. The last run that passed it is read
from the records of the five runs before (not cancelled ones); a test none
of them passed, because it failed or its shard's limit stopped it, is
listed without a range. It rewrites the one issue while anything fails,
keeps a test the limit stopped or whose shard left no record, marked as
not answered in that run with the commit where it last failed, and closes
the issue when every test that ran passes. Where the pin moved inside a
range the issue says so, since the change may then be Spinel's. A run
whose commit is older than the one the issue was last written for (a run
started again by hand) leaves the issue as it is. Nothing else runs for
it, and neither a failing test nor a failure of the job itself changes the
run's conclusion.

### Spinel binaries kept between runs

On one Spinel revision, an emitted tree that did not change compiles to the
binary it did before. The `spinel-toolchain` and `spinel-framework` shards keep each binary under
a name made of the Spinel revision, the runner image, the compiler flags, the
compiler's switches in the environment, and every file the contract loads,
and take it instead of compiling when that name is already there (`objects`
in `tests/support/emit_and_run/harness.rs`). What a contract loads is the
compiler's own answer (`spinel --dump-load-graph`), with the signatures of
the tree added under `--rbs`; a file in the tree that no contract loads, as
`test/test_helper.rb`, changes no name. When the compiler gives no load
graph, the name is made of every file of the tree. The
test still runs each time: what is skipped is its compile, which is most of
its seconds.

`spinel-objects` gathers what the shards compiled into one store per Spinel
revision, of at most 160 binaries, and drops those used longest ago. A pull
request reads the store `main` saved and saves beside it only what it
compiled itself (`ci-spinel-objects.py add`, `merge --base`), so a second
push that leaves a test's tree as it was takes the first push's binary. It
does not save a whole store of its own: one is several hundred megabytes,
and a few open pull requests' stores at once took the repository's cache
past its 10 GB, where GitHub drops caches that runs still read. Only a
compile that succeeded is kept. Full validation has a store of its own: its
trees hold the whole blog's boot.

What makes a tree change is then only the change under test. Two things
that used to change it with every run are fixed: the real-blog fixture's
migrations carry fixed versions instead of the second they were generated
(`scripts/create-blog`), and each shard builds the shared groups the plan
made instead of grouping its own cases. Beside each binary the store keeps
`listing.txt`, the hash of each input its name is made of (the loaded files
and signatures, or every file of the tree when there was no load graph), so
a test that compiles again when it should not shows which input changed.

The repository's caches share 10 GB, and what was read longest ago is dropped
first, so a store is kept only while runs read it. `spinel-build` keeps its
compiler cache once per Spinel revision for the same reason: one per run was
4.5 GB of the 10, and every other cache was dropped within the hour.

`spinel-framework` keeps its binaries the same way, in a store of its own.

A build through `spin build` or `spin test`, and a suite that calls the
compiler itself with a full path, is kept where the compiler is called, in
the slots wrapper (`scripts/spinel-slots`, `ci-spinel-objects.py take` and
`keep`). Such a build names its sources by where they stand (`__FILE__`,
raise frames), so its binary is only for a tree in the same place: the name
holds the directory, and the harness puts a test's tree in a directory named
for its inputs when the store is on (`scratch::dir_named`), not for the
process. A command the wrapper does not know the outputs of (a flag outside
its list, no `-o`) compiles as before. A roll's second run on the pinned revision compiles
without the store, which holds the candidate's binaries.

The stores are trimmed every quarter of an hour (`cache-trim.yml`,
`scripts/ci-cache-trim.py`): a store of a Spinel revision that is not the
pin, an hour after it was saved; a save that a newer one of the same
store replaced; and what a pull request added, once it is closed. The
repository's caches share 10 GB, and past it GitHub drops whichever was
used longest ago. Each move of the pin left about 2 GB of stores that no
run reads, and they pushed out caches every run reads (the Rust builds,
the suites' recorded seconds).

### The C compiler in the Spinel lanes

`spinel-toolchain` and `spinel-framework` compile the C that Spinel
generates with clang (`--cc=clang`), not with the runner's `cc`, which is
gcc. Two reasons, both measured (#3048):

- **Time.** At the `-O0` these lanes use, clang compiles real-blog's 30 MB
  of C in 18 s and 0.7 GB where gcc takes 48 s and 1.7 GB. Over a whole
  toolchain run that compiles everything, that is 15% less CPU.
- **Memory.** The aasm test generates 230 MB of C. gcc needs more than the
  13 GB one compile may take (and no gcc setting changed that); clang holds
  7.9 GB, so the test can pass here at all.

What this gives up: these lanes no longer run binaries gcc built. Spinel's
own default on Linux is still `cc`, so a fault that shows only in gcc's
output is for Spinel's CI to find, not this one. `CI_SPINEL_CC` puts
`spinel-framework`'s compiles back on another compiler (empty for the
runner's own); in `spinel-toolchain` it is the `--cc` in
`SPINEL_SLOTS_FLAGS`. A `spin build` inside `spinel-framework` does not go
through that lane's shim and stays on the runner's `cc`, as it stays on
`-O2`.

## Request full, Spinel, focus, or fresh validation

- **Extra-language fix rounds:** apply one or more focus labels (`ci:swift`,
  `ci:go`, …, or `ci:extras`) on a draft or ready PR. Runs the Ruby floor plus
  only those `compare-extra` and `smoke-extra` lanes as **required**. Prefer
  this over `ci:full` when repairing a few red extras after Full validation.
- **JRuby fix rounds:** `ci:jruby` — `compare-jruby` + smoke jruby, required.
- **Gem support:** a PR that changes how a gem runs (its runtime port, a
  hook, the gem's test) adds `ci:gems`. Without it, the gem's own Spinel
  suite waits for the next Full validation (every three hours).
- **Spinel-focused CI:** apply `ci:spinel` on a draft or ready PR. Runs the
  Ruby floor plus the CORE Spinel lane as **required**; skips Crystal/Go/… SDKs,
  WASM and the heavy Campfire Spinel suite. Prefer this over
  `ci:full` when only the native/Ruby-family lane matters. Multiple focus
  labels union on `BASE`.
- **More coverage:** ask a maintainer to apply `ci:full` to a ready or draft PR. The
  label triggers a full run of the current PR merge tree and keeps full
  coverage on later pushes. Extra-language lanes stay advisory on Full so the
  ledger can be red without holding merge. A comment requesting full is not
  itself a trigger.
- **Fresh execution:** select **Re-run all jobs** on the desired run.
  Selected PR checks may otherwise reuse successful execution evidence on
  identical inputs. Full coverage alone does not disable that reuse.
- **A newer head:** needs a new run. Reruns retain the original SHA and
  coverage; rerunning an old compact run neither tests the new head nor
  expands its matrix.
- **Full validation of a push to `main`:** put `[ci full]` on a line of its
  own in a pushed commit's message, outside the subject. Committers land on
  `main` without a PR, so there is no label to set. The run plans like
  `ci:full` and names the commit in the plan's reasons. Only a whole line
  counts, so prose that names the marker does not trigger it. Pull requests
  ignore the marker and keep the maintainer-applied label. A later push
  replaces the run if it is still waiting to start, and plans from its own
  commits only.
- **Manual full validation:** Actions → **Full validation** → **Run workflow**.
  Leave `publish` unchecked. This executes freshly on the chosen ref; a
  branch-head dispatch is not a substitute for a PR merge-tree check.

Superseded PR runs cancel. A push-to-main run finishes once it has started;
a push that arrives meanwhile waits, and a later one replaces it. The replaced
push gets no run of its own, and the later run plans from its own commits only,
so the path-owned lanes of the replaced one rest on its PR's checks and on
Full validation. The scheduled full-ci lock does not cancel either.
Neither dependency-cache hits nor restored fixture source are test results; check the job summary for any
explicitly reused execution evidence. The compact and summary gates run only
when `plan` succeeded and the workflow has not been cancelled. Their explicit
`!cancelled()` status check overrides GitHub's implicit `success()`, so skipped
or failed dependencies still reach the result evaluator. Cancelling the workflow
stops the gates instead of scheduling `always()` work in a superseded run.
A missing plan output is not a valid successful selection.

## Read results honestly

`CI summary` reports selected non-advisory checks that failed, skipped, were
cancelled, or are missing. Unselected skips are expected. The `archive-results`
job is packaging evidence, not a validation receipt: abandoned or failed
reports do not fail the summary gate (Pages assembly still requires a
successful report when publishing). It is informational: the workflow does
not impose branch protection or decide when to merge.

Read advisory jobs and raw step outcomes too. `continue-on-error` can hide a
Spinel failure in the overall conclusion. A green summary is not proof that
every target passed, and a missing compiler/archive can block dependent checks
without those checks having executed. Spinel failures can originate in
Roundhouse, its runtime/RBS/packaging, or upstream; establish the cause before
attributing it. Do not add workarounds just to hide advisory failures.

For a failing lane, inspect its logs and retained reports/repro artifacts,
then run the owning local harness. Do not regenerate corpus baselines or
broaden comparison masks merely to turn CI green.

## Publication is separate

PR checks never deploy Pages. Both publication workflows accept only
`roundhouse-rb/roundhouse` main. Neither workflow publishes a PR or fork
branch.

### Update the site without full validation

1. Merge the site changes into `roundhouse-rb/roundhouse` main.
2. Start the site-only workflow:

   ```sh
   gh workflow run publish-site.yml --repo roundhouse-rb/roundhouse --ref main
   ```

3. Check the **Publish site** run. Its `site` job checks the assembled files;
   its `deploy` job publishes them after those checks pass.

The workflow restores the artifact from the last successful Pages deployment.
It updates `site/` and the browser entrypoints from the selected main commit.
It rebuilds WebAssembly only when compiler, runtime, or toolchain inputs change.
It runs page checks and the affected browser suites, not the language matrix.

Generated archives, the user guide, benchmark data, demo inputs, and archive
validation records keep their published bytes. This workflow does not refresh
those generated results or claim that they validate the new source revision.
`ci/site-publication.json` records the page, compiler, and retained archive
revisions separately.

The latest deployed artifact must exist, have a valid digest, and remain
unexpired. Its source must be an ancestor of the selected main commit.
If no usable baseline exists, publish through **Full validation** once.
Site-only artifacts remain available for seven days. Both publication paths
share the Pages lock, including baseline selection for a site-only update.

### Refresh generated downloads and reports

Pushes to main do not publish directly. The three-hour scheduled
**Full validation** cycle rebuilds the generated site and requests publication.
Manual full publication remains available with `publish=true`.

Full publication requires the compact floor (Ruby plus any selected
Rust/TypeScript lanes) and verified same-run assembly before deployment.
Main advancing while Full validation is still running does **not** abort
publish: deploy ships that run's assembled artifact for its validated SHA.
It does **not** require all extra/advisory lanes to pass. Failed archives may
be useful repro downloads, not validated output. The published
`ci/archive-results.json` reports archive presence and validation separately.
Evidence applies to exact bytes: testing a TGZ does not certify its sibling
ZIP/JSON.

CLI binary releases are different: the tag-triggered cargo-dist
[release workflow](../../.github/workflows/release.yml) creates GitHub Releases;
it does not inherit the Pages validation guards.

## Changing CI

Read the owner and its executable contract before editing:

| Concern | Source | Tests |
|---|---|---|
| Coverage and execution | [ci.yml](../../.github/workflows/ci.yml), [ci-plan.py](../../scripts/ci-plan.py), [ci-unit-tests.py](../../scripts/ci-unit-tests.py) | `tests/ci_unit_tests_test.py`, `tests/ci_plan_test.py`, `tests/ci_plan_focus_test.py`, `tests/ci_policy_workflow.rs`, `tests/workflow_yaml_parses.rs` |
| Toolchain selection | [ci.yml](../../.github/workflows/ci.yml), [`.ruby-version`](../../.ruby-version), [bin/rh](../../bin/rh) | `tests/ci_toolchain_workflow.rs`, `tests/rh_verify.rs`, `tests/rh_transpile.rs` |
| Receipt reuse | [ci-reuse.py](../../scripts/ci-reuse.py) | `tests/ci_reuse_test.py` |
| Fixture caching | [generate-fixture in ci.yml](../../.github/workflows/ci.yml) | `tests/ci_fixture_workflow.rs` |
| Archive evidence and Pages | [ci-archive-evidence.py](../../scripts/ci-archive-evidence.py), [ci-site.py](../../scripts/ci-site.py), [full-ci.yml](../../.github/workflows/full-ci.yml), [publish-site.yml](../../.github/workflows/publish-site.yml) | `tests/ci_site_test.py`, `tests/ci_policy_workflow.rs` |

Run the relevant suites with `cargo test --test <stem>`; Python tests can run
directly with `python3 -B tests/ci_reuse_test.py -v`, for example. Detailed
cache keys, receipt fingerprints, resource sampling, and GC-mode witnesses
belong beside their implementation and tests, not in a parallel prose spec.
