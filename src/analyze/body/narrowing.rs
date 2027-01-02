//! Flow-sensitive type narrowing through nil and class checks.
//!
//! When the body-typer sees an `if` whose condition pattern-matches
//! as a narrowing predicate (`x.nil?`, `x == nil`, `!x.nil?`,
//! `x.is_a?(T)`, etc.), the branches are analyzed under derived
//! [`Ctx`]s where the variable's type has been narrowed to reflect
//! what the condition guarantees.
//!
//! Built-in Hash `case` arms reuse the class-check predicate. Literal
//! patterns and exclusions from earlier case arms are not refined.
//!
//! Called from the `If` and `Case` arms in the body-typer's `compute` match.

use std::sync::Arc;

use crate::expr::{BoolOpKind, Expr, ExprNode, LValue, Literal, MatchPattern, Pattern};
use crate::ident::{ClassId, Symbol};
use crate::ty::Ty;

use super::Ctx;

#[derive(Clone)]
pub(super) struct AliasEntry {
    pred: NarrowPred,
    /// True when the alias RHS typed as `Ty::Bool` (cannot be `nil`),
    /// so resolving a lone leaf predicate directly preserves `is_a_settled`
    /// and `query_class_objects` without losing `IsTruthy(alias)` narrowing.
    bool_valued: bool,
}

pub(super) struct SavedDeferred {
    writes: Option<Arc<crate::det::HashSet<Symbol>>>,
    wildcard: bool,
}

#[derive(Clone, Default)]
pub(super) struct WriteSummary {
    pub written: crate::det::HashSet<Symbol>,
    pub closure_written: crate::det::HashSet<Symbol>,
    pub dynamic: bool,
    pub wildcard: bool,
}

impl WriteSummary {
    pub(super) fn is_empty(&self) -> bool {
        self.written.is_empty()
            && self.closure_written.is_empty()
            && !self.dynamic
            && !self.wildcard
    }

    pub(super) fn merge(&mut self, other: &WriteSummary) {
        self.written.extend(other.written.iter().cloned());
        self.closure_written.extend(other.closure_written.iter().cloned());
        self.dynamic |= other.dynamic;
        self.wildcard |= other.wildcard;
    }
}

#[derive(Clone, Default)]
pub struct PredAliases {
    aliases: Option<Arc<crate::det::HashMap<Symbol, AliasEntry>>>,
    /// Names inserted into `ctx.local_bindings` solely by `VarKey::Reader`
    /// narrowing. ALWAYS maintained (even when `track_pred_aliases` is false)
    /// so `var_key` never mistakes a narrowed reader for a real local.
    /// Cleared when shadowed by an actual local binding.
    reader_narrowed: Option<Arc<crate::det::HashSet<Symbol>>>,
    /// Locals written by any closure (`Lambda`) already evaluated earlier in
    /// the enclosing scope (which may be invoked later and rebind that local).
    closure_written: Option<Arc<crate::det::HashSet<Symbol>>>,
    /// Locals written later in an enclosing `Seq`, loop (`While`),
    /// `BeginRescue`, `If`/`BoolOp`/`Case`/`CaseMatch`, an enclosing
    /// `Assign`/`OpAssign`/`MultiAssign`'s local targets, a multi-child
    /// expression, or a repeating `Lambda` body. Any `Lambda` entered while
    /// these are live drops outer aliases touching them, preventing stale
    /// captures on deferred invocation.
    deferred_writes: Option<Arc<crate::det::HashSet<Symbol>>>,
    deferred_wildcard: bool,
    /// Set when a dynamic local escape is observed. Disables all predicate
    /// aliases for the remainder of the scope.
    dynamic_locals: bool,
    /// Monotonic counter incremented whenever an alias is inserted into `aliases`.
    alias_generation: u32,
    /// When true, the current non-control-flow expression subtree's unshadowed
    /// writes have already been merged into `deferred_writes` / `deferred_wildcard`.
    /// Scoped strictly downward to the verified subtree and reset to `false` on
    /// `Lambda` entry (where `own_locals` are cleared from `deferred_writes`), so
    /// nested children skip redundant write re-walks in O(1).
    deferred_subtree_merged: bool,
    /// When equal to `alias_generation` (and non-zero), the current
    /// non-control-flow expression subtree has already been verified to contain
    /// no writes touching any currently-live alias and no dynamic local writes.
    ///
    /// Invariant: a `Ctx` with `verified_clean_gen == alias_generation` or
    /// `deferred_subtree_merged == true` is ONLY passed downward into the exact
    /// subtree that was verified, never returned upward or reused for sibling
    /// statements/expressions. Any mutation to `aliases` (insertion) increments
    /// `alias_generation` (invalidating the cache), and `Lambda` / `Seq` entry
    /// resets `verified_clean_gen = 0` (and `Lambda` resets `deferred_subtree_merged = false`).
    verified_clean_gen: u32,
}

impl PredAliases {
    pub(super) fn resolve(&self, name: &Symbol) -> Option<NarrowPred> {
        if self.dynamic_locals {
            return None;
        }
        let entry = self.aliases.as_ref()?.get(name)?;
        if !entry.bool_valued || matches!(entry.pred, NarrowPred::Compound { .. }) {
            let (mut if_true, if_false) = entry.pred.clone().sides();
            if_true.push(NarrowPred::IsTruthy(VarKey::Local(name.clone())));
            Some(NarrowPred::Compound { if_true, if_false })
        } else {
            Some(entry.pred.clone())
        }
    }

    fn raw_entry(&self, name: &Symbol) -> Option<&AliasEntry> {
        if self.dynamic_locals {
            return None;
        }
        self.aliases.as_ref()?.get(name)
    }

    pub(super) fn mark_reader_narrowed(&mut self, name: &Symbol) {
        if self.reader_narrowed.as_ref().is_some_and(|s| s.contains(name)) {
            return;
        }
        Arc::make_mut(self.reader_narrowed.get_or_insert_with(Default::default))
            .insert(name.clone());
    }

    pub(super) fn clear_reader_narrowed(&mut self, name: &Symbol) {
        if !self.reader_narrowed.as_ref().is_some_and(|s| s.contains(name)) {
            return;
        }
        let set = Arc::make_mut(self.reader_narrowed.as_mut().unwrap());
        set.remove(name);
        if set.is_empty() {
            self.reader_narrowed = None;
        }
    }

    pub(super) fn is_reader_narrowed(&self, name: &Symbol) -> bool {
        self.reader_narrowed.as_ref().is_some_and(|s| s.contains(name))
    }

    pub(super) fn is_closure_written(&self, name: &Symbol) -> bool {
        self.closure_written.as_ref().is_some_and(|s| s.contains(name))
    }

    pub(super) fn is_dynamic(&self) -> bool {
        self.dynamic_locals
    }

    pub(super) fn aliases_is_empty(&self) -> bool {
        self.aliases.as_ref().is_none_or(|m| m.is_empty())
    }

    pub(super) fn is_verified_clean(&self) -> bool {
        self.verified_clean_gen != 0 && self.verified_clean_gen == self.alias_generation
    }

    pub(super) fn mark_verified_clean(&mut self) {
        if !self.aliases_is_empty() {
            self.verified_clean_gen = self.alias_generation;
        }
    }

    pub(super) fn clear_verified_clean(&mut self) {
        self.verified_clean_gen = 0;
    }

    pub(super) fn verified_clean_invariant(&self) -> bool {
        self.verified_clean_gen <= self.alias_generation
    }

    pub(super) fn is_deferred_subtree_merged(&self) -> bool {
        self.deferred_subtree_merged
    }

    pub(super) fn set_deferred_subtree_merged(&mut self, merged: bool) {
        self.deferred_subtree_merged = merged;
    }

    pub(super) fn add_deferred_write(&mut self, name: &Symbol) {
        if self.deferred_writes.as_ref().is_some_and(|s| s.contains(name)) {
            return;
        }
        Arc::make_mut(self.deferred_writes.get_or_insert_with(Default::default))
            .insert(name.clone());
    }

    pub(super) fn merge_deferred(&mut self, summary: &WriteSummary) {
        if summary.dynamic || summary.wildcard {
            self.deferred_wildcard = true;
        }
        if !summary.written.is_empty() {
            let set = Arc::make_mut(self.deferred_writes.get_or_insert_with(Default::default));
            set.extend(summary.written.iter().cloned());
        }
    }

    pub(super) fn snapshot_deferred(&self) -> SavedDeferred {
        SavedDeferred {
            writes: self.deferred_writes.clone(),
            wildcard: self.deferred_wildcard,
        }
    }

    pub(super) fn restore_deferred(&mut self, saved: SavedDeferred) {
        self.deferred_writes = saved.writes;
        self.deferred_wildcard = saved.wildcard;
    }

    pub(super) fn touches_any_alias(&self, names: &crate::det::HashSet<Symbol>) -> bool {
        let Some(map) = self.aliases.as_ref() else { return false };
        if names.is_empty() {
            return false;
        }
        map.iter()
            .any(|(k, entry)| names.contains(k) || pred_touches_any(&entry.pred, &|n| names.contains(n)))
    }

    fn invalidate_where(&mut self, touched: &dyn Fn(&Symbol) -> bool) {
        let Some(map_arc) = self.aliases.as_ref() else { return };
        let needs_change = map_arc
            .iter()
            .any(|(k, entry)| touched(k) || pred_touches_any(&entry.pred, touched));
        if !needs_change {
            return;
        }
        let map = Arc::make_mut(self.aliases.as_mut().unwrap());
        map.retain(|k, entry| !touched(k) && !pred_touches_any(&entry.pred, touched));
        if map.is_empty() {
            self.aliases = None;
        }
    }

    pub(super) fn invalidate_local(&mut self, name: &Symbol) {
        self.invalidate_where(&|n| n == name);
    }

    fn invalidate_names(&mut self, names: &crate::det::HashSet<Symbol>) {
        if !names.is_empty() {
            self.invalidate_where(&|n| names.contains(n));
        }
    }

    pub(super) fn after_writes(&mut self, summary: &WriteSummary) {
        if summary.dynamic {
            self.dynamic_locals = true;
            self.aliases = None;
        } else if summary.wildcard {
            self.aliases = None;
        } else if !summary.written.is_empty() {
            self.invalidate_names(&summary.written);
        }
        if !summary.closure_written.is_empty() {
            let set = Arc::make_mut(self.closure_written.get_or_insert_with(Default::default));
            set.extend(summary.closure_written.iter().cloned());
        }
        self.verified_clean_gen = 0;
    }

    pub(super) fn after_expr(&mut self, expr: &Expr) {
        let mut summary = WriteSummary::default();
        collect_local_writes(expr, &mut summary);
        self.after_writes(&summary);
    }

    pub(super) fn insert_alias(&mut self, name: Symbol, entry: AliasEntry) {
        let map = Arc::make_mut(self.aliases.get_or_insert_with(Default::default));
        map.insert(name, entry);
        self.alias_generation = self.alias_generation.wrapping_add(1);
        if self.alias_generation == 0 {
            self.alias_generation = 1;
        }
        self.verified_clean_gen = 0;
    }

    pub(super) fn enter_lambda(
        &mut self,
        own_locals: &crate::det::HashSet<Symbol>,
        extra_params: &[crate::dialect::Param],
        body: &Expr,
    ) {
        self.verified_clean_gen = 0;
        self.deferred_subtree_merged = false;

        let mut body_writes = WriteSummary::default();
        let mut shadowed: Vec<Symbol> = own_locals.iter().cloned().collect();
        for p in extra_params {
            if let Some(d) = &p.default {
                collect_local_writes_inner(d, &mut shadowed, false, &mut body_writes);
            }
        }
        collect_local_writes_inner(body, &mut shadowed, false, &mut body_writes);

        if self.deferred_wildcard || body_writes.dynamic || body_writes.wildcard {
            self.aliases = None;
        } else if self.aliases.is_some() {
            let deferred = self.deferred_writes.clone();
            self.invalidate_where(&|n| {
                own_locals.contains(n)
                    || deferred.as_ref().is_some_and(|d| d.contains(n))
                    || body_writes.written.contains(n)
            });
        }

        if !own_locals.is_empty() {
            if self
                .closure_written
                .as_ref()
                .is_some_and(|s| own_locals.iter().any(|n| s.contains(n)))
            {
                let set = Arc::make_mut(self.closure_written.as_mut().unwrap());
                for n in own_locals {
                    set.remove(n);
                }
                if set.is_empty() {
                    self.closure_written = None;
                }
            }
            if self
                .deferred_writes
                .as_ref()
                .is_some_and(|s| own_locals.iter().any(|n| s.contains(n)))
            {
                let set = Arc::make_mut(self.deferred_writes.as_mut().unwrap());
                for n in own_locals {
                    set.remove(n);
                }
                if set.is_empty() {
                    self.deferred_writes = None;
                }
            }
        }

        self.merge_deferred(&body_writes);
    }
}

