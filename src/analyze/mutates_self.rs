//! `mutates_self` propagation — annotate MethodDef with whether the
//! method's body (directly or transitively) writes instance state.
//!
//! Strict-typed targets need to pick the receiver shape at emit time
//! (`&mut self` vs `&self` in Rust; `def` annotation choices in
//! Crystal/Go/Kotlin/Swift). Permissive targets (TS, Ruby) ignore the
//! flag. Centralizing the analysis here means each target reads
//! `m.mutates_self` instead of recomputing the heuristic per emit.
//!
//! Algorithm: two-pass at class level. Seed with methods that have
//! local writes (`@ivar = v`, `self[k] = v`, `self.foo = v`, or
//! `self.foo=(v)` Send-form). Then iterate to fixed point: a method
//! also mutates if it `Send`s to another method on `self` that's in
//! the mutating set. Stops growing when no new method flips.
//!
//! Operates on whole `LibraryClass` Vecs because the transitive
//! closure spans the class — same-class siblings need to see each
//! other's seed flags. Cross-class dispatch isn't followed; a method
//! calling `other_obj.save` isn't marked because the analysis can't
//! tell if `other_obj` aliases `self` or which class's `save`
//! resolves.

use crate::det::HashSet;

use crate::dialect::{LibraryClass, MethodDef, MethodReceiver};
use crate::expr::{Expr, ExprNode, LValue};

/// Annotate every instance method's `mutates_self` flag across `classes`.
/// Walks each class's method set independently, seeds the direct-mutator
/// set, then propagates transitively to fixed point.
pub fn propagate(classes: &mut [LibraryClass]) {
    for class in classes.iter_mut() {
        propagate_one(class);
    }
}

/// The instance methods of one class that write its state, themselves or through another of them.
pub fn self_mutating<'a>(methods: impl Iterator<Item = &'a MethodDef> + Clone) -> HashSet<String> {
    let mut mutating: HashSet<String> = methods.clone()
        .filter(|m| matches!(m.receiver, MethodReceiver::Instance))
        .filter(|m| has_local_mutation(&m.body))
        .map(|m| m.name.as_str().to_string())
        .collect();

    loop {
        let before = mutating.len();
        for m in methods.clone() {
            if !matches!(m.receiver, MethodReceiver::Instance) {
                continue;
            }
            if mutating.contains(m.name.as_str()) {
                continue;
            }
            if calls_self_method_in(&m.body, &mutating) {
                mutating.insert(m.name.as_str().to_string());
            }
        }
        if mutating.len() == before {
            break;
        }
    }
    mutating
}

/// Single-class transitive pass — exported so callers that work
/// class-by-class (lowerer emit pipelines) can drive it without
/// rebuilding a `&mut [LibraryClass]`.
pub fn propagate_one(class: &mut LibraryClass) {
    let mutating = self_mutating(class.methods());

    for m in class.methods_mut() {
        if matches!(m.receiver, MethodReceiver::Instance)
            && mutating.contains(m.name.as_str())
        {
            m.mutates_self = true;
        }
    }
}

/// Keep the seed pass and the call-graph pass on the same expression walk.
/// Blocks capture the method receiver, and writes can be nested in e.g.
/// assignment values, interpolations, case guards and collection literals.
fn contains(expr: &Expr, predicate: &impl Fn(&ExprNode) -> bool) -> bool {
    if predicate(&expr.node) {
        return true;
    }
    let mut found = false;
    expr.node.for_each_child(&mut |child| {
        found = found || contains(child, predicate);
    });
    found
}

fn writes_self(target: &LValue) -> bool {
    match target {
        LValue::Ivar { .. } => true,
        LValue::Attr { recv, .. } | LValue::Index { recv, .. } => {
            matches!(&*recv.node, ExprNode::SelfRef | ExprNode::Ivar { .. })
        }
        LValue::Var { .. } | LValue::Const { .. } => false,
    }
}

/// True when `body` directly writes instance state.
fn has_local_mutation(body: &Expr) -> bool {
    contains(body, &|node| match node {
        ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => writes_self(target),
        ExprNode::MultiAssign { targets, .. } => targets.iter().any(writes_self),
        // A setter or index write may already have lowered to a Send.
        ExprNode::Send { recv: Some(recv), method, .. }
            if matches!(&*recv.node, ExprNode::SelfRef | ExprNode::Ivar { .. }) =>
        {
            let name = method.as_str();
            name == crate::emit::shared::core_calls::APPEND_VALUE
                || (name.ends_with('=') && !is_comparison_method(name))
                || (name == "<<"
                    && matches!(recv.ty.as_ref().map(|t| t.peel_nilable()), Some(crate::ty::Ty::Array { .. })))
        }
        _ => false,
    })
}

/// Follow only calls with an implicit receiver or an explicit `self`.
fn calls_self_method_in(body: &Expr, mutating: &HashSet<String>) -> bool {
    contains(body, &|node| {
        matches!(node, ExprNode::Send { recv, method, .. }
            if recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
                && mutating.contains(method.as_str()))
    })
}

/// Trailing-`=` filter: `==`, `!=`, `<=`, `>=` end with `=` but are
/// comparison sends, not setters. The setter heuristic above needs
/// to exclude them.
fn is_comparison_method(m: &str) -> bool {
    matches!(m, "==" | "!=" | "<=" | ">=" | "<=>" | "===" | "=~")
}
