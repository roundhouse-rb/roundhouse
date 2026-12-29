//! Arel IR — query algebra evaluable at transpile time.
//!
//! See `project_arel_compile_time_first.md` for the architectural
//! direction this implements. Phase 1 contains:
//!
//! - `ir`       — type definitions for the algebra (`ArelOp`,
//!                `Predicate`, `Value`, …).
//! - `visitor`  — `ArelVisitor` trait + `SqliteVisitor`
//!                implementation that turns an `ArelOp` into the
//!                same kind of `Expr` today's per-shape adapter
//!                methods produce.
//! - `build`    — `try_build_arel`: pattern recognizer that maps
//!                a Send call site to an `ArelOp`. Returns None
//!                for shapes the lowerer can't statically resolve;
//!                those route to runtime fallback in Phase 2.

pub mod build;
pub mod ir;
mod optimization;
pub mod visitor;
mod ruby_values;

pub use build::{try_build_arel, try_build_arel_with_assocs};
pub use optimization::QueryOptimization;
pub use ir::{
    ArelOp, Assignment, ColRef, ColumnSpec, Delete, Direction, Insert, Join, JoinKind, LimitSpec,
    Order, Predicate, PreloadDirective, Select, Update, Value, ValueType,
};
pub use visitor::{ArelVisitor, SqliteVisitor};
pub(crate) use ruby_values::StringEnums;

use crate::det::HashMap;

use crate::analyze::ClassInfo;
use crate::expr::{Expr, ExprNode, InterpPart, LValue};
use crate::ident::{ClassId, Symbol, VarId};
use crate::schema::Schema;
use crate::ty::Ty;

/// The residue ledger and the emitter must agree on which expressions
/// become direct SQL. Keep the builder available for schema checks even
/// when the application requests runtime reads.
pub(crate) fn try_specialize(
    expr: &Expr,
    schema: &Schema,
    registry: &HashMap<ClassId, ClassInfo>,
    assocs: &[crate::lower::model_associations::AssociationEdge],
) -> Option<(ArelOp, ClassId)> {
    let plan = try_build_arel_with_assocs(expr, schema, registry, assocs)?;
    if QueryOptimization::current() == QueryOptimization::Off && matches!(plan.0, ArelOp::Select(_)) {
        return None;
    }
    Some(plan)
}

/// Rewrite an Expr tree in-place: every Send that `try_specialize`
/// recognizes is replaced by the visitor-emitted Expr. Sends that
/// don't match are left intact; recursion continues into their
/// receiver, args, and block.
///
/// The replacement happens top-down: when an outer Send matches, we
/// don't recurse into its parts (they're consumed into the
/// visitor-built tree). Inner Sends inside the visitor's output
/// don't need re-inspection — they're target-runtime Db.* calls,
/// not user code.
pub fn rewrite_arel_in_expr(
    expr: &mut Expr,
    schema: &Schema,
    registry: &HashMap<ClassId, ClassInfo>,
) {
    let _ = rewrite_arel_in_expr_with_assocs(expr, schema, registry, &[]);
}

/// As `rewrite_arel_in_expr`, but with the app's association graph so
/// `includes(:assoc)` chains lower to eager-load preloads (issue #27).
/// The 3-arg wrapper passes an empty graph → legacy drop-includes.
///
/// Returns whether any node was rewritten so callers can skip a
/// follow-up type pass on an unchanged body.
pub fn rewrite_arel_in_expr_with_assocs(
    expr: &mut Expr,
    schema: &Schema,
    registry: &HashMap<ClassId, ClassInfo>,
    assocs: &[crate::lower::model_associations::AssociationEdge],
) -> bool {
    let no_scopes = crate::det::HashSet::default();
    rewrite_arel_in_expr_with_ruby_values(expr, schema, registry, assocs, None, &no_scopes, SqliteVisitor::default())
}

/// Ruby-family values preserve SQL NULL without changing strict-target emit.
/// `ruby_read_values` is `Some` on those targets only, with the String
/// enum mappings a folded literal is cast through.
/// `scopes` is the app's relation-returning class methods (`scope`
/// declarations plus class methods whose body tail is a query chain) —
/// see `relation_refined_method_names` for why these license the same
/// treatment as a builtin refiner (#558).
/// Callee parameter slots whose bodies refine the received argument as an
/// `ActiveRecord::Relation` (e.g. `def apply(relation, term); relation.where(...); end`),
/// keyed by callee owner + receiver side + method name so two classes sharing a
/// method name (`Filter#apply` refining vs `Other#apply` calling `rows.first(2)`)
/// do not interfere.
#[derive(Default, Debug, Clone)]
pub(crate) struct RelationArgCalleeSlots {
    pub(crate) positional: crate::det::HashSet<(ClassId, crate::dialect::MethodReceiver, Symbol, usize)>,
    pub(crate) keyword: crate::det::HashSet<(ClassId, crate::dialect::MethodReceiver, Symbol, Symbol)>,
    /// Every defined `(owner, side, method_name)` so an ancestor walk stops when
    /// a resolved class overrides a method with a non-refining or counted body.
    pub(crate) defined_methods: crate::det::HashSet<(ClassId, crate::dialect::MethodReceiver, Symbol)>,
    /// Fallback when a call site's receiver owner cannot be resolved statically:
    /// slots refined by at least one class and counted-only on none.
    pub(crate) unambiguous_positional: crate::det::HashSet<(Symbol, usize)>,
    pub(crate) unambiguous_keyword: crate::det::HashSet<(Symbol, Symbol)>,
    /// Class/module -> ordered ancestor + included-module lookup chain (starting with itself).
    pub(crate) ancestors: crate::det::HashMap<ClassId, Vec<ClassId>>,
    /// Controller -> the ivars its own templates chain a relation call on (`@parts.named("b")` in `index.json.jbuilder`).
    view_ivars: crate::det::HashMap<ClassId, RefinedNames>,
    /// CRuby `(Model, class_method)` pairs stubbed or singleton-overridden in
    /// the app or tests (e.g. `Model.stub(:pluck, ...)`). Any Arel chain
    /// rooted at such a call stays on Ruby dispatch so the stub runs.
    pub(crate) stubbed_class_methods: crate::det::HashSet<(ClassId, Symbol)>,
}

impl RelationArgCalleeSlots {
    fn is_empty(&self) -> bool {
        self.positional.is_empty() && self.keyword.is_empty()
    }