/// A variable reference that narrowing can target: either a local
/// binding (`x`) or an instance variable (`@x`).
#[derive(Clone)]
pub(super) enum VarKey {
    Local(Symbol),
    Ivar(Symbol),
    /// A receiver-less, zero-argument read of an attribute of `self`
    /// (`expires_at.present? && expires_at > now` in a model: a column or
    /// `attr_accessor` reader). It is not a binding, so the type the
    /// condition saw rides along, and a narrowing of it binds the name as
    /// a local for the guarded region (bare `x` resolves local-first).
    Reader(Symbol, Ty),
    /// `x.attr`: a zero-argument read of a stable attribute of the local
    /// `x` (`at.confidence && at.confidence >= 0.5`). The type the
    /// condition saw rides along; narrowing records it under
    /// [`member_key`] for the guarded region, where the same read is typed
    /// from it.
    Member(Symbol, Symbol, Ty),
}

/// The `local_bindings` key under which a narrowed `x.attr` read is kept.
/// A `.` cannot occur in a Ruby local, so it never collides with a binding.
pub(super) fn member_key(local: &Symbol, attr: &Symbol) -> Symbol {
    Symbol::from(format!("{}.{}", local.as_str(), attr.as_str()))
}

/// What a condition can learn about the names it tests: `reader` says
/// whether a bare name is an attribute reader of `self`, `member` whether
/// `local.attr` is a stable attribute read of the local's record, `is_local`
/// whether a name is a real local binding (shadowing any reader of the same
/// name), and `pred_alias` resolves boolean predicate aliases bound earlier
/// in the enclosing scope.
pub(super) struct Probe<'a> {
    pub reader: &'a dyn Fn(&Symbol) -> Option<Ty>,
    pub member: &'a dyn Fn(&Symbol, &Symbol) -> Option<Ty>,
    pub is_local: &'a dyn Fn(&Symbol) -> bool,
    pub pred_alias: &'a dyn Fn(&Symbol) -> Option<NarrowPred>,
    /// The condition sits in a class method, where `self` is the class.
    pub class_side: bool,
}

impl<'a> Probe<'a> {
    /// Locals and `self` readers only (no member reads or predicate aliases).
    pub fn without_members(reader: &'a dyn Fn(&Symbol) -> Option<Ty>) -> Self {
        Probe {
            reader,
            member: &|_, _| None,
            is_local: &|_| false,
            pred_alias: &|_| None,
            class_side: false,
        }
    }
}

/// A condition that narrows a variable's type in the branches of an
/// `if`. Only nil-shaped and class-shaped predicates are recognized —
/// more complex conditions fall through with no narrowing applied.
#[derive(Clone)]
pub(super) enum NarrowPred {
    /// A compound condition. `if_true` holds when the whole condition is
    /// true, `if_false` when it is false; every entry is a leaf predicate
    /// applied as if TRUE. `a && b`: both hold when true, nothing certain
    /// when false (either may have failed). `a || b`: both are false when
    /// false, nothing certain when true. Negation swaps the two lists.
    Compound { if_true: Vec<NarrowPred>, if_false: Vec<NarrowPred> },
    /// `x.nil?` (`via_eq: false`) or `x == nil` (`via_eq: true`) — true in then, false in else.
    IsNil { key: VarKey, via_eq: bool },
    /// `!x.nil?` (`via_eq: false`) or `x != nil` (`via_eq: true`) — false in then, true in else.
    IsNotNil { key: VarKey, via_eq: bool },
    /// `x.is_a?(T)` — narrow to T in then, remove T from union in else.
    IsA(VarKey, Ty),
    /// `!x.is_a?(T)` — inverse.
    IsNotA(VarKey, Ty),
    /// Bare variable as truthiness guard (`if x` / `x && x.foo`).
    /// True branch removes Nil from `x`'s union; false branch leaves
    /// only Nil. Ruby's truthiness also excludes `false`, but Bool
    /// isn't split between true/false in our type system, so we don't
    /// narrow Bool. Functionally equivalent to `IsNotNil` for the then
    /// side but recognized from a different surface shape.
    IsTruthy(VarKey),
    /// Negated truthiness (`if !x` / `unless x`).
    IsFalsy(VarKey),
    /// `x.present?` — Rails' `!blank?`. A present value is never nil, so the
    /// then side drops the nil arm; the else side is only "nil, false or
    /// empty", which says nothing certain about the type.
    IsPresent(VarKey),
    /// `x.blank?` / `!x.present?` — the inverse: the else side is non-nil.
    IsBlank(VarKey),
}

#[cfg(test)]
pub(super) fn extract_narrowing(cond: &Expr) -> Option<NarrowPred> {
    extract_narrowing_with(cond, &Probe::without_members(&|_| None))
}

/// What a condition guarantees on each side. `is_reader` says whether a bare
/// name is an attribute reader of `self` (see [`VarKey::Reader`]).
pub(super) fn extract_narrowing_with(cond: &Expr, probe: &Probe) -> Option<NarrowPred> {
    let is_reader = probe.reader;
    let extract_narrowing = |e: &Expr| extract_narrowing_with(e, probe);
    let var_key = |e: &Expr| var_key(e, probe);
    match &*cond.node {
        // Ruby's `!` is a method call: `!x` parses as `x.!`. So
        // `!x.nil?` is Send(method="!", recv=Some(Send(method="nil?", recv=Var(x)))).
        ExprNode::Send { recv: Some(inner), method, args, .. }
            if method.as_str() == "!" && args.is_empty() =>
        {
            extract_narrowing(inner).map(negate_pred)
        }
        // Lowerer-synthesized negation — the view predicate rewrite
        // (`src/lower/view_to_library/predicates.rs`) builds `!x` as
        // `Send { recv: None, method: "!", args: [operand] }` rather
        // than the parser's `operand.!` shape. Recognize that variant
        // too so a lowered `!notice.nil?` participates in narrowing.
        ExprNode::Send { recv: None, method, args, block: None, .. }
            if method.as_str() == "!" && args.len() == 1 =>
        {
            extract_narrowing(&args[0]).map(negate_pred)
        }
        // `max_qty?` -- ActiveRecord's attribute query, true only when the
        // attribute is present (set, non-blank, non-zero), so it says what
        // `max_qty.present?` says.
        ExprNode::Send { recv: None, method, args, block: None, .. }
            if args.is_empty() && method.as_str().len() > 1 && method.as_str().ends_with('?') =>
        {
            let attr = Symbol::from(&method.as_str()[..method.as_str().len() - 1]);
            is_reader(&attr).map(|ty| NarrowPred::IsPresent(VarKey::Reader(attr, ty)))
        }
        ExprNode::Send { recv: Some(target), method, args, .. } => {
            match (method.as_str(), args.as_slice()) {
                ("nil?", []) => var_key(target).map(|key| NarrowPred::IsNil { key, via_eq: false }),
                ("present?", []) => var_key(target).map(NarrowPred::IsPresent),
                ("blank?", []) => var_key(target).map(NarrowPred::IsBlank),
                ("==", [arg]) if is_nil_lit(arg) => {
                    var_key(target).map(|key| NarrowPred::IsNil { key, via_eq: true })
                }
                ("!=", [arg]) if is_nil_lit(arg) => {
                    var_key(target).map(|key| NarrowPred::IsNotNil { key, via_eq: true })
                }
                ("is_a?" | "kind_of?" | "instance_of?", [arg]) => {
                    let key = var_key(target)?;
                    let ty = const_to_ty(arg).or_else(|| self_class_arg(arg).filter(|_| probe.class_side))?;
                    Some(NarrowPred::IsA(key, ty))
                }
                // Nothing in the other branch: a subclass of the class answers false here.
                ("==" | "!=", [arg]) if class_read(target).is_some() => {
                    let is = vec![NarrowPred::IsA(var_key(class_read(target)?)?, const_to_ty(arg)?)];
                    Some(match method.as_str() {
                        "==" => NarrowPred::Compound { if_true: is, if_false: Vec::new() },
                        _ => NarrowPred::Compound { if_true: Vec::new(), if_false: is },
                    })
                }
                // `if x.attr`: a bare read of a stable member is a truthiness
                // guard like `if x`. (Any other send with a receiver says
                // nothing: `var_key` only answers for a member read.)
                (_, []) => var_key(cond).map(NarrowPred::IsTruthy),
                _ => None,
            }
        }
        // `A && B` is true iff both are true, so a predicate in either
        // conjunct holds in the then-branch; when it is false either may
        // have failed, so the else-branch learns nothing. `A || B` is the
        // mirror image: false only if both are false. Predicates on
        // different variables compose (`a.present? && b.present? && a < b`).
        ExprNode::BoolOp { op, left, right, .. }
            if matches!(op, BoolOpKind::And | BoolOpKind::Or) =>
        {
            let sides = [extract_narrowing(left), extract_narrowing(right)];
            let mut on_true: Vec<NarrowPred> = Vec::new();
            let mut on_false: Vec<NarrowPred> = Vec::new();
            for p in sides.into_iter().flatten() {
                let (t, f) = p.sides();
                if matches!(op, BoolOpKind::And) {
                    on_true.extend(t);
                } else {
                    on_false.extend(f);
                }
            }
            if on_true.is_empty() && on_false.is_empty() {
                None
            } else {
                Some(NarrowPred::Compound { if_true: on_true, if_false: on_false })
            }
        }
        // Assignment as the condition: `if user = User.authenticate_by(…)`
        // (the Rails authentication generator's idiom) tests the
        // assigned value's truthiness, so the then-branch reads the
        // variable without its nil arm. The binding itself is seeded
        // by the caller from the assignment (see the `If` and `BoolOp`
        // arms' `collect_var_assignments_into`); this only names what
        // to narrow. Parenthesized `(x = …)` parses the same.
        ExprNode::Assign { target: LValue::Var { name, .. }, .. } => {
            Some(NarrowPred::IsTruthy(VarKey::Local(name.clone())))
        }
        ExprNode::Assign { target: LValue::Ivar { name }, .. } => {
            Some(NarrowPred::IsTruthy(VarKey::Ivar(name.clone())))
        }
        // Bare variable / unparenthesized bareword: check predicate aliases
        // before falling back to truthiness narrowing. Parenthesized zero-arg
        // calls (`playlist()`) bypass local alias lookup and fall through to
        // `var_key`.
        ExprNode::Var { name, .. } => (probe.pred_alias)(name)
            .or_else(|| Some(NarrowPred::IsTruthy(VarKey::Local(name.clone())))),
        ExprNode::Send { recv: None, method, args, block: None, parenthesized: false }
            if args.is_empty() && !method.as_str().ends_with('?') =>
        {
            (probe.pred_alias)(method)
                .or_else(|| var_key(cond).map(NarrowPred::IsTruthy))
        }
        // Bare ivar / parenthesized reader as truthiness guard. Tried
        // last because the explicit predicate matches above are more
        // specific (`x.nil?` is also a Send-on-Var but with a method
        // name we recognize). `if @user` / `@user && @user.foo` /
        // `if notice` all flow through this fallback.
        _ => var_key(cond).map(NarrowPred::IsTruthy),
    }
}

impl NarrowPred {
    /// The leaf predicates that hold when this one is true, and when false.
    fn sides(self) -> (Vec<NarrowPred>, Vec<NarrowPred>) {
        match self {
            NarrowPred::Compound { if_true, if_false } => (if_true, if_false),
            leaf => (vec![leaf.clone()], vec![negate_pred(leaf)]),
        }
    }
}

/// `x` of `x.class`.
fn class_read(e: &Expr) -> Option<&Expr> {
    match &*e.node {
        ExprNode::Send { recv: Some(object), method, args, block: None, .. } if method.as_str() == "class" && args.is_empty() => Some(object),
        _ => None,
    }
}

