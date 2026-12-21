//! Recognize a model's `as_json` body as an ORDERED LIST OF JSON PAIRS.
//!
//! This is the analysis half of monomorphizing inline `render json:`.
//! A strict target has no reflective encoder to fall back on, so the
//! only way to serialize a model is to know its key set at transpile
//! time. Rails apps do not declare that key set — they compute it, in
//! one of two idioms the corpus uses:
//!
//!   A. entry-list + walk (lobsters Story, Comment)
//!
//! ```text
//! h = [ :short_id, { comment_count: :comments_count },
//!       { tags: self.tags.map(&:tag).sort } ]
//! js = {}
//! h.each { |k| ... js[k] = self.send(k) ... }
//! js
//! ```
//!
//!   B. attrs + `super(only:)` + post-hoc writes (lobsters User, Message)
//!
//! ```text
//! attrs = [ :username, :created_at ]
//! attrs.push :karma if !self.is_admin?
//! h = super(only: attrs)          # → `_as_json_only` (as_json_super)
//! h[:avatar_url] = self.avatar_url
//! h
//! ```
//!
//! Both are STATEMENT SEQUENCES that build a shape, not declarations of
//! one, so recognizing them is an abstract interpretation over a small
//! closed statement language — not a general partial evaluator. The
//! output is a `Vec<JsonPair>` an emitter can turn into straight-line
//! `io << "\"k\":" << …` appends, the same shape
//! `jbuilder_to_library` already produces for `*.json.jbuilder`.
//!
//! WHAT THIS DELIBERATELY DOES NOT DO. It does not evaluate. A pair
//! whose presence depends on a runtime test (`karma` only for
//! non-admins) keeps that test as `JsonPair::cond` for the emitter to
//! wrap an `if` around — the key set stays row-dependent, because in
//! Rails it IS row-dependent. Folding it away would emit JSON that
//! differs from Rails.
//!
//! Anything outside the two idioms returns `Err`. The caller ledgers
//! that as modeling debt and leaves the arm dropped, which is what the
//! `respond_to` flattening already does today — so an unrecognized
//! `as_json` degrades to exactly the current behavior, never to wrong
//! JSON.

use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::Symbol;

/// How one pair's value is produced.
#[derive(Clone, Debug)]
pub enum PairValue {
    /// Call a reader on self: `self.<name>`. Both a bare `:sym` entry
    /// and a `{ key: :sym }` rename lower to this — the rename only
    /// changes the KEY, never how the value is fetched.
    Reader(Symbol),
    /// An expression written out in the source, used verbatim
    /// (`{ tags: self.tags.map(&:tag).sort }`).
    Computed(Expr),
}

/// One key/value pair in the serialized object, in source order.
#[derive(Clone, Debug)]
pub struct JsonPair {
    pub key: Symbol,
    pub value: PairValue,
    /// Runtime guard on this pair's PRESENCE (not its value). `None`
    /// for the common unconditional pair.
    pub cond: Option<Expr>,
    /// Named in `super(only: …)`: Rails keeps it only when it is an attribute.
    pub only: bool,
}

/// Why an `as_json` body was declined. Carried into the caller's
/// diagnostic so the ledger says which construct blocked it rather
/// than just "unsupported".
pub type ShapeError = &'static str;

/// Recognize `body` as an ordered pair list, or explain why not.
pub fn as_json_pairs(body: &Expr) -> Result<Vec<JsonPair>, ShapeError> {
    dedupe_keys(as_json_pairs_raw(body)?)
}

/// Collapse repeated keys the way the Hash these statements build
/// would. lobsters `Story#as_json` lists `:score` TWICE; Ruby's
/// `js[:score] = …` runs twice and leaves ONE entry — at the FIRST
/// insertion's position, holding the LAST assignment's value. Emitting
/// both would put a duplicate key in the JSON, which is not what Rails
/// sends.
///
/// A repeat involving a CONDITIONAL pair is declined rather than
/// merged: which value survives then depends on which guards fire, and
/// that is not a question this analysis can answer.
pub(crate) fn dedupe_keys(pairs: Vec<JsonPair>) -> Result<Vec<JsonPair>, ShapeError> {
    let mut out: Vec<JsonPair> = Vec::new();
    for p in pairs {
        // Not folded into an `only:` entry the caller may yet drop (no attribute of that name): the write would go
        // with it. The caller dedupes again once it has filtered.
        match out.iter_mut().find(|q| q.key == p.key && q.only == p.only) {
            None => out.push(p),
            Some(prev) => {
                if prev.cond.is_some() || p.cond.is_some() {
                    return Err("a repeated key is conditional");
                }
                // Keep the earlier position, take the later value.
                prev.value = p.value;
            }
        }
    }
    Ok(out)
}

