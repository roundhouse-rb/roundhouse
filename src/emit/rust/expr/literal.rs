//! Container and literal emit — Hash, Array, Lambda/closure, String
//! interpolation, primitive Literal nodes. Each function takes the IR
//! sub-shape it owns and produces a self-contained Rust expression
//! string. Tail-position return-type coercion (the
//! `in_return_tail() && current_return_ty() == Hash<...>` peephole)
//! lives here because it's a property of the literal in tail position,
//! not of the surrounding emit.

use crate::expr::{Expr, ExprNode, InterpPart, Literal};

use super::util::indent;
use super::{
    coerce_arg_for_param_ty, current_return_ty, emit_expr, in_return_tail,
};

/// Emit a Hash literal as `std::collections::HashMap::from([(k, v), ...])`.
/// Empty literals become `HashMap::new()`. Heterogeneous-value tuples
/// get `.to_string()` coercion to keep type unification happy when the
/// surrounding map is String-typed.
pub(super) fn emit_hash(entries: &[(Expr, Expr)], literal: &Expr) -> String {
    use crate::ty::Ty;

    // The destination may be wider than the literal, e.g. Hash[String, T?]
    // for a body containing only T. Outside a return, keep the inferred
    // storage type for generic fields such as @items = {"x" => nil}.
    let declared = in_return_tail().then(current_return_ty).flatten();
    let destination = declared.as_ref().map(Ty::peel_nilable).filter(|ty| matches!(ty, Ty::Hash { .. }));
    if let Some(ty @ Ty::Hash { .. }) = destination.or(literal.ty.as_ref())
        && ty.contains_class_param()
    {
        return super::send::generic_value(literal, ty);
    }
    let return_hash_kv = match declared {
        Some(Ty::Hash { key, value }) => Some((std::sync::Arc::unwrap_or_clone(key), std::sync::Arc::unwrap_or_clone(value))),
        _ => None,
    };
    render_hash(entries, return_hash_kv)
}

