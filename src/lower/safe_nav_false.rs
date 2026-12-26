//! Not at ingest: the passes before this one match `a&.b` as `a && a.b`, which differs on a `false` receiver alone (#620).

use crate::app::App;
use crate::build_target::BuildTarget;
use crate::expr::{BoolOpKind, BoolOpSurface, Expr, ExprNode, LValue, Literal, is_safe_navigation};
use crate::ident::Symbol;
use crate::span::Span;
use crate::ty::Ty;

pub(super) fn apply(app: &mut App, target: BuildTarget) {
    let ruby_family = matches!(target, BuildTarget::Ruby | BuildTarget::Jruby | BuildTarget::Spinel);
    super::for_each_emit_body(app, &mut |e| rewrite(e, ruby_family));
}

fn rewrite(e: &mut Expr, ruby_family: bool) {
    e.node.for_each_child_mut(&mut |c| rewrite(c, ruby_family));
    if let ExprNode::If { cond, .. } | ExprNode::While { cond, .. } = &mut *e.node {
        as_test(cond);
    }
    let ExprNode::BoolOp { op, surface, left, right } = &mut *e.node else { return };
    if !is_safe_navigation(*op, *surface, left) {
        return;
    }
    if is_literal(left) || !admits(left.ty.as_ref(), &|ty| !matches!(ty, Ty::Nil) && !crate::analyze::never_falsy(ty)) {
        // Not left marked: the Ruby emitter writes a marked one as `a&.b`.
        *surface = BoolOpSurface::Symbol;
        return;
    }
    if !admits(left.ty.as_ref(), &may_be_nil) && let Some(call) = unguarded(left, right) {
        *e = call;
        return;
    }
    let (left, right) = (left.clone(), right.clone());
    // Not at the receiver's span: `emit::futamura` reads a receiver's type by its span.
    let literal_nil = Expr { ty: Some(Ty::Nil), ..Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }) };
    // Not `a.nil?` where a class can answer it for itself (a null object), and `&.` does not ask.
    let (recv, method, args) = if ruby_family { (literal_nil, "==", vec![left]) } else { (left, "nil?", vec![]) };
    let mut cond = Expr::new(
        Span::synthetic(),
        ExprNode::Send { recv: Some(recv), method: Symbol::from(method), args, block: None, parenthesized: false },
    );
    cond.ty = Some(Ty::Bool);
    let mut nil = Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil });
    nil.ty = Some(Ty::Nil);
    *e.node = ExprNode::If { cond, then_branch: nil, else_branch: right };
}

fn may_be_nil(ty: &Ty) -> bool {
    match ty {
        Ty::Nil | Ty::Untyped | Ty::Var { .. } => true,
        // The classes nil is one of.
        Ty::Class { id, .. } => matches!(id.0.as_str(), "Object" | "BasicObject" | "Kernel" | "NilClass"),
        _ => false,
    }
}

// Not `if (a.nil? ? nil : a.b)`: the strict targets have no conditional to test.
fn as_test(cond: &mut Expr) {
    let ExprNode::If { cond: is_nil, then_branch, else_branch } = &*cond.node else { return };
    let guards = match &*is_nil.node {
        ExprNode::Send { recv: Some(_), method, args, .. } if args.is_empty() => method.as_str() == "nil?",
        ExprNode::Send { recv: Some(recv), method, .. } => method.as_str() == "==" && matches!(&*recv.node, ExprNode::Lit { value: Literal::Nil }),
        _ => false,
    };
    if !guards || !matches!(&*then_branch.node, ExprNode::Lit { value: Literal::Nil }) {
        return;
    }
    let mut present = Expr::new(
        Span::synthetic(),
        ExprNode::Send { recv: Some(is_nil.clone()), method: Symbol::from("!"), args: vec![], block: None, parenthesized: false },
    );
    present.ty = Some(Ty::Bool);
    *cond.node = ExprNode::BoolOp { op: BoolOpKind::And, surface: BoolOpSurface::Symbol, left: present, right: else_branch.clone() };
}

// Not by type alone: an inlined accessor leaves a literal receiver with none.
fn is_literal(left: &Expr) -> bool {
    let value = match &*left.node {
        ExprNode::Assign { target: LValue::Var { .. }, value } => value,
        _ => left,
    };
    matches!(&*value.node, ExprNode::Lit { value } if *value != Literal::Bool { value: false })
}

fn admits(ty: Option<&Ty>, test: &dyn Fn(&Ty) -> bool) -> bool {
    match ty {
        None => test(&Ty::Untyped),
        Some(Ty::Union { variants }) => variants.iter().any(|variant| admits(Some(variant), test)),
        Some(ty) => test(ty),
    }
}

fn unguarded(left: &Expr, right: &Expr) -> Option<Expr> {
    let ExprNode::Assign { target: LValue::Var { name: temp, .. }, value } = &*left.node else {
        return Some(right.clone());
    };
    let mut call = right.clone();
    let ExprNode::Send { recv: Some(recv), .. } = &mut *call.node else { return None };
    if !matches!(&*recv.node, ExprNode::Var { name, .. } if name == temp) {
        return None;
    }
    *recv = value.clone();
    Some(call)
}
