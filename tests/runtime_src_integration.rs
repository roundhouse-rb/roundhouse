//! Integration-level invariant: the functions the emitter produces
//! from runtime/ruby/*.rb + *.rbs MUST appear verbatim in the
//! corresponding per-target runtime files.
//!
//! This is what makes the Ruby source the source of truth. Hand-edits
//! to the target runtime files without updating the Ruby/RBS source
//! will fail this test — the way `pluralize` changes is by editing
//! runtime/ruby/inflector.rb and re-running CI, not by touching
//! runtime/python/view_helpers.py directly.
//!
//! For now only Python is covered. TypeScript / Crystal / Go / Rust /
//! Elixir join as their emit_method gains the single standalone-fn
//! entry point. Each addition is ~5 lines in this file.

#[path = "support/scratch.rs"]
mod scratch;
use std::fs;
use std::path::Path;
use std::process::Command;

use roundhouse::analyze::ClassInfo;
use roundhouse::dialect::MethodDef;
use roundhouse::expr::{Expr, ExprNode, InterpPart};
use roundhouse::ident::ClassId;
use roundhouse::rbs::{parse_app_includes, parse_app_signatures};
use roundhouse::runtime_src::{parse_methods_with_rbs, parse_methods_with_rbs_in_ctx};
use roundhouse::ty::Ty;

fn load_typed(name: &str) -> Vec<MethodDef> {
    let ruby = fs::read_to_string(Path::new("runtime/ruby").join(format!("{name}.rb")))
        .expect("runtime/ruby/<name>.rb exists");
    let rbs = fs::read_to_string(Path::new("runtime/ruby").join(format!("{name}.rbs")))
        .expect("runtime/ruby/<name>.rbs exists");
    parse_methods_with_rbs(&ruby, &rbs).expect("Ruby+RBS parses and types cleanly")
}

fn pluralize_method() -> MethodDef {
    let methods = load_typed("inflector");
    methods
        .into_iter()
        .find(|m| m.name.as_str() == "pluralize")
        .expect("inflector.rb defines pluralize")
}

fn assert_emitted_lives_in(emitted: &str, file_path: &str) {
    let file = fs::read_to_string(file_path).unwrap_or_else(|_| panic!("{file_path} exists"));
    // Target runtime files typically nest the function inside a
    // module, so compare line-by-line modulo leading whitespace: the
    // emitter output must appear as a consecutive run of file lines
    // with only their indentation removed.
    let emitted_lines: Vec<&str> = emitted.lines().map(str::trim_start).collect();
    let file_lines: Vec<&str> = file.lines().map(str::trim_start).collect();
    let found = file_lines
        .windows(emitted_lines.len())
        .any(|w| w == emitted_lines.as_slice());
    assert!(
        found,
        "{file_path} does not contain the emitted function.\n\
         Expected (from runtime/ruby/inflector.rb + .rbs, compared modulo indent):\n\
         ----\n{emitted}----\n\
         If the emitter is now the source of truth, the runtime file must be \
         updated to match; if instead the runtime file was edited deliberately, \
         the Ruby/RBS source needs the same edit."
    );
}

#[test]
fn inflector_pluralize_lives_in_runtime_python() {
    // The CtrlWalker/per-artifact retirement (2026-08-19) deleted
    // hand-written runtime/python/view_helpers.py — the overlay
    // transpiles `runtime/ruby/action_view/view_helpers.rb` into
    // `app/v2/view_helpers.py` instead, so there's no hand-written
    // destination to validate against (mirrors the elixir/go
    // retirements below). The emit itself stays pinned: the emitted
    // function must remain well-formed.
    let emitted = roundhouse::emit::python::emit_method(&pluralize_method());
    assert!(
        emitted.contains("def pluralize(count: int, word: str) -> str:"),
        "got:\n{emitted}"
    );
}

#[test]
fn inflector_pluralize_lives_in_runtime_rust() {
    let emitted = roundhouse::emit::rust::emit_method(&pluralize_method());
    assert_emitted_lives_in(&emitted, "runtime/rust/view_helpers.rs");
}