pub(super) fn render_hash(
    entries: &[(Expr, Expr)],
    return_hash_kv: Option<(crate::ty::Ty, crate::ty::Ty)>,
) -> String {
    if entries.is_empty() {
        return "std::collections::HashMap::new()".to_string();
    }
    // Tuple-type unification: HashMap::from([(k, v), ...]) infers from
    // the first tuple; later tuples must share that type. Coerce
    // string-literal values to String when any sibling value is a
    // non-literal String-typed expression.
    let has_non_literal_str_value = entries.iter().any(|(_, v)| {
        !matches!(&*v.node, ExprNode::Lit { value: Literal::Str { .. } | Literal::Sym { .. } })
            && matches!(v.ty.as_ref(), Some(crate::ty::Ty::Str) | Some(crate::ty::Ty::Sym))
    });
    // Heterogeneous primitive-value detection. When entries mix a
    // string-typed value (Ty::Str / Sym) with a non-string primitive
    // (Ty::Int / Bool / Float), `HashMap::from([(k, v), ...])` infers
    // V from the first entry's type and rejects later entries — even
    // when callers will wrap the result in `.into_iter().map(...)
    // .collect()` to coerce K/V at the boundary, the inner array
    // literal must already type-unify. Render values as
    // `serde_json::Value::from(v)` and keys as `(k).to_string()` so
    // V uniforms to `Value` at the literal level and the produced
    // map is `HashMap<String, Value>` — the AR shape that
    // `Model::new(attrs)` / `Model::create(attrs)` callees expect.
    // Gated on all-string-typed keys (the typical Ruby hash literal
    // shape) so non-string-key maps aren't accidentally coerced.
    // Tail-position lit (return_hash_kv set) keeps its own coerce path.
    let any_str_value = entries
        .iter()
        .any(|(_, v)| matches!(v.ty.as_ref(), Some(crate::ty::Ty::Str | crate::ty::Ty::Sym)));
    let any_nonstr_primitive = entries.iter().any(|(_, v)| {
        matches!(
            v.ty.as_ref(),
            Some(crate::ty::Ty::Int | crate::ty::Ty::Bool | crate::ty::Ty::Float)
        )
    });
    let all_str_keys = entries
        .iter()
        .all(|(k, _)| matches!(k.ty.as_ref(), Some(crate::ty::Ty::Str | crate::ty::Ty::Sym)));
    // Not left as `None`: beside a bare value it is another type, and alone it has none.
    let any_nil = entries.iter().any(|(_, v)| matches!(&*v.node, ExprNode::Lit { value: Literal::Nil }));
    // Not only a String beside a number: `HashMap::from` takes no two types, `{ a: 1, b: { c: 2 } }` included
    let mut kinds: Vec<String> = Vec::new();
    for (_, v) in entries {
        if let Some(ty) = v.ty.as_ref().filter(|t| !matches!(t, crate::ty::Ty::Time) && super::util::is_plain_data(t)) {
            let kind = super::super::ty::rust_ty(ty);
            if !kinds.contains(&kind) {
                kinds.push(kind);
            }
        }
    }
    let is_heterogeneous = (any_str_value && any_nonstr_primitive || any_nil || kinds.len() > 1) && all_str_keys;
    if is_heterogeneous && return_hash_kv.is_none() {
        let pairs: Vec<String> = entries
            .iter()
            .map(|(k, v)| {
                let k_s = emit_expr(k);
                let v_s = super::send::into_value(v, &emit_expr);
                format!("(({k_s}).to_string(), {v_s})")
            })
            .collect();
        return format!("std::collections::HashMap::from([{}])", pairs.join(", "));
    }
    let pairs: Vec<String> = entries
        .iter()
        .map(|(k, v)| {
            let str_color_handled = super::has_str_coercion(v);
            let v_raw = emit_expr(v);
            let v_s = if let Some((_, ref v_ty)) = return_hash_kv {
                // Return-tail Hash storage: keys/values land in the
                // declared HashMap<K, V>, not at a callee param. Family
                // 4's `Str→&str` Borrow is wrong here — V is `String`
                // (owned), not `&str`. For Str-storage of an Ivar/Var/
                // Send (owned-String producers), emit `.clone()` and
                // strip any prior STR_BORROW bit so the value is
                // owned String at the storage slot. Other v_ty shapes
                // fall through to the param-position coerce.
                if super::util::is_option_ty(v_ty) && super::util::peel_nil(v_ty).is_stringish()
                    && matches!(v.ty, Some(crate::ty::Ty::Str | crate::ty::Ty::Sym))
                {
                    format!("Some(({v_raw}).to_string())")
                } else if let (ExprNode::Hash { entries, .. }, crate::ty::Ty::Hash { key, value }) = (&*v.node, v_ty) {
                    render_hash(entries, Some(((**key).clone(), (**value).clone())))
                } else if matches!(v_ty, crate::ty::Ty::Str | crate::ty::Ty::Sym)
                    && matches!(
                        &*v.node,
                        ExprNode::Ivar { .. } | ExprNode::Var { .. } | ExprNode::Send { .. }
                    )
                {
                    // Strip any leading `&(...)` Borrow coercion str_
                    // color applied (it expected an &str arg position),
                    // then clone for ownership at the storage slot.
                    let bare = if v.decisions & super::super::decide::bits::STR_BORROW != 0 {
                        // `&(raw)` ⇒ `raw`
                        v_raw
                            .strip_prefix("&(")
                            .and_then(|s| s.strip_suffix(")"))
                            .map(|s| s.to_string())
                            .unwrap_or(v_raw.clone())
                    } else {
                        v_raw.clone()
                    };
                    format!("{bare}.clone()")
                } else if matches!(v_ty, crate::ty::Ty::Str | crate::ty::Ty::Sym)
                    && matches!(&*v.node, ExprNode::Lit { value: Literal::Str { .. } | Literal::Sym { .. } })
                    && !str_color_handled
                {
                    // The key's spelling, for the same reason: a literal is `&str`, the slot an owned String
                    format!("{v_raw}.to_string()")
                } else {
                    coerce_arg_for_param_ty(v, v_ty)
                }
            } else if !str_color_handled
                && has_non_literal_str_value
                && matches!(&*v.node, ExprNode::Lit { value: Literal::Str { .. } | Literal::Sym { .. } })
            {
                format!("{v_raw}.to_string()")
            } else {
                v_raw
            };
            let k_raw = emit_expr(k);
            let k_s = if let Some((ref k_ty, _)) = return_hash_kv {
                match k_ty {
                    crate::ty::Ty::Str | crate::ty::Ty::Sym
                        if matches!(
                            &*k.node,
                            ExprNode::Lit { value: Literal::Str { .. } | Literal::Sym { .. } }
                        ) && !super::has_str_coercion(k) =>
                    {
                        format!("{k_raw}.to_string()")
                    }
                    _ => k_raw,
                }
            } else {
                k_raw
            };
            format!("({k_s}, {v_s})")
        })
        .collect();
    format!("std::collections::HashMap::from([{}])", pairs.join(", "))
}