fn as_json_pairs_raw(body: &Expr) -> Result<Vec<JsonPair>, ShapeError> {
    let stmts = seq_stmts(body);
    if stmts.is_empty() {
        return Err("empty as_json body");
    }
    // The two idioms are told apart by what the built-up list feeds:
    // an `each` walk (A) or a `super(only:)` call (B). Both start by
    // assigning an array literal to a local, so dispatch on the tail
    // rather than the head.
    if find_only_call(&stmts).is_some() {
        pairs_from_attrs_idiom(&stmts)
    } else {
        pairs_from_entry_list_idiom(&stmts)
    }
}

// ── idiom B: attrs + super(only:) + post-hoc writes ────────────────

fn pairs_from_attrs_idiom(stmts: &[&Expr]) -> Result<Vec<JsonPair>, ShapeError> {
    let only_at = find_only_call(stmts).ok_or("no `super(only:)` call")?;
    let mut pairs: Vec<JsonPair> = Vec::new();
    // `super(only: [:a, :b])`, the list written in place: no statement before the call builds it.
    if let Some(list) = only_arg_list(stmts[only_at]) {
        if only_at != 0 {
            return Err("statements before `super(only: [...])`");
        }
        for el in list {
            let sym = lit_sym(el).ok_or("attrs entry is not a symbol literal")?;
            pairs.push(JsonPair { key: sym.clone(), value: PairValue::Reader(sym), cond: None, only: true });
        }
    }
    let attrs_var = if pairs.is_empty() {
        only_arg_local(stmts[only_at]).ok_or("`only:` argument is not a local")?
    } else {
        Symbol::from("")
    };

    // Statements BEFORE the super() build the attribute list; every
    // one of them must be recognized, or the key set we derive is not
    // the key set Rails would produce.
    for stmt in &stmts[..only_at] {
        let (inner, cond) = split_guard(stmt);
        match &*inner.node {
            // `attrs = [ :a, :b ]`
            ExprNode::Assign { target: LValue::Var { name, .. }, value }
                if name == &attrs_var =>
            {
                if cond.is_some() {
                    return Err("conditional assignment to the attrs list");
                }
                for el in array_elements(value).ok_or("attrs list is not an array literal")? {
                    let sym = lit_sym(el).ok_or("attrs entry is not a symbol literal")?;
                    pairs.push(JsonPair { key: sym.clone(), value: PairValue::Reader(sym), cond: None, only: true });
                }
            }
            // `attrs.push :x` / `attrs.push :x, :y`, optionally guarded.
            ExprNode::Send { recv: Some(recv), method, args, .. }
                if method.as_str() == "push" && is_named_local(recv, &attrs_var) =>
            {
                for a in args {
                    let sym = lit_sym(a).ok_or("pushed attr is not a symbol literal")?;
                    pairs.push(JsonPair {
                        key: sym.clone(),
                        value: PairValue::Reader(sym),
                        cond: cond.cloned(),
                        only: true,
                    });
                }
            }
            _ => return Err("unrecognized statement before `super(only:)`"),
        }
    }

    // The super() assigns the base hash; everything after it either
    // writes another pair or is the trailing read of that hash.
    let hash_var = assign_target_local(stmts[only_at]).ok_or("`super(only:)` result unassigned")?;
    for stmt in &stmts[only_at + 1..] {
        let (inner, cond) = split_guard(stmt);
        // Trailing `h` — the return.
        if is_named_local(inner, &hash_var) {
            continue;
        }
        match &*inner.node {
            // `h[:k] = v` reaches the IR as a `[]=` Send, not an
            // `Assign`/`LValue::Index` — index writes are ordinary
            // method calls once ingested.
            ExprNode::Send { recv: Some(recv), method, args, .. }
                if method.as_str() == "[]="
                    && args.len() == 2
                    && is_named_local(recv, &hash_var) =>
            {
                let key = lit_sym(&args[0]).ok_or("hash write key is not a symbol literal")?;
                pairs.push(JsonPair {
                    key,
                    value: PairValue::Computed(args[1].clone()),
                    cond: cond.cloned(),
                    only: false,
                });
            }
            _ => return Err("unrecognized statement after `super(only:)`"),
        }
    }
    Ok(pairs)
}

