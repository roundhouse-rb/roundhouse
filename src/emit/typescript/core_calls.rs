//! How TypeScript writes the calls of `emit::shared::core_calls` that its emitter's own arms do not.

use super::expr::{body_has_async_send, gsub_pattern_and_method, js_expr};
use super::js_ast::{Js, JsExpr};
use crate::build_target::BuildTarget;
use crate::emit::shared::core_calls::{CoreCall, Pattern, Replacement, rendered};
use crate::expr::{Expr, ExprNode};

/// `(<function>)(<args>)`: the function's text is fixed, so each argument is read once and may await.
fn apply(e: &Expr, function: &str, args: Vec<Js>) -> Js {
    Js::call(e.span, Js::synth(JsExpr::Raw(format!("({function})"))), args)
}

fn sliced(e: &Expr, recv: &Expr, count: &Expr, slice: &str) -> Js {
    let function = format!("(__a, __n) => {{ if (__n < 0) throw new Error(\"negative array size (or size too big)\"); return {slice}; }}");
    apply(e, &function, vec![js_expr(recv), js_expr(count)])
}

pub(super) fn emit(e: &Expr) -> Option<Js> {
    let call = rendered(BuildTarget::Typescript, e)?;
    let ExprNode::Send { recv: Some(r), block, .. } = &*e.node else { return None };
    Some(match &call {
        CoreCall::Append { elem: None, items, .. } => {
            let text = items.iter().map(js_expr).reduce(|a, b| Js::binary(e.span, "+", a, b))?;
            Js::new(e.span, JsExpr::Assign { target: js_expr(r), op: "+=", value: text })
        }
        CoreCall::Append { items, .. } => {
            items.iter().fold(js_expr(r), |list, item| apply(e, "(__a, __x) => { __a.push(__x); return __a; }", vec![list, js_expr(item)]))
        }
        CoreCall::ReadOrNil { index, .. } => {
            apply(e, "(__a, __i) => __a[__i < 0 ? __i + __a.length : __i]", vec![js_expr(r), js_expr(index)])
        }
        CoreCall::Replace(replace) => {
            let (pattern, name) = match &replace.pattern {
                Pattern::Str(p) | Pattern::Regex(p) if replace.all => gsub_pattern_and_method(p),
                Pattern::Str(p) | Pattern::Regex(p) => (js_expr(p), "replace"),
            };
            let template = replace.text().map(|t| t.replace('$', "$$")).or_else(|| {
                replace.template(
                    |t| t.replace('$', "$$"),
                    |n, digit_next| match n {
                        0 => "$&".to_string(),
                        // Two digits: JavaScript reads `$12` as the twelfth group.
                        _ if digit_next => format!("$0{n}"),
                        _ => format!("${n}"),
                    },
                    |n| format!("$<{n}>"),
                )
            });
            match (template, &replace.with) {
                (Some(t), _) => Js::method_call(e.span, js_expr(r), name, vec![pattern, Js::str(e.span, t)]),
                // Not passed as it is: JavaScript reads `$&` in a replacement.
                (None, Replacement::Value(v)) => {
                    apply(e, &format!("(__s, __p, __w) => __s.{name}(__p, () => __w)"), vec![js_expr(r), pattern, js_expr(v)])
                }
                _ => return None,
            }
        }
        // By code point: JavaScript's `<` orders UTF-16 units, where Ruby orders bytes.
        CoreCall::Compare { other, .. } => apply(
            e,
            "(__a, __b) => { const __x = [...__a], __y = [...__b]; for (let __i = 0; __i < __x.length && __i < __y.length; __i++) { const __d = __x[__i].codePointAt(0)! - __y[__i].codePointAt(0)!; if (__d !== 0) return Math.sign(__d); } return Math.sign(__x.length - __y.length); }",
            vec![js_expr(r), js_expr(other)],
        ),
        CoreCall::Sum { .. } => apply(
            e,
            "__a => { let __f = 0, __c = 0; for (const __x of __a) { const __t = __f + __x; __c += Math.abs(__f) >= Math.abs(__x) ? (__f - __t) + __x : (__x - __t) + __f; __f = __t; } return Number.isFinite(__f) ? __f + __c : __f; }",
            vec![js_expr(r)],
        ),
        CoreCall::Take { count, .. } => sliced(e, r, count, "__a.slice(0, __n)"),
        CoreCall::TakeLast { count, .. } => sliced(e, r, count, "__a.slice(Math.max(__a.length - __n, 0))"),
        CoreCall::Drop { count, .. } => sliced(e, r, count, "__a.slice(__n)"),
        CoreCall::HashMap { block: b, .. } => {
            if body_has_async_send(b.body) {
                return Some(Js::synth(JsExpr::Raw(crate::emit::diagnostics::report_unsupported(e.span, "typescript", "Hash#map", "a block that awaits"))));
            }
            apply(e, "(__h, __f) => Object.entries(__h).map(([__k, __v]) => __f(__k, __v))", vec![js_expr(r), js_expr(block.as_ref()?)])
        }
        _ => return None,
    })
}