/// Emit an Array literal as a `vec![...]` macro invocation. Tail-position
/// return-type coercion forces string-literal elements to `String` when
/// the function returns `Vec<String>` / `Vec<Sym>`.
pub(super) fn emit_array(elements: &[Expr], ty: Option<&crate::ty::Ty>) -> String {
    if let Some(crate::ty::Ty::Tuple { elems }) = ty
        && elems.len() == elements.len() && !elems.is_empty()
        && in_return_tail() && current_return_ty().as_ref() == ty
        && super::current_emit_ctx().is_some_and(|c| c.shared_relations)
    {
        return format!("({},)",elements.iter().map(emit_expr).collect::<Vec<_>>().join(", "));
    }
    let return_elem_ty: Option<crate::ty::Ty> = if in_return_tail() {
        match current_return_ty() {
            Some(crate::ty::Ty::Array { elem }) => Some(std::sync::Arc::unwrap_or_clone(elem)),
            _ => None,
        }
    } else {
        None
    };
    let inferred = match ty {
        Some(crate::ty::Ty::Array { elem }) => Some(elem.as_ref()),
        _ => None,
    };
    if let Some(elem) = return_elem_ty.as_ref().or(inferred)
        && super::util::is_option_of(elem, &crate::Ty::Int)
        && super::current_emit_ctx().is_some_and(|c| elements.iter().all(|e| c.bound_inputs.contains(&e.span)))
        && elements.iter().all(|e| e.ty.as_ref()==Some(elem) || e.ty==Some(crate::Ty::Int))
    {
        let items = elements.iter().map(|e| {
            let item = emit_expr(e);
            if e.ty == Some(crate::Ty::Int) { format!("Some({item})") } else { item }
        }).collect::<Vec<_>>();
        return format!("vec![{}]",items.join(", "));
    }
    if let Some(elem) = return_elem_ty.as_ref().or(inferred)
        && (elem.contains_class_param() || (*elem==crate::Ty::Str && !elements.is_empty()
            && super::current_emit_ctx().is_some_and(|c| elements.iter().all(|e| c.bound_inputs.contains(&e.span)))))
    {
        return emit_owned_array(elements, ty, elem);
    }
    render_array(elements, ty, return_elem_ty, &emit_expr)
}

