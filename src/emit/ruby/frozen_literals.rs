//! String literals no code can observe, frozen in the Ruby emit.
//!
//! A file without `# frozen_string_literal: true` gives every evaluation
//! of a bare `"…"` a new mutable String, which is what Rails' own app code
//! does and what the emitted models, controllers, helpers and config keep:
//! a literal the app returns, stores, or hands to a method may be appended
//! to later, and must stay a fresh String (#2129). Many literals reach no
//! such place. `env == "production"`, `type == "Rooms::Direct"`,
//! `attrs.slice("id", "name")`, `"SELECT " + columns`: a core method reads
//! the String, hands it to no app code (no block, no default proc, no
//! exception that carries it), and answers another object, so no code can
//! get hold of it and a frozen one answers the same. The one trace left is
//! identity: a key `slice` copies into its answer, and `$~.string` after a
//! Regexp search of a literal receiver, are that literal (frozen either
//! way). Those literals get `.freeze`, which CRuby compiles to
//! `opt_str_freeze`: no allocation per evaluation. Every other literal is
//! left as written.
//!
//! The positions, for a call without a block:
//! - the receiver of a String method in `FRESH_RESULT`. `==`, `!=`, `===`
//!   and `<=>` call the argument's own `==`/`<=>` with the receiver when
//!   the argument is not a String but answers `to_str`, so for those the
//!   argument must be a literal or typed as a core scalar;
//! - the argument of `==`, `!=` or `eql?` on a receiver typed as a core
//!   scalar (String, Symbol, Integer, Float, true, false, nil, or a union
//!   of them), whose equality compares without calling app code;
//! - an argument of a read-only method of a receiver typed String or Hash
//!   (`STR_READS`, `HASH_READS`), or the separator of an Array's `join`.
//!   Not `fetch` (its block gets the key, its KeyError answers it), `dig` or
//!   `values_at` (a missing key goes to the Hash's default proc). An Array's
//!   `include?` calls each element's `==`, so it counts only for an Array of
//!   core scalars.
//!
//! Views run #2633's pass first (`emit_view_pair`), which already wraps the
//! literals it proves safe; a wrapped literal is a `freeze` Send here and is
//! not visited again. A literal with the mutable hint (`+"…"`) or that
//! stands for the source file's path is left alone, as there.

use std::borrow::Cow;

use crate::dialect::LibraryClass;
use crate::expr::{Expr, ExprNode, IrHint, Literal};
use crate::ty::Ty;

/// String methods that answer a new object or a non-String and keep no
/// reference to their receiver. Not `to_s`, `to_str`, `itself`, `freeze`,
/// `+@`, `then`, `tap` (they answer the receiver), nor `match` or `=~`
/// (a MatchData holds its target; `=~` hands the receiver to a non-Regexp
/// argument's own `=~`), nor `lines` (with a nil separator, or `$/` nil,
/// its Array holds the receiver), nor any mutator.
const FRESH_RESULT: &[&str] = &[
    "+", "*", "%", "==", "!=", "===", "<=>", "eql?", "hash", "include?", "start_with?", "end_with?", "match?",
    "index", "rindex", "length", "size", "bytesize", "empty?", "split", "count", "casecmp", "casecmp?", "upcase",
    "downcase", "capitalize", "swapcase", "strip", "lstrip", "rstrip", "chomp", "chop", "tr", "tr_s", "delete",
    "squeeze", "delete_prefix", "delete_suffix", "to_sym", "to_i", "to_f", "ord", "unpack", "unpack1", "bytes",
    "chars", "ljust", "rjust", "center", "succ", "next", "reverse", "dup", "b",
];

/// Of `FRESH_RESULT`, the comparisons that hand their receiver to a
/// non-String argument's own method.
const DISPATCHING_COMPARE: &[&str] = &["==", "!=", "===", "<=>"];

/// `sub`/`gsub` answer a new String only with a replacement: with the
/// pattern alone and no block, `gsub` answers an Enumerator over its receiver.
const FRESH_WITH_REPLACEMENT: &[&str] = &["sub", "gsub"];

/// Read-only methods of a String receiver: each argument is compared,
/// searched for, or copied into a new String, never kept.
const STR_READS: &[&str] = &[
    "==", "!=", "eql?", "<=>", "+", "include?", "start_with?", "end_with?", "index", "rindex", "split", "count",
    "delete", "squeeze", "tr", "tr_s", "sub", "gsub", "delete_prefix", "delete_suffix", "casecmp", "casecmp?",
    "center", "ljust", "rjust", "unpack", "unpack1",
];

/// Read-only methods of a Hash receiver whose arguments are keys to look up,
/// none of which asks the Hash's default for a missing one.
const HASH_READS: &[&str] = &["key?", "has_key?", "include?", "member?", "slice", "except"];

/// Read-only methods of an Array of core scalars that compare their argument.
const SCALAR_ARRAY_READS: &[&str] = &["include?", "index", "find_index", "count"];

