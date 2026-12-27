# Compiler changes

Read [AGENTS.md](../../AGENTS.md) for invariants. This page helps locate the
owner of a change; [pipeline internals](../pipeline/) and [compiler inputs](../data/)
explain the individual stages.

## Ownership map

Application emission follows Ruby/template ingest → analysis → shared
post-analyze lowering → target emission → packaged project/runtime.
Source consumers (check/LSP/MCP and `emit_preview`) intentionally analyze
without that shared lowering sequence; see [`src/session.rs`](../../src/session.rs).

| Responsibility | Start here |
|---|---|
| Expression IR / application structures | `src/expr.rs`, `src/dialect.rs` |
| Prism → IR | `src/ingest/expr.rs`; other inputs under `src/ingest/` |
| ERB/HAML → Ruby | `src/erb.rs`, `src/haml.rs`, `src/ingest/view.rs` |
| Type / effect inference | `src/analyze/body/mod.rs`, `src/analyze/effects.rs` |
| Method catalog / DB adapter | `src/catalog/`, `src/adapter.rs` |
| Shared lowering / pass order | `src/lower/mod.rs::POST_ANALYZE_PASS_ORDER` |
| Target syntax | `src/emit/` |
| Target identity (`BuildTarget`) | `src/build_target.rs` (wasm-safe; `project` re-exports it) |
| Project assembly / target dispatch | `src/project.rs::target_files` |
| Gem requires / Gemfile declarations; project extensions | `src/gems.rs`, `src/extensions.rs` |
| Framework sources / shared transpile driver | `runtime/ruby/`, `src/runtime_loader.rs` |
| Hand-written target glue | `runtime/<target>/` |

Framework behavior belongs once in `runtime/ruby/` or a shared lowering, not
as the same special case in several emitters. The runtime loader shares its
transpile driver through target hooks. New Ruby runtime files also need
registration in `src/project.rs::spinel_files`.

Every Ruby file under `runtime/ruby/` and `runtime/spinel/` uses
`# frozen_string_literal: true`. The directive follows an optional shebang
and precedes generated requires. `tests/runtime_frozen_string_literal.rs`
checks all runtime Ruby files.

Other entry points: `src/bin/` (CLI/debug tools), `wasm/` (browser compiler),
`editors/vscode/` (LSP client), `tools/compare/` (standalone differential oracle).
`scripts/` drives workflows; `tests/`, `e2e/`, and `tests/browser_smoke/` carry
the regression and browser harnesses.

## Adding an IR variant

1. Declare the variant in `src/expr.rs`. Retain source distinctions needed
   for expression IR round-trip; do not impose whole-app source preservation.
2. Ingest the construct in `src/ingest/expr.rs`. Unsupported shapes must
   produce an honest diagnostic, not disappear.
3. Update both type inference and effect traversal. An exhaustive match
   catches missing variants, not missing recursion or wrong effect propagation.
4. Add a shared lowering when targets need a simpler/common shape. Respect
   declared pass ordering and inspect all downstream walkers of the new nodes.
5. Implement correct target emission or keep the unsupported boundary explicit.
   Ruby expression emission must support snippet IR stability. Other targets
   are not permitted to silently approximate a construct accepted by `check`.
6. Pin ingest, inferred/lowered shape, and semantics with the appropriate
   [tests](testing.md#choosing-tests). Removing an error requires an emitted
   regression in `tests/emit_and_run.rs`, not just fewer diagnostics.

```sh
cargo test --test ingest
cargo run --bin roundhouse-ast -- --round-trip -e '[:a, :b]'
```

## Adding a statement to a class

A `LibraryClass` keeps its constants, includes and methods in separate lists;
`LibraryClass::ran` says in what order Ruby runs them, and holds the class
variable writes and the calls itself. A pass adds a write with
`ran.take(write)` and a call with `lc.add_call(call)` (`lc.insert_calls` where
the place among the calls is known). An ingest pass that adds a
constant or an `include` from source must record it as well:

- `class_body::record(lc)` when it is written in the class's own file;
- `class_body::record_at(lc, at)` when an `include` brought it from another
  file, with the end of that `include` as `at`.

Methods and generated code (`FileId(0)`) need nothing, nor does dropping an
item. The compiler asks only for the field in a new `LibraryClass` (`ran:
Default::default()` for a generated class), not for the record: without it the emitted
order can be wrong with no error. Every app `tests/emit_and_run.rs` emits is
checked for this, so the test of a new construct catches it, with two limits. A
class whose `ran` is empty is skipped, so a new way to build a class from source
needs its own assertion (`class_body::unrecorded`, as in
`tests/class_body_order.rs`). And the check sees that a statement is recorded,
not that its place is right: assert the order too.

## Semantic checks

Preserve evaluation order, short-circuiting, and once-only evaluation. Use
asymmetric values and an effectful operand in regression tests where duplication
or reordering could be hidden. A pass that cannot preserve semantics must leave
an explicit unsupported/residue boundary rather than emit plausible wrong code.

The equivalence claims are different:

- Expression ingest → Ruby emit → ingest checks **IR stability**.
- Whole-app byte-for-byte source round-trip is retired.
- `tests/lowered_ruby_emit.rs` checks lowered structure;
  `tests/spinel_toolchain.rs` exercises native compilation;
  `tests/emit_and_run.rs` exercises emitted Ruby behavior.

A clean analyzer result alone proves none of the last two. Target-only runtime
gaps must remain named; do not claim support merely because another target runs.
