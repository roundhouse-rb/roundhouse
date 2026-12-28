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
//! nested-def refusal. So does one the module cannot hold as the script
//! means it ([`liftable`]).

use crate::dialect::{LibraryClass, MethodDef, MethodReceiver};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};

/// The module the seeds' helpers and `run` share.
pub(crate) const SEEDS_MODULE: &str = "Seeds";

/// Lift the seeds script's top-level `def`s into a `Seeds` module, and
/// point each bare call of one at it. `None` when it defines none.
pub(super) fn hoist(seeds: &mut Expr) -> Option<LibraryClass> {
    let mut found = Vec::new();
    find_defs(seeds, &mut found);
    let names: Vec<Symbol> = found.iter().filter(|m| liftable(m, &found)).map(|m| m.name.clone()).collect();
    let mut methods = Vec::new();
    take_defs(seeds, &names, &mut methods);
    if methods.is_empty() {
        return None;
    }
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
        is_module: true,
        ..LibraryClass::new(ClassId(Symbol::from(SEEDS_MODULE)))
    }.with_methods(methods))
}

/// Whether `Seeds.<name>` can stand for `def` through the whole script.
fn liftable(def: &MethodDef, found: &[MethodDef]) -> bool {
    // Not `run`, the script's own entry point: the lifted one would call itself.
    def.name.as_str() != "run"
        // Not `def User.name`, whose calls name `User`.
        && def.receiver == MethodReceiver::Instance
        // Not a name defined twice: which one a call reaches depends on what has run by then.
        && found.iter().filter(|other| other.name == def.name).count() == 1
}

/// Each `def` the script runs in sequence: its statements, and the
/// branches of its `if`s.
fn find_defs(e: &Expr, out: &mut Vec<MethodDef>) {
    if let Some(def) = e.nested_def() {
        out.push(def.clone());
        return;
    }
    match &*e.node {
        ExprNode::Seq { exprs } => exprs.iter().for_each(|s| find_defs(s, out)),
        ExprNode::If { then_branch, else_branch, .. } => {
            find_defs(then_branch, out);
            find_defs(else_branch, out);
        }
        _ => {}
    }
}

/// Take the `def`s of `names` out of `e`, where [`find_defs`] looks. A
/// lifted statement is removed, or left a nil where it was the script's
/// value.
fn take_defs(e: &mut Expr, names: &[Symbol], out: &mut Vec<MethodDef>) {
    let lifted = |e: &Expr| e.nested_def().filter(|def| names.contains(&def.name)).cloned();
    if let Some(def) = lifted(e) {
        out.push(def);
        *e = Expr::new(e.span, ExprNode::Lit { value: Literal::Nil });
        return;
    }
    match &mut *e.node {
        ExprNode::Seq { exprs } => {
            let last = exprs.len().saturating_sub(1);
            let mut i = 0;
            exprs.retain(|s| {
                let def = lifted(s).filter(|_| i != last);
                i += 1;
                let keep = def.is_none();
                out.extend(def);
                keep
            });
            exprs.iter_mut().for_each(|s| take_defs(s, names, out));
        }
        ExprNode::If { then_branch, else_branch, .. } => {
            take_defs(then_branch, names, out);
            take_defs(else_branch, names, out);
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