    fn resolve_target(
        recv: Option<&Expr>,
        caller_ctx: Option<(&ClassId, crate::dialect::MethodReceiver)>,
    ) -> Option<(ClassId, crate::dialect::MethodReceiver)> {
        use crate::dialect::MethodReceiver;
        match recv {
            None => caller_ctx.map(|(owner, side)| (owner.clone(), side)),
            Some(r) => match &*r.node {
                ExprNode::SelfRef => caller_ctx.map(|(owner, side)| (owner.clone(), side)),
                ExprNode::Const { path } => {
                    let fqn: Vec<&str> = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect();
                    if fqn.is_empty() {
                        None
                    } else {
                        Some((ClassId(Symbol::from(fqn.join("::").as_str())), MethodReceiver::Class))
                    }
                }
                _ => {
                    // 1. Statically typed receiver (`Ty::Class` or `Class | Nil`).
                    if let Some(ty) = &r.ty {
                        match ty {
                            Ty::Class { id, .. } => return Some((id.clone(), MethodReceiver::Instance)),
                            Ty::Union { variants } => {
                                let mut found: Option<&ClassId> = None;
                                let mut ok = true;
                                for m in variants.iter() {
                                    match m {
                                        Ty::Nil => {}
                                        Ty::Class { id, .. } if found.is_none() || found == Some(id) => {
                                            found = Some(id);
                                        }
                                        _ => {
                                            ok = false;
                                            break;
                                        }
                                    }
                                }
                                if ok {
                                    if let Some(id) = found {
                                        return Some((id.clone(), MethodReceiver::Instance));
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    // 2. Direct constructor call (`Filter.new(...).apply(...)`) even when untyped.
                    if let ExprNode::Send { recv: Some(ctor_recv), method, .. } = &*r.node
                        && method.as_str() == "new"
                        && let ExprNode::Const { path } = &*ctor_recv.node
                    {
                        let fqn: Vec<&str> = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect();
                        if !fqn.is_empty() {
                            return Some((ClassId(Symbol::from(fqn.join("::").as_str())), MethodReceiver::Instance));
                        }
                    }
                    None
                }
            },
        }
    }

    fn keeps_positional(
        &self,
        recv: Option<&Expr>,
        method: &Symbol,
        idx: usize,
        caller_ctx: Option<(&ClassId, crate::dialect::MethodReceiver)>,
    ) -> bool {
        if let Some((owner, side)) = Self::resolve_target(recv, caller_ctx) {
            if let Some(chain) = self.ancestors.get(&owner) {
                for anc in chain {
                    if self.positional.contains(&(anc.clone(), side, method.clone(), idx)) {
                        return true;
                    }
                    if self.defined_methods.contains(&(anc.clone(), side, method.clone())) {
                        return false;
                    }
                }
                return false;
            }
            if self.positional.contains(&(owner.clone(), side, method.clone(), idx)) {
                return true;
            }
            if self.defined_methods.contains(&(owner, side, method.clone())) {
                return false;
            }
        }
        self.unambiguous_positional.contains(&(method.clone(), idx))
    }

    fn keeps_keyword(
        &self,
        recv: Option<&Expr>,
        method: &Symbol,
        kw: &Symbol,
        caller_ctx: Option<(&ClassId, crate::dialect::MethodReceiver)>,
    ) -> bool {
        if let Some((owner, side)) = Self::resolve_target(recv, caller_ctx) {
            if let Some(chain) = self.ancestors.get(&owner) {
                for anc in chain {
                    if self.keyword.contains(&(anc.clone(), side, method.clone(), kw.clone())) {
                        return true;
                    }
                    if self.defined_methods.contains(&(anc.clone(), side, method.clone())) {
                        return false;
                    }
                }
                return false;
            }
            if self.keyword.contains(&(owner.clone(), side, method.clone(), kw.clone())) {
                return true;
            }
            if self.defined_methods.contains(&(owner, side, method.clone())) {
                return false;
            }
        }
        self.unambiguous_keyword.contains(&(method.clone(), kw.clone()))
    }
}

/// Collect parameter slots across models, controllers, and library classes
/// that consume a relation argument via relation refiners / finders / scopes.
pub(crate) fn collect_relation_arg_callee_slots(app: &crate::App) -> RelationArgCalleeSlots {
    use crate::dialect::MethodReceiver;

    let mut scopes: crate::det::HashSet<Symbol> = crate::det::HashSet::default();
    for m in &app.models {
        for item in &m.body {
            match item {
                crate::ModelBodyItem::Scope { scope, .. } => {
                    scopes.insert(scope.name.clone());
                }
                crate::ModelBodyItem::Method { method, .. }
                    if method.receiver == MethodReceiver::Class =>
                {
                    scopes.insert(method.name.clone());
                }
                _ => {}
            }
        }
    }

    // Build parent + included-module lookup chains so subclass/concern calls resolve to the definer.
    let mut parents: crate::det::HashMap<ClassId, ClassId> = crate::det::HashMap::default();
    let mut known_classes: crate::det::HashSet<ClassId> = crate::det::HashSet::default();
    for m in &app.models {
        known_classes.insert(m.name.clone());
        if let Some(p) = &m.parent {
            parents.insert(m.name.clone(), p.clone());
        }
    }
    for c in &app.controllers {
        known_classes.insert(c.name.clone());
        if let Some(p) = &c.parent {
            parents.insert(c.name.clone(), p.clone());
        }
    }
    for lc in &app.library_classes {
        known_classes.insert(lc.name.clone());
        if let Some(p) = &lc.parent {
            parents.insert(lc.name.clone(), p.clone());
        }
    }
    let mut included_by: crate::det::HashMap<ClassId, Vec<ClassId>> = crate::det::HashMap::default();
    for (mod_id, includers) in app.includers_of_modules() {
        for inc in includers {
            included_by.entry(inc).or_default().push(mod_id.clone());
        }
    }
    let mut ancestors: crate::det::HashMap<ClassId, Vec<ClassId>> = crate::det::HashMap::default();
    for cls in &known_classes {
        let mut chain = Vec::new();
        let mut cur = Some(cls.clone());
        for _ in 0..32 {
            let Some(c) = cur else { break };
            if !chain.contains(&c) {
                chain.push(c.clone());
            }
            if let Some(mods) = included_by.get(&c) {
                for m in mods {
                    if !chain.contains(m) {
                        chain.push(m.clone());
                    }
                }
            }
            cur = parents.get(&c).cloned();
        }
        ancestors.insert(cls.clone(), chain);
    }

    let mut all_methods: Vec<(ClassId, MethodReceiver, Symbol, Vec<Symbol>, Vec<Symbol>, &Expr)> = Vec::new();
    let mut defined_methods: crate::det::HashSet<(ClassId, MethodReceiver, Symbol)> =
        crate::det::HashSet::default();
    fn push_method_def<'a>(
        owner: &ClassId,
        all: &mut Vec<(ClassId, MethodReceiver, Symbol, Vec<Symbol>, Vec<Symbol>, &'a Expr)>,
        defined: &mut crate::det::HashSet<(ClassId, MethodReceiver, Symbol)>,
        m: &'a crate::dialect::MethodDef,
    ) {
        let mut pos = Vec::new();
        let mut kws = Vec::new();
        for p in &m.params {
            if p.keyword && !p.rest {
                kws.push(p.name.clone());
            } else if !p.keyword && !p.rest && !p.forwarding {
                pos.push(p.name.clone());
            }
        }
        defined.insert((owner.clone(), m.receiver, m.name.clone()));
        if m.receiver == MethodReceiver::Instance && m.name.as_str() == "initialize" {
            defined.insert((owner.clone(), MethodReceiver::Class, Symbol::from("new")));
        }
        all.push((owner.clone(), m.receiver, m.name.clone(), pos, kws, &m.body));
    }
    for m in &app.models {
        for item in &m.body {
            if let crate::ModelBodyItem::Method { method, .. } = item {
                push_method_def(&m.name, &mut all_methods, &mut defined_methods, method);
            }
        }
    }
    for c in &app.controllers {
        for a in c.actions() {
            let mut pos: Vec<Symbol> = a.params.fields.iter().map(|(n, _)| n.clone()).collect();
            pos.extend(a.opt_params.iter().map(|(n, _)| n.clone()));
            let kws: Vec<Symbol> = a.kw_params.iter().map(|(n, _)| n.clone()).collect();
            defined_methods.insert((c.name.clone(), MethodReceiver::Instance, a.name.clone()));
            all_methods.push((c.name.clone(), MethodReceiver::Instance, a.name.clone(), pos, kws, &a.body));
        }
        for m in c.class_methods() {
            push_method_def(&c.name, &mut all_methods, &mut defined_methods, m);
        }
    }
    for lc in &app.library_classes {
        for m in lc.methods() {
            push_method_def(&lc.name, &mut all_methods, &mut defined_methods, m);
        }
    }

    fn collect_counted_terminal_vars(
        expr: &Expr,
        unrenamed_counted: &mut crate::det::HashSet<Symbol>,
        renamed_relation_counted: &mut crate::det::HashSet<Symbol>,
    ) {
        if let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*expr.node {
            if let ExprNode::Var { name, .. } = &*r.node {
                if matches!(method.as_str(), "first" | "last" | "take") && !args.is_empty() {
                    unrenamed_counted.insert(name.clone());
                } else if matches!(method.as_str(), "first_n" | "last_n" | "take_n" | "more_than?") {
                    renamed_relation_counted.insert(name.clone());
                }
            }
        }
        expr.node.for_each_child(&mut |c| {
            collect_counted_terminal_vars(c, unrenamed_counted, renamed_relation_counted)
        });
    }

    fn collect_forwarded_param_uses(
        expr: &Expr,
        caller_ctx: (&ClassId, MethodReceiver),
        slots: &RelationArgCalleeSlots,
        out: &mut crate::det::HashSet<Symbol>,
    ) {
        if let ExprNode::Send { recv, method, args, .. } = &*expr.node {
            for (idx, arg) in args.iter().enumerate() {
                if let ExprNode::Var { name, .. } = &*arg.node {
                    if slots.keeps_positional(recv.as_ref(), method, idx, Some(caller_ctx)) {
                        out.insert(name.clone());
                    }
                } else if let ExprNode::Hash { entries, .. } = &*arg.node {
                    for (k, v) in entries {
                        if let (
                            ExprNode::Lit { value: crate::expr::Literal::Sym { value: kw } },
                            ExprNode::Var { name, .. },
                        ) = (&*k.node, &*v.node)
                        {
                            if slots.keeps_keyword(recv.as_ref(), method, kw, Some(caller_ctx)) {
                                out.insert(name.clone());
                            }
                        }
                    }
                }
            }
        }
        expr.node.for_each_child(&mut |c| collect_forwarded_param_uses(c, caller_ctx, slots, out));
    }

    let mut refined_pos: crate::det::HashSet<(ClassId, MethodReceiver, Symbol, usize)> =
        crate::det::HashSet::default();
    let mut refined_kw: crate::det::HashSet<(ClassId, MethodReceiver, Symbol, Symbol)> =
        crate::det::HashSet::default();
    let mut counted_only_pos: crate::det::HashSet<(ClassId, MethodReceiver, Symbol, usize)> =
        crate::det::HashSet::default();
    let mut counted_only_kw: crate::det::HashSet<(ClassId, MethodReceiver, Symbol, Symbol)> =
        crate::det::HashSet::default();

    // Cache proven aliases per `(method_idx, param)` so both the initial pass and
    // forwarding propagation follow unconditional parameter aliases (`query = rows; query.where(...)`).
    let mut param_aliases: Vec<(Vec<Vec<Symbol>>, Vec<Vec<Symbol>>)> = Vec::with_capacity(all_methods.len());

    let resolver = app.const_resolver.for_sources(&app.sources);
    let finder_classes = crate::analyze::source_finder_classes(app, &resolver);

    // Collect instance variables refined as relations across each class's
    // instance methods (directly like `@scope.distinct` or via a local alias
    // like `rows = @scope; rows = rows.where(...)`) so `initialize` parameter
    // assignments (`@scope = scope`) propagate to `Class.new(...)` call sites.
    fn collect_local_ivar_copies(expr: &Expr, out: &mut Vec<(Symbol, Symbol)>) {
        if let ExprNode::Assign { target: LValue::Var { name: local, .. }, value } = &*expr.node
            && let ExprNode::Ivar { name: ivar } = &*value.node
        {
            out.push((local.clone(), ivar.clone()));
        }
        expr.node.for_each_child(&mut |c| collect_local_ivar_copies(c, out));
    }
    fn collect_ivar_var_writes(expr: &Expr, out: &mut Vec<(Symbol, Symbol)>) {
        if let ExprNode::Assign { target: LValue::Ivar { name: ivar }, value } = &*expr.node
            && let ExprNode::Var { name: var, .. } = &*value.node
        {
            out.push((ivar.clone(), var.clone()));
        }
        expr.node.for_each_child(&mut |c| collect_ivar_var_writes(c, out));
    }
    let mut refined_ivars_by_owner: crate::det::HashMap<ClassId, crate::det::HashSet<Symbol>> =
        crate::det::HashMap::default();
    for (owner, side, _mname, _pos, _kw, body) in &all_methods {
        if *side != MethodReceiver::Instance {
            continue;
        }
        let mut refined = RefinedNames::default();
        collect_relation_refined_names(body, &finder_classes, &scopes, &mut refined);
        let mut copies = Vec::new();
        collect_local_ivar_copies(body, &mut copies);
        let entry = refined_ivars_by_owner.entry(owner.clone()).or_default();
        for name in refined.always.iter().chain(refined.by_scope.keys()) {
            entry.insert(name.clone());
        }
        for (local, ivar) in copies {
            if refined.always.contains(&local) || refined.by_scope.contains_key(&local) {
                entry.insert(ivar);
            }
        }
    }

    for (owner, side, mname, pos_params, kw_params, body) in &all_methods {
        let mut refined = RefinedNames::default();
        collect_relation_refined_names(body, &finder_classes, &scopes, &mut refined);
        let mut counted_vars = crate::det::HashSet::default();
        let mut relation_counted_vars = crate::det::HashSet::default();
        collect_counted_terminal_vars(body, &mut counted_vars, &mut relation_counted_vars);

        let mut init_ivar_refined_vars = crate::det::HashSet::default();
        let is_init = *side == MethodReceiver::Instance && mname.as_str() == "initialize";
        if is_init
            && let Some(owner_ivars) = refined_ivars_by_owner.get(owner)
            && !owner_ivars.is_empty()
        {
            let mut writes = Vec::new();
            collect_ivar_var_writes(body, &mut writes);
            for (ivar, var) in writes {
                if owner_ivars.contains(&ivar) {
                    init_ivar_refined_vars.insert(var);
                }
            }
        }

        let mut pos_alias_lists = Vec::with_capacity(pos_params.len());
        for (pos_idx, pname) in pos_params.iter().enumerate() {
            let aliases = crate::analyze::relation_params::aliases_of(body, pname)
                .unwrap_or_else(|| vec![pname.clone()]);
            let is_ref = aliases.iter().any(|a| {
                refined.always.contains(a)
                    || refined.by_scope.contains_key(a)
                    || relation_counted_vars.contains(a)
                    || init_ivar_refined_vars.contains(a)
            });
            let is_counted = aliases.iter().any(|a| counted_vars.contains(a));
            if is_ref {
                refined_pos.insert((owner.clone(), *side, mname.clone(), pos_idx));
                if is_init {
                    refined_pos.insert((owner.clone(), MethodReceiver::Class, Symbol::from("new"), pos_idx));
                }
            } else if is_counted {
                counted_only_pos.insert((owner.clone(), *side, mname.clone(), pos_idx));
                if is_init {
                    counted_only_pos.insert((owner.clone(), MethodReceiver::Class, Symbol::from("new"), pos_idx));
                }
            }
            pos_alias_lists.push(aliases);
        }
        let mut kw_alias_lists = Vec::with_capacity(kw_params.len());
        for pname in kw_params {
            let aliases = crate::analyze::relation_params::aliases_of(body, pname)
                .unwrap_or_else(|| vec![pname.clone()]);
            let is_ref = aliases.iter().any(|a| {
                refined.always.contains(a)
                    || refined.by_scope.contains_key(a)
                    || relation_counted_vars.contains(a)
                    || init_ivar_refined_vars.contains(a)
            });
            let is_counted = aliases.iter().any(|a| counted_vars.contains(a));
            if is_ref {
                refined_kw.insert((owner.clone(), *side, mname.clone(), pname.clone()));
                if is_init {
                    refined_kw.insert((owner.clone(), MethodReceiver::Class, Symbol::from("new"), pname.clone()));
                }
            } else if is_counted {
                counted_only_kw.insert((owner.clone(), *side, mname.clone(), pname.clone()));
                if is_init {
                    counted_only_kw.insert((owner.clone(), MethodReceiver::Class, Symbol::from("new"), pname.clone()));
                }
            }
            kw_alias_lists.push(aliases);
        }
        param_aliases.push((pos_alias_lists, kw_alias_lists));
    }

    let build_unambiguous = |
        r_pos: &crate::det::HashSet<(ClassId, MethodReceiver, Symbol, usize)>,
        r_kw: &crate::det::HashSet<(ClassId, MethodReceiver, Symbol, Symbol)>,
        c_pos: &crate::det::HashSet<(ClassId, MethodReceiver, Symbol, usize)>,
        c_kw: &crate::det::HashSet<(ClassId, MethodReceiver, Symbol, Symbol)>,
    | {
        let mut u_pos: crate::det::HashSet<(Symbol, usize)> =
            r_pos.iter().map(|(_, _, m, idx)| (m.clone(), *idx)).collect();
        for (_, _, m, idx) in c_pos {
            u_pos.remove(&(m.clone(), *idx));
        }
        let mut u_kw: crate::det::HashSet<(Symbol, Symbol)> =
            r_kw.iter().map(|(_, _, m, kw)| (m.clone(), kw.clone())).collect();
        for (_, _, m, kw) in c_kw {
            u_kw.remove(&(m.clone(), kw.clone()));
        }
        (u_pos, u_kw)
    };

    // Propagate forwarding helpers (`def outer(scope); inner(scope); end`), as far as `relation_params` follows them.
    loop {
        let (u_pos, u_kw) = build_unambiguous(&refined_pos, &refined_kw, &counted_only_pos, &counted_only_kw);
        let snapshot = RelationArgCalleeSlots {
            positional: refined_pos.clone(),
            keyword: refined_kw.clone(),
            defined_methods: defined_methods.clone(),
            unambiguous_positional: u_pos,
            unambiguous_keyword: u_kw,
            ancestors: ancestors.clone(),
            view_ivars: Default::default(),
            stubbed_class_methods: Default::default(),
        };
        let mut grew = false;
        for ((owner, side, mname, pos_params, kw_params, body), (pos_aliases, kw_aliases)) in
            all_methods.iter().zip(param_aliases.iter())
        {
            let mut forwarded = crate::det::HashSet::default();
            collect_forwarded_param_uses(body, (owner, *side), &snapshot, &mut forwarded);
            if forwarded.is_empty() {
                continue;
            }
            let is_init = *side == MethodReceiver::Instance && mname.as_str() == "initialize";
            for (pos_idx, _pname) in pos_params.iter().enumerate() {
                let key = (owner.clone(), *side, mname.clone(), pos_idx);
                if !counted_only_pos.contains(&key)
                    && pos_aliases[pos_idx].iter().any(|a| forwarded.contains(a))
                    && refined_pos.insert(key)
                {
                    if is_init {
                        refined_pos.insert((owner.clone(), MethodReceiver::Class, Symbol::from("new"), pos_idx));
                    }
                    grew = true;
                }
            }
            for (kw_idx, pname) in kw_params.iter().enumerate() {
                let key = (owner.clone(), *side, mname.clone(), pname.clone());
                if !counted_only_kw.contains(&key)
                    && kw_aliases[kw_idx].iter().any(|a| forwarded.contains(a))
                    && refined_kw.insert(key)
                {
                    if is_init {
                        refined_kw.insert((owner.clone(), MethodReceiver::Class, Symbol::from("new"), pname.clone()));
                    }
                    grew = true;
                }
            }
        }
        if !grew {
            break;
        }
    }

    for slot in &counted_only_pos {
        refined_pos.remove(slot);
    }
    for slot in &counted_only_kw {
        refined_kw.remove(slot);
    }
    let (unambiguous_positional, unambiguous_keyword) =
        build_unambiguous(&refined_pos, &refined_kw, &counted_only_pos, &counted_only_kw);

    let mut view_ivars: crate::det::HashMap<ClassId, RefinedNames> = crate::det::HashMap::default();
    for c in &app.controllers {
        let name = c.name.0.as_str();
        let dir = crate::naming::underscore(name.strip_suffix("Controller").unwrap_or(name));
        let mut refined = RefinedNames::default();
        for view in app.views.iter().filter(|v| v.name.as_str().rsplit_once('/').is_some_and(|(d, _)| d == dir)) {
            collect_relation_refined_names(&view.body, &finder_classes, &scopes, &mut refined);
        }
        if !refined.always.is_empty() || !refined.by_scope.is_empty() {
            view_ivars.insert(c.name.clone(), refined);
        }
    }

    let stubbed_class_methods = collect_stubbed_model_class_methods_for_app_with_ancestors(app, &ancestors);

    RelationArgCalleeSlots {
        positional: refined_pos,
        keyword: refined_kw,
        defined_methods,
        unambiguous_positional,
        unambiguous_keyword,
        ancestors,
        view_ivars,
        stubbed_class_methods,
    }
}

pub(crate) fn collect_stubbed_model_class_methods_for_app(
    app: &crate::App,
) -> crate::det::HashSet<(ClassId, Symbol)> {
    if !app.native_object_extend {
        return crate::det::HashSet::default();
    }
    let mut parents: crate::det::HashMap<ClassId, ClassId> = crate::det::HashMap::default();
    for m in &app.models {
        if let Some(p) = &m.parent {
            parents.insert(m.name.clone(), p.clone());
        }
    }
    let mut ancestors: crate::det::HashMap<ClassId, Vec<ClassId>> = crate::det::HashMap::default();
    for m in &app.models {
        let mut chain = vec![m.name.clone()];
        let mut cur = m.parent.as_ref();
        let mut seen = crate::det::HashSet::default();
        seen.insert(m.name.clone());
        while let Some(p) = cur {
            if !seen.insert(p.clone()) {
                break;
            }
            chain.push(p.clone());
            cur = parents.get(p);
        }
        ancestors.insert(m.name.clone(), chain);
    }
    collect_stubbed_model_class_methods_for_app_with_ancestors(app, &ancestors)
}

fn collect_stubbed_model_class_methods_for_app_with_ancestors(
    app: &crate::App,
    ancestors: &crate::det::HashMap<ClassId, Vec<ClassId>>,
) -> crate::det::HashSet<(ClassId, Symbol)> {
    let mut stubbed_class_methods: crate::det::HashSet<(ClassId, Symbol)> =
        crate::det::HashSet::default();
    if !app.native_object_extend {
        return stubbed_class_methods;
    }
    let model_names: crate::det::HashSet<ClassId> =
        app.models.iter().map(|m| m.name.clone()).collect();
    let mut raw_stubbed: crate::det::HashSet<(ClassId, Symbol)> =
        crate::det::HashSet::default();
    for tm in &app.test_modules {
        if let Some(s) = &tm.setup {
            collect_stubbed_model_class_methods(s, &mut raw_stubbed);
        }
        for t in &tm.tests {
            collect_stubbed_model_class_methods(&t.body, &mut raw_stubbed);
        }
        for h in &tm.helpers {
            collect_stubbed_model_class_methods(&h.body, &mut raw_stubbed);
        }
        for ic in &tm.inner_classes {
            for m in ic.methods() {
                collect_stubbed_model_class_methods(&m.body, &mut raw_stubbed);
            }
        }
    }
    for m in &app.models {
        for md in m.methods() {
            collect_stubbed_model_class_methods(&md.body, &mut raw_stubbed);
        }
    }
    for c in &app.controllers {
        for a in c.actions() {
            collect_stubbed_model_class_methods(&a.body, &mut raw_stubbed);
        }
        for md in c.class_methods() {
            collect_stubbed_model_class_methods(&md.body, &mut raw_stubbed);
        }
    }
    for lc in &app.library_classes {
        for md in lc.methods() {
            collect_stubbed_model_class_methods(&md.body, &mut raw_stubbed);
        }
    }
    for (target_cls, method) in raw_stubbed {
        if model_names.contains(&target_cls) {
            stubbed_class_methods.insert((target_cls.clone(), method.clone()));
        }
        for m in &model_names {
            if ancestors
                .get(m)
                .is_some_and(|chain| chain.contains(&target_cls))
            {
                stubbed_class_methods.insert((m.clone(), method.clone()));
            }
        }
    }
    stubbed_class_methods
}

fn const_class_id(e: &Expr) -> Option<ClassId> {
    let ExprNode::Const { path } = &*e.node else {
        return None;
    };
    let fqn: Vec<&str> = path
        .iter()
        .map(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .collect();
    if fqn.is_empty() {
        None
    } else {
        Some(ClassId(Symbol::from(fqn.join("::").as_str())))
    }
}

fn literal_method_name(e: &Expr) -> Option<Symbol> {
    match &*e.node {
        ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => Some(value.clone()),
        ExprNode::Lit { value: crate::expr::Literal::Str { value } } if !value.is_empty() => {
            Some(Symbol::from(value.as_str()))
        }
        _ => None,
    }
}

fn collect_stubbed_model_class_methods(
    e: &Expr,
    out: &mut crate::det::HashSet<(ClassId, Symbol)>,
) {
    if let ExprNode::Send { recv: Some(r), method, args, .. } = &*e.node {
        match method.as_str() {
            "stub" | "define_singleton_method" => {
                if let Some(cid) = const_class_id(r)
                    && let Some(name) = args.first().and_then(literal_method_name)
                {
                    out.insert((cid, name));
                }
            }
            "define_method" => {
                if let ExprNode::Send { recv: Some(inner), method: inner_m, args: inner_args, .. } =
                    &*r.node
                    && inner_m.as_str() == "singleton_class"
                    && inner_args.is_empty()
                    && let Some(cid) = const_class_id(inner)
                    && let Some(name) = args.first().and_then(literal_method_name)
                {
                    out.insert((cid, name));
                }
            }
            _ => {}
        }
    }
    e.node
        .for_each_child(&mut |c| collect_stubbed_model_class_methods(c, out));
}

fn chain_hits_stubbed_class_method(
    expr: &Expr,
    stubbed: &crate::det::HashSet<(ClassId, Symbol)>,
) -> bool {
    if stubbed.is_empty() {
        return false;
    }
    let mut cur = expr;
    while let ExprNode::Send { recv: Some(r), method, .. } = &*cur.node {
        if let Some(cid) = const_class_id(r) {
            return stubbed.contains(&(cid, method.clone()));
        }
        cur = r;
    }
    false
}

pub(crate) fn rewrite_arel_in_expr_with_ruby_values(
    expr: &mut Expr,
    schema: &Schema,
    registry: &HashMap<ClassId, ClassInfo>,
    assocs: &[crate::lower::model_associations::AssociationEdge],
    ruby_read_values: Option<&StringEnums>,
    scopes: &crate::det::HashSet<crate::ident::Symbol>,
    visitor: SqliteVisitor,
) -> bool {
    rewrite_arel_in_expr_with_ruby_values_and_arg_slots(
        expr,
        schema,
        registry,
        assocs,
        ruby_read_values,
        scopes,
        &RelationArgCalleeSlots::default(),
        None,
        visitor,
    )
}

pub(crate) fn rewrite_arel_in_expr_with_ruby_values_and_arg_slots(
    expr: &mut Expr,
    schema: &Schema,
    registry: &HashMap<ClassId, ClassInfo>,
    assocs: &[crate::lower::model_associations::AssociationEdge],
    ruby_read_values: Option<&StringEnums>,
    scopes: &crate::det::HashSet<crate::ident::Symbol>,
    relation_arg_slots: &RelationArgCalleeSlots,
    caller_ctx: Option<(&ClassId, crate::dialect::MethodReceiver)>,
    visitor: SqliteVisitor,
) -> bool {
    // Names (ivars/locals) the body later refines with relation-chain
    // methods (`@moderations.where(...)` after `@moderations =
    // Moderation.all...`). Materializing the assigned chain here would
    // hand those refiners an Array — leave such statements on the
    // runtime Relation path.
    let mut refined = RefinedNames::default();
    collect_relation_refined_names(expr, registry, scopes, &mut refined);
    if let Some(in_views) = caller_ctx.and_then(|(owner, _)| relation_arg_slots.view_ivars.get(owner)) {
        refined.always.extend(in_views.always.iter().cloned());
        for (name, calls) in &in_views.by_scope {
            refined.by_scope.entry(name.clone()).or_default().extend(calls.iter().cloned());
        }
    }
    if ruby_read_values.is_some() {
        collect_batch_walked_names(expr, &mut refined.always);
    }
    HOIST_TEMPORARIES.with(|c| c.set(0));
    visitor::number_reads_after(expr);
    let mut changed = rewrite_arel_inner(
        expr,
        schema,
        registry,
        assocs,
        &refined,
        ruby_read_values,
        scopes,
        relation_arg_slots,
        caller_ctx,
        visitor,
    );
    // Both call sites hand us a METHOD BODY, and a body that is a
    // single statement is not a `Seq` — so the hoist post-pass inside
    // `rewrite_arel_inner`, which walks a Seq's statement list, had no
    // list to walk. A one-line action (`def counts; @counts =
    // Comment.group(:post_id).count; end` — the shape issues #77/#78
    // reproduce with) then kept the whole hydrate Seq in the assign's
    // value position, and the Ruby emitter rendered it as `@counts =
    // stmt = Db.prepare(…)` with the accumulator dangling on the last
    // line: the ivar bound to the statement handle. Same break for any
    // folded chain in that position (`pluck`, `count`, a hydrate) —
    // visible only because a second statement in the body made the
    // body a Seq and hid it. Give the root its own statement list when
    // there is something to hoist into it.
    if !matches!(&*expr.node, ExprNode::Seq { .. }) {
        let mut hoisted = Vec::new();
        let replaced = hoist_value_seqs(expr, &mut hoisted);
        if !hoisted.is_empty() {
            let span = expr.span;
            let placeholder = Expr::new(
                span,
                ExprNode::Lit { value: crate::expr::Literal::Nil },
            );
            hoisted.push(std::mem::replace(expr, placeholder));
            *expr = Expr::new(span, ExprNode::Seq { exprs: hoisted });
            changed = true;
        } else if replaced {
            changed = true;
        }
    }
    changed
}

/// A catalog Builder (any receiver) or a [`crate::catalog::BUILDER_ALIASES`]
/// spelling. Hydrating the receiver of one of these to an Array strands
/// the call. Same set as [`crate::lower::scope_chain::is_relation_chain_method`].
pub(crate) fn is_relation_refiner(method: &str) -> bool {
    crate::catalog::is_relation_builder_name(method)
}

/// A finder terminates a relation but still needs that relation as its
/// receiver. If the whole call cannot lift, hydrating only its receiver
/// would strand `find_by`/`find_by!` on an Array, just as for a refiner.
/// `sole`/`find_sole_by` likewise: unlike `first`, Array answers neither.
/// Rails' per-column dynamic finders (`find_by_id`, `find_by_email!`, …)
/// are the same shape as `find_by` and need the same treatment (#558).
fn requires_relation_receiver(method: &str) -> bool {
    is_relation_refiner(method)
        || matches!(method, "find_by" | "find_by!" | "sole" | "find_sole_by" | "exists?" | "take_n" | "pick")
        // Not a lifted SELECT: Array answers none of the bulk writes, so the hydrated rows would raise NoMethodError.
        || matches!(method, "delete_all" | "update_all" | "destroy_all" | "touch_all")
        || builds_from_conditions(method)
        || is_dynamic_finder(method)
}

/// The finders that build a record of the relation's own conditions, with a block for it or without: Array has none of them.
fn builds_from_conditions(method: &str) -> bool {
    matches!(method, "find_or_create_by" | "find_or_create_by!" | "find_or_initialize_by" | "create_or_find_by" | "create_or_find_by!")
}

/// A calculation over a column (`count(:col)`, `maximum(:id)`, `sum(:votes)`, the column a literal or not): the hydrated
/// rows answer none of them as Rails does (`Array#count(obj)` counts equal elements, `Array#sum` adds the records), so
/// the relation stays.
fn is_column_calculation(method: &str, args: &[Expr]) -> bool {
    matches!(method, "maximum" | "minimum" | "average" | "count" | "count_of" | "sum" | "sum_decimal" | "group_sum" | "group_sum_integer" | "group_count_of") && args.len() == 1
}

/// Not left to the hydrated rows: the runtime Relation casts a time of day, and Spinel's Array has no `pluck`.
fn plucks_clock_column(method: &str, args: &[Expr], schema: &Schema) -> bool {
    let clock = |name| {
        let columns = || schema.tables.values().flat_map(|t| &t.columns);
        columns().any(|c| c.name == name && c.col_type == crate::schema::ColumnType::Clock)
    };
    method == "pluck" && args.iter().filter_map(build::column_name_arg).any(clock)
}

/// The query a batch walk reads, which is not left to hydrated rows: an Array answers none of these, nor walks by
/// primary key as Rails does.
/// Not without a block, but for a bulk write on `in_batches`: the runtime makes no Enumerator of the batches.
fn batch_walked(expr: &Expr) -> Option<&Expr> {
    let ExprNode::Send { recv: Some(recv), method, block, .. } = &*expr.node else { return None };
    match method.as_str() {
        "find_each" | "find_in_batches" | "in_batches" => block.as_ref().map(|_| recv),
        "update_all" | "delete_all" | "destroy_all" | "touch_all" => match &*recv.node {
            ExprNode::Send { recv: Some(query), method, block: None, .. } if method.as_str() == "in_batches" => Some(query),
            _ => None,
        },
        _ => None,
    }
}

/// `find(id)` / `find(ids)`, the primary-key finder, is a finder in the
/// same sense: when `Model.includes(:x).find(id)` cannot lift, hydrating
/// only the receiver leaves `Array#find(ifnone)`, which ignores the id
/// and answers an Enumerator. Block-form `find { … }` is Enumerable and
/// stays out; callers check `block` themselves.
fn is_id_finder(method: &str, args: &[Expr]) -> bool {
    method == "find" && !args.is_empty()
}

/// `find_by_<attr>` / `find_by_<attr>!` — Rails synthesizes one of these
/// per column. `find_by_` alone (no attribute) isn't a real finder.
fn is_dynamic_finder(method: &str) -> bool {
    dynamic_finder_attr(method).is_some()
}

/// Parse `find_by_<attr>` / `find_by_<attr>!` into the attribute name and
/// whether it's the bang (raising) form. Shared by the predicate above and
/// the normalization below so the two can't drift on what counts as one.
fn dynamic_finder_attr(method: &str) -> Option<(&str, bool)> {
    let (base, bang) = match method.strip_suffix('!') {
        Some(base) => (base, true),
        None => (method, false),
    };
    let attr = base.strip_prefix("find_by_")?;
    if attr.is_empty() {
        None
    } else {
        Some((attr, bang))
    }
}

/// A per-column dynamic finder that reaches here is about to run
/// against the runtime `ActiveRecord::Relation` (its chain above
/// declined to lift to Arel SQL — typically after a prior `.includes`
/// or similar). That runtime class has a fixed, statically typed
/// method surface (invariant: every `runtime/ruby/` body is fully
/// typed and resolvable, with no dynamic catch-all dispatch), so it
/// cannot carry one method per column the way Rails' own dynamic
/// finders do.
/// Normalize to the spelling it DOES implement — `find_by(attr:
/// value)` / `find_by!(attr: value)` — the same transform `find_by`
/// itself needs none of, since it's already spelled that way (#558).
///
/// Column-validated against the receiver's own model's actual SCHEMA
/// TABLE (`ClassInfo::has_schema_column` — the same check the
/// type-checker's `BodyTyper::dynamic_finder_ty` makes), not the
/// broader `instance_methods` map, which also carries synthesized
/// readers that are not real columns (`has_secure_password` seeds a
/// `password_reset_token` reader alongside the class-side
/// `find_by_password_reset_token`/`find_by_password_reset_token!`
/// finders it actually dispatches to; an `instance_methods`-only check
/// would rename that call into a bogus `find_by(password_reset_token:
/// …)` querying a column that doesn't exist). A name that isn't a real
/// column is left exactly as written, so it keeps dispatching to
/// whatever method actually owns it. A nominal model type describes
/// instances too: only a proven class object or a typed relation can
/// license this rewrite. At ingest, the caller supplies class-side
/// context and resolves constant receivers before calling this rule.
pub(crate) fn normalize_dynamic_finder_send(
    expr: &mut Expr,
    registry: &HashMap<ClassId, ClassInfo>,
    self_class: Option<&ClassId>,
    before_scope_threading: bool,
) -> bool {
    if expr.decisions & crate::expr::FINDER_DISPATCH_FALLBACK != 0
        || dynamic_finder_delegate_refusal(expr, registry).is_some() { return false; }
    if normalize_polymorphic_finder(expr, registry, self_class, before_scope_threading) {
        return true;
    }
    let ExprNode::Send { recv, method, args, block, .. } = &mut *expr.node
    else {
        return false;
    };
    let reflected = matches!(method.as_str(), "send" | "public_send" | "__send__");
    let name = if reflected {
        let Some(Expr { node, .. }) = args.first() else { return false };
        match &**node {
            ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => value.clone(),
            ExprNode::Lit { value: crate::expr::Literal::Str { value } } => Symbol::from(value.as_str()),
            _ => return false,
        }
    } else {
        method.clone()
    };
    if !matches!(name.as_str(), "find_by" | "find_by!") && dynamic_finder_attr(name.as_str()).is_none() { return false; }
    let owner = match recv.as_ref().map(|r| &*r.node) {
        None => self_class.cloned(),
        Some(ExprNode::SelfRef) if self_class.is_some() => self_class.cloned(),
        Some(ExprNode::Const { .. }) if before_scope_threading && self_class.is_some() => recv.as_ref().and_then(|r| match r.ty.as_ref() {
            Some(Ty::Class { id, .. }) => Some(id.clone()),
            _ => build::const_to_class_id(r, registry),
        }),
        _ => recv.as_ref().and_then(|r| match r.ty.as_ref() {
            Some(Ty::Relation { of }) => Some(of.clone()),
            Some(Ty::Class { id, args }) if id.0.as_str() == "Class" && args.len() == 1 => {
                match &args[0] { Ty::Class { id, .. } => Some(id.clone()), _ => None }
            }
            // Nominal Class types also describe model instances. The
            // analyzer's value proof survives copies without licensing
            // record locals or arbitrary model-returning calls.
            Some(Ty::Class { id, .. }) if r.decisions & crate::expr::CLASS_OBJECT_VALUE != 0 => Some(id.clone()),
            _ => None,
        }),
    };
    let Some(owner) = owner else { return false };
    if ClassInfo::class_method_ownership_unknown(registry, &owner, &name) {
        // A later registry built from lowered models must not rediscover a
        // framework finder after the original hook provenance has gone.
        expr.decisions |= crate::expr::FINDER_DISPATCH_FALLBACK;
        if dynamic_finder_attr(name.as_str()).is_some()
            && !ClassInfo::class_method_implementation_exists(registry, &owner, &name)
            && !ClassInfo::class_method_implementation_exists(registry, &owner, &Symbol::from("method_missing"))
            && !(reflected && ClassInfo::class_method_implementation_exists(registry, &owner, method))
        {
            expr.decisions |= crate::expr::FINDER_IMPLEMENTATION_UNKNOWN;
        }
        return false;
    }
    if block.is_some() { return false; }
    let Some((attr, bang)) = dynamic_finder_attr(name.as_str()) else { return false };
    let [value] = (if reflected { &args[1..] } else { &args[..] }) else { return false };
    if matches!(&*value.node, ExprNode::Splat { .. } | ExprNode::KeywordSplat { .. }) { return false; }
    if !ClassInfo::active_record_class(registry, &owner)
        || ClassInfo::schema_column_owner(registry, &owner, &Symbol::from(attr)).is_none()
        || ClassInfo::source_class_method(registry, &owner, &name)
        || ClassInfo::class_method_ownership_unknown(registry, &owner, &name)
        || ClassInfo::source_class_method(registry, &owner, &Symbol::from("method_missing"))
        || (reflected && ClassInfo::source_class_method(registry, &owner, method))
    {
        return false;
    }
    // A source delegate runs on the class, rather than the relation's
    // builtin find_by. Keep its dynamic spelling until scope threading
    // has finished, so it cannot be mistaken for a relation terminal.
    if before_scope_threading
        && (if bang { &["find_by!", "find_by"][..] } else { &["find_by"][..] }).iter().any(|name|
            ClassInfo::source_class_method(registry, &owner, &Symbol::from(*name)))
    {
        // Make implicit class self available to the later, typed pass,
        // including a reflected send whose delegate is source-owned.
        if recv.is_none() {
            *recv = Some(Expr::new(expr.span, ExprNode::SelfRef));
            return true;
        }
        return false;
    }
    let span = value.span;
    let key = Expr::new(
        span,
        ExprNode::Lit { value: crate::expr::Literal::Sym { value: Symbol::from(attr) } },
    );
    let hash = Expr::new(
        span,
        // ActiveRecord::DynamicMatchers passes an explicit positional hash.
        ExprNode::Hash { entries: vec![(key, value.clone())], kwargs: false },
    );
    *method = Symbol::from(if bang { "find_by!" } else { "find_by" });
    *args = vec![hash];
    if recv.is_none() {
        *recv = Some(Expr::new(expr.span, ExprNode::SelfRef));
    }
    true
}

/// A relation's builtin find_by is not an application's class delegate.
/// Until that delegate's scope can be threaded, retain the source call
/// and refuse emission rather than silently bypass its return and work.
pub(crate) fn dynamic_finder_delegate_refusal(
    expr: &Expr, registry: &HashMap<ClassId, ClassInfo>,
) -> Option<crate::diagnostic::Diagnostic> {
    if expr.decisions & crate::expr::FINDER_IMPLEMENTATION_UNKNOWN != 0 {
        return Some(crate::diagnostic::Diagnostic::unsupported(expr.span, None,
            "dynamic finder without established implementation".to_owned(),
            "class-side hook ownership is unknown and no emitted finder, missing handler or reflection wrapper is established".to_owned()));
    }
    let ExprNode::Send { recv: Some(receiver), method, args, block, .. } = &*expr.node else { return None };
    let Some(Ty::Relation { of }) = receiver.ty.as_ref() else { return None };
    let reflected = matches!(method.as_str(), "send" | "public_send" | "__send__");
    let name = if reflected {
        match args.first().map(|e| &*e.node) {
            Some(ExprNode::Lit { value: crate::expr::Literal::Sym { value } }) => value.clone(),
            Some(ExprNode::Lit { value: crate::expr::Literal::Str { value } }) => Symbol::from(value.as_str()),
            _ => return None,
        }
    } else { method.clone() };
    let (attr, bang) = dynamic_finder_attr(name.as_str())?;
    if ClassInfo::class_method_ownership_unknown(registry, of, &name) {
        return Some(crate::diagnostic::Diagnostic::unsupported(expr.span, None,
            "relation finder with unknown class-side hook".to_owned(),
            "retained hooks may own the model finder; the relation builtin cannot replace unknown dispatch".to_owned()));
    }
    if ClassInfo::source_class_method_owner(registry, of, &name)
        .is_some_and(|(_, side)| side == crate::dialect::MethodReceiver::Instance)
    {
        return Some(crate::diagnostic::Diagnostic::unsupported(expr.span, None,
            "relation dynamic finder with source delegate".to_owned(),
            "the model's extension owns this finder; relation delegation is not established".to_owned()));
    }
    if block.is_some() { return None; }
    if args.len() != if reflected { 2 } else { 1 }
        || ClassInfo::schema_column_owner(registry, of, &Symbol::from(attr)).is_none()
        || ClassInfo::source_class_method(registry, of, &name)
        || ClassInfo::source_class_method(registry, of, &Symbol::from("method_missing"))
        || !(if bang { &["find_by!", "find_by"][..] } else { &["find_by"][..] }).iter()
            .any(|name| ClassInfo::source_class_method(registry, of, &Symbol::from(*name))) { return None; }
    Some(crate::diagnostic::Diagnostic::unsupported(expr.span, None,
        "relation dynamic finder with source delegate".to_owned(),
        "the application's class finder delegate requires relation scope threading; the relation builtin cannot replace it".to_owned()))
}

/// A class-valued local can hold either arm, and inherited helpers run
/// with the subclass as self. Keep source dispatch on those arms rather
/// than replacing their finder with the framework delegate.
fn normalize_polymorphic_finder(
    expr: &mut Expr,
    registry: &HashMap<ClassId, ClassInfo>,
    self_class: Option<&ClassId>,
    before_scope_threading: bool,
) -> bool {
    let ExprNode::Send { recv, method, args, block: None, .. } = &*expr.node else { return false };
    let reflected = matches!(method.as_str(), "send" | "public_send" | "__send__");
    let name = if reflected {
        match args.first().map(|e| &*e.node) {
            Some(ExprNode::Lit { value: crate::expr::Literal::Sym { value } }) => value.clone(),
            Some(ExprNode::Lit { value: crate::expr::Literal::Str { value } }) => Symbol::from(value.as_str()),
            _ => return false,
        }
    } else { method.clone() };
    let (attr, bang) = if let Some((attr, bang)) = dynamic_finder_attr(name.as_str()) {
        (Some(attr), bang)
    } else if matches!(name.as_str(), "find_by" | "find_by!")
        && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
    { (None, name.as_str().ends_with('!')) } else { return false };
    let values = if reflected { &args[1..] } else { &args[..] };
    if values.len() != 1 || matches!(&*values[0].node, ExprNode::Splat { .. } | ExprNode::KeywordSplat { .. }) { return false; }
    let receiver = match recv {
        None if self_class.is_some() => Expr::new(expr.span, ExprNode::SelfRef),
        Some(r) if matches!(&*r.node, ExprNode::SelfRef | ExprNode::Var { .. })
            && (self_class.is_some() && matches!(&*r.node, ExprNode::SelfRef)
                || r.decisions & crate::expr::CLASS_OBJECT_VALUE != 0) => r.clone(),
        _ => return false,
    };
    let mut union = Vec::new();
    if let Some(Ty::Union { variants }) = receiver.ty.as_ref() {
        for ty in variants.iter() {
            let Ty::Class { id, .. } = ty else { return false };
            if !ClassInfo::active_record_class(registry, id)
                || attr.is_some_and(|attr| ClassInfo::schema_column_owner(registry, id, &Symbol::from(attr)).is_none()) { return false; }
            union.push(id.clone());
        }
    }
    let owner = self_class.cloned().or_else(|| match receiver.ty.as_ref() {
        Some(Ty::Class { id, .. }) => Some(id.clone()), _ => None,
    });
    let mut arms = union.clone();
    if arms.is_empty() {
        let Some(owner) = owner else { return false };
        if !ClassInfo::active_record_class(registry, &owner)
            || attr.is_some_and(|attr| ClassInfo::schema_column_owner(registry, &owner, &Symbol::from(attr)).is_none()) { return false; }
        if ClassInfo::source_class_method(registry, &owner, &name)
            || ClassInfo::class_method_ownership_unknown(registry, &owner, &name)
            || ClassInfo::source_class_method(registry, &owner, &Symbol::from("method_missing"))
            || reflected && ClassInfo::source_class_method(registry, &owner, method)
            || before_scope_threading && (if bang { &["find_by!", "find_by"][..] } else { &["find_by"][..] }).iter()
                .any(|name| ClassInfo::source_class_method(registry, &owner, &Symbol::from(*name)))
        { return false; }
        for id in registry.keys() {
            if *id == owner { continue; }
            let mut current = registry.get(id).and_then(|c| c.parent.as_ref());
            let mut seen = crate::det::HashSet::default();
            while let Some(parent) = current {
                if !seen.insert(parent) { break; }
                if *parent == owner {
                    if ClassInfo::source_class_method(registry, id, &name)
                        || ClassInfo::source_class_method(registry, id, &Symbol::from("method_missing"))
                        || reflected && ClassInfo::source_class_method(registry, id, method)
                        || (if bang { &["find_by!", "find_by"][..] } else { &["find_by"][..] }).iter()
                            .any(|name| ClassInfo::source_class_method(registry, id, &Symbol::from(*name)))
                    { arms.push(id.clone()); }
                    break;
                }
                current = registry.get(parent).and_then(|c| c.parent.as_ref());
            }
        }
    }
    if arms.is_empty() { return false; }
    arms.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
    arms.dedup();
    if arms.iter().any(|id| ClassInfo::source_class_method(registry, id, &Symbol::from("=="))) {
        // The generated guards require identity comparison. An application
        // class equality method can select a different finder arm.
        crate::expr::ExprCold::set_diagnostic(&mut expr.cold, Some(crate::diagnostic::DiagnosticKind::Unsupported {
            target: None, construct: Symbol::from("polymorphic finder with class equality override"),
            detail: "source class equality cannot prove the identity guards needed for finder dispatch".to_owned(),
        }));
        expr.decisions |= crate::expr::FINDER_DISPATCH_FALLBACK;
        return true;
    }
    let mut fallback = expr.clone();
    // A generated fallback's receiver is the same class value, but the
    // ordinary normalizer must not rediscover these polymorphic arms.
    if let ExprNode::Send { recv, .. } = &mut *fallback.node {
        let mut r = receiver.clone();
        r.decisions &= !crate::expr::CLASS_OBJECT_VALUE;
        *recv = Some(r);
    }
    // Normalize the framework arm using the lexical owner's proof.
    if union.is_empty() {
        let Some(owner) = self_class.cloned().or_else(|| match receiver.ty.as_ref() {
            Some(Ty::Class { id, .. }) => Some(id.clone()), _ => None,
        }) else { return false };
        let mut constant = Expr::new(expr.span, ExprNode::Const { path: owner.const_path() });
        constant.ty = Some(Ty::Class { id: owner, args: vec![].into() });
        constant.decisions |= crate::expr::CLASS_OBJECT_VALUE | crate::expr::RESOLVED_CLASS_REF | crate::expr::GENERATED_CONST_REF;
        if let ExprNode::Send { recv, .. } = &mut *fallback.node { *recv = Some(constant); }
        normalize_dynamic_finder_send(&mut fallback, registry, None, before_scope_threading);
        if let ExprNode::Send { recv, .. } = &mut *fallback.node { *recv = Some(receiver.clone()); }
        fallback.decisions |= crate::expr::FINDER_DISPATCH_FALLBACK;
    }
    for (i, id) in arms.iter().enumerate().rev() {
        let mut constant = Expr::new(expr.span, ExprNode::Const { path: id.const_path() });
        constant.ty = Some(Ty::Class { id: id.clone(), args: vec![].into() });
        constant.decisions |= crate::expr::CLASS_OBJECT_VALUE | crate::expr::RESOLVED_CLASS_REF | crate::expr::GENERATED_CONST_REF;
        let mut call = expr.clone();
        if let ExprNode::Send { recv, .. } = &mut *call.node { *recv = Some(constant.clone()); }
        normalize_dynamic_finder_send(&mut call, registry, None, false);
        if union.is_empty() && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) {
            // Implicit and explicit self can call private methods. An
            // explicit subclass constant cannot; invoke the original
            // dispatch through an unowned builtin reflection entry.
            if let Some(alias) = ["__send__", "send"].into_iter().find(|alias|
                !ClassInfo::source_class_method(registry, id, &Symbol::from(*alias)))
            {
                if let ExprNode::Send { method, args, .. } = &mut *call.node {
                    args.insert(0, Expr::new(expr.span, ExprNode::Lit {
                        value: crate::expr::Literal::Sym { value: method.clone() },
                    }));
                    *method = Symbol::from(alias);
                }
            } else {
                crate::expr::ExprCold::set_diagnostic(&mut call.cold, Some(crate::diagnostic::DiagnosticKind::Unsupported {
                    target: None, construct: Symbol::from("polymorphic finder"),
                    detail: "source send and __send__ overrides prevent preserving implicit finder visibility".to_owned(),
                }));
            }
        }
        if !union.is_empty() && i + 1 == arms.len() { fallback = call; continue; }
        let cond = Expr::new(expr.span, ExprNode::Send {
            recv: Some(receiver.clone()), method: Symbol::from("=="), args: vec![constant],
            block: None, parenthesized: true,
        });
        fallback = Expr::new(expr.span, ExprNode::If { cond, then_branch: call, else_branch: fallback });
    }
    fallback.ty = expr.ty.clone();
    *expr = fallback;
    true
}

/// Walk a chain receiver down to its root and resolve the model it
/// names — the same "the innermost recv is eventually a registered
/// Const" assumption `try_chain_recv` makes when lifting a chain to
/// Arel. Falls back to the stamped type (when present) for a root this
/// syntactic walk doesn't reach, such as an association read.
fn chain_root_class<'e>(
    mut expr: &'e Expr,
    registry: &HashMap<ClassId, ClassInfo>,
) -> Option<ClassId> {
    loop {
        if let Some(id) = build::const_to_class_id(expr, registry) {
            return Some(id);
        }
        match expr.node.as_ref() {
            ExprNode::Send { recv: Some(r), .. } => expr = r,
            _ => break,
        }
    }
    match expr.ty.as_ref() {
        Some(Ty::Relation { of }) | Some(Ty::Class { id: of, .. }) => Some(of.clone()),
        _ => None,
    }
}

/// As `requires_relation_receiver`, plus the app's own relation-returning
/// class methods (`scope :named, …`, or a class method whose body tail is
/// a query chain). An app scope chained after a class-chain receiver
/// (`Part.includes(:widget).named("b")`) licenses keeping that receiver a
/// Relation exactly as a builtin refiner does — it's the spelling an app
/// actually uses (#558).
fn requires_relation_receiver_or_scope(
    method: &crate::ident::Symbol,
    scopes: &crate::det::HashSet<crate::ident::Symbol>,
) -> bool {
    requires_relation_receiver(method.as_str()) || scopes.contains(method)
}

/// Method names whose RESULT this class then refines with a relation
/// method — `users_scope.active`, where `users_scope` is a method on
/// the same class.
///
/// The sibling guard below asks the same question about a NAME inside
/// one body; this asks it across a CLASS, because a method's return
/// value is consumed by its callers and the arel pass sees one body at
/// a time. Materializing a chain is a decision only the CONSUMER can
/// license: campfire's `users_scope` answers `User.all` from one
/// branch, the pass lifted it to a `from_stmt` hydrate loop (an
/// Array), and the caller's `.active` then had no relation left to
/// chain — "undefined method 'active' for an instance of Array", from a
/// method whose source says `User.all`.
///
/// Receiver shapes: a bare self-call (`users_scope.active`) and the
/// explicit `self.users_scope.active` the controller lowering writes.
/// `scopes` names the app's own relation-returning class methods —
/// `User.active`, `User.ordered` — which refine a relation exactly as
/// `where` does and are the spelling an app actually uses. Reading them
/// off the analyzer's registry rather than a second list keeps the two
/// from drifting, and it is what makes this guard fire at all:
/// campfire's caller is `users_scope.active`, and `active` is a scope.
pub fn relation_refined_method_names(
    body: &Expr,
    scopes: &crate::det::HashSet<crate::ident::Symbol>,
    out: &mut crate::det::HashSet<crate::ident::Symbol>,
) {
    if let ExprNode::Send { recv: Some(r), method, .. } = body.node.as_ref() {
        if requires_relation_receiver_or_scope(method, scopes) {
            if let Some(name) = self_call_name(r) {
                out.insert(name);
            }
        }
    }
    body.node
        .for_each_child(&mut |c| relation_refined_method_names(c, scopes, out));
}

/// The method name of a no-argument call on the implicit or explicit
/// self — the two spellings a controller helper is reached by.
fn self_call_name(e: &Expr) -> Option<crate::ident::Symbol> {
    let ExprNode::Send { recv, method, args, block: None, .. } = e.node.as_ref() else {
        return None;
    };
    if !args.is_empty() {
        return None;
    }
    match recv {
        None => Some(method.clone()),
        Some(r) if matches!(r.node.as_ref(), ExprNode::SelfRef) => Some(method.clone()),
        _ => None,
    }
}

fn collect_relation_refined_names(
    expr: &Expr,
    registry: &HashMap<ClassId, ClassInfo>,
    scopes: &crate::det::HashSet<crate::ident::Symbol>,
    out: &mut RefinedNames,
) {
    if let ExprNode::Send { recv: Some(r), method, args, block, .. } = expr.node.as_ref() {
        if let ExprNode::Ivar { name } | ExprNode::Var { name, .. } = r.node.as_ref() {
            if requires_relation_receiver(method.as_str())
                || (block.is_none() && is_id_finder(method.as_str(), args))
                || (block.is_none() && is_column_calculation(method.as_str(), args))
            {
                out.always.insert(name.clone());
            } else if scopes.contains(method) {
                out.by_scope.entry(name.clone()).or_default().push(method.clone());
            }
        }
    }
    // `Song.from(inner, :shown)` writes `inner`'s SQL into its own.
    if let Some(ExprNode::Ivar { name } | ExprNode::Var { name, .. }) = typed_from_source(expr, registry).map(|source| source.node.as_ref()) {
        out.always.insert(name.clone());
    }
    expr.node
        .for_each_child(&mut |c| collect_relation_refined_names(c, registry, scopes, out));
}

fn collect_batch_walked_names(expr: &Expr, out: &mut crate::det::HashSet<crate::ident::Symbol>) {
    fn name_of(e: &Expr) -> Option<&crate::ident::Symbol> {
        match &*e.node {
            ExprNode::Ivar { name } | ExprNode::Var { name, .. } => Some(name),
            _ => None,
        }
    }
    fn walk<'e>(e: &'e Expr, walked: &mut Vec<crate::ident::Symbol>, copies: &mut Vec<(&'e crate::ident::Symbol, &'e crate::ident::Symbol)>) {
        match &*e.node {
            ExprNode::Send { .. } => walked.extend(batch_walked(e).and_then(name_of).cloned()),
            ExprNode::Assign { target: crate::expr::LValue::Var { name, .. } | crate::expr::LValue::Ivar { name }, value } => {
                copies.extend(name_of(value).map(|from| (name, from)));
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| walk(c, walked, copies));
    }
    let (mut walked, mut copies) = (Vec::new(), Vec::new());
    walk(expr, &mut walked, &mut copies);
    // Not the walked name alone: `kept = entries` leaves the query under `entries`.
    while let Some(name) = walked.pop() {
        // Not after the copies: `entries = entries` would walk its own name again.
        out.insert(name.clone());
        walked.extend(copies.iter().filter(|(to, from)| **to == name && !out.contains(*from)).map(|(_, from)| (*from).clone()));
    }
}

/// What a relation's `from` reads from: a relation, or an SQL String. A
/// `from` the app writes itself is no query, whatever it answers.
/// `on_self` says so of one called on self.
pub(crate) fn from_source<'a>(
    expr: &'a Expr,
    registry: &HashMap<ClassId, ClassInfo>,
    on_self: impl FnOnce(&Symbol) -> bool,
) -> Option<&'a Expr> {
    let ExprNode::Send { recv, method, args, block: None, .. } = expr.node.as_ref() else { return None };
    if method.as_str() != "from" || !expr.ty.as_ref().is_some_and(returns_relation) {
        return None;
    }
    let queries = match recv.as_ref().map(|r| (r.node.as_ref(), r.ty.as_ref().map(Ty::peel_nilable), r)) {
        None | Some((ExprNode::SelfRef, ..)) => on_self(method),
        Some((node, Some(Ty::Class { id, .. }), r)) => {
            (matches!(node, ExprNode::Const { .. }) || r.decisions & crate::expr::CLASS_OBJECT_VALUE != 0)
                && queried_by(registry, id, method)
        }
        Some(_) => true,
    };
    args.first().filter(|_| queries)
}

/// Whether a class method of the name is the query of a model, not one the app writes.
pub(crate) fn queried_by(registry: &HashMap<ClassId, ClassInfo>, id: &ClassId, method: &Symbol) -> bool {
    ClassInfo::active_record_class(registry, id)
        && !ClassInfo::source_class_method(registry, id, method)
        && !registry.get(id).is_some_and(|c| c.source_class_methods.contains(method))
}

/// [`from_source`] where the class self stands for is not known: a query
/// where no `from` of the app's own answers such a relation.
fn typed_from_source<'a>(expr: &'a Expr, registry: &HashMap<ClassId, ClassInfo>) -> Option<&'a Expr> {
    from_source(expr, registry, |method| {
        let answers = |ty: &Ty| relation_ty(ty) == expr.ty.as_ref().and_then(relation_ty);
        !registry.values().any(|c| {
            c.source_class_methods.contains(method) && c.class_methods.get(method).is_some_and(answers)
                || c.source_instance_methods.contains(method) && c.instance_methods.get(method).is_some_and(answers)
        })
    })
}

