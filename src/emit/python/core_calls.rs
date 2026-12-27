//! How Python writes the calls of `emit::shared::core_calls`.

use super::expr::{emit_expr, emit_recv};
use super::shared::py_ident;
use crate::build_target::BuildTarget;
use crate::emit::shared::core_calls::{Block, CoreCall, Pattern, Replace, literal_count, rendered};
use crate::expr::{Expr, ExprNode};

fn lambda(block: &Block) -> String {
    let params: Vec<String> = block.params.iter().map(|p| py_ident(p.as_str())).collect();
    format!("lambda {}: {}", params.join(", "), emit_expr(block.body))
}

fn quoted(text: &str) -> String {
    super::expr::emit_literal(&crate::expr::Literal::Str { value: text.to_string() })
}

/// The count, which raises where Ruby does: a Python slice takes a negative one from the other end.
fn count(n: &Expr) -> String {
    match literal_count(n) {
        Some(n) => n.to_string(),
        None => format!(
            "(lambda __n: __n if __n >= 0 else (_ for _ in ()).throw(ValueError(\"negative array size (or size too big)\")))({})",
            emit_expr(n)
        ),
    }
}

fn replace(recv: &str, call: &Replace) -> String {
    match &call.pattern {
        Pattern::Str(needle) => {
            let with = match (&call.with, call.text()) {
                (_, Some(text)) => quoted(&text),
                (crate::emit::shared::core_calls::Replacement::Value(v), _) => emit_expr(v),
                _ => unreachable!("support refuses a needle's match that is not known"),
            };
            let limit = if call.all { "" } else { ", 1" };
            format!("{recv}.replace({}, {with}{limit})", emit_expr(needle))
        }
        Pattern::Regex(pattern) => {
            let template = call.template(|t| t.replace('\\', "\\\\"), |n, _| format!("\\g<{n}>"), |n| format!("\\g<{n}>"));
            let with = match (template, &call.with) {
                (Some(t), _) => quoted(&t),
                (None, crate::emit::shared::core_calls::Replacement::Value(v)) => format!("lambda __m, __v={}: __v", emit_expr(v)),
                (None, _) => unreachable!("a pattern's template is written from its pieces"),
            };
            let limit = if call.all { "" } else { ", count=1" };
            format!("re.sub({}, {with}, {recv}{limit})", emit_expr(pattern))
        }
    }
}

pub(super) fn emit(e: &Expr) -> Option<String> {
    let call = rendered(BuildTarget::Python, e)?;
    let ExprNode::Send { recv: Some(r), args, .. } = &*e.node else { return None };
    let recv = emit_recv(r);
    Some(match &call {
        CoreCall::Append { elem: None, items, .. } => {
            let text: Vec<String> = items.iter().map(|i| format!(" + {}", emit_recv(i))).collect();
            format!("({recv} := {recv}{})", text.concat())
        }
        CoreCall::Append { items, .. } => {
            let appends: Vec<String> = items.iter().map(|i| format!("__a.append({})", emit_expr(i))).collect();
            format!("(lambda __a: ({}, __a)[-1])({recv})", appends.join(", "))
        }
        CoreCall::ReadOrNil { index, .. } => {
            format!("(lambda __a, __i: __a[__i] if -len(__a) <= __i < len(__a) else None)({recv}, {})", emit_expr(index))
        }
        CoreCall::SortWith { block, .. } => format!("sorted({recv}, key=functools.cmp_to_key({}))", lambda(block)),
        CoreCall::SortBy { block, .. } => format!("sorted({recv}, key={})", lambda(block)),
        CoreCall::Repeat { times, .. } => format!("({recv} * {})", count(times)),
        CoreCall::Replace(call) => replace(&recv, call),
        CoreCall::Compare { other, .. } => format!(
            "(lambda __a, __b: -1 if __a < __b else 1 if __a > __b else 0 if __a == __b else None)({recv}, {})",
            emit_expr(other)
        ),
        CoreCall::ModPow => format!("pow({recv}, {}, {})", emit_expr(&args[0]), emit_expr(&args[1])),
        CoreCall::Compact => format!("[__x for __x in {recv} if __x is not None]"),
        CoreCall::Sum { .. } => format!("sum({recv})"),
        CoreCall::Extreme { max, present, .. } => {
            let name = if *max { "max" } else { "min" };
            if *present { format!("{name}({recv})") } else { format!("{name}({recv}, default=None)") }
        }
        CoreCall::Take { count: n, .. } => format!("{recv}[:{}]", count(n)),
        CoreCall::TakeLast { count: n, .. } => {
            format!("(lambda __a, __n: __a[max(len(__a) - __n, 0):])({recv}, {})", count(n))
        }
        CoreCall::Drop { count: n, .. } => format!("{recv}[{}:]", count(n)),
        CoreCall::HashMap { block, .. } => {
            let params: Vec<String> = block.params.iter().map(|p| py_ident(p.as_str())).collect();
            format!("[{} for {} in {recv}.items()]", emit_expr(block.body), params.join(", "))
        }
        CoreCall::Abs { .. } => format!("abs({})", emit_expr(r)),
        _ => return None,
    })
}
