//! Inference probe: how far does roundhouse's whole-program type
//! inference reach on framework-runtime code with NO RBS?
//!
//! The spinel-blog fixture is a metaprogramming-free Ruby blog whose
//! `runtime/ruby/active_record/*.rb` files are hand-shaped specimens of
//! framework code that fits Spinel's documented subset (no eval, no
//! send, no method_missing). They ship without RBS sidecars on
//! purpose: spinel uses pure inference. Running the same files
//! through roundhouse's analyzer with no RBS measures how close our
//! inference gets to spinel's coverage on the same input.
//!
//! This is the diagnostic that justifies the three-gap inference
//! work (return propagation, parameter unification, fixpoint). The
//! count reported here is the residual — what inference still can't
//! reach. If the residual is small enough, the framework-typing
//! prerequisite for Rust no longer requires authoring RBS for
//! runtime files; targeted RBS for public library signatures
//! suffices.
//!
//! Distinct from `runtime_src_integration::every_runtime_method_body_is_fully_typed`,
//! which gates on RBS-paired typing (different path, different
//! contract) and is `#[ignore]`'d while the framework-typing residual
//! closes. This test runs by default and tracks the inference-only
//! number — same fixture surface, different machinery.

use std::fs;
use std::path::Path;

use roundhouse::analyze::Analyzer;
use roundhouse::expr::{Expr, ExprNode, InterpPart};
use roundhouse::ingest::ingest_library_classes;
use roundhouse::ty::Ty;
use roundhouse::App;

const RUNTIME_DIR: &str = "runtime/ruby/active_record";

fn collect_untyped(e: &Expr, path: &str, out: &mut Vec<String>) {
    let ty_ok = matches!(&e.ty, Some(t) if !matches!(t, Ty::Var { .. }));
    if !ty_ok {
        out.push(format!("{path}: {:?} has ty={:?}", &e.node, e.ty));
    }
    match &*e.node {
        ExprNode::Lit { .. }
        | ExprNode::Var { .. }
        | ExprNode::Ivar { .. }
        | ExprNode::Const { .. }
        | ExprNode::Retry
        | ExprNode::Redo
        | ExprNode::ForwardArgs
        | ExprNode::ForwardKeywords
        | ExprNode::Defined { .. }
        | ExprNode::SelfRef => {}
        ExprNode::ForwardKeywordsWithPairs { entries } => {
            for (key, value) in entries {
                collect_untyped(key, path, out);
                collect_untyped(value, path, out);
            }
        }
        ExprNode::If { cond, then_branch, else_branch } => {
            collect_untyped(cond, &format!("{path}/if.cond"), out);
            collect_untyped(then_branch, &format!("{path}/if.then"), out);
            collect_untyped(else_branch, &format!("{path}/if.else"), out);
        }
        ExprNode::Send { recv, args, block, .. } => {
            if let Some(r) = recv {
                collect_untyped(r, &format!("{path}/send.recv"), out);
            }
            for (i, a) in args.iter().enumerate() {
                collect_untyped(a, &format!("{path}/send.arg[{i}]"), out);
            }
            if let Some(b) = block {
                collect_untyped(b, &format!("{path}/send.block"), out);
            }
        }
        ExprNode::StringInterp { parts } => {
            for (i, p) in parts.iter().enumerate() {
                if let InterpPart::Expr { expr } = p {
                    collect_untyped(expr, &format!("{path}/interp[{i}]"), out);
                }
            }
        }
        ExprNode::Seq { exprs } => {
            for (i, e) in exprs.iter().enumerate() {
                collect_untyped(e, &format!("{path}/seq[{i}]"), out);
            }
        }
        ExprNode::BoolOp { left, right, .. } => {
            collect_untyped(left, &format!("{path}/boolop.left"), out);
            collect_untyped(right, &format!("{path}/boolop.right"), out);
        }
        ExprNode::RescueModifier { expr, fallback } => {
            collect_untyped(expr, &format!("{path}/rescue.expr"), out);
            collect_untyped(fallback, &format!("{path}/rescue.fallback"), out);
        }
        ExprNode::Let { value, body, .. } => {
            collect_untyped(value, &format!("{path}/let.value"), out);
            collect_untyped(body, &format!("{path}/let.body"), out);
        }
        ExprNode::Lambda { body, .. } => {
            collect_untyped(body, &format!("{path}/lambda.body"), out)
        }
        ExprNode::MethodRef { recv, .. } => {
            if let Some(r) = recv {
                collect_untyped(r, &format!("{path}/method_ref.recv"), out);
            }
        }
        ExprNode::Apply { fun, args, block } => {
            collect_untyped(fun, &format!("{path}/apply.fun"), out);
            for (i, a) in args.iter().enumerate() {
                collect_untyped(a, &format!("{path}/apply.arg[{i}]"), out);
            }
            if let Some(b) = block {
                collect_untyped(b, &format!("{path}/apply.block"), out);
            }
        }
        ExprNode::Hash { entries, .. } => {
            for (i, (k, v)) in entries.iter().enumerate() {
                collect_untyped(k, &format!("{path}/hash[{i}].key"), out);
                collect_untyped(v, &format!("{path}/hash[{i}].value"), out);
            }
        }
        ExprNode::Array { elements, .. } => {
            for (i, el) in elements.iter().enumerate() {
                collect_untyped(el, &format!("{path}/array[{i}]"), out);
            }
        }
        ExprNode::Case { scrutinee, arms } => {
            collect_untyped(scrutinee, &format!("{path}/case.scrut"), out);
            for (i, arm) in arms.iter().enumerate() {
                if let Some(g) = &arm.guard {
                    collect_untyped(g, &format!("{path}/case.arm[{i}].guard"), out);
                }
                collect_untyped(&arm.body, &format!("{path}/case.arm[{i}].body"), out);
            }
        }
        ExprNode::CaseMatch { scrutinee, arms, else_body } => {
            collect_untyped(scrutinee, &format!("{path}/case_match.scrut"), out);
            for (i, arm) in arms.iter().enumerate() {
                arm.pattern.for_each_expr(&mut |e| {
                    collect_untyped(e, &format!("{path}/case_match.arm[{i}].pattern"), out);
                });
                if let Some((_, g)) = &arm.guard {
                    collect_untyped(g, &format!("{path}/case_match.arm[{i}].guard"), out);
                }
                collect_untyped(&arm.body, &format!("{path}/case_match.arm[{i}].body"), out);
            }
            if let Some(e) = else_body {
                collect_untyped(e, &format!("{path}/case_match.else"), out);
            }
        }
        ExprNode::MatchPredicate { value, pattern } | ExprNode::MatchRequired { value, pattern } => {
            collect_untyped(value, &format!("{path}/match.value"), out);
            pattern.for_each_expr(&mut |e| {
                collect_untyped(e, &format!("{path}/match.pattern"), out);
            });
        }
        ExprNode::Assign { value, .. } | ExprNode::OpAssign { value, .. } => {
            collect_untyped(value, &format!("{path}/assign.value"), out)
        }
        ExprNode::Yield { args } => {
            for (i, a) in args.iter().enumerate() {
                collect_untyped(a, &format!("{path}/yield.arg[{i}]"), out);
            }
        }
        ExprNode::Raise { value } => {
            collect_untyped(value, &format!("{path}/raise.value"), out)
        }
        ExprNode::Return { value } => {
            collect_untyped(value, &format!("{path}/return.value"), out)
        }
        ExprNode::Super { args, block } => {
            if let Some(args) = args {
                for (i, a) in args.iter().enumerate() {
                    collect_untyped(a, &format!("{path}/super.arg[{i}]"), out);
                }
            }
            if let Some(b) = block {
                collect_untyped(b, &format!("{path}/super.block"), out);
            }
        }
        ExprNode::BeginRescue { body, rescues, else_branch, ensure, .. } => {
            collect_untyped(body, &format!("{path}/begin.body"), out);
            for (i, r) in rescues.iter().enumerate() {
                for (j, c) in r.classes.iter().enumerate() {
                    collect_untyped(c, &format!("{path}/begin.rescue[{i}].class[{j}]"), out);
                }
                collect_untyped(&r.body, &format!("{path}/begin.rescue[{i}].body"), out);
            }
            if let Some(e) = else_branch {
                collect_untyped(e, &format!("{path}/begin.else"), out);
            }
            if let Some(e) = ensure {
                collect_untyped(e, &format!("{path}/begin.ensure"), out);
            }
        }
        ExprNode::Next { value } | ExprNode::Break { value } => {
            if let Some(v) = value {
                collect_untyped(v, &format!("{path}/next.value"), out);
            }
        }
        ExprNode::Splat { value } | ExprNode::KeywordSplat { value } => {
            collect_untyped(value, &format!("{path}/splat.value"), out);
        }
        ExprNode::MultiAssign { value, .. } => {
            collect_untyped(value, &format!("{path}/multi_assign.value"), out);
        }
        ExprNode::While { cond, body, .. } => {
            collect_untyped(cond, &format!("{path}/while.cond"), out);
            collect_untyped(body, &format!("{path}/while.body"), out);
        }
        ExprNode::Range { begin, end, .. } => {
            if let Some(b) = begin {
                collect_untyped(b, &format!("{path}/range.begin"), out);
            }
            if let Some(e) = end {
                collect_untyped(e, &format!("{path}/range.end"), out);
            }
        }
        ExprNode::Cast { value, .. } => {
            collect_untyped(value, &format!("{path}/cast.value"), out);
        }
    }
}