/// The ivars/locals a body later refines with a relation method, so
/// their assignments must stay on the runtime Relation path.
///
/// A builtin refiner or finder (`where`, `find_by`, `find(id)`) refines
/// whatever the name holds. An app scope does not: `scopes` holds every
/// model's scope NAMES, so `@widget.gadget` (a belongs_to reader) next
/// to some other model's `scope :gadget` marked `@widget` refined and
/// left `@widget = Widget.all.find { … }` on the runtime Relation, whose
/// `find` takes an id (#569). A scope call refines one ASSIGNMENT, the
/// one whose chain is rooted at a model declaring that scope; an
/// assignment whose root is not a known model keeps the name-only
/// reading.
#[derive(Default, Debug, Clone)]
struct RefinedNames {
    always: crate::det::HashSet<Symbol>,
    by_scope: HashMap<Symbol, Vec<Symbol>>,
}

impl RefinedNames {
    fn keeps_relation(&self, name: &Symbol, value: &Expr, registry: &HashMap<ClassId, ClassInfo>) -> bool {
        if self.always.contains(name) {
            return true;
        }
        let Some(scope_calls) = self.by_scope.get(name) else { return false };
        match chain_root_class(value, registry) {
            None => true,
            Some(model) => scope_calls.iter().any(|m| model_declares_scope(registry, &model, m)),
        }
    }
}