// ── idiom A: entry list + each walk ────────────────────────────────

fn pairs_from_entry_list_idiom(stmts: &[&Expr]) -> Result<Vec<JsonPair>, ShapeError> {
    // The first array-literal assignment is the entry list. Its walk
    // is not interpreted: the `h.each` body is boilerplate that
    // dispatches on each entry's SHAPE, and we read the shapes
    // directly off the literal instead.
    let mut entries: Option<(Symbol, Vec<Expr>)> = None;
    for stmt in stmts {
        if let ExprNode::Assign { target: LValue::Var { name, .. }, value } = &*stmt.node {
            if let Some(els) = array_elements(value) {
                entries = Some((name.clone(), els.to_vec()));
                break;
            }
        }
    }
    let (list_var, els) = entries.ok_or("no entry-list array literal")?;

    let mut pairs: Vec<JsonPair> = Vec::new();
    for el in &els {
        // Bare `:sym` — key and reader are the same name.
        if let Some(sym) = lit_sym(el) {
            pairs.push(JsonPair { key: sym.clone(), value: PairValue::Reader(sym), cond: None, only: false });
            continue;
        }
        // `{ key: <value> }` — exactly one entry per Rails' idiom.
        let (k, v) = single_hash_entry(el).ok_or("entry is neither a symbol nor a 1-key hash")?;
        let key = lit_sym(&k).ok_or("entry-hash key is not a symbol literal")?;
        // `{ comment_count: :comments_count }` renames the key and
        // reads a DIFFERENT reader; `{ tags: <expr> }` carries the
        // value itself. That is precisely the `is_a?(Symbol)` test the
        // walk performs at runtime — answered here, statically.
        let value = match lit_sym(&v) {
            Some(reader) => PairValue::Reader(reader),
            None => PairValue::Computed(v.clone()),
        };
        pairs.push(JsonPair { key, value, cond: None, only: false });
    }

    // A `push` onto the entry list after the literal would add pairs
    // this reader has not accounted for. Story guards one on
    // `options[:with_comments]`, which is false for the no-argument
    // `as_json` every `render json:` site calls — but proving that
    // belongs to the call-site specializer, not here, so decline and
    // let the caller ledger it rather than silently emit a key set
    // that is wrong whenever options are passed.
    // Scan the WHOLE body, not just top-level statements: Story's push
    // rides an `if` modifier, and a guard shape this reader does not
    // recognize must not be the reason a push slips past. Missing one
    // would mean emitting a key set that silently disagrees with Rails.
    // An unguarded top-level `list.push(k: v)` (what `as_json_pairs_for_keyword_call` leaves of a guard the call's keys
    // decide) is one more entry, read as the literal's are.
    let mut pushed: Vec<usize> = Vec::new();
    // Not a push after the walk: the hash holds only the entries the list had when `each` ran.
    let walk_at = stmts
        .iter()
        .position(|s| matches!(&*s.node, ExprNode::Send { recv: Some(r), method, block: Some(_), .. } if method.as_str() == "each" && is_named_local(r, &list_var)))
        .unwrap_or(stmts.len());
    for (i, stmt) in stmts.iter().enumerate() {
        if let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*stmt.node
            && method.as_str() == "push"
            && is_named_local(recv, &list_var)
            && i < walk_at
        {
            for el in args {
                if let Some(sym) = lit_sym(el) {
                    pairs.push(JsonPair { key: sym.clone(), value: PairValue::Reader(sym), cond: None, only: false });
                    continue;
                }
                let (k, v) = single_hash_entry(el).ok_or("pushed entry is neither a symbol nor a 1-key hash")?;
                let key = lit_sym(&k).ok_or("pushed entry key is not a symbol literal")?;
                let value = match lit_sym(&v) {
                    Some(reader) => PairValue::Reader(reader),
                    None => PairValue::Computed(v.clone()),
                };
                pairs.push(JsonPair { key, value, cond: None, only: false });
            }
            pushed.push(i);
        }
    }
    for (i, stmt) in stmts.iter().enumerate() {
        if !pushed.contains(&i) && contains_push_to(stmt, &list_var) {
            return Err("entry list is extended by `push` after the literal");
        }
    }

    // Every OTHER statement must be one the idiom is made of: the result
    // hash opened empty, the walk over the list, a post-hoc
    // `json[:k] = v` write, or the trailing read that returns the hash.
    // Current upstream lobsters `Story#as_json` appends two keys after
    // the walk (`json[:short_id_url] = Routes.story_short_id_url self`);
    // reading the list alone dropped them without a word, which is the
    // one outcome this recognizer exists to rule out. A statement this
    // does not know could write a key too, so it declines.
    let mut hash_var: Option<Symbol> = None;
    for (i, stmt) in stmts.iter().enumerate() {
        if pushed.contains(&i) {
            continue;
        }
        let (inner, cond) = split_guard(stmt);
        match &*inner.node {
            ExprNode::Assign { target: LValue::Var { name, .. }, value } => {
                if name == &list_var && array_elements(value).is_some() {
                    continue;
                }
                if cond.is_none() && hash_var.is_none() && is_empty_hash(value) {
                    hash_var = Some(name.clone());
                    continue;
                }
                return Err("unrecognized assignment in the entry-list idiom");
            }
            ExprNode::Send { recv: Some(recv), method, block: Some(_), .. }
                if method.as_str() == "each" && is_named_local(recv, &list_var) && cond.is_none() => {}
            ExprNode::Send { recv: Some(recv), method, args, .. }
                if method.as_str() == "[]="
                    && args.len() == 2
                    && hash_var.as_ref().is_some_and(|h| is_named_local(recv, h)) =>
            {
                let key = lit_sym(&args[0]).ok_or("hash write key is not a symbol literal")?;
                pairs.push(JsonPair {
                    key,
                    value: PairValue::Computed(args[1].clone()),
                    cond: cond.cloned(),
                    only: false,
                });
            }
            _ if i == stmts.len() - 1
                && cond.is_none()
                && hash_var.as_ref().is_some_and(|h| is_named_local(inner, h)) => {}
            _ => return Err("unrecognized statement in the entry-list idiom"),
        }
    }
    match &hash_var {
        Some(h) if stmts.last().is_some_and(|s| is_named_local(s, h)) => Ok(pairs),
        _ => Err("the entry-list idiom does not return its result hash"),
    }
}