/// Generic arguments own their strings, including inside nested arrays.
/// Share the normal array renderer for optional and mixed elements.
pub(super) fn emit_owned_array(elements: &[Expr], ty: Option<&crate::ty::Ty>, param: &crate::ty::Ty) -> String {
    // After conflicting bindings widen T to Value, nil is JSON null.
    // The literal's original optionality must not wrap it in Option.
    if super::super::ty::rust_value_shaped(param) {
        let items: Vec<_> = elements.iter().map(|e| super::send::into_value(e, &emit_expr)).collect();
        return format!("vec![{}]", items.join(", "));
    }
    // An explicit T? already wraps each argument in coerce_arg_for_param_ty.
    // A literal and a typed tuple can have different inferred types
    // while both emit into the same tuple storage.
    let pinned = (super::util::is_option_ty(param) || matches!(param, crate::ty::Ty::Tuple { .. }))
        .then(|| param.clone());
    render_array(elements, ty, pinned, &|e| super::send::generic_value(e, param))
}

fn render_array(
    elements: &[Expr],
    ty: Option<&crate::ty::Ty>,
    return_elem_ty: Option<crate::ty::Ty>,
    render: &dyn Fn(&Expr) -> String,
) -> String {
    // Not the bare elements: `vec!` takes one Rust type
    if return_elem_ty.is_none() && let Some(crate::ty::Ty::Array { elem }) = ty {
        if matches!(&**elem, crate::ty::Ty::Union { .. }) && super::super::ty::rust_value_shaped(elem) {
            let items: Vec<String> = elements.iter().map(|e| super::send::into_value(e, &emit_expr)).collect();
            return format!("vec![{}]", items.join(", "));
        }
        let is_nil = |e: &Expr| matches!(&*e.node, ExprNode::Lit { value: Literal::Nil });
        if super::util::is_option_ty(elem) && elements.iter().any(is_nil) {
            let items: Vec<String> = elements
                .iter()
                .map(|e| match e.ty.as_ref() {
                    _ if is_nil(e) => "None".to_string(),
                    Some(t) if super::util::is_option_ty(t) => emit_expr(e),
                    Some(t) if t.is_stringish() => format!("Some(({}).to_string())", emit_expr(e)),
                    _ => format!("Some({})", render(e)),
                })
                .collect();
            return format!("vec![{}]", items.join(", "));
        }
    }
    let coerce_to_string_elem = matches!(
        return_elem_ty.as_ref(),
        Some(crate::ty::Ty::Str | crate::ty::Ty::Sym)
    );
    // Ty::Record and Ty::Untyped both render as `serde_json::Value` at
    // the rust emit. A Vec of either reaches the function tail wanting
    // Value-shaped elements; route through coerce_arg_for_param_ty so
    // the Hash-literal-to-Value transform fires per element.
    let coerce_via_param_ty = matches!(
        return_elem_ty.as_ref(),
        Some(crate::ty::Ty::Untyped) | Some(crate::ty::Ty::Record { .. })
    );
    let parts: Vec<String> = elements
        .iter()
        .map(|e| {
            if coerce_via_param_ty {
                // Vec<Value> return — route each element through the
                // shared Family 3 / Hash-literal-to-Value transform so
                // HashMap literals and primitive elements emit as
                // `serde_json::Value` for the storage slot.
                if let Some(ty) = return_elem_ty.as_ref() {
                    return coerce_arg_for_param_ty(e, ty);
                }
            }
            let raw = render(e);
            if coerce_to_string_elem
                && matches!(
                    &*e.node,
                    ExprNode::Lit {
                        value: Literal::Str { .. } | Literal::Sym { .. }
                    }
                )
                && !super::has_str_coercion(e)
            {
                format!("{raw}.to_string()")
            } else {
                raw
            }
        })
        .collect();
    format!("vec![{}]", parts.join(", "))
}

/// Build a Rust closure literal `|params| body` from a Lambda IR
/// node. Single-line bodies inline; multi-line bodies wrap in
/// `{ ... }`. No type annotations on params — call-site inference
/// handles the cases we hit; explicit types come later when generic
/// Lambda usage forces them.
pub(super) fn emit_closure(params: &[crate::ident::Symbol], body: &Expr, strict: bool) -> String {
    let ps: Vec<String> = params.iter().map(|p| p.to_string()).collect();
    let body_s = if strict { super::emit_lambda_body(body) } else { emit_expr(body) };
    if body_s.contains('\n') {
        format!("|{}| {{\n{}\n}}", ps.join(", "), indent(&body_s, 1))
    } else {
        format!("|{}| {{ {body_s} }}", ps.join(", "))
    }
}

