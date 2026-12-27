//! How Kotlin writes the calls of `emit::shared::core_calls`.

use super::expr::{emit_expr, emit_lambda, emit_literal};
use super::naming::camel;
use super::ty::kotlin_ty;
use crate::build_target::BuildTarget;
use crate::emit::shared::core_calls::{CoreCall, Pattern, Replace, Replacement, block_value, is_compound, is_empty_literal, is_text, literal_count, rendered};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ty::Ty;

/// Not `compareTo`: it orders UTF-16 units, where Ruby orders bytes.
const BYTE_ORDER: &str = "java.util.Arrays.compareUnsigned(__x.toByteArray(), __y.toByteArray())";

fn quoted(text: &str) -> String {
    emit_literal(&Literal::Str { value: text.to_string() })
}

fn receiver(e: &Expr) -> String {
    let text = emit_expr(e);
    if is_compound(e) { format!("({text})") } else { text }
}

fn count(n: &Expr) -> String {
    literal_count(n).map_or_else(|| format!("({}).toInt()", emit_expr(n)), |n| n.to_string())
}

fn replace(recv: &str, call: &Replace) -> String {
    match &call.pattern {
        Pattern::Str(needle) => {
            let with = match (&call.with, call.text()) {
                (_, Some(text)) => quoted(&text),
                (Replacement::Value(v), _) => emit_expr(v),
                _ => unreachable!("support refuses a needle's match that is not known"),
            };
            let name = if call.all { "replace" } else { "replaceFirst" };
            format!("({recv}).{name}({}, {with})", emit_expr(needle))
        }
        Pattern::Regex(pattern) => {
            let template = call.template(|t| t.replace('\\', "\\\\").replace('$', "\\$"), |n, digit_next| {
                // Not `$1` before a digit: Java reads as many as name a group. A backslash makes the digit text.
                format!("${n}{}", if digit_next { "\\" } else { "" })
            }, |n| format!("${{{n}}}"));
            let with = match (template, &call.with) {
                (Some(t), _) => quoted(&t),
                (None, Replacement::Value(v)) => format!("Regex.escapeReplacement({})", emit_expr(v)),
                (None, _) => unreachable!("a pattern's template is written from its pieces"),
            };
            let name = if call.all { "replace" } else { "replaceFirst" };
            format!("{}.{name}({recv}, {with})", emit_expr(pattern))
        }
    }
}

