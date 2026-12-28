//! Expression emission: the per-AST-node converter for Ruby.
//!
//! `emit_expr` is the entry; `emit_node` dispatches on `ExprNode`. Helpers
//! for arrays, hashes, sends, blocks, literals, lvalues, patterns, and
//! match arms live here too.

use crate::diagnostic::DiagnosticKind;
use crate::expr::{Arm, Expr, ExprNode, LValue, Literal, Pattern};
use crate::ident::Symbol;
use crate::ty::Ty;

use super::shared::indent_lines;

use std::cell::{Cell, RefCell};

thread_local! {
    /// True while emitting the body of a CORE-CLASS REOPEN (`class
    /// String` in campfire's `lib/rails_ext/string.rb`, `class Integer`,
    /// …). Inside one, the `self.` receiver on a send that carries
    /// arguments is NOT cosmetic and must survive the elision below —
    /// see the comment there. Off everywhere else, so ordinary app and
    /// library bodies keep reading the way they always have.
    static IN_CORE_CLASS_REOPEN: Cell<bool> = const { Cell::new(false) };
    /// True while emitting the futamura whole-route box's own internal
    /// copy of the `ruby` target (`project::futamura_whole_route`). An
    /// include the analyzer could not resolve is guarded there
    /// (`include X if defined?(X)`) rather than written plain: the
    /// planner blocks only the routes that reach the including file, so
    /// the box must still LOAD when such a route is never served from
    /// it. The CLI's own `--target ruby` leaves this off and stays
    /// fail-loud — an app meant to run on its own should not silently
    /// swallow a mixin it could not resolve.
    static FUTAMURA_BOX: Cell<bool> = const { Cell::new(false) };
    /// True while emitting a CRuby or JRuby tree, whose interpreters run
    /// a body statement where the source has it (`expr::BODY_STATEMENT`)
    /// and have singleton classes (`expr::SINGLETON_BODY`). Off for the
    /// Spinel tree, which keeps those constants on the class and drops
    /// the statements.
    static BODY_STATEMENTS: Cell<bool> = const { Cell::new(false) };
    /// True while emitting a Spinel application tree (`BuildTarget::Spinel` or
    /// direct `emit_spinel`). Off for CRuby/JRuby trees (where `BODY_STATEMENTS`
    /// is set) and off for standalone expression round-trip emission
    /// (`roundhouse-ast --round-trip`).
    static SPINEL_APP_EMIT: Cell<bool> = const { Cell::new(false) };
    /// Direct, locked unknown-gem namespaces admitted by the Ruby project
    /// emitter. Other targets retain their constant refusal.
    static EXTERNAL_GEM_NAMESPACES: RefCell<std::collections::BTreeSet<String>> = const {
        RefCell::new(std::collections::BTreeSet::new())
    };
    /// The same namespaces as a hash index with a per-detail memo, so the
    /// per-constant check is not a scan of every namespace.
    static EXTERNAL_ROOT_INDEX: RefCell<crate::gems::ExternalRootIndex> = RefCell::new(crate::gems::ExternalRootIndex::default());
    /// `gems::statically_resolved_external_includes` of the app being
    /// emitted, computed once with the namespaces above: it scans every
    /// class, and asked per class it was most of Mastodon's emit.
    static EXTERNAL_INCLUDES: RefCell<std::collections::BTreeMap<String, Vec<String>>> = const {
        RefCell::new(std::collections::BTreeMap::new())
    };
    /// The emitted path (relative to the output root) of the file being
    /// rendered. A `SOURCE_FILE_PATH` literal anchors on it; `None`
    /// outside a per-file emit, where the literal is written as is.
    static EMITTED_FILE: RefCell<Option<std::path::PathBuf>> =
        const { RefCell::new(None) };
}

/// The emit settings above as this thread holds them, for a worker that
/// renders on another thread (`par_render`).
#[derive(Clone)]
pub(super) struct Settings {
    core_class_reopen: bool,
    futamura_box: bool,
    body_statements: bool,
    spinel_app_emit: bool,
    external_gem_namespaces: std::collections::BTreeSet<String>,
    external_includes: std::collections::BTreeMap<String, Vec<String>>,
    emitted_file: Option<std::path::PathBuf>,
}

impl Settings {
    pub(super) fn capture() -> Self {
        Settings {
            core_class_reopen: IN_CORE_CLASS_REOPEN.with(Cell::get),
            futamura_box: FUTAMURA_BOX.with(Cell::get),
            body_statements: BODY_STATEMENTS.with(Cell::get),
            spinel_app_emit: SPINEL_APP_EMIT.with(Cell::get),
            external_gem_namespaces: EXTERNAL_GEM_NAMESPACES.with(|c| c.borrow().clone()),
            external_includes: EXTERNAL_INCLUDES.with(|c| c.borrow().clone()),
            emitted_file: EMITTED_FILE.with(|c| c.borrow().clone()),
        }
    }

    /// Hold these settings on this thread, for good: a worker thread ends
    /// with its work.
    pub(super) fn install(&self) {
        IN_CORE_CLASS_REOPEN.with(|c| c.set(self.core_class_reopen));
        FUTAMURA_BOX.with(|c| c.set(self.futamura_box));
        BODY_STATEMENTS.with(|c| c.set(self.body_statements));
        SPINEL_APP_EMIT.with(|c| c.set(self.spinel_app_emit));
        EXTERNAL_GEM_NAMESPACES.with(|c| *c.borrow_mut() = self.external_gem_namespaces.clone());
        EXTERNAL_ROOT_INDEX.with(|c| *c.borrow_mut() = crate::gems::ExternalRootIndex::new(&self.external_gem_namespaces));
        EXTERNAL_INCLUDES.with(|c| *c.borrow_mut() = self.external_includes.clone());
        EMITTED_FILE.with(|c| *c.borrow_mut() = self.emitted_file.clone());
    }
}

/// Run `f` while emitting the file that lands at `out_path` (relative
/// to the output root), restoring the previous setting after.
pub(super) fn with_emitted_file<R>(out_path: &std::path::Path, f: impl FnOnce() -> R) -> R {
    let prev = EMITTED_FILE.with(|c| c.replace(Some(out_path.to_path_buf())));
    let r = f();
    EMITTED_FILE.with(|c| *c.borrow_mut() = prev);
    r
}

/// `__FILE__` / `__dir__` from a source file the Ruby family emits
/// elsewhere. Ruby answers the loaded file's absolute path, so this is
/// the source's app-relative path resolved from the emitted file's own
/// directory: `app/models/loader.rb` carrying
/// `lib/x/loader.rb` writes
/// `File.expand_path("../../lib/x/loader.rb", __dir__)`.
/// The app root maps to the output root, so walks up from `__FILE__`
/// land on the files carried there, whatever the process's cwd.
fn source_file_path(e: &Expr) -> Option<String> {
    if e.decisions & crate::expr::SOURCE_FILE_PATH == 0 {
        return None;
    }
    let ExprNode::Lit { value: Literal::Str { value } } = &*e.node else { return None };
    if std::path::Path::new(value).is_absolute() {
        return None;
    }
    let out = EMITTED_FILE.with(|c| c.borrow().clone())?;
    let ups = out.parent().map_or(0, |d| d.components().count());
    let rel = format!("{}{}", "../".repeat(ups), value);
    Some(format!(
        "File.expand_path({}, __dir__)",
        emit_node(&ExprNode::Lit { value: Literal::Str { value: rel } })
    ))
}

fn is_source_file_rb(e: &Expr) -> bool {
    e.decisions & crate::expr::SOURCE_FILE_PATH != 0
        && matches!(&*e.node, ExprNode::Lit { value: Literal::Str { value } } if value.ends_with(".rb"))
}

fn is_runtime_path_read(e: &Expr) -> bool {
    matches!(
        &*e.node,
        ExprNode::Send { recv: Some(_), method, args, block: None, .. }
            if args.is_empty() && matches!(method.as_str(), "path" | "absolute_path")
    )
}

/// Top-level rest multi-write (`a, = rhs`, `a, *b = rhs`) desugars to
/// `__mw_N = rhs; a = __mw_N[0]; ...; __mw_N` (possibly flattened into a
/// larger `Seq`). In Ruby, a `nil` or non-Array RHS coerces via
/// `Array.try_convert` (or wraps as `[rhs]`) rather than raising
/// `NoMethodError: undefined method '[]' for nil`.
/// Rewrite each top-level `__mw_*` run in a `Seq` to coerce through a
/// fresh `__rh_ma_<tmp>` while keeping the trailing `__mw_N` value equal
/// to the original RHS.
fn emit_coerced_rest_multi_write(exprs: &[Expr]) -> Option<String> {
    fn is_uncoerced_mw_start(exprs: &[Expr], i: usize) -> Option<Symbol> {
        let ExprNode::Assign { target: LValue::Var { name: tmp, .. }, value } = &*exprs[i].node else {
            return None;
        };
        if !tmp.as_str().starts_with("__mw_") {
            return None;
        }
        // An explicit Array literal (`a, *b, c = [1, 2, 3, 4]`) is already an
        // Array and needs no runtime coercion (which also preserves IR
        // round-trip stability on literal rest multi-writes).
        if matches!(&*value.node, ExprNode::Array { .. }) {
            return None;
        }
        // Nested rest desugar already emits `__mc_<stem> = Array.try_convert(__mw_<stem>)`.
        if exprs.get(i + 1).is_some_and(|next| {
            matches!(&*next.node, ExprNode::Assign { target: LValue::Var { name, .. }, .. } if name.as_str().starts_with("__mc_"))
        }) {
            return None;
        }
        // Only treat as a top-level rest multi-write when the following
        // statement indexes `tmp` as an array (`__mw_N[0]`, `__mw_N.drop(k)`,
        // `__mw_N.length`). Named-capture regex matches (`/(?<word>foo)/ =~ s`)
        // also bind a `__mw_N` MatchData temporary, but read it via `tmp[:word]`
        // and `tmp.begin(0)` — never integer indexing or array methods.
        let next = exprs.get(i + 1)?;
        if is_rest_mw_read(next, tmp) && !is_match_data_read(next, tmp) {
            Some(tmp.clone())
        } else {
            None
        }
    }

    fn is_rest_mw_read(e: &Expr, target: &Symbol) -> bool {
        let mut found = matches!(
            &*e.node,
            ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                if matches!(&*r.node, ExprNode::Var { name, .. } if name == target)
                    && ((method.as_str() == "[]"
                        && matches!(args.first().map(|a| &*a.node), Some(ExprNode::Lit { value: Literal::Int { .. } })))
                        || matches!(method.as_str(), "drop" | "length"))
        );
        if !found {
            e.node.for_each_child(&mut |c| {
                if !found && is_rest_mw_read(c, target) {
                    found = true;
                }
            });
        }
        found
    }

    fn is_match_data_read(e: &Expr, target: &Symbol) -> bool {
        let mut found = matches!(
            &*e.node,
            ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                if matches!(&*r.node, ExprNode::Var { name, .. } if name == target)
                    && ((method.as_str() == "[]"
                        && matches!(args.first().map(|a| &*a.node), Some(ExprNode::Lit { value: Literal::Sym { .. } })))
                        || method.as_str() == "begin")
        );
        if !found {
            e.node.for_each_child(&mut |c| {
                if !found && is_match_data_read(c, target) {
                    found = true;
                }
            });
        }
        found
    }

    fn expr_mentions_var(e: &Expr, target: &Symbol) -> bool {
        let mut found = matches!(&*e.node, ExprNode::Var { name, .. } if name == target);
        if !found {
            match &*e.node {
                ExprNode::Assign { target: lv, .. } | ExprNode::OpAssign { target: lv, .. } => {
                    found = lvalue_mentions_var(lv, target);
                }
                ExprNode::MultiAssign { targets, .. } => {
                    found = targets.iter().any(|lv| lvalue_mentions_var(lv, target));
                }
                _ => {}
            }
        }
        if !found {
            e.node.for_each_child(&mut |c| {
                if !found && expr_mentions_var(c, target) {
                    found = true;
                }
            });
        }
        found
    }

    fn lvalue_mentions_var(lv: &LValue, target: &Symbol) -> bool {
        match lv {
            LValue::Index { recv, index } => expr_mentions_var(recv, target) || expr_mentions_var(index, target),
            LValue::Attr { recv, .. } => expr_mentions_var(recv, target),
            _ => false,
        }
    }

    fn replace_var(e: &mut Expr, from: &Symbol, to: &Symbol) -> bool {
        let mut changed = false;
        match &mut *e.node {
            ExprNode::Var { name, .. } if name == from => {
                *name = to.clone();
                changed = true;
            }
            ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => {
                changed |= replace_lvalue(target, from, to);
            }
            ExprNode::MultiAssign { targets, .. } => {
                for t in targets {
                    changed |= replace_lvalue(t, from, to);
                }
            }
            _ => {}
        }
        e.node.for_each_child_mut(&mut |c| {
            if replace_var(c, from, to) {
                changed = true;
            }
        });
        changed
    }

    fn replace_lvalue(lv: &mut LValue, from: &Symbol, to: &Symbol) -> bool {
        match lv {
            LValue::Index { recv, index } => {
                let a = replace_var(recv, from, to);
                let b = replace_var(index, from, to);
                a || b
            }
            LValue::Attr { recv, .. } => replace_var(recv, from, to),
            _ => false,
        }
    }

    if !(BODY_STATEMENTS.with(Cell::get) || SPINEL_APP_EMIT.with(Cell::get)) {
        return None;
    }

    if !(0..exprs.len()).any(|i| is_uncoerced_mw_start(exprs, i).is_some()) {
        return None;
    }

    let mut out = String::new();
    let last = exprs.len().saturating_sub(1);
    let mut first = true;
    let mut i = 0;
    while i < exprs.len() {
        let e = &exprs[i];
        if i < last && crate::expr::is_self_binding(e) {
            i += 1;
            continue;
        }
        if !first {
            out.push('\n');
            if e.leading_blank_line {
                out.push('\n');
            }
            if let Some(m) = super::source_markers::marker_for(&e.span) {
                out.push_str(&m);
                out.push('\n');
            }
        }
        first = false;
        if let Some(tmp) = is_uncoerced_mw_start(exprs, i) {
            let mc = format!("__rh_mc_{}", tmp.as_str());
            let ma = Symbol::from(format!("__rh_ma_{}", tmp.as_str()));
            out.push_str(&emit_expr(e));
            out.push('\n');
            out.push_str(&format!(
                "{mc} = Array.try_convert({t})\n{ma_s} = {mc}.nil? ? [{t}] : {mc}",
                t = tmp.as_str(),
                ma_s = ma.as_str()
            ));
            i += 1;
            while i < exprs.len() {
                if matches!(&*exprs[i].node, ExprNode::Var { name, .. } if name == &tmp) {
                    out.push('\n');
                    out.push_str(&emit_expr(&exprs[i]));
                    i += 1;
                    break;
                }
                if !expr_mentions_var(&exprs[i], &tmp) {
                    break;
                }
                let mut cloned = exprs[i].clone();
                replace_var(&mut cloned, &tmp, &ma);
                out.push('\n');
                out.push_str(&emit_expr(&cloned));
                i += 1;
            }
        } else {
            out.push_str(&emit_expr(e));
            i += 1;
        }
    }
    Some(out)
}

/// Run `f` while emitting a core-class reopen's body (or not). The
/// library emitter wraps each file, restoring the previous setting
/// after — nested emits (a synthesized sibling rendered mid-file) do
/// not leak their answer to the enclosing one.
pub(super) fn with_core_class_reopen<R>(yes: bool, f: impl FnOnce() -> R) -> R {
    let prev = IN_CORE_CLASS_REOPEN.with(|c| c.replace(yes));
    let r = f();
    IN_CORE_CLASS_REOPEN.with(|c| c.set(prev));
    r
}

/// Run `f` while emitting futamura's internal `ruby` copy. See
/// `FUTAMURA_BOX`.
pub(crate) fn with_futamura_box<R>(f: impl FnOnce() -> R) -> R {
    let prev = FUTAMURA_BOX.with(|c| c.replace(true));
    let r = f();
    FUTAMURA_BOX.with(|c| c.set(prev));
    r
}

pub(crate) fn in_futamura_box() -> bool {
    FUTAMURA_BOX.with(Cell::get)
}

/// Run `f` while emitting a CRuby or JRuby tree. See `BODY_STATEMENTS`.
pub(crate) fn with_body_statements<R>(f: impl FnOnce() -> R) -> R {
    let prev = BODY_STATEMENTS.with(|c| c.replace(true));
    let r = f();
    BODY_STATEMENTS.with(|c| c.set(prev));
    r
}

pub(crate) fn carries_body_statements() -> bool {
    BODY_STATEMENTS.with(Cell::get)
}

/// Run `f` with `SPINEL_APP_EMIT` set to `yes`, restoring the previous value.
pub(crate) fn with_spinel_app_emit<R>(yes: bool, f: impl FnOnce() -> R) -> R {
    // Not a set after `f()`: a panic the test harness catches would leave the flag on for the thread's next emit.
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            SPINEL_APP_EMIT.with(|c| c.set(self.0));
        }
    }
    let _restore = Restore(SPINEL_APP_EMIT.with(|c| c.replace(yes)));
    f()
}

pub(crate) fn spinel_app_emit_enabled() -> bool {
    SPINEL_APP_EMIT.with(Cell::get) && !BODY_STATEMENTS.with(Cell::get)
}

pub(super) fn with_external_gem_namespaces<R>(
    namespaces: &std::collections::BTreeSet<String>,
    includes: std::collections::BTreeMap<String, Vec<String>>,
    f: impl FnOnce() -> R,
) -> R {
    let previous = EXTERNAL_GEM_NAMESPACES
        .with(|current| std::mem::replace(&mut *current.borrow_mut(), namespaces.clone()));
    let previous_index = EXTERNAL_ROOT_INDEX
        .with(|current| current.replace(crate::gems::ExternalRootIndex::new(namespaces)));
    let previous_includes = EXTERNAL_INCLUDES.with(|current| current.replace(includes));
    let result = f();
    EXTERNAL_ROOT_INDEX.with(|current| current.replace(previous_index));
    EXTERNAL_GEM_NAMESPACES.with(|current| {
        *current.borrow_mut() = previous;
    });
    EXTERNAL_INCLUDES.with(|current| current.replace(previous_includes));
    result
}

/// The literal requires that carry an external include (`detail` is its
/// "X includes unresolved Y" key), when the emit admitted them.
pub(super) fn external_include_features(detail: &str) -> Vec<String> {
    EXTERNAL_INCLUDES.with(|includes| includes.borrow().get(detail).cloned().unwrap_or_default())
}

pub(crate) fn external_gem_namespace_is_enabled(namespace: &str) -> bool {
    EXTERNAL_GEM_NAMESPACES.with(|namespaces| namespaces.borrow().contains(namespace))
}

