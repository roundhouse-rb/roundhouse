//! How Go writes the calls of `emit::shared::core_calls`.

use super::expr::{EmitCtx, emit_expr_as_value, emit_literal};
use super::library::sanitize;
use super::ty::{go_ty_stub, go_zero_value};
use crate::build_target::BuildTarget;
use crate::emit::shared::core_calls::{Block, CoreCall, Pattern, Replace, Replacement, block_value, is_empty_literal, literal_count, rendered};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ty::Ty;

fn quoted(text: &str) -> String {
    emit_literal(&Literal::Str { value: text.to_string() })
}

fn count(ctx: &EmitCtx, n: &Expr) -> String {
    match literal_count(n) {
        Some(n) => n.to_string(),
        None => format!(
            "func(__n int64) int64 {{ if __n < 0 {{ panic(\"negative array size (or size too big)\") }}; return __n }}({})",
            emit_expr_as_value(ctx, n)
        ),
    }
}

fn function(ctx: &EmitCtx, block: &Block, param: &str, result: &str, value: impl Fn(String) -> String) -> String {
    let scope = ctx.enter_scope();
    block.params.iter().for_each(|p| scope.declare_param(p.as_str()));
    let names: Vec<String> = block.params.iter().map(|p| sanitize(p.as_str())).collect();
    format!("func({} {param}) {result} {{ return {} }}", names.join(", "), value(emit_expr_as_value(&scope, block.body)))
}

fn replace(ctx: &EmitCtx, recv: &str, call: &Replace) -> String {
    match &call.pattern {
        Pattern::Str(needle) => {
            let with = match (&call.with, call.text()) {
                (_, Some(text)) => quoted(&text),
                (Replacement::Value(v), _) => emit_expr_as_value(ctx, v),
                _ => unreachable!("support refuses a needle's match that is not known"),
            };
            let needle = emit_expr_as_value(ctx, needle);
            if call.all { format!("strings.ReplaceAll({recv}, {needle}, {with})") } else { format!("strings.Replace({recv}, {needle}, {with}, 1)") }
        }
        Pattern::Regex(pattern) => {
            let pattern = emit_expr_as_value(ctx, pattern);
            let template = call.template(|t| t.replace('$', "$$"), |n, _| format!("${{{n}}}"), |n| format!("${{{n}}}"));
            let with = match (&template, &call.with) {
                (Some(t), _) => quoted(t),
                (None, Replacement::Value(v)) => emit_expr_as_value(ctx, v),
                (None, _) => unreachable!("a pattern's template is written from its pieces"),
            };
            if call.all {
                let name = if template.is_some() { "ReplaceAllString" } else { "ReplaceAllLiteralString" };
                return format!("{pattern}.{name}({recv}, {with})");
            }
            let written = if template.is_some() { "string(__re.ExpandString(nil, __w, __s, __m))" } else { "__w" };
            // Go's regexp has no replace of the first match alone.
            format!(
                "func(__re *regexp.Regexp, __s string, __w string) string {{ __m := __re.FindStringSubmatchIndex(__s); if __m == nil {{ return __s }}; return __s[:__m[0]] + {written} + __s[__m[1]:] }}({pattern}, {recv}, {with})"
            )
        }
    }
}