/// Append a block-as-closure to a `recv.method(...)` call. The block's
/// IR shape determines what gets spliced as the last arg:
///   - `Lambda { params, body }`: emit a closure literal `|p1,..| { body }`.
///   - `Var { name }`: emit the bare identifier — `&block` forwarding
///     idiom (issue #25 stage 2). The slot context (`Send.block:`)
///     signals "this Var is a Proc forward", so no new IR variant
///     is needed. The forwarded name matches the def-site closure
///     param (see `render_block_param_placeholder` in method.rs).
pub(super) fn attach_block(base: &str, block: &Expr) -> String {
    let closure = match &*block.node {
        ExprNode::Lambda { params, body, .. } => emit_closure(params, body, super::is_strict_lambda(block)),
        ExprNode::Var { name, .. } => name.as_str().to_string(),
        _ => crate::emit::diagnostics::report_unsupported(block.span, "rust", block.node.kind_str(), "block argument"),
    };
    if let Some(stripped) = base.strip_suffix("()") {
        format!("{stripped}({closure})")
    } else if let Some(stripped) = base.strip_suffix(')') {
        format!("{stripped}, {closure})")
    } else {
        format!("{base}({closure})")
    }
}

/// `is_a?` on a column whose Rust type is already that class. A
/// `serde_json` predicate does not exist on `Option<i64>` / `String`,
/// and `false` would reject every numeric value.
fn static_is_a(recv: &Expr, recv_s: &str, class_name: &str) -> Option<String> {
    use crate::ty::Ty;
    let ty = match &*recv.node {
        ExprNode::Ivar { name } => super::ivar_field_ty(name.as_str())?,
        _ => recv.ty.clone()?,
    };
    let optional = super::util::is_option_ty(&ty);
    let peeled = super::util::peel_nil(&ty);
    let present = if optional { format!("{recv_s}.is_some()") } else { "true".to_string() };
    let answer = match (peeled, class_name) {
        (Ty::Int, "Integer" | "Numeric") => Some(present),
        (Ty::Int, "Float" | "String") => Some("false".to_string()),
        (Ty::Float, "Numeric" | "Float") => Some(present),
        // `2.0.is_a?(Integer)` is false. `only_integer` uses this check.
        (Ty::Float, "Integer" | "String") => Some("false".to_string()),
        (Ty::Str | Ty::Sym, "String") => Some(present),
        (Ty::Str | Ty::Sym, "Integer" | "Float" | "Numeric") => Some("false".to_string()),
        _ => None,
    }?;
    Some(keep_receiver(recv, recv_s, answer))
}

/// A folded `true` / `false` never mentions the receiver. An ivar or
/// literal has no side effect to keep; a call does.
fn keep_receiver(recv: &Expr, recv_s: &str, answer: String) -> String {
    let pure = matches!(
        &*recv.node,
        ExprNode::Ivar { .. }
            | ExprNode::Lit { .. }
            | ExprNode::Var { .. }
            | ExprNode::Const { .. }
    );
    if pure || answer.contains(recv_s) {
        answer
    } else {
        format!("{{ let _ = {recv_s}; {answer} }}")
    }
}