/// Emit Ruby-family syntax while retaining diagnostics and typed primitive
/// semantics, including the no-block form of String#bytes with literal &nil.
pub fn emit_expr(e: &Expr) -> String {
    if is_locked_external_gem_constant(e) {
        return emit_node(&e.node);
    }
    // A constant of `X`'s `class << self` lives on its singleton class.
    if e.decisions & crate::expr::SINGLETON_CONSTANT_REF != 0
        && carries_body_statements()
        && let ExprNode::Const { path } = &*e.node
        && let [owner @ .., name] = &path[..]
        && !owner.is_empty()
    {
        return format!("{}.singleton_class::{}", emit_const_path(owner), name.as_str());
    }
    // `self.class::KINDS`, which ingest gave the analysis as `const_get`.
    if e.decisions & crate::expr::CONST_PATH != 0
        && let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*e.node
        && method.as_str() == "const_get"
        && let [arg] = args.as_slice()
        && let Some(name) = match &*arg.node {
            ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => Some(value.as_str().to_string()),
            ExprNode::Lit { value: crate::expr::Literal::Str { value } } => Some(value.clone()),
            _ => None,
        }
    {
        return format!("{}::{name}", emit_postfix_recv(r));
    }
    // A site a lowering replaced with a stub — `lower::object_extend`,
    // the arel `ColumnSpec::Named` placeholder — renders as the raise
    // the report describes, so the program fails THERE with the reason
    // rather than compiling a construct no target can run. Only the
    // `Unsupported` kind: an `IncompatibleBinop` the analyzer stamps is
    // left to Ruby itself, which raises at the same site on its own.
    if let Some(kind @ DiagnosticKind::Unsupported { .. }) = &e.diagnostic() {
        // This is an expression, including in a rescue list or a binary
        // operand. A bare command-style `raise` is not valid there.
        let stub = crate::emit::diagnostics::StubStyle::Raise
            .render(&crate::diagnostic::Diagnostic::stub_text(kind));
        return format!("({stub})");
    }
    if crate::emit::shared::string_bytes::materializes_array(e) {
        if let ExprNode::Send { recv, method, args, parenthesized, .. } = &*e.node {
            // Literal &nil supplies no block. Canonicalize it here so Spinel
            // takes the array-returning native bytes path too; arbitrary block
            // expressions retain their effects through the ordinary emitter.
            return emit_send_base(recv.as_ref(), method, args, *parenthesized);
        }
    }
    if let Some(path) = source_file_path(e) {
        return path;
    }
    if is_mutable_string_literal(e) {
        return format!("+{}", emit_node(&e.node));
    }
    // Set when `iso8601` was grounded. Scope-chain rebuilds the send
    // and can widen the receiver, so the type alone is not enough.
    if e.decisions & crate::expr::GROUNDED_TIME_FORMAT != 0 {
        if let ExprNode::Send { recv, method, args, parenthesized, block: None } = &*e.node {
            if method.as_str() == "to_rfc3339" && args.is_empty() {
                return emit_send_base(recv.as_ref(), &Symbol::from("iso8601"), args, *parenthesized);
            }
        }
    }
    if let ExprNode::Send { recv: None, method, args, block: None, .. } = &*e.node
        && args.is_empty()
        && e.decisions & crate::expr::WRITTEN_EMPTY_PARENS != 0
        && method.as_str().chars().next().is_some_and(|c| c.is_ascii_lowercase() || c == '_')
    {
        return format!("{method}()");
    }
    emit_node(&e.node)
}

fn is_locked_external_gem_constant(expr: &Expr) -> bool {
    let Some(DiagnosticKind::Unsupported {
        construct, detail, ..
    }) = &expr.diagnostic()
    else {
        return false;
    };
    if construct.as_str() != "constant" {
        return false;
    }
    EXTERNAL_ROOT_INDEX.with(|index| index.borrow_mut().names_any(detail))
}

/// A string literal ingested from `+"literal"`. Written back with its
/// `+`: spinel freezes a bare literal, and the source made this copy
/// because it mutates it.
fn is_mutable_string_literal(e: &Expr) -> bool {
    e.hint() == &Some(crate::expr::IrHint::MutableStringLiteral)
        && matches!(&*e.node, ExprNode::Lit { value: Literal::Str { .. } })
}

/// A receiver that a postfix form (`[i]`, `.attr = v`, `.method(:m)`)
/// follows directly. `+"a"[0]` is `+("a"[0])`: unary `+` binds looser
/// than both, so a `+"literal"` there keeps parentheses. The general
/// call path makes the same call through `recv_needs_parens`.
fn emit_postfix_recv(r: &Expr) -> String {
    let s = emit_expr(r);
    // `(@values ||= {})[key]` bare is `@values ||= {}[key]`: the index binds to the default.
    if recv_needs_parens(r) { format!("({s})") } else { s }
}

/// True when an If's else-branch carries no statements: an empty `Seq`
/// or `nil`. The two surface forms `if cond; expr; end` (no else) and
/// `expr if cond` (modifier) both rely on this predicate.
fn is_empty_branch(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Seq { exprs } if exprs.is_empty())
        || matches!(&*e.node, ExprNode::Lit { value: Literal::Nil })
}

/// True when any node in this expression tree assigns a variable —
/// `Assign`/`OpAssign`/`MultiAssign` at any depth. Used to keep an
/// `if` whose condition binds locals in statement form (see the If
/// arm in `emit_node`).
fn contains_assign(e: &Expr) -> bool {
    if matches!(
        &*e.node,
        ExprNode::Assign { .. }
            | ExprNode::OpAssign { .. }
            | ExprNode::MultiAssign { .. }
            | ExprNode::Let { .. }
    ) {
        return true;
    }
    let mut names = Vec::new();
    match &*e.node {
        ExprNode::MatchPredicate { pattern, .. } | ExprNode::MatchRequired { pattern, .. } => {
            pattern.bound_names(&mut names);
        }
        ExprNode::CaseMatch { arms, .. } => {
            for arm in arms { arm.pattern.bound_names(&mut names); }
        }
        _ => {}
    }
    if !names.is_empty() { return true; }
    let mut found = false;
    e.node.for_each_child(&mut |c| {
        if !found && contains_assign(c) {
            found = true;
        }
    });
    found
}

fn emit_node(n: &ExprNode) -> String {
    match n {
        ExprNode::Lit { value } => emit_literal(value),
        ExprNode::Var { name, .. } => emit_local_read(name.as_str()),
        ExprNode::Ivar { name } => format!("@{name}"),
        ExprNode::SelfRef => "self".to_string(),
        ExprNode::Const { path } => emit_const_path(path),
        ExprNode::Hash { entries, kwargs } => emit_hash(entries, *kwargs),
        ExprNode::Array { elements, style } => emit_array(elements, style),
        ExprNode::StringInterp { parts } => emit_string_interp(parts),
        ExprNode::BoolOp { op, surface, left, right } => {
            emit_bool_op(*op, *surface, left, right)
        }
        // The value as an argument would be: `x = (a if c)`, not the
        // trailing modifier `x = a if c`, which skips the assignment.
        ExprNode::Let { name, value, body, .. } => {
            format!("{name} = {}\n{}", emit_arg(value), emit_expr(body))
        }
        ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, body, .. } => {
            let mut ps = lambda_params(params, extra_params, rest_param.as_ref());
            if let Some(b) = block_param { ps.push(format!("&{b}")); }
            if ps.is_empty() && block_locals.is_empty() {
                format!("-> {{ {} }}", emit_expr(body))
            } else {
                format!("->({}) {{ {} }}", with_block_locals(ps, block_locals), emit_expr(body))
            }
        }
        // `method(:name)` / `recv.method(:name)` — verbatim. Spinel
        // supports `Method` objects natively (see
        // `~/working/spinel/README.md`'s block-methods list and
        // `docs/limitations.md`'s `obj.method(:m)` coverage), so this
        // is not an approximation: the emitted call is exactly the
        // Ruby source's own construct. In block-argument position
        // (`&method(:name)`), `emit_do_block`'s non-Lambda fallback
        // re-attaches this as `&` — see its doc comment.
        ExprNode::MethodRef { recv, name } => match recv {
            Some(r) => format!("{}.method(:{name})", emit_postfix_recv(r)),
            None => format!("method(:{name})"),
        },
        ExprNode::Apply { fun, args, block } => {
            let args_s: Vec<String> = args.iter().map(emit_arg).collect();
            let base = format!("{}.call({})", emit_expr(fun), args_s.join(", "));
            if let Some(b) = block { format!("{base} {{ {} }}", emit_expr(b)) } else { base }
        }
        ExprNode::Send { recv, method, args, block, parenthesized } => {
            // A brace block binds to the nearest call: after paren-less
            // arguments it is the last argument's block (`f a, b { }` is
            // `f(a, b { })`) or a syntax error (`f a, k: 1 { }`). The
            // call's own `{ }` block (`field :name, :string,
            // &:upcase`, ingested as `{ |x| x.upcase }`) takes the
            // arguments in parentheses.
            let brace = block.as_ref().is_some_and(|b| {
                matches!(&*b.node, ExprNode::Lambda { block_style: crate::expr::BlockStyle::Brace, .. })
                    // A lambda passed as the block is an argument, whichever way its body is written.
                    || b.hint() == &Some(crate::expr::IrHint::StrictLambdaBlock)
            });
            // `self.[](key, &blk)` (Hashie's `method_missing`): the bracket form takes no block, so a call with one is
            // written as the method call it is.
            if let (Some(r), Some(b)) = (recv.as_ref(), block.as_ref())
                && method.as_str() == "[]"
            {
                let args_s: Vec<String> = args.iter().map(emit_arg).collect();
                let base = format!("{}.[]({})", emit_postfix_recv(r), args_s.join(", "));
                return emit_do_block(&base, b);
            }
            // A block (`RSA.new(pem) { passphrase }`) cannot follow the parenthesized `PKey.read` rewrite.
            if let (Some(r), Some(b)) = (recv.as_ref(), block.as_ref())
                && method.as_str() == "new"
                && matches!(&*r.node, ExprNode::Const { path }
                    if path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).eq(["OpenSSL", "PKey", "RSA"]))
            {
                let args_s: Vec<String> = args.iter().map(emit_arg).collect();
                let base = format!("{}.new({})", emit_postfix_recv(r), args_s.join(", "));
                return emit_do_block(&base, b);
            }
            let base = emit_send_base(recv.as_ref(), method, args, *parenthesized || (brace && !args.is_empty()));
            match block {
                None => base,
                Some(b) => emit_do_block(&base, b),
            }
        }
        ExprNode::If { cond, then_branch, else_branch } => {
            // Empty `else` branch — render without the else clause. If the
            // then-branch is also a single short expression, prefer the
            // modifier form `expr if cond` (matches the surface form
            // synthesized lowerings expect, e.g. controller before-action
            // dispatch). Empty here means `Seq{[]}` or `Lit::Nil`, the two
            // shapes lowerings produce for "no-op."
            // `emit_arg` parenthesizes a trailing-modifier condition
            // (`if (x rescue false)`) so the modifier binds to the cond,
            // not the whole `if`.
            let cond_s = emit_arg(cond);
            let then_s = emit_expr(then_branch);
            let else_empty = is_empty_branch(else_branch);
            // A condition that ASSIGNS a local read by the then-branch
            // must keep statement form: Ruby decides local-vs-method at
            // parse time by lexical position, so in `@user = user if
            // (user = …)` the body's `user` sits before the assignment
            // and parses as a method call (NameError at runtime).
            // Statement form keeps the assignment lexically first.
            // Conservative: any Assign in the cond forces statement form.
            if else_empty
                && !matches!(&*then_branch.node, ExprNode::Seq { .. })
                && !then_s.contains('\n')
                && !contains_assign(cond)
                && !renders_as_trailing_modifier(then_branch)
            {
                format!("{then_s} if {cond_s}")
            } else if else_empty {
                format!("if {cond_s}\n{}\nend", indent_lines(&then_s, 1))
            } else {
                let mut out = format!("if {cond_s}\n{}\n", indent_lines(&then_s, 1));
                let mut cur: &Expr = else_branch;
                loop {
                    if let ExprNode::If { cond: ec, then_branch: et, else_branch: ee } = &*cur.node
                        && super::source_markers::marker_for(&cur.span).is_none()
                    {
                        let ec_s = emit_arg(ec);
                        let et_s = emit_expr(et);
                        out.push_str(&format!("elsif {ec_s}\n{}\n", indent_lines(&et_s, 1)));
                        if is_empty_branch(ee) {
                            break;
                        }
                        cur = ee;
                    } else {
                        out.push_str(&format!("else\n{}\n", indent_lines(&emit_expr(cur), 1)));
                        break;
                    }
                }
                out.push_str("end");
                out
            }
        }
        ExprNode::Case { scrutinee, arms } => {
            let mut s = format!("case {}\n", emit_arg(scrutinee));
            for arm in arms {
                s.push_str(&emit_arm(arm));
            }
            s.push_str("end");
            s
        }
        // No explicit `else … raise` needed: CRuby's own `case/in`
        // already raises `NoMatchingPatternError` on an unmatched
        // scrutinee when there's no `else` clause, which is exactly
        // the semantics `else_body: None` means in this IR.
        ExprNode::CaseMatch { scrutinee, arms, else_body } => {
            let mut s = format!("case {}\n", emit_arg(scrutinee));
            for arm in arms {
                s.push_str(&emit_match_arm(arm));
            }
            if let Some(eb) = else_body {
                s.push_str("else\n");
                s.push_str(&indent_lines(&emit_expr(eb), 1));
                s.push('\n');
            }
            s.push_str("end");
            s
        }
        ExprNode::MatchPredicate { value, pattern } => {
            // `in` binds below assignment and boolean operators. Protect
            // both the subject and the match when embedded in another expression.
            format!("(({}) in {})", emit_expr(value), emit_match_pattern(pattern))
        }
        ExprNode::MatchRequired { value, pattern } => {
            format!("(({}) => {})", emit_expr(value), emit_match_pattern(pattern))
        }
        ExprNode::Seq { exprs } => {
            if BODY_STATEMENTS.get()
                && let Some(coerced) = emit_coerced_rest_multi_write(exprs)
            {
                return coerced;
            }
            let mut out = String::new();
            let last = exprs.len().saturating_sub(1);
            let mut first = true;
            for (i, e) in exprs.iter().enumerate() {
                // A self binding whose value nothing reads only informs
                // the typer: a `#: self as T` comment never runs, and a
                // `T.bind` keeps just its value, `self`, as `T.cast` does.
                if i < last && crate::expr::is_self_binding(e) {
                    continue;
                }
                if !first {
                    out.push('\n');
                    if e.leading_blank_line {
                        out.push('\n');
                    }
                    // Not before the first: a value-site Seq renders as
                    // `(a\nb)`, and the marker must start its line. The
                    // enclosing statement's or def's marker covers it.
                    if let Some(m) = super::source_markers::marker_for(&e.span) {
                        out.push_str(&m);
                        out.push('\n');
                    }
                }
                first = false;
                out.push_str(&emit_expr(e));
            }
            out
        }
        ExprNode::Assign { target, value } => {
            // Multi-stmt Seq as RHS (mattr/cattr block defaults) must
            // group so the assign value is the last expression — bare
            // newlines end the statement after the first line.
            let rhs = emit_expr(value);
            // `x = (y if c)`: bare, `x = y if c` assigns only when `c`
            // holds, where the `if` without an else gives nil.
            let rhs = if is_multi_seq(value)
                || assigns_as_modifier_if(value)
                || is_word_bool_op(value)
                || matches!(&*value.node, ExprNode::Let { .. })
            {
                format!("({rhs})")
            } else {
                rhs
            };
            format!("{} = {}", emit_lvalue(target), rhs)
        }
        // Native Ruby compound assignment — `target ||= value`,
        // `target += value`, etc. Preserves source short-circuit
        // semantics (and Rails dirty-tracking on `||=`).
        ExprNode::OpAssign { target, op, value } => {
            // `x ||= (y if c)`, every form below: bare, the modifier
            // guards the assignment.
            let rhs = emit_expr(value);
            let rhs = if is_multi_seq(value)
                || assigns_as_modifier_if(value)
                || is_word_bool_op(value)
                || matches!(&*value.node, ExprNode::Let { .. })
            {
                format!("({rhs})")
            } else {
                rhs
            };
            // `ENV[k] ||= v`: spinel models ENV only as a call receiver,
            // and an op-assign target reads it as a value. Expand to the
            // read-then-write Ruby defines it as.
            if let LValue::Index { recv, index } = target {
                // Only duplicate a literal key. A computed key must retain
                // Ruby's native single-evaluation compound assignment.
                if matches!(&*index.node, ExprNode::Lit { value: Literal::Str { .. } })
                    && matches!(&*recv.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "ENV") {
                    let k = emit_expr(index);
                    let v = rhs.clone();
                    let infix = op.as_ruby().trim_end_matches('=');
                    return match infix {
                        "||" | "&&" => format!("(ENV[{k}] {infix} (ENV[{k}] = {v}))"),
                        _ => format!("ENV[{k}] = ENV[{k}] {infix} {v}"),
                    };
                }
            }
            // Attr-target arithmetic compounds (`node.string_content +=
            // user`) desugar to read-op-write: spinel AOT rejects the
            // compound form on a method attr, and arithmetic ops have no
            // short-circuit to preserve (the IR contract explicitly
            // allows free desugar; `||=`/`&&=` keep their native form).
            // Only when the receiver is a pure read — evaluating it
            // twice must be side-effect-free.
            if let (crate::expr::LValue::Attr { recv, name }, false) = (
                target,
                matches!(op, crate::expr::OpAssignOp::OrOr | crate::expr::OpAssignOp::AndAnd),
            ) {
                if matches!(
                    &*recv.node,
                    ExprNode::Var { .. } | ExprNode::Ivar { .. } | ExprNode::SelfRef
                        | ExprNode::Const { .. }
                ) {
                    let r = emit_expr(recv);
                    let infix = op.as_ruby().trim_end_matches('=');
                    return format!("{r}.{name} = {r}.{name} {infix} {rhs}");
                }
            }
            format!("{} {} {}", emit_lvalue(target), op.as_ruby(), rhs)
        }
        ExprNode::Yield { args } => {
            let args_s: Vec<String> = args.iter().map(emit_arg).collect();
            // Parenthesized: `html << yield x` does not parse bare.
            if args_s.is_empty() { "yield".to_string() } else { format!("yield({})", args_s.join(", ")) }
        }
        ExprNode::Raise { value } => format!("raise {}", emit_expr(value)),
        ExprNode::RescueModifier { expr, fallback } => {
            // Bare, `a` newline `b rescue nil` rescues `b` alone, and an assignment takes `a`.
            let side = |e: &Expr| if is_multi_seq(e) { format!("({})", emit_expr(e)) } else { emit_expr(e) };
            format!("{} rescue {}", side(expr), side(fallback))
        }
        ExprNode::Return { value } => {
            // `return nil` round-trips as bare `return` for source fidelity.
            if matches!(&*value.node, ExprNode::Lit { value: crate::expr::Literal::Nil }) {
                "return".to_string()
            } else if matches!(
                &*value.node,
                ExprNode::If { .. } | ExprNode::Case { .. } | ExprNode::RescueModifier { .. }
            ) {
                // `return if c … else … end` re-parses as a modifier `if`
                // guarding a bare `return`, and the `else` is then a
                // syntax error. Parenthesize the value.
                format!("return ({})", emit_expr(value))
            } else {
                format!("return {}", paren_multiline(emit_expr(value)))
            }
        }
        ExprNode::Super { args, block } => {
            let base = match args {
                None => "super".to_string(),
                Some(args) => {
                    let args_s: Vec<String> = args.iter().map(emit_keyword_forward_arg).collect();
                    format!("super({})", args_s.join(", "))
                }
            };
            match block {
                None => base,
                Some(b) => emit_do_block(&base, b),
            }
        }
        ExprNode::Next { value } => match value {
            None => "next".to_string(),
            Some(v) => format!("next {}", paren_multiline(emit_expr(v))),
        },
        ExprNode::Break { value } => match value {
            None => "break".to_string(),
            Some(v) => format!("break {}", paren_multiline(emit_expr(v))),
        },
        ExprNode::Retry => "retry".to_string(),
        ExprNode::Redo => "redo".to_string(),
        // `*(handles unless ready)`: bare, a modifier operand ends the
        // element (`[*handles unless ready, x]` does not parse) or binds
        // the whole enclosing statement; a command operand takes the
        // following elements as its arguments.
        ExprNode::Splat { value } => {
            if renders_open_ended(value) {
                format!("*({})", emit_expr(value))
            } else {
                format!("*{}", emit_arg(value))
            }
        }
        ExprNode::ForwardArgs => "...".to_string(),
        ExprNode::ForwardKeywords => "**".to_string(),
        ExprNode::ForwardKeywordsWithPairs { entries } => {
            let pairs = emit_hash(entries, true);
            if pairs.is_empty() {
                "**".to_string()
            } else {
                format!("{pairs}, **")
            }
        }
        ExprNode::Defined { operand } => format!("defined?({})", emit_expr(operand)),
        ExprNode::KeywordSplat { value } => format!("**{}", paren_multiline(emit_arg(value))),
        ExprNode::MultiAssign { targets, value } => {
            let lhs: Vec<String> = targets.iter().map(emit_lvalue).collect();
            let rhs = emit_expr(value);
            // Group multi-statement Seq / Let / modifier-if / word-bool RHS
            // identically to Assign: bare newlines otherwise assign the first
            // statement to the targets and discard the rest (e.g. `a, b = Current.set(...) { ... }`).
            let rhs = if is_multi_seq(value)
                || assigns_as_modifier_if(value)
                || is_word_bool_op(value)
                || matches!(&*value.node, ExprNode::Let { .. })
            {
                format!("({rhs})")
            } else {
                rhs
            };
            if lhs.len() == 1 {
                format!("{}, = {rhs}", lhs[0])
            } else {
                format!("{} = {rhs}", lhs.join(", "))
            }
        }
        ExprNode::While { cond, body, until_form } => {
            let kw = if *until_form { "until" } else { "while" };
            // `emit_arg`, as the `if` arm does: a multiple assignment as the condition (`while (a, b = list.pop)`)
            // parses only in parentheses.
            format!(
                "{kw} {}\n{}\nend",
                emit_arg(cond),
                indent_lines(&emit_expr(body), 1),
            )
        }
        ExprNode::Range { begin, end, exclusive } => {
            let op = if *exclusive { "..." } else { ".." };
            let b = begin.as_ref().map(emit_expr).unwrap_or_default();
            let e = end.as_ref().map(emit_expr).unwrap_or_default();
            // Not bare: `days = from..` takes the next line as its end.
            if end.is_none() { format!("({b}{op})") } else { format!("{b}{op}{e}") }
        }
        ExprNode::BeginRescue { body, rescues, else_branch, ensure, implicit } => {
            let mut s = String::new();
            if !*implicit {
                s.push_str("begin\n");
            }
            s.push_str(&indent_lines(&emit_expr(body), 1));
            s.push('\n');
            for rc in rescues {
                s.push_str("rescue");
                if !rc.classes.is_empty() {
                    // A `raise` standing for a class that is not there (Ruby's NameError when the clause is tested) parses only in parentheses.
                    let cs: Vec<String> = rc
                        .classes
                        .iter()
                        .map(|c| match &*c.node {
                            ExprNode::Raise { .. } => format!("({})", emit_expr(c)),
                            _ => emit_expr(c),
                        })
                        .collect();
                    s.push(' ');
                    s.push_str(&cs.join(", "));
                }
                if let Some(name) = &rc.binding {
                    s.push_str(&format!(" => {name}"));
                }
                s.push('\n');
                s.push_str(&indent_lines(&emit_expr(&rc.body), 1));
                s.push('\n');
            }
            if let Some(eb) = else_branch {
                s.push_str("else\n");
                s.push_str(&indent_lines(&emit_expr(eb), 1));
                s.push('\n');
            }
            if let Some(en) = ensure {
                s.push_str("ensure\n");
                s.push_str(&indent_lines(&emit_expr(en), 1));
                s.push('\n');
            }
            if !*implicit {
                s.push_str("end");
            }
            s
        }
        // Cast: explicit IR coercion marker. Ruby is dynamic so we
        // don't need a runtime cast operator — but a downstream Ruby
        // consumer might be a type-narrowing compiler (spinel AOT)
        // that benefits from explicit per-use-site coercion calls.
        // When the target_ty is a primitive and value's body-typer ty
        // is poly (Untyped or a Union), emit an explicit Ruby
        // coercion call (`(value).to_s`, etc.). For a String value
        // this is identity; for a poly value flowing into a typed
        // slot the call narrows the result and lets spinel infer the
        // unboxed primitive at the use site without per-ivar RBS
        // annotations (spinel #651 was the canonical surfacing case).
        ExprNode::Cast { value, target_ty } => emit_cast(value, target_ty),
    }
}