fn negate_pred(p: NarrowPred) -> NarrowPred {
    match p {
        NarrowPred::Compound { if_true, if_false } => {
            NarrowPred::Compound { if_true: if_false, if_false: if_true }
        }
        NarrowPred::IsNil { key, via_eq } => NarrowPred::IsNotNil { key, via_eq },
        NarrowPred::IsNotNil { key, via_eq } => NarrowPred::IsNil { key, via_eq },
        NarrowPred::IsA(k, t) => NarrowPred::IsNotA(k, t),
        NarrowPred::IsNotA(k, t) => NarrowPred::IsA(k, t),
        NarrowPred::IsTruthy(k) => NarrowPred::IsFalsy(k),
        NarrowPred::IsFalsy(k) => NarrowPred::IsTruthy(k),
        NarrowPred::IsPresent(k) => NarrowPred::IsBlank(k),
        NarrowPred::IsBlank(k) => NarrowPred::IsPresent(k),
    }
}

fn var_key(e: &Expr, probe: &Probe) -> Option<VarKey> {
    let is_reader = probe.reader;
    match &*e.node {
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if args.is_empty() && matches!(&*r.node, ExprNode::Var { .. }) =>
        {
            let ExprNode::Var { name, .. } = &*r.node else { return None };
            (probe.member)(name, method).map(|ty| VarKey::Member(name.clone(), method.clone(), ty))
        }
        ExprNode::Var { name, .. } => Some(VarKey::Local(name.clone())),
        ExprNode::Ivar { name } => Some(VarKey::Ivar(name.clone())),
        // `(x = value).nil?` tests what it just bound to `x`.
        ExprNode::Assign { target: LValue::Var { name, .. }, .. } => Some(VarKey::Local(name.clone())),
        // Bareword implicit-self read — view-partial lowering emits
        // param references as `Send { recv: None, method: <name>,
        // args: [], block: None }`, the same shape `compute` (body/
        // mod.rs:406) resolves against `ctx.local_bindings`. Treat
        // them as variable-references for narrowing too: without this,
        // `if !notice.nil? && !notice.empty?` (lowered from
        // `if notice.present?`) doesn't tighten `notice: Option<String>`
        // to `String` in the body, leaving subsequent reads typed as
        // Option and the emitter producing `&(notice)` against an
        // `html_escape(&str)` site. `narrow_binding` no-ops when the
        // name isn't a binding, so this is safe for non-param barewords.
        ExprNode::Send { recv: None, method, args, block: None, parenthesized }
            if args.is_empty() =>
        {
            if !*parenthesized && (probe.is_local)(method) {
                Some(VarKey::Local(method.clone()))
            } else if let Some(ty) = is_reader(method) {
                Some(VarKey::Reader(method.clone(), ty))
            } else if !*parenthesized {
                Some(VarKey::Local(method.clone()))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// `x.is_a?(self)` in a class method, as fugit's `Cron.parse` opens with
/// `return s if s.is_a?(self)`: the class the method's `self` is.
fn self_class_arg(e: &Expr) -> Option<Ty> {
    let (ExprNode::SelfRef, Some(ty @ Ty::Class { id, .. })) = (&*e.node, &e.ty) else { return None };
    // Not inside `Class.new`/`Module.new`: `self` there is the class being built, which its type does not name.
    if matches!(id.0.as_str(), "Class" | "Module") {
        return None;
    }
    // Not the nominal class as typed: a class method reopened on `Array` narrows to the structural Array, as `is_a?(Array)` does; `Store::String` stays nominal.
    if id.0.as_str().contains("::") {
        return Some(ty.clone());
    }
    Some(class_name_to_ty(&id.0, true, std::slice::from_ref(&id.0)))
}

pub(super) fn extract_case_hash_narrowing(
    scrutinee: &Expr,
    class: &Expr,
    probe: &Probe,
) -> Option<NarrowPred> {
    let ty = const_to_ty(class)?;
    if !matches!(ty, Ty::Hash { .. }) {
        return None;
    }
    Some(NarrowPred::IsA(var_key(scrutinee, probe)?, ty))
}

fn is_nil_lit(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Lit { value: Literal::Nil })
}

/// A constant path used as a class argument to `is_a?` — map built-in
/// class names to their structural types, user classes to `Ty::Class`.
///
/// `core` is path-shape only (`Array` / `::Array`). Callers must type the
/// condition first so Const analysis has already run `qualify_resolved_path`;
/// otherwise a lexically shadowed `Array` still looks bare and becomes a
/// structural container. Synthetic unit-test Const paths stay as written.
fn const_to_ty(e: &Expr) -> Option<Ty> {
    let ExprNode::Const { path } = &*e.node else {
        return None;
    };
    let name = path.last()?;
    let core = path.len() == 1 || (path.len() == 2 && path[0].as_str().is_empty());
    Some(class_name_to_ty(name, core, path))
}

/// The type an `is_a?` against the class named `name` narrows to.
fn class_name_to_ty(name: &Symbol, core: bool, path: &[Symbol]) -> Ty {
    match name.as_str() {
        "Integer" if core => Ty::Int,
        // `Numeric` covers Int and Float in Ruby's hierarchy. Union
        // both so subsequent dispatch resolves either via int_method
        // or as Float (universal methods cover the overlap).
        "Numeric" if core => Ty::Union { variants: vec![Ty::Int, Ty::Float].into() },
        "Float" if core => Ty::Float,
        "String" if core => Ty::Str,
        "Symbol" if core => Ty::Sym,
        "NilClass" if core => Ty::Nil,
        "TrueClass" | "FalseClass" if core => Ty::Bool,
        "Date" if core => Ty::Date,
        // `Array` and `Hash` must narrow to their parameterized IR
        // forms — `Ty::Class { id: Array }` falls through dispatch
        // (which goes through array_method only on `Ty::Array { .. }`).
        // Element type at narrowing time is `Ty::Untyped` (gradual
        // escape), not `Ty::Var` (inference gap): `is_a?(Hash)` only
        // tells us "this is a Hash of *some* shape," and downstream
        // dispatch should propagate that gradualness rather than
        // leave block params as Var.
        "Array" if core => Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) },
        "Hash" if core => Ty::Hash {
            key: std::sync::Arc::new(Ty::Untyped),
            value: std::sync::Arc::new(Ty::Untyped),
        },
        _ => Ty::Class {
            id: ClassId(Symbol::from(
                path.iter()
                    .filter(|part| !part.as_str().is_empty())
                    .map(Symbol::as_str)
                    .collect::<Vec<_>>()
                    .join("::"),
            )),
            args: vec![].into(),
        },
    }
}

pub(super) fn apply_narrowing(
    ctx: &Ctx,
    pred: &NarrowPred,
    then_branch: bool,
    classes: &crate::det::HashMap<ClassId, super::ClassInfo>,
) -> Ctx {
    let mut new_ctx = ctx.clone();
    narrowings(pred, then_branch, classes, &mut |key, narrow| {
        narrow_binding(&mut new_ctx, key, |current| narrow(current))
    });
    if let NarrowPred::IsA(VarKey::Local(name), Ty::Class { id, .. }) | NarrowPred::IsNotA(VarKey::Local(name), Ty::Class { id, .. }) = pred
        && matches!(pred, NarrowPred::IsA(..)) == then_branch
        && matches!(id.0.as_str(), "Class" | "Module")
    {
        new_ctx.query_class_objects.insert(name.clone());
    }
    new_ctx
}

/// The locals `pred` narrows on one side of its condition, each from the
/// type `current` gives it (or an earlier narrowing in the same compound).
/// Names `current` does not know are left out.
pub(super) fn narrow_locals(
    pred: &NarrowPred,
    then_branch: bool,
    classes: &crate::det::HashMap<ClassId, super::ClassInfo>,
    current: &dyn Fn(&Symbol) -> Option<Ty>,
) -> crate::det::HashMap<Symbol, Ty> {
    let mut out = crate::det::HashMap::default();
    narrowings(pred, then_branch, classes, &mut |key, narrow| {
        if let VarKey::Local(name) = key {
            if let Some(ty) = out.get(name).cloned().or_else(|| current(name)) {
                out.insert(name.clone(), narrow(&ty));
            }
        }
    });
    out
}

/// Each variable `pred` narrows on one side, in order, with the function
/// from its type before to its type after.
fn narrowings(
    pred: &NarrowPred,
    then_branch: bool,
    classes: &crate::det::HashMap<ClassId, super::ClassInfo>,
    f: &mut dyn FnMut(&VarKey, &dyn Fn(&Ty) -> Ty),
) {
    match pred {
        NarrowPred::Compound { if_true, if_false } => {
            for p in if then_branch { if_true } else { if_false } {
                narrowings(p, true, classes, f);
            }
        }
        NarrowPred::IsNil { key: k, via_eq } | NarrowPred::IsNotNil { key: k, via_eq } => {
            let is_is_nil = matches!(pred, NarrowPred::IsNil { .. });
            let narrow_to_nil = is_is_nil == then_branch;
            let via_eq = *via_eq;
            f(k, &|current| {
                if narrow_to_nil {
                    narrow_to_nil_ty(current, via_eq, classes)
                } else {
                    remove_nil(current)
                }
            });
        }
        NarrowPred::IsA(k, ty) | NarrowPred::IsNotA(k, ty) => {
            let is_is_a = matches!(pred, NarrowPred::IsA(_, _));
            let narrow_to_ty = is_is_a == then_branch;
            f(k, &|current| {
                if narrow_to_ty {
                    intersect_with(current, ty)
                } else {
                    remove_variant(current, ty)
                }
            });
        }
        NarrowPred::IsPresent(k) | NarrowPred::IsBlank(k) => {
            let is_present = matches!(pred, NarrowPred::IsPresent(_));
            if is_present == then_branch {
                f(k, &remove_nil);
            }
        }
        NarrowPred::IsTruthy(k) | NarrowPred::IsFalsy(k) => {
            // Only narrow the truthy side. The falsy side would
            // normally narrow to `Ty::Nil`, but that turns subsequent
            // `@user.foo` in the else-branch into Nil-receiver
            // dispatch failures — surfacing pre-existing Rails-code
            // bugs as roundhouse errors. The truthy side is the
            // dominant pattern (`if @user; @user.foo; end`); the
            // falsy side rarely reads the variable at all.
            let is_is_truthy = matches!(pred, NarrowPred::IsTruthy(_));
            let narrow_to_truthy = is_is_truthy == then_branch;
            if narrow_to_truthy {
                f(k, &remove_nil);
            }
        }
    }
}

fn narrow_binding<F: FnOnce(&Ty) -> Ty>(ctx: &mut Ctx, key: &VarKey, f: F) {
    let (name, bindings) = match key {
        VarKey::Local(n) => (n, &mut ctx.local_bindings),
        VarKey::Ivar(n) => (n, &mut ctx.ivar_bindings),
        VarKey::Reader(n, ty) => {
            // A real local of that name shadows the reader and narrows as
            // usual; otherwise the reader's own type is what narrows. Only
            // the "it is there" direction is recorded: a reader proved nil
            // is not worth rebinding, and re-reading it may say otherwise.
            if !ctx.local_bindings.contains_key(n) {
                let narrowed = f(ty);
                if narrowed != Ty::Nil && &narrowed != ty {
                    ctx.local_bindings.insert(n.clone(), narrowed);
                    ctx.pred_aliases.mark_reader_narrowed(n);
                }
                return;
            }
            (n, &mut ctx.local_bindings)
        }
        VarKey::Member(local, attr, ty) => {
            // Same "it is there" direction as a reader. The key is only
            // meaningful while `local` still names the record the guard saw;
            // callers drop it when the region rebinds `local` (see
            // [`drop_unstable_members`]).
            let narrowed = f(ty);
            if narrowed != Ty::Nil && &narrowed != ty {
                ctx.local_bindings.insert(member_key(local, attr), narrowed);
            }
            return;
        }
    };
    if let Some(current) = bindings.get(name).cloned() {
        let narrowed = f(&current);
        bindings.insert(name.clone(), narrowed);
    }
}

/// Whether `ty` can validly answer `true` to `.nil?` (`via_eq == false`) or
/// `== nil` (`via_eq == true`) at runtime without being `NilClass`.
///
/// Only `UserAgent::Version` (a ported value whose `#nil?` / `#== nil` return
/// `true` for blank strings) and `app_declared` classes/modules defining
/// `nil?` (for `.nil?`) or `==` / `nil?` (for `== nil`) opt in, walking
/// `parent` and `includes` up to 32 hops.
fn may_answer_nil(
    ty: &Ty,
    via_eq: bool,
    classes: &crate::det::HashMap<ClassId, super::ClassInfo>,
) -> bool {
    match ty {
        Ty::Nil => true,
        Ty::Class { id, .. } => {
            let nil_q = Symbol::from("nil?");
            let eq = Symbol::from("==");
            let mut queue = std::collections::VecDeque::from([(id.clone(), 0usize)]);
            let mut seen: crate::det::HashSet<ClassId> = Default::default();
            while let Some((cur, depth)) = queue.pop_front() {
                if depth > 32 || !seen.insert(cur.clone()) {
                    continue;
                }
                let trimmed = cur.0.as_str().trim_start_matches("::");
                if trimmed == "UserAgent::Version" {
                    return true;
                }
                let info = classes.get(&cur).or_else(|| {
                    (trimmed != cur.0.as_str())
                        .then(|| classes.get(&ClassId(Symbol::from(trimmed))))
                        .flatten()
                });
                if let Some(info) = info {
                    if info.app_declared {
                        let defines_nil = info.instance_methods.contains_key(&nil_q)
                            || info.source_instance_methods.contains(&nil_q);
                        let defines_eq = via_eq
                            && (info.instance_methods.contains_key(&eq)
                                || info.source_instance_methods.contains(&eq));
                        if defines_nil || defines_eq {
                            return true;
                        }
                    }
                    if depth < 32 {
                        if let Some(parent) = &info.parent {
                            queue.push_back((parent.clone(), depth + 1));
                        }
                        for inc in &info.includes {
                            queue.push_back((inc.clone(), depth + 1));
                        }
                    }
                }
            }
            false
        }
        _ => false,
    }
}

fn collect_nil_variants(
    ty: &Ty,
    via_eq: bool,
    classes: &crate::det::HashMap<ClassId, super::ClassInfo>,
    out: &mut Vec<Ty>,
) {
    match ty {
        Ty::Union { variants } => {
            for v in variants {
                collect_nil_variants(v, via_eq, classes, out);
            }
        }
        other if may_answer_nil(other, via_eq, classes) => {
            if !out.contains(other) {
                out.push(other.clone());
            }
        }
        _ => {}
    }
}

fn narrow_to_nil_ty(
    current: &Ty,
    via_eq: bool,
    classes: &crate::det::HashMap<ClassId, super::ClassInfo>,
) -> Ty {
    let mut kept = Vec::new();
    collect_nil_variants(current, via_eq, classes, &mut kept);
    if kept.is_empty() {
        Ty::Nil
    } else {
        super::union_many(kept)
    }
}

pub(crate) fn remove_nil(ty: &Ty) -> Ty {
    match ty {
        Ty::Union { variants } => {
            // A nested union is peeled too: `pluck(:nullable).first` is
            // typed `(Integer | nil) | nil`, and peeling only the outer
            // nil left `x.first || 0.5` nullable (lobsters'
            // `TrafficHelper.cached_current_intensity`, read on every
            // request by `set_traffic_style`).
            let mut kept: Vec<Ty> = Vec::new();
            for v in variants {
                match remove_nil(v) {
                    Ty::Nil => {}
                    Ty::Union { variants: inner } if matches!(v, Ty::Union { .. }) => {
                        for t in inner {
                            if !kept.contains(&t) {
                                kept.push(t);
                            }
                        }
                    }
                    t => {
                        if !kept.contains(&t) {
                            kept.push(t);
                        }
                    }
                }
            }
            match kept.len() {
                0 => Ty::Nil,
                1 => kept.into_iter().next().unwrap(),
                _ => Ty::Union { variants: kept.into() },
            }
        }
        // Not a union — if the type is bare Nil, the "non-nil" branch
        // is unreachable in Ruby; we keep Nil here (the analyzer doesn't
        // flag contradictions). For non-Nil concrete types, no change.
        other => other.clone(),
    }
}

/// Given a current type and a narrower one, return the intersection.
/// `String | Nil ∩ String = String`; matching Array/Hash spines keep
/// `current` (via [`ty_compatible`]) so known members survive; when no
/// variant is compatible, fall back to `narrower` on the assumption the
/// check would have succeeded (matches Ruby's `is_a?` at run time).
fn intersect_with(current: &Ty, narrower: &Ty) -> Ty {
    match current {
        Ty::Union { variants } => {
            // Keep only variants compatible with the narrower type.
            let kept: Vec<Ty> = variants
                .iter()
                .filter_map(|variant| intersect_variant(variant, narrower))
                .collect();
            if kept.is_empty() {
                narrower.clone()
            } else {
                super::union_many(kept)
            }
        }
        _ => intersect_variant(current, narrower).unwrap_or_else(|| narrower.clone()),
    }
}

/// Preserve known members; only ParamValue supplies a recursive contract.
/// Array/Hash spine matches go through [`ty_compatible`] (same owner as
/// else-branch [`remove_variant`]) rather than a duplicated match arm.
fn intersect_variant(current: &Ty, narrower: &Ty) -> Option<Ty> {
    match (current, narrower) {
        (Ty::Class { id, .. }, Ty::Array { .. }) if id.0.as_str() == super::send::PARAM_VALUE => {
            Some(Ty::Array { elem: std::sync::Arc::new(super::send::param_value_ty()) })
        }
        (Ty::Class { id, .. }, Ty::Hash { .. }) if id.0.as_str() == super::send::PARAM_VALUE => {
            Some(Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(super::send::param_value_ty()) })
        }
        (Ty::Untyped | Ty::Var { .. }, Ty::Array { .. } | Ty::Hash { .. }) => {
            Some(narrower.clone())
        }
        // Not kept as itself: the lowering then stringifies the keys of the plain Hash another caller passes.
        (Ty::Class { id, .. }, Ty::Hash { .. }) if id.0.as_str() == "ActiveSupport::HashWithIndifferentAccess" => {
            Some(narrower.clone())
        }
        _ if ty_compatible(current, narrower) => Some(current.clone()),
        _ => None,
    }
}