/// `recv.is_a?(Class)` → serde_json predicate where the class name
/// maps to a Value variant, else `false` with a marker comment.
pub(super) fn emit_is_a(recv: &Expr, class_arg: &Expr) -> String {
    let class_name = match &*class_arg.node {
        ExprNode::Const { path } => path.last().map(|s| s.to_string()).unwrap_or_default(),
        _ => return format!("/* is_a? unknown class: {} */ false", emit_expr(class_arg)),
    };
    let recv_s = emit_expr(recv);
    if let Some(answer) = static_is_a(recv, &recv_s, &class_name) {
        return answer;
    }
    let predicate = match class_name.as_str() {
        "Hash" => Some("is_object"),
        "Array" => Some("is_array"),
        "String" => Some("is_string"),
        "Integer" => Some("is_i64"),
        "Float" => Some("is_f64"),
        "NilClass" => Some("is_null"),
        _ => None,
    };
    // `TrueClass` and `FalseClass` are DISTINCT Ruby classes, and code
    // that tests them tests them separately — JsonBuilder's `encode_value`
    // returns "true" for one and "false" for the other. Both mapping to
    // `is_boolean()` made the first arm swallow the second, so
    // `encode_value(false)` answered "true". Compare the value itself.
    match class_name.as_str() {
        "TrueClass" => return format!("{recv_s} == true"),
        "FalseClass" => return format!("{recv_s} == false"),
        _ => {}
    }
    match predicate {
        Some(p) => format!("{recv_s}.{p}()"),
        None => format!("/* is_a?({class_name}): no Value variant */ false"),
    }
}

/// `#{x} is #{y}` → `format!("{} is {}", x, y)`. Literal text escapes
/// `{`/`}` as `{{`/`}}`; each interp `Expr` becomes a `{}` placeholder
/// + arg.
pub(super) fn emit_string_interp(parts: &[InterpPart]) -> String {
    let (fmt, args) = string_interp_fmt_and_args(parts);
    let mut out = format!("format!(\"{fmt}\"");
    if !args.is_empty() {
        out.push_str(", ");
        out.push_str(&args.join(", "));
    }
    out.push(')');
    out
}

