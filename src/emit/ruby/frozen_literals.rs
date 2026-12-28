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
//!   (`STR_READS`, `HASH_READS`), or the separator of an Array's `join`. The
//!   receiver may not be nil: nil answers none of them, and the
//!   NoMethodError it raises carries the arguments (`e.args`).
//!   Not `fetch` (its block gets the key, its KeyError answers it), `dig` or
//!   `values_at` (a missing key goes to the Hash's default proc). An Array's
//!   `include?` calls each element's `==`, so it counts only for an Array of
//!   core scalars.
//!
//! The rules read what Ruby's own methods do, so a method the app's source
//! redefines on a core class, or defines on a class under one (a String
//! column can hold a `class Loud < String`), is left out of them
//! (`CoreChanges`). A receiver typed Hash finds its keys by value:
//! `compare_by_identity` on one is an analysis error.
//!
//! Views run #2633's pass first (`emit_view_pair`), which already wraps the
//! literals it proves safe; a wrapped literal is a `freeze` Send here and is
//! not visited again. A literal with the mutable hint (`+"…"`) or that
//! stands for the source file's path is left alone, as there.

use std::borrow::Cow;

use crate::app::App;
use crate::det::HashSet;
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

/// The core classes a String literal's comparisons and reads run through.
const CORE_CLASSES: &[&str] = &[
    "String", "Symbol", "Integer", "Float", "Numeric", "TrueClass", "FalseClass", "NilClass", "Array", "Hash",
    "Enumerable", "Comparable", "Kernel", "Object", "BasicObject",
];

/// What the app's source changes about the core methods this pass trusts.
/// Read from the text, by name: a file that reopens, refines or subclasses
/// a core class counts for every method it defines, whichever class it
/// defines it on.
#[derive(Default)]
pub(super) struct CoreChanges {
    /// The methods those files define, alias or undefine.
    methods: HashSet<String>,
    /// A change with no name to read: `String.prepend(Loud)`, a
    /// `define_method` whose name is computed, a `freeze` of the app's own.
    unknown: bool,
}

impl CoreChanges {
    pub(super) fn of(app: &App) -> Self {
        let mut changes = CoreChanges::default();
        let under_core = core_subclasses(app);
        for source in &app.sources {
            changes.read(&source.text, &under_core);
        }
        changes
    }

    fn read(&mut self, text: &str, under_core: &HashSet<&str>) {
        let core = |name: &str| is_core(name, under_core);
        let reopened = ["class", "module", "refine"].iter().any(|w| words(text, w).iter().any(|rest| core(constant(rest))))
            || subclasses(text).iter().any(|&(_, parent)| core(parent));
        // `String.class_eval do`, `String.send(:prepend, Loud)`.
        let mut reached = false;
        for name in CORE_CLASSES.iter().chain(under_core) {
            for rest in words(text, name) {
                let call = rest.strip_prefix('.').map_or("", identifier);
                self.unknown = self.unknown || matches!(call, "prepend" | "send" | "public_send" | "__send__");
                reached = reached
                    || matches!(
                        call,
                        "class_eval" | "class_exec" | "module_eval" | "module_exec" | "define_method" | "alias_method"
                            | "undef_method" | "remove_method"
                    );
            }
        }
        if !reopened && !reached {
            return;
        }
        self.unknown = self.unknown || !words(text, "prepend").is_empty();
        for word in ["def", "alias", "undef", "define_method", "alias_method", "undef_method", "remove_method"] {
            for rest in words(text, word) {
                let written = rest.trim_start_matches([' ', '\t', '(']);
                let name = written.trim_start_matches([':', '"', '\'']);
                let name = &name[..name.find([' ', '\t', '\n', '(', ')', ',', ';', '"', '\'']).unwrap_or(name.len())];
                // `define_method(name)` names nothing here, nor does `def #{name}` in an evaluated String.
                let computed = word.ends_with("_method") && !written.starts_with([':', '"', '\'']);
                self.unknown = self.unknown || computed || name.contains("#{") || name == "freeze";
                self.methods.insert(name.to_string());
            }
        }
    }

    /// Whether `method` is still Ruby's own.
    fn keeps(&self, method: &str) -> bool {
        !self.unknown && !self.methods.contains(method) && !(method == "!=" && self.methods.contains("=="))
    }
}

/// The app's classes under a core class, however deep, by the last segment
/// of their name: one file writes `Admin::Loud` where another, inside the
/// module, writes `Loud`.
fn core_subclasses(app: &App) -> HashSet<&str> {
    let declared: Vec<(&str, &str)> = app.sources.iter().flat_map(|source| subclasses(&source.text)).collect();
    let mut found = HashSet::default();
    // Until a round adds none: a parent's file may come after its child's.
    loop {
        let before = found.len();
        for &(name, parent) in &declared {
            // Not a local (`klass = Class.new(String)`): its name says nothing in another file.
            if name.starts_with(char::is_uppercase) && is_core(parent, &found) {
                found.insert(last_segment(name));
            }
        }
        if found.len() == before {
            return found;
        }
    }
}

/// Whether `name` is a core class or one of the app's under it.
fn is_core(name: &str, under_core: &HashSet<&str>) -> bool {
    CORE_CLASSES.contains(&name) || under_core.contains(last_segment(name))
}