/// Whether `model` or one of its ancestors declares `method` as a
/// relation-returning class method.
fn model_declares_scope(registry: &HashMap<ClassId, ClassInfo>, model: &ClassId, method: &Symbol) -> bool {
    let mut current = Some(model.clone());
    for _ in 0..32 {
        let Some(ci) = current.and_then(|id| registry.get(&id)) else { return false };
        if ci.class_methods.get(method).is_some_and(returns_relation) {
            return true;
        }
        current = ci.parent.clone();
    }
    false
}

/// A relation-returning class method's type: a `Relation`, or a method
/// answering one.
pub(crate) fn returns_relation(ty: &Ty) -> bool {
    relation_ty(ty).is_some()
}

fn relation_ty(ty: &Ty) -> Option<&Ty> {
    match ty {
        Ty::Relation { .. } => Some(ty),
        Ty::Fn(fn_ty) => relation_ty(&fn_ty.ret),
        _ => None,
    }
}

fn rewrite_arel_inner(
    expr: &mut Expr,
    schema: &Schema,
    registry: &HashMap<ClassId, ClassInfo>,
    assocs: &[crate::lower::model_associations::AssociationEdge],
    refined: &RefinedNames,
    ruby_read_values: Option<&StringEnums>,
    scopes: &crate::det::HashSet<crate::ident::Symbol>,
    relation_arg_slots: &RelationArgCalleeSlots,
    caller_ctx: Option<(&ClassId, crate::dialect::MethodReceiver)>,
    visitor: SqliteVisitor,
) -> bool {
    if let ExprNode::Assign { target, value } = expr.node.as_ref() {
        let name = match target {
            crate::expr::LValue::Ivar { name } => Some(name),
            crate::expr::LValue::Var { name, .. } => Some(name),
            _ => None,
        };
        if name.is_some_and(|n| refined.keeps_relation(n, value, registry)) {
            return false;
        }
    }
    // Literal reflection must use the same normalization as direct
    // sends. Leave the normalized call on the runtime path: its
    // delegate may be application-defined.
    let normalized = normalize_dynamic_finder_send(expr, registry, None, false);
    if !normalized
        && expr.decisions & crate::expr::FINDER_DISPATCH_FALLBACK == 0
        && !chain_hits_stubbed_class_method(expr, &relation_arg_slots.stubbed_class_methods)
        && let ExprNode::Send { .. } = expr.node.as_ref()
    {
        if let Some((mut op, owner)) =
            try_specialize(expr, schema, registry, assocs)
        {
            if let Some(enums) = ruby_read_values {
                ruby_values::normalize(&mut op, schema, enums.of(&owner));
            }
            let mut replacement = visitor.visit_with_registry(&op, schema, &owner, registry);
            // The expansion replaces the recognized chain wholesale;
            // its provenance is the chain call site. Subtrees the
            // builder lifted out of the chain (predicate values, …)
            // keep their own, tighter spans.
            replacement.inherit_span(expr.span);
            *expr = replacement;
            return true;
        }
    }
    // Inline sibling of the refined-names guard above: this Send is a
    // relation consumer whose chain did NOT lift (a lifted chain was
    // replaced wholesale and returned before reaching here — string
    // `order("tag asc")`, a chained `.where`, `references(...)`, …).
    // Recursing into its receiver would materialize the liftable base
    // underneath (`Category.all`, the has_many FK query) and strand the
    // consumer on a hydrated Array — `results.order("tag asc")` or
    // `results.find_by(id: value)`,
    // NoMethodError on every lane and a hard compile stop under AOT.
    // Leave the whole chain to the runtime Relation (the scope-chain
    // normalizer re-roots surviving `Const`-headed chains onto
    // `ActiveRecord::Relation.new(Model)` at emit). Spine Sends' args
    // and blocks are ordinary value positions and still rewrite. A
    // refiner WITH a block (`.select { … }`) is an Enumerable call on
    // materialized rows, not a chain link — the claim stays.
    let unlifted_relation_consumer = matches!(
        expr.node.as_ref(),
        ExprNode::Send { recv: Some(_), block, method, args, .. }
            if block.is_none()
                && (requires_relation_receiver_or_scope(method, scopes)
                    || is_id_finder(method.as_str(), args)
                    || is_column_calculation(method.as_str(), args)
                    || plucks_clock_column(method.as_str(), args, schema))
                || builds_from_conditions(method.as_str())
    );
    let walks_batches = ruby_read_values.is_some() && batch_walked(expr).is_some();
    if unlifted_relation_consumer || walks_batches || typed_from_source(expr, registry).is_some() {
        return normalized | rewrite_arel_spine_args(expr, schema, registry, assocs, refined, ruby_read_values, scopes, relation_arg_slots, caller_ctx, visitor);
    }
    // Conditional expressions mixing a liftable query (`Card.all`) with an
    // unlifted relation (`Card.where(board_id: accessible_boards.select(:id))`):
    // materializing only the liftable branch turns the `if`/`case` into an
    // `Array | ActiveRecord::Relation` mix, breaking downstream relation
    // refiners (`Tag.catalog(visible_cards)` → `cards.where.not(...)`).
    // Keep multi-row Selects in sibling branches on the runtime Relation path
    // whenever any branch stays an unlifted relation.
    if let ExprNode::If { cond, then_branch, else_branch } = &mut *expr.node {
        let mixed = branch_is_unlifted_relation(then_branch, schema, registry, assocs, scopes)
            || branch_is_unlifted_relation(else_branch, schema, registry, assocs, scopes);
        if mixed {
            let mut changed = normalized;
            changed |= rewrite_arel_inner(cond, schema, registry, assocs, refined, ruby_read_values, scopes, relation_arg_slots, caller_ctx, visitor);
            changed |= rewrite_arel_branch_keeping_relation(then_branch, schema, registry, assocs, refined, ruby_read_values, scopes, relation_arg_slots, caller_ctx, visitor);
            changed |= rewrite_arel_branch_keeping_relation(else_branch, schema, registry, assocs, refined, ruby_read_values, scopes, relation_arg_slots, caller_ctx, visitor);
            return changed;
        }
    }
    if let ExprNode::Case { scrutinee, arms } = &mut *expr.node {
        let mixed = arms
            .iter()
            .any(|arm| branch_is_unlifted_relation(&arm.body, schema, registry, assocs, scopes));
        if mixed {
            let mut changed = normalized;
            changed |= rewrite_arel_inner(scrutinee, schema, registry, assocs, refined, ruby_read_values, scopes, relation_arg_slots, caller_ctx, visitor);
            for arm in arms {
                if let Some(g) = arm.guard.as_mut() {
                    changed |= rewrite_arel_inner(g, schema, registry, assocs, refined, ruby_read_values, scopes, relation_arg_slots, caller_ctx, visitor);
                }
                changed |= rewrite_arel_branch_keeping_relation(&mut arm.body, schema, registry, assocs, refined, ruby_read_values, scopes, relation_arg_slots, caller_ctx, visitor);
            }
            return changed;
        }
    }
    // Method-call argument slots (Ruby-family targets with runtime Relation):
    // when a callee's parameter refines its argument as a Relation (e.g.
    // `filter.apply(Connector.all, ...)` where `apply` chains `.where(...)`),
    // keep liftable multi-row selects on the runtime Relation path instead of
    // hydrating to an Array. Callees that do not refine the argument (such as
    // `take_two_records(Article.all)` calling `rows.first(2)`) keep Array
    // materialization so counted terminals continue to work.
    if ruby_read_values.is_some()
        && !relation_arg_slots.is_empty()
        && let ExprNode::Send { recv, method, args, block, .. } = &mut *expr.node
    {
        let mut changed = normalized;
        if let Some(r) = recv {
            changed |= rewrite_arel_inner(r, schema, registry, assocs, refined, ruby_read_values, scopes, relation_arg_slots, caller_ctx, visitor);
        }
        for idx in 0..args.len() {
            changed |= rewrite_arel_argument(recv.as_ref(), method, args, idx, schema, registry, assocs, refined, ruby_read_values, scopes, relation_arg_slots, caller_ctx, visitor);
        }
        if let Some(b) = block {
            changed |= rewrite_arel_inner(b, schema, registry, assocs, refined, ruby_read_values, scopes, relation_arg_slots, caller_ctx, visitor);
        }
        return changed;
    }
    let mut changed = normalized;
    walk_subexprs_mut(expr, &mut |e| {
        changed |= rewrite_arel_inner(e, schema, registry, assocs, refined, ruby_read_values, scopes, relation_arg_slots, caller_ctx, visitor)
    });
    // Post-pass: when an Arel rewrite landed a multi-stmt hydrate Seq
    // in a *value* position — directly as an Assign value
    // (`@articles = <hydrate Seq>`) or nested inside a larger
    // expression (`@stories = period(<hydrate Seq>)`, where the
    // recognizer only matched the innermost `Story.includes(...)` and
    // left the Seq buried as a chain receiver) — hoist the Seq's
    // leading stmts out ahead of the enclosing statement and collapse
    // the Seq to its final expression. The Ruby emitter can't render an
    // inline multi-stmt value (`x = (a; b; c)`), so normalize
    // structurally.
    if let ExprNode::Seq { exprs } = &mut *expr.node {
        changed |= hoist_value_seqs_in_stmts(exprs);
    }
    changed
}

