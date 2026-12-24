// Not `to_fs` left on the number: it is an ActiveSupport reopen of Numeric that no ruby-family runtime ships.
use crate::app::App;
use crate::expr::{BoolOpKind, BoolOpSurface, Expr, ExprNode, Literal};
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
    let Some(number) = r.ty.as_ref().and_then(number_of) else { return };
    let r = &if r.ty.as_ref() == Some(number) { r.clone() } else { or_no_method_error(r, number, method) };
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

/// The number a type stands for, nil aside.
pub(crate) fn number_of(ty: &Ty) -> Option<&Ty> {
    match ty {
        Ty::Int | Ty::Float => Some(ty),
        Ty::Union { variants } => match variants.iter().filter(|v| !matches!(v, Ty::Nil)).collect::<Vec<_>>()[..] {
            [one @ (Ty::Int | Ty::Float)] => Some(one),
            _ => None,
        },
        _ => None,
    }
}

// Not the number as it is: the helpers answer "" or nil for nil, where Rails' `nil.to_fs` raises.
fn or_no_method_error(r: &Expr, number: &Ty, method: &Symbol) -> Expr {
    let message = format!("undefined method '{method}' for nil");
    let text = Expr { ty: Some(Ty::Str), ..Expr::new(r.span, ExprNode::Lit { value: Literal::Str { value: message } }) };
    let error = ExprNode::Send {
        recv: Some(Expr::new(r.span, ExprNode::Const { path: vec![Symbol::from("NoMethodError")] })),
        method: Symbol::from("new"),
        args: vec![text],
        block: None,
        parenthesized: true,
    };
    let raise = Expr::new(r.span, ExprNode::Raise { value: Expr::new(r.span, error) });
    let either = ExprNode::BoolOp { op: BoolOpKind::Or, surface: BoolOpSurface::Symbol, left: r.clone(), right: raise };
    Expr { ty: Some(number.clone()), ..Expr::new(r.span, either) }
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
