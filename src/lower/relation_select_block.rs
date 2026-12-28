//! `<relation>.select { |r| … }` → `<relation>.filter { |r| … }`.
//!
//! `select` on a relation names two different methods. With column
//! specs it is the projection (`select(:id)` → `SELECT stories.id`),
//! answering the relation; with a block it is Enumerable's filter over
//! the loaded rows, answering an Array. The runtime carries both under
//! their Rails names — `select(*specs)` and `filter` — and this pass
//! sends the block form to the one that means it.
//!
//! WHY IT MATTERS BEYOND TIDINESS. Leaving both shapes on one name
//! forces `select` to answer `Relation | Array`, and a union return
//! makes every receiver downstream of it POLY. That is a correctness
//! hazard on the strict targets, not just a slow shape: spinel's
//! dynamic-dispatch path does not apply the braceless-keyword-args →
//! trailing-positional-Hash conversion, so
//! `Story.select(:id).where(merged_story_id: self.id)`
//! bound `where`'s optional `condition` parameter to its `nil` default
//! and the filter VANISHED — lobsters' `/s/:story_id` answered with the
//! comments of every merged story instead of its own (7 comments where
//! Rails renders 1). Nothing warned. Monomorphizing `select` puts that
//! call back on the static dispatch path, where the conversion happens.
//!
//! GATE. A receiver the analyzer typed `Ty::Relation` — and one it
//! could not type at all. The second half is not laziness: campfire
//! passes a relation into a private method and filters the PARAMETER —
//! `def extract_direct_memberships(all_memberships)` whose body is
//! `all_memberships.select { |m| m.room.direct? }` —
//! and that parameter is `Ty::Untyped` (a parameter with no call site
//! to constrain it stays an uninstantiated `Ty::Var`, which
//! `Ty::is_unknown` pairs with it). Missing it would leave a real
//! relation site on a `select` that no longer answers the block form —
//! which the runtime now raises on rather than answering wrongly, so a
//! missed site is loud, but loud is still broken. Rewriting it is safe
//! because `filter` is an EXACT alias of `select` in Ruby for every
//! receiver an untyped one could be (Array, Hash, Set, Struct,
//! Enumerator all define both, with the same return), so the rename
//! cannot change meaning where the guess is wrong. Not so for a class of
//! the app's with a `select` or a `filter` of its own ([`BlockSelect`]).
//!
//! A receiver typed as something concrete and non-relational is left
//! alone. It cannot be the runtime Relation, its `select` already means
//! Enumerable's, and every target emitter has a path for that name
//! today — no reason to move it. `Array<Model>` is NOT that: it is the
//! array REPRESENTATION of a relation chain (an association read, an
//! inline `Model.where(…)`), a runtime Relation, and it is rewritten
//! with the rest.

use crate::expr::{Expr, ExprNode};
use crate::ident::Symbol;
use crate::ty::Ty;

/// What a block `select` becomes on a receiver that may be a relation or another object (#2468).
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum BlockSelect {
    /// The runtime's `Relation#select` takes the block itself (active_record_relation_ext.rb).
    Written,
    /// A class of the app's answers `select` or `filter` its own way: the receiver is asked as it runs.
    Asked,
    Renamed,
}

impl BlockSelect {
    pub(crate) fn of(app: &crate::App, target: crate::build_target::BuildTarget) -> Self {
        use crate::build_target::BuildTarget;
        let own = |m: &crate::dialect::MethodDef| {
            m.receiver == crate::dialect::MethodReceiver::Instance && matches!(m.name.as_str(), "select" | "filter")
        };
        match target {
            BuildTarget::Ruby | BuildTarget::Jruby => Self::Written,
            BuildTarget::Spinel if app.library_classes.iter().any(|lc| lc.methods().any(own)) => Self::Asked,
            _ => Self::Renamed,
        }
    }
}

pub(crate) fn rewrite_node(expr: &mut Expr, form: BlockSelect) {
    let ExprNode::Send { recv: Some(recv), method, args, block, .. } = &mut *expr.node else {
        return;
    };
    // Not for a receiver of unknown type, as `select` below: `Hash#find_all` answers pairs, and an app class may define its own.
    if method.as_str() == "find_all" && block.is_some() && args.is_empty()
        && recv.ty.as_ref().is_some_and(|t| matches!(t, Ty::Array { .. } | Ty::Relation { .. }))
    {
        *method = Symbol::from("filter");
        return;
    }
    if method.as_str() != "select" || block.is_none() || !args.is_empty() {
        return;
    }
    let rewritable = match recv.ty.as_ref() {
        // No annotation at all — the same "nothing is known here" the
        // predicate below names, spelled by absence.
        None => true,
        // The ARRAY REPRESENTATION of a relation counts too: an
        // association read and an inline `Model.where(…)` chain are
        // both `Array<Model>` in this type system and both an
        // `ActiveRecord::Relation` at runtime, where `select` is the
        // projection. campfire's `extract_direct_memberships` reached
        // here as `Ty::Untyped` until its caller's receiver got a type,
        // and then the same call — the same runtime relation — stopped
        // being rewritten and raised `select: no columns (a block form
        // reached the projection)`. A type getting BETTER must not
        // change what a gate decides about the same value.
        Some(t) => t.is_unknown() || relation_shaped(t),
    };
    if !rewritable {
        return;
    }
    if form != BlockSelect::Renamed && !recv.ty.as_ref().is_some_and(only_relations) {
        // Not where the receiver would be evaluated twice.
        let read = matches!(&*recv.node, ExprNode::Var { .. } | ExprNode::Ivar { .. });
        if form == BlockSelect::Written {
            return;
        }
        if read {
            *expr = asked(expr);
            return;
        }
    }
    *method = Symbol::from("filter");
}

fn only_relations(ty: &Ty) -> bool {
    match ty {
        Ty::Union { variants } => variants.iter().all(|v| matches!(v, Ty::Nil) || only_relations(v)),
        ty => relation_shaped(ty),
    }
}

/// `x.is_a?(ActiveRecord::Relation) ? x.filter { … } : x.select { … }`
fn asked(call: &Expr) -> Expr {
    let ExprNode::Send { recv: Some(recv), .. } = &*call.node else { return call.clone() };
    let span = call.span;
    let relation = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("ActiveRecord"), Symbol::from("Relation")] });
    let mut is_relation = Expr::new(
        span,
        ExprNode::Send { recv: Some(recv.clone()), method: Symbol::from("is_a?"), args: vec![relation], block: None, parenthesized: true },
    );
    is_relation.ty = Some(Ty::Bool);
    let mut filtered = call.clone();
    if let ExprNode::Send { method, .. } = &mut *filtered.node {
        *method = Symbol::from("filter");
    }
    let mut out = Expr::new(span, ExprNode::If { cond: is_relation, then_branch: filtered, else_branch: call.clone() });
    out.ty = call.ty.clone();
    out
}

/// A `Ty` that can be an `ActiveRecord::Relation` at runtime:
/// `Ty::Relation`, its ARRAY REPRESENTATION (`Array<Model>` — an
/// association read, an inline `Model.where(…)` chain), or a union
/// with either inside. The union arm is not hypothetical: campfire's
/// `Current.user.memberships.visible…` starts from a nilable
/// `Current.user`, and the dispatch over the union hands back a union.
pub(crate) fn relation_shaped(ty: &Ty) -> bool {
    match ty {
        Ty::Relation { .. } => true,
        Ty::Array { elem } => matches!(&**elem, Ty::Class { .. }),
        Ty::Union { variants } => variants.iter().any(relation_shaped),
        _ => false,
    }
}