/// Remove variants matching `ty` from a union (for `is_a?` else-branch).
/// Whether `pred` is a lone `x.is_a?(K)` that `x`'s single known type already answers yes.
pub(super) fn is_a_settled(pred: &NarrowPred, ctx: &Ctx) -> bool {
    let NarrowPred::IsA(VarKey::Local(name), ty) = pred else { return false };
    ctx.local_bindings.get(name).is_some_and(|current| {
        !matches!(current, Ty::Union { .. } | Ty::Var { .. } | Ty::Untyped) && ty_compatible(current, ty)
    })
}

fn remove_variant(current: &Ty, ty: &Ty) -> Ty {
    match current {
        Ty::Union { variants } => {
            let kept: Vec<Ty> = variants
                .iter()
                .filter(|v| !ty_compatible(v, ty))
                .cloned()
                .collect();
            match kept.len() {
                0 => current.clone(),
                1 => kept.into_iter().next().unwrap(),
                _ => Ty::Union { variants: kept.into() },
            }
        }
        _ => current.clone(),
    }
}

/// Equality, plus Array/Hash spine matches ignoring member types.
/// Owns the container-spine predicate for both [`intersect_variant`]
/// (then-branch: keep `current`) and [`remove_variant`] (else-branch:
/// drop every Array/Hash). Pre-subtyping approximation; full subtype
/// checks can replace it when polymorphism lands.
fn ty_compatible(a: &Ty, b: &Ty) -> bool {
    a == b
        || matches!(
            (a, b),
            (Ty::Array { .. }, Ty::Array { .. }) | (Ty::Hash { .. }, Ty::Hash { .. })
        )
        || matches!((a, b), (Ty::Fn(_), Ty::Class { id, .. }) if id.0.as_str() == "Proc")
        || matches!((a, b), (Ty::Class { id: x, .. }, Ty::Class { id: y, args }) if x == y && args.is_empty())
}

/// Forget every narrowed `x.attr` read whose local `x` the given expressions
/// may rebind or mutate. A narrowed read stands for "the same value as at the
/// guard", which only holds while `x` still names the same record and nothing
/// writes through it. Called with the guarded region (and the condition's
/// left side) before the region is typed; conservative by construction, so a
/// region that rebinds `x` anywhere loses the narrowing everywhere.
pub(super) fn drop_unstable_members(ctx: &mut Ctx, scope: &[&Expr]) {
    if !ctx.local_bindings.keys().any(|k| k.as_str().contains('.')) {
        return;
    }
    let mut touched: crate::det::HashSet<Symbol> = Default::default();
    for e in scope {
        collect_touched_locals(e, &mut touched);
    }
    if touched.is_empty() {
        return;
    }
    let any = touched.contains(&Symbol::from("*"));
    ctx.local_bindings.retain(|k, _| match k.as_str().split_once('.') {
        Some((local, _)) => !any && !touched.contains(&Symbol::from(local)),
        None => true,
    });
}

/// Locals that `e` rebinds (assignment, block/let parameter, pattern or rescue
/// binding) or writes through (`x.attr = v`, `x.reload`, `x.update(…)`,
/// any bang method).
fn collect_touched_locals(e: &Expr, out: &mut crate::det::HashSet<Symbol>) {
    fn lvalue(t: &LValue, out: &mut crate::det::HashSet<Symbol>) {
        if let LValue::Var { name, .. } = t {
            out.insert(name.clone());
        }
    }
    match &*e.node {
        ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => {
            lvalue(target, out);
            // `x.attr = v` / `x.attr ||= v` write through `x`.
            if let LValue::Attr { recv, .. } = target {
                if let ExprNode::Var { name, .. } = &*recv.node {
                    out.insert(name.clone());
                }
            }
        }
        ExprNode::MultiAssign { targets, .. } => {
            for t in targets {
                lvalue(t, out);
            }
        }
        ExprNode::Let { name, .. } => {
            out.insert(name.clone());
        }
        ExprNode::Lambda { params, rest_param, extra_params, block_param, .. } => {
            out.extend(params.iter().cloned());
            out.extend(rest_param.iter().cloned());
            out.extend(block_param.iter().cloned());
            out.extend(extra_params.iter().map(|p| p.name.clone()));
        }
        // Pattern and rescue bindings: not worth enumerating, so any local
        // they could bind is treated as touched by marking a wildcard.
        ExprNode::CaseMatch { .. } | ExprNode::MatchPredicate { .. } | ExprNode::MatchRequired { .. }
        | ExprNode::BeginRescue { .. } => {
            out.insert(Symbol::from("*"));
        }
        ExprNode::Send { recv: Some(r), method, .. } => {
            if let ExprNode::Var { name, .. } = &*r.node {
                let m = method.as_str();
                let setter = m.ends_with('=') && !matches!(m, "==" | "!=" | "<=" | ">=" | "===");
                let mutator = m.ends_with('!')
                    || matches!(
                        m,
                        "reload" | "update" | "touch" | "write_attribute" | "assign_attributes"
                            | "increment" | "decrement" | "toggle" | "attributes=" | "restore_attributes"
                            | "clear_attribute_changes"
                    );
                if setter || mutator {
                    out.insert(name.clone());
                }
            }
        }
        _ => {}
    }
    e.node.for_each_child(&mut |c| collect_touched_locals(c, out));
}

fn leaf_var_key(pred: &NarrowPred) -> Option<&VarKey> {
    match pred {
        NarrowPred::Compound { .. } => None,
        NarrowPred::IsNil { key, .. }
        | NarrowPred::IsNotNil { key, .. }
        | NarrowPred::IsA(key, _)
        | NarrowPred::IsNotA(key, _)
        | NarrowPred::IsTruthy(key)
        | NarrowPred::IsFalsy(key)
        | NarrowPred::IsPresent(key)
        | NarrowPred::IsBlank(key) => Some(key),
    }
}

pub(super) fn pred_touches_any(pred: &NarrowPred, matches: &dyn Fn(&Symbol) -> bool) -> bool {
    match pred {
        NarrowPred::Compound { if_true, if_false } => if_true
            .iter()
            .chain(if_false.iter())
            .any(|p| pred_touches_any(p, matches)),
        leaf => matches!(leaf_var_key(leaf), Some(VarKey::Local(name)) if matches(name)),
    }
}

