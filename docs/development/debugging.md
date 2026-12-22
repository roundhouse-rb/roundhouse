# Debugging

First locate the broken boundary: ingest IR, typed/lowered IR, emitted source,
or the running program. Build the relevant tool once or invoke it with
`cargo run --bin <name> --`.

## Inspect a Ruby expression

[`roundhouse-ast`](../../src/bin/roundhouse-ast.rs) exposes Prism, template
compilation, ingest, and Ruby expression emission:

```sh
cargo run --bin roundhouse-ast -- --help
cargo run --bin roundhouse-ast -- -e '[:a, :b]'
cargo run --bin roundhouse-ast -- --stage prism -e '@x.y do end'
cargo run --bin roundhouse-ast -- --stage compile-erb view.html.erb
cargo run --bin roundhouse-ast -- --stage emit-ruby -e '"a#{x}b"'
cargo run --bin roundhouse-ast -- --stages --erb -e '<%= x %>'
cargo run --bin roundhouse-ast -- --round-trip -e '[:a, :b]'
```

A positional `.rb`/`.erb` file replaces `-e`; `.erb` selects template mode.
IR stages print JSON. `--round-trip` accepts plain Ruby only and compares
ingest → emit-ruby → ingest IR; it does not prove whole-app source equality
or runtime correctness. On divergence it prints both IRs and a diff.

## Inspect lowered IR

[`dump_ir`](../../src/bin/dump_ir.rs) analyzes and lowers a fixture before
dumping the shape consumed by application emitters. Narrow it to the failing
class/method rather than reading the entire app:

```sh
cargo run --bin dump_ir -- --help
cargo run --bin dump_ir -- fixtures/real-blog --select 'ArticlesController#create'
cargo run --bin dump_ir -- fixtures/real-blog --format json --select Article
```

`--raw-views` instead shows pre-lowering view bodies. Use the same selector
as the failing regression to distinguish a wrong lowering from a wrong emitter.

## Inspect emitted files

[`emit_preview`](../../src/bin/emit_preview.rs) is a narrow bench/browser
debugging tool. It analyzes source IR directly and emits bare files, **not**
the complete packaged application or the shared post-analyze lowering path:

```sh
cargo run --bin emit_preview -- --target rust --out /tmp/rh-preview fixtures/real-blog
```

It has no `--help`; its source lists supported targets and TypeScript profiles.
It replaces the output directory, so use a disposable path. For normal
application assembly, including Ruby/Spinel, use `bin/rh transpile <target>`.

## Find calls the emitted Ruby cannot answer

A lowering that covers only part of a construct can leave a call behind that
nothing in the emitted tree defines, or write one whose method takes other
arguments. `check` stays clean, and the program raises `NoMethodError` or
`ArgumentError` when it gets there. `--audit` reads the emitted Ruby back and
lists those calls, without a test that reaches them:

```sh
cargo run --release --bin roundhouse -- --target ruby --audit path/to/app -o /tmp/out
```

```
roundhouse: audit: app/views/topics/show.html.erb:5:7: warning[send_dispatch_failed]: `Views::Topics.tag` is called, but the emitted Ruby defines no such method (app/views/topics/show.rb:12)
roundhouse: audit: app/controllers/posts_controller.rb:14:26: warning[send_dispatch_failed]: `RouteHelpers.topic_path` is given 1 argument, but the emitted `topic_path` takes 2 (app/controllers/posts_controller.rb:25)
roundhouse: audit: 2 call(s) in the app's code look unanswered by the emitted Ruby
```

The first position is the app's source; the one at the end of a line, when
there is one, is the emitted file. Add `--survey --allow-unsupported` for an
app that does not transpile cleanly yet. One run lists every finding, so fix
them in a batch before the next compiler build, and run the audit again
before a slower `emit_and_run` test.

- It works on `ruby`, `jruby` and `spinel`. A gap in a shared lowering shows
  in the Ruby output too, so use `--target ruby` while working on another target.
- The audit runs nothing, but a `spinel` transpile may, with or without it: it
  boots the app's emitted Ruby when a gem changes the app's classes as it loads.
  `ROUNDHOUSE_OBSERVE_SHAPES=0` prevents that.
- Without the flag, those targets print only the count. A missing method on
  one of the app's models is an error either way.
- `--audit` lists the app's own code. `ROUNDHOUSE_AUDIT=1` lists findings in
  compiled gem source as well.
- A finding is a lead, not a verdict: a method may be defined as the program
  runs, or the call may sit in a method nothing calls (a partial that yields is
  written into the views that render it). [What the audit cannot see](../pipeline/verification.md#ingest-typing-and-execution)
  also means that an empty list does not prove the program runs.

## Compare running output or measure phases

`bin/rh compare <target>` drives Rails and the emitted server together.
The raw comparator is a [standalone crate](../../tools/compare/), not a root
Cargo binary. Using it on your own app: [the compare guide](../guide/verifying.md).
Do not mask a genuine translation bug as a variable value.

To see compiler phase wall times and process peak RSS:

```sh
ROUNDHOUSE_TIMINGS=1 cargo test --test emit_and_run the_unedited_blog_runs -- --nocapture
```

Timing is opt-in; a process high-water RSS is not per-phase allocated memory.
On Linux each line also reports the current anonymous RSS (`rss anon`),
which leaves out file-backed pages.

To see what holds the heap, build with the `memory-census` feature. Each
timing line then adds the exact live heap, its high-water mark over the
run so far (`live peak`), and the high-water mark within that phase or
lap alone (`phase peak`), so a late phase's own cost shows even when an
earlier phase peaked higher. `ROUNDHOUSE_MEMORY_CENSUS=1` prints the
size of every `App` field, the body/header split of the unit
collections, IR node counts and the analyzer's fields after ingest,
analysis, the post-analyze lowerings and emit:

```sh
cargo build --bin roundhouse --features memory-census
scripts/synth-app /tmp/synth --packs 50
ROUNDHOUSE_TIMINGS=1 ROUNDHOUSE_MEMORY_CENSUS=1 \
  target/debug/roundhouse --target ruby --survey --allow-unsupported -o /tmp/synth-out /tmp/synth
```

`scripts/memory-budget` checks two such runs, on two sizes of
`scripts/synth-app`, and fails when the peak, or its growth per pack,
exceeds `ci/memory-budget.json`. A change that lowers memory updates the
budget with `scripts/memory-budget --record`; raising it needs a reason in
the PR.
Other debugging controls are discoverable at their readers:
`rg -n 'ROUNDHOUSE_' src/ scripts/`. Matches include comments and generated
code; inspect the actual read before assuming a variable is live.