pub(super) fn emit(ctx: &EmitCtx, e: &Expr) -> Option<String> {
    let call = rendered(BuildTarget::Go, e)?;
    let ExprNode::Send { recv: Some(r), .. } = &*e.node else { return None };
    let ty = |elem: &Ty| go_ty_stub(Some(elem));
    let operand = |e: &Expr, elem: &Ty| if is_empty_literal(e) { format!("[]{}{{}}", ty(elem)) } else { emit_expr_as_value(ctx, e) };
    let recv = match &call {
        CoreCall::Concat { elem, .. } | CoreCall::Union { elem, .. } => operand(r, elem),
        _ => emit_expr_as_value(ctx, r),
    };
    let copy = |elem: &Ty| format!("append([]{}{{}}, {recv}...)", ty(elem));
    Some(match &call {
        CoreCall::Append { elem: None, items, .. } => {
            let appends: String = items.iter().map(|i| format!("{recv} = {recv} + {}; ", emit_expr_as_value(ctx, i))).collect();
            format!("func() string {{ {appends}return {recv} }}()")
        }
        CoreCall::Append { items, elem: Some(elem), .. } => {
            let appends: String = items.iter().map(|i| format!("{recv} = append({recv}, {}); ", emit_expr_as_value(ctx, i))).collect();
            format!("func() []{} {{ {appends}return {recv} }}()", ty(elem))
        }
        CoreCall::ReadOrNil { elem, index, hash } => {
            let result = go_ty_stub(e.ty.as_ref());
            let zero = go_zero_value(&result);
            let index = emit_expr_as_value(ctx, index);
            if *hash {
                format!("func() {result} {{ if __v, __ok := {recv}[{index}]; __ok {{ return __v }}; return {zero} }}()")
            } else {
                format!(
                    "func(__a []{}, __i int64) {result} {{ if __i < 0 {{ __i += int64(len(__a)) }}; if __i < 0 || __i >= int64(len(__a)) {{ return {zero} }}; return __a[__i] }}({recv}, {index})",
                    ty(elem)
                )
            }
        }
        CoreCall::Sort { elem } => format!("func() []{} {{ __v := {}; slices.Sort(__v); return __v }}()", ty(elem), copy(elem)),
        CoreCall::SortWith { elem, block } => format!(
            "func() []{t} {{ __v := {}; slices.SortFunc(__v, {}); return __v }}()",
            copy(elem),
            function(ctx, block, &ty(elem), "int", |v| format!("int({v})")),
            t = ty(elem)
        ),
        CoreCall::SortBy { elem, block } => {
            let key = function(ctx, block, &ty(elem), &go_ty_stub(block_value(block.body).ty.as_ref()), |v| v);
            format!(
                "func() []{t} {{ __v := {}; __key := {key}; slices.SortFunc(__v, func(__x, __y {t}) int {{ return cmp.Compare(__key(__x), __key(__y)) }}); return __v }}()",
                copy(elem),
                t = ty(elem)
            )
        }
        CoreCall::Repeat { elem: None, times } => format!("strings.Repeat({recv}, int({}))", emit_expr_as_value(ctx, times)),
        CoreCall::Repeat { elem: Some(elem), times } => format!("slices.Repeat([]{}({recv}), int({}))", ty(elem), emit_expr_as_value(ctx, times)),
        CoreCall::Replace(call) => replace(ctx, &recv, call),
        CoreCall::Compare { other, .. } => format!("int64(cmp.Compare({recv}, {}))", emit_expr_as_value(ctx, other)),
        CoreCall::Power { float: true, exponent } => format!("math.Pow(float64({recv}), float64({}))", emit_expr_as_value(ctx, exponent)),
        // Checked: Go wraps an overflow, where Ruby's Integer grows.
        CoreCall::Power { exponent, .. } => format!(
            "func(__b, __e int64) int64 {{ if __e < 0 {{ panic(\"negative exponent\") }}; __r := int64(1); for ; __e > 0; __e-- {{ __n := __r * __b; \
             if __b != 0 && __n/__b != __r {{ panic(\"Integer overflow\") }}; __r = __n }}; return __r }}({recv}, {})",
            emit_expr_as_value(ctx, exponent)
        ),
        CoreCall::Sum { elem: Ty::Float } => format!(
            "func(__a []float64) float64 {{ __f, __c := 0.0, 0.0; for _, __x := range __a {{ __t := __f + __x; \
             if math.Abs(__f) >= math.Abs(__x) {{ __c += (__f - __t) + __x }} else {{ __c += (__x - __t) + __f }}; __f = __t }}; \
             if math.IsInf(__f, 0) || math.IsNaN(__f) {{ return __f }}; return __f + __c }}({recv})"
        ),
        CoreCall::Sum { .. } => format!("func(__a []int64) int64 {{ var __s int64; for _, __x := range __a {{ __s += __x }}; return __s }}({recv})"),
        CoreCall::Extreme { max, elem, .. } => {
            let result = go_ty_stub(e.ty.as_ref());
            let name = if *max { "Max" } else { "Min" };
            format!(
                "func(__a []{}) {result} {{ if len(__a) == 0 {{ return {} }}; return slices.{name}(__a) }}({recv})",
                ty(elem),
                go_zero_value(&result)
            )
        }
        CoreCall::Take { elem, count: n } => {
            format!("func(__a []{t}, __n int64) []{t} {{ return append([]{t}{{}}, __a[:min(__n, int64(len(__a)))]...) }}({recv}, {})", count(ctx, n), t = ty(elem))
        }
        CoreCall::Drop { elem, count: n } => {
            format!("func(__a []{t}, __n int64) []{t} {{ return append([]{t}{{}}, __a[min(__n, int64(len(__a))):]...) }}({recv}, {})", count(ctx, n), t = ty(elem))
        }
        CoreCall::TakeLast { elem, count: n } => format!(
            "func(__a []{t}, __n int64) []{t} {{ return append([]{t}{{}}, __a[max(int64(len(__a))-__n, 0):]...) }}({recv}, {})",
            count(ctx, n),
            t = ty(elem)
        ),
        CoreCall::Concat { elem, other } => format!("append({}, {}...)", copy(elem), operand(other, elem)),
        CoreCall::Difference { elem, other } => format!(
            "func(__a, __b []{t}) []{t} {{ __v := []{t}{{}}; for _, __x := range __a {{ if !slices.Contains(__b, __x) {{ __v = append(__v, __x) }} }}; return __v }}({recv}, {})",
            operand(other, elem),
            t = ty(elem)
        ),
        CoreCall::Intersect { elem, other } | CoreCall::Union { elem, other } => {
            let both = matches!(call, CoreCall::Intersect { .. });
            let (from, keep) = if both { ("__a".to_string(), "slices.Contains(__b, __x) && ") } else { (format!("append(append([]{}{{}}, __a...), __b...)", ty(elem)), "") };
            format!(
                "func(__a, __b []{t}) []{t} {{ __v := []{t}{{}}; for _, __x := range {from} {{ if {keep}!slices.Contains(__v, __x) {{ __v = append(__v, __x) }} }}; return __v }}({recv}, {})",
                operand(other, elem),
                t = ty(elem)
            )
        }
        CoreCall::Abs { ty: Ty::Float } => format!("math.Abs({recv})"),
        CoreCall::Abs { .. } => format!("func(__n int64) int64 {{ if __n < 0 {{ return -__n }}; return __n }}({recv})"),
        _ => return None,
    })
}