/// Is this cast target a boolean slot? A NULLABLE boolean column types
/// as `Union{Bool, Nil}` rather than `Bool`, and the nil half is already
/// handled by the `row["c"].nil? ? nil : …` guard the hydration wraps
/// around the cast — so inside it the target is effectively `Bool`.
fn is_bool_target(ty: &crate::ty::Ty) -> bool {
    use crate::ty::Ty;
    match ty {
        Ty::Bool => true,
        Ty::Union { variants } => {
            variants.iter().any(|v| matches!(v, Ty::Bool))
                && variants.iter().all(|v| matches!(v, Ty::Bool | Ty::Nil))
        }
        _ => false,
    }
}

/// Translate an `ExprNode::Cast` to a Ruby expression.
///
/// Default: identity — Ruby is dynamic and doesn't need a runtime cast
/// operator at most positions. Specialization: when the target is a
/// primitive (`Str`/`Sym`/`Int`/`Float`) and the inner value's
/// body-typer ty is poly (`Untyped` or a `Union` over several variants),
/// emit an explicit Ruby coercion call (`(value).to_s` and friends).
/// This is a no-op semantically for already-narrow values (String#to_s
/// returns self, Integer#to_i returns self) but it surfaces the
/// narrowing intent in the emitted source — load-bearing for downstream
/// Ruby compilers (spinel AOT) that do per-use-site type narrowing.
fn emit_cast(value: &Expr, target_ty: &crate::ty::Ty) -> String {
    use crate::ty::Ty;
    let inner = emit_expr(value);
    // A Bool target is coerced even when the value is not poly, unlike
    // the narrowing casts. Those are semantic no-ops on an already-narrow
    // value (`String#to_s` is self), so they are skipped when the inner
    // value is not poly — and the row-hydration lookups this pass
    // rewrites carry no stamped type at all, so that gate would skip
    // them too. For a boolean, identity is not a no-op: it is the bug.
    // The Bool arm sits after `pure_read` so a nullable read keeps nil.
    let value_is_poly = matches!(
        value.ty.as_ref(),
        Some(Ty::Untyped) | Some(Ty::Union { .. })
    );
    if !value_is_poly && !is_bool_target(target_ty) {
        return inner;
    }
    // NIL-SAFE coercion for pure reads (Var/Ivar — no double-eval
    // hazard): `nil.to_i` is 0 and `nil.to_s` is "", which destroys
    // SQL NULL on the typed-slot hydration path (`self[:col]=`) —
    // `group_by(&:fk)[nil]` finds no roots, `banned_at?` is true for
    // everyone. Rails keeps nil nil; so do we. Ternary + `.nil?`
    // rather than `&.` — the spinel AOT consumer of this emit has no
    // proven safe-nav support. Effectful operands keep the plain
    // coercion (legacy behavior) rather than risk double evaluation.
    // What counts as re-evaluable: a name, plus the two shapes the two
    // hydration paths actually read a column through — `row["col"]` on
    // the raw-hash path and `row.col` on the typed-row path. Both are
    // side-effect-free lookups off a local, so evaluating twice costs a
    // second lookup and nothing else. This has to cover them, because a
    // NILABLE target now reaches a coercion arm (see the match below)
    // and `nil.to_i` is 0 — the exact NULL-destroying shape the guard
    // above exists to prevent. Widening the arms without widening this
    // set collapsed lobsters' /u from 292KB to 3KB: `invited_by_user_id`
    // read 0 instead of nil, so `group_by(&:fk)[nil]` found no roots
    // and the whole invite tree rendered empty.
    // A NILABLE target extends the re-evaluable set to the two shapes
    // the hydration paths read a column through — `row["col"]` and
    // `row.col`, both side-effect-free lookups off a local. It has to,
    // because such a target now reaches a coercion arm (see the match
    // below) and `nil.to_i` is 0, the exact NULL-destroying shape the
    // guard exists to prevent. Non-nilable targets keep the original,
    // narrower set: nothing there can be nil, and widening the guard
    // for them wrapped `karma` — declared `null: false` — in a ternary
    // that could assign nil into a slot the RBS pins `Integer`.
    let target_is_nilable = matches!(
        target_ty,
        Ty::Union { variants } if variants.iter().any(|v| matches!(v, Ty::Nil))
    );
    // BOTH arms gate on a nilable target, for the reason the paragraph
    // above gives for the second one: a guard exists to keep SQL NULL
    // alive, and a target that cannot be nil has no NULL to keep. The
    // Var/Ivar arm used to fire unconditionally, which is how `[]=`'s
    // `value` param — always a Var — wrapped EVERY column, including
    // `id`. That emitted `@id = (value).nil? ? nil : (value).to_i` into
    // a slot the RBS pins `Integer` and the runtime seeds `0`: a write
    // of the one value the design forbids. Unreachable (nothing calls
    // `self[:id] = nil`), and it still cost the representation —
    // spinel widens on the POSSIBILITY, so `@id` boxed to `sp_RbVal`
    // on every model in the corpus and every `--rbs` pin was dropped.
    // Dropping the guard is not a substitution either: `nil.to_i` is
    // already `0`, so the plain coercion produces the sentinel by
    // construction.
    let pure_read = match &*value.node {
        ExprNode::Var { .. } | ExprNode::Ivar { .. } => target_is_nilable,
        ExprNode::Send { recv: Some(r), method, args, block: None, .. } if target_is_nilable => {
            let recv_is_name = matches!(&*r.node, ExprNode::Var { .. } | ExprNode::Ivar { .. });
            let reader_or_lookup = args.is_empty()
                || (method.as_str() == "[]"
                    && args.iter().all(|a| matches!(&*a.node, ExprNode::Lit { .. })));
            recv_is_name && reader_or_lookup
        }
        _ => false,
    };
    // Boolean casts need the same nil guard as numeric/string casts:
    // their `to_s` would otherwise turn a nullable NULL into false.
    if is_bool_target(target_ty) {
        let cast = format!("![\"0\", \"\", \"false\"].include?(({inner}).to_s)");
        return if pure_read {
            format!("({inner}).nil? ? nil : ({cast})")
        } else {
            cast
        };
    }
    // `x&.to_s`, not `(x).nil? ? nil : (x).to_s`: the same value on every
    // Ruby, and the one spelling spinel types as a nullable primitive --
    // nil met with a String at a ternary is untyped there (spinel#4567),
    // while `&.` is a NULL-able `const char *`. The receiver is a name or
    // a one-hop read off a name (`pure_read`), so it needs no parentheses.
    let coerce = |m: &str| {
        if pure_read {
            format!("{inner}&.{m}")
        } else {
            format!("({inner}).{m}")
        }
    };
    // Peeled, so a NULLABLE column reaches its own arm. A nullable
    // scalar types `T | Nil`, which matched none of these and fell to
    // the identity arm below — the same hole `is_bool_target` already
    // peels around for `Bool | Nil`, left open for every other scalar.
    // NULL survives it: the hydration wraps this cast in its own
    // `.nil?` guard, and `coerce` adds a second one for pure reads.
    match target_ty.peel_nilable() {
        Ty::Str => coerce("to_s"),
        Ty::Sym => coerce("to_sym"),
        Ty::Int => coerce("to_i"),
        Ty::Float => coerce("to_f"),
        // Ruby has no `to_b`, which is why this arm was missing — but
        // the coercion is the load-bearing one on the row-hydration
        // path, and leaving it as identity is a correctness bug rather
        // than a missed narrowing.
        //
        // Adapters disagree about what a boolean column reads as: the
        // gem-backed shims give `true`/`false` or `1`/`0`, and spinel's
        // `Db.column_value` gives the `0`/`1` of the INTEGER storage
        // class (it used to give the STRING `"0"`, before storage-class
        // dispatch landed in runtime/spinel/db.rb — the string spelling
        // stays covered below because nothing guarantees a future
        // adapter won't reintroduce it). Assigning a raw `"0"` into a
        // slot the RBS pins `bool` makes it `true`, and lobsters'
        // `Rack::MiniProfiler.authorize_request if @user &&
        // @user.is_admin?` then fired for a user whose `is_admin` is 0,
        // taking the whole request down under spinel AOT.
        //
        // Compare the string form so one expression covers every
        // adapter: `false`/`0`/`"0"` are the false spellings, plus `""`
        // for an adapter that renders NULL-ish as empty. Single
        // evaluation of `inner` — this runs per row per boolean column.
        // NULL is already handled by the nil guard the hydration wraps
        // around this cast, so no nil check is needed here.
        _ => inner,
    }
}

/// Whether `emit_safe_nav` writes the pair as a named `a&.b` call.
fn is_written_safe_nav(left: &Expr, right: &Expr) -> bool {
    matches!(&*right.node, ExprNode::Send { recv: Some(recv), method, .. }
        if recv.node == left.node && method.as_str().starts_with(|c: char| c.is_alphabetic() || c == '_'))
}

fn emit_safe_nav(left: &Expr, right: &Expr) -> Option<String> {
    let ExprNode::Send { recv: Some(recv), method, args, block, .. } = &*right.node else { return None };
    if recv.node != left.node {
        return None;
    }
    let name = method.as_str();
    let receiver = emit_expr(left);
    if name.starts_with(|c: char| c.is_alphabetic() || c == '_') {
        let call = emit_expr(right);
        return Some(format!("{receiver}&.{}", call.strip_prefix(&receiver)?.strip_prefix('.')?));
    }
    if block.is_some() {
        return None;
    }
    // Not infix: an operator is `a&.[](0)` after `&.`.
    let args = args.iter().map(emit_keyword_forward_arg).collect::<Vec<_>>().join(", ");
    Some(if args.is_empty() { format!("{receiver}&.{name}") } else { format!("{receiver}&.{name}({args})") })
}

fn emit_bool_op(
    op: crate::expr::BoolOpKind,
    surface: crate::expr::BoolOpSurface,
    left: &Expr,
    right: &Expr,
) -> String {
    use crate::expr::{BoolOpKind, BoolOpSurface};
    if surface == BoolOpSurface::SafeNav && let Some(text) = emit_safe_nav(left, right) {
        return text;
    }
    let op_s = match (op, surface) {
        (BoolOpKind::Or, BoolOpSurface::Symbol | BoolOpSurface::SafeNav) => "||",
        (BoolOpKind::Or, BoolOpSurface::Word) => "or",
        (BoolOpKind::And, BoolOpSurface::Symbol | BoolOpSurface::SafeNav) => "&&",
        (BoolOpKind::And, BoolOpSurface::Word) => "and",
    };
    format!(
        "{} {} {}",
        emit_bool_op_operand(left, op, surface),
        op_s,
        emit_bool_op_operand(right, op, surface),
    )
}

/// Ruby boolean-operator precedence: `&&` binds tighter than `||`, and
/// the word forms `and`/`or` are equal to each other and lower than both
/// symbolic forms. Higher number = binds tighter.
fn bool_op_prec(op: crate::expr::BoolOpKind, surface: crate::expr::BoolOpSurface) -> u8 {
    use crate::expr::{BoolOpKind, BoolOpSurface};
    match (op, surface) {
        (BoolOpKind::And, BoolOpSurface::Symbol | BoolOpSurface::SafeNav) => 3, // &&
        (BoolOpKind::Or, BoolOpSurface::Symbol | BoolOpSurface::SafeNav) => 2,  // ||
        (_, BoolOpSurface::Word) => 1,                 // and / or (equal precedence)
    }
}

/// Emit a `BoolOp` operand, wrapping a nested `BoolOp` child in parens
/// when omitting them would re-associate the tree. The grouping is in the
/// AST, not the surface text, so `And(user, Or(a, b))` must come out as
/// `user && (a || b)` — without the parens Ruby's tighter-binding `&&`
/// re-parses it as `(user && a) || b`, a different (and crash-prone)
/// expression. Parens are added when the child binds looser than the
/// parent, or when two equal-precedence word operators (`and`/`or`)
/// differ. Same-operator chains (`a || b || c`) stay paren-free —
/// boolean operators are truth-associative, so re-grouping is harmless.
fn emit_bool_op_operand(
    child: &Expr,
    parent_op: crate::expr::BoolOpKind,
    parent_surface: crate::expr::BoolOpSurface,
) -> String {
    let s = emit_expr(child);
    match &*child.node {
        // Not by precedence: `(a&.foo 1) || b` without them hands `1 || b` to `foo`.
        ExprNode::BoolOp { surface: crate::expr::BoolOpSurface::SafeNav, .. } if renders_open_ended(child) => return format!("({s})"),
        ExprNode::BoolOp { op, surface, .. } => {
            let child_prec = bool_op_prec(*op, *surface);
            let parent_prec = bool_op_prec(parent_op, parent_surface);
            if child_prec < parent_prec || (child_prec == parent_prec && *op != parent_op) {
                return format!("({s})");
            }
        }
        // Assignment binds looser than any boolean operator, so an
        // Assign operand must keep its parens: the guard idiom
        // `a && (user = find) && user.active?` re-parses without them
        // as `a && (user = (find && user.active?))` — evaluating
        // `user.active?` before `user` is bound (nil crash), then
        // binding `user` to a boolean.
        ExprNode::Assign { .. }
        | ExprNode::OpAssign { .. }
        | ExprNode::Let { .. } => {
            return format!("({s})");
        }
        ExprNode::Seq { exprs } if exprs.len() > 1 => {
            return format!("({s})");
        }
        // A command (`raise E`, `puts a, b`) or a method assignment
        // (`obj.x = v`, `h[k] = v`) takes everything after it as its
        // argument. As the right operand of `||`/`&&` a command does not
        // parse (`user || raise NotFound`); anywhere else either one
        // swallows what follows: `raise E || x` is `raise(E || x)`, and
        // `a && obj.x = 1 && b` is `a && (obj.x = (1 && b))`. `and`/`or`
        // bind looser than both, so their operands stay bare.
        _ if parent_surface != crate::expr::BoolOpSurface::Word
            && renders_open_ended(child) =>
        {
            return format!("({s})");
        }
        // `..`/`...` bind looser than `&&`/`||`: `r || a..b` is
        // `(r || a)..b`.
        ExprNode::Range { end: Some(_), .. } => {
            return format!("({s})");
        }
        // A CONDITIONAL AS AN OPERAND, same argument one construct over.
        // The modifier form binds looser than every boolean operator, so
        // `x.m if c || fallback` re-parses as `x.m if (c || fallback)` —
        // the `||` is swallowed INTO the condition and the whole
        // expression answers nil instead of the fallback. `lower::
        // try_guard` is what produced one: `s.try(:to_gid_param) || s`
        // became `s.to_gid_param if s.is_a?(…) || s`, which is campfire's
        // broadcast assertion reading a nil stream name.
        //
        // The multi-line `if/else/end` form has the same problem for the
        // same reason (`|| x` lands inside the else branch), and `case`
        // with it, so all three are wrapped rather than only the shape
        // that bit. `recv_needs_parens` makes the identical call for a
        // receiver.
        ExprNode::If { .. } | ExprNode::Case { .. } | ExprNode::RescueModifier { .. } => {
            return format!("({s})");
        }
        _ => {}
    }
    s
}