// ── shape helpers ──────────────────────────────────────────────────

/// Flatten a method body to its top-level statements.
fn seq_stmts(body: &Expr) -> Vec<&Expr> {
    match &*body.node {
        ExprNode::Seq { exprs } => exprs.iter().collect(),
        _ => vec![body],
    }
}

/// Peel a trailing-`if` guard: `expr if cond` parses as an `If` with an
/// empty else. Returns the guarded expression and the condition.
fn split_guard(stmt: &Expr) -> (&Expr, Option<&Expr>) {
    if let ExprNode::If { cond, then_branch, else_branch } = &*stmt.node {
        if is_empty_expr(else_branch) {
            return (then_branch, Some(cond));
        }
    }
    (stmt, None)
}

fn is_empty_expr(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Seq { exprs } => exprs.is_empty(),
        // An `expr if cond` modifier renders its missing else as nil on
        // some paths and as an empty Seq on others; both mean "no else".
        ExprNode::Lit { value: Literal::Nil } => true,
        _ => false,
    }
}

fn array_elements(e: &Expr) -> Option<&[Expr]> {
    match &*e.node {
        ExprNode::Array { elements, .. } => Some(elements),
        _ => None,
    }
}

fn lit_sym(e: &Expr) -> Option<Symbol> {
    match &*e.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
        _ => None,
    }
}

fn single_hash_entry(e: &Expr) -> Option<(Expr, Expr)> {
    match &*e.node {
        ExprNode::Hash { entries, .. } if entries.len() == 1 => {
            Some((entries[0].0.clone(), entries[0].1.clone()))
        }
        _ => None,
    }
}

/// True when `e` reads as the named local. Prism renders a bare local
/// read as `Var`, but a receiverless argless `Send` shows up for names
/// it could not resolve to a local slot, so accept both.
fn is_named_local(e: &Expr, name: &Symbol) -> bool {
    match &*e.node {
        ExprNode::Var { name: n, .. } => n == name,
        ExprNode::Send { recv: None, method, args, block: None, .. } => {
            method == name && args.is_empty()
        }
        _ => false,
    }
}