fn collect_pred_locals(pred: &NarrowPred, out: &mut crate::det::HashSet<Symbol>) {
    match pred {
        NarrowPred::Compound { if_true, if_false } => {
            for p in if_true.iter().chain(if_false.iter()) {
                collect_pred_locals(p, out);
            }
        }
        leaf => {
            if let Some(VarKey::Local(name)) = leaf_var_key(leaf) {
                out.insert(name.clone());
            }
        }
    }
}

fn filter_compound_list(
    list: Vec<NarrowPred>,
    is_real_local: &dyn Fn(&Symbol) -> bool,
    out: &mut Vec<NarrowPred>,
) {
    for p in list {
        match p {
            NarrowPred::Compound { if_true, .. } => {
                filter_compound_list(if_true, is_real_local, out);
            }
            NarrowPred::IsFalsy(_) | NarrowPred::IsBlank(_) => {}
            leaf => {
                if matches!(leaf_var_key(&leaf), Some(VarKey::Local(name)) if is_real_local(name)) {
                    out.push(leaf);
                }
            }
        }
    }
}

fn filter_local_only(
    pred: NarrowPred,
    is_real_local: &dyn Fn(&Symbol) -> bool,
) -> Option<NarrowPred> {
    match pred {
        NarrowPred::Compound { if_true, if_false } => {
            let mut t = Vec::new();
            let mut f = Vec::new();
            filter_compound_list(if_true, is_real_local, &mut t);
            filter_compound_list(if_false, is_real_local, &mut f);
            if t.is_empty() && f.is_empty() {
                None
            } else {
                Some(NarrowPred::Compound { if_true: t, if_false: f })
            }
        }
        leaf => {
            if matches!(leaf_var_key(&leaf), Some(VarKey::Local(name)) if is_real_local(name)) {
                Some(leaf)
            } else {
                None
            }
        }
    }
}

fn bare_local_read(expr: &Expr) -> Option<&Symbol> {
    match &*expr.node {
        ExprNode::Var { name, .. } => Some(name),
        ExprNode::Send { recv: None, method, args, block: None, parenthesized: false }
            if args.is_empty() && !method.as_str().ends_with('?') =>
        {
            Some(method)
        }
        _ => None,
    }
}

fn is_explicit_predicate_send(expr: &Expr) -> bool {
    match &*expr.node {
        ExprNode::Send { recv: Some(_), method, args, .. }
            if method.as_str() == "!" && args.is_empty() =>
        {
            true
        }
        ExprNode::Send { recv: None, method, args, block: None, .. }
            if method.as_str() == "!" && args.len() == 1 =>
        {
            true
        }
        ExprNode::Send { recv: Some(target), method, args, .. } => {
            match (method.as_str(), args.as_slice()) {
                ("nil?" | "present?" | "blank?", []) => true,
                ("==" | "!=", [arg]) if is_nil_lit(arg) => true,
                ("is_a?" | "kind_of?" | "instance_of?", [_]) => true,
                ("==" | "!=", [_]) if class_read(target).is_some() => true,
                _ => false,
            }
        }
        _ => false,
    }
}

/// Tight pre-scan candidate check: `x = a || b` of bare locals or method calls
/// returns false so predicate-alias tracking stays off on ordinary fallback idioms.
fn is_explicit_predicate_candidate(expr: &Expr) -> bool {
    if is_explicit_predicate_send(expr) {
        return true;
    }
    match &*expr.node {
        ExprNode::BoolOp { op: BoolOpKind::And, .. } => true,
        ExprNode::BoolOp { op: BoolOpKind::Or, left, right, .. } => {
            is_explicit_predicate_candidate(left) || is_explicit_predicate_candidate(right)
        }
        _ => false,
    }
}

fn is_explicit_predicate_rhs(expr: &Expr) -> bool {
    is_explicit_predicate_send(expr)
        || matches!(&*expr.node, ExprNode::BoolOp { op: BoolOpKind::And | BoolOpKind::Or, .. })
}

/// Fast linear pre-scan checking whether a body contains any local assignment
/// whose innermost RHS can produce a non-empty predicate alias.
pub(super) fn has_predicate_alias_candidate(expr: &Expr) -> bool {
    if let ExprNode::Assign { .. } = &*expr.node {
        let mut has_var_target = false;
        let mut rhs = expr;
        while let ExprNode::Assign { target, value } = &*rhs.node {
            if matches!(target, LValue::Var { .. }) {
                has_var_target = true;
            }
            rhs = value;
        }
        if has_var_target && is_explicit_predicate_candidate(rhs) {
            return true;
        }
    }
    let mut found = false;
    expr.node.for_each_child(&mut |c| {
        if !found && has_predicate_alias_candidate(c) {
            found = true;
        }
    });
    found
}

pub(super) fn extract_alias_entry(
    rhs: &Expr,
    chained_locals: &[Symbol],
    target_exprs: &[&Expr],
    pre_stmt_aliases: &PredAliases,
    pre_stmt_is_real_local: &dyn Fn(&Symbol) -> bool,
    probe: &Probe,
) -> Option<AliasEntry> {
    if pre_stmt_aliases.dynamic_locals {
        return None;
    }
    let raw_pred = if let Some(name) = bare_local_read(rhs) {
        pre_stmt_aliases.raw_entry(name).map(|e| e.pred.clone())?
    } else if is_explicit_predicate_rhs(rhs) {
        extract_narrowing_with(rhs, probe)?
    } else {
        return None;
    };

    let filtered = filter_local_only(raw_pred, pre_stmt_is_real_local)?;

    let mut targets: crate::det::HashSet<Symbol> = Default::default();
    collect_pred_locals(&filtered, &mut targets);
    if targets.is_empty() {
        return None;
    }

    let mut rhs_writes = WriteSummary::default();
    for te in target_exprs {
        collect_local_writes(te, &mut rhs_writes);
    }
    collect_local_writes(rhs, &mut rhs_writes);

    if rhs_writes.dynamic || rhs_writes.wildcard {
        return None;
    }
    if chained_locals.iter().any(|c| targets.contains(c)) {
        return None;
    }
    if targets.iter().any(|t| rhs_writes.written.contains(t))
        || chained_locals.iter().any(|c| rhs_writes.written.contains(c))
    {
        return None;
    }
    let is_closure_written = |name: &Symbol| {
        pre_stmt_aliases.is_closure_written(name) || rhs_writes.closure_written.contains(name)
    };
    if targets.iter().any(is_closure_written) || chained_locals.iter().any(is_closure_written) {
        return None;
    }

    let bool_valued = matches!(rhs.ty, Some(Ty::Bool));
    Some(AliasEntry { pred: filtered, bool_valued })
}

fn is_dynamic_escape_name(name: &str) -> bool {
    matches!(
        name,
        "binding"
            | "eval"
            | "local_variable_set"
            | "instance_eval"
            | "class_eval"
            | "module_eval"
    )
}

fn is_dynamic_local_escape_node(node: &ExprNode) -> bool {
    match node {
        ExprNode::Send { method, args, .. } => match method.as_str() {
            "binding" | "eval" | "local_variable_set" => true,
            "instance_eval" | "class_eval" | "module_eval" => !args.is_empty(),
            "send" | "public_send" | "__send__" | "method" | "public_method" => {
                if let Some(first) = args.first() {
                    let safe_literal = match &*first.node {
                        ExprNode::Lit { value: Literal::Sym { value } } => {
                            !is_dynamic_escape_name(value.as_str())
                        }
                        ExprNode::Lit { value: Literal::Str { value } } => {
                            !is_dynamic_escape_name(value.as_str())
                        }
                        _ => false,
                    };
                    !safe_literal
                } else {
                    false
                }
            }
            _ => false,
        },
        ExprNode::MethodRef { name, .. } => is_dynamic_escape_name(name.as_str()),
        _ => false,
    }
}

pub(super) fn has_dynamic_local_write(expr: &Expr) -> bool {
    if is_dynamic_local_escape_node(&expr.node) {
        return true;
    }
    let mut found = false;
    expr.node.for_each_child(&mut |c| {
        if !found && has_dynamic_local_write(c) {
            found = true;
        }
    });
    found
}

pub(super) fn contains_lambda(expr: &Expr) -> bool {
    if matches!(&*expr.node, ExprNode::Lambda { .. }) {
        return true;
    }
    let mut found = false;
    expr.node.for_each_child(&mut |c| {
        if !found && contains_lambda(c) {
            found = true;
        }
    });
    found
}

pub(super) fn contains_retry(expr: &Expr) -> bool {
    match &*expr.node {
        ExprNode::Retry => true,
        ExprNode::BeginRescue { .. } => false,
        _ => {
            let mut found = false;
            expr.node.for_each_child(&mut |c| {
                if !found && contains_retry(c) {
                    found = true;
                }
            });
            found
        }
    }
}

fn record_write(name: &Symbol, shadowed: &[Symbol], in_lambda: bool, out: &mut WriteSummary) {
    if shadowed.contains(name) {
        return;
    }
    out.written.insert(name.clone());
    if in_lambda {
        out.closure_written.insert(name.clone());
    }
}

fn collect_pattern_bindings(
    pattern: &Pattern,
    shadowed: &[Symbol],
    in_lambda: bool,
    out: &mut WriteSummary,
) {
    match pattern {
        Pattern::Bind { name } => record_write(name, shadowed, in_lambda, out),
        Pattern::Array { elems, rest } => {
            if let Some(name) = rest {
                record_write(name, shadowed, in_lambda, out);
            }
            for elem in elems {
                collect_pattern_bindings(elem, shadowed, in_lambda, out);
            }
        }
        Pattern::Record { fields, .. } => {
            for (_, field) in fields {
                collect_pattern_bindings(field, shadowed, in_lambda, out);
            }
        }
        Pattern::Wildcard | Pattern::Lit { .. } | Pattern::Expr { .. } => {}
    }
}

pub(super) fn collect_pattern_writes(pattern: &Pattern, out: &mut WriteSummary) {
    fn walk_exprs(pattern: &Pattern, out: &mut WriteSummary) {
        match pattern {
            Pattern::Expr { expr } => collect_local_writes(expr, out),
            Pattern::Array { elems, .. } => {
                for e in elems {
                    walk_exprs(e, out);
                }
            }
            Pattern::Record { fields, .. } => {
                for (_, p) in fields {
                    walk_exprs(p, out);
                }
            }
            Pattern::Wildcard | Pattern::Bind { .. } | Pattern::Lit { .. } => {}
        }
    }
    collect_pattern_bindings(pattern, &[], false, out);
    walk_exprs(pattern, out);
}

pub(super) fn collect_match_pattern_writes(pattern: &MatchPattern, out: &mut WriteSummary) {
    let mut names = Vec::new();
    pattern.bound_names(&mut names);
    for name in names {
        out.written.insert(name);
    }
    pattern.for_each_expr(&mut |e| collect_local_writes(e, out));
}

pub(super) fn collect_local_writes(expr: &Expr, out: &mut WriteSummary) {
    let mut shadowed = Vec::new();
    collect_local_writes_inner(expr, &mut shadowed, false, out);
}