fn branch_is_unlifted_relation(
    expr: &Expr,
    schema: &Schema,
    registry: &HashMap<ClassId, ClassInfo>,
    assocs: &[crate::lower::model_associations::AssociationEdge],
    scopes: &crate::det::HashSet<crate::ident::Symbol>,
) -> bool {
    let tail = match &*expr.node {
        ExprNode::Seq { exprs } => match exprs.last() {
            Some(last) => last,
            None => return false,
        },
        _ => expr,
    };
    if let ExprNode::If { then_branch, else_branch, .. } = &*tail.node {
        return branch_is_unlifted_relation(then_branch, schema, registry, assocs, scopes)
            || branch_is_unlifted_relation(else_branch, schema, registry, assocs, scopes);
    }
    if let ExprNode::Case { arms, .. } = &*tail.node {
        return arms.iter().any(|arm| branch_is_unlifted_relation(&arm.body, schema, registry, assocs, scopes));
    }
    if try_specialize(tail, schema, registry, assocs).is_some() {
        return false;
    }
    if matches!(tail.ty.as_ref().map(Ty::peel_nilable), Some(Ty::Relation { .. })) {
        return true;
    }
    match &*tail.node {
        ExprNode::Send { recv: Some(_), method, block: None, .. } => {
            is_relation_refiner(method.as_str())
                || matches!(method.as_str(), "all" | "none")
                || (chain_root_class(tail, registry).is_some() && scopes.contains(method))
        }
        _ => false,
    }
}