/// Index of the statement assigning `super(only: …)`'s result. Runs
/// AFTER `as_json_super`, so the call is `_as_json_only(attrs)`; the
/// raw `Super` form is accepted too so this reads correctly on an
/// un-grounded body.
fn find_only_call(stmts: &[&Expr]) -> Option<usize> {
    stmts.iter().position(|s| {
        let value = match &*s.node {
            ExprNode::Assign { value, .. } => value,
            _ => return false,
        };
        match &*value.node {
            ExprNode::Send { recv: None, method, .. } => method.as_str() == "_as_json_only",
            ExprNode::Super { args: Some(_), .. } => true,
            _ => false,
        }
    })
}

fn only_arg_local(stmt: &Expr) -> Option<Symbol> {
    let value = match &*stmt.node {
        ExprNode::Assign { value, .. } => value,
        _ => return None,
    };
    let arg = match &*value.node {
        ExprNode::Send { args, .. } if args.len() == 1 => &args[0],
        ExprNode::Super { args: Some(args), .. } if args.len() == 1 => &args[0],
        _ => return None,
    };
    // `super(only: attrs)` hands over a one-entry kwarg Hash; the
    // `_as_json_only(attrs)` rewrite has already unwrapped it. Accept
    // both so this reads the same before and after `as_json_super`.
    let arg = match single_hash_entry(arg) {
        Some((k, v)) if lit_sym(&k).map(|s| s.as_str() == "only").unwrap_or(false) => {
            return local_name(&v)
        }
        Some(_) => return None,
        None => arg,
    };
    match &*arg.node {
        ExprNode::Var { name, .. } => Some(name.clone()),
        ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() => {
            Some(method.clone())
        }
        _ => None,
    }
}

/// The array literal a `super(only: [...])` (or its `_as_json_only([...])` rewrite) names in place.
fn only_arg_list(stmt: &Expr) -> Option<&[Expr]> {
    let ExprNode::Assign { value, .. } = &*stmt.node else { return None };
    let arg = match &*value.node {
        ExprNode::Send { args, .. } if args.len() == 1 => &args[0],
        ExprNode::Super { args: Some(args), .. } if args.len() == 1 => &args[0],
        _ => return None,
    };
    match &*arg.node {
        ExprNode::Hash { entries, .. } => match entries.as_slice() {
            [(k, v)] if lit_sym(k).is_some_and(|s| s.as_str() == "only") => array_elements(v),
            _ => None,
        },
        _ => array_elements(arg),
    }
}

/// Recursively true when `e` contains `<name>.push(...)` anywhere.
fn contains_push_to(e: &Expr, name: &Symbol) -> bool {
    if let ExprNode::Send { recv: Some(recv), method, .. } = &*e.node {
        if method.as_str() == "push" && is_named_local(recv, name) {
            return true;
        }
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| {
        if !found && contains_push_to(c, name) {
            found = true;
        }
    });
    found
}

/// A bare local read, in either spelling Prism produces.
fn local_name(e: &Expr) -> Option<Symbol> {
    match &*e.node {
        ExprNode::Var { name, .. } => Some(name.clone()),
        ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() => {
            Some(method.clone())
        }
        _ => None,
    }
}

fn assign_target_local(stmt: &Expr) -> Option<Symbol> {
    match &*stmt.node {
        ExprNode::Assign { target: LValue::Var { name, .. }, .. } => Some(name.clone()),
        _ => None,
    }
}

// ── call-site specialization ───────────────────────────────────────