fn collect_local_writes_inner(
    expr: &Expr,
    shadowed: &mut Vec<Symbol>,
    in_lambda: bool,
    out: &mut WriteSummary,
) {
    if is_dynamic_local_escape_node(&expr.node) {
        out.dynamic = true;
    }
    match &*expr.node {
        ExprNode::Lambda {
            params,
            rest_param,
            extra_params,
            block_param,
            block_locals,
            body,
            ..
        } => {
            let base = shadowed.len();
            shadowed.extend(params.iter().cloned());
            shadowed.extend(rest_param.iter().cloned());
            shadowed.extend(
                extra_params
                    .iter()
                    .filter(|p| !p.name.as_str().is_empty())
                    .map(|p| p.name.clone()),
            );
            shadowed.extend(block_param.iter().cloned());
            shadowed.extend(block_locals.iter().cloned());
            for p in extra_params {
                if let Some(d) = &p.default {
                    collect_local_writes_inner(d, shadowed, true, out);
                }
            }
            collect_local_writes_inner(body, shadowed, true, out);
            shadowed.truncate(base);
            return;
        }
        ExprNode::Let { name, value, body, .. } => {
            collect_local_writes_inner(value, shadowed, in_lambda, out);
            let base = shadowed.len();
            shadowed.push(name.clone());
            collect_local_writes_inner(body, shadowed, in_lambda, out);
            shadowed.truncate(base);
            return;
        }
        ExprNode::Assign { target: LValue::Var { name, .. }, .. }
        | ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } => {
            record_write(name, shadowed, in_lambda, out);
        }
        ExprNode::MultiAssign { targets, .. } => {
            for target in targets {
                if let LValue::Var { name, .. } = target {
                    record_write(name, shadowed, in_lambda, out);
                }
            }
        }
        ExprNode::Case { arms, .. } => {
            for arm in arms {
                collect_pattern_bindings(&arm.pattern, shadowed, in_lambda, out);
            }
        }
        ExprNode::CaseMatch { arms, .. } => {
            let mut names = Vec::new();
            for arm in arms {
                names.clear();
                arm.pattern.bound_names(&mut names);
                for name in &names {
                    record_write(name, shadowed, in_lambda, out);
                }
            }
        }
        ExprNode::MatchRequired { pattern, .. } | ExprNode::MatchPredicate { pattern, .. } => {
            let mut names = Vec::new();
            pattern.bound_names(&mut names);
            for name in &names {
                record_write(name, shadowed, in_lambda, out);
            }
        }
        ExprNode::BeginRescue { rescues, .. } => {
            for rescue in rescues {
                if let Some(name) = &rescue.binding {
                    record_write(name, shadowed, in_lambda, out);
                }
            }
        }
        _ => {}
    }
    expr.node
        .for_each_child(&mut |c| collect_local_writes_inner(c, shadowed, in_lambda, out));
}

#[cfg(test)]
mod predicate_alias_tests {
    use super::*;
    use crate::analyze::body::{BodyTyper, ClassInfo, Ctx, union_of};
    use crate::det::HashMap;
    use crate::ident::VarId;
    use crate::span::Span;

    fn parse(source: &str) -> Expr {
        let parsed = ruby_prism::parse(source.as_bytes());
        assert_eq!(parsed.errors().count(), 0, "invalid test source: {source}");
        let program = parsed.node();
        crate::ingest::expr::ingest_expr(
            &program.as_program_node().unwrap().statements().as_node(),
            "predicate_alias_test.rb",
        )
        .unwrap()
    }

    fn parse_with_params(params: &[&str], body: &str) -> Expr {
        let src = format!("def _test({})\n{}\nend\n", params.join(", "), body);
        let parsed = ruby_prism::parse(src.as_bytes());
        assert_eq!(parsed.errors().count(), 0, "invalid test source: {src}");
        let program = parsed.node().as_program_node().unwrap();
        let def = program
            .statements()
            .body()
            .iter()
            .next()
            .unwrap()
            .as_def_node()
            .unwrap();
        crate::ingest::expr::ingest_expr(&def.body().unwrap(), "predicate_alias_test.rb").unwrap()
    }

    fn class_ty(name: &str) -> Ty {
        Ty::Class {
            id: ClassId(Symbol::from(name)),
            args: vec![].into(),
        }
    }

    fn track_ty() -> Ty {
        class_ty("Track")
    }

    fn playlist_ty() -> Ty {
        class_ty("Playlist")
    }

    fn user_ty() -> Ty {
        class_ty("User")
    }

    fn admin_ty() -> Ty {
        class_ty("Admin")
    }

    fn record_union() -> Ty {
        union_of(track_ty(), playlist_ty())
    }

    fn test_classes() -> HashMap<ClassId, ClassInfo> {
        let mut classes: HashMap<ClassId, ClassInfo> = HashMap::default();

        let mut track = ClassInfo::default();
        track.instance_methods.insert(Symbol::from("has_audio?"), Ty::Bool);
        track.instance_methods.insert(Symbol::from("title"), Ty::Str);
        classes.insert(ClassId(Symbol::from("Track")), track);

        let mut playlist = ClassInfo::default();
        playlist.instance_methods.insert(
            Symbol::from("tracks"),
            Ty::Array { elem: Arc::new(track_ty()) },
        );
        playlist.instance_methods.insert(Symbol::from("title"), Ty::Str);
        classes.insert(ClassId(Symbol::from("Playlist")), playlist);

        let mut user = ClassInfo::default();
        user.instance_methods.insert(Symbol::from("name"), Ty::Str);
        user.instance_methods.insert(Symbol::from("member_panel"), Ty::Str);
        classes.insert(ClassId(Symbol::from("User")), user);

        let mut admin = ClassInfo::default();
        admin.instance_methods.insert(Symbol::from("admin_panel"), Ty::Str);
        classes.insert(ClassId(Symbol::from("Admin")), admin);

        let mut player = ClassInfo::default();
        let opt_record = union_of(record_union(), Ty::Nil);
        player.attributes.fields.insert(Symbol::from("item"), opt_record.clone());
        player.instance_methods.insert(Symbol::from("item"), opt_record);
        player.instance_methods.insert(Symbol::from("item="), record_union());
        let opt_str = union_of(Ty::Str, Ty::Nil);
        player.attributes.fields.insert(Symbol::from("foo"), opt_str.clone());
        player.instance_methods.insert(Symbol::from("foo"), opt_str);
        player.instance_methods.insert(Symbol::from("playlist"), Ty::Bool);
        classes.insert(ClassId(Symbol::from("Player")), player);

        let mut holder = ClassInfo::default();
        holder.attributes.fields.insert(Symbol::from("item"), record_union());
        holder.instance_methods.insert(Symbol::from("item"), record_union());
        holder.instance_methods.insert(Symbol::from("item="), record_union());
        classes.insert(ClassId(Symbol::from("Holder")), holder);

        let mut presenter = ClassInfo::default();
        presenter.class_methods.insert(Symbol::from("new"), class_ty("Presenter"));
        classes.insert(ClassId(Symbol::from("Presenter")), presenter);

        let mut rebinder = ClassInfo::default();
        rebinder.class_methods.insert(Symbol::from("call"), Ty::Nil);
        classes.insert(ClassId(Symbol::from("Rebinder")), rebinder);

        classes
    }

    fn ctx_with(locals: &[(&str, Ty)]) -> Ctx {
        let mut ctx = Ctx::default();
        for (name, ty) in locals {
            ctx.local_bindings.insert(Symbol::from(*name), ty.clone());
        }
        ctx
    }

    fn find_send_recv_tys(expr: &Expr, method_name: &str) -> Vec<Ty> {
        fn walk(e: &Expr, method_name: &str, out: &mut Vec<Ty>) {
            if let ExprNode::Send { recv: Some(r), method, .. } = &*e.node {
                if method.as_str() == method_name {
                    if let Some(ty) = &r.ty {
                        out.push(ty.clone());
                    }
                }
            }
            e.node.for_each_child(&mut |c| walk(c, method_name, out));
        }
        let mut out = Vec::new();
        walk(expr, method_name, &mut out);
        out
    }

    fn has_any_diagnostic(expr: &Expr) -> bool {
        if expr.diagnostic().is_some() {
            return true;
        }
        let mut found = false;
        expr.node.for_each_child(&mut |c| found |= has_any_diagnostic(c));
        found
    }

    // -------------------------------------------------------------------------
    // Pre-scan gate
    // -------------------------------------------------------------------------

    #[test]
    fn prescan_gate_skips_plain_or_and_plain_copy() {
        assert!(!has_predicate_alias_candidate(&parse("x = a || b")));
        assert!(!has_predicate_alias_candidate(&parse("x = y")));
        assert!(!has_predicate_alias_candidate(&parse("x = foo.bar || baz")));
        assert!(has_predicate_alias_candidate(&parse("x = record.is_a?(Playlist)")));
        assert!(has_predicate_alias_candidate(&parse("x = !flag")));
        assert!(has_predicate_alias_candidate(&parse("x = a && b")));
        assert!(has_predicate_alias_candidate(&parse("x = a || b.nil?")));
        assert!(has_predicate_alias_candidate(&parse("a = b = x.present?")));
    }

    // -------------------------------------------------------------------------
    // Positive narrowing tests
    // -------------------------------------------------------------------------

    #[test]
    fn short_circuit_if_unless_ternary_and_negation() {
        let classes = test_classes();
        let ctx = ctx_with(&[("record", record_union())]);

        let mut expr = parse(
            r#"
            playlist = record.is_a?(Playlist)
            if playlist || record.has_audio?
              1
            else
              2
            end
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "has_audio?"), vec![track_ty()]);
        assert!(!has_any_diagnostic(&expr));

