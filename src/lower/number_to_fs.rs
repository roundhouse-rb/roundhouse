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
    if let Some(helper) = number_helper_format(method, args) {
        let mut call_args = vec![r.clone()];
        call_args.extend(args[1..].iter().cloned());
        let path = vec![Symbol::from("ActiveSupport"), Symbol::from("NumberHelper")];
        *expr.node = ExprNode::Send {
            recv: Some(Expr::new(expr.span, ExprNode::Const { path })),
            method: Symbol::from(helper),
            args: call_args,
            block: None,
            parenthesized: true,
        };
        expr.ty = Some(Ty::Str);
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

pub(crate) fn is_number_to_fs(method: &Symbol, args: &[Expr]) -> bool {
    delimited_to_fs_opts(method, args).is_some() || number_helper_format(method, args).is_some()
}

/// `n.to_fs(:currency, ...)`: the number helper Rails' `Numeric#to_fs` hands the number and its options to.
fn number_helper_format(method: &Symbol, args: &[Expr]) -> Option<&'static str> {
    if !matches!(method.as_str(), "to_fs" | "to_formatted_s") || args.len() > 2 {
        return None;
    }
    let ExprNode::Lit { value: Literal::Sym { value } } = &*args.first()?.node else { return None };
    if args.get(1).is_some_and(|options| !matches!(&*options.node, ExprNode::Hash { .. })) {
        return None;
    }
    match value.as_str() {
        "currency" => Some("number_to_currency"),
        "percentage" => Some("number_to_percentage"),
        "phone" => Some("number_to_phone"),
        "rounded" => Some("number_to_rounded"),
        "human" => Some("number_to_human"),
        "human_size" => Some("number_to_human_size"),
        _ => None,
    }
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