/// Recognize `as_json` AS CALLED WITH NO ARGUMENTS.
///
/// `render json: <expr>` serializes through a bare `as_json`, so the
/// options parameter is bound to its default. Rails bodies branch on
/// that parameter to offer opt-in extras — lobsters `Story#as_json`
/// carries
///
/// ```text
/// h.push(comments: options[:with_comments]) if options && options[:with_comments]
/// ```
///
/// which makes its key set argument-dependent, so the per-model
/// [`as_json_pairs`] declines it. Bound to `{}` the guard is decidably
/// false, the push is unreachable, and the remaining body is the plain
/// entry-list idiom. Specializing to the ACTUAL call is what turns
/// "argument-dependent" back into "known".
///
/// Deliberately narrow. Only guards whose value is settled by the
/// options binding alone are folded; a guard reading anything else
/// (`self.is_admin?`) is left exactly where it is, to be preserved as a
/// runtime condition by the recognizer. Folding a guard we cannot
/// actually decide would silently emit the wrong key set, which is
/// worse than declining — so `Unknown` never folds.
pub fn as_json_pairs_for_no_arg_call(
    params: &[crate::dialect::Param],
    body: &Expr,
) -> Result<Vec<JsonPair>, ShapeError> {
    // Zero params: nothing to bind, the body is already the specialized
    // one. More than one: not the `as_json(options = {})` shape.
    let opts = match params {
        [] => return as_json_pairs(body),
        [p] => p,
        _ => return Err("as_json takes more than one parameter"),
    };
    match opts.default.as_ref().map(|d| is_empty_hash(d)) {
        Some(true) => {}
        // No default, or a default we cannot read as the empty hash: we
        // do not know what a bare call binds, so do not pretend to.
        _ => return Err("options parameter has no `= {}` default"),
    }
    as_json_pairs(&drop_statements_guarded_false(body, &opts.name))
}

/// `as_json(k: v, …)`, the keys known and each value a non-nil `ty`: the statements their guards decide are kept
/// unguarded or dropped, and each `<opts>[:k]` read becomes the local `k` of that type (the writer's parameter).
pub fn as_json_pairs_for_keyword_call(
    params: &[crate::dialect::Param],
    body: &Expr,
    given: &[(Symbol, crate::ty::Ty)],
) -> Result<Vec<JsonPair>, ShapeError> {
    let [opts] = params else { return Err("as_json takes no single options parameter") };
    let opts = &opts.name;
    let mut kept: Vec<Expr> = Vec::new();
    for stmt in seq_stmts(body) {
        let (inner, cond) = split_guard(stmt);
        match cond.map(|c| eval_under_keys(c, opts, given)) {
            None => kept.push(stmt.clone()),
            // Not kept as one statement: an `if … end` body is a Seq, and the idioms read top-level statements.
            Some(Truth::True) => kept.extend(seq_stmts(inner).into_iter().cloned()),
            Some(Truth::False) => {}
            Some(Truth::Unknown) => return Err("a guard on the options is not decided by the call's keys"),
        }
    }
    // Not read as one list: a second top-level assignment replaces it (`attrs = [:title]` under a kept guard), which
    // the idioms would read as more entries.
    let mut assigned: Vec<&Symbol> = Vec::new();
    for stmt in &kept {
        if let ExprNode::Assign { target: crate::expr::LValue::Var { name, .. }, .. } = &*stmt.node {
            if assigned.contains(&name) {
                return Err("a local the body reads is assigned again");
            }
            assigned.push(name);
        }
    }
    let mut body = Expr::new(body.span, ExprNode::Seq { exprs: kept });
    let mut stray = false;
    bind_option_reads(&mut body, opts, given, &mut stray);
    if stray {
        return Err("the options are read other than by a key the call passes");
    }
    as_json_pairs(&body)
}

/// The writer's parameter for option `k`: not `k` itself, which the writer's own locals (its `io`) could shadow.
pub(crate) fn option_param(k: &Symbol) -> Symbol {
    Symbol::from(format!("option_{}", k.as_str()))
}

fn option_key(e: &Expr, opts: &Symbol) -> Option<Symbol> {
    let ExprNode::Send { recv: Some(r), method, args, .. } = &*e.node else { return None };
    if method.as_str() != "[]" || !is_named_local(r, opts) {
        return None;
    }
    match args.as_slice() {
        [k] => lit_sym(k),
        _ => None,
    }
}

fn eval_under_keys(e: &Expr, opts: &Symbol, given: &[(Symbol, crate::ty::Ty)]) -> Truth {
    if is_named_local(e, opts) {
        return Truth::True;
    }
    if let Some(k) = option_key(e, opts) {
        return if given.iter().any(|(g, _)| g == &k) { Truth::True } else { Truth::False };
    }
    match &*e.node {
        ExprNode::BoolOp { op, left, right, .. } => {
            let (l, r) = (eval_under_keys(left, opts, given), eval_under_keys(right, opts, given));
            match op {
                // Not decided by the right operand alone: an unknown left one still runs first (`fail! && options[:k]`).
                crate::expr::BoolOpKind::And => match (l, r) {
                    (Truth::False, _) | (Truth::True, Truth::False) => Truth::False,
                    (Truth::True, Truth::True) => Truth::True,
                    _ => Truth::Unknown,
                },
                crate::expr::BoolOpKind::Or => match (l, r) {
                    (Truth::True, _) | (Truth::False, Truth::True) => Truth::True,
                    (Truth::False, Truth::False) => Truth::False,
                    _ => Truth::Unknown,
                },
            }
        }
        _ => Truth::Unknown,
    }
}