/// A command as a backtick literal. It takes a double-quoted String's
/// escapes, so the command's text is escaped as one, with a backtick in
/// the text escaped as well; an interpolated expression is emitted as
/// code, untouched (`%x{echo #{`printf hi`}}` keeps its inner literal).
fn emit_backtick_literal(arg: &Expr) -> Option<String> {
    match &*arg.node {
        ExprNode::Lit { value: Literal::Str { value } } => {
            let quoted = ruby_str_literal(value);
            let inner = quoted.strip_prefix('"').and_then(|q| q.strip_suffix('"'))?;
            Some(format!("`{}`", inner.replace('`', "\\`")))
        }
        ExprNode::StringInterp { parts } => Some(crate::emit::shared::interp::render(
            parts,
            &crate::emit::shared::interp::InterpDelims { open_quote: "`", close_quote: "`", expr_open: "#{", expr_close: "}" },
            emit_expr,
            |value| interp_text(value).replace('`', "\\`"),
        )),
        _ => None,
    }
}

/// A double-quoted String's text between interpolations, escaped.
fn interp_text(value: &str) -> String {
    let mut out = String::new();
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '#' => out.push_str("\\#"),
            c if c.is_control() => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            other => out.push(other),
        }
    }
    out
}

fn emit_string_interp(parts: &[crate::expr::InterpPart]) -> String {
    crate::emit::shared::interp::render(
        parts,
        &crate::emit::shared::interp::InterpDelims {
            open_quote: "\"",
            close_quote: "\"",
            expr_open: "#{",
            expr_close: "}",
        },
        emit_expr,
        interp_text,
    )
}

fn emit_array(elements: &[Expr], style: &crate::expr::ArrayStyle) -> String {
    use crate::expr::ArrayStyle;
    if matches!(style, ArrayStyle::PercentI | ArrayStyle::PercentW)
        && let Some(array) = emit_percent_array(elements, *style == ArrayStyle::PercentI)
    {
        return array;
    }
    let parts: Vec<String> = elements.iter().map(emit_arg).collect();
    if *style == ArrayStyle::BracketsSpaced && !parts.is_empty() {
        format!("[ {} ]", parts.join(", "))
    } else {
        format!("[{}]", parts.join(", "))
    }
}

/// Use element literals for interpolation and empty words. A newline in
/// a percent word would need a physical line break that later passes
/// could indent or discard as a require.
fn emit_percent_array(elements: &[Expr], symbols: bool) -> Option<String> {
    let mut words = Vec::with_capacity(elements.len());
    for e in elements {
        let word = match &*e.node {
            ExprNode::Lit { value: Literal::Sym { value } } if symbols => value.as_str(),
            ExprNode::Lit { value: Literal::Str { value } } if !symbols => value.as_str(),
            _ => return None,
        };
        if word.is_empty() || word.contains('\n') { return None; }
        words.push(word);
    }
    let special = |c| matches!(c, '\\' | '[' | ']' | ' ' | '\t' | '\r' | '\x0b' | '\x0c');
    // Keep %w's bare spelling where it reads back unchanged. Brackets
    // can balance across words and a backslash before ordinary text stays.
    let mut depth = 0;
    let bare = !symbols && words.iter().all(|word| {
        let mut chars = word.chars();
        while let Some(c) = chars.next() {
            match c {
                '[' => depth += 1,
                ']' if depth > 0 => depth -= 1,
                '\\' if chars.next().is_some_and(|next| !special(next)) => {}
                c if special(c) => return false,
                _ => {}
            }
        }
        true
    });
    if bare && depth == 0 {
        return Some(format!("%w[{}]", words.join(" ")));
    }
    let mut out = String::from(if symbols { "%i[" } else { "%w[" });
    for (i, word) in words.iter().enumerate() {
        if i > 0 { out.push(' '); }
        for c in word.chars() {
            if special(c) { out.push('\\'); }
            out.push(c);
        }
    }
    out.push(']');
    Some(out)
}

fn emit_hash(entries: &[(Expr, Expr)], kwargs: bool) -> String {
    let parts: Vec<String> = entries
        .iter()
        .map(|(k, v)| {
            // Rails-idiomatic shorthand `key: value` when key is a symbol
            // literal. Bare shorthand requires a simple identifier; symbols
            // with special characters (e.g. `"turbo_confirm"`, `"text-sm"`)
            // use the quoted-key form `"name": value`. Rocket `k => v`
            // falls through for non-symbol keys.
            // Values go through `emit_arg`: a modifier-if value
            // (`open: true if cond`, often from a `cond ? x : nil` ternary)
            // needs the same parenthesization as a positional argument.
            if matches!(&*k.node, ExprNode::KeywordSplat { .. } | ExprNode::ForwardKeywords) {
                emit_expr(k)
            } else if let ExprNode::Lit { value: Literal::Sym { value } } = &*k.node {
                let name = value.as_str();
                if is_simple_ident(name) {
                    format!("{name}: {}", emit_arg(v))
                } else {
                    format!("{}: {}", ruby_str_literal(name), emit_arg(v))
                }
            } else {
                format!("{} => {}", emit_expr(k), emit_arg(v))
            }
        })
        .collect();
    // `kwargs: true` → bare trailing-kwargs form (`a: 1, b: 2`).
    // `kwargs: false` → explicit Hash literal with `{...}` braces.
    // Ruby treats both as Hash at runtime; the distinction is purely
    // surface — preserving it makes round-trips faithful.
    if kwargs {
        parts.join(", ")
    } else if parts.is_empty() {
        "{}".to_string()
    } else {
        format!("{{ {} }}", parts.join(", "))
    }
}

/// Can `s` appear as a bareword hash key (`s: value`)? The bareword form
/// requires a `[A-Za-z_][A-Za-z0-9_]*` identifier, optionally ending in
/// `?` or `!`. Anything else (hyphens, spaces, colons, digits-first, `=`)
/// must be quoted: `"s": value`.
fn is_simple_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else { return false };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    let mut saw_suffix = false;
    for c in chars {
        if saw_suffix {
            return false;
        }
        if c.is_ascii_alphanumeric() || c == '_' {
            continue;
        }
        if matches!(c, '?' | '!') {
            saw_suffix = true;
            continue;
        }
        return false;
    }
    true
}

/// Emit an expression in argument position. A bare modifier `if`/`unless`
/// (`x if c`) is a syntax error as a call argument — `foo(x if c)` — so
/// wrap it in parens. A command-style (paren-less, arg-bearing) send
/// carrying a `do` block also wraps: CRuby parses
/// `f(g a: 1 do ... end)` but JRuby (through at least 10.1) rejects it,
/// and `f((g a: 1 do ... end))` parses identically everywhere.
/// Case subjects and parameter defaults need the same grouping.
/// Everything else passes through unchanged.
pub(super) fn emit_arg(e: &Expr) -> String {
    // A multiple assignment is a statement unless parenthesized: `if a, b
    // = pair` does not parse, and as an argument its comma splits it.
    let multi_assign = matches!(&*e.node, ExprNode::MultiAssign { .. });
    // A `Let` emits as two lines, its binding and its body; as an argument
    // the parens keep them one value.
    let binding = matches!(&*e.node, ExprNode::Let { .. });
    // A `raise` takes every argument after it as its own: `raise raise E.new(m), "x"` raises E with "x".
    // Not only a `raise`: any command (`puts "x"`, `raise "x"` read as a send) does not parse as a hash value, an
    // array element or one of several arguments (`{ title: raise "boom" }`).
    let open_ended = renders_open_ended(e);
    if renders_as_trailing_modifier(e) || renders_as_command_with_block(e) || is_multi_seq(e) || multi_assign || binding || open_ended {
        format!("({})", emit_expr(e))
    } else {
        emit_expr(e)
    }
}

/// Does `e` emit as a paren-less call with arguments AND a `do` block
/// (`tag.details class: "x" do ... end`)? Fine in statement position;
/// as a call argument it needs wrapping parens (see `emit_arg`).
fn renders_as_command_with_block(e: &Expr) -> bool {
    matches!(
        &*e.node,
        ExprNode::Send { args, block: Some(_), parenthesized: false, .. } if !args.is_empty()
    )
}

/// Does `e` emit with an argument that runs to the end of the
/// expression? That is a command, meaning a paren-less call with
/// arguments (`puts a, b`) or a keyword with a value (`raise E`,
/// `return v`, `next v`, `break v`), or an assignment through a method
/// (`obj.x = v`, `h[k] = v`, which emit that way whether or not the
/// call was written with parens). Such an expression is fine as a
/// statement or a last argument, but as an operand of a tighter-binding
/// operator it either does not parse or takes the operator's other
/// operand into its argument. `recv_needs_parens` treats a paren-less
/// call as a receiver the same way.
fn renders_open_ended(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Raise { .. } => true,
        // `return nil` emits as a bare `return`, which has no argument.
        ExprNode::Return { value } => !matches!(&*value.node, ExprNode::Lit { value: Literal::Nil }),
        ExprNode::Next { value } | ExprNode::Break { value } => value.is_some(),
        ExprNode::Send { recv, method, args, parenthesized, .. } => {
            let m = method.as_str();
            let r = recv.is_some();
            let assigns =
                r && ((m == "[]=" && args.len() == 2) || (is_setter_method(m) && args.len() == 1));
            // The shapes `emit_send_base` renders with no trailing
            // argument list: an index read (`h[k]`), a binary operator
            // with its one operand (`a == b`; `p.=== 1, 2` is a command),
            // and a receiver-less `!` (a lowering's `! x.nil?`, the
            // prefix operator, which binds tighter than `&&`).
            let bracketed = r && m == "[]";
            let infix = r && args.len() == 1 && is_binary_operator(m);
            let prefix_not = !r && m == "!";
            let command = !parenthesized && !args.is_empty() && !bracketed && !infix && !prefix_not;
            assigns || command
        }
        // `@a&.foo 1`, written back from its two halves.
        ExprNode::BoolOp { surface: crate::expr::BoolOpSurface::SafeNav, left, right, .. } => {
            // Not by emitting it: each nested `&.` would emit its operands again.
            renders_open_ended(right) && is_written_safe_nav(left, right)
        }
        _ => false,
    }
}

/// Does `e` emit with a trailing modifier (`x if cond` / `x rescue f`)?
/// Such forms must be parenthesized anywhere but statement position
/// (array elements, call args, hash values, conditions) — a bare
/// `"a" if c, b` or `if x rescue f` mis-parses (the modifier swallows the
/// rest of the construct).
fn renders_as_trailing_modifier(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::If { then_branch, else_branch, .. } => {
            is_empty_branch(else_branch)
                && !matches!(&*then_branch.node, ExprNode::Seq { .. })
                && !emit_expr(then_branch).contains('\n')
        }
        ExprNode::RescueModifier { .. } => true,
        _ => false,
    }
}

/// `x = (a or b)`: bare, `or` binds looser than `=`, so `x = a or b` assigns `a`.
fn is_word_bool_op(value: &Expr) -> bool {
    matches!(&*value.node, ExprNode::BoolOp { surface: crate::expr::BoolOpSurface::Word, .. })
}

/// Does `e` emit as a modifier `if`? On an assignment's right it would
/// guard the assignment itself (`x = y if c`); `rescue` does not, Ruby
/// binds it to the value.
fn assigns_as_modifier_if(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::If { .. }) && renders_as_trailing_modifier(e)
}

/// Would `r`, emitted as a bare method-call receiver (`<r>.method`),
/// mis-associate the trailing `.method`? Lower-precedence-than-`.`
/// forms bind the `.method` to their tail rather than the whole
/// expression: a boolean/infix operator (`a || b.to_s` parses as
/// `a || (b.to_s)`), a command-style (paren-less, arg-bearing) send
/// (`f.x :a, b.to_s`), a range (`1..5.to_s`), or a trailing modifier.
/// Such receivers need wrapping parens. Postfix forms — a no-arg send
/// (`a.b`), an index (`a[i]`), or a parenthesized call (`f(x)`) — parse
/// correctly as receivers and don't. Exercised by the view auto-escape
/// path, which wraps interpolated expressions in `html_escape(<expr>.to_s)`.
/// A statement sequence of more than one expression — the shape a
/// lowering leaves behind when it inlines a hydrate loop (`stmt = …;
/// results = []; while …; results`) at a value site. Bare, the
/// newlines end the enclosing call; wrapped in parens Ruby reads
/// `(a\nb)` as one grouped expression answering `b`.
fn is_multi_seq(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Seq { exprs } if exprs.len() > 1)
        || matches!(&*e.node, ExprNode::Let { .. })
}

fn recv_needs_parens(r: &Expr) -> bool {
    // `+"a".freeze` is `+("a".freeze)`: unary `+` binds looser than `.`.
    if is_mutable_string_literal(r) {
        return true;
    }
    match &*r.node {
        ExprNode::Seq { exprs } if exprs.len() > 1 => true,
        ExprNode::Let { .. } => true,
        ExprNode::BoolOp { .. } | ExprNode::Range { end: Some(_), .. } | ExprNode::RescueModifier { .. } => true,
        // `raise E.new(m).f` raises `E.new(m).f`: the call would bind inside the raise's argument.
        ExprNode::Raise { .. } | ExprNode::Return { .. } => true,
        // An assignment as receiver (`(rd = session[:k]).present?`,
        // lobsters login) MUST keep its parens: rendered bare, Ruby
        // re-parses `rd = session[:k].present?` — the local becomes the
        // METHOD's result (a bool handed to redirect_to), not the value.
        ExprNode::Assign { .. } | ExprNode::OpAssign { .. } | ExprNode::MultiAssign { .. } => true,
        // Conditionals as a value (`<%= cond ? a : b %>`). A modifier-if
        // (`x if c`) flat-out mis-parses as a receiver; a full `if/else`
        // or `case/when` block parses (the `end` terminates it) but only
        // because the emitter renders them multi-line — wrap defensively so
        // the `.to_s` binds to the whole conditional regardless of form.
        ExprNode::If { .. } | ExprNode::Case { .. } => true,
        ExprNode::Send { method, args, parenthesized, .. } => {
            let m = method.as_str();
            // Index reads/writes emit as `recv[idx]` — a fine receiver.
            if m == "[]" || m == "[]=" {
                false
            } else {
                // Unary `!` emits prefix (`!(user)`); a following call
                // binds tighter than `!`, so `!(user).to_s` re-parses as
                // `!(user.to_s)` — the whole negation needs the wrap.
                m == "!"
                    || is_binary_operator(m)
                    || (!parenthesized && !args.is_empty())
            }
        }
        _ => false,
    }
}

/// Does `recv` carry a statically-known **string-keyed** hash type
/// (`Hash[String, _]`)? Ruby and Crystal are the only targets with a
/// Symbol distinct from String, so a symbol used to index such a hash is
/// (idiomatically — Rails' indifferent-access params being the canonical
/// case) meant as its *string* key; the six symbol-less targets already
/// collapse `:sym` to a string and need no help. A genuinely symbol-keyed
/// hash (`Hash[Symbol, _]`, e.g. a keyword-arg hash like
/// `StoryRepository#@params`) has a different type and is left alone, as
/// is any `untyped`/unknown receiver. A request's params value is
/// String-keyed when it holds a Hash, so it also matches. It can also
/// hold an Array; its index reads coerce only String or Symbol keys.
///
/// This is the type-directed emit hook (the `[]` analog of the shared
/// `classify_add`/`_sub`/`_cmp` operator dispatch) where a future
/// indifferent-access *effect/color* would be consulted in place of the
/// raw type: the emit site stays put, only the predicate swaps.
/// Does `recv` carry a request-params indifferent-access hash?
/// `@params`, `Roundhouse::ParamValue`, and `Hash[String, Roundhouse::ParamValue]`
/// (`Current.controller.params`, `request.params`, `request.query_parameters`,
/// `request.request_parameters`) hold String keys at run time while Rails lets
/// callers index them with Symbols. A plain `Hash[String, _]` (such as a JSON
/// column or a method parameter inferred from String-keyed call sites) is NOT
/// indifferent — rewriting `h[:read] || h["read"]` to `h["read"] || h["read"]`
/// breaks callers that pass Symbol-keyed Hashes.
fn is_indifferent_params(recv: &Expr) -> bool {
    let ty = recv.ty.as_ref().map(Ty::peel_nilable);
    let is_param_ty = |t: Option<&Ty>| match t {
        Some(Ty::Class { id, .. }) => {
            id.0.as_str() == crate::analyze::PARAM_VALUE
                || id.0.as_str() == "ActionController::Parameters"
        }
        Some(Ty::Hash { key, value }) => {
            matches!(key.as_ref(), Ty::Str)
                && matches!(value.as_ref().peel_nilable(), Ty::Class { id, .. } if id.0.as_str() == crate::analyze::PARAM_VALUE)
        }
        _ => false,
    };
    match &*recv.node {
        ExprNode::Ivar { name } if name.as_str() == "params" => match ty {
            None | Some(Ty::Untyped | Ty::Var { .. }) => true,
            Some(Ty::Hash { key, .. }) => matches!(key.as_ref(), Ty::Str),
            other => is_param_ty(other),
        },
        // Unlowered controller `params` call (e.g. Futamura specialization) is
        // Rails' native ActionController::Parameters and keeps symbol keys.
        ExprNode::Send { recv: None, method, args, block: None, .. }
            if method.as_str() == "params" && args.is_empty() => false,
        _ => is_param_ty(ty),
    }
}

fn is_string_keyed_hash(recv: &Expr) -> bool {
    is_indifferent_params(recv)
}

/// Whether `recv` may hold an indifferent params hash (including controller
/// `params[:k]` unions like `String | Array | ActionController::Parameters | Nil`
/// and `ParamValue?`), without containing an unrelated `Hash` variant whose
/// Symbol keys must stay distinct from String keys. Used for splat indexing
/// (`recv[*keys]`, `recv[*keys] = v`, `recv[*keys] ||= v`) so Symbol keys in
/// splats normalize for Hash receivers while preserving native multi-arg
/// String/Array indexing (`"abc"[*[0, 1]]`).
fn holds_indifferent_params_for_splat(recv: &Expr) -> bool {
    if is_indifferent_params(recv) {
        return true;
    }
    fn has_param(t: &Ty) -> bool {
        match t {
            Ty::Class { id, .. } => {
                id.0.as_str() == crate::analyze::PARAM_VALUE
                    || id.0.as_str() == "ActionController::Parameters"
            }
            Ty::Hash { key, value } => {
                matches!(key.as_ref(), Ty::Str)
                    && matches!(value.as_ref().peel_nilable(), Ty::Class { id, .. } if id.0.as_str() == crate::analyze::PARAM_VALUE)
            }
            Ty::Union { variants } => variants.iter().any(has_param),
            _ => false,
        }
    }
    fn no_other_hash(t: &Ty) -> bool {
        match t {
            Ty::Hash { .. } => has_param(t),
            Ty::Union { variants } => variants.iter().all(no_other_hash),
            _ => true,
        }
    }
    recv.ty.as_ref().is_some_and(|t| has_param(t) && no_other_hash(t))
}

/// Coerce a key indexing an indifferent params hash: a symbol literal `:id` →
/// `"id"`, an already-string or non-Symbol scalar literal/type unchanged, a
/// Symbol-typed expression via `.to_s`, and an untyped dynamic key via
/// `ActiveSupport.indifferent_key` so Symbols normalize to Strings while
/// Integers and other key types stay intact.
fn coerce_str_key(key: &Expr, indifferent: bool) -> String {
    match &*key.node {
        ExprNode::Lit { value: Literal::Sym { value } } => ruby_str_literal(value.as_str()),
        ExprNode::Lit {
            value:
                Literal::Str { .. }
                | Literal::Int { .. }
                | Literal::Float { .. }
                | Literal::Bool { .. }
                | Literal::Nil,
        } => emit_expr(key),
        _ if matches!(key.ty, Some(Ty::Sym)) => {
            let k = emit_expr(key);
            if recv_needs_parens(key) { format!("({k}).to_s") } else { format!("{k}.to_s") }
        }
        _ if !indifferent
            || matches!(
                key.ty,
                Some(Ty::Str | Ty::Int | Ty::Float | Ty::Bool | Ty::Nil)
            ) =>
        {
            emit_arg(key)
        }
        _ => format!("ActiveSupport.indifferent_key({})", emit_arg(key)),
    }
}