fn is_liftable_multi_row_select(
    expr: &Expr,
    schema: &Schema,
    registry: &HashMap<ClassId, ClassInfo>,
    assocs: &[crate::lower::model_associations::AssociationEdge],
) -> bool {
    matches!(
        try_specialize(expr, schema, registry, assocs),
        Some((ArelOp::Select(sel), _)) if matches!(sel.columns, ColumnSpec::All) && !sel.single_record
    )
}

fn rewrite_arel_branch_keeping_relation(
    expr: &mut Expr,
    schema: &Schema,
    registry: &HashMap<ClassId, ClassInfo>,
    assocs: &[crate::lower::model_associations::AssociationEdge],
    refined: &RefinedNames,
    ruby_read_values: Option<&StringEnums>,
    scopes: &crate::det::HashSet<crate::ident::Symbol>,
    relation_arg_slots: &RelationArgCalleeSlots,
    caller_ctx: Option<(&ClassId, crate::dialect::MethodReceiver)>,
    visitor: SqliteVisitor,
) -> bool {
    if let ExprNode::Seq { exprs } = &mut *expr.node {
        let mut changed = false;
        if let Some((last, leading)) = exprs.split_last_mut() {
            for stmt in leading {
                changed |= rewrite_arel_inner(stmt, schema, registry, assocs, refined, ruby_read_values, scopes, relation_arg_slots, caller_ctx, visitor);
            }
            changed |= rewrite_arel_branch_keeping_relation(last, schema, registry, assocs, refined, ruby_read_values, scopes, relation_arg_slots, caller_ctx, visitor);
        }
        changed |= hoist_value_seqs_in_stmts(exprs);
        return changed;
    }
    if let ExprNode::If { cond, then_branch, else_branch } = &mut *expr.node {
        let mut changed = false;
        changed |= rewrite_arel_inner(cond, schema, registry, assocs, refined, ruby_read_values, scopes, relation_arg_slots, caller_ctx, visitor);
        changed |= rewrite_arel_branch_keeping_relation(then_branch, schema, registry, assocs, refined, ruby_read_values, scopes, relation_arg_slots, caller_ctx, visitor);
        changed |= rewrite_arel_branch_keeping_relation(else_branch, schema, registry, assocs, refined, ruby_read_values, scopes, relation_arg_slots, caller_ctx, visitor);
        return changed;
    }
    if let ExprNode::Case { scrutinee, arms } = &mut *expr.node {
        let mut changed = rewrite_arel_inner(scrutinee, schema, registry, assocs, refined, ruby_read_values, scopes, relation_arg_slots, caller_ctx, visitor);
        for arm in arms {
            if let Some(guard) = arm.guard.as_mut() {
                changed |= rewrite_arel_inner(guard, schema, registry, assocs, refined, ruby_read_values, scopes, relation_arg_slots, caller_ctx, visitor);
            }
            changed |= rewrite_arel_branch_keeping_relation(&mut arm.body, schema, registry, assocs, refined, ruby_read_values, scopes, relation_arg_slots, caller_ctx, visitor);
        }
        return changed;
    }
    if is_liftable_multi_row_select(expr, schema, registry, assocs) {
        return rewrite_arel_spine_args(expr, schema, registry, assocs, refined, ruby_read_values, scopes, relation_arg_slots, caller_ctx, visitor);
    }
    rewrite_arel_inner(expr, schema, registry, assocs, refined, ruby_read_values, scopes, relation_arg_slots, caller_ctx, visitor)
}

