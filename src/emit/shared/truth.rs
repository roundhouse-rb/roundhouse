use crate::expr::{Expr, ExprNode};
use crate::ty::Ty;

pub fn ty_may_be_false(ty: Option<&Ty>) -> bool {
    match ty {
        None | Some(Ty::Untyped | Ty::Var { .. } | Ty::Bool) => true,
        Some(Ty::Union { variants }) => variants.iter().any(|v| ty_may_be_false(Some(v))),
        Some(Ty::Class { id, .. }) => matches!(
            id.0.as_str(),
            "Object" | "BasicObject" | "Kernel" | "Comparable" | "FalseClass" | "ParamValue" | "Roundhouse::ParamValue"
        ),
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrLeft {
    Logical,
    NilOnly,
    NilOrFalse,
}

pub fn or_left(left: &Expr, or: &Expr) -> OrLeft {
    let nilable = matches!(left.ty.as_ref(), Some(Ty::Union { variants }) if variants.iter().any(|v| matches!(v, Ty::Nil)));
    if matches!(or.ty.as_ref(), Some(Ty::Bool)) && !nilable {
        OrLeft::Logical
    } else if !matches!(&*left.node, ExprNode::Lit { value: crate::expr::Literal::Nil }) && ty_may_be_false(left.ty.as_ref()) {
        OrLeft::NilOrFalse
    } else {
        OrLeft::NilOnly
    }
}

pub fn boolean_beside_another_type(left: &Expr, or: &Expr) -> bool {
    fn only_bool(ty: &Ty) -> bool {
        match ty {
            Ty::Bool | Ty::Nil => true,
            Ty::Union { variants } => variants.iter().all(only_bool),
            _ => false,
        }
    }
    left.ty.as_ref().is_some_and(only_bool) && !or.ty.as_ref().is_some_and(only_bool)
}
