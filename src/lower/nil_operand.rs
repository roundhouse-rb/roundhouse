//! A binary operator an operand of which may be nil, on a strict target.
//!
//! Ruby's `pages[0] < 1` compares when `pages[0]` holds an Integer and
//! raises NoMethodError when it is nil. The ruby family runs it as written.
//! A strict target has no operator on an optional, so the receiver is bound
//! once, checked, and read as its present type:
//!
//! ```ruby
//! (t = pages[0]; t.nil? ? raise(NoMethodError, "undefined method '<' for nil") : t < 1)
//! ```
//!
//! as an `ExprNode::Let`, so a receiver with a side effect runs once.
//!
//! A right operand that may be nil is bound and checked after the receiver,
//! and raises what the receiver's operator does: `1 * nil` is a TypeError,
//! `1 < nil` an ArgumentError.

use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{Symbol, VarId};
use crate::ty::Ty;

/// Whether `lhs op rhs` fails only when `lhs` is nil: every present arm of
/// the nullable receiver takes the operator with this right operand.
pub(crate) fn nil_is_the_only_miss(op: &str, lhs: &Ty, rhs: &Ty) -> bool {
    let Ty::Union { variants } = lhs else { return false };
    let numeric = |t: &Ty| matches!(t, Ty::Int | Ty::Float);
    let present: Vec<&Ty> = variants.iter().filter(|v| !matches!(v, Ty::Nil)).collect();
    variants.iter().any(|v| matches!(v, Ty::Nil))
        && !present.is_empty()
        && present.iter().all(|v| match v {
            Ty::Int | Ty::Float => numeric(rhs) && matches!(op, "+" | "-" | "*" | "/" | "%" | "**" | "<" | ">" | "<=" | ">="),
            Ty::Str => match op {
                "+" | "<" | ">" | "<=" | ">=" => matches!(rhs, Ty::Str),
                "*" => matches!(rhs, Ty::Int),
                _ => false,
            },
            _ => false,
        })
}

/// The error `lhs op nil` raises, for operands that fail only when one is
/// nil; `None` where `rhs` is never nil.
fn nil_right_operand_error(op: &str, lhs: &Ty, rhs: &Ty) -> Option<(&'static str, String)> {
    let nilable = |t: &Ty| matches!(t, Ty::Union { variants } if variants.contains(&Ty::Nil));
    if !nilable(rhs) {
        return None;
    }
    // Not every pair Ruby takes: a strict target has no Integer with Float, `**` or String `*` to run once checked, so those stay reported.
    let (lhs, rhs) = (present_ty(lhs), present_ty(rhs));
    let class = match (&lhs, &rhs) {
        (Ty::Int, Ty::Int) => "Integer",
        (Ty::Float, Ty::Float) => "Float",
        (Ty::Str, Ty::Str) => "String",
        _ => return None,
    };
    match op {
        "<" | ">" | "<=" | ">=" => Some(("ArgumentError", format!("comparison of {class} with nil failed"))),
        "+" if class == "String" => Some(("TypeError", "no implicit conversion of nil into String".to_string())),
        // Not a Float `%`: Rust's takes the dividend's sign, where Ruby's takes the divisor's.
        "%" if class == "Float" => None,
        "+" | "-" | "*" | "/" | "%" if class != "String" => Some(("TypeError", format!("nil can't be coerced into {class}"))),
        _ => None,
    }
}

/// The operand's present type: the union without its nil arm.
fn present_ty(ty: &Ty) -> Ty {
    match ty {
        Ty::Union { variants } => {
            let present: Vec<Ty> = variants.iter().filter(|v| !matches!(v, Ty::Nil)).cloned().collect();
            match present.as_slice() {
                [one] => one.clone(),
                _ => Ty::Union { variants: present.into() },
            }
        }
        other => other.clone(),
    }
}

/// The app with its nil-receiver operators checked, for a strict target;
/// `None` for the ruby family, which runs them as written.
pub fn lower_for_target(app: &crate::App, target: crate::build_target::BuildTarget) -> Option<crate::App> {
    use crate::build_target::BuildTarget;
    if matches!(target, BuildTarget::Blog | BuildTarget::Ruby | BuildTarget::Jruby | BuildTarget::Spinel | BuildTarget::Roda | BuildTarget::Futamura) {
        return None;
    }
    let mut app = app.clone();
    lower_nil_operands(&mut app);
    Some(app)
}

