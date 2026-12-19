//! `db/seeds.rb`'s own helper methods. A `def` at the top of the seeds
//! script (`def auction(seller, title, …)`) defines a private method on
//! `main`, which the rest of the script calls bare (`auction(alice, …)`).
//! The emitted seeds are the `Seeds.run` module function
//! (`lower::seeds_to_library`), so each such `def` becomes a module
//! function of `Seeds` beside it, and each bare call of one a call on
//! `Seeds`: what Rails runs, with the method's owner named.
//!
//! Only a `def` the script runs as it goes is lifted: one at the top
//! level, or in a branch of a top-level `if` (the `return if …` guard
//! ingests as one). A `def` inside a block or another method still
//! defines its method only when that code runs, and stays the
//! nested-def refusal.

use crate::dialect::{LibraryClass, MethodDef, MethodReceiver};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};

/// The module the seeds' helpers and `run` share.
pub(crate) const SEEDS_MODULE: &str = "Seeds";

/// Lift the seeds script's top-level `def`s into a `Seeds` module, and
/// point each bare call of one at it. `None` when it defines none.
pub(super) fn hoist(seeds: &mut Expr) -> Option<LibraryClass> {
    let mut methods = Vec::new();
    take_defs(seeds, &mut methods);
    if methods.is_empty() {
        return None;
    }
    let names: Vec<Symbol> = methods.iter().map(|m| m.name.clone()).collect();
    for method in &mut methods {
        method.receiver = MethodReceiver::Class;
        method.enclosing_class = Some(Symbol::from(SEEDS_MODULE));
        name_owner(&mut method.body, &names);
        for param in &mut method.params {
            if let Some(default) = param.default.as_mut() {
                name_owner(default, &names);
            }
        }
    }
    name_owner(seeds, &names);
    Some(LibraryClass {
        name: ClassId(Symbol::from(SEEDS_MODULE)),
        is_module: true,
        parent: None,
        parent_span: crate::span::Span::synthetic(),
        includes: Vec::new(),
        include_spans: Vec::new(),
        include_statements: Vec::new(),
        methods,
        class_ivar_initializers: Vec::new(),
        nullable_columns: Vec::new(),
        origin: None,
        constants: Vec::new(),
        conditional_definitions: Vec::new(),
        unknown_calls: Vec::new(),
    })
}

/// Take each `def` the script runs in sequence (its statements, and
/// the branches of its `if`s) out of `e`. A lifted statement is
/// removed, or left a nil where it was the script's value.
fn take_defs(e: &mut Expr, out: &mut Vec<MethodDef>) {
    if let Some(def) = e.nested_def() {
        out.push(def.clone());
        *e = Expr::new(e.span, ExprNode::Lit { value: Literal::Nil });
        return;
    }
    match &mut *e.node {
        ExprNode::Seq { exprs } => {
            let last = exprs.len().saturating_sub(1);
            let mut i = 0;
            exprs.retain(|s| {
                let keep = i == last || s.nested_def().is_none();
                if !keep {
                    out.push(s.nested_def().unwrap().clone());
                }
                i += 1;
                keep
            });
            exprs.iter_mut().for_each(|s| take_defs(s, out));
        }
        ExprNode::If { then_branch, else_branch, .. } => {
            take_defs(then_branch, out);
            take_defs(else_branch, out);
        }
        _ => {}
    }
}

/// `auction(alice, …)` with no receiver, naming a lifted helper:
/// `Seeds.auction(alice, …)`. Prism tells a local read from a call, so a
/// parameter of the same name (`def bids(auction, *bids)`) is not one.
fn name_owner(e: &mut Expr, names: &[Symbol]) {
    if let ExprNode::Send { recv, method, .. } = &mut *e.node
        && recv.is_none()
        && names.contains(method)
    {
        // Written by this lift, not the source: no index declares `Seeds`.
        let mut owner = Expr::new(e.span, ExprNode::Const { path: vec![Symbol::from(SEEDS_MODULE)] });
        owner.decisions |= crate::expr::GENERATED_CONST_REF;
        *recv = Some(owner);
    }
    e.node.for_each_child_mut(&mut |c| name_owner(c, names));
}