/// The class with its unobservable literals frozen, borrowed unchanged
/// when it has none, and for the Spinel tree, where every bare literal is
/// frozen already.
pub(super) fn freeze_unobservable(lc: &LibraryClass) -> Cow<'_, LibraryClass> {
    if super::expr::spinel_app_emit_enabled() {
        return Cow::Borrowed(lc);
    }
    let any = lc.methods.iter().any(|m| {
        m.params.iter().any(|p| p.default.as_ref().is_some_and(has_unobservable)) || has_unobservable(&m.body)
    });
    if !any {
        return Cow::Borrowed(lc);
    }
    let mut lc = lc.clone();
    for m in &mut lc.methods {
        for p in &mut m.params {
            if let Some(d) = &mut p.default {
                freeze_in(d);
            }
        }
        freeze_in(&mut m.body);
    }
    Cow::Owned(lc)
}

/// Whether `expr` holds a literal `freeze_in` would freeze.
fn has_unobservable(expr: &Expr) -> bool {
    if let ExprNode::Send { recv: Some(r), method, args, block, .. } = &*expr.node {
        let (recv_ok, args_ok) = unobservable(r, method.as_str(), args, block.is_some());
        if recv_ok || args_ok.iter().any(|ok| *ok) {
            return true;
        }
    }
    let mut found = false;
    expr.node.for_each_child(&mut |c| found = found || has_unobservable(c));
    found
}

/// Wraps every unobservable literal under `expr` in `.freeze`.
fn freeze_in(expr: &mut Expr) {
    if let ExprNode::Send { recv: Some(r), method, args, block, .. } = &mut *expr.node {
        let (recv_ok, args_ok) = unobservable(r, method.as_str(), args, block.is_some());
        if recv_ok {
            wrap_freeze(r);
        }
        for (arg, ok) in args.iter_mut().zip(args_ok) {
            if ok {
                wrap_freeze(arg);
            }
        }
    }
    expr.node.for_each_child_mut(&mut |c| freeze_in(c));
}

/// For `recv.<method>(args)`: whether the receiver, and which arguments,
/// are plain literals no code can observe there.
fn unobservable(recv: &Expr, method: &str, args: &[Expr], has_block: bool) -> (bool, Vec<bool>) {
    let recv_is_lit = is_plain_literal(recv);
    let recv_ok = recv_is_lit
        && !has_block
        && (FRESH_RESULT.contains(&method) || (FRESH_WITH_REPLACEMENT.contains(&method) && args.len() == 2))
        && (!DISPATCHING_COMPARE.contains(&method) || args.iter().all(|a| is_plain_literal(a) || typed_scalar(a)));
    let recv_ty = if recv_is_lit { Some(&Ty::Str) } else { recv.ty.as_ref() };
    // With a block, no argument: a block may be handed one (`fetch`'s gets its key).
    let args_ok = args.iter().map(|a| !has_block && is_plain_literal(a) && reads_argument(recv_ty, method, args.len())).collect();
    (recv_ok, args_ok)
}

/// Whether `recv.<method>` only reads its arguments.
fn reads_argument(ty: Option<&Ty>, method: &str, arity: usize) -> bool {
    let Some(ty) = ty else { return false };
    if matches!(method, "==" | "!=" | "eql?") && arity == 1 && is_core_scalar(ty) {
        return true;
    }
    // A nilable receiver: nil's comparisons are by identity and it answers none of the other reads, which raise.
    match without_nil(ty) {
        Ty::Str => STR_READS.contains(&method),
        Ty::Hash { .. } => HASH_READS.contains(&method),
        Ty::Array { elem } => {
            (method == "join" && arity == 1) || (SCALAR_ARRAY_READS.contains(&method) && arity == 1 && is_core_scalar(elem))
        }
        _ => false,
    }
}

/// `T | nil` as `T`; any other type as itself.
fn without_nil(ty: &Ty) -> &Ty {
    if let Ty::Union { variants } = ty {
        let mut rest = variants.iter().filter(|v| !matches!(v, Ty::Nil));
        if let (Some(only), None) = (rest.next(), rest.next()) {
            return only;
        }
    }
    ty
}

fn typed_scalar(expr: &Expr) -> bool {
    expr.ty.as_ref().is_some_and(is_core_scalar)
}

fn is_core_scalar(ty: &Ty) -> bool {
    match ty {
        Ty::Str | Ty::Sym | Ty::Int | Ty::Float | Ty::Bool | Ty::Nil => true,
        Ty::Union { variants } => !variants.is_empty() && variants.iter().all(is_core_scalar),
        _ => false,
    }
}

/// A bare `"…"` as the source wrote it: not `+"…"` (mutable on purpose),
/// not the file's own path, not already frozen.
fn is_plain_literal(expr: &Expr) -> bool {
    matches!(&*expr.node, ExprNode::Lit { value: Literal::Str { .. } })
        && expr.hint() != &Some(IrHint::MutableStringLiteral)
        && expr.decisions & crate::expr::SOURCE_FILE_PATH == 0
}

fn wrap_freeze(expr: &mut Expr) {
    let span = expr.span;
    let ty = expr.ty.clone();
    let lit = std::mem::replace(expr, Expr::new(span, ExprNode::Lit { value: Literal::Nil }));
    let mut frozen = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(lit),
            method: crate::Symbol::from("freeze"),
            args: Vec::new(),
            block: None,
            parenthesized: false,
        },
    );
    frozen.ty = ty;
    *expr = frozen;
}