pub fn lower_nil_operands(app: &mut crate::App) {
    let mut next = 0usize;
    crate::lower::for_each_emit_body(app, &mut |body| rewrite(body, &mut next));
}

fn rewrite(e: &mut Expr, next: &mut usize) {
    e.node.for_each_child_mut(&mut |c| rewrite(c, next));
    let ExprNode::Send { recv: Some(lhs), method, args, block: None, .. } = &*e.node else { return };
    let [rhs] = args.as_slice() else { return };
    let (Some(lhs_ty), Some(rhs_ty)) = (lhs.ty.as_ref(), rhs.ty.as_ref()) else { return };
    let right_error = nil_right_operand_error(method.as_str(), lhs_ty, rhs_ty);
    if right_error.is_none() && !nil_is_the_only_miss(method.as_str(), lhs_ty, rhs_ty) {
        return;
    }
    let span = e.span;
    let op = method.clone();
    let lhs = lhs.clone();
    let rhs = rhs.clone();
    let mut fresh = || {
        let name = Symbol::from(format!("nil_operand_{}", *next));
        *next += 1;
        name
    };
    let read = |name: &Symbol, ty: Ty| Expr { ty: Some(ty), ..Expr::new(span, ExprNode::Var { id: VarId(0), name: name.clone() }) };
    let typed = |node: ExprNode, ty: Ty| Expr { ty: Some(ty), ..Expr::new(span, node) };
    let result_ty = e.ty.clone().unwrap_or(Ty::Untyped);
    // `name.nil? ? raise(class, message) : present`
    let checked = |name: &Symbol, ty: &Ty, class: &str, message: String, present: Expr| {
        let is_nil = typed(
            ExprNode::Send { recv: Some(read(name, ty.clone())), method: Symbol::from("nil?"), args: vec![], block: None, parenthesized: false },
            Ty::Bool,
        );
        let message = typed(ExprNode::Lit { value: Literal::Str { value: message } }, Ty::Str);
        let error_class = typed(ExprNode::Const { path: vec![Symbol::from(class)] }, Ty::Class { id: crate::ident::ClassId(Symbol::from(class)), args: vec![].into() });
        let raise = typed(
            ExprNode::Send { recv: None, method: Symbol::from("raise"), args: vec![error_class, message], block: None, parenthesized: true },
            Ty::Nil,
        );
        typed(ExprNode::If { cond: is_nil, then_branch: raise, else_branch: present }, result_ty.clone())
    };
    let bound = |name: Symbol, value: Expr, body: Expr| typed(ExprNode::Let { id: VarId(0), name, value, body }, result_ty.clone());
    // Not bound: Go types `t := 2` as int, which takes no int64 operand, where the bare literal does.
    let literal = matches!(&*lhs.node, ExprNode::Lit { .. });
    let lhs_name = fresh();
    let receiver = if literal { lhs.clone() } else { read(&lhs_name, present_ty(lhs_ty)) };
    let operate = |rhs: Expr| typed(
        ExprNode::Send { recv: Some(receiver.clone()), method: op.clone(), args: vec![rhs], block: None, parenthesized: false },
        result_ty.clone(),
    );
    let absent_receiver = format!("undefined method '{}' for nil", op.as_str());
    let body = match right_error {
        None => checked(&lhs_name, lhs_ty, "NoMethodError", absent_receiver, operate(rhs)),
        Some((class, message)) => {
            let rhs_name = fresh();
            let mut body = checked(&rhs_name, rhs_ty, class, message, operate(read(&rhs_name, present_ty(rhs_ty))));
            if matches!(lhs_ty, Ty::Union { .. }) {
                body = checked(&lhs_name, lhs_ty, "NoMethodError", absent_receiver, body);
            }
            bound(rhs_name, rhs, body)
        }
    };
    *e = if literal { body } else { bound(lhs_name.clone(), lhs, body) };
}
