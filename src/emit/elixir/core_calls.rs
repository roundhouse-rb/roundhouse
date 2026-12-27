//! How Elixir writes the calls of `emit::shared::core_calls`.

use super::expr::{emit_expr, emit_literal};
use crate::build_target::BuildTarget;
use crate::emit::shared::core_calls::{CoreCall, Pattern, Replace, Replacement, literal_count, rendered};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ty::Ty;

fn quoted(text: &str) -> String {
    emit_literal(&Literal::Str { value: text.to_string() })
}

/// Checked, because `Enum.take` and `Enum.drop` read a negative count from the other end.
fn count(n: &Expr) -> String {
    match literal_count(n) {
        Some(n) => n.to_string(),
        None => format!(
            "(fn rh_n -> if rh_n < 0, do: raise(ArgumentError, \"negative array size (or size too big)\"), else: rh_n end).({})",
            emit_expr(n)
        ),
    }
}

fn replace(recv: &str, call: &Replace) -> String {
    let global = if call.all { "" } else { ", global: false" };
    let (pattern, with) = match &call.pattern {
        Pattern::Str(needle) => {
            let with = match (&call.with, call.text()) {
                (_, Some(text)) => quoted(&text),
                (Replacement::Value(v), _) => emit_expr(v),
                _ => unreachable!("support refuses a needle's match that is not known"),
            };
            (emit_expr(needle), with)
        }
        Pattern::Regex(pattern) => {
            let template = call.template(|t| t.replace('\\', "\\\\"), |n, _| format!("\\g{{{n}}}"), |n| format!("\\g{{{n}}}"));
            let with = match (template, &call.with) {
                (Some(t), _) => quoted(&t),
                (None, Replacement::Value(v)) => format!("(fn rh_w -> fn _ -> rh_w end end).({})", emit_expr(v)),
                (None, _) => unreachable!("a pattern's template is written from its pieces"),
            };
            (emit_expr(pattern), with)
        }
    };
    format!("String.replace({recv}, {pattern}, {with}{global})")
}

pub(super) fn emit(e: &Expr) -> Option<String> {
    let call = rendered(BuildTarget::Elixir, e)?;
    let ExprNode::Send { recv: Some(r), .. } = &*e.node else { return None };
    let recv = emit_expr(r);
    Some(match &call {
        CoreCall::Append { elem: None, items, .. } => {
            let text: String = items.iter().map(|i| format!(" <> {}", emit_expr(i))).collect();
            format!("({recv} = {recv}{text})")
        }
        CoreCall::Append { items, .. } => {
            let appends: Vec<String> = items.iter().map(|i| format!("{recv} = {recv} ++ [{}]", emit_expr(i))).collect();
            format!("({})", appends.join("; "))
        }
        CoreCall::Sort { .. } => format!("Enum.sort({recv})"),
        CoreCall::SortWith { block, .. } => {
            format!("Enum.sort({recv}, fn {}, {} -> ({}) <= 0 end)", block.params[0], block.params[1], emit_expr(block.body))
        }
        CoreCall::Repeat { times, .. } => format!("Enum.concat(List.duplicate({recv}, {}))", emit_expr(times)),
        CoreCall::Replace(call) => replace(&recv, call),
        CoreCall::Compare { other, .. } => {
            format!("(fn rh_x, rh_y -> cond do rh_x < rh_y -> -1; rh_x > rh_y -> 1; true -> 0 end end).({recv}, {})", emit_expr(other))
        }
        CoreCall::Power { exponent, .. } => format!("Integer.pow({recv}, {})", emit_expr(exponent)),
        CoreCall::Compact => format!("Enum.reject({recv}, &is_nil/1)"),
        CoreCall::Sum { elem: Ty::Float } => format!(
            "(fn {{rh_f, rh_c}} -> rh_f + rh_c end).(Enum.reduce({recv}, {{0.0, 0.0}}, fn rh_x, {{rh_f, rh_c}} -> rh_t = rh_f + rh_x; \
             {{rh_t, rh_c + if(Kernel.abs(rh_f) >= Kernel.abs(rh_x), do: (rh_f - rh_t) + rh_x, else: (rh_x - rh_t) + rh_f)}} end))"
        ),
        CoreCall::Sum { .. } => format!("Enum.sum({recv})"),
        CoreCall::Extreme { max, .. } => format!("Enum.{}({recv}, fn -> nil end)", if *max { "max" } else { "min" }),
        CoreCall::Take { count: n, .. } => format!("Enum.take({recv}, {})", count(n)),
        CoreCall::TakeLast { count: n, .. } => format!("Enum.take({recv}, -{})", count(n)),
        CoreCall::Drop { count: n, .. } => format!("Enum.drop({recv}, {})", count(n)),
        CoreCall::Difference { other, .. } => format!("(fn rh_a, rh_b -> Enum.reject(rh_a, &(&1 in rh_b)) end).({recv}, {})", emit_expr(other)),
        CoreCall::Intersect { other, .. } => {
            format!("(fn rh_a, rh_b -> Enum.uniq(Enum.filter(rh_a, &(&1 in rh_b))) end).({recv}, {})", emit_expr(other))
        }
        CoreCall::Union { other, .. } => format!("Enum.uniq({recv} ++ {})", emit_expr(other)),
        CoreCall::Abs { .. } => format!("Kernel.abs({recv})"),
        _ => return None,
    })
}
