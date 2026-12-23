# Upstream test suites

`scripts/upstream-suite` runs a gem's own test files, unmodified, against the
runtime an emitted Ruby tree ships. Apps show the constructs they happen to
use; a gem's tests state what the gem promises, so they also find what no app
has reached yet.

```sh
scripts/upstream-suite                       # every suite, against its ledger
scripts/upstream-suite activesupport number  # files whose path contains "number"
scripts/upstream-suite activesupport -v      # every failing assertion, not only a test's first
```

It emits the suite's app with tree-shaking off, boots that tree once, and runs
each test file, Minitest or RSpec, in a fork. A test's `require` of the gem is ignored, and a file
that loads the real gem anyway fails, so a pass is always the runtime's.
`tests/upstream_suites.rs` runs every suite in the unit job.

## What a suite holds

`tests/upstream/<name>/`:

| Path | Content |
|---|---|
| `suite.json` | upstream repository, tag and commit; `runner`, `"rspec"` or Minitest when absent; the `app` to emit, if any; the `files` that run; `extra_files`, what they read; `jobs`, where they cannot run side by side; `replaces`, the require paths the runtime stands in for; `survey`, the glob of upstream's test files |
| `vendor/` | those files, byte for byte, with upstream's license |
| `support/` | files laid over `vendor/`, in place of the test helper that would load the gem |
| `ledger.json` | tests that do not pass, by file and test name |

A ledger entry is `{ "kind": ..., "reason": ... }`. `unsupported` is a gap to
close. `out_of_scope` is a test of something the runtime does not claim, such
as the gem's private classes. A failing test without an entry fails the run,
and so does an entry whose test passes, so the ledger cannot go stale.

## What a result means

The files run as written: they are not compiled. A method that lowering
replaces at compile time (`5.minutes`, `x.to_d`, `simple_format`) has no
runtime definition for a test to call, so its failure here does not mean an
app cannot use it. Cover those by compiling the call, as
[`tests/emit_and_run.rs`](../../tests/emit_and_run.rs) does. This run is also
CRuby only; a change to a runtime file still needs its Spinel check.

## Adding files, or a gem

1. Check out the gem's repository at the version the suite pins.
2. See where its files stand: `scripts/upstream-suite <name> --survey <checkout>`,
   with a path filter or `-v` for the messages.
3. List the files in `suite.json` and copy them with `--vendor <checkout>`.
4. Fix the runtime. Enter in the ledger what is left, with the reason.

For a new gem, first write `suite.json` and the `support/` stand-in for its
test helper. An RSpec ledger names an example by its full description.

A gem whose tests build their models as they run cannot use an emitted tree,
whose models are compiled. Leave `app` out, and have the stand-in load the real
Active Record and the gem's runtime files from `ENV["UPSTREAM_SUITE_RUNTIME"]`,
as `tests/upstream/kt-paperclip` does. What the compiler writes into a model is
then the stand-in's, so cover that with `tests/emit_and_run.rs`.

When the gem is compiled from source, `app` is a fixture whose Gemfile names it,
so the emitted tree carries the compiled gem.
