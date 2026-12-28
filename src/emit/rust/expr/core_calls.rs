//! How Rust writes the calls of `emit::shared::core_calls`.

use super::literal::emit_literal;
use super::util::sanitize_ident;
use super::{emit_expr, emit_send_recv};
use crate::build_target::BuildTarget;
use crate::emit::rust::ty::rust_ty;
use crate::emit::shared::core_calls::{Block, CoreCall, Pattern, Replace, Replacement, block_value, is_text, literal_count, rendered};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ty::Ty;

fn quoted(text: &str) -> String {
    emit_literal(&Literal::Str { value: text.to_string() })
}

fn owned_ty(elem: &Ty) -> String {
    if is_text(elem) { "String".to_string() } else { rust_ty(elem) }
}

/// The elements, owned. Not `cloned` for text: an Array literal of Strings holds `&str` here.
fn items(recv: &str, elem: &Ty) -> String {
    if is_text(elem) { format!("{recv}.iter().map(|__x| __x.to_string())") } else { format!("{recv}.iter().cloned()") }
}

fn list(recv: &str, elem: &Ty) -> String {
    format!("{}.collect::<Vec<{}>>()", items(recv, elem), owned_ty(elem))
}

fn count(n: &Expr) -> String {
    match literal_count(n) {
        Some(n) => format!("{n}_usize"),
        None => format!("usize::try_from({}).expect(\"negative array size (or size too big)\")", emit_expr(n)),
    }
}

/// Negative counts raise a rescuable ArgumentError. A positive count
/// larger than usize on a narrow target saturates at the largest index.
fn array_count(method: &str, n: &Expr) -> String {
    if let Some(size) = literal_count(n).filter(|n| *n <= u32::MAX as i64) {
        return format!("{size}_usize");
    }
    let message = match method {
        "take" => "attempt to take negative size",
        "drop" => "attempt to drop negative size",
        _ => "negative array size",
    };
    format!(
        "{{ let __count: i64 = {}; \
         if __count < 0 {{ crate::errors_ext::raise_msg(crate::errors_ext::ArgumentError, {message:?}.into()); }} \
         usize::try_from(__count).unwrap_or(usize::MAX) }}",
        emit_expr(n)
    )
}

/// The block over owned parameters, as Ruby hands them.
fn closure(block: &Block, body: String) -> String {
    let names: Vec<String> = block.params.iter().map(|p| sanitize_ident(p.as_str())).collect();
    let owned: String = names.iter().map(|n| format!("#[allow(unused_mut, unused_variables)] let mut {n} = {n}.clone(); ")).collect();
    format!("|{}| {{ {owned}{body} }}", names.join(", "))
}

fn str_ref(e: &Expr) -> String {
    match &*e.node {
        ExprNode::Lit { .. } => emit_expr(e),
        _ => format!("&*({})", emit_expr(e)),
    }
}

fn replace(recv: &str, call: &Replace) -> String {
    match &call.pattern {
        Pattern::Str(needle) => {
            let with = match (&call.with, call.text()) {
                (_, Some(text)) => quoted(&text),
                (Replacement::Value(v), _) => str_ref(v),
                _ => unreachable!("support refuses a needle's match that is not known"),
            };
            let (name, limit) = if call.all { ("replace", "") } else { ("replacen", ", 1") };
            format!("{recv}.{name}({}, {with}{limit})", str_ref(needle))
        }
        Pattern::Regex(pattern) => {
            let template = call.template(|t| t.replace('$', "$$"), |n, _| format!("${{{n}}}"), |n| format!("${{{n}}}"));
            let with = match (template, &call.with) {
                (Some(t), _) => quoted(&t),
                (None, Replacement::Value(v)) => format!("regex::NoExpand({})", str_ref(v)),
                (None, _) => unreachable!("a pattern's template is written from its pieces"),
            };
            let name = if call.all { "replace_all" } else { "replace" };
            format!("{}.{name}(&{recv}, {with}).into_owned()", emit_expr(pattern))
        }
    }
}