/// Each class `text` puts under another, with that parent:
/// `class Loud < String`, `Loud = Class.new(String)`.
fn subclasses(text: &str) -> Vec<(&str, &str)> {
    let written = words(text, "class").into_iter().filter_map(|rest| {
        let (name, parent) = rest.split_once('<')?;
        let name = name.trim().trim_start_matches(':');
        // Not `self.class < String`, nor a `<` further on.
        (name.starts_with(char::is_uppercase) && constant(name) == name).then(|| (name, constant(parent)))
    });
    let built = words(text, "Class").into_iter().filter_map(|rest| {
        let parent = constant(rest.strip_prefix(".new")?);
        let line = text[..text.len() - rest.len() - "Class".len()].trim_end().rsplit('\n').next()?;
        Some((constant(line), parent))
    });
    written.chain(built).collect()
}

fn last_segment(path: &str) -> &str {
    path.rsplit("::").next().unwrap_or(path)
}

/// The text after each `word` of `text` that stands alone, comment lines aside.
fn words<'a>(text: &'a str, word: &str) -> Vec<&'a str> {
    let glued = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(word)
        .filter(|(at, _)| {
            let line = &text[text[..*at].rfind('\n').map_or(0, |n| n + 1)..*at];
            !line.trim_start().starts_with('#')
                && !line.ends_with(glued)
                && !text[at + word.len()..].starts_with(|c: char| glued(c) || c == '?')
        })
        .map(|(at, _)| &text[at + word.len()..])
        .collect()
}

/// The constant `rest` starts with, `::` and an opening parenthesis aside.
fn constant(rest: &str) -> &str {
    let name = rest.trim_start_matches([' ', '\t', '(', ':']);
    &name[..name.find(|c: char| !c.is_alphanumeric() && c != '_' && c != ':').unwrap_or(name.len())]
}

fn identifier(rest: &str) -> &str {
    &rest[..rest.find(|c: char| !c.is_alphanumeric() && c != '_').unwrap_or(rest.len())]
}

/// The class with its unobservable literals frozen, borrowed unchanged
/// when it has none, and for the Spinel tree, where every bare literal is
/// frozen already.
pub(super) fn freeze_unobservable<'a>(lc: &'a LibraryClass, core: &CoreChanges) -> Cow<'a, LibraryClass> {
    if super::expr::spinel_app_emit_enabled() {
        return Cow::Borrowed(lc);
    }
    let any = lc.methods().any(|m| {
        m.params.iter().any(|p| p.default.as_ref().is_some_and(|d| has_unobservable(d, core))) || has_unobservable(&m.body, core)
    });
    if !any {
        return Cow::Borrowed(lc);
    }
    let mut lc = lc.clone();
    for m in lc.methods_mut() {
        for p in &mut m.params {
            if let Some(d) = &mut p.default {
                freeze_in(d, core);
            }
        }
        freeze_in(&mut m.body, core);
    }
    Cow::Owned(lc)
}

/// Whether `expr` holds a literal `freeze_in` would freeze.
fn has_unobservable(expr: &Expr, core: &CoreChanges) -> bool {
    if let ExprNode::Send { recv: Some(r), method, args, block, .. } = &*expr.node {
        let (recv_ok, args_ok) = unobservable(r, method.as_str(), args, block.is_some(), core);
        if recv_ok || args_ok.iter().any(|ok| *ok) {
            return true;
        }
    }
    let mut found = false;
    expr.node.for_each_child(&mut |c| found = found || has_unobservable(c, core));
    found
}

/// Wraps every unobservable literal under `expr` in `.freeze`.
fn freeze_in(expr: &mut Expr, core: &CoreChanges) {
    if let ExprNode::Send { recv: Some(r), method, args, block, .. } = &mut *expr.node {
        let (recv_ok, args_ok) = unobservable(r, method.as_str(), args, block.is_some(), core);
        if recv_ok {
            wrap_freeze(r);
        }
        for (arg, ok) in args.iter_mut().zip(args_ok) {
            if ok {
                wrap_freeze(arg);
            }
        }
    }
    expr.node.for_each_child_mut(&mut |c| freeze_in(c, core));
}

/// For `recv.<method>(args)`: whether the receiver, and which arguments,
/// are plain literals no code can observe there.
fn unobservable(recv: &Expr, method: &str, args: &[Expr], has_block: bool, core: &CoreChanges) -> (bool, Vec<bool>) {
    if !core.keeps(method) {
        return (false, Vec::new());
    }
    let recv_is_lit = is_plain_literal(recv);
    let recv_ok = recv_is_lit
        && !has_block
        && (FRESH_RESULT.contains(&method) || (FRESH_WITH_REPLACEMENT.contains(&method) && args.len() == 2))
        && (!DISPATCHING_COMPARE.contains(&method) || args.iter().all(|a| is_plain_literal(a) || typed_scalar(a)));
    let recv_ty = if recv_is_lit { Some(&Ty::Str) } else { recv.ty.as_ref() };
    // With a block, no argument: a block may be handed one (`fetch`'s gets its key).
    let args_ok = args.iter().map(|a| !has_block && is_plain_literal(a) && reads_argument(recv_ty, method, args.len(), core)).collect();
    (recv_ok, args_ok)
}

/// Whether `recv.<method>` only reads its arguments.
fn reads_argument(ty: Option<&Ty>, method: &str, arity: usize, core: &CoreChanges) -> bool {
    let Some(ty) = ty else { return false };
    if matches!(method, "==" | "!=" | "eql?") && arity == 1 && is_core_scalar(ty) {
        return true;
    }
    match ty {
        Ty::Str => STR_READS.contains(&method),
        Ty::Hash { .. } => HASH_READS.contains(&method) && core.keeps("hash") && core.keeps("eql?"),
        Ty::Array { elem } => {
            (method == "join" && arity == 1)
                || (SCALAR_ARRAY_READS.contains(&method) && arity == 1 && is_core_scalar(elem) && core.keeps("=="))
        }
        _ => false,
    }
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