/// Same lowering split into (format-string body, rendered args) so
/// `ops.rs::try_string_append` can splice the pieces into
/// `write!(io, "...", args)` — formatting directly into the
/// accumulator instead of allocating an intermediate `String` via
/// `format!` and copying it in with `push_str` (roundhouse#32).
pub(super) fn string_interp_fmt_and_args(parts: &[InterpPart]) -> (String, Vec<String>) {
    let mut fmt = String::new();
    let mut args: Vec<String> = Vec::new();
    for p in parts {
        match p {
            InterpPart::Text { value } => {
                for c in value.chars() {
                    match c {
                        '"' => fmt.push_str("\\\""),
                        '\\' => fmt.push_str("\\\\"),
                        '\n' => fmt.push_str("\\n"),
                        '\r' => fmt.push_str("\\r"),
                        '\t' => fmt.push_str("\\t"),
                        '{' => fmt.push_str("{{"),
                        '}' => fmt.push_str("}}"),
                        other => fmt.push(other),
                    }
                }
            }
            InterpPart::Expr { expr } => {
                fmt.push_str("{}");
                // String interpolation in Ruby calls `to_s` on each
                // interp value (`"#{x}"` == `x.to_s`). Rust's `"{}"`
                // format spec uses `Display`, which for
                // `serde_json::Value` is the JSON serialization —
                // `Value::String("foo")` displays as `"\"foo\""`,
                // not `foo`. Route Value-shaped exprs through
                // `RubyToS::ruby_to_s` (defined in `runtime/rust/http.rs`)
                // so the interpolation matches Ruby's identity-on-String
                // semantics. The trait dispatches at compile time to the
                // right impl for `&str`/`String`/`&Value`, so emitting
                // `.ruby_to_s()` is safe even when the body-typer's
                // annotation imprecisely marks an actually-`&String`
                // closure param as Untyped.
                let arg = emit_expr(expr);
                // Narrowing the expression does not change the stored field.
                // Ruby interpolates nil as the empty string.
                if let ExprNode::Ivar { name } = expr.node.as_ref()
                    && !super::in_constructor() && !super::in_module_singleton()
                    && let Some(field) = super::ivar_field_ty(name.as_str())
                    && super::util::is_option_ty(&field)
                    && matches!(super::util::peel_nil(&field), crate::ty::Ty::Int)
                {
                    args.push(format!("({arg}).map(|n| n.to_string()).unwrap_or_default()"));
                    continue;
                }
                // Fire on Untyped / Record (method-style; those files
                // import `RubyToS`) and on other rust_value_shaped
                // types via UFCS so ActionController compiles without
                // the trait in scope. Missing-Ty Sends whose recv is
                // itself Untyped/Record still get method-style — the
                // body-typer doesn't always propagate the result Ty
                // through nested `value[key]` index Sends.
                match expr.ty.as_ref() {
                    Some(crate::ty::Ty::Untyped) | Some(crate::ty::Ty::Record { .. }) => {
                        args.push(format!("({arg}).ruby_to_s()"));
                    }
                    Some(ty)
                        if super::super::ty::rust_value_shaped(ty)
                            && matches!(
                                &*expr.node,
                                crate::expr::ExprNode::Var { .. }
                                    | crate::expr::ExprNode::Ivar { .. }
                            ) =>
                    {
                        args.push(format!(
                            "<serde_json::Value as crate::http::RubyToS>::ruby_to_s(&({arg}))"
                        ));
                    }
                    _ if expr_recv_is_value(expr) => {
                        args.push(format!("({arg}).ruby_to_s()"));
                    }
                    Some(ty) if super::util::is_option_ty(ty) && super::util::bounded_class_param(ty).is_some() => {
                        let optional = match &*expr.node {
                            ExprNode::Send { recv: Some(array), method, .. } if method.as_str() == "[]" =>
                                super::send::array_element_is_optional(array),
                            ExprNode::Ivar { name } => super::ivar_field_ty(name.as_str()).as_ref().map(super::util::is_option_ty),
                            // An indexed local can shadow an optional parameter. Branches
                            // selecting indexed values have the same storage as their arms.
                            _ => super::indexed_storage(expr, &super::local_var_ty).as_ref().map(super::util::is_option_ty),
                        };
                        if optional == Some(false) {
                            args.push(format!("({arg}).to_string()"));
                        } else {
                            args.push(format!("({arg}).as_ref().map(|v| v.to_string()).unwrap_or_default()"));
                        }
                    }
                    // Not every optional: one the typer calls nilable may be held as the bare value.
                    Some(ty) if super::util::is_option_ty(ty) && is_held_as_option(expr) => {
                        args.push(format!("{arg}.map(|v| v.to_string()).unwrap_or_default()"));
                    }
                    _ => args.push(arg),
                }
            }
        }
    }
    (fmt, args)
}

pub(super) fn is_held_as_option(expr: &Expr) -> bool {
    match &*expr.node {
        ExprNode::Let { name, .. } => name.as_str().starts_with(crate::expr::SAFE_NAV_TEMP),
        ExprNode::Var { name, .. } => super::local_var_ty(name.as_str()).as_ref().is_some_and(super::util::is_option_ty),
        ExprNode::Send { .. } => super::send::renders_option(expr),
        _ => false,
    }
}

/// Returns `true` when `expr` is an index/send into a recv whose
/// body-typer Ty is `Untyped`/`Record` — i.e. the result is `&Value`
/// at runtime even though the typing pass didn't propagate the
/// inner result Ty. Currently only catches `recv[key]` and
/// `recv.method()` shapes; deeper chains land here recursively
/// through the index recv. Unions / ParamValue are handled via
/// `rust_value_shaped` on `expr.ty` itself (UFCS), not this recv
/// walk — walking them here would wrap Hash/Session `.get()` Option
/// returns that rust-emit as `Option<T>`.
fn expr_recv_is_value(expr: &Expr) -> bool {
    use crate::expr::ExprNode;
    let recv_opt: Option<&Expr> = match &*expr.node {
        // Not a question: it answers a bool, whatever it is asked of
        ExprNode::Send { recv: Some(r), method, .. } if !method.as_str().ends_with(['?', '!', '=']) => Some(r),
        _ => None,
    };
    let Some(recv) = recv_opt else { return false };
    matches!(
        recv.ty.as_ref(),
        Some(crate::ty::Ty::Untyped) | Some(crate::ty::Ty::Record { .. })
    )
}

