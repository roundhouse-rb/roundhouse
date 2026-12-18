// Not `to_fs` left on the number: it is an ActiveSupport reopen of Numeric that no ruby-family runtime ships.
use crate::app::App;
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::Symbol;
use crate::ty::Ty;

pub fn apply_number_to_fs_grounding(app: &mut App) {
    super::for_each_hook_body(app, &mut rewrite);
    for view in &mut app.views {
        rewrite(&mut view.body);
    }
}

fn rewrite(expr: &mut Expr) {
    expr.node.for_each_child_mut(&mut rewrite);
    rewrite_node(expr);
}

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
    if !matches!(r.ty, Some(Ty::Int) | Some(Ty::Float)) {
        return;
    }
    let Some((delimiter, separator)) = delimited_to_fs_opts(method, args) else {
        return;
    };
    let mut call_args = vec![r.clone()];
    match (delimiter, separator) {
        (None, None) => {}
        (Some(delim), None) => call_args.push(delim),
        (delim, Some(sep)) => {
            call_args.push(delim.unwrap_or_else(|| Expr {
                ty: Some(Ty::Str),
                ..Expr::new(
                    expr.span,
                    ExprNode::Lit { value: Literal::Str { value: ",".to_string() } },
                )
            }));
            call_args.push(sep);
        }
    }
    *expr.node = ExprNode::Send {
        recv: Some(Expr::new(
            expr.span,
            ExprNode::Const {
                path: vec![Symbol::from("ActiveSupport")],
            },
        )),
        method: Symbol::from("number_delimited"),
        args: call_args,
        block: None,
        parenthesized: true,
    };
    expr.ty = Some(Ty::Str);
}

pub(crate) fn is_delimited_to_fs(method: &Symbol, args: &[Expr]) -> bool {
    delimited_to_fs_opts(method, args).is_some()
}

fn delimited_to_fs_opts(method: &Symbol, args: &[Expr]) -> Option<(Option<Expr>, Option<Expr>)> {
    if !matches!(method.as_str(), "to_fs" | "to_formatted_s") {
        return None;
    }
    let first = args.first()?;
    if !matches!(&*first.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "delimited") {
        return None;
    }
    match args {
        [_] => Some((None, None)),
        [_, opts] => {
            let ExprNode::Hash { entries, .. } = &*opts.node else {
                return None;
            };
            let mut delimiter = None;
            let mut separator = None;
            for (k, v) in entries {
                let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else {
                    return None;
                };
                let is_str = matches!(v.ty, Some(Ty::Str))
                    || matches!(&*v.node, ExprNode::Lit { value: Literal::Str { .. } });
                if !is_str {
                    return None;
                }
                match key.as_str() {
                    "delimiter" => delimiter = Some(v.clone()),
                    "separator" => separator = Some(v.clone()),
                    _ => return None,
                }
            }
            Some((delimiter, separator))
        }
        _ => None,
    }
}