#[test]
fn a_regexp_is_the_regex_crates_type_in_rust() {
    let ruby = "module Probe\n  def self.pattern\n    /\\A\\w+\\z/\n  end\n\n  def self.same(re)\n    re\n  end\nend\n";
    let rbs = "module Probe\n  def self.pattern: () -> Regexp\n  def self.same: (Regexp re) -> Regexp\nend\n";
    let methods = parse_methods_with_rbs(ruby, rbs).expect("parse");
    let emitted: Vec<String> = methods.iter().map(roundhouse::emit::rust::emit_method).collect();
    assert!(emitted[0].starts_with("pub fn pattern() -> regex::Regex {"), "{}", emitted[0]);
    assert!(emitted[0].contains(r#"Regex::new("\\A\\w+\\z")"#), "{}", emitted[0]);
    assert!(emitted[1].starts_with("pub fn same(re: &regex::Regex) -> regex::Regex"), "{}", emitted[1]);
}

#[test]
fn active_support_squish_bang_emits_for_rust() {
    let methods = load_typed("active_support_ext");
    let method = methods
        .into_iter()
        .find(|m| m.name.as_str() == "squish!")
        .expect("active_support_ext.rb defines squish!");
    let emitted = roundhouse::emit::rust::emit_method(&method);
    assert!(
        emitted.starts_with("pub fn squish_bang(text: &mut String) -> &mut String"),
        "ActiveSupport.squish! must emit a mutating Rust function:\n{emitted}"
    );

    let scratch = scratch::dir("roundhouse-runtime-rust-squish-bang");
    let source = format!(
        r#"{emitted}
#[test]
fn squish_bang_mutates_and_returns_the_receiver() {{
    let mut value = "  foo\tbar \n baz  ".to_string();
    let receiver = &value as *const String;
    let result = squish_bang(&mut value);
    assert_eq!(result, "foo bar baz");
    assert_eq!(result as *const String, receiver);
    assert_eq!(value, "foo bar baz");
}}

#[test]
fn squish_bang_handles_unicode_and_noop_values() {{
    let mut unicode = "\u{{00a0}}foo\u{{2003}}bar\u{{2028}}".to_string();
    let receiver = &unicode as *const String;
    let result = squish_bang(&mut unicode);
    assert_eq!(result, "foo bar");
    assert_eq!(result as *const String, receiver);
    assert_eq!(unicode, "foo bar");
    let mut unchanged = "already squished".to_string();
    let receiver = &unchanged as *const String;
    let result = squish_bang(&mut unchanged);
    assert_eq!(result, "already squished");
    assert_eq!(result as *const String, receiver);
    assert_eq!(unchanged, "already squished");
}}

#[test]
fn squish_bang_strips_rails_nul_boundaries() {{
    let mut trailing_nul = "foo\0".to_string();
    let receiver = &trailing_nul as *const String;
    let result = squish_bang(&mut trailing_nul);
    assert_eq!(result, "foo");
    assert_eq!(result as *const String, receiver);
    assert_eq!(trailing_nul, "foo");

    let mut space_then_nul = "foo \0".to_string();
    let receiver = &space_then_nul as *const String;
    let result = squish_bang(&mut space_then_nul);
    assert_eq!(result, "foo");
    assert_eq!(result as *const String, receiver);
    assert_eq!(space_then_nul, "foo");
}}
"#
    );
    let source_path = scratch.join("squish_bang.rs");
    let binary_path = scratch.join("squish_bang");
    fs::write(&source_path, source).expect("write emitted Rust test");
    let compile = Command::new("rustc")
        .args(["--test"])
        .arg(&source_path)
        .arg("-o")
        .arg(&binary_path)
        .output()
        .expect("compile emitted Rust test");
    assert!(
        compile.status.success(),
        "emitted ActiveSupport.squish! did not compile:\n{}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let run = Command::new(&binary_path)
        .output()
        .expect("run emitted Rust test");
    assert!(
        run.status.success(),
        "emitted ActiveSupport.squish! behavior failed:\n{}",
        String::from_utf8_lossy(&run.stdout)
    );
}

// Phase D3 (2026-06-05) retired runtime/elixir/view_helpers.ex — the v2
// path transpiles `runtime/ruby/action_view/view_helpers.rb` into the emit
// output instead of hand-writing the Elixir file, so there's no
// hand-written destination to validate against (mirrors the go retirement
// below). `emit::elixir::emit_method` was removed with the v1 app shell.

// Phase 6 step 3 (2026-05-24) retired runtime/go/view_helpers.go —
// the v2 path transpiles `runtime/ruby/action_view/view_helpers.rb`
// into the emit output instead of hand-writing the Go file. The
// runtime-extraction `emit::go::emit_method` helper itself stays
// (used elsewhere), but no longer has a hand-written destination
// file to validate against.

// ── full-typing invariant ───────────────────────────────────────────

/// Enumerate every `*.rb` under runtime/ruby/, recursively, and return
/// its stem path relative to runtime/ruby/ (without extension). Sweeps
/// both top-level files (inflector, active_record) and framework
/// library code (active_record/base, active_record/validations, etc.).
///
/// Excludes `runtime/ruby/test/` (CRuby test scaffolding, not framework
/// runtime code) and any dot-directories.
fn runtime_ruby_stems() -> Vec<String> {
    let root = Path::new("runtime/ruby");
    let mut out: Vec<String> = Vec::new();
    walk_ruby_files(root, root, &mut out);
    out.sort();
    out
}

fn walk_ruby_files(root: &Path, dir: &Path, out: &mut Vec<String>) {
    for entry in fs::read_dir(dir).unwrap_or_else(|_| panic!("read_dir {dir:?}")) {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if path.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with('.') || name == "test" {
                continue;
            }
            walk_ruby_files(root, &path, out);
        } else if path.extension().and_then(|s| s.to_str()) == Some("rb") {
            let rel = path.strip_prefix(root).expect("path under root");
            let rel_stem = rel.with_extension("");
            if let Some(s) = rel_stem.to_str() {
                out.push(s.to_string());
            }
        }
    }
}

/// Walk the typed IR and count every sub-expression whose type is
/// `Ty::Untyped` (RBS-declared gradual escape). Bar B tracker —
/// these nodes pass the strict Bar A test but block strict-target
/// emission (Rust). Non-recursive in itself; calls
/// `count_gradual_recurse` to descend.
fn count_gradual(e: &Expr) -> usize {
    let mut total = 0usize;
    count_gradual_recurse(e, &mut total);
    total
}

fn count_gradual_recurse(e: &Expr, total: &mut usize) {
    if matches!(&e.ty, Some(Ty::Untyped)) {
        *total += 1;
    }
    use ExprNode as N;
    match &*e.node {
        N::Lit { .. }
        | N::Var { .. }
        | N::Ivar { .. }
        | N::Const { .. }
        | N::Retry
        | N::Redo
        | N::ForwardArgs
        | N::ForwardKeywords
        | N::Defined { .. }
        | N::SelfRef => {}
        N::ForwardKeywordsWithPairs { entries } => {
            for (key, value) in entries {
                count_gradual_recurse(key, total);
                count_gradual_recurse(value, total);
            }
        }
        N::If { cond, then_branch, else_branch } => {
            count_gradual_recurse(cond, total);
            count_gradual_recurse(then_branch, total);
            count_gradual_recurse(else_branch, total);
        }
        N::Send { recv, args, block, .. } => {
            if let Some(r) = recv { count_gradual_recurse(r, total); }
            for a in args { count_gradual_recurse(a, total); }
            if let Some(b) = block { count_gradual_recurse(b, total); }
        }
        N::StringInterp { parts } => {
            for p in parts {
                if let InterpPart::Expr { expr } = p { count_gradual_recurse(expr, total); }
            }
        }
        N::Seq { exprs } | N::Array { elements: exprs, .. } => {
            for x in exprs { count_gradual_recurse(x, total); }
        }
        N::BoolOp { left, right, .. } => {
            count_gradual_recurse(left, total);
            count_gradual_recurse(right, total);
        }
        N::RescueModifier { expr, fallback } => {
            count_gradual_recurse(expr, total);
            count_gradual_recurse(fallback, total);
        }
        N::Let { value, body, .. } => {
            count_gradual_recurse(value, total);
            count_gradual_recurse(body, total);
        }
        N::Lambda { body, .. } => count_gradual_recurse(body, total),
        N::MethodRef { recv, .. } => {
            if let Some(r) = recv {
                count_gradual_recurse(r, total);
            }
        }
        N::Apply { fun, args, block } => {
            count_gradual_recurse(fun, total);
            for a in args { count_gradual_recurse(a, total); }
            if let Some(b) = block { count_gradual_recurse(b, total); }
        }
        N::Hash { entries, .. } => {
            for (k, v) in entries {
                count_gradual_recurse(k, total);
                count_gradual_recurse(v, total);
            }
        }
        N::Case { scrutinee, arms } => {
            count_gradual_recurse(scrutinee, total);
            for arm in arms {
                if let Some(g) = &arm.guard { count_gradual_recurse(g, total); }
                count_gradual_recurse(&arm.body, total);
            }
        }
        N::CaseMatch { scrutinee, arms, else_body } => {
            count_gradual_recurse(scrutinee, total);
            for arm in arms {
                arm.pattern.for_each_expr(&mut |e| count_gradual_recurse(e, total));
                if let Some((_, g)) = &arm.guard { count_gradual_recurse(g, total); }
                count_gradual_recurse(&arm.body, total);
            }
            if let Some(e) = else_body { count_gradual_recurse(e, total); }
        }
        N::MatchPredicate { value, pattern } | N::MatchRequired { value, pattern } => {
            count_gradual_recurse(value, total);
            pattern.for_each_expr(&mut |e| count_gradual_recurse(e, total));
        }
        N::Assign { value, .. } | N::OpAssign { value, .. } => count_gradual_recurse(value, total),
        N::Yield { args } => for a in args { count_gradual_recurse(a, total); },
        N::Raise { value } | N::Return { value } => count_gradual_recurse(value, total),
        N::Super { args, block } => {
            if let Some(args) = args {
                for a in args { count_gradual_recurse(a, total); }
            }
            if let Some(b) = block { count_gradual_recurse(b, total); }
        }
        N::BeginRescue { body, rescues, else_branch, ensure, .. } => {
            count_gradual_recurse(body, total);
            for r in rescues {
                for c in &r.classes { count_gradual_recurse(c, total); }
                count_gradual_recurse(&r.body, total);
            }
            if let Some(eb) = else_branch { count_gradual_recurse(eb, total); }
            if let Some(en) = ensure { count_gradual_recurse(en, total); }
        }
        N::Next { value } | N::Break { value } => {
            if let Some(v) = value { count_gradual_recurse(v, total); }
        }
        N::Splat { value } | N::KeywordSplat { value } => count_gradual_recurse(value, total),
        N::MultiAssign { value, .. } => count_gradual_recurse(value, total),
        N::While { cond, body, .. } => {
            count_gradual_recurse(cond, total);
            count_gradual_recurse(body, total);
        }
        N::Range { begin, end, .. } => {
            if let Some(b) = begin { count_gradual_recurse(b, total); }
            if let Some(eb) = end { count_gradual_recurse(eb, total); }
        }
        N::Cast { value, .. } => count_gradual_recurse(value, total),
    }
}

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

/// Every method body across every `runtime/ruby/*.rb` must be fully
/// typed — no None, no `Ty::Var` sentinels. `Ty::Untyped`
/// (RBS-declared gradual escape) is *allowed*: this is Bar A
/// (gradual-typed cleanly), separate from Bar B (concretely typed,
/// required for Rust emission). Mirrors the Rails-side promise
/// enforced by `tests/real_blog.rs::type_analysis_coverage`. New
/// runtime files are picked up automatically.
///
/// **Active** as of 2026-04-28: residual driven from 104 → 0
/// across one session via the three-path approach (path 1: analyzer
/// extensions for block_params_for/Lambda/Next/Yield/Super/Range,
/// stdlib coverage, Hash/Array narrowing→Untyped, constant tracking;
/// path 2: 9 RBS sidecars + splat fix + abstract pragma; path 3:
/// validates_*_of rewrite from block-yield to positional value).
/// Holds the typed-runtime promise: every framework Ruby method
/// body types end-to-end with no Var residual.
///
/// `Ty::Untyped` (RBS-declared gradual escape) is allowed and
/// counts as fully-typed (Bar A semantics). Bar B (zero
/// `Untyped`) is a separate, stricter goal tracked by the
/// `inference_on_spinel_blog_runtime_with_rbs::untyped_subexpressions_with_rbs_baseline`
/// probe and the GradualUntyped diagnostic pipeline.
#[test]
fn every_runtime_method_body_is_fully_typed() {
    let stems = runtime_ruby_stems();
    assert!(!stems.is_empty(), "runtime/ruby/ should have at least one .rb file");

    // Phase 1: unified class registry from all .rbs files so
    // cross-class method dispatch resolves during body-typing (e.g.,
    // RecordInvalid#initialize calls `record.errors.join(...)`, which
    // requires Base#errors to be known).
    let mut class_registry: roundhouse::det::HashMap<ClassId, ClassInfo> =
        roundhouse::det::HashMap::default();
    // The Db primitive shim's contract — connection.rb calls
    // `Db.prepare`/`step?`/`column_*` directly (same pre-seed the
    // production pipelines get via `seed_well_known_classes` /
    // `insert_framework_stubs`).
    roundhouse::lower::view_to_library::insert_db_stub(&mut class_registry);
    // …and the stdlib surface, which the app path gets from
    // `Analyzer::new` and this registry did not. The runtime files are
    // re-analyzed by that path once they land in an emitted tree, so a
    // registry poorer than it is what makes this gate report a gap the
    // real pipeline does not have: `rescue => e; e.message` types here
    // as unknown and there as String. Entries are `or_insert`, so an
    // `.rbs` in runtime/ruby always wins over a stdlib default.
    roundhouse::analyze::register_stdlib_classes(&mut class_registry);
    // Per-class include lists, accumulated across all .rbs files.
    // Key: short class id (last segment); Value: list of short module
    // ids the class includes.
    let mut includes_by_class: roundhouse::det::HashMap<ClassId, Vec<ClassId>> =
        roundhouse::det::HashMap::default();
    let mut missing_rbs: Vec<String> = Vec::new();

    let short_id = |class_id: &ClassId| {
        let last = class_id
            .0
            .as_str()
            .rsplit("::")
            .next()
            .unwrap_or(class_id.0.as_str())
            .to_string();
        ClassId(roundhouse::ident::Symbol::new(&last))
    };

    for stem in &stems {
        let rbs_path = Path::new("runtime/ruby").join(format!("{stem}.rbs"));
        if !rbs_path.exists() {
            missing_rbs.push(stem.clone());
            continue;
        }
        let rbs = fs::read_to_string(&rbs_path)
            .unwrap_or_else(|_| panic!("read {rbs_path:?}"));
        let per_file = match parse_app_signatures(&rbs) {
            Ok(m) => m,
            Err(_) => continue, // surfaces in phase 2
        };
        for (class_id, methods) in per_file {
            // parse_app_signatures returns fully-qualified names
            // (`ActiveRecord::Broadcasts`); the body-typer's Const arm
            // also builds `Ty::Class { id }` with the full path. Key
            // the registry on the full path so lookups match. Also
            // alias under the last segment so source-level bare
            // refs (`Article.find(...)`) resolve through the same
            // entry — the Const arm produces a single-segment Ty
            // for those.
            let short = short_id(&class_id);
            let methods_vec: Vec<(roundhouse::ident::Symbol, Ty)> = methods
                .into_iter()
                .map(|(name, ty)| {
                    // A block-yielding method keeps its whole `Fn`, as
                    // `runtime_src`'s typing registry does: the block
                    // contract is what binds the block's parameters
                    // (`each_row`'s `row`). Dispatch answers the `Fn`'s
                    // return either way.
                    let ret_ty = match ty {
                        Ty::Fn(fn_ty) if fn_ty.block.is_some() => Ty::Fn(fn_ty),
                        Ty::Fn(fn_ty) => std::sync::Arc::unwrap_or_clone(fn_ty.ret),
                        other => other,
                    };
                    (name, ret_ty)
                })
                .collect();
            for (name, ret_ty) in &methods_vec {
                class_registry
                    .entry(class_id.clone())
                    .or_default()
                    .instance_methods
                    .insert(name.clone(), ret_ty.clone());
                if short != class_id {
                    class_registry
                        .entry(short.clone())
                        .or_default()
                        .instance_methods
                        .insert(name.clone(), ret_ty.clone());
                }
            }
        }

        // Capture the include relationships so we can flatten
        // included-module methods into the including class. Body
        // dispatch resolves via per-class instance_methods only;
        // without the merge, `record.errors` (record: Base) wouldn't
        // find `errors` declared on Validations.
        if let Ok(includes) = parse_app_includes(&rbs) {
            for (class_id, included) in includes {
                let short = short_id(&class_id);
                let included_short: Vec<ClassId> = included.iter().map(short_id).collect();
                includes_by_class
                    .entry(short)
                    .or_default()
                    .extend(included_short);
            }
        }
    }

    // Phase 1.5: flatten includes. For each class C with `include M`,
    // copy M's instance_methods into C (existing entries on C win;
    // include only fills gaps). One pass is sufficient for the
    // current corpus (no transitive include chains); a fixed-point
    // loop becomes warranted only if a future RBS chain demands it.
    for (class_id, includes) in &includes_by_class {
        for included in includes {
            // Clone just the instance_methods map (ClassInfo as a
            // whole isn't Clone, and we only need the methods here).
            let included_methods: Vec<(roundhouse::ident::Symbol, Ty)> =
                match class_registry.get(included) {
                    Some(info) => info
                        .instance_methods
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                    None => continue,
                };
            let entry = class_registry.entry(class_id.clone()).or_default();
            for (name, ty) in included_methods {
                entry.instance_methods.entry(name).or_insert(ty);
            }
        }
    }

    // Phase 1.6: re-mirror methods between fully-qualified entries
    // and their last-segment aliases. The include-flattening pass
    // above keys on `short_id` (parse_app_includes returns the
    // including class as fully-qualified but the included module
    // as bare), so the merged-in methods only land on the short
    // alias. Body-typer dispatches via full-path `Ty::Class { id }`
    // (the Const arm builds the joined path), so without this
    // re-mirror, the included methods are invisible at the actual
    // dispatch site.
    let class_keys: Vec<ClassId> = class_registry.keys().cloned().collect();
    for key in &class_keys {
        let raw = key.0.as_str();
        let last = raw.rsplit("::").next().unwrap_or(raw);
        if last == raw {
            continue;
        }
        let short = ClassId(roundhouse::ident::Symbol::new(last));
        let short_methods: Vec<(roundhouse::ident::Symbol, Ty)> =
            match class_registry.get(&short) {
                Some(info) => info
                    .instance_methods
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
                None => continue,
            };
        let entry = class_registry.entry(key.clone()).or_default();
        for (name, ty) in short_methods {
            entry.instance_methods.entry(name).or_insert(ty);
        }
    }

    // Phase 2: per-file type-checking of method bodies against the
    // shared registry. Accumulate all errors so a failing run
    // enumerates every gap in one pass.
    let mut parse_or_type_errors: Vec<String> = Vec::new();
    let mut all_untyped: Vec<String> = Vec::new();

    for stem in &stems {
        let ruby_path = Path::new("runtime/ruby").join(format!("{stem}.rb"));
        let rbs_path = Path::new("runtime/ruby").join(format!("{stem}.rbs"));

        let ruby = fs::read_to_string(&ruby_path)
            .unwrap_or_else(|_| panic!("read {ruby_path:?}"));

        if !rbs_path.exists() {
            continue;
        }

        let rbs = fs::read_to_string(&rbs_path)
            .unwrap_or_else(|_| panic!("read {rbs_path:?}"));

        let methods = match parse_methods_with_rbs_in_ctx(&ruby, &rbs, &class_registry) {
            Ok(m) => m,
            Err(e) => {
                parse_or_type_errors.push(format!("{stem}: {e}"));
                continue;
            }
        };

        for m in &methods {
            let path = format!("{stem}.rb::{}", m.name);
            collect_untyped(&m.body, &path, &mut all_untyped);
        }
    }

    let _ = parse_methods_with_rbs; // preserve re-export

    let mut report: Vec<String> = Vec::new();
    if !missing_rbs.is_empty() {
        report.push(format!(
            "{} .rb file(s) without a paired .rbs:\n  {}",
            missing_rbs.len(),
            missing_rbs.join("\n  ")
        ));
    }
    if !parse_or_type_errors.is_empty() {
        report.push(format!(
            "{} parse/type error(s):\n  {}",
            parse_or_type_errors.len(),
            parse_or_type_errors.join("\n  ")
        ));
    }
    if !all_untyped.is_empty() {
        report.push(format!(
            "{} untyped sub-expression(s):\n  {}",
            all_untyped.len(),
            all_untyped.join("\n  ")
        ));
    }

    assert!(report.is_empty(), "{}", report.join("\n\n"));
}

/// **Bar B tracker** — counts `Ty::Untyped` sub-expressions across
/// the framework runtime corpus. These pass the strict Bar A test
/// (`every_runtime_method_body_is_fully_typed`) but represent
/// RBS-declared gradual escapes that block strict-target emission
/// (Rust). The CEILING is a soft tracker; assertion fires only if
/// the count *exceeds* it (so closures lower the ceiling, never
/// raise it without a code change).
///
/// The gap between Bar A (zero Var, currently passing) and Bar B
/// (zero Untyped, currently CEILING) is the work remaining for
/// Rust-emit-readiness: each Untyped site is either Pattern A
/// (per-model specialization), Pattern B (interface declaration),
/// Pattern C (narrowing inference), or Pattern D (block generics) —
/// per `project_ty_untyped_target_dependent`.
#[test]
fn every_runtime_method_body_concretely_typed() {
    let stems = runtime_ruby_stems();
    let mut class_registry: roundhouse::det::HashMap<ClassId, ClassInfo> =
        roundhouse::det::HashMap::default();
    let mut includes_by_class: roundhouse::det::HashMap<ClassId, Vec<ClassId>> =
        roundhouse::det::HashMap::default();

    let short_id = |class_id: &ClassId| {
        let last = class_id
            .0
            .as_str()
            .rsplit("::")
            .next()
            .unwrap_or(class_id.0.as_str())
            .to_string();
        ClassId(roundhouse::ident::Symbol::new(&last))
    };

    for stem in &stems {
        let rbs_path = Path::new("runtime/ruby").join(format!("{stem}.rbs"));
        if !rbs_path.exists() { continue; }
        let rbs = fs::read_to_string(&rbs_path).unwrap();
        let Ok(per_file) = parse_app_signatures(&rbs) else { continue };
        for (class_id, methods) in per_file {
            let entry = class_registry.entry(short_id(&class_id)).or_default();
            for (name, ty) in methods {
                let ret_ty = match ty {
                    Ty::Fn(fn_ty) => std::sync::Arc::unwrap_or_clone(fn_ty.ret),
                    other => other,
                };
                entry.instance_methods.insert(name, ret_ty);
            }
        }
        if let Ok(includes) = parse_app_includes(&rbs) {
            for (class_id, included) in includes {
                let short = short_id(&class_id);
                let included_short: Vec<ClassId> = included.iter().map(short_id).collect();
                includes_by_class.entry(short).or_default().extend(included_short);
            }
        }
    }
    for (class_id, includes) in &includes_by_class {
        for included in includes {
            let included_methods: Vec<(roundhouse::ident::Symbol, Ty)> =
                match class_registry.get(included) {
                    Some(info) => info
                        .instance_methods
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                    None => continue,
                };
            let entry = class_registry.entry(class_id.clone()).or_default();
            for (name, ty) in included_methods {
                entry.instance_methods.entry(name).or_insert(ty);
            }
        }
    }

    let mut total_gradual: usize = 0;
    let mut by_file: roundhouse::det::HashMap<String, usize> =
        roundhouse::det::HashMap::default();
    for stem in &stems {
        let ruby_path = Path::new("runtime/ruby").join(format!("{stem}.rb"));
        let rbs_path = Path::new("runtime/ruby").join(format!("{stem}.rbs"));
        if !rbs_path.exists() { continue; }
        let ruby = fs::read_to_string(&ruby_path).unwrap();
        let rbs = fs::read_to_string(&rbs_path).unwrap();
        let Ok(methods) = parse_methods_with_rbs_in_ctx(&ruby, &rbs, &class_registry)
            else { continue };
        for m in &methods {
            let n = count_gradual(&m.body);
            if n > 0 {
                *by_file.entry(stem.clone()).or_insert(0) += n;
                total_gradual += n;
            }
        }
    }

    eprintln!(
        "framework runtime Bar B residual (Ty::Untyped sites): {total_gradual} \
         across {} files",
        by_file.len(),
    );
    let mut breakdown: Vec<(String, usize)> = by_file.into_iter().collect();
    breakdown.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    for (stem, count) in &breakdown {
        eprintln!("  {stem}.rb: {count}");
    }

    // Soft Bar B ratchet: fails when residual rises. Tighten after a
    // measured drop; never raise without a ledgered feature. Residual
    // still dominated by polymorphic SQL / helper-opt hashes;
    // `Relation[T]` is the longer-term fix. Merged main's 299; measure
    // after the security helpers before changing this number.
    // `ActionController::RoutingError#initialize` adds 2: its
    // `super(message)` is gradual, as in `ParameterMissing`.
    // `Timeout.timeout` (Spinel port for Campfire tip) adds 3: Pattern D
    // block/return gradual after `sec: Integer | Float` — polymorphic yield.
    // `AttachedMany#attachments` stays typed via raw SQL + ManyAttachment
    // (not Relation over the synthesized Attachment MODEL).
    // `ActiveRecord::Base#with_lock` (#644) adds 1: its block's return
    // value is gradual, same `untyped` escape as `self.transaction`'s
    // block value (`lock!` itself stays concretely typed — it's a
    // plain `reload`).
    // `with_lock`'s Rails 8.1 options split (#671) adds 5: the trailing
    // transaction-options Hash this runtime doesn't carry
    // `extract_options!` for is read by hand (`transaction_opts[:iso
    // lation]`, `[:requires_new]`, `.key?(:joinable) ? [:joinable] :
    // true`), and each `Hash[Symbol, untyped]` value read is gradual —
    // same shape `connection.rb`'s other `opts`-style Hash call sites
    // already carry.
    // `ActiveRecord::RecordNotFound#initialize` (model/primary_key/id)
    // adds 1, MEASURED on the runtime after #671: the `@id = id` store
    // of the id Rails passes through, whose RBS type is the flat
    // `String | Integer | Float | Array | nil` union (Float added after
    // #689 review; MEASURED, no change).
    // Campfire's repin past 2393f01 adds 5, MEASURED, each from a value
    // Rails itself leaves dynamic: `Connection#select_value` (one SQL cell, as
    // `select_rows`' rows are), `Base.uncached`'s block value (the
    // `Timeout.timeout` shape), and `Relation#to_h`'s yielded pairs.
    // `ActiveStorage::AttachedMany#each` (Rails' `delegate_missing_to
    // :attachments`, for campfire's `body.embeds.each`) adds 1,
    // MEASURED: the value of its `yield`, the same block-return escape
    // `Relation#each` carries.
    // `in_batches` adds 2, MEASURED: the `yield self` in
    // `Relation#in_batches` and in the class-side fallback in
    // connection.rb, whose value is the block's — gradual, as
    // `find_in_batches`' `yield records` already is.
    // `Relation#minimum` / `#maximum` add 2, MEASURED: the two indexed
    // reads of the SQL aggregate's column-dependent scalar. The adapter
    // contract intentionally keeps raw SQL result values `untyped`;
    // coercing them would break Rails' column-dependent return type.
    // MEASURED 2026-10-09 (against origin/main a28539b6): `haml_class`
    // (the HAML shortcut-class + hash `class:` merge) adds 2 on top of
    // the above — its `value` param is `untyped` (a scalar the HAML
    // compiler could not narrow further: String, Symbol, nil, or a
    // conditional/ternary result), and the body reads it twice
    // (`value.nil?`, `value.to_s`).
    // Rebased onto main after `in_batches`: MEASURED 317 with haml_class, under main's 318.
    // `self.transaction`'s `ensure`-based depth/commit restore on a
    // non-local exit (spinel-txn-pin #693, CodeRabbit): the nested
    // branch's `ensure` (a second `Db._txn_depth = depth`, alongside the
    // `rescue`'s own copy, now folded into the `begin`'s value position)
    // adds 1; the outer branch's `ensure` adds 3 — its `if rolled_back
    // then nil else … end` has to unify `nil` against `Db.exec("COMMIT")`'s
    // declared `void` return, the same kind of escape this file's other
    // `opts`-style branches already carry. Rebased onto main's
    // `in_batches` (#713): re-measured fresh on this tree rather than
    // summed from either side's base, since unrelated main changes
    // shift base.rb/connection.rb's own counts independently
    // (spinel-txn-pin #693) — 321, MEASURED after rebasing past #705/#709.
    // `Relation#minimum` / `#maximum` add 2, MEASURED: the two indexed
    // reads of the SQL aggregate's column-dependent scalar. The adapter
    // contract intentionally keeps raw SQL result values `untyped`;
    // coercing them would break Rails' column-dependent return type. The
    // merged tree measures 323 after the transaction-runtime change above.
    // Schema-driven extrema deserialization adds 9 measured gradual sites
    // in Relation: aggregate values and group keys cross the raw SQL boundary
    // as column-dependent Boolean/Date/Time values. The concrete method-body
    // gate still requires every call and body to resolve.
    // Decimal extrema normalization adds 2 measured gradual sites: the raw
    // adapter value is column-dependent, and its `to_f` conversion is the
    // schema-selected Ruby boundary that matches the model's Float contract.
    // The emitted regression covers scalar and grouped decimal extrema.
    // Canonical main 99dd482b measures 374 sites. The ActionText fragment
    // mutation runtime adds 47 measured sites on that baseline (45 range/edit
    // and 2 pending-index writes); the merged tree measures 421. Bar A still
    // requires zero untyped method bodies.
    // Rails' raised exception classes add 5 MEASURED sites (errors.rb 7 -> 10,
    // parameter_missing.rb 4 -> 6): each new class's `super(message)` into
    // StandardError, and RecordNotSaved's `@record` write, as the classes
    // beside them already count.
    // The date-column cast hook adds 2 measured sites: its raw adapter value
    // is as column-dependent as `cast_schema_value`'s; the merged tree measures 428.
    // Canonical main ae7bf6cf measures 334 sites; #720's Ruby runtime
    // additions contribute 39 more, primarily from generic JSON, deep_dup,
    // session and request-environment values. Keep those intentional dynamic
    // boundaries visible in the measured combined ceiling.
    // `transaction(requires_new: true)` savepoints add 3 in
    // `self.transaction`, MEASURED 373 -> 376 on main 9d577c24: the
    // `requires_new` option is `untyped` (as `with_lock` forwards it), and
    // the nested block's value is now read back after its RELEASE.
    // MEASURED 2026-10-09, measured on top of #644/#671's 310 before #689: the typed
    // `ActionController::CacheControlStore` (rubys/roundhouse#679,
    // `action_controller/base.rb`) alone costs NOTHING here — every
    // field is bool/Integer/Array[String], and measured back-to-back
    // against this same base it leaves the residual at exactly 310
    // (unlike against the pre-#644/#671 base, where it happened to
    // drop the count by 2 — whatever those two sites were, they no
    // longer net out the same way here). `action_controller/
    // cache_control.rb`'s Hash-like `[]`/`[]=`/`delete`/`merge!`/
    // `replace` surface over that store adds 24 — a `Symbol key`
    // dispatch over `untyped value` is what a Hash-subscript API costs;
    // ruby-family only (see the file's own header), never reaches a
    // strict target. 310 + 24 = 334.
    // Rebased onto main's 316 (after #704): MEASURED 341 after the latest rebase (was 337); the store surface adds 21–24 depending on
    // which of its sites main already counts.
    // Rebased onto main's 376 (after #736's Head and the savepoint fix):
    // MEASURED 398 on 2026-10-10 at this commit (the store surface adds 22).
    // MEASURED 2026-10-09 (rubys/roundhouse#694 review fix, on top of
    // this same 341): `commit_cache_control!`'s merge with a directly-
    // written `Cache-Control` header (`action_controller/
    // cache_control.rb`) adds 14 — `parse_cache_control_header`'s
    // comma-split/Symbol-dispatch parse of an arbitrary header String
    // and `cache_control_as_hash`'s per-key Hash snapshot are both
    // `Hash[Symbol, untyped]`-shaped, the same tax the Hash-like `[]`/
    // `[]=` surface already pays; ruby-family only, never reaches a
    // strict target. 341 + 14 = 355.
    // Rebased onto main's 376 (after #736's Head and the savepoint fix):
    // MEASURED 459 on 2026-10-10 against main's 423 (445 at the Hash-surface commit + 14).
    // Rebased onto main's 428 (after the exception classes and the date-column hook):
    // MEASURED 466 on 2026-10-10, main 9249df4d (452 at the Hash-surface commit + 14).
    // MEASURED 489 on 2026-10-11: the indifferent hash's conversions
    // (`ActiveSupport.indifferent*`, active_support_ext.rb) walk an untyped
    // Hash/Array value the way `deep_dup` does (+23).
    // MEASURED 491 on 2026-10-11 (#818): AssociationReflection `#klass` /
    // `#macro` presence stubs answer nil until synthesized (+2).
    // MEASURED 496 on 2026-10-11 (#802/#833): portable `word_wrap` helpers
    // (`word_wrap_ws_next` / `word_wrap_hard_*`) add String-index sites
    // typed gradually (+5 in action_view/view_helpers.rb).
    // MEASURED 697 on 2026-10-11 (#834): `active_support_reporters.rb`
    // (EventReporter, ErrorReporter, ParameterFilter, ExecutionContext)
    // adds 201. What they hold is caller-defined: the subscriber a
    // reporter calls, an event payload and its filter, an error context
    // (`deep_dup` walks it the way the indifferent hash's conversions do),
    // and the value a `handle` / `record` block answers.
    // MEASURED 701 on 2026-10-12 (rebased onto main's 697):
    // `ActionDispatch::Http::Headers#each` / `#map` yield the env's untyped
    // values and collect the block's untyped answers, as Rails' Enumerable
    // Headers does (+4 in action_dispatch/headers.rb; their blockless
    // Enumerator answers add none).
    // MEASURED 717 on 2026-10-13 (#829): NullRelation `@where_null` /
    // borrowed-condition walks and quote-aware If-None-Match members
    // add gradual sites in `active_record/relation.rb` and
    // `action_controller/base.rb` (+16).
    // `ActiveStorage::AttachedMany#map` (the proxy's Enumerable reads for a
    // jbuilder block over `record.pictures`) adds 1, MEASURED: the value
    // of its `yield`, the same block-return escape `#each` carries.
    // MEASURED 734 on 2026-10-14: ActiveRecord's statement-error hierarchy
    // (`ActiveRecordError`, `StatementInvalid` and the fourteen below them)
    // adds one gradual site per class, its `super(message)` into the
    // exception initializer, as the existing exception classes carry (+16
    // in active_record/errors.rb).
    // `JsonBuilder.encode_value`'s Array branch (`json.tags([a, nil])` as
    // a JSON array) adds 2, MEASURED: the `map` over the untyped value
    // and its untyped element handed back to `encode_value`, the same
    // gradual input every other branch of that method reads.
    // Its Hash branch (a Hash element as a JSON object) adds 3, MEASURED:
    // the `keys` of the untyped Hash, a key's `to_s` and its value read
    // back into `encode_value`.
    // MEASURED 754 on 2026-10-15: `I18n.translate_runtime` (a `t` whose
    // key, scope, default or options are known only when it runs) reads
    // the caller's options Hash as the gem does: its `:scope`, `:default`,
    // `:count`, `:locale` and each interpolation value are whatever the
    // caller passed (+15 in i18n_locale.rb).
    // MEASURED 770 on 2026-10-16: a locale's own plural rule reads the
    // count the caller passed, an Integer, a Float or whatever else, as
    // rails-i18n's and CLDR's rules do (+16 in i18n_locale.rb).
    // MEASURED 771 on 2026-10-15: `Request#filtered_parameters` copies
    // the request's params, whose values are whatever the request sent,
    // into the Hash it filters (+1 in action_dispatch/request.rb).
    // MEASURED 773 on 2026-10-16: `ActiveSupport.to_query` takes any
    // Hash key, as Rails' `Hash#to_query` does (a Symbol-keyed literal
    // reached it and Spinel refused the `Hash[String, _]` declaration);
    // the key's `to_s` in `query_pairs` is read twice (+2 in
    // active_support_ext.rb).
    // MEASURED 776 on 2026-10-16: transactional saves (connection.rb).
    // A touch remembers the `updated_at` it wrote beside the Dirty
    // snapshot rather than inside it, and `changes_to_save` reads it
    // back: the column-dependent attribute value, gradual as the
    // snapshot's own values are (+2); and `transaction`'s branch that
    // runs inside a transaction opened beneath ActiveRecord answers the
    // block's untyped value, as the others do (+1).
    // MEASURED 779 on 2026-10-16: `RawConnection#transaction` nests a
    // savepoint when SQLite is already open. That arm answers the
    // block's untyped value the same way the outer arm does (+3 in
    // connection.rb: the `yield`, the local it is stored in, and the
    // value the method returns).
    // MEASURED 781 on 2026-10-17: a mailer's address headers read
    // `mail`'s opts, whatever the action put there (a String, an Array,
    // nil), as ActionMailer's `Mail::Message` normalizes them (+5 in
    // action_mailer.rb).
    // MEASURED 784 on 2026-10-17: both of those, on the same 776 base.
    // MEASURED 791 on 2026-10-17: `cookies.encrypted` (`EncryptedCookieJar`
    // in action_controller/cookies.rb) reads and writes JSON values, so its
    // `[]`, `[]=` and `value_of` carry an untyped value by contract, as Rails'
    // encrypted jar answers whatever the cookie holds (+7 on the 784 base).
    // MEASURED 793 on 2026-10-19: the class-side query fallbacks
    // (`Model.maximum(:x)` through `all`, connection.rb) answer the column's
    // value as `Relation#maximum` / `#pick` do, whatever the column holds (+2).
    // MEASURED 794 on 2026-10-19: a local assigned on some paths through
    // a branch now reads as the join of them. In
    // `ActionText::Fragment#flush_pending_removals`, `cursor = finish if
    // finish > cursor` makes `cursor` Integer | whatever `finish` is, and
    // `finish = range[1]` is already gradual, so `cursor < @html.length`
    // is too (+1 in action_text.rb). `cursor` used to read as Integer from
    // its `0` seed, narrower than the code allows.
    // MEASURED 798 on 2026-10-19: that site plus the four computed Inertia
    // prop reads. A computed prop value is whatever the helper put in the
    // hash. `apply_inertia_prop` reads that untyped value for
    // `is_a?(InertiaRails::Prop)`, for `is_a?(Proc)`, and again to encode
    // a plain value (+3 in action_controller/inertia.rb). `inertia_exec`
    // calls Kernel#instance_exec; the block result is untyped, so that
    // send stays (+1). Down from 808 on the 793 base: the props hash is
    // `Hash[String | Symbol, untyped]` (the walk's key reads dropped), the
    // stored proc and the controller are typed, encoding happens inside
    // `inertia_exec` (no separate `inertia_prop_json` read), and
    // `instance_exec` is abstract instead of a `super` wrapper. Session
    // flag reads are not gradual sites. The four sites stay.
    // MEASURED 777 on the 793 base: ErrorReporter no longer keeps a second
    // `deep_dup`. `ActiveSupport.deep_dup` is that walk, including the
    // non-duplicable leaf (Method, UnboundMethod, Singleton, and
    // `duplicable?` answering false). The reporter method's 26 sites
    // leave; the shared method grows by that leaf (22 -> 32).
    // MEASURED 776 on that base: `query_pairs` reads an untyped Hash
    // key's `to_s` once. The name uses that String in both arms.
    // MEASURED 774 on that base: `ParameterFilter#value_for_key` reads
    // its untyped key's `to_s` once. The dotted path and the regexp
    // both use that String (776 -> 774).
    // MEASURED 779 on 2026-10-19 after merging main's 798: the shared
    // `deep_dup` and the two `to_s` binds still remove the same 19
    // sites (798 -> 779).
    // MEASURED 776 on 2026-10-19: `deliver` asks once whether the
    // event name is a String or a Symbol. `resolve_payload` uses that
    // bool, so the second pair of `is_a?` reads is gone (779 -> 776).
    // MEASURED 772 on 2026-10-19: `deep_dup` asks a Hash key's class
    // once and defers every other key. The second pass no longer
    // repeats that `is_a?` pair (776 -> 772).
    // MEASURED 776 on 2026-10-19 after merging main's 772.
    // `ActiveRecord::Tasks` yields the connection (or nothing) to the
    // caller's block. A `yield` outside a view is untyped, the same
    // block-return escape `transaction` carries (+4 in
    // active_record/tasks.rb: `with_connection`,
    // `with_temporary_connection`, and `with_temporary_pool`'s yield
    // plus the begin that answers it).
    // MEASURED 778 on 2026-10-19: `RecordNotDestroyed#initialize` takes
    // the record the caller passed, whatever model it is, and forwards
    // the message through `super`, the same two gradual sites
    // `RecordNotSaved#initialize` already carries (+2 in
    // active_record/errors.rb, 776 -> 778).
    // MEASURED 781 on 2026-10-19: `Associations::Preloader` keeps the
    // association spec the caller passed (a Symbol, an Array, or a
    // Hash) and hands it to `Preloading.records`. The parameter, the
    // ivar, and the read in `call` are that spec (+3 in
    // active_record/preloading.rb, 778 -> 781).
    // MEASURED 791 on 2026-10-19: `Type::String` and `Type::Integer`
    // read the value the caller passed, whatever it is (+10 in
    // active_record/types.rb, 781 -> 791).
    // MEASURED 815 on 2026-10-19: `Notifications` fans a callback and a
    // payload out (+23 in active_support_notifications.rb).
    // `IsolatedExecutionState` reads the thread-local slot (+1, 791 -> 815).
    // MEASURED 819 on 2026-10-19: `Continuable#step` answers the block
    // (+4 in active_job.rb, 815 -> 819).
    // MEASURED 825 on 2026-10-19: `Notifications.sql` is the statement
    // `Db.record_query` hands it, and `Event` keeps the span
    // `instrument` computed so `duration` is milliseconds (+6 in
    // active_support_notifications.rb, 819 -> 825).
    // MEASURED 834 on 2026-10-19: the per-thread SQL guard, the
    // one-argument SQL event, and the blank/unsupported integer cast
    // read those same gradual values (825 -> 834).
    // Remeasured 834 on 2026-10-19 after rebasing onto main.
    // MEASURED 846 on 2026-10-20: `Relation#column_predicate` renders a
    // Range value as Rails' comparison (#1130). There is no Range type,
    // so the range, its two ends, and the elements of an Array that may
    // hold one are read untyped (+12 in active_record/relation.rb,
    // 834 -> 846).
    // MEASURED 858 on 2026-10-20: `Relation#cache_key` /
    // `#cache_version` / `#cache_key_with_version` for jbuilder `cache!`
    // read the memo Hashes and the windowed rows untyped (+12 over
    // main's 846, re-measured after rebasing #1034 onto main).
    // MEASURED 860 on 2026-10-21: the outermost `Base.transaction`
    // writes the touches `touch_later` deferred before its COMMIT, then
    // answers the block's value it read from `yield` (+2 in
    // active_record/connection.rb's `transaction`, 8 -> 10; the
    // savepoint branch already read its `result` the same way).
    // `touch_later` and `_flush_deferred_touches_from` type fully.
    // MEASURED 864 on 2026-10-22: ancestry from source reads a record's
    // column by name (`read_attribute`, `write_attribute`,
    // `attribute_in_database`), whose value is whatever that column
    // holds, and asks a relation for its model's `primary_key` (+4 in
    // active_record/connection.rb and relation.rb, 860 -> 864).
    // MEASURED 865 on 2026-10-22: `ActiveSupport::JSON.encode_without_escape`
    // (Rails' `encode(value, escape: false)`) hands its value to
    // `jsonable` untyped, as `encode` does (+1 in active_support_ext.rb).
    // MEASURED 866 on 2026-10-22 (rebased onto 865): `ActiveRecord::Base.unscoped { … }`
    // returns its block's value, which is untyped (+1 in
    // active_record/connection.rb).
    // MEASURED 868 on 2026-10-22 (default_scope static, on 866): `unscoped { … }`
    // pops the model's table in an `ensure`, so the block's untyped value
    // is held in a local before it is returned (+2 in
    // active_record/connection.rb).
    // MEASURED 870 on 2026-10-23 (merged onto 868): `ActionDispatch::Http::Parameters::
    // ParseError#initialize` takes the message the caller passed (or
    // nil) and forwards it through `super`, the same two gradual sites
    // `RecordNotDestroyed#initialize` carries (+2 in
    // action_dispatch/exceptions.rb, 868 -> 870).
    // MEASURED 875 on 2026-10-23 (on 870): `_run_save_callbacks` and its
    // create/update/destroy/validation twins answer the value of the block
    // `run_callbacks(:save) { … }` passes, whatever its type, held in a
    // local around the after hook (+5 in active_record/connection.rb).
    // MEASURED 876 on 2026-10-24 (on 875): `_halted_by_abort` yields to
    // the before_* hook it guards and discards its value (+1 in
    // active_record/connection.rb).
    // MEASURED 877 on 2026-10-24 (on 876): the typed writers' casts name
    // `ActiveSupport::Duration` (its seconds, as Rails casts one); the
    // class is declared by the spinel and CRuby overlays, not by the
    // ruby-family signatures, so the branch's `to_i`/`to_f` read one
    // gradual site (+1 in active_support_ext.rb, 876 -> 877).
    // MEASURED 878 on 2026-10-24 (on 877): `Base.decode_plucked`'s identity
    // default hands back the plucked value as the row held it, whatever its
    // type; a model with a stored array column overrides it to decode
    // (+1 in active_record/connection.rb).
    // MEASURED 880 on 2026-10-25 (on 878): `ViewHelpers.tag_attr` renders a
    // `tag.*` attribute whose value is whatever the template passes (nil
    // omits it), so its `nil?` and `to_s` read that value untyped, as
    // `h` does; one call so the value expression runs once (+2 in
    // action_view/view_helpers.rb, 878 -> 880).
    // MEASURED 884 on 2026-10-26 (on 880): `ViewHelpers.url_for_options`
    // reads a class's own `default_url_options`, a `Hash[Symbol, untyped]`
    // as Rails' is, for its host, port and protocol (+4 in
    // action_view/view_helpers_ext.rb, 880 -> 884).
    // MEASURED 886 on 2026-10-26 (on 884): a condition Array can hold an
    // `ActiveRecord::Bounds` element (`where(created_at: [nil, 7.days.ago..])`),
    // and the element read off the untyped Array reaches `bounds_predicate`
    // through it (+2 in active_record/relation.rb, 884 -> 886).
    // MEASURED 888 on 2026-10-27 (on 886): `restore_attribute!` hands the
    // column's original value, whatever its type, to the column's writer
    // and `clear_attribute_change` stores the current one in the baseline
    // (+2 in active_record/connection.rb, 886 -> 888).
    // MEASURED 890 on 2026-10-28: StaleObjectError keeps Object? payloads,
    // since Base?/String? would reject valid Rails constructor arguments.
    // Its parent initializer call and enclosing sequence remain gradual
    // (+2 in active_record/errors.rb, 888 -> 890).
    // MEASURED 893 on 2026-10-28 with the same counter on main fa0b92c6
    // and this runtime (890 -> 893): assign_attributes passes its Hash's
    // arbitrary value to the writer (+1 in connection.rb), and
    // UnknownAttributeError preserves the arbitrary record (+2 in
    // errors.rb). Existing methods' counts are unchanged.
    // MEASURED 903 on 2026-10-29 (on 890): `ActiveSupport.pluck` is AS
    // `Enumerable#pluck` for a receiver the analyzer could not type (lobsters'
    // `value.pluck(:term)` over a parslet node), so the list, its elements and
    // the Relation and model-class tests read it untyped (+13 in
    // active_support_ext.rb, 890 -> 903).
    // MEASURED 906 on 2026-10-29 after merging main 00e6fc23: the same
    // analyzer and counter measure 903 on main and 906 with assignment.
    // Base#assign_attributes adds 1 site and UnknownAttributeError#initialize
    // adds 2. Every other method's count is unchanged.
    // MEASURED 904 on 2026-10-29 (on 903): merge_seedable_scope reads a
    // record value's id, and a where value is untyped (relation.rb).
    // MEASURED 904 after merging main f7ec7427 with the current analyzer:
    // the same counter measures 901 on main and 904 with assignment.
    // Only Base#assign_attributes (+1) and UnknownAttributeError#initialize
    // (+2) differ; every other method's count is unchanged.
    // MEASURED 893 on 2026-10-30: ActiveSupport::Notifications keeps typed
    // Subscriber records, not `[pattern, listener]` Arrays, so publish and
    // listening? read them typed; only the listener itself stays gradual.
    // MEASURED 899 on 2026-10-30 (CI run 41007832906): 893 was taken while
    // the rbs named Subscriber unqualified, which resolved to a missing
    // ActiveSupport::Subscriber; Subscriber#notify's listener calls count.
    // MEASURED 916 on 2026-10-30 (on 904): the bulk writes' rows are
    // attribute Hashes whose values are whatever the app passes, so the
    // String-keyed copy `upsert_all` and the new `insert_all` family make
    // of them, and the values they escape, read untyped, as does a
    // RETURNING row's value off `Db.column_value` (+10 in
    // active_record/connection.rb); a `where` bind that may be a Relation
    // is read untyped before its `to_sql` or its escape (+2 in
    // active_record/relation.rb).
    // MEASURED 911 on 2026-10-30 after merging main dfd6a874 (899): the
    // same bulk-write and Relation-bind sites, +12 on main's count.
    // MEASURED 918 on 2026-10-30 (on 911): a hash condition's boolean is
    // cast through its column's type (`column_bound_value`), reading the
    // condition's value and the model's column types untyped (+7 in
    // active_record/relation.rb).
    // MEASURED 919 on 2026-10-31 (on 918): the ruby-family `Base#slice`
    // parses a temporal column's stored text into the Time its reader
    // answers, reading the untyped `[]` value a second time (+1 in
    // active_record/connection.rb), as `_as_json_only` does.
    // MEASURED 920 on 2026-10-31 (on 919): Result#map adds one gradual
    // yield result in active_record/connection.rb. Its row is a typed
    // Hash[String, untyped]; the generic block result has no caller in
    // this probe. Existing methods have unchanged per-method counts.
    // MEASURED 921 on 2026-11-04 (on 920): `I18nHost.config_name` reads
    // the thread's config name out of `Thread.current`, untyped as
    // `locale_name`'s read beside it is (+1 in i18n_host.rb).
    // MEASURED 924 on 2026-11-04 (on 921): `Type::Value#serialize`
    // takes any value, as Rails' does, and reads it three times
    // (+3 in active_record/types.rb).
    // MEASURED 929 on 2026-11-04 (exact main 7868dd14: 924):
    // ActiveSupport.blank? follows Object's optional empty? protocol and
    // String's encoding fallback. Its deliberately untyped argument adds
    // 5 sites; all other files and method bodies are unchanged
    // (+5 in active_support_ext.rb).
    // MEASURED 937 on 2026-11-05 (main 9b89fd5d4: 927): Relation's
    // filter_map, flat_map and each_with_index add one block-result site
    // each; reduce adds seven generic accumulator/block-result sites,
    // exactly as inject does. Existing methods' counts are unchanged.
    // Add the ten new sites to 929, preserving its two-site headroom.
    // MEASURED 944 on 2026-11-05 (exact main 310f2e61: 937):
    // deep_stringify_keys adds 6 sites and deep_stringify_keys_value adds 5.
    // Built-in Hash case narrowing removes 2 each from deep_dup and
    // JSON.jsonable; every other method's count is unchanged.
    // Add the net 7 sites to 939, preserving its two-site headroom.
    // MEASURED 947 on 2026-11-08 (main db5fa1edd is within 946): partial
    // writes' new bodies in active_record/connection.rb read the record's
    // untyped attribute values (`_attributes_snapshot` copies each Array
    // value; `update_columns` names each column it writes). No other
    // runtime file's sites change. Raise to 949, preserving the two-site
    // headroom.
    // MEASURED 948 on main d534fc3d (947): composite group-count keys
    // add one gradual site in relation.rb; other files are unchanged.
    // Raise by one to preserve the existing two-site headroom.
    // MEASURED 956 on devise-helpers (main f189962ad: 948):
    // ActiveSupport.extract_options! takes any Array, so its untyped list
    // argument adds 8 sites in active_support_ext.rb; other files are
    // unchanged. Raise to 958, preserving the two-site headroom.
    // MEASURED 959 on devise-boot (main eed6a083f: 956): Params.indifferent_read
    // reads a value that is Rails' Parameters or a Symbol-keyed Hash, which only
    // the run time tells apart. Raise to 961, preserving the two-site headroom.
    // MEASURED 963 on devise-recoverable (devise-boot: 959 + 2): KeyGenerator reads
    // `hash_digest_class` out of its open options Hash, and Credentials#fetch answers
    // what its block gives. Raise to 965, preserving the two-site headroom.
    // MEASURED 984 on devise-lockable (main 963): Devise's remember cookie reads back the JSON Rails' signed
    // cookies hold, a value of any shape (action_controller/cookies.rb); Params.indifferent_read/delete take a
    // value that is Rails' Parameters or a typed params object; Rack::Utils.escape takes what OmniAuth's failure
    // redirect hands it; increment/decrement_counter read their options. Raise to 986, preserving the two-site
    // headroom.
    // MEASURED 985 on integer query casts (main 6b6dab7e2: 981): Relation's
    // integer_list_predicate reads the elements of a hash condition's
    // untyped Array (+4 in active_record/relation.rb); its typed helpers
    // add none. Within the ceiling, which is unchanged.
    // MEASURED 989 on relation async_count (main ca6fe1626: 986): Rails'
    // `ActiveRecord::Promise` holds a count, a grouped count's Hash or a
    // `then` block's value, a type parameter RBS here cannot declare, so
    // its `value` and `then` read an untyped value (+3 in
    // active_record/relation.rb; `analyze::promise` types the call sites).
    // MEASURED 990 on scoping: `Relation#scoping` answers what its block
    // gives (+3 in active_record/relation.rb), and `Model.unscoped { }`
    // now runs its block through it (-2 in active_record/connection.rb).
    // MEASURED 991 on partial-select reads (990): `read_attribute` answers
    // nil for a column a partial `select` left out before it reads the
    // untyped `self[name]`, so its body is a sequence ending in that read
    // (+1 in active_record/connection.rb).
    // MEASURED 993 on unscoped's block value (991): `Model.unscoped { }`
    // pushes its bare relation and binds its own block's value rather than
    // answering `scoping`'s, so the Spinel binary keeps it (+2 in
    // active_record/connection.rb).
    // MEASURED 996 on PostgreSQL array columns (main 6c9c58dc5: 991): a bulk
    // write (`update_all`, `insert_all`, `upsert_all`) now passes each value
    // through `Model._written_sql(column, value)`, which hands an Array to the
    // model's `encode_written` and quotes the rest. Both take a column
    // value of any type, as `escape_value` does, so their untyped `value`
    // adds 5 sites (+5 in active_record/connection.rb); every other file is
    // unchanged. Raise to 998, preserving the two-site headroom.
    // MEASURED 1003 on relation predicate blocks (main e942cef18: 998):
    // Relation's any?, none?, one?, many? and count take a block that
    // decides over the loaded records, one block-result site each, as
    // filter_map's (+5 in active_record/relation.rb); every other file is
    // unchanged. Main had no headroom left, so the ceiling is the measure.
    // MEASURED 1004 on routed connection handles (main 105a34827: 1003):
    // `ActiveRecord::Base.with_connection` answers what its block gives
    // (+1 in active_record/connection.rb), as `transaction` does. The
    // handle, `lease_connection` and the Db slot calls are typed and add
    // none; every other file is unchanged. The ceiling is the measure.
    // MEASURED 1006 on a held `with_connection` (1004): its block runs
    // inside the handle's slot and binds its value before the slot is
    // left, so the Spinel binary keeps it, as `Model.unscoped { }` does.
    // `result = yield handle` and the `begin ... ensure` holding it are
    // the block's untyped value (+2 in active_record/connection.rb);
    // `_hold_slot`, `_release_slot` and the handle are typed and add none.
    // MEASURED 1006 on merging main 3362ae95e (main: 1003): the same three
    // sites in active_record/connection.rb; every other file equals main's.
    // MEASURED 1006 after separating handle holds from model routing:
    // `Db.hold_slot` remains typed; no additional gradual sites.
    // Raise to 1008, preserving the two-site headroom.
    // MEASURED 1010 on PostgreSQL uuid casts (base 7d9513597: 1006):
    // Relation#uuid_list_predicate reads the elements of a hash
    // condition's untyped Array, as integer_list_predicate does (+4 in
    // active_record/relation.rb). UuidCast.cast_text and
    // uuid_value_predicate take a typed scalar and add none; every other
    // file is unchanged. The ceiling is the measure.
    // MEASURED 1012 on merging main 81b6491fc (main's ceiling 1008, its
    // headroom used) with the uuid casts' +4, which add up; the unsaved
    // record's `IS NULL` arm adds none here.
    // MEASURED 1013 on responders' renderer constants (1012):
    // `ActionController::MissingRenderer#initialize`'s `super` reaches
    // LoadError's, which no runtime signature declares (+1 in
    // action_controller/parameter_missing.rb); `Renderers::RENDERERS` adds
    // none. The ceiling is the measure.
    // MEASURED 1014 on ActiveStorage::Current.set (1013): `set` answers what
    // its block gives (+1 in active_storage.rb), as `transaction` does; the
    // thread-held url_options are read through `.to_s` and add none.
    // The ceiling is the measure.
    // MEASURED 1015 on the webauthn façade (1014): `WebAuthn.configure`'s
    // yield is its block's value (+1 in webauthn_facade.rb), as `set` and
    // `transaction` are; the method itself answers nil and adds none.
    // MEASURED 1018 on a coded column's `where` (1015): the value a coder
    // dumps is whatever the app gives it, so `coded_predicate`'s value,
    // its Array elements and `_coded_where_value`'s parameter stay untyped
    // (+3 in active_record/relation.rb and base.rb), as the coder's own are.
    // MEASURED 1020 on the coded `where`'s Rails edges (1018): an Array's
    // elements, read one by one to drop what the coder dumps to nil, and the
    // Range refusal's message (+2 in active_record/relation.rb).
    // MEASURED 1022 on a coded `where` taking a record as its id (1020): the
    // untyped value's `_primary_key_value`, scalar and per element (+2 in
    // active_record/relation.rb), as `column_predicate`'s own record arm reads it.
    // MEASURED 1024 on Rails' batches order (1022): a loaded relation's
    // `find_each` walks its own records by key, copied from `@records` as
    // `order_parts!` copies them (+2 in active_record/relation.rb); the
    // unloaded relation's primary-key reorder adds none.
    // MEASURED 1033 on Rails.application.message_verifier (main d993cc300:
    // 1024): `ActiveSupport::MessageVerifier#generate` signs a value of any
    // type, and `verify` answers the JSON value it reads back, a value of
    // any shape, as the signed cookie jar's is (+9 in
    // action_controller/application_message_verifier.rb); `decode` and
    // `url_safe_as_strict` are typed and add none. Every other file equals
    // main's. The ceiling is the measure.
    // MEASURED 1037 on Rails' conditional classes (1033): `render_attrs`
    // writes a `class:` Hash as the keys whose value holds, as
    // `build_tag_values` does, over the untyped attribute value's pairs
    // (+4 in action_view/view_helpers.rb, the same shape as its `data:` loop).
    // MEASURED 1038 on an Integer bound value's early answer (1037):
    // `column_bound_value` answers its untyped value before the two boolean
    // tests when it is an Integer (+1 in active_record/relation.rb).
    // MEASURED 1039 on `RawConnection#exec_params` (1038): each param it
    // binds is an element of the caller's mixed-type `params`, which
    // connection.rbs declares `Array[untyped]`, as the pg gem takes any
    // value (+1 in active_record/connection.rb, #2168).
    // MEASURED 1040 on `Relation#reject` (1039): the block's answer it
    // tests is the caller's, untyped as `filter`'s and `filter_map`'s are
    // (+1 in active_record/relation.rb, #2466).
    // MEASURED 1041 on `Previewer#open_tempfile` without Tempfile (1040): the
    // File it opens is untyped, as the tempfile port's is (no runtime
    // signature names File), and it is read for the yield and the close
    // where `Tempfile.create`'s block parameter was read once (+1 in
    // active_storage.rb). The ceiling is the measure.
    // MEASURED 1084 on Hash deep transforms (main 1041):
    // ActiveSupport.deep_transform_values, deep_transform_keys, their bang
    // forms and deep_symbolize_keys walk any value nested in a Hash, so
    // each reads its untyped argument and its block's answer (+43 in
    // active_support_ext.rb); other files are unchanged.
    // MEASURED 1103 on block-free deep transforms (1084): the walks list
    // the places to change with a plain recursive walk and call the block
    // in one loop, so Spinel never analyses a block forwarded down a
    // recursion; deep_symbolize_keys has its own walk. The lists and the
    // copy read untyped values (+19 in active_support_ext.rb).
    // MEASURED 1102 on deep key transforms that match Rails when keys
    // collide (1103): the non-bang form fills new Hashes from a listed
    // copy, and the bang form keeps its own stack of the Hashes and
    // Arrays it is inside instead of a list of key places (-1 in
    // active_support_ext.rb).
    // MEASURED 1129 on bang deep transforms that read what they reach
    // (1102): deep_transform_values! walks with its own stack as the bang
    // key form does, the key form's frames carry the Hash and renamed key
    // to store when the walk under them is done, and entering a frozen
    // container raises; the frames and the values read from them are
    // untyped (+27 in active_support_ext.rb).
    // MEASURED 1125 on bang deep transforms that store each container
    // back where they reached it and stop at a cycle (1129): both walks
    // store every frame into its Hash key or Array index when it is done,
    // in place of the key walk's per-frame flag, and deep_walk_cycle
    // raises SystemStackError on a cycle instead of growing the stack
    // (-4 in active_support_ext.rb).
    // MEASURED 1151 on deep transforms that reach each container when
    // Rails does (1125): the non-bang forms walk with their own stack as
    // the bang forms do, copying a Hash or reading an Array when they
    // reach it, in place of a list made up front; deep_transform_values!
    // skips and does not store an entry the block deleted. A frame's
    // owner is the frame below it, so no owner list is kept. The frames
    // and the values read from them are untyped (+26 in
    // active_support_ext.rb).
    // MEASURED 1156 on `index_with` over an untyped receiver (1151):
    // `ActiveSupport.index_with` takes any list, keys each element `each`
    // yields and stores the block's answer, all untyped as in `index_by`
    // beside it (+5 in active_support_ext.rb, all in the new method).
    // MEASURED 1160 on an Arel value in `update_all`'s Hash (1156):
    // each untyped value is tested for an Arel node and, when it is one,
    // written as its SQL (+4 in active_record/relation.rb, all in
    // `update_all`). The ceiling is the measure.
    // MEASURED 1159 on quoting a copied column in `update_all` (1160): the
    // `Arel::Attribute` arm reads the value once, as its String, where the
    // shared node arm read it untyped (-1 in active_record/relation.rb).
    // The ceiling is the measure.
    // MEASURED 1161 on `changed_attributes` (1159): the ruby family's
    // reads each pending pair of `changes_to_save`, whose values are
    // untyped (+2 in active_record/connection.rb, all in
    // `changed_attributes`). The ceiling is the measure.
    // MEASURED 1164 on copying an Array original in `changed_attributes`
    // (1161): the untyped original is tested for an Array and copied
    // (+3 in active_record/connection.rb, all in `changed_attributes`).
    // The ceiling is the measure.
    // MEASURED 1152 on a preload batch's own SELECT (1151): the batch
    // marks its rich-text conditions through `Relation.marked_literal`,
    // the class-level form of `Relation#bind_literal`, whose `val` is
    // untyped as the instance method's is (+1 in active_record/relation.rb).
    // MEASURED 1164 on an `attribute` name in `_as_json_only` (1159): the
    // value is read once into a local, through the attribute's public
    // reader (`_attribute_api_read`, untyped) for a declared name, and
    // tested for a Time before it is written, where it was written as read
    // (+5 in active_record/connection.rb). The ceiling is the measure.
    // MEASURED 1169 on merging main e7be1d3481 (main's 1164, this branch's +5 above). The ceiling is the measure.
    // MEASURED 1170 on merging main e033b22905 (main's 1165, this branch's +5 above). The ceiling is the measure.
    // MEASURED 1166 on Rails' `dup` (1165): `initialize_dup` hands its
    // `other` on to Object's with a bare `super`, the read untyped (+1 in
    // active_record/connection.rb). The ceiling is the measure.
    // MEASURED 1171 on merging main d975d60c5c (main's 1170, this branch's +1 above). The ceiling is the measure.
    // MEASURED 1171 on `Hash#extract!` (1165): `ActiveSupport.hash_extract!`
    // takes any receiver, as `index_with` does, since a value that is not a
    // plain Hash is sent its own `extract!`; the receiver, the keys it reads
    // and the values it deletes are untyped (+6 in active_support_ext.rb,
    // all in the new method).
    // MEASURED 1177 on merging main 855f136448 (main's 1171, this branch's +6 above). The ceiling is the measure.
    // MEASURED 1181 on a BasicObject receiver for `hash_extract!` (1177):
    // the helper asks `case`/`when Hash` before `instance_of?`, so a
    // receiver without `instance_of?` is sent its own `extract!`; the two
    // untyped sends and their splatted keys add +4 in active_support_ext.rb.
    // The ceiling is the measure.
    // MEASURED 1161 on `I18n.translate_any` (1159): a key built at run time
    // reads untyped as `translate_runtime`'s does, and the method answers
    // whatever value the catalog holds there (+2 in i18n_locale.rb).
    // The ceiling is the measure.
    // MEASURED 1166 on merging main e7be1d3481 (main's 1164, this branch's +2 above). The ceiling is the measure.
    // MEASURED 1167 on merging main e033b22905 (main's 1165, this branch's +2). The ceiling is the measure.
    // MEASURED 1172 on merging main d975d60c5c (main's 1170, this branch's +2). The ceiling is the measure.
    // MEASURED 1173 on merging main 9dbd9f4746 (main's 1171, this branch's +2). The ceiling is the measure.
    // MEASURED 1187 on ActionMailer's delivery (1173): the delivery reads the environment's `smtp_settings`, a Hash of
    // mixed values Rails takes as given (`address`, `port`, `user_name`, …), and the new action_mailer_delivery.rb
    // holds those reads (9); the encoder's header and body reads in action_mailer.rb add the rest. The ceiling is the
    // measure.
    // MEASURED 1185 on `serialize`'s YAML and typed coders over main (its ceiling of 1187 has slack, so its measure is 1181): +1 in active_record/errors.rb (the error a
    // `serialize …, type: Array` coder raises passes its message to `super` as each of its sibling classes does), and
    // +3 in active_record/relation.rb (Rails' `force_equality?`: `_coded_forces_equality` asks whether a `where`
    // value on a coded column is the coder's object class before an Array is an `IN` list or a Hash another table's
    // conditions, and its three calls in `hash_conditions`, `hash_has_empty_in?` and `coded_predicate` pass the
    // untyped value as `_coded_where_value`'s do). The ceiling is the measure.
    // MEASURED 1188 on a mail's own delivery options (1185): the options Hash is copied as the message is built and the
    // `:file` delivery reads its `location`, both values of a mixed-value settings Hash as `smtp_settings`' are (+3 in
    // action_mailer.rb and action_mailer_delivery.rb). The ceiling is the measure.
    // MEASURED 1201 with the column dirty affixes beside it (+13): the strict stubs of `attribute_change`,
    // `attribute_in_database` and `attribute_before_last_save` in active_record/base.rb read the Dirty diff's untyped
    // value, and `attribute_change` in active_record/connection.rb reads the pending pair's halves and copies an Array
    // or String baseline, as `attribute_previously_was` does. The ceiling is the measure.
    // MEASURED 1204 on scheduled jobs over main (1201): a job `set(wait:/wait_until:)` puts down waits in
    // `ActiveJob::SCHEDULED`, and its three reads of a queue constant's element (`promote_due`'s release, and
    // the time `due_index` and `next_due_in` read) are untyped as `drain`'s and `perform_held`'s `work` are (+3 in
    // active_job.rb). The ceiling is the measure.
    // MEASURED 1214 on merging main into this branch (main's 1204, this branch's +10). The ceiling is the measure.
    // MEASURED 1226 with `button_to`'s `params:` hidden inputs (+12 in action_view/view_helpers.rb):
    // `button_to_params` reads the params Hash's keys and values, and a nested Hash's or Array's, which are
    // as mixed as any options Hash's. The ceiling is the measure.
    // MEASURED 1229 with an Array inside a Hash value (`article[tag_ids][]`, +3 in action_view/view_helpers.rb):
    // its elements are as mixed as the Hash's values. The ceiling is the measure.
    // MEASURED 1230 on `Model.sum_integer` (1229): the class-level delegate of `sum(:col)` on an integer column hands its
    // unseeded `expr` to the relation's, as `self.sum` does (+1, in active_record/connection.rb).
    // MEASURED 1231 on merging origin/main (71487ab0f).
    // MEASURED 1233 with ActionDispatch::Request#set_header ending in a value read (+2 in action_dispatch/request.rb: Seq + trailing untyped value).
    // MEASURED 1234 merging origin/main's sum_integer delegate (+1) with the above.
    // MEASURED 1242 on merging origin/main (2a33b2c9a).
    // MEASURED 1238 on `ActiveRecord::Result.inserting` (1234): the inlined `insert_all` hands each given row, an
    // attribute Hash of mixed values, to its block and keeps what the block answers (+4 in active_record/connection.rb).
    // The ceiling is the measure.
    // MEASURED 1236 merging the two above.
    // MEASURED 1245 after #2857: AttachedMany's select/reject/find/filter_map test or keep what their block answers,
    // which Ruby reads by truthiness (+7 in active_storage.rb), and `stream_part_text` takes a stream part untyped
    // because a strict target cannot stringify a part narrowed to String (+2 in action_view/view_helpers.rb).
    // MEASURED 1246 with `ActionController::InvalidCrossOriginRequest` (1245): its `initialize(msg = …)` hands the
    // message to `super` as `InvalidAuthenticityToken`'s does (+1 in action_controller/parameter_missing.rb).
    // MEASURED 1251 with a multi-column `where` Hash kept as a predicate for each key, and another table's for each
    // of its columns (+5 in active_record/relation.rb: a mixed value, its key and column on their way into a Hash of
    // their own). The ceiling is the measure.
    // MEASURED 1252 with a mail's own view state (1251): `__processing` clears what a helper kept for the mail
    // before it in `Thread.current`, whose slots have no type (+1 in action_mailer.rb).
    // MEASURED 1252 with `Relation#find` given a block (+1 in active_record/relation.rb: the block's answer is read
    // by truthiness, as `detect`'s is). The ceiling is the measure.
    // MEASURED 1253 merging the two above.
    // MEASURED 1253 with what was sent cast by its column (1251): `column_bound_value` asks one thing more of its value,
    // which has no type before it is asked (+1 in active_record/relation.rb), and a bulk write tests what an enum stores
    // for a label, an Integer or a String (+1 in active_record/connection.rb).
    // MEASURED 1255 merging that with the two above.
    // MEASURED 1256 with the grouped aggregates' Hashes (`group_sum`, `group_sum_integer`, `group_count_of`): each
    // files its rows under a group key, which is whatever the grouped column holds, as `group_count`'s is (+3 in
    // active_record/relation.rb). The ceiling is the measure.
    // MEASURED 1258 merging the two above.
    // MEASURED 1259 with a windowed distinct grouped count counting its keys through `group_count_of` (+1, there too).
    // MEASURED 1276 with `increment` / `decrement` and their bang forms (+17, in active_record/connection.rb): a column
    // named at run time holds an Integer, a Float or a decimal, and the amount added is any of them, so the sum, the
    // difference handed to `update_counters` and what that writes stay untyped. The ceiling is the measure.
    // 1277 with `update_all` refusing an empty argument: it takes a Hash, an Array or SQL, and asks each `empty?`.
    // MEASURED 1345 with `lower::core_ext_calls`' helpers (+68, in active_support_ext.rb): `in_groups_of`, `split`,
    // `extract!` and the others hold elements of any class, as `index_by` and `excluding` beside them do. No strict
    // target loads the file.
    // MEASURED 1353 with `ActiveSupport::Digest` (+8 in active_support_digest.rb: `hash_digest_class` /
    // `hash_digest_class=` hold and call the configurable digest class).
    // MEASURED 1360 with `pick`, `indent`, `advance_time` and the quarter and weekday readers (active_support_ext.rb).
    // MEASURED 1378 with `Params.indifferent_merge` and its siblings (+18, in params.rb): Parameters hold values of any
    // class, under a String or a Symbol, as `indifferent_read` beside them reads. The ceiling is the measure.
    // MEASURED 1380 with `temporal_attr` (+2, view_helpers.rb): a field's value is a date, a time or a column's text.
    // MEASURED 1386 with `nested_attr_text`, its caller and `escaped_or_nil` (+6, view_helpers.rb): what a template shows is of any class.
    // MEASURED 1402 merging that with `compact_blank` and `pluck_param` on a request parameter (active_support_ext.rb): it
    // is an Array or a Hash of whatever the request held, as `pluck`'s list beside them is.
    // MEASURED 1403 with a record answering the predicates itself (+1 in active_support_ext.rb): `blank?` asks a
    // value with no type whether it is a record before it asks it for an `empty?`, as `ActiveRecord::Core`'s own
    // `blank?` saves Rails from asking. The ceiling is the measure.
    // MEASURED 1405 with the rows of an eager load asked of the relation that joins them (`Relation#eager_rows_loaded?`, +2 in
    // active_record/relation.rb): the mark a row carries is connection.rb's, whose signatures relation.rb is typed without here.
    // MEASURED 1414 with `lookup_conditions`, `common_seeds` and the one-element condition (+9, relation.rb): a condition's
    // value is of any class, as `merge_seedable_scope` beside them reads it.
    // MEASURED 1419 with `_direct_write_value` (+5, active_record/connection.rb): `update_column` writes a column named at
    // run time, so its value is of any class, as `update_columns`' beside it is.
    // MEASURED 1419 with `_assign_unlisted_attribute` (+1, connection.rb): what `new` or `update` was given for a name is of any class.
    // MEASURED 1420 with #3228 and #3212 together: each stayed within 1419 alone, on a main without the other.
    // MEASURED 1441 with `decimal_query_value` and `decimal_query_range` (+21, relation.rb): a condition's value, a list of them
    // or a Range's ends are of any class, as `column_bound_value` beside them reads them.
    // MEASURED 1444 with `haml_id` (+3, view_helpers.rb): what a template gives as an `id:` is of any class, as `haml_class` beside it.
    // MEASURED 1444 with `sum_decimal` and `_decimal_value` (+3, relation.rb and connection.rb): what an aggregate over a decimal
    // column answers is the model's BigDecimal, or a Float for one that has none.
    // MEASURED 1447 with the two together.
    // MEASURED 1451 with `average` (relation.rb), `toggle` and `toggle!` (connection.rb), +4: a row's value, and a column named
    // at run time.
    // MEASURED 1477 with the bulk writes on a relation and `_cast_written` (+26, connection.rb and relation.rb): a column's
    // value and what `returning:` names are of any class, as `insert_all`'s beside them are.
    // MEASURED 1479 with `_no_raw_params?` (connection.rb), +2: it asks a request's value whether it is a Hash.
    // MEASURED 1486 with `_read_attribute` (connection.rb) and `_attribute_value` (relation.rb), +7: an attribute named at run
    // time is of any class, before and after its cast, and so is the block's answer for one not loaded.
    // MEASURED 1487 with `attribute_present?` (+8, connection.rb): the column is named at run time, so its value is of any class,
    // as `read_attribute`'s above it is.
    // MEASURED 1488 with `in_order_of` (+1, relation.rb): the values are the column's, of any class.
    // MEASURED 1490 with `find_by_sql` (+2, connection.rb): the values its statement is given are of any class.
    // Measured 1497 with `_read_attribute` beside them.
    // MEASURED 1502 with `id_previously_was` (connection.rb) and `set_values` (relation.rb), +5: a key and the values of a
    // condition's Set are of any class.
    // MEASURED 1506 with `_note_touch_saved` (+4, connection.rb): `updated_at` before and after the touch, read out of `attributes` or
    // of the pending pair.
    // MEASURED 1508 with the signed jar's check that a write changes nothing (cookies.rb), +2: `expires:` in a write's options Hash holds
    // a Time or a Duration.
    // MEASURED 1509 with `CookieJar#fetch` (+1, cookies.rb): the default a caller gives is of any class.
    // MEASURED 1572 with a key of several columns (+61, active_record/composite_key.rb; +2, relation.rb): its parts are of each
    // column's class, and a key may be given as a record, a relation or a list of keys.
    // MEASURED 1575 with `sum_value` and `written_projection?` (relation.rb), +3: the total of a column picked as the program runs is an
    // Integer, a Float or a BigDecimal, and `pluck` is given a Symbol, a String or a node.
    // MEASURED 1587 with a bulk write's date and time texts and its integer range (+12, active_record/connection.rb, active_support_ext.rb): its value is the caller's.
    // MEASURED 1583 with `PolymorphicCondition` and `polymorphic_predicate` (relation.rb), +8: what a polymorphic belongs_to is compared
    // with is a record, a list or a relation, of any class.
    // Together: 1595.
    // MEASURED 1613 with the condition's `records` and its two columns (relation.rb), +18: a list's members are records, keys or nil.
    // MEASURED 1616 with `_within_bytes` (+3, active_record/connection.rb): what a save checks is the column's own value, an enum's included.
    // MEASURED 1667 with a mail's interceptors and observers (+51, action_mailer_hooks.rb): an interceptor writes an address, a
    // subject or a header as a String, a list, nil or any value Mail takes.
    // MEASURED 1596 with `_cast_dirty_pairs`, `_cast_dirty_temporal` and the readers over them (connection.rb), +21: an attribute's
    // value before and after a change is of its column's class.
    // Together: 1608.
    // 1610 with the saved changes read on a record frozen since.
    // Together: 1636.
    // Together: 1639.
    // Together: 1690.
    // MEASURED 1691 with `UnfilteredParameters.refuse` (parameter_missing.rb), +1: it hands back what the request sent.
    // MEASURED 1693 with a Hash in a bulk write (`_written_sql`, connection.rb), +2: a column's value is asked whether it is one, as
    // it is whether it is an Array.
    // MEASURED 1697 with `csrf_token_hidden_input_option` (view_helpers.rb), +4: a form's dynamic `authenticity_token:` option may be
    // `String | bool | nil` at runtime and is dispatched dynamically like `csrf_token_hidden_input_with`.
    const CEILING: usize = 1697;
    assert!(
        total_gradual <= CEILING,
        "{total_gradual} Ty::Untyped sites exceeds ceiling of {CEILING}"
    );
}

#[test]
fn active_support_inflector_slice_adds_no_bar_b_sites() {
    let methods = load_typed("active_support_inflections");
    for name in [
        "camelize",
        "deconstantize",
        "foreign_key",
        "upcase_first",
        "downcase_first",
        "ordinalize",
    ] {
        let method = methods
            .iter()
            .find(|method| {
                method.name.as_str() == name
                    && method
                        .enclosing_class
                        .as_ref()
                        .is_some_and(|class| class.as_str() == "Inflector")
            })
            .unwrap_or_else(|| panic!("ActiveSupport::Inflector.{name} exists in runtime source"));
        assert_eq!(
            count_gradual(&method.body),
            0,
            "ActiveSupport::Inflector.{name} introduces no Ty::Untyped Bar B sites",
        );
    }
}

#[test]
fn empty_html_opts_emits_string_keyed_maps_on_csharp_and_kotlin() {
    let src = include_str!("../runtime/ruby/action_view/view_helpers.rb");
    let consts = roundhouse::runtime_src::parse_module_constant_exprs(src).unwrap();
    let empty = consts
        .iter()
        .find(|(n, _)| n.as_str() == "EMPTY_HTML_OPTS")
        .expect("EMPTY_HTML_OPTS");
    let cs = roundhouse::emit::csharp::emit_module_constant(empty.0.as_str(), &empty.1);
    assert!(
        cs.contains("Dictionary<string, object?> EMPTY_HTML_OPTS"),
        "empty frozen opts constant must not degrade to object?: {cs}"
    );
    let kt = roundhouse::emit::kotlin::emit_constant_for_runtime(&empty.1);
    assert_eq!(kt, "mutableMapOf<String, Any?>()");

    // Explicit `{}` typed Hash[untyped, untyped] must stay String-keyed.
    use roundhouse::expr::{Expr, ExprNode};
    use roundhouse::span::Span;
    use roundhouse::ty::Ty;
    let mut arg = Expr::new(
        Span::synthetic(),
        ExprNode::Hash { entries: vec![], kwargs: false },
    );
    arg.ty = Some(Ty::Hash {
        key: std::sync::Arc::new(Ty::Untyped),
        value: std::sync::Arc::new(Ty::Untyped),
    });
    let emitted = roundhouse::emit::kotlin::emit_expr_for_runtime(&arg);
    assert_eq!(
        emitted, "mutableMapOf<String, Any?>()",
        "empty untyped hash arg must pin String keys for Kotlin invariance"
    );
}

/// An untyped scalar module constant reaches the C# runtime typed off its literal, as a Hash or Array element is. The
/// mark `image_tag_head` / `image_tag_tail` cut at went out `object?`, and `ImageTag(mark, opts).Split(mark)` stopped
/// the whole C# build (#2664). A constant that carries a type keeps it; one that is no such literal stays `object?`.
#[test]
fn scalar_module_constants_keep_their_literal_type_on_csharp() {
    let src = include_str!("../runtime/ruby/action_view/view_helpers.rb");
    let consts = roundhouse::runtime_src::parse_module_constant_exprs(src).unwrap();
    let (name, value) = consts
        .iter()
        .find(|(n, _)| n.as_str() == "IMAGE_TAG_SRC_MARK")
        .expect("IMAGE_TAG_SRC_MARK");
    let cs = roundhouse::emit::csharp::emit_module_constant(name.as_str(), value);
    assert!(
        cs.contains("public static readonly string IMAGE_TAG_SRC_MARK = \"/roundhouse-image-tag-src\";"),
        "the image_tag mark must be a C# string: {cs}"
    );

    // Any untyped scalar literal, not that one constant; a symbol emits as a C# string literal.
    use roundhouse::expr::{Expr, ExprNode, Literal};
    use roundhouse::span::Span;
    use roundhouse::ty::Ty;
    let lit = |literal| Expr::new(Span::synthetic(), ExprNode::Lit { value: literal });
    for (literal, ty) in [
        (Literal::Str { value: "x".to_string() }, "string"),
        (Literal::Sym { value: roundhouse::ident::Symbol::from("x") }, "string"),
        (Literal::Int { value: 7 }, "long"),
        (Literal::Float { value: 0.5 }, "double"),
        (Literal::Bool { value: true }, "bool"),
        (Literal::Nil, "object?"),
    ] {
        let cs = roundhouse::emit::csharp::emit_module_constant("SOME_CONST", &lit(literal));
        assert!(cs.contains(&format!("public static readonly {ty} SOME_CONST = ")), "{cs}");
    }

    // A type the constant already carries wins over its literal's.
    let mut typed = lit(Literal::Int { value: 7 });
    typed.ty = Some(Ty::Float);
    let cs = roundhouse::emit::csharp::emit_module_constant("SOME_CONST", &typed);
    assert!(cs.contains("public static readonly double SOME_CONST = "), "{cs}");
}

/// The lowering calls the same `RoundhouseJsonColumn` methods on every ruby-family target, so the Spinel runtime
/// defines each one the CRuby overlay does. A `store :col, coder: JSON` a source gem declares (solid_queue's
/// `SolidQueue::Process`) reaches Spinel's, and a missing `hold_store` refused lobsters' whole build.
#[test]
fn the_spinel_json_column_runtime_defines_what_the_overlay_does() {
    let defs = |path: &str| -> std::collections::BTreeSet<String> {
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .filter_map(|l| l.trim_start().strip_prefix("def self."))
            .map(|rest| rest.split(|c: char| c == '(' || c.is_whitespace()).next().unwrap().to_string())
            .collect()
    };
    let overlay = defs("runtime/spinel/scaffold/ruby_overlay/runtime/json_column.rb");
    // The store's half is `runtime/json_store.rb`, shipped beside json_column for an app with a store, and the
    // serialize coders' `runtime/serialize_coders.rb`, for an app reading a column through one.
    let mut spinel = defs("runtime/spinel/json_column.rb");
    spinel.extend(defs("runtime/spinel/json_store.rb"));
    spinel.extend(defs("runtime/spinel/serialize_coders.rb"));
    let missing: Vec<_> = overlay.difference(&spinel).collect();
    assert!(missing.is_empty(), "runtime/spinel/json_column.rb, json_store.rb and serialize_coders.rb lack {missing:?}");
}
