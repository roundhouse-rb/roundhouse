//! Not the analyzer's untyped, which emits as a `serde_json::Value`: the Rust shim's session read is an `Option<String>` (#530).

use crate::det::{HashMap, HashSet};
use crate::dialect::LibraryClass;
use crate::emit::rust::expr::rust_emits_session_or_flash_get;
use crate::expr::{BoolOpKind, BoolOpSurface, Expr, ExprNode, LValue, Literal};
use crate::ident::Symbol;
use crate::ty::Ty;

pub(super) fn stamp(classes: &mut [LibraryClass]) {
    for m in classes.iter_mut().flat_map(|c| c.methods_mut()) {
        let mut assigned: HashMap<Symbol, bool> = HashMap::default();
        collect(&m.body, &mut assigned);
        let held: HashSet<Symbol> = assigned.into_iter().filter(|(_, only_reads)| *only_reads).map(|(name, _)| name).collect();
        if !held.is_empty() {
            retype(&mut m.body, &held, &HashSet::default());
        }
    }
}

fn collect(e: &Expr, assigned: &mut HashMap<Symbol, bool>) {
    let mut note = |name: &Symbol, read: bool| *assigned.entry(name.clone()).or_insert(true) &= read;
    match &*e.node {
        ExprNode::Assign { target: LValue::Var { name, .. }, value } => note(name, is_untyped(value) && rust_emits_session_or_flash_get(value)),
        ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } => note(name, false),
        ExprNode::MultiAssign { targets, .. } => targets.iter().for_each(|t| {
            if let LValue::Var { name, .. } = t {
                note(name, false);
            }
        }),
        // Not the outer local: a block's parameter of its name is another.
        ExprNode::Lambda { params, .. } => params.iter().for_each(|p| note(p, false)),
        ExprNode::Let { name, .. } => note(name, false),
        _ => {}
    }
    e.node.for_each_child(&mut |c| collect(c, assigned));
}

fn is_untyped(e: &Expr) -> bool {
    matches!(e.ty, None | Some(Ty::Untyped | Ty::Var { .. }))
}

fn retype(e: &mut Expr, held: &HashSet<Symbol>, present: &HashSet<Symbol>) {
    let optional = || Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };
    match &mut *e.node {
        ExprNode::Var { name, .. } if held.contains(name) => {
            e.ty = Some(if present.contains(name) { Ty::Str } else { optional() });
            return;
        }
        ExprNode::Assign { target: LValue::Var { name, .. }, value } if held.contains(name) => {
            value.ty = Some(optional());
            e.ty = Some(optional());
            return;
        }
        // Not the call: the emit writes a local's `to_s` as `to_string`, which no `Option` has.
        ExprNode::Send { recv: Some(recv), method, args, .. }
            if method.as_str() == "to_s"
                && args.is_empty()
                && matches!(&*recv.node, ExprNode::Var { name, .. } if held.contains(name) && !present.contains(name)) =>
        {
            let mut read = recv.clone();
            read.ty = Some(optional());
            let empty = Expr { ty: Some(Ty::Str), ..Expr::new(e.span, ExprNode::Lit { value: Literal::Str { value: String::new() } }) };
            *e.node = ExprNode::BoolOp { op: BoolOpKind::Or, surface: BoolOpSurface::Symbol, left: read, right: empty };
            e.ty = Some(Ty::Str);
            return;
        }
        // Not the optional: Ruby raises on a nil that is asked for a String's method, and an `Option` has none of them.
        ExprNode::Send { recv: Some(recv), method, args, block, .. }
            // Every method a nil answers too, so only one it lacks unwraps.
            if !matches!(
                method.as_str(),
                "nil?" | "to_s" | "!" | "==" | "!=" | "is_a?" | "blank?" | "present?" | "presence" | "inspect" | "clone" | "dup" | "itself"
                    | "freeze" | "frozen?" | "hash" | "object_id" | "class" | "respond_to?" | "kind_of?" | "instance_of?" | "===" | "eql?"
                    | "equal?" | "tap" | "then" | "yield_self" | "to_a" | "to_i" | "to_f" | "to_json" | "as_json" | "try" | "in?" | "&" | "|"
            )
                && matches!(&*recv.node, ExprNode::Var { name, .. } if held.contains(name)) =>
        {
            recv.ty = Some(Ty::Str);
            args.iter_mut().chain(block.as_mut()).for_each(|c| retype(c, held, present));
            return;
        }
        ExprNode::If { cond, then_branch, else_branch } => {
            let with = |found: Vec<Symbol>| present.iter().cloned().chain(found.into_iter().filter(|n| held.contains(n))).collect::<HashSet<_>>();
            let (if_true, if_false) = (with(proven(cond, true)), with(proven(cond, false)));
            retype(cond, held, present);
            retype(then_branch, held, &if_true);
            retype(else_branch, held, &if_false);
            return;
        }
        ExprNode::BoolOp { op, left, right, .. } => {
            let found = proven(left, *op == BoolOpKind::And);
            retype(left, held, present);
            retype(right, held, &present.iter().cloned().chain(found.into_iter().filter(|n| held.contains(n))).collect());
            return;
        }
        ExprNode::Seq { exprs } => {
            let mut present = present.clone();
            for child in exprs {
                let left = match &*child.node {
                    ExprNode::If { cond, then_branch, else_branch } if leaves(then_branch) && matches!(&*else_branch.node, ExprNode::Lit { value: Literal::Nil }) => {
                        proven(cond, false)
                    }
                    ExprNode::Assign { target: LValue::Var { name, .. }, .. } => {
                        present.remove(name);
                        Vec::new()
                    }
                    _ => Vec::new(),
                };
                retype(child, held, &present);
                // A branch or a loop that wrote the local may have left nil in it.
                present.retain(|name| !writes(child, name));
                present.extend(left.into_iter().filter(|n| held.contains(n)));
            }
            return;
        }
        _ => {}
    }
    let kept: HashSet<Symbol> = present.iter().filter(|name| !writes(e, name)).cloned().collect();
    e.node.for_each_child_mut(&mut |c| retype(c, held, &kept));
}

fn writes(e: &Expr, name: &Symbol) -> bool {
    let mut found = matches!(&*e.node, ExprNode::Assign { target: LValue::Var { name: to, .. }, .. } if to == name);
    e.node.for_each_child(&mut |c| found |= writes(c, name));
    found
}

fn leaves(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Return { .. } | ExprNode::Raise { .. } => true,
        ExprNode::Seq { exprs } => exprs.last().is_some_and(leaves),
        _ => false,
    }
}

fn proven(cond: &Expr, truth: bool) -> Vec<Symbol> {
    match &*cond.node {
        ExprNode::Var { name, .. } if truth => vec![name.clone()],
        ExprNode::Send { recv: Some(recv), method, args, .. } if args.is_empty() => match (method.as_str(), &*recv.node) {
            ("nil?", ExprNode::Var { name, .. }) if !truth => vec![name.clone()],
            ("!", _) => proven(recv, !truth),
            _ => Vec::new(),
        },
        ExprNode::BoolOp { op, left, right, .. } if (*op == BoolOpKind::And) == truth => {
            [proven(left, truth), proven(right, truth)].concat()
        }
        _ => Vec::new(),
    }
}