fn bind_option_reads(e: &mut Expr, opts: &Symbol, given: &[(Symbol, crate::ty::Ty)], stray: &mut bool) {
    if let Some(k) = option_key(e, opts) {
        match given.iter().find(|(g, _)| g == &k) {
            Some((_, ty)) => {
                let span = e.span;
                *e = Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: option_param(&k) });
                e.ty = Some(ty.clone());
            }
            None => *stray = true,
        }
        return;
    }
    if is_named_local(e, opts) {
        *stray = true;
        return;
    }
    e.node.for_each_child_mut(&mut |c| bind_option_reads(c, opts, given, stray));
}

/// Truthiness of an expression under `<opts> = {}`, when decidable.
#[derive(Clone, Copy, PartialEq)]
enum Truth {
    True,
    False,
    Unknown,
}

/// Rebuild `body` without the statements whose guard is decidably false
/// under the empty-hash binding.
fn drop_statements_guarded_false(body: &Expr, opts: &Symbol) -> Expr {
    let stmts = seq_stmts(body);
    let kept: Vec<Expr> = stmts
        .iter()
        .filter(|s| {
            let (_, cond) = split_guard(s);
            match cond {
                Some(c) => eval_under_empty_hash(c, opts) != Truth::False,
                None => true,
            }
        })
        .map(|s| (*s).clone())
        .collect();
    Expr::new(body.span, ExprNode::Seq { exprs: kept })
}

/// Evaluate `e`'s truthiness given `<opts>` is an empty Hash. Anything
/// this does not model answers `Unknown`, which never folds.
fn eval_under_empty_hash(e: &Expr, opts: &Symbol) -> Truth {
    // A bare `options` read. An empty Hash is TRUTHY in Ruby — only nil
    // and false are falsy — so `options && options[:k]` hinges on the
    // index, not on the hash.
    if is_named_local(e, opts) {
        return Truth::True;
    }
    match &*e.node {
        ExprNode::Lit { value: Literal::Nil } => Truth::False,
        ExprNode::Lit { value: Literal::Bool { value } } => {
            if *value { Truth::True } else { Truth::False }
        }
        ExprNode::BoolOp { op, left, right, .. } => {
            let (l, r) = (
                eval_under_empty_hash(left, opts),
                eval_under_empty_hash(right, opts),
            );
            match op {
                // `a && b` is false if EITHER side is; true only if both
                // are known true.
                crate::expr::BoolOpKind::And => match (l, r) {
                    (Truth::False, _) | (_, Truth::False) => Truth::False,
                    (Truth::True, Truth::True) => Truth::True,
                    _ => Truth::Unknown,
                },
                crate::expr::BoolOpKind::Or => match (l, r) {
                    (Truth::True, _) | (_, Truth::True) => Truth::True,
                    (Truth::False, Truth::False) => Truth::False,
                    _ => Truth::Unknown,
                },
            }
        }
        ExprNode::Send { recv, method, args, .. } => {
            let recv_is_opts = recv.as_ref().map(|r| is_named_local(r, opts)).unwrap_or(false);
            match method.as_str() {
                // `options[:k]` on an empty hash is nil — the whole
                // point of the specialization.
                "[]" if recv_is_opts && args.len() == 1 => Truth::False,
                "empty?" if recv_is_opts => Truth::True,
                "any?" | "present?" if recv_is_opts => Truth::False,
                // `nil?` on the hash itself, not on a lookup.
                "nil?" if recv_is_opts => Truth::False,
                "!" if args.is_empty() => match recv
                    .as_ref()
                    .map(|r| eval_under_empty_hash(r, opts))
                    .unwrap_or(Truth::Unknown)
                {
                    Truth::True => Truth::False,
                    Truth::False => Truth::True,
                    Truth::Unknown => Truth::Unknown,
                },
                _ => Truth::Unknown,
            }
        }
        _ => Truth::Unknown,
    }
}

fn is_empty_hash(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Hash { entries, .. } if entries.is_empty())
}