pub(super) fn emit(e: &Expr) -> Option<String> {
    let call = rendered(BuildTarget::Kotlin, e)?;
    let ExprNode::Send { recv: Some(r), .. } = &*e.node else { return None };
    let elem = |list: &Expr| elem_ty(if is_empty_literal(list) { r } else { list });
    let other = |o: &Expr| if is_empty_literal(o) { format!("mutableListOf<{}>()", elem(o)) } else { receiver(o) };
    let recv = match &call {
        CoreCall::Concat { other: o, .. } | CoreCall::Union { other: o, .. } if is_empty_literal(r) => format!("mutableListOf<{}>()", elem_ty(o)),
        _ => receiver(r),
    };
    Some(match &call {
        CoreCall::Append { elem: None, items, .. } => {
            let appends: String = items.iter().map(|i| format!("{recv} += {}; ", emit_expr(i))).collect();
            format!("run {{ {appends}{recv} }}")
        }
        CoreCall::Append { items, .. } => {
            let appends: Vec<String> = items.iter().map(|i| format!("__a.add({})", emit_expr(i))).collect();
            format!("{recv}.also {{ __a -> {} }}", appends.join("; "))
        }
        // Cast: a Hash literal is a `Map<String, Any?>` here, whatever its values are.
        CoreCall::ReadOrNil { elem, index, hash: true } => format!("({recv}[{}] as {}?)", emit_expr(index), kotlin_ty(elem)),
        CoreCall::ReadOrNil { index, .. } => format!(
            "{recv}.let {{ __a -> ({}).toInt().let {{ __i -> __a.getOrNull(if (__i < 0) __i + __a.size else __i) }} }}",
            emit_expr(index)
        ),
        CoreCall::Sort { elem } if is_text(elem) => format!("{recv}.sortedWith {{ __x, __y -> {BYTE_ORDER} }}.toMutableList()"),
        CoreCall::Sort { .. } => format!("{recv}.sorted().toMutableList()"),
        CoreCall::SortWith { block, .. } => {
            let order = emit_lambda(block.params, block.body, false);
            format!("{recv}.let {{ __l -> val __order: ({t}, {t}) -> Long = {order}; __l.sortedWith {{ __x, __y -> __order(__x, __y).compareTo(0L) }} }}.toMutableList()", t = elem_ty(r))
        }
        CoreCall::SortBy { block, .. } => {
            let key = emit_lambda(block.params, block.body, false);
            if block_value(block.body).ty.as_ref().is_some_and(is_text) {
                format!("{recv}.let {{ __l -> val __key: ({}) -> String = {key}; __l.sortedWith {{ __p, __q -> val __x = __key(__p); val __y = __key(__q); {BYTE_ORDER} }} }}.toMutableList()", elem_ty(r))
            } else {
                format!("{recv}.sortedBy {key}.toMutableList()")
            }
        }
        CoreCall::Join { sep, .. } => {
            format!("{recv}.joinToString({}) {{ it?.toString() ?: \"\" }}", sep.map_or_else(|| "\"\"".to_string(), emit_expr))
        }
        CoreCall::Repeat { elem: None, times } => format!("{recv}.repeat({})", count(times)),
        CoreCall::Repeat { times, .. } => format!("{recv}.let {{ __a -> List({}) {{ __a }}.flatten() }}.toMutableList()", count(times)),
        CoreCall::Replace(call) => replace(&recv, call),
        CoreCall::Compare { ty, other: o } if is_text(ty) => {
            format!("Integer.signum(java.util.Arrays.compareUnsigned({recv}.toByteArray(), {}.toByteArray())).toLong()", other(o))
        }
        CoreCall::Compare { other: o, .. } => format!("{recv}.compareTo({}).toLong()", emit_expr(o)),
        CoreCall::Power { float: true, exponent } => format!("Math.pow({recv}.toDouble(), ({}).toDouble())", emit_expr(exponent)),
        CoreCall::Power { exponent, .. } => {
            format!("java.math.BigInteger.valueOf({recv}).pow(({}).toInt()).longValueExact()", emit_expr(exponent))
        }
        CoreCall::Compact => format!("{recv}.filterNotNull().toMutableList()"),
        CoreCall::Sum { elem: Ty::Float } => format!(
            "run {{ var __f = 0.0; var __c = 0.0; for (__x in {recv}) {{ val __t = __f + __x; \
             __c += if (kotlin.math.abs(__f) >= kotlin.math.abs(__x)) (__f - __t) + __x else (__x - __t) + __f; __f = __t }}; \
             if (__f.isFinite()) __f + __c else __f }}"
        ),
        CoreCall::Sum { .. } => format!("{recv}.sum()"),
        CoreCall::Extreme { max, elem, present } => {
            let name = if *max { "max" } else { "min" };
            let found = if is_text(elem) { format!("{recv}.{name}WithOrNull {{ __x, __y -> {BYTE_ORDER} }}") } else { format!("{recv}.{name}OrNull()") };
            if *present { format!("{found}!!") } else { found }
        }
        CoreCall::Take { count: n, .. } => format!("{recv}.take({}).toMutableList()", count(n)),
        CoreCall::TakeLast { count: n, .. } => format!("{recv}.takeLast({}).toMutableList()", count(n)),
        CoreCall::Drop { count: n, .. } => format!("{recv}.drop({}).toMutableList()", count(n)),
        CoreCall::Filter { keep, block, .. } => {
            let name = if *keep { "filter" } else { "filterNot" };
            format!("{recv}.{name} {}.toMutableList()", emit_lambda(block.params, block.body, false))
        }
        // Cast: the literal is a `Map<String, Any?>`, whatever its values are.
        CoreCall::HashMap { value, block, .. } => {
            let (k, v) = (camel(block.params[0].as_str()), camel(block.params[1].as_str()));
            format!("{recv}.map {{ ({k}, __v) -> val {v} = __v as {}; {} }}.toMutableList()", kotlin_ty(value), emit_expr(block.body))
        }
        CoreCall::Concat { other: o, .. } => format!("({recv} + {}).toMutableList()", other(o)),
        CoreCall::Difference { other: o, .. } => format!("({recv} - {}.toSet()).toMutableList()", other(o)),
        CoreCall::Intersect { other: o, .. } => format!("{recv}.intersect({}.toSet()).toMutableList()", other(o)),
        CoreCall::Union { other: o, .. } => format!("{recv}.union({}).toMutableList()", other(o)),
        _ => return None,
    })
}

fn elem_ty(list: &Expr) -> String {
    match list.ty.as_ref() {
        Some(Ty::Array { elem }) => kotlin_ty(elem),
        _ => "Any?".to_string(),
    }
}