/// Coerce only an unambiguous `:sym` literal key to a string, leaving
/// every other shape (string, integer, dynamic) untouched. Used for the
/// nested-walking forms (`dig`, `fetch`) where positions past the first
/// index a nested value whose key type we don't know here.
fn coerce_str_sym_key(key: &Expr) -> String {
    match &*key.node {
        ExprNode::Lit { value: Literal::Sym { value } } => ruby_str_literal(value.as_str()),
        _ => emit_arg(key),
    }
}

/// Emit an index/lookup on a string-keyed hash (`is_string_keyed_hash`
/// already established) with its key(s) coerced to strings, or `None`
/// for a method that isn't a keyed access — falling through to normal
/// emission. Symbol keys never match a string-keyed hash, so they're
/// normalized here at the single emit chokepoint (covering the dynamic
/// `h[x]` → `h[x.to_s]` case a literal-only pre-pass could not).
fn emit_str_hash_access(recv: &Expr, method: &str, args: &[Expr]) -> Option<String> {
    let recv_s = emit_postfix_recv(recv);
    let indifferent = is_indifferent_params(recv);
    let param_value = matches!(
        recv.ty.as_ref().map(Ty::peel_nilable),
        Some(Ty::Class { id, .. }) if id.0.as_str() == crate::analyze::PARAM_VALUE
    );
    match method {
        "[]" if args.len() == 1 => {
            let key = &args[0];
            if matches!(&*key.node, ExprNode::Splat { .. }) {
                return Some(format!("{recv_s}[*ActiveSupport.indifferent_keys([{}])]", emit_arg(key)));
            }
            if matches!(&*key.node, ExprNode::ForwardArgs) {
                return Some(format!("{recv_s}[{}]", emit_arg(key)));
            }
            let string_key = matches!(&*key.node,
                ExprNode::Lit { value: Literal::Str { .. } | Literal::Sym { .. } })
                || key.ty.as_ref().is_some_and(Ty::is_stringish);
            let key_s = if param_value && !string_key {
                format!("Params.nested_key({})", emit_arg(key))
            } else {
                coerce_str_key(key, indifferent)
            };
            Some(format!("{recv_s}[{key_s}]"))
        }
        "[]=" if args.len() == 2 => {
            let key_s = if matches!(&*args[0].node, ExprNode::Splat { .. }) {
                format!("*ActiveSupport.indifferent_keys([{}])", emit_arg(&args[0]))
            } else if matches!(&*args[0].node, ExprNode::ForwardArgs) {
                emit_arg(&args[0])
            } else {
                coerce_str_key(&args[0], indifferent)
            };
            Some(format!("{recv_s}[{key_s}] = {}", emit_arg(&args[1])))
        }
        "fetch" | "key?" | "has_key?" | "include?" | "delete" if !args.is_empty() => {
            let first = if matches!(&*args[0].node, ExprNode::Splat { .. }) {
                emit_arg(&args[0])
            } else if matches!(method, "key?" | "has_key?") || !param_value {
                coerce_str_key(&args[0], indifferent)
            } else {
                coerce_str_sym_key(&args[0])
            };
            let mut parts = vec![first];
            parts.extend(args[1..].iter().map(emit_arg));
            Some(format!("{recv_s}.{method}({})", parts.join(", ")))
        }
        "dig" if !args.is_empty() => {
            let parts: Vec<String> = args.iter().map(coerce_str_sym_key).collect();
            Some(format!("{recv_s}.dig({})", parts.join(", ")))
        }
        _ => None,
    }
}

/// Emit the receiver/method/args portion of a Send without its block.
/// Used by normal Ruby emission and by ERB template reconstruction.
/// `{ params: h }`: the runtime reads its other keys as `url_for`'s own options.
fn under_params(query: &Expr) -> Expr {
    let mut value = query.clone();
    crate::expr::ExprCold::update(&mut value.cold, |c| c.query_data = false);
    value.decisions &= !crate::expr::ERASED_KEYWORD_SPLAT;
    let key = Expr::new(query.span, ExprNode::Lit { value: Literal::Sym { value: Symbol::from("params") } });
    Expr::new(query.span, ExprNode::Hash { entries: vec![(key, value)], kwargs: false })
}

pub(super) fn emit_send_base(
    recv: Option<&Expr>,
    method: &Symbol,
    args: &[Expr],
    parenthesized: bool,
) -> String {
    if method.as_str() == "query_suffix"
        && let [query] = args
        && query.cold().query_data
    {
        return emit_send_base(recv, method, &[under_params(query)], true);
    }
    let m = method.as_str();
    let allow_bare_trailing_kwargs = carries_body_statements()
        && !is_setter_method(m)
        && !(recv.is_some() && is_binary_operator(m) && args.len() == 1)
        && !(recv.is_some() && matches!(m, "[]" | "[]="));
    let args_s: Vec<String> = args
        .iter()
        .enumerate()
        .map(|(idx, arg)| {
            if allow_bare_trailing_kwargs && idx + 1 == args.len() {
                if let ExprNode::Hash { entries, kwargs: false } = &*arg.node
                    && !entries.is_empty()
                    && arg.decisions & crate::expr::NORMALIZED_TRAILING_KWARGS != 0
                {
                    return emit_hash(entries, true);
                }
            }
            emit_keyword_forward_arg(arg)
        })
        .collect();
    // `...` is a send argument packet, never an index or infix operand.
    // Preserve explicit call syntax even for operator/setter method names
    // and `self`, before any surface-syntax prettification below.
    if args.iter().any(|a| a.decisions & crate::expr::ERASED_KEYWORD_SPLAT != 0 || matches!(&*a.node, ExprNode::ForwardArgs | ExprNode::ForwardKeywords | ExprNode::ForwardKeywordsWithPairs { .. } | ExprNode::KeywordSplat { .. })) {
        return match recv {
            Some(r) => {
                let receiver = emit_expr(r);
                let receiver = if recv_needs_parens(r) { format!("({receiver})") } else { receiver };
                format!("{receiver}.{method}({})", args_s.join(", "))
            }
            None => format!("{method}({})", args_s.join(", ")),
        };
    }
    // A receiverless call, or one the typer folded onto `self`, is the
    // backtick literal. An override of `` ` `` still runs through that
    // syntax. An explicit other receiver stays a normal send.
    if m == "`" && args.len() == 1 && recv.is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) {
        if let Some(literal) = emit_backtick_literal(&args[0]) {
            return literal;
        }
    }
    // `time_calendar` stores Crystal's clock spelling (`Time.utc`,
    // `to_rfc3339`). MRI `Time.utc` requires a year, and Time has
    // `iso8601` rather than `to_rfc3339`, so the ruby target prints the
    // MRI names of that same IR. `Time.utc(year, …)` and `iso8601(n)`
    // are different calls and stay as written.
    // The IR spelling of a time `iso8601`. MRI has `iso8601`, not
    // `to_rfc3339`. An application method of that name is left as written.
    if m == "to_rfc3339" && args.is_empty() {
        if let Some(r) = recv {
            if crate::lower::time_calendar::is_time_rfc3339_receiver(r) {
                return emit_send_base(Some(r), &Symbol::from("iso8601"), args, parenthesized);
            }
        }
    }
    if m == "utc" && args.is_empty() {
        if let Some(r) = recv {
            // Bare `Time` and rooted `::Time`. `Foo::Time.utc` is that class's method.
            if matches!(&*r.node, ExprNode::Const { path }
                if path.last().is_some_and(|s| s.as_str() == "Time")
                    && path.iter().rev().skip(1).all(|s| s.as_str().is_empty()))
            {
                return format!("{}.now.utc", emit_expr(r));
            }
        }
    }
    // `OpenSSL::PKey::RSA.new(pem_or_der)` (or `RSA.new(pem, "")` with empty
    // passphrase): Spinel's `packages/openssl` parses PEM/DER keys via
    // `OpenSSL::PKey.read(pem_or_der)` (its `RSA#initialize` takes raw
    // modulus/exponent bytes). Only rewrite during Spinel application emission:
    // CRuby/JRuby handle `RSA.new(pem[, ""])` natively (preserving RSAError for
    // non-RSA keys and non-prompting empty passphrases on encrypted PEMs), and
    // expression round-trip (`roundhouse-ast --round-trip`) must preserve IR.
    // Also restrict to String-typed / String-literal arg 0 so integer bit-length
    // generation (`RSA.new(2048)` or `RSA.new(ENV.fetch("RSA_BITS", 2048))`)
    // stays untouched, and verify the decoded key is actually an RSA key.
    let rsa_pem_arg = spinel_app_emit_enabled()
        && (args.len() == 1
            || (args.len() == 2
                && matches!(&*args[1].node, ExprNode::Lit { value: Literal::Str { value } } if value.is_empty())))
        && (matches!(args[0].ty, Some(Ty::Str))
            || matches!(&*args[0].node, ExprNode::Lit { value: Literal::Str { .. } }));
    if m == "new" && rsa_pem_arg {
        if let Some(r) = recv {
            if let ExprNode::Const { path } = &*r.node
                && {
                    let mut segs = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty());
                    segs.next() == Some("OpenSSL")
                        && segs.next() == Some("PKey")
                        && segs.next() == Some("RSA")
                        && segs.next().is_none()
                }
            {
                // A rooted receiver (`::OpenSSL`) stays rooted: an app module's own `OpenSSL` would take a bare one.
                let o = if path.first().is_some_and(|s| s.as_str().is_empty()) { "::OpenSSL" } else { "OpenSSL" };
                return format!(
                    "({o}::PKey.read({}).tap {{ |_rh_k| raise(defined?({o}::PKey::RSAError) ? {o}::PKey::RSAError : {o}::PKey::PKeyError, \"Neither PUB key nor PRIV key: not an RSA key\") unless _rh_k.is_a?({o}::PKey::RSA) }})",
                    args_s[0]
                );
            }
        }
    }
    // Indexing a statically string-keyed hash (`Hash[String, _]`, e.g.
    // request `params`) with a Ruby symbol/dynamic key: coerce the key to
    // a string here, the single emit chokepoint, so no `h[:sym]` survives
    // to hit the hash as a never-matching symbol key (a silent nil read).
    if let Some(r) = recv {
        if is_string_keyed_hash(r) {
            if let Some(s) = emit_str_hash_access(r, m, args) {
                return s;
            }
        } else if holds_indifferent_params_for_splat(r) {
            match m {
                "[]" if args.len() == 1 && matches!(&*args[0].node, ExprNode::Splat { .. }) => {
                    return format!(
                        "{}[*ActiveSupport.indifferent_keys([{}])]",
                        emit_postfix_recv(r),
                        emit_arg(&args[0])
                    );
                }
                "[]=" if args.len() == 2 && matches!(&*args[0].node, ExprNode::Splat { .. }) => {
                    return format!(
                        "{}[*ActiveSupport.indifferent_keys([{}])] = {}",
                        emit_postfix_recv(r),
                        emit_arg(&args[0]),
                        emit_arg(&args[1])
                    );
                }
                _ => {}
            }
        }
    }
    // Index-read (`recv[idx]`) and index-write (`recv[idx] = value`)
    // Sends round-trip to bracket-syntax regardless of receiver shape
    // — handled before the SelfRef-implicit shortcut, which would
    // emit `[](idx)` / `[]=(idx, value)` (bare method-call to `[]` /
    // `[]=`, not valid Ruby in those positions).
    if m == "[]" && !args_s.is_empty() {
        if let Some(r) = recv {
            return format!("{}[{}]", emit_postfix_recv(r), index_args(args, &args_s));
        }
    }
    if m == "[]=" && args_s.len() == 2 {
        if let Some(r) = recv {
            return format!("{}[{}] = {}", emit_postfix_recv(r), args_s[0], args_s[1]);
        }
    }
    // Unary `!` Send (`Send { recv: cond, method: "!", args: [] }`)
    // → prefix form `!cond`. Both forms (`!cond` and `cond.!`) are
    // valid Ruby, but the prefix form is the idiomatic one and what
    // the validation lowerer's negation patterns expect to emit
    // (e.g. `unless cond` modifier from a wrapped `!cond` cond).
    //
    // Wrap operand in parens — `!` binds tighter than the binary
    // operators (`<`, `==`, `=~`, `||`, etc.), so `!recv.op(arg)`
    // emitted as `!recv < arg` would parse as `(!recv) < arg`.
    // Explicit parens preserve the intended `!(recv.op(arg))`. For
    // simple-identifier operands the parens are harmless extra
    // characters; for Send/comparison operands they're necessary.
    if m == "!" && args_s.is_empty() {
        if let Some(r) = recv {
            return format!("!({})", emit_expr(r));
        }
    }
    // SelfRef receivers come from the body-typer's self-dispatch
    // annotation. Ruby's idiomatic surface for self-dispatch is
    // implicit (`foo` not `self.foo`) for getters/methods — but
    // setters MUST keep the explicit `self.x =` form because Ruby
    // parses `x = value` as a local-variable creation, not a method
    // call. Fall through to the standard `(Some(r), _)` path for
    // setter sends so emit_send_base's setter arm picks it up.
    if matches!(recv, Some(r) if matches!(&*r.node, ExprNode::SelfRef))
        && !is_setter_method(m)
        // Operators are infix, not messages, in Ruby's surface: dropping
        // the receiver from `self == other` leaves `== other`, which
        // doesn't parse. Both the operator arm below and the `[]` arm
        // want the explicit receiver.
        && !is_binary_operator(m)
        && m != "[]"
        // A method whose name is a Ruby keyword (`self.class`, `self.then`)
        // can't drop to the implicit form — bare `class` parses as the
        // keyword. Keep the explicit `self.class` (falls to the Some(r) arm).
        // Not only the keyword itself: prism reads a bare `and?(x)` as `and`.
        && !crate::ruby_core::is_keyword(m)
        && !crate::ruby_core::is_keyword(m.trim_end_matches(['?', '!']))
        // A ZERO-ARG bare name is the one form Ruby resolves lexically:
        // after `comments = self.comments.x`, a bare `comments` on the
        // RHS is the just-declared (nil) local, not the method. Args or
        // parens always parse as a call, so those forms still elide;
        // zero-arg reads keep the explicit `self.` (unconditionally
        // safe — since Ruby 2.7 explicit self reaches private methods).
        && !args_s.is_empty()
        // …EXCEPT inside a core-class reopen, where the receiver is the
        // thing being said. campfire's `lib/rails_ext/string.rb` is
        // `class String; def all_emoji?; self.match?(/…/); end; end` —
        // the author wrote `self.`, and elided to a bare `match?` the
        // call no longer resolves to `String#match?` on a strict target
        // (`spinel: unsupported call: CallNode 'match?' recv=-`). CRuby
        // reaches the same method either way, which is why this was
        // invisible until the emitted tree was compiled rather than run.
        //
        // The rule is the ENCLOSING CLASS and not the method name: what
        // makes the bareword ambiguous is being inside a reopen of a
        // class whose other methods are the interpreter's, so a name the
        // reopen does not define may still answer. Keeping `self.` is
        // always valid Ruby, so the ruby lane is unchanged bar the
        // spelling.
        && !IN_CORE_CLASS_REOPEN.with(Cell::get)
    {
        if parenthesized {
            return format!("{method}({})", args_s.join(", "));
        }
        return format!("{method} {}", args_s.join(", "));
    }
    match (recv, m) {
        (Some(r), "[]") => format!("{}[{}]", emit_postfix_recv(r), index_args(args, &args_s)),
        // Binary operator methods (`@x == 0`, `a + b`) round-trip as
        // infix syntax — Ruby parses them as `Send` with method names
        // like `==`, `+`, etc., but emitting `recv.== 0` is technically
        // valid yet ugly enough to be a bug. Single-arg only.
        //
        // Operands that are THEMSELVES binary-op Sends re-parse by
        // Ruby's precedence, not the AST's grouping — `(a - b) / 60`
        // flattened to `a - b / 60` rebinds the division (the exact
        // lobsters commentbox bug; same class as the BoolOp
        // parenthesization fix). Parenthesize a receiver whose op binds
        // looser than the current one, and an ARGUMENT whose op binds
        // looser OR equal (left-associativity: `a - (b - c)` needs the
        // parens even at equal precedence).
        (Some(r), op) if is_binary_operator(op) && args_s.len() == 1 => {
            if op == "+" && carries_body_statements() {
                if let ExprNode::Send {
                    recv: Some(qs_recv),
                    method: qs_method,
                    args: qs_args,
                    block: None,
                    ..
                } = &*args[0].node
                    && qs_method.as_str() == "query_suffix"
                    && !qs_args.is_empty()
                    && matches!(&*qs_recv.node, ExprNode::Const { path } if path.last().is_some_and(|s| s.as_str() == "RouteHelpers"))
                {
                    let needs_capture = qs_args.len() > 1
                        || qs_args.iter().any(|a| {
                            a.decisions & crate::expr::ERASED_KEYWORD_SPLAT != 0
                                || matches!(
                                    &*a.node,
                                    ExprNode::ForwardArgs
                                        | ExprNode::ForwardKeywords
                                        | ExprNode::ForwardKeywordsWithPairs { .. }
                                        | ExprNode::KeywordSplat { .. }
                                        | ExprNode::Splat { .. }
                                )
                        });
                    let opts_expr = if needs_capture {
                        let rendered: Vec<String> = qs_args.iter().map(emit_keyword_forward_arg).collect();
                        format!("RouteHelpers._capture_opts({})", rendered.join(", "))
                    } else if qs_args[0].cold().query_data {
                        emit_arg(&under_params(&qs_args[0]))
                    } else {
                        emit_arg(&qs_args[0])
                    };
                    return format!("RouteHelpers._with_query_suffix({opts_expr}) {{ {} }}", emit_expr(r));
                }
            }
            // Comparing a runtime callsite/backtrace path (`loc.path != __FILE__`)
            // against `__FILE__` asks whether the frame is the currently
            // executing file, not its pre-relocation source path.
            if matches!(op, "==" | "!=") {
                if is_runtime_path_read(r) && is_source_file_rb(&args[0]) {
                    return format!("{} {op} __FILE__", emit_expr(r));
                }
                if is_source_file_rb(r) && is_runtime_path_read(&args[0]) {
                    return format!("__FILE__ {op} {}", args_s[0]);
                }
            }
            let prec = binop_prec(op);
            // Equality/comparison operators are non-associative in Ruby:
            // `a <=> b == 0` does not parse, so an equal-precedence left
            // operand needs parens too.
            // A trailing-modifier operand (`(x rescue nil) == true`) would
            // swallow the operator.
            // Nor an open-ended one (`raise E.new(m) =~ /x/` raises the comparison): it takes the operator in.
            let lhs = if renders_as_trailing_modifier(r)
                || renders_open_ended(r)
                || binop_of(r).is_some_and(|o| {
                    binop_prec(o) < prec || (prec == 30 && binop_prec(o) == 30)
                })
            {
                format!("({})", emit_expr(r))
            } else {
                emit_expr(r)
            };
            let rhs = if binop_of(&args[0]).is_some_and(|o| binop_prec(o) <= prec) || renders_open_ended(&args[0]) {
                format!("({})", args_s[0])
            } else {
                args_s[0].clone()
            };
            format!("{lhs} {op} {rhs}")
        }
        // Setter calls (`self.id = value`). Method names ending in `=`
        // that aren't on the operator list are attribute setters; the
        // surface form is `recv.attr = value`, not `recv.attr= value`.
        (Some(r), name) if is_setter_method(name) && args_s.len() == 1 => {
            let attr = &name[..name.len() - 1];
            format!("{}.{attr} = {}", emit_postfix_recv(r), args_s[0])
        }
        (None, _) => {
            // A capitalized name without parens reads as a constant:
            // `Success()` is a call, `Success` is not.
            if args_s.is_empty() && method.as_str().starts_with(|c: char| c.is_ascii_uppercase()) {
                format!("{method}()")
            } else if args_s.is_empty() {
                method.to_string()
            } else if parenthesized || first_arg_opens_block(&args_s) {
                format!("{method}({})", args_s.join(", "))
            } else {
                format!("{method} {}", args_s.join(", "))
            }
        }
        (Some(r), _) => {
            let recv_s = emit_expr(r);
            let recv_s = if recv_needs_parens(r) { format!("({recv_s})") } else { recv_s };
            if args_s.is_empty() {
                format!("{recv_s}.{method}")
            } else if parenthesized || first_arg_opens_block(&args_s) {
                format!("{recv_s}.{method}({})", args_s.join(", "))
            } else {
                format!("{recv_s}.{method} {}", args_s.join(", "))
            }
        }
    }
}

