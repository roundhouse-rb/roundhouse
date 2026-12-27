//! How Crystal writes the calls of `emit::shared::core_calls` that its own methods of those names do not answer.

use std::cell::Cell;

use super::expr::{emit_expr, emit_literal};
use super::shared::escape_ident;
use crate::build_target::BuildTarget;
use crate::emit::shared::core_calls::{CoreCall, Pattern, is_compound, rendered};
use crate::expr::{Expr, ExprNode, Literal};
use crate::span::Span;
use crate::ty::Ty;

thread_local! {
    /// The `<=>` that is a comparator block's own value: Crystal's `sort` wants the Int32 it answers.
    static ORDER: Cell<Option<Span>> = const { Cell::new(None) };
}

pub(super) struct Comparator(Option<Span>);

impl Drop for Comparator {
    fn drop(&mut self) {
        ORDER.set(self.0);
    }
}

/// Marks the comparator of `e`, where it has one, until the guard goes.
pub(super) fn comparator(e: &Expr) -> Option<Comparator> {
    let ExprNode::Send { method, block: Some(block), .. } = &*e.node else { return None };
    let ExprNode::Lambda { body, .. } = &*block.node else { return None };
    matches!(method.as_str(), "sort" | "sort!" | "min" | "max" | "minmax")
        .then(|| Comparator(ORDER.replace(Some(crate::emit::shared::core_calls::block_value(body).span))))
}

fn receiver(e: &Expr) -> String {
    let text = emit_expr(e);
    if is_compound(e) { format!("({text})") } else { text }
}

pub(super) fn emit(e: &Expr) -> Option<String> {
    let call = rendered(BuildTarget::Crystal, e)?;
    let ExprNode::Send { recv: Some(r), .. } = &*e.node else { return None };
    if matches!(call, CoreCall::Compare { .. }) && ORDER.get() == Some(e.span) {
        return None;
    }
    let recv = receiver(r);
    Some(match &call {
        CoreCall::Append { elem: None, root, items } => {
            let ExprNode::Var { name, .. } = &*root.node else { return None };
            let name = escape_ident(name.as_str());
            let text: String = items.iter().map(|i| format!(" + {}", receiver(i))).collect();
            format!("({name} = {name}{text})")
        }
        CoreCall::Append { items, .. } => {
            let text: String = items.iter().map(|i| format!(" << {}", receiver(i))).collect();
            format!("({recv}{text})")
        }
        CoreCall::ReadOrNil { index, .. } => format!("{recv}[{}]?", emit_expr(index)),
        // Crystal takes no Int64 for an order.
        CoreCall::SortWith { block, .. } => {
            let params: Vec<String> = block.params.iter().map(|p| escape_ident(p.as_str())).collect();
            format!("{recv}.sort {{ |{}| ({}).sign.to_i32 }}", params.join(", "), emit_expr(block.body))
        }
        // Crystal's Array has no `filter`.
        CoreCall::Filter { keep, .. } => {
            let ExprNode::Send { block: Some(block), .. } = &*e.node else { return None };
            super::expr::emit_do_block(&format!("{recv}.{}", if *keep { "select" } else { "reject" }), block)
        }
        CoreCall::Take { count, .. } => format!("{recv}.first({})", emit_expr(count)),
        CoreCall::Drop { count, .. } => format!("{recv}.skip({})", emit_expr(count)),
        CoreCall::Replace(call) => {
            let (pattern, with) = match &call.pattern {
                Pattern::Str(needle) => (needle, call.text()?),
                Pattern::Regex(pattern) => {
                    (pattern, call.template(|t| t.replace('\\', "\\\\"), |n, _| format!("\\{n}"), |n| format!("\\k<{n}>"))?)
                }
            };
            let name = if call.all { "gsub" } else { "sub" };
            format!("{recv}.{name}({}, {})", emit_expr(pattern), emit_literal(&Literal::Str { value: with }))
        }
        CoreCall::Compare { ty: Ty::Float, other } => format!("({recv} <=> {}).try(&.to_i64)", receiver(other)),
        CoreCall::Compare { other, .. } => format!("({recv} <=> {}).to_i64", receiver(other)),
        CoreCall::Sum { .. } => format!(
            "{recv}.reduce({{0.0, 0.0}}) {{ |(__f, __c), __x| __t = __f + __x; {{__t, __c + (__f.abs >= __x.abs ? (__f - __t) + __x : (__x - __t) + __f)}} }}\
             .try {{ |(__f, __c)| __f.finite? ? __f + __c : __f }}"
        ),
        CoreCall::Extreme { max, .. } => format!("{recv}.{}?", if *max { "max" } else { "min" }),
        CoreCall::Abs { .. } => format!("{recv}.abs"),
        _ => return None,
    })
}