/// The `idx`th argument of a call: kept a relation where the callee refines that parameter as one
/// (`relation_arg_slots`), a value otherwise.
#[allow(clippy::too_many_arguments)]
fn rewrite_arel_argument(
    recv: Option<&Expr>,
    method: &Symbol,
    args: &mut [Expr],
    idx: usize,
    schema: &Schema,
    registry: &HashMap<ClassId, ClassInfo>,
    assocs: &[crate::lower::model_associations::AssociationEdge],
    refined: &RefinedNames,
    ruby_read_values: Option<&StringEnums>,
    scopes: &crate::det::HashSet<crate::ident::Symbol>,
    relation_arg_slots: &RelationArgCalleeSlots,
    caller_ctx: Option<(&ClassId, crate::dialect::MethodReceiver)>,
    visitor: SqliteVisitor,
) -> bool {
    let mut rewrite = |e: &mut Expr, keep: bool| {
        let rewrite = if keep && is_liftable_multi_row_select(e, schema, registry, assocs) { rewrite_arel_branch_keeping_relation } else { rewrite_arel_inner };
        rewrite(e, schema, registry, assocs, refined, ruby_read_values, scopes, relation_arg_slots, caller_ctx, visitor)
    };
    let keep = relation_arg_slots.keeps_positional(recv, method, idx, caller_ctx);
    let a = &mut args[idx];
    if let ExprNode::Hash { entries, .. } = &mut *a.node {
        let mut changed = false;
        for (k, v) in entries {
            changed |= rewrite(k, false);
            let keep = matches!(&*k.node, ExprNode::Lit { value: crate::expr::Literal::Sym { value: kw } }
                if relation_arg_slots.keeps_keyword(recv, method, kw, caller_ctx));
            changed |= rewrite(v, keep);
        }
        return changed;
    }
    rewrite(a, keep)
}

/// Rewrite value positions inside a chain-receiver spine WITHOUT
/// claiming the spine itself: every Send along the receiver path feeds
/// its value to an unlifted relation refiner, so materializing one
/// would strand the chain on a hydrated Array. The spine Sends' args
/// and blocks are ordinary value positions and rewrite normally, but for
/// the relation that `from` reads from.
/// Non-Send spine roots (a Const, an Ivar, an If picking a branch, …)
/// stay untouched for the same reason — anything materialized inside
/// them still becomes the chain's receiver value.
fn rewrite_arel_spine_args(
    expr: &mut Expr,
    schema: &Schema,
    registry: &HashMap<ClassId, ClassInfo>,
    assocs: &[crate::lower::model_associations::AssociationEdge],
    refined: &RefinedNames,
    ruby_read_values: Option<&StringEnums>,
    scopes: &crate::det::HashSet<crate::ident::Symbol>,
    relation_arg_slots: &RelationArgCalleeSlots,
    caller_ctx: Option<(&ClassId, crate::dialect::MethodReceiver)>,
    visitor: SqliteVisitor,
) -> bool {
    let mut changed = false;
    let reads_from = typed_from_source(expr, registry).is_some();
    if let ExprNode::Send { recv, method, args, block, .. } = &mut *expr.node {
        if let Some(r) = recv {
            changed |= rewrite_arel_spine_args(r, schema, registry, assocs, refined, ruby_read_values, scopes, relation_arg_slots, caller_ctx, visitor);
        }
        for i in 0..args.len() {
            // `or` / `and` / `merge` take the other relation's conditions, which its rows do not hold.
            let takes_relation = matches!(method.as_str(), "or" | "and" | "merge") && !matches!(&*args[i].node, ExprNode::Hash { .. });
            changed |= if (reads_from || takes_relation) && i == 0 {
                rewrite_arel_branch_keeping_relation(&mut args[i], schema, registry, assocs, refined, ruby_read_values, scopes, relation_arg_slots, caller_ctx, visitor)
            } else if ruby_read_values.is_some() {
                rewrite_arel_argument(recv.as_ref(), method, args, i, schema, registry, assocs, refined, ruby_read_values, scopes, relation_arg_slots, caller_ctx, visitor)
            } else {
                rewrite_arel_inner(&mut args[i], schema, registry, assocs, refined, ruby_read_values, scopes, relation_arg_slots, caller_ctx, visitor)
            };
        }
        if let Some(b) = block {
            changed |= rewrite_arel_inner(b, schema, registry, assocs, refined, ruby_read_values, scopes, relation_arg_slots, caller_ctx, visitor);
        }
    }
    changed
}

/// For each statement in a Seq's stmt list, hoist any multi-stmt Seq an
/// Arel rewrite landed in one of its value positions (see
/// [`hoist_value_seqs`]), inserting the hoisted stmts ahead of it.
fn hoist_value_seqs_in_stmts(stmts: &mut Vec<Expr>) -> bool {
    let mut changed = false;
    let mut i = 0;
    while i < stmts.len() {
        let mut hoisted = Vec::new();
        let replaced = hoist_value_seqs(&mut stmts[i], &mut hoisted);
        if hoisted.is_empty() {
            if replaced {
                changed = true;
            }
            i += 1;
            continue;
        }
        changed = true;
        let added = hoisted.len();
        for (j, stmt) in hoisted.into_iter().enumerate() {
            stmts.insert(i + j, stmt);
        }
        i += added + 1;
    }
    changed
}