/// A leading `if`/`case`/… argument must be parenthesized: paren-less,
/// `j if c … end` reads `if` as a statement modifier of the call. So
/// must a leading Hash literal: `arrange {}, rel` reads `{}` as a block.
fn first_arg_opens_block(args_s: &[String]) -> bool {
    args_s.first().is_some_and(|a| {
        a.starts_with('{') || ["if ", "unless ", "case ", "while ", "until ", "begin"].iter().any(|k| a.starts_with(k))
    })
}

/// A read of the local `name`. A reserved-word local (a keyword param
/// such as `class:`) has no bare spelling, so the read goes through
/// `binding`. Ingest turns that form back into the same local read.
fn emit_local_read(name: &str) -> String {
    if crate::naming::is_reserved_local(name) {
        format!("binding.local_variable_get(:{name})")
    } else {
        name.to_string()
    }
}

/// The top-level binary operator of an expression, when it is an
/// unparenthesized infix Send — the shape whose emitted text re-parses
/// by precedence rather than AST grouping.
fn binop_of(e: &Expr) -> Option<&str> {
    match &*e.node {
        ExprNode::Send { recv: Some(_), method, args, .. }
            if is_binary_operator(method.as_str()) && args.len() == 1 =>
        {
            Some(method.as_str())
        }
        // `&&`/`||` (and their `and`/`or` word forms) bind looser than
        // every infix operator here, so a BoolOp operand of one (`a << (b
        // && c)`, e.g. the `try`/`&.` desugar `moderation && moderation.
        // reason` inside a `<<` chain) re-parses wrong without parens.
        ExprNode::BoolOp { op, surface, .. } => Some(match (op, surface) {
            (crate::expr::BoolOpKind::And, crate::expr::BoolOpSurface::Symbol | crate::expr::BoolOpSurface::SafeNav) => "&&",
            (crate::expr::BoolOpKind::Or, crate::expr::BoolOpSurface::Symbol | crate::expr::BoolOpSurface::SafeNav) => "||",
            (crate::expr::BoolOpKind::And, crate::expr::BoolOpSurface::Word) => "and",
            (crate::expr::BoolOpKind::Or, crate::expr::BoolOpSurface::Word) => "or",
        }),
        // An assignment binds looser than every operator a Send spells:
        // lobsters' layout `(hrc = HatRequest.count) > 0` rendered bare
        // re-parses as `hrc = (HatRequest.count > 0)`, the local becoming
        // the comparison.
        ExprNode::Assign { .. } | ExprNode::OpAssign { .. } | ExprNode::MultiAssign { .. } => Some("="),
        // A statement sequence at a value site (`lower::update_kwargs`'
        // `rec.x = v; rec.save` for `rec.update(x: v) == true`): bare, its
        // newline ends the operator's line, and the operator applies to
        // the last statement only.
        ExprNode::Seq { exprs } if exprs.len() > 1 => Some("="),
        // A range binds looser than every infix operator and `||`/`&&`:
        // `out << (start...limit)` written bare is `(out << start)...limit`,
        // which pushes the Integer (and `ruby -w` flags the range as
        // void), and `(a..b) == r` bare is `a..(b == r)`.
        ExprNode::Range { .. } => Some(".."),
        _ => None,
    }
}

/// Ruby operator precedence for the infix set `is_binary_operator`
/// covers (higher binds tighter). Comparisons/equality sit below
/// arithmetic; `**` above `*`.
fn binop_prec(op: &str) -> u8 {
    match op {
        "**" => 90,
        "*" | "/" | "%" => 80,
        "+" | "-" => 70,
        "<<" | ">>" => 60,
        "&" => 55,
        "|" | "^" => 50,
        ">" | ">=" | "<" | "<=" => 40,
        "==" | "!=" | "<=>" | "=~" | "!~" | "===" => 30,
        // Below every infix operator above; `&&` binds tighter than `||`,
        // and the `and`/`or` word forms are the loosest of all.
        "&&" => 26,
        "||" => 25,
        ".." => 22,
        "=" => 15,
        "and" => 11,
        "or" => 10,
        _ => 20,
    }
}

/// Ruby's binary infix operators, as method names. Excludes `[]` and
/// `[]=` (handled separately as index access) and unary operators
/// (`-@`, `+@`, `!`, `~`) which don't have a stable two-arg infix shape.
fn is_binary_operator(m: &str) -> bool {
    matches!(
        m,
        "==" | "!="
            | "<"
            | "<="
            | ">"
            | ">="
            | "<=>"
            | "==="
            | "=~"
            | "!~"
            | "+"
            | "-"
            | "*"
            | "/"
            | "%"
            | "**"
            | "<<"
            | ">>"
            | "&"
            | "|"
            | "^"
    )
}

/// True if the method name is an attribute setter — ends in `=` but
/// isn't one of the comparison operators that also end in `=`.
fn is_setter_method(m: &str) -> bool {
    if !m.ends_with('=') || m.len() < 2 {
        return false;
    }
    if matches!(m, "==" | "!=" | "<=" | ">=" | "<=>" | "===" | "=~") {
        return false;
    }
    // `[]=` is handled by callers via LValue::Index, not here. The
    // lowerer can still send `[]=` literally; reject it so we don't
    // mangle `recv[].x = value` into something weird.
    if m == "[]=" {
        return false;
    }
    true
}

/// A lambda or block signature in Ruby order: required, optional
/// (`size = 18`), `*rest`, keywords (`key:`, `limit: 10`), `**opts` (or
/// a bare `**`). Every name the body reads has to be bound here; one
/// left out raises `NameError` when the emitted program runs.
fn lambda_params(params: &[Symbol], extra_params: &[crate::dialect::Param], rest_param: Option<&Symbol>) -> Vec<String> {
    let mut ps: Vec<String> = params.iter().map(|p| p.to_string()).collect();
    for p in extra_params.iter().filter(|p| !p.keyword) {
        match &p.default {
            Some(d) => ps.push(format!("{} = {}", p.name, emit_arg(d))),
            None => ps.push(p.name.to_string()),
        }
    }
    if let Some(r) = rest_param {
        ps.push(format!("*{r}"));
    }
    for p in extra_params.iter().filter(|p| p.keyword && !p.rest) {
        match &p.default {
            Some(d) => ps.push(format!("{}: {}", p.name, emit_arg(d))),
            None => ps.push(format!("{}:", p.name)),
        }
    }
    for p in extra_params.iter().filter(|p| p.keyword && p.rest) {
        ps.push(format!("**{}", p.name));
    }
    ps
}

/// `a, b`, then the block-locals after a `;`: `a, b; key`, or `; key`.
fn with_block_locals(ps: Vec<String>, block_locals: &[Symbol]) -> String {
    let params = ps.join(", ");
    if block_locals.is_empty() {
        return params;
    }
    let locals: Vec<&str> = block_locals.iter().map(|l| l.as_str()).collect();
    format!("{params}; {}", locals.join(", "))
}

/// Emit a `Send + block` in plain Ruby form. Honors the Lambda's
/// `block_style` to pick `{ … }` vs `do … end`. `{ }` emits a single-line
/// body; `do … end` spans multiple lines when the body has newlines.
pub(super) fn emit_do_block(base: &str, block: &Expr) -> String {
    use crate::expr::BlockStyle;
    // Not a literal block for `&->(a, b = nil) { … }`: a block takes a yielded Array apart, and a lambda does not.
    let strict = block.hint() == &Some(crate::expr::IrHint::StrictLambdaBlock);
    let ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, body, block_style, .. } = &*block.node else {
        // A non-Lambda block expression is a Proc FORWARD (`&block` —
        // ingest lowers the block-pass arg to a bare Var in the block
        // slot). Rendering it as a literal `{ block }` block made the
        // callee YIELD THE PROC OBJECT instead of calling it —
        // lobsters' `Rails.cache.fetch(key, &block)` forward returned
        // the Proc, poisoning `@comments` to Proc under spinel and
        // silently mis-caching on CRuby. Re-attach as a `&` argument.
        let fwd = emit_arg(block);
        return pass_as_block(base, &fwd);
    };
    if strict {
        return pass_as_block(base, &emit_expr(block));
    }
    let body_str = emit_expr(body);
    // `|a, b|`, and `|*args|` for a block whose parameter is a REST.
    // The splat has to survive to the emitted source: the body reads
    // `args`, and an emitted module answers a bare name from its own
    // functions when no local binds it.
    let mut ps = lambda_params(params, extra_params, rest_param.as_ref());
    if let Some(b) = block_param {
        ps.push(format!("&{b}"));
    }
    if block.hint() == &Some(crate::expr::IrHint::TakesRowApart) && ps.len() == 1 {
        ps[0].push(',');
    }
    let params_str = if ps.is_empty() && block_locals.is_empty() {
        String::new()
    } else {
        format!(" |{}|", with_block_locals(ps, block_locals))
    };
    match block_style {
        BlockStyle::Brace => {
            // Single-line brace form — the common use for one-liner
            // callbacks and small block args.
            format!("{base} {{{params_str} {body_str} }}")
        }
        BlockStyle::Do => emit_do_form(base, &params_str, &body_str),
    }
}

/// `base` with `&value` as its last argument.
fn pass_as_block(base: &str, value: &str) -> String {
    match base.strip_suffix(')') {
        Some(stripped) if stripped.ends_with('(') => format!("{stripped}&{value})"),
        Some(stripped) => format!("{stripped}, &{value})"),
        None => format!("{base}(&{value})"),
    }
}

fn emit_do_form(base: &str, params_str: &str, body_str: &str) -> String {
    let params_clause = if params_str.is_empty() {
        "do".to_string()
    } else {
        format!("do{params_str}")
    };
    if body_str.contains('\n') {
        format!(
            "{base} {}\n{}\nend",
            params_clause,
            indent_lines(&body_str, 1),
        )
    } else {
        format!("{base} {} {} end", params_clause, body_str)
    }
}

/// A multi-line value (`if … else … end`) after `return`/`next`/`break`
/// reads as a modifier `if` unless it is parenthesized.
fn paren_multiline(v: String) -> String {
    if v.contains('\n') { format!("({v})") } else { v }
}

/// A double-quoted Ruby literal. Rust's `{:?}` escapes match Ruby's except
/// for interpolation: single-quoted source `'#{{number}}'` must not come
/// out as an interpolating `"#{{number}}"`.
pub(crate) fn ruby_str_literal(value: &str) -> String {
    ruby_quoted(value).replace("#{", "\\#{").replace("#$", "\\#$").replace("#@", "\\#@")
}

/// `value` in Rust's `{:?}` quotes, with a NUL before `0`-`7` written
/// `\000`: Ruby reads `\0` with up to two more octal digits as one escape.
fn ruby_quoted(value: &str) -> String {
    let debug = format!("{value:?}");
    let mut out = String::with_capacity(debug.len());
    let mut escape = false;
    for (i, c) in debug.char_indices() {
        out.push(c);
        if escape && c == '0' && debug[i + 1..].starts_with(|d: char| ('0'..='7').contains(&d)) {
            out.push_str("00");
        }
        escape = !escape && c == '\\';
    }
    out
}

/// `:name` when the symbol is a bare identifier (optionally `?`/`!`/`=`
/// suffixed, or an ivar/gvar/cvar/constant) or an operator; `:"..."` otherwise.
/// Test names like `test_x:mysql_only:true` must be quoted or they misparse.
pub(crate) fn ruby_sym_literal(value: &str) -> String {
    const OPS: &[&str] = &[
        "+", "-", "*", "/", "%", "**", "==", "!=", "===", "=~", "!~", "<=>", "<", "<=", ">",
        ">=", "<<", ">>", "&", "|", "^", "~", "!", "+@", "-@", "[]", "[]=", "`",
    ];
    // One sigil at most: `:$$name` is `$$` followed by `name`.
    let ident = ["@@", "@", "$"].iter().find_map(|sigil| value.strip_prefix(*sigil)).unwrap_or(value);
    let body = ident.strip_suffix(['?', '!', '=']).unwrap_or(ident);
    let bare = !body.is_empty()
        && !body.starts_with(|c: char| c.is_ascii_digit())
        && body.chars().all(|c| c.is_alphanumeric() || c == '_')
        && (ident.len() == value.len() || body.len() == ident.len());
    if bare || OPS.contains(&value) {
        format!(":{value}")
    } else {
        format!(":{}", ruby_str_literal(value))
    }
}

/// A call or `super` argument. A bare `**` is already a keyword splat;
/// wrapping it again would print `****`. A splat the shared lowering
/// made positional is written back as one.
fn emit_keyword_forward_arg(arg: &Expr) -> String {
    match &*arg.node {
        ExprNode::KeywordSplat { .. } => emit_node(&arg.node),
        ExprNode::ForwardKeywordsWithPairs { entries } => {
            let pairs = emit_hash(entries, true);
            if pairs.is_empty() {
                "**".to_string()
            } else {
                format!("{pairs}, **")
            }
        }
        _ if arg.decisions & crate::expr::ERASED_KEYWORD_SPLAT != 0 => {
            format!("**{}", paren_multiline(emit_arg(arg)))
        }
        _ => emit_arg(arg),
    }
}

/// `::File` is stored with an empty first segment. Joining that as
/// `::File` keeps the rooted spelling; a relative path stays `A::B`.
fn emit_const_path(path: &[crate::Symbol]) -> String {
    if path.first().is_some_and(|s| s.as_str().is_empty()) {
        format!("::{}", path[1..].iter().map(|s| s.to_string()).collect::<Vec<_>>().join("::"))
    } else {
        path.iter().map(|s| s.to_string()).collect::<Vec<_>>().join("::")
    }
}

pub(super) fn emit_literal(l: &Literal) -> String {
    match l {
        Literal::Nil => "nil".to_string(),
        Literal::Bool { value } => value.to_string(),
        Literal::Int { value } => value.to_string(),
        Literal::Float { value } => {
            let s = value.to_string();
            if s.contains('.') { s } else { format!("{s}.0") }
        }
        Literal::Str { value } => ruby_str_literal(value),
        Literal::Sym { value } => ruby_sym_literal(value.as_str()),
        // `pattern` is stored unescaped (the regex engine's view), so a
        // literal `/` in it (e.g. `/page/\d+$`) must be re-escaped before
        // wrapping in `/.../` delimiters, or it terminates the literal early
        // and breaks parsing. Already-escaped `\/` is left alone.
        Literal::Regex { pattern, flags } => {
            format!("/{}/{flags}", crate::emit::shared::regex_literal::escape_regex_delimiters(pattern))
        }
    }
}

/// The brackets close an endless range, so `s[1..]` keeps its source spelling.
fn index_args(args: &[Expr], rendered: &[String]) -> String {
    match (args, rendered) {
        ([arg], [text]) if matches!(&*arg.node, ExprNode::Range { end: None, .. }) => {
            text.strip_prefix('(').and_then(|t| t.strip_suffix(')')).unwrap_or(text).to_string()
        }
        _ => rendered.join(", "),
    }
}

fn emit_lvalue(lv: &LValue) -> String {
    match lv {
        LValue::Var { name, .. } => name.to_string(),
        LValue::Ivar { name } => format!("@{name}"),
        LValue::Attr { recv, name } => format!("{}.{name}", emit_postfix_recv(recv)),
        LValue::Index { recv, index } => {
            // Index-write target (`h[:x] = …`, `h[*keys] ||= …`): coerce the key when writing
            // to a string-keyed hash, preserving splat packets for both Hash Symbol keys and
            // multi-argument String slicing.
            let key = if matches!(&*index.node, ExprNode::Splat { .. })
                && holds_indifferent_params_for_splat(recv)
            {
                format!("*ActiveSupport.indifferent_keys([{}])", emit_arg(index))
            } else if is_string_keyed_hash(recv) {
                if matches!(&*index.node, ExprNode::ForwardArgs) {
                    emit_arg(index)
                } else {
                    coerce_str_key(index, is_indifferent_params(recv))
                }
            } else {
                emit_expr(index)
            };
            format!("{}[{}]", emit_postfix_recv(recv), key)
        }
        LValue::Const { path } => path.iter().map(|s| s.as_str().to_string()).collect::<Vec<_>>().join("::"),
    }
}

fn emit_arm(arm: &Arm) -> String {
    // A guard-free Wildcard is the case's `else` clause (that's what
    // ingest lowers `else` to); `when _` would read an undefined local.
    let mut s = if matches!(arm.pattern, Pattern::Wildcard) && arm.guard.is_none() {
        "else".to_string()
    } else {
        let mut s = format!("when {}", emit_pattern(&arm.pattern));
        if let Some(g) = &arm.guard { s.push_str(&format!(" if {}", emit_expr(g))); }
        s
    };
    s.push('\n');
    s.push_str(&indent_lines(&emit_expr(&arm.body), 1));
    s.push('\n');
    s
}

fn emit_pattern(p: &Pattern) -> String {
    match p {
        Pattern::Wildcard => "_".to_string(),
        Pattern::Bind { name } => name.to_string(),
        Pattern::Lit { value } => emit_literal(value),
        Pattern::Array { elems, rest } => {
            let mut parts: Vec<String> = elems.iter().map(emit_pattern).collect();
            if let Some(r) = rest { parts.push(format!("*{r}")); }
            format!("[{}]", parts.join(", "))
        }
        Pattern::Record { fields, rest } => {
            let mut parts: Vec<String> = fields.iter()
                .map(|(k, v)| format!("{k}: {}", emit_pattern(v))).collect();
            if *rest { parts.push("**".into()); }
            format!("{{ {} }}", parts.join(", "))
        }
        // Non-literal pattern (lambda predicate, range, class ref,
        // call, …). Emit verbatim — Ruby's `when` invokes
        // `pattern === scrutinee` and the dispatch handles Proc /
        // Range / Class / etc. natively.
        Pattern::Expr { expr } => emit_expr(expr),
    }
}

/// Emit one `CaseMatch` arm as Ruby's `in pattern [if/unless guard]`.
fn emit_match_arm(arm: &crate::expr::MatchArm) -> String {
    use crate::expr::MatchGuardKind;
    let mut s = format!("in {}", emit_match_pattern(&arm.pattern));
    if let Some((kind, g)) = &arm.guard {
        let kw = match kind {
            MatchGuardKind::If => "if",
            MatchGuardKind::Unless => "unless",
        };
        s.push_str(&format!(" {kw} {}", emit_expr(g)));
    }
    s.push('\n');
    s.push_str(&indent_lines(&emit_expr(&arm.body), 1));
    s.push('\n');
    s
}