/// Primitive literal → Rust literal. `nil` → `None` so Option-typed
/// fields work; integer literals get the `_i64` suffix to commit to
/// the rust integer convention; floats get a `.0` to keep them
/// floating-typed when the value has no fractional part.
pub(crate) fn emit_literal(lit: &Literal) -> String {
    match lit {
        Literal::Nil => {
            // Tail `nil` in an untyped/Value-returning method is
            // `Value::Null`, not Option::None (`request_for_csrf`).
            // In a `-> nil` method the signature renders as unit, so a
            // tail `nil` is `()` (`collection_rendered`).
            if in_return_tail() {
                if let Some(ty) = current_return_ty() {
                    if matches!(ty, crate::ty::Ty::Nil) {
                        return "()".to_string();
                    }
                    if super::super::ty::rust_value_shaped(&ty) {
                        return "serde_json::Value::Null".to_string();
                    }
                }
            }
            "None".to_string()
        }
        Literal::Bool { value } => value.to_string(),
        Literal::Int { value } => format!("{value}_i64"),
        Literal::Float { value } => {
            let s = value.to_string();
            if s.contains('.') { s } else { format!("{s}.0") }
        }
        Literal::Str { value } => format!("{value:?}"),
        Literal::Sym { value } => format!("{:?}", value.as_str()),
        Literal::Regex { pattern, flags } => {
            // Ruby's `m` is Rust `s` (dot-all); Ruby's `^`/`$` are always
            // line anchors, so flagged `m` also needs Rust `m`.
            let source = crate::emit::shared::regex_literal::re2_style_regex_source(pattern, flags);
            format!("regex::Regex::new({source:?}).unwrap()")
        }
    }
}

#[cfg(test)]
mod regex_flag_tests {
    #[test]
    fn rubys_m_keeps_line_anchors_as_well_as_dotall() {
        assert_eq!(emit_literal(&regex("^b.c$", "m")), r#"regex::Regex::new("(?sm)^b.c$").unwrap()"#);
    }

    use super::emit_literal;
    use crate::expr::Literal;

    fn regex(pattern: &str, flags: &str) -> Literal {
        Literal::Regex { pattern: pattern.to_string(), flags: flags.to_string() }
    }

    #[test]
    fn empty_flags_render_a_bare_pattern_not_an_invalid_group() {
        // `regex::Regex::new("(?)…")` is a parse error — empty flags
        // must not grow an empty `(?...)` prefix.
        assert_eq!(
            emit_literal(&regex("a.b", "")),
            r#"regex::Regex::new("a.b").unwrap()"#
        );
    }

    #[test]
    fn ignore_case_passes_through_as_rust_i() {
        assert_eq!(
            emit_literal(&regex("a.b", "i")),
            r#"regex::Regex::new("(?i)a.b").unwrap()"#
        );
    }

    #[test]
    fn rubys_m_maps_to_rusts_s_and_m() {
        // Ruby's `m` is Rust `s` (dot-all). Ruby's `^`/`$` are always
        // line anchors, so flagged `m` also needs Rust `m`.
        assert_eq!(
            emit_literal(&regex("a.b", "m")),
            r#"regex::Regex::new("(?sm)a.b").unwrap()"#
        );
    }

    #[test]
    fn ignore_case_and_dot_matches_newline_combine() {
        assert_eq!(
            emit_literal(&regex("a.b", "im")),
            r#"regex::Regex::new("(?ism)a.b").unwrap()"#
        );
    }
}