fn build_app_from_runtime() -> App {
    let mut app = App::new();
    let dir = Path::new(RUNTIME_DIR);
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read_dir {RUNTIME_DIR}: {e}"))
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("rb"))
        .collect();
    entries.sort();
    for path in entries {
        let source = fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let path_str = path.display().to_string();
        let classes = ingest_library_classes(&source, &path_str)
            .unwrap_or_else(|e| panic!("ingest {path_str}: {e:?}"));
        for lc in classes {
            app.library_classes.push(lc);
        }
    }
    app
}

/// Diagnostic probe — runs the analyzer (with the new fixpoint
/// loop) over the spinel-blog runtime files and reports the residual
/// untyped count. Asserts only that the count doesn't regress past a
/// known ceiling, so the test fails loud if a future change breaks
/// inference; tighten the bound as inference improves. The actual
/// count is printed with `--nocapture` so progress is visible.
#[test]
fn untyped_subexpressions_baseline() {
    let mut app = build_app_from_runtime();
    Analyzer::new(&app).analyze(&mut app);

    let mut all_untyped: Vec<String> = Vec::new();
    let mut like_untyped = 0;
    for lc in &app.library_classes {
        for method in lc.methods() {
            let path = format!("{}#{}", lc.name.0.as_str(), method.name.as_str());
            let before = all_untyped.len();
            collect_untyped(&method.body, &path, &mut all_untyped);
            if lc.name.0.as_str() == "ActiveRecord::Base"
                && method.name.as_str() == "sanitize_sql_like"
            {
                like_untyped += all_untyped.len() - before;
            }
        }
    }

    eprintln!(
        "spinel-blog runtime active_record/: {} untyped sub-expressions \
         across {} library classes",
        all_untyped.len(),
        app.library_classes.len()
    );

    // The constants sit on the measured residual. A later drop lowers
    // them in the same commit; they are not a budget with headroom.
    // 2026-10-05: 500 -> 505, MEASURED after the request-key finder
    // refresh onto 132a26c7. With this same analyzer and collector,
    // pristine 4f5a1239 / 132a26c7 runtimes measure 470 / 476; the
    // finder runtime on those bases measures 497 / 505. The eight new
    // candidate sites are Relation#include? (+5) and #more_than? (+3).
    // Two membership call arguments additionally inherit the cast's
    // unresolved input when no signatures/caller context are supplied.
    // Existing finder/parser sites are unchanged. The companion RBS
    // probe and full-context runtime gate still require every new finder
    // method to be fully typed; no node is excluded from this raw probe.
    // Float request inputs: 505 -> 512, MEASURED with the identical
    // collector over the runtime before/after the numeric-value fix.
    // All seven added sites are IntegerKeyCast#parse's unseeded Float
    // guard/input reads and comparisons; no existing site changes.
    // Its RBS-paired method still has the separate zero-residual assertion.
    // TokenFor (#450) on the same collector: 512 -> 519, MEASURED on
    // pristine upstream/main after #450+#438. The seven new sites are
    // ActiveRecord::TokenFor helpers under the spinel-blog runtime
    // probe; the Float ceiling was never re-measured against TokenFor.
    // exists? key dispatch (#549 / #403): 519 -> 523, MEASURED. Four new
    // Base sites from exists? / _exists_primary_key_input (nil guard +
    // cast + adapter). Companion RBS probe stays at zero residual.
    // Pessimistic locking (#644 / #671): 523 -> 529, MEASURED. The six
    // new sites are `with_lock`'s `*args` split (the trailing options
    // Hash and the lock clause) and the `isolation:` / `requires_new:` /
    // `joinable:` pass-through into `transaction`, all accepted and
    // ignored under SQLite. Its RBS-paired methods keep the gradual
    // `untyped` escape `self.transaction` already has.
    // RecordNotFound's model/primary_key/id: 529 -> 534, MEASURED on
    // the runtime after #671. The five new sites are the finder inputs
    // the raises now pass through: `id` in Base#find (x2), Relation#find
    // and Relation#find_ids, and the ruby-family Base#find_by!'s
    // `conditions`. Companion RBS probe stays at zero residual.
    // Rails 8.1 finder-miss wording: 534 -> 540, MEASURED. The net six
    // new sites are all in Relation#find_ids' multi-id message (the
    // `inspect`ed id list and the interpolated model, key and expected
    // count); the single-id messages trade one site for one.
    // Relation#find(nil)'s "without an ID" raise (#689 review):
    // 540 -> 541, MEASURED. The one new site is the `id.nil?` guard's
    // read of the unseeded `id`.
    // `Base.uncached` (campfire's push pool test): 541 -> 547, MEASURED.
    // The six new sites are its `Db.query_cache_*` calls and the block
    // value, read here without the Db contract — the same escape
    // `self.transaction`'s `Db.exec` calls already take.
    // `Relation#order_sql` / `#reorder_sql` (`order(Arel.sql(…))`,
    // campfire's `reorder(Arel.sql("+messages.created_at"))`): 547 ->
    // 549, MEASURED — each one's `fragment` parameter, read here
    // without its RBS.
    // Transaction join/pin + its `ensure`-based non-local-exit fix
    // (spinel-txn-pin #693, matz/spinel#8182), rebased onto #704:
    // 549 -> 561, MEASURED. `self.transaction`'s per-thread nesting
    // depth reads/writes through `Db._txn_depth`/`=` (runtime/ruby/db.rbs)
    // instead of a raw `Thread.current[:ar_txn_depth]`: the companion
    // RBS-paired probe has no model for the `Db` the depth used to
    // bypass, so the raw `Thread.current` read/write there typed as the
    // unresolved `Var`, not the honest gradual `Untyped` — routing it
    // through `Db`'s own declared contract is what brings that probe to
    // zero residual (see its hand-authored RBS and the `insert_db_stub`
    // mirror). This raw-inference probe (zero hand-authored signatures
    // anywhere, not even for the app's own runtime shims) has no such
    // stub for `Db` — confirmed by reverting to the `Thread.current` form
    // and re-measuring: exactly 549 (this branch's base after rebasing),
    // so the old form cost this probe nothing. Eleven of the twelve new
    // sites are the depth variable's reads/writes/arithmetic now going
    // through an unmodeled `Db` method; the twelfth is the `ensure`-based
    // non-local-exit fix (CodeRabbit on #693) — its outer branch's
    // `ensure`'s `if rolled_back then nil else … end` has to unify `nil`
    // against the unresolved `Db.exec("COMMIT")` call. Its RBS-paired
    // method stays at zero residual throughout.
    // `raise ActiveRecord::Rollback` (campfire's messages_count and
    // creation tests): 561 -> 562, MEASURED by removing the one line.
    // The new site is the Rollback arm's `Db.exec("ROLLBACK")`, read
    // here without the Db contract like the other arm's.
    // `clear_query_caches_for_current_thread` and `raw_connection.
    // transaction(:immediate)` (campfire's caching tests and its
    // messages_count trigger repair): 562 -> 569, MEASURED by removing
    // each — 4 for the former's `Db.query_cache_*` calls (the same escape
    // `uncached` takes), 3 for the latter's `Db.exec` calls.
    // `requires_new:` savepoints: 569 -> 578, MEASURED by removing them.
    // All nine are the nested branch's new `Db.exec` SAVEPOINT / RELEASE /
    // ROLLBACK TO calls (and the `if`/`unless` arms holding them) plus the
    // `depth` read in the savepoint name, unmodeled here like the others.
    // #818 AssociationReflection + `reflect_on_association`: 578 -> 583,
    // MEASURED — initialize ivar writes and the name/assoc loop under
    // raw inference (no RBS on this probe).
    // `Model.find_or_initialize_by` / `find_or_create_by` / `find_or_create_by!`
    // and Relation's `find_or_initialize_by` / `find_or_create_by!`:
    // 578 -> 592, MEASURED over that commit.
    // Meta-PR #802 (exists? arity / where-seed / related Relation arms):
    // 592 -> 603, MEASURED on tip 86936194's CI unit shard.
    // Remount remeasure after #818 merge: 603 -> 608.
    // `ErrorDetail`'s full message: 608 -> 610, MEASURED — its
    // initialize ivar write, untyped here like the other three fields'.
    // `ErrorDetail#symbolic`: 610 -> 612, MEASURED — the same write.
    // `ErrorDetail#optionless`: 612 -> 614, MEASURED — the same write.
    // `ActiveRecord::Preloading.records` / `Base#_preload_as_group` (mixed-model
    // `Associations::Preloader`): 614 -> 632, MEASURED — 16 + 2, every
    // read of the `records`/`specs`/`group` parameters, untyped here
    // without the RBS the runtime gate reads them with.
    // `param_ty_with_default` no longer types a `= nil` parameter as
    // always-`Nil` when no call site gives it a type: 632 -> 677,
    // MEASURED — every read of such a parameter (Arel::Table/Attribute
    // column/qualified/subquery/fragment, ErrorDetail's five ivar
    // writes, etc.) is now a real inference var instead of a folded
    // `Nil`, which is the honest "unknown" the RBS already says
    // (`?untyped`) rather than a type that silently zeroed `presence`.

    // `sanitize_sql_like` itself, without its String parameter RBS.
    // MEASURED 4 on 2026-10-19 (the old 27 counted the helper bodies,
    // which the existing ledger now owns). Remeasured 3 after merging
    // main: the `source = value` assign, the `value` read, and the
    // escape call's `value`. The wildcard call's `source` is no longer
    // a var on this analyzer.
    const LIKE_CEILING: usize = 3;
    let existing_untyped = all_untyped.len() - like_untyped;
    eprintln!("inference-only ledger: existing={existing_untyped}, sanitize_sql_like={like_untyped}");
    // Transactional saves (connection.rb: `save`/`destroy`/`touch` in a
    // transaction, commit callbacks enlisted until the outermost COMMIT):
    // 676 -> 757, MEASURED against origin/main 57f9521d3's runtime. The
    // new `_commit_enlisted` (37), `_rollback_enlisted` (23),
    // `_save_committed`/`_destroy_committed` (6), `_touch_owner` /
    // `_adopt_touch_owner` (6), `_restore_after_rollback` (2) and the
    // `transaction` / `update_attribute` / `changes_to_save` additions
    // all read the enlisted list through `Db._txn_records` (or the
    // owner slot) — unmodeled `Db` here, as the depth counter's reads
    // above are; the RBS-paired gate types them all.
    // Non-joinable fixture transactions (savepoints under
    // `use_transactional_tests`): 757 -> 787, MEASURED by swapping
    // connection.rb against this branch's base. The net thirty are
    // `_txn_parent_joinable?` (6), `_txn_note_joinable` (11), six more
    // in `transaction` (the parent-joinable read and the savepoint
    // name/flag), and `_commit_enlisted` moving into
    // `_commit_enlisted_from` (37 -> 44, the extra `from` reads). Same
    // unmodeled `Db` accessors as the depth counter; the RBS-paired
    // gate types them.
    // Raw `transaction` savepoints when SQLite is already open (the
    // fixture BEGIN must not be a second BEGIN): 787 -> 794, MEASURED.
    // The seven new sites are that branch's `Db.transaction_open?`,
    // `Db._txn_depth`, and `Db.exec` calls, unmodeled here like the
    // other `Db` reads. The RBS-paired gate types the method.
    // Remeasured 780 on 2026-10-19 against this tree: the 794 constant
    // had headroom the later runtime no longer uses.
    // MEASURED 766 on 2026-10-19: commit and rollback share
    // `_take_enlisted`, so the `Db._txn_records` slice is read once.
    // MEASURED 765 on 2026-10-19: the savepoint ROLLBACK TO / RELEASE
    // pair lives in `RawConnection._rollback_savepoint`, called from
    // the raw transaction and both rescue arms of `Base.transaction`.
    // Remeasured 634 on 2026-10-19 after merging main. The analyzer's
    // narrowing and the pluck rest-arg removed sites this constant
    // still counted; 765 had that headroom.
    // MEASURED 631 on 2026-10-19: save and destroy share
    // `_enlist_or_run`, so the `Db._txn_depth` / `Db._txn_records`
    // walk is read once.
    // MEASURED 837 on 2026-10-19 after merging main (`sanitize_sql_like`
    // stays 3). Main's ledger was 631. `ActiveRecord::Tasks` and the
    // Rake subset add the unseeded-parameter and `Db` reads this probe
    // does not type; the RBS-paired probe types the same files.
    // MEASURED 844 on 2026-10-19: schema load plans every statement
    // before the first DROP, and migrate refuses a schema dump before
    // it rewrites a table. Those helpers are unseeded here.
    // This probe has no RBS, so a new parameter read is a var. The
    // framework-surface classes add `Arel.sql`'s bind walk,
    // `Arel::Nodes` (`SqlLiteral`, `Quoted`, `Not`, `Case`,
    // `NamedFunction`), `Associations::Preloader`, `Type::String`,
    // `Type::Integer`, and `RecordNotDestroyed`. The RBS-paired
    // runtime gate still has zero vars in those methods.
    // Unmatched-bind checks and quoted CASE values read the same
    // untyped parameters again.
    // MEASURED 993 on 2026-10-19 after rebasing onto main's 844.
    // The framework-surface classes are unseeded on this probe.
    // MEASURED 1014 on 2026-10-20: `Relation#column_predicate` renders a
    // Range as Rails' comparison (#1130). No Range type, so the range,
    // its ends, and Array elements that may hold one are vars here
    // (993 → 1014, +21 on this probe; the RBS-paired gate measures +12
    // gradual sites in relation.rb and bumps its own ceiling to 846).
    // MEASURED 1043 on 2026-10-21 (main measured 1009): `touch_later`
    // defers a `belongs_to …, touch: true` to the COMMIT, enlisting
    // kind 3 on `Db._txn_records` (`touch_later` +13), and
    // `_flush_deferred_touches_from` walks those entries (+16);
    // `_commit_enlisted_from` skips them (+4) and `transaction` calls
    // the flush (+1). Entry reads off `Db._txn_records` are vars on
    // this RBS-less probe, as `_commit_enlisted_from`'s were already.
    // MEASURED 1082 on 2026-10-21: `current_transaction.after_commit`
    // holds its work on `Db._txn_callbacks` until the COMMIT
    // (`_run_after_commits_from` +20, `_drop_after_commits_from` +7,
    // `_after_commit` +6, `transaction` +6 for the savepoint mark and
    // the run/drop calls). The same untyped reads off a `Db` list as the
    // records above.
    // MEASURED 1085 on 2026-10-22: a record's column read by name
    // (`read_attribute`, `write_attribute`, `attribute_in_database`)
    // answers whatever that column holds (+3 in connection.rb's Base).
    // MEASURED 1086 on 2026-10-22: `merge` carries a merged `none` through
    // `other.explicit_none?`, read off the same untyped `other` its
    // `other.null_relation?` already reads (+1 in relation.rb).
    // MEASURED 1085 on 2026-10-23, with `Base.sanitize_sql_for_order(condition)`
    // answering its String unchanged; its parameter is a var on this
    // RBS-less probe (`(String) -> String` in connection.rbs).
    // MEASURED 1092 on 2026-10-26: `record_timestamps=` keeps the switch per
    // class (`TimestampSwitches.store` / `lookup`), and the reader walks the
    // ancestors for it. The class name and value parameters are vars on this
    // RBS-less probe (+7 in connection.rb); the RBS-paired gate types them.
    // MEASURED 1101 on 2026-10-26 (on 1092): `ActiveRecord::Bounds` holds
    // a `where` Range's non-numeric ends for Spinel, and `column_predicate`
    // reads them; its parameters and readers are vars on this RBS-less
    // probe (+9 in relation.rb); the RBS-paired gate types them.
    // MEASURED 1105 on 2026-10-26 (on 1101): the same Bounds element of a
    // condition Array, read untyped where the predicate builds its SQL
    // (+4 in active_record/relation.rb, 1101 -> 1105).
    // MEASURED 1110 on 2026-10-27 (on 1105): `ActiveRecord::EagerFilter`
    // carries an eager load's conditions and orders to the preload
    // walker; its parameters and readers are vars on this RBS-less probe
    // (+5 in active_record/relation.rb); the RBS-paired gate types them.
    // MEASURED 1112 on 2026-10-27 (on 1110): the filter's `where.not`
    // list, its parameter and reader (+2 in the same file), and the
    // preloads nested under the association (+2 more, 1114).
    // MEASURED 1121 on 2026-10-27 (on 1114): `clear_attribute_change` and
    // `restore_attribute!` take the column name; it is a var on this
    // RBS-less probe (+7 in active_record/connection.rb); the RBS-paired
    // gate types it.
    // MEASURED 1127 on 2026-10-27 (on 1121): hydration through the
    // adapter's `each_row` (`_hydrate_all`, `_adapter_all`,
    // `_adapter_find_by_id`, `Relation#load_records`). `ActiveRecord.adapter`
    // is `Var | nil` on this RBS-less probe, so the block's `row` is a var
    // (+4); the `select_rows(...).map` it replaces answered `Untyped`, and
    // `map` bound `row` to that. `_adapter_find_by_id`'s `id` goes through
    // the unmodeled `Db.escape_int` (+2). The RBS-paired gate types all six
    // through `each_row`'s block contract in base.rbs.
    // MEASURED 1136 on 2026-10-28: StaleObjectError accepts arbitrary records
    // and actions. This probe omits their Object? signatures, so their reads
    // are vars here (+9 in errors.rb, 1127 -> 1136); the RBS-paired gate adds 2.
    // MEASURED 1141 on 2026-10-28 with the same analyzer and collector
    // on main fa0b92c6 and this runtime (1136 -> 1141). All five new
    // sites are assign_attributes' two Hash reads, its each call,
    // the block key's to_s receiver and the block value. Existing methods and
    // sanitize_sql_like's three sites are unchanged.
    // MEASURED 1126 on 2026-10-29 after merging main 00e6fc23: the same
    // analyzer and collector measure 1124 total on main and 1129 here.
    // The five additional sites are all in Base#assign_attributes; every
    // other method's count is unchanged. Both totals include the same
    // 3 sanitize_sql_like sites, excluded from this ceiling (1141 -> 1126).
    // MEASURED 1111 after merging main f7ec7427 with the current analyzer:
    // the same collector measures 1109 total on main and 1114 here.
    // Only Base#assign_attributes adds sites (+5). Both totals include
    // the same 3 sanitize_sql_like sites, excluded here (1126 -> 1111).
    // MEASURED 1173 on 2026-10-30 against main dfd6a874 (1111): the bulk
    // writes' rows are attribute Hashes whose values are whatever the app
    // passes, and their parameters are vars on this RBS-less probe. Every
    // added site is in a method the bulk writes add or change: upsert_all
    // (+10), upsert (+1), _returned_rows (15), _insert_rows (11), insert,
    // insert_all, insert!, insert_all! (14), _string_keyed_rows (4),
    // _bulk_stamps (2), _database_now_sql and _same_value_sql (1 each),
    // Arel::Nodes.quote_scalar's boolean escape (2) and
    // Relation#bound_text (1). The RBS-paired gate types them.
    // MEASURED 1192 on 2026-10-30 against main 3dfccb68 (1173): Relation's
    // `and`/`and!` read the other relation's conditions and none (+10),
    // `unscope_parts`/`unscope_part!` read the part names (+8), and `lock`
    // reads its clause (+1). Their parameters are vars on this RBS-less
    // probe; relation.rbs and connection.rbs type them for the RBS-paired gate.
    // MEASURED 1209 on 2026-10-30 (on 1192): `and` refuses structurally
    // different relations, as Rails does, and keeps the other's HAVINGs.
    // `structurally_incompatible_with` reads the other relation's parts
    // (+10), `and!` its HAVINGs and the check (+6), and `structural_values`
    // its own list (+1). relation.rbs types them for the RBS-paired gate.
    // MEASURED 1210 on 2026-10-31 (on 1209): the ruby-family Base#slice
    // parses a temporal column's stored text into the Time its reader
    // answers, reading the untyped `[]` value a second time (+1 in
    // active_record/connection.rb), as `_as_json_only` does.
    // MEASURED 1228 on 2026-11-03 (on 1210): solid_queue's record models
    // read the schema through `connection.schema_cache.columns_hash`,
    // whose `SchemaCache` and `Column` (its name, declared type and the
    // limit parsed from it) are new in active_record/connection.rb, as
    // are `Base.table_exists?`/`column_names`; their parameters and the
    // type text they read are vars on this RBS-less probe (+18), and
    // connection.rbs types them for the RBS-paired gate.
    // MEASURED 1232 on 2026-11-04 (on 1228): `Type::Value#serialize`
    // reads its value three times and `initialize` its `json_coder`
    // once, vars on this RBS-less probe (+4 in active_record/types.rb);
    // types.rbs types them for the RBS-paired gate.
    // MEASURED 1234 on 2026-11-07 (on 1232): the ruby-family reopen of
    // `Base#error_full_messages_for` answers the full messages frozen; it
    // reads each error detail and its `attribute`, vars on this RBS-less
    // probe (+2 in active_record/connection.rb); connection.rbs types it
    // for the RBS-paired gate.
    // MEASURED 1238 on 2026-11-08 (on 1233, against a ledger of 1234):
    // partial writes in active_record/connection.rb. `_attributes_snapshot`
    // reads each attribute's key and value (+3), `_enlist_direct_write` the
    // transaction depth and enlisted list (+3), `update_column` and
    // `update_columns` the names they write (+1 each), and
    // `clear_attribute_change` no longer reads `attributes` directly (-3).
    // These are vars on this RBS-less probe; connection.rbs types them for
    // the RBS-paired gate.
    // MEASURED 1242 on 2026-11-12 (devise-lockable, on 1238): +4 in the runtime this branch changes
    // (active_record/connection.rb's `increment_counter`/`decrement_counter` and `find_or_*_by`, relation.rb's
    // `find_or_*_by`), whose parameters are vars on this RBS-less probe; their RBS types them for the
    // RBS-paired gate, which stays at its ceiling.
    // MEASURED 1276 on 2026-11-12 (main 2df7ba939: 1238): the `where` casts
    // of an enum column, `ActiveRecord.enum_where_int` (+20) and
    // `enum_where_str` (+17) in active_record/relation.rb, read the where
    // value, the mapping's label and value lists and the nil label, which
    // no runtime call site types (a model's generated `_enum_where_value`
    // calls them); +1 on the module's own residual. relation.rbs types them
    // for the RBS-paired gate, which stays at main's count.
    // MEASURED 1280 on 2026-11-12 (merging main e5e647a77, 1242, into this
    // branch's 1276): the two notes above add up, +4 and +38.
    // MEASURED 1284 on 2026-11-13 (doorkeeper, on main's 1280): `Base.columns` and `Column`'s `null` argument in
    // active_record/connection.rb (+4), vars on this RBS-less probe; connection.rbs types them for the RBS-paired gate.
    // MEASURED 1341 on 2026-11-14 (relation queries, on main's 1268): the
    // parameters and block values of the Relation methods this branch adds,
    // vars on this RBS-less probe. `scoping` (+49: `take_query_scalars` 26,
    // `current_scope_for` 10, `copy_query_state_to` 5, `scoping` 4,
    // `initialize` 3, `drop_inherited_scope!` 1), `merge_orders!` and
    // `merge!` (+16), `delete` (+5), `async_count` and `Promise` (+6),
    // `_missing_attribute` and `_as_json_only` in active_record/connection.rb
    // (+3), less `unscope_part!` and `order_sql!` (-5, -1). relation.rbs and
    // connection.rbs type them for the RBS-paired gate, which stays at 0.
    // MEASURED 1342 on partial-select writes (1341): `_note_loaded` in
    // active_record/connection.rb drops its column `name`, a var on this
    // RBS-less probe (+1); connection.rbs types it for the RBS-paired gate.
    // MEASURED 1343 on partial-select reads (1342): `read_attribute`
    // checks its `name` against the row's unloaded columns before it
    // reads `self[name]` (+1 in active_record/connection.rb).
    // MEASURED 1345 on scoped reordering (1343): `copy_query_state_to`
    // hands `take_query_scalars` the relation's `@reordering` too, a var
    // on this RBS-less probe at both ends (+2 in active_record/relation.rb).
    // MEASURED 1347 on async_count(:id) of a select (1345): `async_count`
    // reads its `column` twice more to count the key of a relation with a
    // `select`, a var on this RBS-less probe (+2 in active_record/relation.rb).
    // MEASURED 1351 on unscoped's block value (1347): `scoping` and
    // `Model.unscoped { }` bind the block's value before their ensure, so
    // the Spinel binary keeps it, a var on this RBS-less probe (+2 in
    // active_record/relation.rb, +2 in active_record/connection.rb).
    // MEASURED 1352 on partial-select writes (1351): `_note_loaded` in
    // active_record/connection.rb names the column it assigned in the row's
    // pending writes, so it reads the column name twice more — the early
    // return for one that was not left out, and `name.to_s` (+2); less
    // `read_attribute`, whose unloaded check and `[]` read now pass the
    // Symbol it normalizes to instead of the name as given, which types
    // both (-1). The names are vars on this RBS-less probe;
    // connection.rbs types them for the RBS-paired gate, which stays at 0.
    // MEASURED 1354 on PostgreSQL array columns (1352): a bulk write passes
    // each value through `Model._written_sql(column, value)`, which hands
    // an Array to `encode_written(column, value)`; both take a column value
    // of any type, as `escape_value` does, so their `value` reads are vars
    // on this RBS-less probe (+2 in active_record/connection.rb).
    // connection.rbs types them for the RBS-paired gate, which stays at 0.
    // MEASURED 1355 on aasm (1354): `attribute_names` in active_record/connection.rb
    // leaves out the row's unloaded columns, reading each column `name` in its
    // block, a var on this RBS-less probe (+1); connection.rbs types it for the
    // RBS-paired gate, which stays at 0.
    // MEASURED 1420 on has_many merges (1355): the parameters and block
    // values of the runtime methods this branch adds, vars on this
    // RBS-less probe. In active_record/relation.rb, `qualify_order_term`
    // (+25) and `merge_through_scope` (+10). In
    // active_record/connection.rb, `_merge_target` (+24) and
    // `_take_unchanged_attributes` (+6). relation.rbs and connection.rbs
    // type them for the RBS-paired gate, which stays at 0.
    // MEASURED 1424 on multi-column through ordering (1420):
    // `merge_through_scope` splits each order clause on commas before
    // qualifying it. `o.split(",")` and `clause.strip` are untyped on
    // this RBS-less probe, and so are their `o` / `clause` receivers
    // (+4 in active_record/relation.rb). relation.rbs types them for the
    // RBS-paired gate, which stays at 0.
    // MEASURED 1425 on a nil through-scope body (1424):
    // `merge_through_scope`'s `return self if other.nil?` reads `other`
    // once more, a var on this RBS-less probe (+1 in
    // active_record/relation.rb); relation.rbs types it for the
    // RBS-paired gate, which stays at 0.
    // MEASURED 1427 on expression orderings of a through scope (1425):
    // `merge_through_scope` asks each ordering clause whether it holds a
    // parenthesis or a quote before it splits it, two reads of a var on
    // this RBS-less probe (+2 in active_record/relation.rb); relation.rbs
    // types it for the RBS-paired gate, which stays at 0.
    // MEASURED 1428 on restore_attributes (1427): its block reads each
    // restored `name`, a var on this RBS-less probe (+1 in
    // active_record/connection.rb); connection.rbs types it for the
    // RBS-paired gate, which stays at 0.
    // MEASURED 1432 on association relation inverses (main e942cef18:
    // 1427): `_inversed_from` stores its owner and association name (+4)
    // and `load_records` hands the stored owner its rows (+1), vars on
    // this RBS-less probe (active_record/relation.rb); relation.rbs types
    // them for the RBS-paired gate, which stays at 0.
    // MEASURED 1433 on merging #2176 and #2177 (1427): restore_attributes's
    // +1 and the association relation inverses' +5, which add up.
    // MEASURED 1448 on uuid-keyed token_for (1433): active_record/token_for.rb's
    // payload writers take the key already written as JSON, a `key` var where
    // `id.to_s` read a String (+12), and `str_key` / `data_str_id` (+3), vars
    // on this RBS-less probe; token_for.rbs types them for the RBS-paired gate.
    // MEASURED 1434 on routed connection handles (main 105a34827: 1433):
    // the Db slot calls a connection handle makes in
    // active_record/connection.rb read the Db contract, which this
    // RBS-less probe does not model, as `self.transaction`'s `Db.exec`
    // calls do: `Base.connection`'s `Db.connection_slot` and the `slot` it
    // answers (+4), `transaction`'s guard (+2), and `enter_slot` /
    // `leave_slot` in `execute`, `select_rows` and `exec_update` with
    // `raw_connection`'s guard (+8). `Base.connection` now answers a
    // `Connection.new` on one arm, so its callers' chains in
    // migration_runner.rb, schema_reader.rb and tasks.rb type (-13).
    // db.rbs and connection.rbs type them for the RBS-paired gate.
    // MEASURED 1436 on a held `with_connection` (1434): the handle's
    // `_hold_slot` and `_release_slot` call `Db.enter_slot` and
    // `Db.leave_slot`, the Db contract this probe does not model, as the
    // handle's statements do (+2 in active_record/connection.rb);
    // `with_connection` itself adds none. db.rbs and connection.rbs type
    // them for the RBS-paired gate.
    // MEASURED 1451 on merging main 2d02f862f (1448) with the routed
    // connection handles' +3, which add up.
    // MEASURED 1439 on PostgreSQL row locking (main 1a54a7397: 1433):
    // the ruby family's `lock!` / `_lock_row` (active_record/connection.rb)
    // add 6. Four read the `lock` argument, typed only by connection.rbs,
    // which this RBS-less probe does not load; the other two are the `Db`
    // receivers of `Db.adapter_name` and `Db.exec`, as in `Relation#lock`.
    // MEASURED 1446 on the #2201 review (1439 above): `_lock_row` keeps
    // the lock's row through `Db.exec_returning` / `Db.step?` /
    // `Db.finalize` (+7). The `stmt` local, its begin/ensure and the three
    // `Db` results read as untyped on this RBS-less probe, as `Db.exec` did.
    // MEASURED 1464 on merging main 7d9513597 (1451) with the row locking's
    // +13 (1446 less main 1a54a7397's 1433), which add up.
    // MEASURED 1465 on a fixpoint entry answering what it did not know (1464):
    // `version_recorded?`'s `version` parameter in
    // active_record/migration_runner.rb moves between two spellings of untyped (`Var`
    // and `Untyped`) as its callers' rows settle, a move the fixpoint no
    // longer counts toward a pin, so it stays unresolved on this RBS-less
    // probe (+1); migration_runner.rbs types it for the RBS-paired gate.
    // MEASURED 1452 on PostgreSQL uuid casts (1451): a record's id under a
    // uuid column is read on its own arm, `uuid_value_predicate(qcol,
    // val._primary_key_value)`, as the bound arm already reads it. That is
    // one more `_primary_key_value` send this RBS-less probe leaves
    // unresolved (+1 in active_record/relation.rb). base.rbs types it
    // `Integer` for the RBS-paired gate.
    // MEASURED 1465 on merging main 81b6491fc (1464) with the uuid casts'
    // +1 (1452 less 1451), which add up.
    // MEASURED 1467 on an unsaved record under a uuid column (1465): the
    // record arm reads `new_record?` and the key's `to_s` before casting
    // (+2 in active_record/relation.rb), so an unsaved record is
    // `IS NULL` as in Rails.
    // MEASURED 1470 on an unsaved record in a uuid IN list (1467): the
    // list's untyped elements reach `record_key` (+3 in
    // active_record/relation.rb), so the record is the list's nil arm.
    // MEASURED 1471 on merging main 2d9d16d0c (1465) with the uuid casts'
    // +6 (1470 less 1464), which add up.
    // MEASURED 1474 on the connection handler (1471):
    // `ConnectionHandler#clear_active_connections!` asks
    // `Db.connection_slot(true) == -2` and `Db.query_cache_enabled?`
    // (+3 in active_record/connection.rb), which read as untyped on this
    // RBS-less probe, as the other `Db` results do.
    // MEASURED 1482 on carrying `references` through `or!`, `and!` and
    // `merge!` (1473): each hands its untyped `other` to
    // `merge_reference_names!`, whose body reads that `other`, as the rest
    // of those methods already do (+9 in active_record/relation.rb).
    // `ActiveRecord::Migrator` (db:migrate / db:prepare over the adapter seam) adds 36 RBS-less vars,
    // measured on its own as 1471 -> 1507; on top of 1482 that is 1518.
    // MEASURED 1521 on `clear_attribute_changes` (1518): its untyped `names`
    // and each name's `to_s` (+3 in active_record/connection.rb) read as
    // untyped on this RBS-less probe; connection.rbs types them.
    // MEASURED 1523 on a coded where taking a record as its id (1521): the untyped value's `is_a?(Base)` and
    // `_primary_key_value` (+2 in active_record/relation.rb) read as untyped on this RBS-less probe.
    // MEASURED 1525 on `Model.find_each` / `Model.find_in_batches` delegating to the relation's (1523): their
    // `order` and `batch_size` passed on read as untyped on this RBS-less probe (+2 in active_record/connection.rb);
    // connection.rbs types them.
    // MEASURED 1528 on `<col>_will_change!` (1525): the ruby family's
    // `attribute_will_change!` reads its `name` parameter (+1), and
    // `changes_to_save` / `__track_saved_changes` pass the block's `key`
    // to the forced list's `include?` (+2), vars on this RBS-less probe;
    // with connection.rbs the RBS-paired gate stays fully typed.
    // MEASURED 1555 on `RawConnection#exec_params` (1528): the pg gem's
    // `$n` query binds each param and reads each row through `Db`'s
    // statement calls, whose results (the handle, the column count and
    // names, each cell) and the untyped `params` read as untyped on this
    // RBS-less probe (+16), the replay-cache guard around the call
    // reads `Db.query_cache_enabled?` and hands its arguments on (+6), and
    // the placeholder count it checks off PostgreSQL reads `sql` and
    // `params` (+5), all in active_record/connection.rb (#2168).
    // MEASURED 1562 on the placeholder scan skipping quoted text and
    // comments (1555): its helpers' `sql`, `start`, `quote` and `c`
    // parameters read as untyped on this RBS-less probe (+7, in
    // active_record/connection.rb); connection.rbs types them (#2443).
    // MEASURED 1566 on `<col>_previously_was` for a column the last save
    // did not change (1562): `_restore_after_rollback` reads its `kind`
    // parameter two more times (+2), and `attribute_previously_was`
    // indexes the replaced baseline with its `name` parameter, the read
    // and its argument (+2), vars on this RBS-less probe (all in
    // active_record/connection.rb); with connection.rbs the RBS-paired
    // gate stays fully typed.
    // MEASURED 1568 on `Relation#count_of` (1566): nothing in the runtime calls it, so its `column` parameter reads
    // as untyped on this RBS-less probe (+2, in active_record/relation.rb); relation.rbs types it.
    // MEASURED 1569 on `changed_attributes` (1568): the ruby family's walks
    // each pending pair and passes the block's `name` to the Hash write
    // (+1), a var on this RBS-less probe; connection.rbs types it.
    // MEASURED 1568 on a preload batch's own SELECT (1566): the batch marks
    // its rich-text conditions through `Relation.marked_literal`, which now
    // holds `Relation#bind_literal`'s body; the instance method hands its
    // untyped `val` on and the class method reads it (+2 in
    // active_record/relation.rb) on this RBS-less probe; relation.rbs
    // declares both for the RBS-paired gate.
    // MEASURED 1574 on #2630's follow-ups (1568): `count_of` tests its `column` for a Symbol or String, `more_than?`'s
    // window guard compares `n`, and `_as_json_only` / `attribute_names` read the declared attribute names beside the
    // columns through `_attribute_api_read`, parameters and block locals that read as untyped on this RBS-less probe
    // (+6, in active_record/relation.rb and connection.rb); the RBS-paired gate stays fully typed.
    // MEASURED 1575 on merging main e7be1d3481 (main's 1569, this branch's +6 above); the RBS-paired gate stays fully typed.
    // MEASURED 1577 on merging main e033b22905 (main's 1571, this branch's +6 above); the RBS-paired gate stays fully typed.
    // MEASURED 1584 on a rolled-back record's after_rollback (#2701, 1577): `_rolled_back(kind, run_callback, pass)`
    // reads its three unseeded parameters and `_rollback_enlisted` threads the callback's error through the entries
    // (+7); the RBS-paired gate stays fully typed.
    // MEASURED 1602 on running each record's after_rollback before any of its entries is restored (1584):
    // `_rollback_enlisted` groups the entries by record and `_kinds_of`, `_rolled_back(kinds, run_callback)` and
    // `_restore_kinds` read their unseeded parameters and block locals (+18, in active_record/connection.rb); the
    // RBS-paired gate stays fully typed.
    // MEASURED 1614 on keeping the rollback order of each record's first callback-bearing entry and recounting a
    // migration applied under the write lock (1602): `_rollback_enlisted`'s first pass over the untyped entries (+10,
    // active_record/connection.rb) and `migrate`'s `applied` from `run_migration` (+2, active_record/migrator.rb); the
    // RBS-paired gate stays fully typed.
    // MEASURED 1616 with the column dirty affixes beside them: `attribute_change` reads the pending pair's two halves
    // (+2); the RBS-paired gate stays fully typed.
    // MEASURED 1624 on `enum …, validate: true` (1616): `enum_str_kept` / `enum_str_kept_or_nil`, the writers that
    // keep an unknown value for the inclusion validation, read their unseeded `text`, `labels`, `values` and `attr`
    // as `enum_str` does (+8, in active_record/base.rb); base.rbs types them for the RBS-paired gate.
    // MEASURED 1631 on `update_all`'s Array form taking `Relation#substitute_binds` (named and Array binds, as
    // `where` does) in place of `Base.sanitize_sql_array` (1624): that was the only call seeding
    // `sanitize_sql_array` / `sanitize_sql`'s parameters, which now read as untyped on this RBS-less probe (+7, in
    // active_record/connection.rb); the RBS-paired gate stays fully typed.
    // MEASURED 1633 on `attributes=` beside `assign_attributes` (1631): each hands its unseeded `attributes` to the
    // shared `_assign_attributes_hash` (+2, in active_record/connection.rb); connection.rbs types them for the
    // RBS-paired gate.
    // MEASURED 1645 on a killed thread's transaction rolling back and destroy/touch enlisting ahead of their
    // after_* callback in a transaction ActiveRecord owns (1633): `transaction`'s ensure asks
    // `Db.thread_aborting?` (+1), and destroy and touch each read `Db._txn_depth > 0` into `owned` and test it
    // twice (+11), `Db` results that read as untyped on this RBS-less probe, as the others do (all in
    // active_record/connection.rb); the RBS-paired gate stays fully typed.
    // MEASURED 1647 on `sum(:col)` as Rails' SQL SUM (1645): `sum` and the new `sum_integer` share `sum_sql`, which
    // reads its unseeded `expr` three times where `sum` read it twice, and nothing in the runtime calls
    // `sum_integer` to seed its own (+2, in active_record/relation.rb); relation.rbs types them for the RBS-paired gate.
    // MEASURED 1648 with `Model.sum_integer`, the class-level delegate, which hands its unseeded `expr` on as `self.sum`
    // does (+1, in active_record/connection.rb); connection.rbs types it.
    // MEASURED 1654 on `validate: true` over an Integer mapping (1645): `enum_int_kept` reads its unseeded `text`, `labels`,
    // `values`, `texts` and `attr` as `enum_int` does (+9, in active_record/base.rb); base.rbs types them for the RBS-paired
    // gate.
    // MEASURED 1657 merging origin/main's sum_sql and sum_integer (+3) with the above.
    // MEASURED 1662 on `ActiveRecord::Result.inserting` (1657): the inlined `insert_all` hands each given row, an
    // attribute Hash of mixed values, to its block and keeps the Hash the block answers (+5, in
    // active_record/connection.rb).
    // MEASURED 1667 on `from` taking a relation and the subquery's name (1662): `from!` tests its unseeded `source`
    // for a Relation and reads its SQL and the name, and `Relation#from` and `Base.from` hand the name on (+5, in
    // active_record/relation.rb and connection.rb); the RBS types them for the RBS-paired gate.
    // MEASURED 1671 on `select` and `group` asking that source for its own columns (1667): each writes the unseeded
    // Symbol behind the table's name or behind none (+4, in active_record/relation.rb).
    // MEASURED 1681 on `merge!` carrying each condition's columns along (1671): it reads its unseeded `other` twice
    // more, for its columns and whether they are all known, and the clause list and the columns through locals (+10,
    // in active_record/relation.rb); relation.rbs types them for the RBS-paired gate.
    // MEASURED 1687 on `merge!` asking whether a clause has any columns (1681): one without makes the relation one
    // that `unscope(where:)` refuses (+6, there too).
    // MEASURED 1660 on a `default_scope` applied through its relation (1687): `apply_relation_scopes!` hands
    // `copy_query_state_to` a Relation, which types that method's parameter and `take_query_scalars`', and reads the
    // list of `Relation.unscoped_tables`, as `join_scope_sql` does `Relation.inline_sql`'s String, both unseeded here
    // (-39 together, in active_record/relation.rb); `merge_through_scope`, which keeps the columns of each clause,
    // reads both lists from its unseeded relation (+12, there too).
    // MEASURED 1697 on what was sent, cast by the column it goes to (1687): the bulk writes' `_written_text_sql` reads its
    // unseeded `column` and `text`, `where` asks `boolean_column?` with its unseeded `col`, and `column_predicate` hands
    // its value on to the model the condition is on (+10, in active_record/connection.rb and relation.rb);
    // connection.rbs and relation.rbs type them for the RBS-paired gate.
    // MEASURED 1670 merging the two above.
    // MEASURED 1673 on `joins_with_kind!` / `join_fragment_for` / `join_already_present?` consulting
    // `@model._join_tail(spec)` and deduplicating join kinds (+3, in active_record/relation.rb); relation.rbs and
    // base.rbs type them for the RBS-paired gate.
    // +15 for the grouped aggregates: `group_sum`, `group_sum_integer`, `group_count_of` and their shared SQL take a
    // column or an SQL string, which this probe reads without its RBS, as `sum`'s `expr` is read.
    // MEASURED 1688 merging the two above.
    // MEASURED 1690 with `increment!` and its kin (+2, in active_record/connection.rb): the attribute's name and the
    // amount are read here without their RBS.
    // +9 for appending `select(*specs)` / `append_select_specs!` (switching internal projection helpers to `reselect`
    // leaves `select` / `append_select_specs!` unseeded in active_record/relation.rb); relation.rbs types them.
    // +2 on `create_or_find_by` / `create_or_find_by!` yielding to an optional block
    // (`yield created` in `active_record/connection.rb`); connection.rbs types the block for the RBS-paired gate.
    // +21 on `merge!` carrying joins, groups, havings, CTEs, distinct, limit and offset (active_record/relation.rb): its `other` is unseeded here; relation.rbs types it.
    // +12 from `#2882` (`Relation#from` wildcard projection in `active_record/relation.rb`) combined with `#3040` (`merge!`) on `main` (measured 1734).
    // +3 on savepoint/outer transaction non-local exit handling in `active_record/connection.rb`:
    // +1 on savepoint release error re-raise (`rescue Exception => e ... raise e` in `ensure`) and
    // +2 on body-error guards so deferred touch flushes run inside a protected inner `ensure`
    // before outer savepoint release / `COMMIT` cleanup.
    // +3 with `restore_attributes` over a declared default (active_record/).
    // +1 on the list of an owner with no id (`_null_without` in active_record/relation.rb): its `key` is unseeded here;
    // relation.rbs types it.
    // +9 on validation context options (`save(validate:, context:)`, `save!(validate:, context:)`,
    // `valid?(context = nil)`, `invalid?(context = nil)`, `validate!(context = nil)`, `validation_context`)
    // in `active_record/connection.rb`; `connection.rbs` types them for the RBS-paired gate.
    // +8 with a record created through a has_many saved with its join's row (active_record/): `save_in_list` and the paths that create
    // hand it the record, the list's name and its owner, unseeded here; relation.rbs and connection.rbs type them.
    // +2 on `_restrict_dependent_destroy_error` (active_record/connection.rb): only generated models call it, so its `kind`
    // and `human_record` are unseeded here; connection.rbs types them for the RBS-paired gate.
    // +13 on `Relation#eager_rows` and the mark its rows carry (active_record/relation.rb, connection.rb): only a generated
    // `preload_associations` calls it, so the relation and the ids it is handed are unseeded here; relation.rbs types them.
    // +18 with `lookup_conditions`, `common_seeds` and `hold_in_list` (active_record/relation.rb): a condition's value, an
    // `or`'s other side and the loaded list are unseeded here; relation.rbs types them for the RBS-paired gate.
    // MEASURED 1819 on an enum's write cast by its input's own type (1791): `enum_stored_int` and `enum_cast_int` read their
    // unseeded `value`, `labels`, `values` and `attr` (active_record/relation.rb), and `update_columns` hands the column's
    // name and value to `_enum_where_value` (active_record/connection.rb); relation.rbs types them for the RBS-paired gate.
    // Measured 1821 with `_assign_unlisted_attribute` (active_record/connection.rb): only generated models call it, so its `name`
    // and `value` are unseeded here; connection.rbs types them for the RBS-paired gate.
    // Measured 1826 with `_merged_with_held` (active_record/relation.rb): only generated models call it, so the owner and the
    // records it holds are unseeded here; relation.rbs types them for the RBS-paired gate.
    // Measured 1834 with `sum_decimal` and `_decimal_value` (+8, active_record/): only a sum over a decimal column calls them, so
    // the column's name and the total are unseeded here; the RBS types them for the RBS-paired gate.
    // Measured 1857 with `average`, `rewhere` and `take_n` (active_record/relation.rb) and `toggle` (active_record/connection.rb):
    // no blog code calls them, so their parameters are unseeded here; the rbs files type them for the RBS-paired gate.
    // Measured 1895 with the bulk writes on a relation and `_cast_written` (active_record/relation.rb, connection.rb): the rows,
    // the options, the scope's values and the column's value are unseeded here; relation.rbs and connection.rbs type them for
    // the RBS-paired gate.
    // Measured 1898 with `_no_raw_params?` (active_record/connection.rb), +3: only a controller that hands on raw params calls it,
    // and the blog permits its own.
    // Measured 1903 with `_read_attribute` (active_record/connection.rb), +5: no blog code calls it, so its name is unseeded
    // here; connection.rbs types it for the RBS-paired gate.
    // Measured 1899 with `attribute_present?` (active_record/connection.rb), +1: no blog code calls it, so its `name` is unseeded
    // here; connection.rbs types it for the RBS-paired gate.
    // Measured 1905 with `UrlGenerationError.unmatched_constraints` (action_controller/parameter_missing.rb): only generated route
    // helpers call it, so its parameters are unseeded here; parameter_missing.rbs types them for the RBS-paired gate.
    // Measured 1921 with `in_order_of` and `find_by_sql` (active_record/relation.rb, connection.rb), +8 each: no blog code calls
    // them, so what they are given is unseeded here; the rbs files type it for the RBS-paired gate.
    // Measured 1926 with `_read_attribute` beside them.
    // Measured 1940 with `drop_conditions_replaced_by!` and `set_values` (active_record/relation.rb), +14: the blog merges no
    // relation and gives no Set, so both are unseeded here; relation.rbs types them for the RBS-paired gate.
    // Measured 1958 with `touch_written`'s columns (active_record/connection.rb), +18: the blog touches no named column, so
    // `names` is unseeded here; connection.rbs types it for the RBS-paired gate.
    // Measured 1961 with `increment!`'s `touch:` (active_record/connection.rb), +3: no blog code calls it, so the option is
    // unseeded here; connection.rbs types it for the RBS-paired gate.
    // Measured 1969 with the relation's key methods (`key_condition`, `where_keys`, `key_list_condition`, +8, relation.rb): a key
    // is the caller's, of the key column's class.
    // Measured 1975 with `sum_value` and `written_projection?` (active_record/relation.rb), +6: no blog code calls either, so what
    // they are given is unseeded here; relation.rbs types it for the RBS-paired gate.
    // Measured 1981 with `_in_integer_range` and the texts of a date (active_record/connection.rb, active_support_ext.rb), +6: the blog writes neither in bulk.
    // Measured 1985 with `_run_after_rollbacks_from` and the rollback `ensure` cleanup in `active_record/connection.rb` (+4):
    // the CRuby overlay overrides `_run_after_rollbacks_from` to fire `after_rollback` callbacks; `connection.rbs` types it for the RBS-paired gate.
    // Measured 1998 with `polymorphic_predicate` and `polymorphic_type_of` (active_record/relation.rb), +23: the blog has no
    // polymorphic association, so the condition is unseeded here; relation.rbs types it for the RBS-paired gate.
    // Together: 2004.
    // Measured 2057 with the condition's `records`, its two columns and what a build takes of them (active_record/relation.rb), +53: the blog
    // has no polymorphic association, so each is unseeded here; relation.rbs types them for the RBS-paired gate.
    // Together, and 2063 with a condition over several types kept as one predicate.
    // Measured 2065 with a job's own payload handed to `JobRegistry.perform` (job_registry.rb), +1, and `_within_bytes` (connection.rb), +1:
    // what a save checks is the column's own value.
    // Measured 1984 with `_cast_dirty_pairs` and `changes` (active_record/connection.rb), +9: the blog reads no pending pair, so
    // the pairs are unseeded here; connection.rbs types them for the RBS-paired gate.
    // Together: 1990.
    // Together: 1994.
    // Together: 2072.
    // Together: 2074.
    const CEILING: usize = 2074;
    assert!(
        existing_untyped <= CEILING && like_untyped <= LIKE_CEILING,
        "{} untyped sub-expressions on spinel-blog runtime — exceeds ledger: \
         existing={existing_untyped}/{CEILING}, sanitize_sql_like={like_untyped}/{LIKE_CEILING}.\n\
         First 20:\n  {}",
        all_untyped.len(),
        all_untyped.iter().take(20).cloned().collect::<Vec<_>>().join("\n  ")
    );
}