/// Emit a `MatchPattern` as Ruby `case/in` pattern syntax — the
/// round-trip-checked inverse of `ingest_pattern`.
///
/// `Value`'s pin handling is the one non-obvious case: CRuby's pattern
/// grammar treats a bare identifier as ALWAYS binding (that's
/// `MatchPattern::Bind`, handled below), so the only way a `Var`/`Ivar`
/// read ends up wrapped in `Value` is if the source pinned it (`^name`,
/// `^@name`) — `ingest_pattern` folds both `PinnedVariableNode` and
/// `PinnedExpressionNode` into `Value` with no separate "was this
/// pinned" flag, since the pin sigil is recoverable from the payload
/// shape alone. Anything else non-literal/non-const/non-range inside a
/// `Value` (a method call, a boolop, …) is equally pin-only — Ruby's
/// grammar rejects an unpinned arbitrary expression in pattern
/// position — so it gets the general `^(expr)` form. This loses exact
/// byte fidelity for a source that wrote `^(x)` around a bare variable
/// (re-emitted as `^x`), which is fine: `roundhouse-ast --round-trip`
/// checks that re-ingesting reaches the same IR, and `^x` and `^(x)`
/// ingest identically.
fn emit_match_pattern(p: &crate::expr::MatchPattern) -> String {
    use crate::expr::{HashRest, MatchPattern};
    match p {
        MatchPattern::Nil => "nil".to_string(),
        MatchPattern::Bind { name } => name.to_string(),
        MatchPattern::Value { expr } => match &*expr.node {
            // A bare `nil` ingests as MatchPattern::Nil, so this shape
            // can only have come from a pinned expression.
            ExprNode::Lit { value: Literal::Nil } => "^(nil)".to_string(),
            ExprNode::Lit { .. } | ExprNode::Const { .. } | ExprNode::Range { .. } => {
                emit_expr(expr)
            }
            ExprNode::Var { name, .. } => format!("^{name}"),
            ExprNode::Ivar { name } => format!("^@{name}"),
            _ => format!("^({})", emit_expr(expr)),
        },
        MatchPattern::Capture { pattern, name } => {
            format!("({} => {name})", emit_match_pattern(pattern))
        }
        MatchPattern::Alt { alternatives } => {
            format!("({})", alternatives.iter().map(emit_match_pattern).collect::<Vec<_>>().join(" | "))
        }
        MatchPattern::Array { constant, pre, rest, post } => {
            let mut parts: Vec<String> = pre.iter().map(emit_match_pattern).collect();
            if let Some(r) = rest {
                parts.push(match r {
                    Some(name) => format!("*{name}"),
                    None => "*".to_string(),
                });
            }
            parts.extend(post.iter().map(emit_match_pattern));
            match constant {
                Some(c) => format!("{}({})", emit_expr(c), parts.join(", ")),
                None => format!("[{}]", parts.join(", ")),
            }
        }
        MatchPattern::Find { constant, pre_rest, middle, post_rest } => {
            let mut parts: Vec<String> = Vec::new();
            parts.push(match pre_rest {
                Some(name) => format!("*{name}"),
                None => "*".to_string(),
            });
            parts.extend(middle.iter().map(emit_match_pattern));
            parts.push(match post_rest {
                Some(name) => format!("*{name}"),
                None => "*".to_string(),
            });
            let inner = format!("[{}]", parts.join(", "));
            match constant {
                Some(c) => format!("{}{inner}", emit_expr(c)),
                None => inner,
            }
        }
        MatchPattern::Hash { constant, pairs, rest } => {
            let mut parts: Vec<String> = pairs
                .iter()
                .map(|(key, sub)| {
                    let key = if is_simple_ident(key.as_str()) {
                        key.to_string()
                    } else {
                        ruby_str_literal(key.as_str())
                    };
                    match sub {
                        Some(p) => format!("{key}: {}", emit_match_pattern(p)),
                        None => format!("{key}:"),
                    }
                })
                .collect();
            if let Some(r) = rest {
                parts.push(match r {
                    HashRest::Ignore => "**".to_string(),
                    HashRest::Collect { name } => format!("**{name}"),
                    HashRest::Nil => "**nil".to_string(),
                });
            }
            match constant {
                Some(c) => format!("{}({})", emit_expr(c), parts.join(", ")),
                None => format!("{{ {} }}", parts.join(", ")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expr::Literal;
    use crate::ident::Symbol;
    use crate::span::Span;

    fn lit_sym(s: &str) -> Expr {
        Expr::new(Span::default(), ExprNode::Lit { value: Literal::Sym { value: Symbol::from(s) } })
    }

    fn lit_str(s: &str) -> Expr {
        Expr::new(Span::default(), ExprNode::Lit { value: Literal::Str { value: s.to_string() } })
    }

    #[test]
    fn a_rescue_modifier_operand_keeps_its_parens() {
        let rescued = Expr::new(
            Span::default(),
            ExprNode::RescueModifier {
                expr: send(None, "a", vec![]),
                fallback: lit_sym("n"),
            },
        );
        let eq = send(Some(rescued.clone()), "==", vec![lit_sym("n")]);
        assert_eq!(emit_expr(&eq), "(a rescue :n) == :n");
        let eq = send(Some(lit_sym("n")), "==", vec![rescued]);
        assert_eq!(emit_expr(&eq), ":n == (a rescue :n)");
    }

    #[test]
    fn a_command_call_with_an_if_argument_is_parenthesized() {
        let cond = send(None, "c", vec![]);
        let branch = Expr::new(
            Span::default(),
            ExprNode::If { cond, then_branch: lit_str("m"), else_branch: lit_str("f") },
        );
        let call = Expr::new(
            Span::default(),
            ExprNode::Send {
                recv: None,
                method: Symbol::from("j"),
                args: vec![branch],
                block: None,
                parenthesized: false,
            },
        );
        assert!(emit_expr(&call).starts_with("j(if "), "got {}", emit_expr(&call));
    }

    /// A modifier `if` on an assignment's right is parenthesized in every
    /// form: bare, it would guard the assignment (`x = y if c` leaves `x`
    /// as it was where the `if` gives nil).
    #[test]
    fn an_assigned_modifier_if_is_parenthesized() {
        let modifier = || {
            Expr::new(
                Span::default(),
                ExprNode::If {
                    cond: send(None, "c", vec![]),
                    then_branch: lit_str("y"),
                    else_branch: Expr::new(Span::default(), ExprNode::Lit { value: Literal::Nil }),
                },
            )
        };
        let var = || crate::expr::LValue::Var { id: crate::ident::VarId(0), name: Symbol::from("x") };
        let assign = Expr::new(Span::default(), ExprNode::Assign { target: var(), value: modifier() });
        assert_eq!(emit_expr(&assign), "x = (\"y\" if c)");
        let env = Expr::new(
            Span::default(),
            ExprNode::OpAssign {
                target: crate::expr::LValue::Index {
                    recv: Expr::new(Span::default(), ExprNode::Const { path: vec![Symbol::from("ENV")] }),
                    index: lit_str("K"),
                },
                op: crate::expr::OpAssignOp::OrOr,
                value: modifier(),
            },
        );
        assert!(emit_expr(&env).contains("(ENV[\"K\"] = (\"y\" if c))"), "got {}", emit_expr(&env));
        let attr = Expr::new(
            Span::default(),
            ExprNode::OpAssign {
                target: crate::expr::LValue::Attr { recv: self_ref(), name: Symbol::from("n") },
                op: crate::expr::OpAssignOp::Add,
                value: modifier(),
            },
        );
        assert!(emit_expr(&attr).ends_with("+ (\"y\" if c)"), "got {}", emit_expr(&attr));
    }

    fn self_ref() -> Expr {
        Expr::new(Span::default(), ExprNode::SelfRef)
    }

    fn send(recv: Option<Expr>, method: &str, args: Vec<Expr>) -> Expr {
        Expr::new(
            Span::default(),
            ExprNode::Send {
                recv,
                method: Symbol::from(method),
                args,
                block: None,
                parenthesized: true,
            },
        )
    }

    fn parse_expr(source: &str) -> Expr {
        let parsed = ruby_prism::parse(source.as_bytes());
        assert!(parsed.errors().next().is_none(), "invalid Ruby: {source}");
        let statements = parsed.node().as_program_node().unwrap().statements().as_node();
        crate::ingest::ingest_expr(&statements, "<array>").unwrap()
    }

    #[test]
    fn percent_symbol_arrays_preserve_decoded_values() {
        use crate::expr::ArrayStyle;
        for (source, expected) in [
            (r"%i[foo\ bar]", vec!["foo bar"]),
            (r"%i[foo\]bar]", vec!["foo]bar"]),
            (r"%i[foo\[bar]", vec!["foo[bar"]),
            (r"%i[foo\\bar]", vec!["foo\\bar"]),
            ("%i[one\\\ttwo three\\\nfour]", vec!["one\ttwo", "three\nfour"]),
            ("%i[a\\\rb b\\\u{000b}c c\\\u{000c}d]", vec!["a\rb", "b\u{000b}c", "c\u{000c}d"]),
            (r"%i[plain other]", vec!["plain", "other"]),
        ] {
            let emitted = emit_expr(&parse_expr(source));
            let emitted_style = if source.contains('\n') { ArrayStyle::Brackets } else { ArrayStyle::PercentI };
            for (expression, expected_style) in [
                (parse_expr(source), ArrayStyle::PercentI),
                (parse_expr(&emitted), emitted_style),
            ] {
                let ExprNode::Array { elements, style } = &*expression.node else {
                    panic!("not an array: {source}");
                };
                assert_eq!(*style, expected_style);
                let values: Vec<_> = elements.iter().map(|element| {
                    let ExprNode::Lit { value: Literal::Sym { value } } = &*element.node else {
                        panic!("not a symbol: {source}");
                    };
                    value.as_str()
                }).collect();
                assert_eq!(values, expected, "source: {source}; emitted: {emitted}");
            }
            let output = std::process::Command::new("ruby")
                .args(["-rjson", "-e", &format!("print JSON.generate(({emitted}).map(&:to_s))")])
                .output().expect("native Ruby");
            assert!(output.status.success(), "{emitted}: {}", String::from_utf8_lossy(&output.stderr));
            let values: Vec<String> = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(values, expected, "native Ruby: {emitted}");
        }
    }

    #[test]
    fn percent_word_arrays_preserve_decoded_values() {
        assert_literals_read_back(
            &[
                (r"%w[two\ words other]", r"%w[two\ words other]"),
                (r"%w(a[b)", r"%w[a\[b]"),
                (r"%w(a]b)", r"%w[a\]b]"),
                (r"%w[a\\\\b tail\\]", r"%w[a\\\\b tail\\]"),
                (r"%W[a\tb]", "%w[a\\\tb]"),
                (r"%W[a\rb b\vc c\fd]", "%w[a\\\rb b\\\x0bc c\\\x0cd]"),
                // Balanced brackets and a backslash before an ordinary
                // character already read back as written, even across words.
                (r"%w(a[b] x[ y] c\d)", r"%w[a[b] x[ y] c\d]"),
                (r"%W[one \x42]", "%w[one B]"),
                (r"%I[one two\ words]", r"%i[one two\ words]"),
                (r"%W[A\0001 B]", "%w[A\x001 B]"),
                (r"%I[A\0001 B]", "%i[A\x001 B]"),
                ("%w[]", "%w[]"),
                ("%i[]", "%i[]"),
            ],
            "v",
        );
    }

    #[test]
    fn percent_arrays_that_need_element_literals_use_brackets() {
        for source in [
            r"%W[A\0001 B\0007#{value}Z]",
            r"%I[A\0001 B\x007#{value}]",
            r"%W[one two\ words #{value}]",
            r"%I[one two\ words foo-bar #{value}]",
            r"%W[\u{} end]",
            r"%I[\u{} end]",
            r"%W[a\tb c\nd]",
            r"%I[one\n two\n]",
            "%w[one\\\ntwo three]",
            "%i[one\\\ttwo three\\\nfour]",
        ] {
            let mut expr = parse_expr(source);
            let emitted = emit_expr(&expr);
            let ExprNode::Array { style, .. } = &mut *expr.node else { panic!("not an array: {source}") };
            *style = crate::expr::ArrayStyle::Brackets;
            assert_eq!(emitted, emit_expr(&expr), "{source}");
            assert!(parse_expr(&emitted) == expr, "{source} emitted as {emitted}");
        }
    }

    #[test]
    fn indented_percent_arrays_quote_newlines() {
        let source = "if true\n  %i[one\\\ntwo three]\nelse\n  %w[one\\\ntwo three]\nend";
        let expected = r#"if true
  [:"one\ntwo", :three]
else
  ["one\ntwo", "three"]
end"#;
        assert_eq!(emit_expr(&parse_expr(source)), expected);
    }

    #[test]
    fn nested_class_keeps_a_percent_word_containing_required() {
        let source = br#"class Export
  class Sheet
    def self.headers
      %W[Name Email\nrequired City]
    end
  end
end"#;
        let mut app = crate::App::new();
        app.library_classes = crate::ingest::ingest_library_classes(source, "app/models/export.rb").unwrap();
        let files = crate::emit::ruby::emit_library(&app);
        let export = files.iter().find(|f| f.path.ends_with("export.rb")).unwrap();
        assert!(export.content.contains(r#"["Name", "Email\nrequired", "City"]"#), "{}", export.content);
    }

    #[test]
    fn self_index_write_emits_bracket_assign() {
        // `Send { recv: SelfRef, method: "[]=", args: [:k, "v"] }`
        // must emit as `self[:k] = "v"`, not `[]=(:k, "v")`. Surfaces
        // when copy-pasting parsed Ruby method bodies (e.g. per-
        // subclass specialization) — the SelfRef-implicit-receiver
        // shortcut would otherwise render `[]=` as a bare method
        // call which Ruby parses as a name, not an index assign.
        let expr = send(Some(self_ref()), "[]=", vec![lit_sym("k"), lit_str("v")]);
        assert_eq!(emit_expr(&expr), r#"self[:k] = "v""#);
    }

    #[test]
    fn self_index_read_emits_bracket() {
        // Mirror of the above for `[]`. `Send { recv: SelfRef,
        // method: "[]", args: [:k] }` → `self[:k]`, not `[](:k)`.
        let expr = send(Some(self_ref()), "[]", vec![lit_sym("k")]);
        assert_eq!(emit_expr(&expr), "self[:k]");
    }

    fn modifier_if(then_branch: Expr, cond: Expr) -> Expr {
        Expr::new(
            Span::default(),
            ExprNode::If {
                cond,
                then_branch,
                else_branch: Expr::new(Span::default(), ExprNode::Lit { value: Literal::Nil }),
            },
        )
    }

    #[test]
    fn modifier_if_in_arg_position_is_parenthesized() {
        // `foo(x if c)` is a Ruby syntax error; a modifier-if argument
        // must be wrapped: `foo((x if c))`. Found against lobsters
        // (`html_escape(... if cond)`, strong-params `permit(..., :sym if cond)`).
        let arg = modifier_if(lit_sym("b"), send(None, "cond?", vec![]));
        let expr = send(None, "permit", vec![lit_sym("a"), arg]);
        assert_eq!(emit_expr(&expr), "permit(:a, (:b if cond?))");
    }

    #[test]
    fn modifier_if_in_statement_position_is_not_parenthesized() {
        // The wrap is surgical to argument position — a bare statement-level
        // modifier-if must still round-trip without parens.
        let stmt = modifier_if(lit_sym("b"), send(None, "cond?", vec![]));
        assert_eq!(emit_expr(&stmt), ":b if cond?");
    }

    #[test]
    fn modifier_if_as_hash_value_is_parenthesized() {
        // A `cond ? x : nil` ternary lowers to a modifier-if; as a hash
        // value (`open: (x if cond)`) it needs the same parens as an arg.
        let val = modifier_if(lit_str("y"), send(None, "cond?", vec![]));
        let hash = Expr::new(
            Span::default(),
            ExprNode::Hash { entries: vec![(lit_sym("open"), val)], kwargs: false },
        );
        assert_eq!(emit_expr(&hash), r#"{ open: ("y" if cond?) }"#);
    }

    #[test]
    fn hash_keyword_splat_and_forward_keywords_omit_rocket_nil() {
        let nil = Expr::new(Span::default(), ExprNode::Lit { value: Literal::Nil });
        let splat = Expr::new(
            Span::default(),
            ExprNode::KeywordSplat {
                value: Expr::new(Span::default(), ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from("opts") }),
            },
        );
        let one = Expr::new(Span::default(), ExprNode::Lit { value: Literal::Int { value: 1 } });
        let hash = Expr::new(
            Span::default(),
            ExprNode::Hash { entries: vec![(lit_sym("a"), one), (splat, nil.clone())], kwargs: false },
        );
        assert_eq!(emit_expr(&hash), "{ a: 1, **opts }");
        let fwd = Expr::new(Span::default(), ExprNode::ForwardKeywords);
        let fwd_hash = Expr::new(
            Span::default(),
            ExprNode::Hash { entries: vec![(fwd, nil)], kwargs: false },
        );
        assert_eq!(emit_expr(&fwd_hash), "{ ** }");
    }

    #[test]
    fn command_with_block_in_arg_position_is_parenthesized() {
        // `f(g :a do ... end)` parses under CRuby but not JRuby
        // (through at least 10.1); the wrapped `f((g :a do ... end))`
        // parses identically everywhere. Found against lobsters'
        // stories/_form.erb (`html_escape(tag.details class: "…",
        // open: (…) do … end)`). Statement position stays unwrapped —
        // the wrap is surgical to argument position, like the
        // modifier-if wrap above.
        let block = Expr::new(
            Span::default(),
            ExprNode::Lambda { extra_params: Vec::new(), rest_param: None,
                params: vec![],
                block_param: None,
                block_locals: Vec::new(),
                body: lit_sym("body"),
                block_style: Default::default(),
            },
        );
        let mut inner = cmd_send(None, "g", vec![lit_sym("a")]);
        if let ExprNode::Send { block: b, .. } = &mut *inner.node {
            *b = Some(block);
        }
        let statement = emit_expr(&inner);
        assert!(statement.starts_with("g :a do"), "got: {statement}");
        let arg_position = emit_expr(&send(None, "f", vec![inner]));
        assert!(arg_position.starts_with("f((g :a do"), "got: {arg_position}");
        assert!(arg_position.trim_end().ends_with("end))"), "got: {arg_position}");
    }

    #[test]
    fn block_locals_follow_the_parameters_after_a_semicolon() {
        let lambda = |params: &[&str], block_locals: &[&str]| {
            Expr::new(
                Span::default(),
                ExprNode::Lambda {
                    extra_params: Vec::new(),
                    rest_param: None,
                    params: params.iter().map(|p| Symbol::from(*p)).collect(),
                    block_param: None,
                    block_locals: block_locals.iter().map(|l| Symbol::from(*l)).collect(),
                    body: lit_sym("body"),
                    block_style: crate::expr::BlockStyle::Brace,
                },
            )
        };
        let mut each = send(Some(send(None, "items", vec![])), "each_with_index", vec![]);
        if let ExprNode::Send { block, .. } = &mut *each.node {
            *block = Some(lambda(&["item", "i"], &["index", "key"]));
        }
        assert_eq!(emit_expr(&each), "items.each_with_index { |item, i; index, key| :body }");
        let mut tap = send(None, "tap", vec![]);
        if let ExprNode::Send { block, .. } = &mut *tap.node {
            *block = Some(lambda(&[], &["key"]));
        }
        assert_eq!(emit_expr(&tap), "tap { |; key| :body }");
        assert_eq!(emit_expr(&lambda(&[], &["key"])), "->(; key) { :body }");
        assert_eq!(emit_expr(&lambda(&["n"], &[])), "->(n) { :body }");
    }

    /// Paren-less command-style send (`recv.method arg, ...`).
    fn cmd_send(recv: Option<Expr>, method: &str, args: Vec<Expr>) -> Expr {
        Expr::new(
            Span::default(),
            ExprNode::Send {
                recv,
                method: Symbol::from(method),
                args,
                block: None,
                parenthesized: false,
            },
        )
    }

    #[test]
    fn command_send_receiver_is_parenthesized() {
        // `html_escape(f.password_field :p, size: 40)` re-coerces to
        // `(f.password_field :p, size: 40).to_s` — without the parens the
        // `.to_s` binds to the last arg (`size: 40.to_s`), silently dropping
        // the outer coercion. Found re-emitting lobsters form views.
        let inner = cmd_send(Some(send(None, "f", vec![])), "password_field", vec![lit_sym("p")]);
        // `f` is itself a no-arg send (a local read); the command send is
        // `f.password_field :p`.
        let to_s = send(Some(inner), "to_s", vec![]);
        assert_eq!(emit_expr(&to_s), "(f.password_field :p).to_s");
    }

    #[test]
    fn bool_op_receiver_is_parenthesized() {
        // `<%= content_for(:t) || "Real Blog" %>` auto-escapes to
        // `html_escape((content_for_get(:t) || "Real Blog").to_s)`; without
        // parens the `.to_s` binds to the `||` right operand.
        let left = send(None, "content_for_get", vec![lit_sym("t")]);
        let bool_op = Expr::new(
            Span::default(),
            ExprNode::BoolOp {
                op: crate::expr::BoolOpKind::Or,
                surface: crate::expr::BoolOpSurface::Symbol,
                left,
                right: lit_str("Real Blog"),
            },
        );
        let to_s = send(Some(bool_op), "to_s", vec![]);
        assert_eq!(emit_expr(&to_s), r#"(content_for_get(:t) || "Real Blog").to_s"#);
    }

    #[test]
    fn if_else_value_receiver_is_parenthesized() {
        // `<%= cond ? story.score : "~" %>` lowers to an If with a non-empty
        // else and auto-escapes to `html_escape((if cond ... end).to_s)`.
        // The `end` already terminates the block, but the wrap keeps the
        // `.to_s` bound to the whole conditional independent of emit form.
        let cond = send(None, "cond?", vec![]);
        let if_else = Expr::new(
            Span::default(),
            ExprNode::If {
                cond,
                then_branch: send(Some(send(None, "story", vec![])), "score", vec![]),
                else_branch: lit_str("~"),
            },
        );
        let to_s = send(Some(if_else), "to_s", vec![]);
        let out = emit_expr(&to_s);
        assert!(out.starts_with("(if cond?"), "if/else receiver wrapped:\n{out}");
        assert!(out.ends_with("end).to_s"), "to_s binds to whole conditional:\n{out}");
    }

    #[test]
    fn plain_receiver_is_not_parenthesized() {
        // The common case — `comment.score.to_s` — stays paren-free: a
        // no-arg send and a parenthesized call both parse as receivers.
        let score = send(Some(send(None, "comment", vec![])), "score", vec![]);
        assert_eq!(emit_expr(&send(Some(score), "to_s", vec![])), "comment.score.to_s");

        let call = send(Some(send(None, "render", vec![lit_sym("x")])), "to_s", vec![]);
        assert_eq!(emit_expr(&call), "render(:x).to_s");
    }

    fn or_sym(left: Expr, right: Expr) -> Expr {
        Expr::new(
            Span::default(),
            ExprNode::BoolOp {
                op: crate::expr::BoolOpKind::Or,
                surface: crate::expr::BoolOpSurface::Symbol,
                left,
                right,
            },
        )
    }
    fn and_sym(left: Expr, right: Expr) -> Expr {
        Expr::new(
            Span::default(),
            ExprNode::BoolOp {
                op: crate::expr::BoolOpKind::And,
                surface: crate::expr::BoolOpSurface::Symbol,
                left,
                right,
            },
        )
    }

    #[test]
    fn or_nested_under_and_is_parenthesized() {
        // `user && (a || b)` — the AST grouping must survive emission.
        // Without parens Ruby's tighter `&&` re-parses it as `(user && a)
        // || b`, which is the lobsters `can_be_seen_by_user?` nil-crash:
        // `user.id` runs even when `user` is nil. (Found re-running GET /.)
        let inner = or_sym(send(None, "a", vec![]), send(None, "b", vec![]));
        let expr = and_sym(send(None, "user", vec![]), inner);
        assert_eq!(emit_expr(&expr), "user && (a || b)");
    }

    #[test]
    fn and_nested_under_or_is_not_parenthesized() {
        // `(a && b) || c` is the same tree Ruby parses from `a && b || c`
        // (`&&` binds tighter), so no parens are needed — keeps the common
        // `guard && val || default` shape paren-free.
        let inner = and_sym(send(None, "a", vec![]), send(None, "b", vec![]));
        let expr = or_sym(inner, send(None, "c", vec![]));
        assert_eq!(emit_expr(&expr), "a && b || c");
    }

    #[test]
    fn assignment_operand_of_an_operator_is_parenthesized() {
        // `(hrc = count) > 0` — bare, Ruby reads `hrc = (count > 0)`.
        let assign = Expr::new(
            Span::default(),
            ExprNode::Assign {
                target: LValue::Var { id: crate::ident::VarId(0), name: Symbol::from("hrc") },
                value: send(None, "count", vec![]),
            },
        );
        let zero = Expr::new(Span::default(), ExprNode::Lit { value: Literal::Int { value: 0 } });
        assert_eq!(emit_expr(&send(Some(assign.clone()), ">", vec![zero.clone()])), "(hrc = count) > 0");
        assert_eq!(emit_expr(&send(Some(zero), "+", vec![assign])), "0 + (hrc = count)");
    }

    #[test]
    fn open_ended_operand_of_a_symbol_bool_op_keeps_its_parens() {
        // Source parens are surface only (ingest unwraps them), so the
        // emitter has to put back the ones a command or a method
        // assignment needs. Bare, each of the first eleven either does
        // not parse or parses as something else (`raise E || x` raises
        // `E || x`). The rest need no parentheses and get none.
        let ingest = |src: &str| {
            let parsed = ruby_prism::parse(src.as_bytes());
            assert_eq!(parsed.errors().count(), 0, "invalid Ruby: {src}");
            let stmts = parsed.node().as_program_node().unwrap().statements().as_node();
            crate::ingest::ingest_expr(&stmts, "operand.rb").unwrap()
        };
        for (src, want) in [
            ("user || (raise NotFound.new(404))", "user || (raise NotFound.new(404))"),
            ("user && (fail \"no\")", "user && (fail \"no\")"),
            ("user || (puts 1, 2)", "user || (puts 1, 2)"),
            ("(raise NotFound) || user", "(raise NotFound) || user"),
            ("(puts 1, 2) && user", "(puts 1, 2) && user"),
            ("a && (record.slug = s) && b", "a && (record.slug = s) && b"),
            ("a && (h[:k] = 1) && b", "a && (h[:k] = 1) && b"),
            ("-> { user || (return 1) }", "-> { user || (return 1) }"),
            ("xs.each { |x| x || (next 1) }", "xs.each { |x| x || (next 1) }"),
            ("ok && (pred.=== 1, 2)", "ok && (pred.=== 1, 2)"),
            ("(pred.=== 1, 2) && ok", "(pred.=== 1, 2) && ok"),
            // Already fine bare, and still emitted bare.
            ("user || raise(NotFound)", "user || raise(NotFound)"),
            ("user || (a + b)", "user || a + b"),
            ("user || h[:k]", "user || h[:k]"),
            ("-> { user || (return) }", "-> { user || return }"),
            ("user or raise NotFound", "user or raise NotFound"),
            ("a and record.slug = s and b", "a and record.slug = s and b"),
        ] {
            let expr = ingest(src);
            let emitted = emit_expr(&expr);
            assert_eq!(emitted, want, "source: {src}");
            assert!(ingest(&emitted) == expr, "IR diverged across emit: {src} -> {emitted}");
        }
    }

    #[test]
    fn synthesized_prefix_not_operand_stays_bare() {
        // `notice.present?` lowers to `! notice.nil? && …`: a receiver-
        // less `!` Send, emitted prefix, which binds tighter than `&&`.
        let nil_check = send(Some(send(None, "notice", vec![])), "nil?", vec![]);
        let mut not = send(None, "!", vec![nil_check]);
        if let ExprNode::Send { parenthesized, .. } = &mut *not.node {
            *parenthesized = false;
        }
        assert_eq!(emit_expr(&and_sym(not, send(None, "ok", vec![]))), "! notice.nil? && ok");
    }

    #[test]
    fn synthesized_raise_operand_of_a_bool_op_is_parenthesized() {
        // A lowering builds `Raise` rather than a `raise` call; it emits
        // as the same command.
        let raise = Expr::new(Span::default(), ExprNode::Raise { value: lit_str("missing") });
        assert_eq!(emit_expr(&or_sym(send(None, "found", vec![]), raise)), "found || (raise \"missing\")");
    }

    #[test]
    fn synthesized_raise_operand_of_a_binary_operator_is_parenthesized() {
        // An absent constant read as `Raise` in `RUBY_ENGINE =~ /rbx/` (method_source): bare, `raise` takes `=~` in.
        let raise = Expr::new(Span::default(), ExprNode::Raise { value: lit_str("missing") });
        assert_eq!(emit_expr(&send(Some(raise), "=~", vec![lit_str("rbx")])), "(raise \"missing\") =~ \"rbx\"");
    }

    #[test]
    fn a_command_as_a_hash_value_or_one_of_several_arguments_is_parenthesized() {
        // `{ title: raise "boom" }` and `foo(1, puts "x")` do not parse: a paren-less call with arguments runs to the end.
        let mut command = send(None, "raise", vec![lit_str("boom")]);
        if let ExprNode::Send { parenthesized, .. } = &mut *command.node {
            *parenthesized = false;
        }
        let hash = Expr::new(Span::default(), ExprNode::Hash { entries: vec![(lit_sym("title"), command.clone())], kwargs: false });
        assert_eq!(emit_expr(&hash), "{ title: (raise \"boom\") }");
        assert_eq!(emit_expr(&send(None, "foo", vec![lit_str("a"), command])), "foo(\"a\", (raise \"boom\"))");
    }

    #[test]
    fn same_operator_chain_stays_paren_free() {
        // `a || b || c` — boolean ops are truth-associative, so a same-op
        // chain needs no parens regardless of how the tree nests.
        let right_nested = or_sym(send(None, "a", vec![]), or_sym(send(None, "b", vec![]), send(None, "c", vec![])));
        assert_eq!(emit_expr(&right_nested), "a || b || c");
    }

    #[test]
    fn a_mutable_string_literal_keeps_its_plus() {
        // `+"lit"` ingests as the literal, which is what every other
        // target emits, with a hint; the ruby family writes the `+`
        // back, because spinel freezes a bare literal.
        let ingest = |src: &str| {
            let parsed = ruby_prism::parse(src.as_bytes());
            let stmts = parsed.node().as_program_node().unwrap().statements().as_node();
            crate::ingest::ingest_expr(&stmts, "literal.rb").unwrap()
        };
        for (src, want) in [
            ("buf = +\"\"", "buf = +\"\""),
            ("tag = +\"#\"", "tag = +\"#\""),
            ("(+\"a\").upcase", "(+\"a\").upcase"),
            ("x = (+\"ab\")[9]", "x = (+\"ab\")[9]"),
            ("(+\"ab\")[0] = \"c\"", "(+\"ab\")[0] = \"c\""),
            ("x = +\"a\" + b", "x = +\"a\" + b"),
            ("buf = \"\"", "buf = \"\""),
        ] {
            let expr = ingest(src);
            let emitted = emit_expr(&expr);
            assert_eq!(emitted, want, "source: {src}");
            assert!(ingest(&emitted) == expr, "IR diverged across emit: {src} -> {emitted}");
        }
    }

    /// Each source literal, ingested and emitted, is written with exactly
    /// the given spelling and reads back as the source's value, in our own
    /// parser and in native Ruby (`value` is the Ruby lambda body that
    /// shows a value, `v`).
    fn assert_literals_read_back(rows: &[(&str, &str)], value: &str) {
        let ingest = |source: &str| {
            let parsed = ruby_prism::parse(source.as_bytes());
            let statements = parsed.node().as_program_node().unwrap().statements().as_node();
            parsed.errors().next().is_none().then(|| crate::ingest::ingest_expr(&statements, "<literals>").unwrap())
        };
        let mut wrong = Vec::new();
        let mut emitted = Vec::new();
        for (source, spelling) in rows {
            let expr = ingest(source).unwrap_or_else(|| panic!("invalid Ruby: {source}"));
            let out = emit_expr(&expr);
            if out != *spelling {
                wrong.push(format!("{source} is written {out}, not {spelling}"));
            }
            if ingest(&out) != Some(expr) {
                wrong.push(format!("{source} is written {out}, which reads back as another value"));
            }
            emitted.push(out);
        }
        let sources: Vec<&str> = rows.iter().map(|(source, _)| *source).collect();
        let script = format!(
            "require \"json\"\nshow = ->(v) {{ {value} }}\nsources, emitted = JSON.parse($stdin.read)\n\
             sources.zip(emitted).each do |s, e|\n  got = begin; show.(eval(e)); rescue SyntaxError => x; x.class.name; end\n  \
             puts \"#{{s}} is written #{{e}}, which Ruby reads as #{{got.inspect}}\" unless got == show.(eval(s))\nend\n"
        );
        let mut child = std::process::Command::new("ruby")
            .args(["-e", &script])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("native Ruby");
        use std::io::Write as _;
        child.stdin.take().unwrap().write_all(serde_json::to_string(&(sources, emitted)).unwrap().as_bytes()).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        wrong.extend(String::from_utf8_lossy(&output.stdout).lines().map(str::to_string));
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn a_nul_before_an_octal_digit_keeps_the_digit() {
        // Ruby reads `\0` and up to two more octal digits as one escape,
        // so a NUL written `\0` before `0`-`7` takes the digit with it.
        // Every other String keeps its spelling.
        assert_literals_read_back(
            &[
                (r#""p\0000""#, r#""p\0000""#),
                (r#""p\0001""#, r#""p\0001""#),
                (r#""p\0002""#, r#""p\0002""#),
                (r#""p\0003""#, r#""p\0003""#),
                (r#""p\0004""#, r#""p\0004""#),
                (r#""p\0005""#, r#""p\0005""#),
                (r#""p\0006""#, r#""p\0006""#),
                (r#""p\0007""#, r#""p\0007""#),
                (r#""p\0008""#, r#""p\08""#),
                (r#""p\0009""#, r#""p\09""#),
                (r#""p\000a""#, r#""p\0a""#),
                (r#""p\000""#, r#""p\0""#),
                (r#""p\000\n1""#, r#""p\0\n1""#),
                (r#""p\000\u00011""#, r#""p\0\u{1}1""#),
                (r#""\000\0001""#, r#""\0\0001""#),
                (r#""\\\0001""#, r#""\\\0001""#),
                (r#""a\\01""#, r#""a\\01""#),
                (r#""\0001\#{x}""#, r#""\0001\#{x}""#),
                (r#""pst""#, r#""pst""#),
                (r#""A\x007""#, r#""A\0007""#),
            ],
            "[v.class, v.encoding.name, v.bytes]",
        );
    }

    #[test]
    fn a_symbol_is_bare_only_with_a_prefix_ruby_reads() {
        // `:$$name` is `$$` followed by `name`, not a Symbol: only one
        // `$`, `@` or `@@` may precede a bare name.
        assert_literals_read_back(
            &[
                (r#":"$$name""#, r#":"$$name""#),
                (r#":"$$name?""#, r#":"$$name?""#),
                (r#":"@$name""#, r#":"@$name""#),
                (r#":"$@name""#, r#":"$@name""#),
                (r#":"@@@name""#, r#":"@@@name""#),
                (":$name", ":$name"),
                (":$$", r#":"$$""#),
                (":$1", r#":"$1""#),
                (":$-w", r#":"$-w""#),
                (":@name", ":@name"),
                (":@@name", ":@@name"),
                (r#":"@@""#, r#":"@@""#),
                (":name", ":name"),
                (":Name", ":Name"),
                (":name?", ":name?"),
                (":name!", ":name!"),
                (":name=", ":name="),
                (r#":"$name?""#, r#":"$name?""#),
                (r#":"@name=""#, r#":"@name=""#),
                (r#":"@@name!""#, r#":"@@name!""#),
                (":+", ":+"),
                (":-@", ":-@"),
                (":[]=", ":[]="),
                (":<=>", ":<=>"),
                (":!", ":!"),
                (r#":"a:b""#, r#":"a:b""#),
                (r#":"A\0007""#, r#":"A\0007""#),
                (r#":"A\0008""#, r#":"A\08""#),
            ],
            "[v.class, v.to_s.bytes]",
        );
    }

    #[test]
    fn a_quoted_hash_key_keeps_the_digit_after_a_nul() {
        // A Symbol key written `"…": v` and a String key alike; a NUL before
        // `8` or at the end keeps main's spelling.
        assert_literals_read_back(
            &[
                (r#"{ "p\0000": 1 }"#, r#"{ "p\0000": 1 }"#),
                (r#"{ "p\0001": 1 }"#, r#"{ "p\0001": 1 }"#),
                (r#"{ "p\0002": 1 }"#, r#"{ "p\0002": 1 }"#),
                (r#"{ "p\0003": 1 }"#, r#"{ "p\0003": 1 }"#),
                (r#"{ "p\0004": 1 }"#, r#"{ "p\0004": 1 }"#),
                (r#"{ "p\0005": 1 }"#, r#"{ "p\0005": 1 }"#),
                (r#"{ "p\0006": 1 }"#, r#"{ "p\0006": 1 }"#),
                (r#"{ "p\0007": 1 }"#, r#"{ "p\0007": 1 }"#),
                (r#"{ "p\0008": 1 }"#, r#"{ "p\08": 1 }"#),
                (r#"{ "p\000": 1 }"#, r#"{ "p\0": 1 }"#),
                (r#"{ :"p\0001" => 1 }"#, r#"{ "p\0001": 1 }"#),
                (r#"{ "a-b": 1, name: 2 }"#, r#"{ "a-b": 1, name: 2 }"#),
                (r#"{ "p\0000" => 1 }"#, r#"{ "p\0000" => 1 }"#),
                (r#"{ "p\0001" => 1 }"#, r#"{ "p\0001" => 1 }"#),
                (r#"{ "p\0002" => 1 }"#, r#"{ "p\0002" => 1 }"#),
                (r#"{ "p\0003" => 1 }"#, r#"{ "p\0003" => 1 }"#),
                (r#"{ "p\0004" => 1 }"#, r#"{ "p\0004" => 1 }"#),
                (r#"{ "p\0005" => 1 }"#, r#"{ "p\0005" => 1 }"#),
                (r#"{ "p\0006" => 1 }"#, r#"{ "p\0006" => 1 }"#),
                (r#"{ "p\0007" => 1 }"#, r#"{ "p\0007" => 1 }"#),
                (r#"{ "p\0008" => 1 }"#, r#"{ "p\08" => 1 }"#),
                (r#"{ "p\000" => 1 }"#, r#"{ "p\0" => 1 }"#),
            ],
            "v.map { |k, x| [k.class, k.to_s.bytes, x] }",
        );
    }

    #[test]
    fn a_symbol_key_read_from_a_string_keyed_hash_keeps_the_digit_after_a_nul() {
        // `params[:"p\0001"]` reads the String key; the spelling is the
        // String literal's, which the rows above check against Ruby.
        for (key, want) in [
            ("p\u{0}0", r#""p\0000""#),
            ("p\u{0}1", r#""p\0001""#),
            ("p\u{0}7", r#""p\0007""#),
            ("p\u{0}8", r#""p\08""#),
            ("p\u{0}", r#""p\0""#),
            ("id", r#""id""#),
        ] {
            assert_eq!(coerce_str_key(&lit_sym(key), true), want, "{key:?}");
            assert_eq!(coerce_str_sym_key(&lit_sym(key)), want, "{key:?}");
        }
    }
}
