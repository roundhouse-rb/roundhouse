// Not an `ActiveModel::Type::Boolean` instance: no ruby-family runtime ships the class, so the cast grounds to `ActiveSupport.cast_boolean`.
use crate::expr::{Expr, ExprNode};
use crate::ident::Symbol;
use crate::ty::Ty;

pub(crate) fn rewrite_node(expr: &mut Expr) {
    let ExprNode::Send {
        recv: Some(r),
        method,
        args,
        block: None,
        ..
    } = &*expr.node
    else {
        return;
    };
    if !matches!(method.as_str(), "cast" | "deserialize") || args.len() != 1 || !is_boolean_type_new(r) {
        return;
    }
    let value = args[0].clone();
    *expr.node = ExprNode::Send {
        recv: Some(Expr::new(
            expr.span,
            ExprNode::Const {
                path: vec![Symbol::from("ActiveSupport")],
            },
        )),
        method: Symbol::from("cast_boolean"),
        args: vec![value],
        block: None,
        parenthesized: true,
    };
    expr.ty = Some(Ty::Union {
        variants: vec![Ty::Bool, Ty::Nil].into(),
    });
}

fn is_boolean_type_new(e: &Expr) -> bool {
    matches!(&*e.node,
        ExprNode::Send { recv: Some(c), method, args, block: None, .. }
            if method.as_str() == "new" && args.is_empty()
                && matches!(&*c.node, ExprNode::Const { path }
                    if matches!(path.iter().map(|s| s.as_str()).collect::<Vec<_>>().as_slice(),
                        ["ActiveModel", "Type", "Boolean"] | ["ActiveRecord", "Type", "Boolean"])))
}