pub(super) fn emit(e: &Expr) -> Option<String> {
    let call = rendered(BuildTarget::Rust, e)?;
    let ExprNode::Send { recv: Some(r), method, .. } = &*e.node else { return None };
    let recv = emit_send_recv(r);
    let text = match &call {
        CoreCall::Append { elem: None, items, .. } => {
            let appends: String = items.iter().map(|i| format!("{recv}.push_str({}); ", str_ref(i))).collect();
            format!("{{ {appends}{recv}.clone() }}")
        }
        CoreCall::Append { root, items, elem: Some(elem) } => {
            // Declared `mut` where it is a parameter.
            if let ExprNode::Var { name, .. } = &*root.node {
                super::mark_iter_mut_param(name.as_str());
            }
            let item = |i: &Expr| if is_text(elem) { format!("({}).to_string()", emit_expr(i)) } else { emit_expr(i) };
            let appends: String = items.iter().map(|i| format!("{recv}.push({}); ", item(i))).collect();
            format!("{{ {appends}{recv}.clone() }}")
        }
        CoreCall::ReadOrNil { elem, index, hash } => {
            let owned = if is_text(elem) { ".map(|__x| __x.to_string())" } else { ".cloned()" };
            if *hash {
                let key = if index.ty.as_ref().is_some_and(is_text) { str_ref(index) } else { format!("&({})", emit_expr(index)) };
                format!("{recv}.get({key}){owned}")
            } else {
                format!(
                    "{{ let __v = &{recv}; let __i: i64 = {}; usize::try_from(if __i < 0 {{ __i + __v.len() as i64 }} else {{ __i }}).ok().and_then(|__i| __v.get(__i)){owned} }}",
                    emit_expr(index)
                )
            }
        }
        CoreCall::Sort { elem } => {
            let sort = if matches!(elem, Ty::Float) {
                "__v.sort_by(|__x, __y| __x.partial_cmp(__y).expect(\"comparison of Float with Float failed\"))"
            } else {
                "__v.sort()"
            };
            format!("{{ let mut __v = {}; {sort}; __v }}", list(&recv, elem))
        }
        CoreCall::SortWith { elem, block } => {
            let order = closure(block, format!("let __order: i64 = {}; __order.cmp(&0)", emit_expr(block.body)));
            format!("{{ let mut __v = {}; __v.sort_by({order}); __v }}", list(&recv, elem))
        }
        CoreCall::SortBy { elem, block } => {
            let key_ty = block_value(block.body).ty.as_ref();
            let body = emit_expr(block.body);
            let float = matches!(key_ty, Some(Ty::Float));
            let body = if key_ty.is_some_and(is_text) { format!("({body}).to_string()") } else { body };
            let key = closure(block, body);
            if float {
                format!(
                    "{{ let __key = {}; let mut __v = {}; __v.sort_by(|__x, __y| __key(__x).partial_cmp(&__key(__y)).expect(\"comparison of Float with Float failed\")); __v }}",
                    key.replacen(&format!("|{}|", sanitize_ident(block.params[0].as_str())), &format!("|{}: &{}| -> f64", sanitize_ident(block.params[0].as_str()), owned_ty(elem)), 1),
                    list(&recv, elem)
                )
            } else {
                format!("{{ let mut __v = {}; __v.sort_by_cached_key({key}); __v }}", list(&recv, elem))
            }
        }
        CoreCall::Repeat { elem: None, times } => format!("{recv}.repeat({})", count(times)),
        CoreCall::Repeat { elem: Some(elem), times } => format!(
            "{{ let __v = {}; std::iter::repeat_n(__v, {}).flatten().collect::<Vec<{}>>() }}",
            list(&recv, elem),
            count(times),
            owned_ty(elem)
        ),
        CoreCall::Replace(call) => replace(&recv, call),
        CoreCall::Compare { ty, other } if is_text(ty) => format!("((&*{recv}).cmp({}) as i64)", str_ref(other)),
        CoreCall::Compare { other, .. } => format!("({recv}.cmp(&({})) as i64)", emit_expr(other)),
        CoreCall::Power { float: true, exponent } => format!("f64::powf({recv} as f64, ({}) as f64)", emit_expr(exponent)),
        // Checked: a release build wraps an overflow, where Ruby's Integer grows.
        CoreCall::Power { exponent, .. } => format!(
            "i64::checked_pow({recv}, u32::try_from({}).expect(\"negative exponent\")).expect(\"Integer overflow\")",
            emit_expr(exponent)
        ),
        CoreCall::Sum { elem: Ty::Float } => format!(
            "{{ let (mut __f, mut __c) = (0.0_f64, 0.0_f64); for &__x in {recv}.iter() {{ let __t = __f + __x; \
             __c += if f64::abs(__f) >= f64::abs(__x) {{ (__f - __t) + __x }} else {{ (__x - __t) + __f }}; __f = __t; }} \
             if __f.is_finite() {{ __f + __c }} else {{ __f }} }}"
        ),
        CoreCall::Sum { .. } => format!("{recv}.iter().sum::<i64>()"),
        CoreCall::Extreme { max, elem, present } => {
            let name = if *max { "max" } else { "min" };
            let found = if matches!(elem, Ty::Float) { format!("{}.reduce(f64::{name})", items(&recv, elem)) } else { format!("{}.{name}()", items(&recv, elem)) };
            if *present { format!("{found}.unwrap()") } else { found }
        }
        CoreCall::Take { elem, count: n } | CoreCall::Drop { elem, count: n } | CoreCall::TakeLast { elem, count: n } => {
            let count = array_count(method.as_str(), n);
            // Reading a local is side-effect free. Its argument can append
            // to it, so defer borrowing until the count has been evaluated.
            // A computed receiver must still run once, before the count.
            let setup = if matches!(&*r.node, ExprNode::Var { .. }) {
                format!("let __n = {count}; let __v = &({recv});")
            } else {
                format!("let __v = &({recv}); let __n = {count};")
            };
            let window = match &call {
                CoreCall::TakeLast { .. } => "&__v[__v.len().saturating_sub(__n)..]",
                CoreCall::Take { .. } => "&__v[..__n.min(__v.len())]",
                _ => "&__v[__n.min(__v.len())..]",
            };
            format!("{{ {setup} let __window = {window}; {} }}", list("__window", elem))
        }
        CoreCall::Filter { elem, keep, block } => {
            let body = emit_expr(block.body);
            let body = if *keep { body } else { format!("!({body})") };
            format!("{}.filter({}).collect::<Vec<{}>>()", items(&recv, elem), closure(block, body), owned_ty(elem))
        }
        CoreCall::Concat { elem, other } => {
            format!("{}.chain({}).collect::<Vec<{}>>()", items(&recv, elem), items(&format!("({})", emit_expr(other)), elem), owned_ty(elem))
        }
        CoreCall::Difference { elem, other } => format!(
            "{{ let __a = {}; let __b = {}; __a.into_iter().filter(|__x| !__b.contains(__x)).collect::<Vec<{}>>() }}",
            list(&recv, elem),
            list(&format!("({})", emit_expr(other)), elem),
            owned_ty(elem)
        ),
        CoreCall::Intersect { elem, other } | CoreCall::Union { elem, other } => {
            let other = list(&format!("({})", emit_expr(other)), elem);
            let from = list(&recv, elem);
            let (all, keep) = if matches!(call, CoreCall::Intersect { .. }) { ("__a", "__b.contains(&__x) && ") } else { ("__a.into_iter().chain(__b)", "") };
            format!(
                "{{ let __a = {from}; let __b = {other}; let mut __v: Vec<{}> = Vec::new(); for __x in {all} {{ if {keep}!__v.contains(&__x) {{ __v.push(__x); }} }} __v }}",
                owned_ty(elem)
            )
        }
        CoreCall::Abs { .. } => format!("f64::abs({recv})"),
        _ => return None,
    };
    // A statement that starts with a block ends at its brace: `{ … }[0]` and `{ … } + 1` are two.
    Some(if text.starts_with('{') { format!("({text})") } else { text })
}