/// Recurse through the *value* positions of `e` (call recv/args, assign
/// value, operands, array/hash values, …) and hoist every nested Seq
/// into `hoisted`, replacing it with its final expression. Statement-
/// context children (block bodies, if/while branches, nested stmt Seqs)
/// are NOT descended — their own enclosing Seq's post-pass handles them.
///
/// Left to right, as Ruby evaluates them: a value evaluated before a
/// hoisted Seq is bound to a temporary ahead of the Seq's statements, so
/// `[a.save, <hydrate Seq>]` still saves before it queries. Not the
/// right of `&&` / `||`, which runs only when the left lets it.
///
/// Note: two hydrate Seqs hoisted from one statement would both bind the
/// visitor's fixed `stmt`/`results` locals and collide; that multi-query-
/// per-statement case is a pre-existing visitor-naming limitation, not
/// introduced here (every recognized site uses the same var names).
fn hoist_value_seqs(e: &mut Expr, hoisted: &mut Vec<Expr>) -> bool {
    let slots: Vec<&mut Expr> = match &mut *e.node {
        ExprNode::Send { recv, args, .. } => recv.iter_mut().chain(args.iter_mut()).collect(),
        ExprNode::Apply { fun, args, .. } => std::iter::once(fun).chain(args.iter_mut()).collect(),
        ExprNode::Assign { value, .. } | ExprNode::OpAssign { value, .. } => vec![value],
        ExprNode::BoolOp { left, .. } => vec![left],
        ExprNode::Array { elements, .. } => elements.iter_mut().collect(),
        ExprNode::Hash { entries, .. } => entries.iter_mut().flat_map(|(k, v)| [k, v]).collect(),
        ExprNode::Return { value }
        | ExprNode::Raise { value }
        | ExprNode::Splat { value }
        | ExprNode::KeywordSplat { value } => vec![value],
        ExprNode::Yield { args } => args.iter_mut().collect(),
        _ => Vec::new(),
    };
    let mut changed = false;
    let mut per_slot: Vec<Vec<Expr>> = Vec::with_capacity(slots.len());
    let mut slots = slots;
    for slot in slots.iter_mut() {
        let mut own = Vec::new();
        changed |= hoist_value_child(slot, &mut own);
        per_slot.push(own);
    }
    let last_hoisting = per_slot.iter().rposition(|h| !h.is_empty());
    for (j, (slot, own)) in slots.into_iter().zip(per_slot).enumerate() {
        hoisted.extend(own);
        if last_hoisting.is_some_and(|k| j < k) && !is_inert(slot) {
            hoisted.push(bind_to_temporary(slot));
            changed = true;
        }
    }
    changed
}

/// A value whose reading cannot be changed by statements that run after
/// it: nothing to bind before a later hoist.
fn is_inert(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Lit { .. } | ExprNode::Const { .. } | ExprNode::SelfRef | ExprNode::Lambda { .. })
}

thread_local! {
    static HOIST_TEMPORARIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Temporaries this thread has hoisted. Work handed to a worker thread
/// must hoist none: the names follow the order bodies are lowered in.
pub(crate) fn hoisted_temporaries() -> usize {
    HOIST_TEMPORARIES.with(std::cell::Cell::get)
}

/// `__hoisted_N = <slot>`, leaving a read of `__hoisted_N` in its place.
fn bind_to_temporary(slot: &mut Expr) -> Expr {
    let n = HOIST_TEMPORARIES.with(|c| {
        let n = c.get();
        c.set(n + 1);
        n
    });
    let span = slot.span;
    let name = Symbol::from(format!("__hoisted_{}_{n}", span.start));
    let ty = slot.ty.clone();
    let mut read = Expr::new(span, ExprNode::Var { id: VarId(0), name: name.clone() });
    read.ty = ty.clone();
    let value = std::mem::replace(slot, read);
    let mut assign = Expr::new(span, ExprNode::Assign { target: LValue::Var { id: VarId(0), name }, value });
    assign.ty = ty;
    assign
}

/// Process one value-position child: recurse into its own value
/// positions, then — if the child is itself a Seq — move its leading
/// statements into `hoisted` and collapse it to its final expression.
fn hoist_value_child(child: &mut Expr, hoisted: &mut Vec<Expr>) -> bool {
    let mut changed = hoist_value_seqs(child, hoisted);
    if matches!(&*child.node, ExprNode::Seq { .. }) {
        let placeholder = Expr::new(
            crate::span::Span::synthetic(),
            ExprNode::Lit { value: crate::expr::Literal::Nil },
        );
        let seq = std::mem::replace(child, placeholder);
        if let ExprNode::Seq { exprs } = *seq.node {
            let mut exprs = exprs;
            if let Some(last) = exprs.pop() {
                hoisted.extend(exprs);
                *child = last;
            }
            // Empty Seq → keep the nil placeholder.
        }
        // Replacement itself is a tree change even when nothing is
        // hoisted (empty `begin; end` → nil). Callers retype on this.
        changed = true;
    }
    changed
}

/// Mutable visitor for every direct sub-Expr of `expr`. Caller
/// applies whatever transform via `f`; this only handles the
/// recursion shape so adding a new ExprNode variant updates one
/// place.
pub(crate) fn walk_subexprs_mut(expr: &mut Expr, f: &mut dyn FnMut(&mut Expr)) {
    match &mut *expr.node {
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
                f(key);
                f(value);
            }
        }
        ExprNode::Hash { entries, .. } => {
            for (k, v) in entries {
                f(k);
                f(v);
            }
        }
        ExprNode::Array { elements, .. } => {
            for e in elements {
                f(e);
            }
        }
        ExprNode::StringInterp { parts } => {
            for part in parts {
                if let InterpPart::Expr { expr } = part {
                    f(expr);
                }
            }
        }
        ExprNode::BoolOp { left, right, .. } => {
            f(left);
            f(right);
        }
        ExprNode::Let { value, body, .. } => {
            f(value);
            f(body);
        }
        ExprNode::Lambda { body, .. } => f(body),
        ExprNode::MethodRef { recv, .. } => {
            if let Some(r) = recv {
                f(r);
            }
        }
        ExprNode::Apply { fun, args, block } => {
            f(fun);
            for a in args {
                f(a);
            }
            if let Some(b) = block {
                f(b);
            }
        }
        ExprNode::Send { recv, args, block, .. } => {
            if let Some(r) = recv {
                f(r);
            }
            for a in args {
                f(a);
            }
            if let Some(b) = block {
                f(b);
            }
        }
        ExprNode::If { cond, then_branch, else_branch } => {
            f(cond);
            f(then_branch);
            f(else_branch);
        }
        ExprNode::Case { scrutinee, arms } => {
            f(scrutinee);
            for arm in arms {
                if let Some(g) = &mut arm.guard {
                    f(g);
                }
                f(&mut arm.body);
            }
        }
        ExprNode::CaseMatch { scrutinee, arms, else_body } => {
            f(scrutinee);
            for arm in arms {
                arm.pattern.for_each_expr_mut(f);
                if let Some((_, g)) = &mut arm.guard {
                    f(g);
                }
                f(&mut arm.body);
            }
            if let Some(e) = else_body {
                f(e);
            }
        }
        ExprNode::MatchPredicate { value, pattern } | ExprNode::MatchRequired { value, pattern } => {
            f(value);
            pattern.for_each_expr_mut(f);
        }
        ExprNode::Seq { exprs } => {
            for e in exprs {
                f(e);
            }
        }
        ExprNode::Assign { target, value }
        | ExprNode::OpAssign { target, value, .. } => {
            walk_lvalue_mut(target, f);
            f(value);
        }
        ExprNode::Yield { args } => {
            for a in args {
                f(a);
            }
        }
        ExprNode::Raise { value } => f(value),
        ExprNode::RescueModifier { expr, fallback } => {
            f(expr);
            f(fallback);
        }
        ExprNode::Return { value } => f(value),
        ExprNode::Super { args, .. } => {
            if let Some(args) = args {
                for a in args {
                    f(a);
                }
            }
        }
        ExprNode::Next { value } | ExprNode::Break { value } => {
            if let Some(v) = value {
                f(v);
            }
        }
        ExprNode::Splat { value } => {
            f(value);
        }
        ExprNode::KeywordSplat { value } => {
            f(value);
        }
        ExprNode::MultiAssign { targets, value } => {
            for t in targets {
                walk_lvalue_mut(t, f);
            }
            f(value);
        }
        ExprNode::While { cond, body, .. } => {
            f(cond);
            f(body);
        }
        ExprNode::Range { begin, end, .. } => {
            if let Some(b) = begin {
                f(b);
            }
            if let Some(e) = end {
                f(e);
            }
        }
        ExprNode::BeginRescue { body, rescues, else_branch, ensure, .. } => {
            f(body);
            for r in rescues {
                for c in &mut r.classes {
                    f(c);
                }
                f(&mut r.body);
            }
            if let Some(e) = else_branch {
                f(e);
            }
            if let Some(e) = ensure {
                f(e);
            }
        }
        ExprNode::Cast { value, .. } => f(value),
    }
}

fn walk_lvalue_mut(lv: &mut crate::expr::LValue, f: &mut dyn FnMut(&mut Expr)) {
    use crate::expr::LValue;
    match lv {
        LValue::Var { .. } | LValue::Ivar { .. } | LValue::Const { .. } => {}
        LValue::Attr { recv, .. } => f(recv),
        LValue::Index { recv, index } => {
            f(recv);
            f(index);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expr::{LValue, Literal};
    use crate::ident::{Symbol, VarId};
    use crate::span::Span;

    fn var(n: &str) -> Expr {
        Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: Symbol::from(n) })
    }
    fn lit(s: &str) -> Expr {
        Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Str { value: s.into() } })
    }
    fn assign(name: &str, value: Expr) -> Expr {
        Expr::new(
            Span::synthetic(),
            ExprNode::Assign {
                target: LValue::Var { id: VarId(0), name: Symbol::from(name) },
                value,
            },
        )
    }
    fn seq_node(exprs: Vec<Expr>) -> Expr {
        Expr::new(Span::synthetic(), ExprNode::Seq { exprs })
    }
    fn call(method: &str, args: Vec<Expr>) -> Expr {
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: None,
                method: Symbol::from(method),
                args,
                block: None,
                parenthesized: true,
            },
        )
    }

    /// A hydrate-shaped Seq whose final expression is the `results` var.
    fn hydrate_seq() -> Expr {
        seq_node(vec![
            assign("stmt", lit("prepare")),
            assign("results", lit("[]")),
            var("results"),
        ])
    }

    #[test]
    fn hoists_query_seq_nested_in_call_arg() {
        // `@x = period(<hydrate Seq>)` — the Seq is buried in the call
        // arg; its leading stmts must hoist out and the call bind to the
        // Seq's final expr (`period(results)`).
        let mut stmts = vec![assign("x", call("period", vec![hydrate_seq()]))];
        hoist_value_seqs_in_stmts(&mut stmts);

        assert_eq!(stmts.len(), 3, "two leading stmts hoisted ahead of the assign");
        let ExprNode::Assign { value, .. } = &*stmts[2].node else { panic!("expected assign") };
        let ExprNode::Send { args, .. } = &*value.node else { panic!("expected period(...)") };
        assert!(
            matches!(&*args[0].node, ExprNode::Var { .. }),
            "the Seq arg collapsed to its `results` var"
        );
    }

    #[test]
    fn direct_assign_seq_still_hoists_unchanged() {
        // The original `@x = <hydrate Seq>` case must behave identically.
        let mut stmts = vec![assign("x", hydrate_seq())];
        hoist_value_seqs_in_stmts(&mut stmts);
        assert_eq!(stmts.len(), 3);
        let ExprNode::Assign { value, .. } = &*stmts[2].node else { panic!() };
        assert!(matches!(&*value.node, ExprNode::Var { .. }), "binds to the results var");
    }

    #[test]
    fn empty_value_seq_replacement_is_a_change() {
        // `x = begin; end` is an empty Seq in value position. Hoisting
        // replaces it with nil and adds no statements; that still has
        // to count as a rewrite so the controller retypes the body.
        let mut stmts = vec![assign("x", seq_node(vec![]))];
        assert!(
            hoist_value_seqs_in_stmts(&mut stmts),
            "Seq-to-nil must set changed even with an empty hoist list"
        );
        let ExprNode::Assign { value, .. } = &*stmts[0].node else { panic!("expected assign") };
        assert!(
            matches!(&*value.node, ExprNode::Lit { value: Literal::Nil }),
            "empty Seq collapsed to nil"
        );
    }
}