        let mut expr = parse(
            r#"
            playlist = record.is_a?(Playlist)
            if playlist
              record.tracks
            else
              record.has_audio?
            end
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "tracks"), vec![playlist_ty()]);
        assert_eq!(find_send_recv_tys(&expr, "has_audio?"), vec![track_ty()]);

        let mut expr = parse(
            r#"
            playlist = record.is_a?(Playlist)
            unless playlist
              record.has_audio?
            else
              record.tracks
            end
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "has_audio?"), vec![track_ty()]);
        assert_eq!(find_send_recv_tys(&expr, "tracks"), vec![playlist_ty()]);

        let mut expr = parse(
            r#"
            playlist = record.is_a?(Playlist)
            a = playlist ? record.tracks : record.has_audio?
            b = !playlist ? record.has_audio? : record.tracks
            c = !!playlist ? record.tracks : record.has_audio?
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(
            find_send_recv_tys(&expr, "tracks"),
            vec![playlist_ty(), playlist_ty(), playlist_ty()]
        );
        assert_eq!(
            find_send_recv_tys(&expr, "has_audio?"),
            vec![track_ty(), track_ty(), track_ty()]
        );
    }

    #[test]
    fn early_return_guards_through_aliases() {
        let classes = test_classes();
        let opt_user = union_of(user_ty(), Ty::Nil);
        let ctx = ctx_with(&[("user", opt_user)]);

        for src in [
            "missing = user.nil?; return if missing; user.name",
            "present = user.present?; return unless present; user.name",
            "blank = user.blank?; return if blank; user.name",
            "eq_nil = (user == nil); return if eq_nil; user.name",
            "neq_nil = (user != nil); return unless neq_nil; user.name",
            "not_user = !user; return if not_user; user.name",
        ] {
            let mut expr = parse(src);
            let ty = BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
            assert_eq!(ty, Ty::Str, "source: {src}");
            assert_eq!(find_send_recv_tys(&expr, "name"), vec![user_ty()], "source: {src}");
        }
    }

    #[test]
    fn negation_chained_copy_and_self_inversion_aliases() {
        let classes = test_classes();
        let mixed = union_of(Ty::Str, Ty::Int);
        let ctx = ctx_with(&[("x", mixed)]);

        // `copy = is_str; is_str = false` -> `copy` survives and narrows `x` to String.
        let mut expr = parse_with_params(
            &["x"],
            r#"
            is_str = x.is_a?(String)
            not_str = !is_str
            copy = is_str
            is_str = false
            a = copy ? x.upcase : ""
            b = not_str ? x.abs : x.upcase
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "upcase"), vec![Ty::Str, Ty::Str]);
        assert_eq!(find_send_recv_tys(&expr, "abs"), vec![Ty::Int]);

        // `if is_admin ... elsif not_admin` (Proposal Example 3)
        let uctx = ctx_with(&[("user", union_of(admin_ty(), user_ty()))]);
        let mut expr = parse_with_params(
            &["user"],
            r#"
            is_admin = user.is_a?(Admin)
            not_admin = !is_admin
            if is_admin
              user.admin_panel
            elsif not_admin
              user.member_panel
            end
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &uctx);
        assert_eq!(find_send_recv_tys(&expr, "admin_panel"), vec![admin_ty()]);
        assert_eq!(find_send_recv_tys(&expr, "member_panel"), vec![user_ty()]);

        // Self-inversion `playlist = !playlist`
        let rctx = ctx_with(&[("record", record_union())]);
        let mut expr = parse(
            r#"
            playlist = record.is_a?(Playlist)
            playlist = !playlist
            if playlist
              record.has_audio?
            else
              record.tracks
            end
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &rctx);
        assert_eq!(find_send_recv_tys(&expr, "has_audio?"), vec![track_ty()]);
        assert_eq!(find_send_recv_tys(&expr, "tracks"), vec![playlist_ty()]);

        // Chained assignment `a = b = record.is_a?(Playlist)`
        let mut expr = parse(
            r#"
            a = b = record.is_a?(Playlist)
            x = a ? record.tracks : []
            y = b ? record.tracks : []
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &rctx);
        assert_eq!(
            find_send_recv_tys(&expr, "tracks"),
            vec![playlist_ty(), playlist_ty()]
        );
    }

    #[test]
    fn compound_alias_narrows_both_target_and_non_bool_alias_and_filters_ivars() {
        let classes = test_classes();
        let opt_str = union_of(Ty::Str, Ty::Nil);
        let mut ctx = ctx_with(&[("a", record_union()), ("maybe_str", opt_str.clone())]);
        ctx.ivar_bindings.insert(Symbol::from("ivar"), opt_str);

        // `x = a.is_a?(Playlist) && maybe_str` narrows `a`, `maybe_str`, AND `x` itself.
        let mut expr = parse(
            r#"
            x = a.is_a?(Playlist) && maybe_str
            if x
              a.tracks
              maybe_str.upcase
              x
            end
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "tracks"), vec![playlist_ty()]);
        assert_eq!(find_send_recv_tys(&expr, "upcase"), vec![Ty::Str]);
        let ExprNode::Seq { exprs } = &*expr.node else { panic!() };
        let ExprNode::If { then_branch, .. } = &*exprs[1].node else { panic!() };
        // `x` in then_branch must have Nil stripped (`Bool | Str`).
        assert_eq!(then_branch.ty.as_ref(), Some(&union_of(Ty::Bool, Ty::Str)));

        // `x = a.is_a?(Playlist) && @ivar.nil?` keeps only `a`, drops `@ivar`.
        let mut expr = parse(
            r#"
            x = a.is_a?(Playlist) && @ivar.nil?
            @ivar = "now_string"
            if x
              a.tracks
              @ivar
            end
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "tracks"), vec![playlist_ty()]);
        let ExprNode::Seq { exprs } = &*expr.node else { panic!() };
        let ExprNode::If { then_branch, .. } = &*exprs[2].node else { panic!() };
        assert_eq!(then_branch.ty.as_ref(), Some(&Ty::Str));
    }

    #[test]
    fn flow_locals_join_through_predicate_alias() {
        let classes = test_classes();
        let hash_ty = Ty::Hash {
            key: Arc::new(Ty::Sym),
            value: Arc::new(Ty::Str),
        };
        let ctx = ctx_with(&[("child", union_of(hash_ty.clone(), Ty::Str))]);
        let mut expr = parse(
            r#"
            is_hash = child.is_a?(Hash)
            child = {} unless is_hash
            child
            "#,
        );
        let ty = BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert!(matches!(ty, Ty::Hash { .. }), "expected Hash after flow_locals join, got {ty:?}");
    }

    #[test]
    fn query_class_objects_and_is_a_settled_preserved_on_leaf_alias() {
        let classes = test_classes();

        // `query_class_objects` on `is_cls = x.is_a?(Class)` and negated `not_cls = !is_cls`
        // Using `parse_with_params(&["x"], ...)` so `x` parses as a real `ExprNode::Var`.
        let inquirers = crate::det::HashSet::default();
        let ctx = ctx_with(&[
            ("x", union_of(class_ty("Class"), Ty::Str)),
            ("flag", Ty::Bool),
        ]);
        let find_module_query_decisions = |expr: &Expr| -> Vec<bool> {
            fn walk(e: &Expr, out: &mut Vec<bool>) {
                if let ExprNode::Send { method, .. } = &*e.node {
                    if method.as_str() == "const_defined?" {
                        out.push(e.decisions & crate::expr::MODULE_QUERY != 0);
                    }
                }
                e.node.for_each_child(&mut |c| walk(c, out));
            }
            let mut out = Vec::new();
            walk(expr, &mut out);
            out
        };
        let mut expr = parse_with_params(
            &["x", "flag"],
            r#"
            is_cls = x.is_a?(Class)
            not_cls = !is_cls
            if is_cls
              x.const_defined?(:FOO)
            end
            unless not_cls
              x.const_defined?(:BAR)
            end
            return unless is_cls
            if flag
              x
            else
              Track
            end
            "#,
        );
        BodyTyper::new(&classes)
            .with_inquirers(&inquirers)
            .analyze_expr(&mut expr, &ctx);
        assert_eq!(find_module_query_decisions(&expr), vec![true, true]);
        assert!(!has_any_diagnostic(&expr));
        // After `return unless is_cls`, `local_ctx.query_class_objects` contains `x`,
        // so `if flag; x; else; Track; end` carries `CLASS_OBJECT_VALUE` via
        // `each_branch_is_class_object`.
        let ExprNode::Seq { exprs } = &*expr.node else { panic!() };
        assert_ne!(
            exprs.last().unwrap().decisions & crate::expr::CLASS_OBJECT_VALUE,
            0,
            "leaf Class alias must populate query_class_objects"
        );

        // `is_a_settled` on leaf alias: `x: String`, `is_str = x.is_a?(String)` -> else branch dropped.
        let ctx = ctx_with(&[("x", Ty::Str)]);
        let mut expr = parse(
            r#"
            is_str = x.is_a?(String)
            if is_str
              1
            else
              "unreachable"
            end
            "#,
        );
        let ty = BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(ty, Ty::Int);

        // `class ==` / `class !=` alias and block-local predicate alias inside `items.each`
        let ctx = ctx_with(&[
            ("val", union_of(Ty::Str, Ty::Int)),
            ("items", Ty::Array { elem: Arc::new(record_union()) }),
        ]);
        let mut expr = parse(
            r#"
            is_str_cls = val.class == String
            if is_str_cls
              val.upcase
            end
            not_str_cls = val.class != String
            unless not_str_cls
              val.upcase
            end
            items.each do |r|
              p = r.is_a?(Playlist)
              p || r.has_audio?
            end
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "upcase"), vec![Ty::Str, Ty::Str]);
        assert_eq!(find_send_recv_tys(&expr, "has_audio?"), vec![track_ty()]);
    }

    #[test]
    fn parenthesized_reader_still_narrows_and_bareword_local_resolves_alias() {
        let classes = test_classes();
        let mut ctx = Ctx::default();
        ctx.self_ty = Some(class_ty("Player"));

        // `foo().present?` still narrows reader `foo`
        let mut expr = parse(
            r#"
            if foo().present?
              foo.upcase
            end
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "upcase"), vec![Ty::Str]);

        // Bareword Send (view-partial style: `parenthesized: false`) resolves local alias
        // even when `self` has a method of the same name (`Player#playlist`).
        let mut vctx = ctx.clone();
        vctx.local_bindings.insert(Symbol::from("record"), record_union());
        let assign = parse("playlist = record.is_a?(Playlist)");
        let bareword_playlist = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: None,
                method: Symbol::from("playlist"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        );
        let tracks_call = parse("record.tracks");
        let cond_if = Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: bareword_playlist,
                then_branch: tracks_call,
                else_branch: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }),
            },
        );
        let mut seq = Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![assign, cond_if] });
        BodyTyper::new(&classes).analyze_expr(&mut seq, &vctx);
        assert_eq!(find_send_recv_tys(&seq, "tracks"), vec![playlist_ty()]);
    }

    // -------------------------------------------------------------------------
    // Adversarial soundness regression tests (ALL must NOT narrow!)
    // -------------------------------------------------------------------------

    #[test]
    fn reader_narrowed_does_not_become_predicate_alias() {
        // Blocker #1: `return unless item` promotes `VarKey::Reader` into
        // `local_bindings`; subsequent `playlist = item.is_a?(Playlist)` must NOT
        // treat `item` as a real local.
        let classes = test_classes();
        let mut ctx = Ctx::default();
        ctx.self_ty = Some(class_ty("Player"));

        let mut expr = parse(
            r#"
            return unless item
            playlist = item.is_a?(Playlist)
            self.item = Track.new
            if playlist
              item.tracks
            end
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "tracks"), vec![record_union()]);
    }

    #[test]
    fn nil_seed_retype_drops_deferred_written_alias() {
        // Blocker #2a
        let classes = test_classes();
        let ctx = ctx_with(&[("record", record_union()), ("fallback", track_ty())]);
        let mut expr = parse(
            r#"
            playlist = record.is_a?(Playlist)
            count = nil
            on_render = -> { count = 1; record.tracks if playlist }
            record = fallback
            on_render.call
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "tracks"), vec![record_union()]);
    }

    #[test]
    fn refine_lambda_locals_drops_deferred_written_alias() {
        // Blocker #2b
        let classes = test_classes();
        let ctx = ctx_with(&[("record", record_union()), ("fallback", track_ty())]);
        let mut expr = parse(
            r#"
            playlist = record.is_a?(Playlist)
            title = ->(r) { r.title }
            on_render = -> { playlist ? title.call(record.tracks) : title.call(record) }
            record = fallback
            on_render.call
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "tracks"), vec![record_union()]);
    }

    #[test]
    fn same_statement_assign_boolop_and_if_deferred_writes_drop_closure_alias() {
        // Blocker #2c
        let classes = test_classes();
        let ctx = ctx_with(&[
            ("item", record_union()),
            ("record", record_union()),
            ("other", track_ty()),
        ]);

        // Assign target write
        let mut expr = parse(
            r#"
            playlist = item.is_a?(Playlist)
            item = Presenter.new(item, count: -> { playlist ? item.tracks : 1 })
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "tracks"), vec![record_union()]);

        // BoolOp right write
        let mut expr = parse(
            r#"
            playlist = record.is_a?(Playlist)
            (fn = -> { record.tracks if playlist }) && (record = other)
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "tracks"), vec![record_union()]);

        // If branch write
        let mut expr = parse(
            r#"
            playlist = record.is_a?(Playlist)
            if (fn = -> { record.tracks if playlist })
              record = other
            end
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "tracks"), vec![record_union()]);
    }

    #[test]
    fn dynamic_escapes_before_after_and_in_assign_disable_aliases() {
        let classes = test_classes();
        let ctx = ctx_with(&[
            ("record", record_union()),
            ("other", track_ty()),
            ("proc_obj", Ty::Untyped),
            ("dyn_name", Ty::Sym),
        ]);

        // Rev 2 Blocker #1: Assign recording dynamic_locals (`b = binding`)
        let mut expr = parse(
            r#"
            b = binding
            playlist = record.is_a?(Playlist)
            Rebinder.call(b)
            record.tracks if playlist
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "tracks"), vec![record_union()]);

        // Rev 3 Blocker #1: dynamic escape AFTER closure sets deferred_wildcard
        let mut expr = parse(
            r#"
            playlist = record.is_a?(Playlist)
            cb = -> { record.tracks if playlist }
            Rebinder.call(binding)
            cb.call
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "tracks"), vec![record_union()]);

        // All other dynamic local escape forms
        for escape in [
            r#"eval("record = other")"#,
            r#"local_variable_set(:record, other)"#,
            r#"instance_eval("record = other")"#,
            r#"send(:eval, "record = other")"#,
            r#"public_send(dyn_name)"#,
            r#"proc_obj.binding"#,
            r#"method(:eval)"#,
        ] {
            let src = format!(
                "playlist = record.is_a?(Playlist)\n{escape}\nrecord.tracks if playlist\n"
            );
            let mut expr = parse(&src);
            BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
            assert_eq!(
                find_send_recv_tys(&expr, "tracks"),
                vec![record_union()],
                "escape failed to invalidate: {escape}"
            );
        }

        // `flow_locals` dynamic escape inside same statement
        let hash_ty = Ty::Hash {
            key: Arc::new(Ty::Sym),
            value: Arc::new(Ty::Str),
        };
        let fctx = ctx_with(&[("child", union_of(hash_ty, Ty::Str))]);
        let mut expr = parse(
            r#"
            is_hash = child.is_a?(Hash)
            begin
              eval("child = 1")
              child = {} unless is_hash
            rescue
            end
            child
            "#,
        );
        let ty = BodyTyper::new(&classes).analyze_expr(&mut expr, &fctx);
        assert!(
            !matches!(ty, Ty::Hash { .. }),
            "flow_locals must not narrow through alias after eval, got {ty:?}"
        );
    }

    #[test]
    fn closure_written_in_assign_and_nested_closure_in_call_arg() {
        let classes = test_classes();
        let arr_int = Ty::Array { elem: Arc::new(Ty::Int) };
        let ctx = ctx_with(&[
            ("record", record_union()),
            ("rec", record_union()),
            ("other", track_ty()),
            ("items", arr_int),
            ("cbs", Ty::Array { elem: Arc::new(Ty::Untyped) }),
        ]);

        // `Assign` recording `closure_written`
        let mut expr = parse(
            r#"
            mut = -> { record = other }
            playlist = record.is_a?(Playlist)
            mut.call
            record.tracks if playlist
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "tracks"), vec![record_union()]);

        // Nested closure in call arg with sibling write
        let mut expr = parse(
            r#"
            foo(items.each { |i| p = rec.is_a?(Playlist); cbs << -> { rec.tracks if p } }, rec = other)
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "tracks"), vec![record_union()]);
    }

    #[test]
    fn reassignments_self_overwrites_and_side_effect_writes_invalidate() {
        let classes = test_classes();
        let opt_user = union_of(user_ty(), Ty::Nil);
        let ctx = ctx_with(&[
            ("record", record_union()),
            ("other", record_union()),
            ("other_track", track_ty()),
            ("user", opt_user.clone()),
            ("other_user", opt_user),
            ("x", union_of(Ty::Str, Ty::Int)),
            ("a", union_of(Ty::Str, Ty::Int)),
            ("arr", Ty::Array { elem: Arc::new(Ty::Untyped) }),
        ]);

        for src in [
            "playlist = record.is_a?(Playlist); record = other; record.tracks if playlist",
            "playlist = record.is_a?(Playlist); playlist = false; record.tracks if playlist",
            "playlist = (record = other).is_a?(Playlist); record.tracks if playlist",
            "playlist = record.is_a?(Playlist) && (record = other); record.tracks if playlist",
            "playlist = record.is_a?(Playlist); arr[record = other] = (playlist ? record.tracks : 0)",
            "playlist = record.is_a?(Playlist); if (record = other) && playlist; record.tracks; end",
            "playlist = record.is_a?(Playlist); ((record = other) && playlist) && record.tracks",
            "playlist = record.is_a?(Playlist); foo(record = other, playlist ? record.tracks : 0)",
            "playlist = record.is_a?(Playlist); [record = other, playlist ? record.tracks : 0]",
            "playlist = record.is_a?(Playlist); { a: (record = other), b: (playlist ? record.tracks : 0) }",
            r##"playlist = record.is_a?(Playlist); "#{record = other}#{playlist ? record.tracks : 0}""##,
        ] {
            let mut expr = parse(src);
            BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
            assert_eq!(
                find_send_recv_tys(&expr, "tracks"),
                vec![record_union()],
                "should not narrow: {src}"
            );
        }

        // Reassigning to a concrete non-Playlist type keeps that type (not overwritten to Playlist).
        let mut expr = parse("playlist = record.is_a?(Playlist); record = other_track; record.tracks if playlist");
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "tracks"), vec![track_ty()]);

        // `if playlist || (record = other)` -> else branch must NOT narrow `record`
        let mut expr = parse(
            r#"
            playlist = record.is_a?(Playlist)
            if playlist || (record = other)
              1
            else
              record.has_audio?
            end
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "has_audio?"), vec![record_union()]);

        // `return if (user = other_user) && missing` -> must NOT narrow `user`
        let mut expr = parse(
            r#"
            missing = user.nil?
            return if (user = other_user) && missing
            user.name
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(
            find_send_recv_tys(&expr, "name"),
            vec![union_of(user_ty(), Ty::Nil)]
        );

        // Self-overwrites: `x = x.is_a?(String)` and `a = b = a.is_a?(String)`
        let mut expr = parse("x = x.is_a?(String); x.upcase if x");
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "upcase"), vec![Ty::Bool]);

        let mut expr = parse("a = b = a.is_a?(String); a.upcase if b");
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "upcase"), vec![Ty::Bool]);
    }

    #[test]
    fn parenthesized_call_and_case_match_and_non_local_targets_do_not_narrow() {
        let classes = test_classes();
        let mut ctx = ctx_with(&[
            ("record", record_union()),
            ("other", track_ty()),
            ("x", record_union()),
            ("holder", class_ty("Holder")),
        ]);
        ctx.self_ty = Some(class_ty("Player"));
        ctx.ivar_bindings.insert(Symbol::from("record"), record_union());

        // Parenthesized bareword method call `playlist()` must NOT resolve local alias `playlist`
        let mut expr = parse_with_params(
            &["record"],
            r#"
            playlist = record.is_a?(Playlist)
            if playlist()
              record.tracks
            end
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "tracks"), vec![record_union()]);

        // CaseMatch guard after pattern-bound shadow
        let mut expr = parse_with_params(
            &["record", "x"],
            r#"
            playlist = record.is_a?(Playlist)
            case x
            in record if playlist
              record.tracks
            end
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "tracks"), vec![record_union()]);

        // CaseMatch pinned value after pattern-bound shadow
        let mut expr = parse_with_params(
            &["record", "x"],
            r#"
            playlist = record.is_a?(Playlist)
            case [x, 1]
            in [record, ^(playlist ? record.tracks : 0)]
              1
            end
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        let pin_recv_tys = find_send_recv_tys(&expr, "tracks");
        assert_eq!(pin_recv_tys.len(), 1);
        assert_ne!(pin_recv_tys[0], playlist_ty());

        // Ivar target does not become alias (`@record = other` leaves `@record` as `Track`, not `Playlist`)
        let mut expr = parse_with_params(
            &["other"],
            r#"
            p = @record.is_a?(Playlist)
            @record = other
            @record.tracks if p
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "tracks"), vec![track_ty()]);

        // Member target does not become alias (`holder` is a real Var, so `holder.item` is VarKey::Member)
        let mut expr = parse_with_params(
            &["holder", "other"],
            r#"
            p = holder.item.is_a?(Playlist)
            holder.item = other
            holder.item.tracks if p
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "tracks"), vec![record_union()]);
    }

    #[test]
    fn loops_blocks_begin_rescue_retry_rescue_modifier_and_let() {
        let classes = test_classes();
        let ctx = ctx_with(&[
            ("record", record_union()),
            ("other", track_ty()),
            ("cond", Ty::Bool),
            ("items", Ty::Array { elem: Arc::new(record_union()) }),
            ("cbs", Ty::Array { elem: Arc::new(Ty::Untyped) }),
        ]);

        // Loop with shared outer alias captured by inner closure
        let mut expr = parse(
            r#"
            playlist = nil
            items.each do |r|
              playlist = r.is_a?(Playlist)
              cbs << -> { r.tracks if playlist }
            end
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "tracks"), vec![record_union()]);

        // Block param shadowing drops inside block, survives after block
        let mut expr = parse(
            r#"
            playlist = record.is_a?(Playlist)
            items.each do |record|
              record.tracks if playlist
            end
            record.tracks if playlist
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(
            find_send_recv_tys(&expr, "tracks"),
            vec![record_union(), playlist_ty()]
        );

        // `while` mutating `record` or `playlist`
        for src in [
            "playlist = record.is_a?(Playlist); while cond; record.tracks if playlist; record = other; end",
            "playlist = record.is_a?(Playlist); while cond; record.tracks if playlist; playlist = false; end",
        ] {
            let mut expr = parse(src);
            BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
            assert_eq!(find_send_recv_tys(&expr, "tracks"), vec![record_union()], "{src}");
        }

        // `begin/rescue/else/ensure` with mutation + `retry`, and `RescueModifier`
        for src in [
            "playlist = record.is_a?(Playlist); begin; record = other; rescue; record.tracks if playlist; end",
            "playlist = record.is_a?(Playlist); begin; record.tracks if playlist; rescue; record = other; retry; end",
            "playlist = record.is_a?(Playlist); begin; record = other; ensure; record.tracks if playlist; end",
            "playlist = record.is_a?(Playlist); (record = other) rescue (record.tracks if playlist)",
        ] {
            let mut expr = parse(src);
            BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
            assert_eq!(find_send_recv_tys(&expr, "tracks"), vec![record_union()], "{src}");
        }

        // `Let` invalidates and does not create new aliases
        let let_inval = Expr::new(
            Span::synthetic(),
            ExprNode::Seq {
                exprs: vec![
                    parse("playlist = record.is_a?(Playlist)"),
                    Expr::new(
                        Span::synthetic(),
                        ExprNode::Let {
                            id: VarId(1),
                            name: Symbol::from("record"),
                            value: parse("other"),
                            body: parse("record.tracks if playlist"),
                        },
                    ),
                ],
            },
        );
        let mut expr = let_inval;
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "tracks"), vec![track_ty()]);

        let mut expr = Expr::new(
            Span::synthetic(),
            ExprNode::Let {
                id: VarId(1),
                name: Symbol::from("playlist"),
                value: parse("record.is_a?(Playlist)"),
                body: parse("record.tracks if playlist"),
            },
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "tracks"), vec![record_union()]);
    }

    #[test]
    fn plain_copy_preserves_own_truthiness_narrowing() {
        let classes = test_classes();
        let ctx = ctx_with(&[("record", union_of(Ty::Str, Ty::Nil))]);
        let mut expr = parse(
            r#"
            x = record
            if x
              x.upcase
            end
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(find_send_recv_tys(&expr, "upcase"), vec![Ty::Str]);
    }

    #[test]
    fn rewritten_if_to_assign_does_not_panic_and_preserves_narrowing() {
        // Repro for `If` rewritten in place into a bare `Assign` during
        // `analyze_expr_role` (via `superclass_never_responds` or
        // `constant_predicate_parts`) inside a `Seq` with predicate-alias tracking.
        let mut classes = test_classes();
        classes.insert(ClassId(Symbol::from("Base")), ClassInfo::default());
        let mut child = ClassInfo::default();
        child.parent = Some(ClassId(Symbol::from("Base")));
        classes.insert(ClassId(Symbol::from("Child")), child);

        let opt_str = union_of(Ty::Str, Ty::Nil);

        // 1. `superclass_never_responds` rewrites `if superclass.respond_to?(:settings)`
        // into its `else` branch `base = fallback`, followed by a predicate alias.
        let mut ctx = ctx_with(&[("fallback", opt_str.clone())]);
        ctx.self_ty = Some(class_ty("Child"));
        ctx.class_side = true;
        let mut expr = parse_with_params(
            &["fallback"],
            r#"
            if superclass.respond_to?(:settings)
              base = superclass.settings
            else
              base = fallback
            end
            empty = base.nil?
            empty ? "default" : base.upcase
            "#,
        );
        let ty = BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(ty, Ty::Str);
        assert_eq!(find_send_recv_tys(&expr, "upcase"), vec![Ty::Str]);

        // 2. Prior alias touching `base` must be invalidated when the rewritten
        // `If -> Assign` overwrites `base`.
        let mut ctx2 = ctx_with(&[
            ("base", record_union()),
            ("fallback", record_union()),
        ]);
        ctx2.self_ty = Some(class_ty("Child"));
        ctx2.class_side = true;
        let mut expr = parse_with_params(
            &["base", "fallback"],
            r#"
            playlist = base.is_a?(Playlist)
            if superclass.respond_to?(:settings)
              base = superclass.settings
            else
              base = fallback
            end
            base.tracks if playlist
            "#,
        );
        BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx2);
        assert_eq!(find_send_recv_tys(&expr, "tracks"), vec![record_union()]);

        // 3. `constant_predicate_parts` rewrites `if enabled?` into its `else`
        // branch `base = fallback`, followed by a predicate alias.
        let mut const_preds: HashMap<(ClassId, Symbol), bool> = HashMap::default();
        const_preds.insert((ClassId(Symbol::from("Child")), Symbol::from("enabled?")), false);
        let mut ctx3 = ctx_with(&[("fallback", opt_str)]);
        ctx3.self_ty = Some(class_ty("Child"));
        let mut expr = parse_with_params(
            &["fallback"],
            r#"
            if enabled?
              base = "yes"
            else
              base = fallback
            end
            empty = base.nil?
            empty ? "default" : base.upcase
            "#,
        );
        let ty = BodyTyper::new(&classes)
            .with_constant_predicates(&const_preds)
            .analyze_expr(&mut expr, &ctx3);
        assert_eq!(ty, Ty::Str);
        assert_eq!(find_send_recv_tys(&expr, "upcase"), vec![Ty::Str]);
    }
}
