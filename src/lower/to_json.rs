//! `<hash-or-array>.to_json` → `JsonBuilder.escape_html_entities(JSON.generate(<hash-or-array>))`.
//!
//! `Hash#to_json` is a core_ext reopen — Ruby's json library adds it,
//! ActiveSupport replaces it — and a reopened builtin is the one shape
//! no strict target can host and spinel cannot dispatch on. The value
//! it produces has a home already: the bundled JSON package every
//! emitted tree requires through `runtime/json_impl.rb`, whose
//! `generate` takes the same collection and answers the same String.
//! Same move as `parameterize` → `Inflector.parameterize`, and it
//! spends no new runtime surface.
//!
//! campfire's `Webhook#payload` builds a nested Hash and ends
//! `}.to_json`, which is the whole request body a bot receives — an
//! unresolved call there is not a late NoMethodError on some route, it
//! is every webhook delivery.
//!
//! The escaping is Rails', and a page depends on it: `<script>var x =
//! <%= raw data.to_json %></script>` closes the script on a value holding
//! `</script>` without it. `to_json(escape: false)` asks for none.
//!
//! GATE: a receiver the analyzer typed `Ty::Hash`, `Ty::Array` or a
//! String. Those are exactly what `JSON.generate` serializes directly. A MODEL
//! receiver is deliberately excluded — `record.to_json` is Rails'
//! `as_json`-then-encode, which the `as_json_*` passes own and which
//! answers a different string (the model's declared shape, not its
//! ivars) — and so is an untyped one, where the receiver could be
//! anything and the rewrite would be a guess: its own `to_json` is
//! called, and the answer escaped, which Spinel's does not do. So is one
//! of several types, no class of the app's among them.
//!
//! DIVERGENCE: ActiveSupport's `to_json` walks `as_json` first, so a
//! Time value renders in Rails' ISO-8601 form where `JSON.generate`
//! would refuse it. The corpus receiver holds strings, integers and
//! nested hashes of the same, and a value JSON cannot encode raises
//! rather than rendering wrongly. Recorded in docs/pipeline/runtime.md.

use crate::expr::{Expr, ExprNode};
use crate::ident::Symbol;
use crate::ty::Ty;

pub(crate) fn rewrite_node(expr: &mut Expr) {
    rewrite_with(expr, true);
}

/// `rewrite_node` without the deferral, for `as_json_poro`'s fallback.
pub(crate) fn rewrite_node_now(expr: &mut Expr) {
    rewrite_with(expr, false);
}

pub(crate) fn is_escape_false(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Hash { entries, .. } => {
            entries.len() == 1
                && matches!(&*entries[0].0.node, ExprNode::Lit { value: crate::expr::Literal::Sym { value } } if value.as_str() == "escape")
                && matches!(&*entries[0].1.node, ExprNode::Lit { value: crate::expr::Literal::Bool { value: false } })
        }
        _ => false,
    }
}

fn rewrite_with(expr: &mut Expr, defer: bool) {
    let span = expr.span;
    let ExprNode::Send { recv, method, args, block, parenthesized } = &mut *expr.node else {
        return;
    };
    let escape_false = args.len() == 1 && is_escape_false(&args[0]);
    if method.as_str() != "to_json" || (!args.is_empty() && !escape_false) || block.is_some() {
        return;
    }
    // Not the messages alone, which `errors` is here: Rails writes them by attribute.
    if let Some(recv) = recv.as_mut() {
        super::errors_index::project_model_errors(recv);
    }
    // Not a translation: `lower::i18n_translate` writes a subtree's JSON from the call as it stands.
    if recv.as_ref().is_some_and(is_translation) {
        return;
    }
    // Not yet: a value holding a record, Time or Date is `lower::as_json_poro`'s to write down, which falls back here when it cannot.
    if defer && recv.as_ref().and_then(|r| r.ty.as_ref()).is_some_and(holds_object) {
        return;
    }
    let generated = recv
        .as_ref()
        .is_some_and(|r| matches!(r.ty.as_ref(), Some(Ty::Hash { .. } | Ty::Array { .. })) || r.ty.as_ref().is_some_and(is_text));
    if !generated {
        // An untyped or non-class receiver calling `.to_json(escape: false)`
        // (e.g. a helper returning an Array whose element type stayed Untyped)
        // would otherwise miss both `as_json_poro` and this pass and hit
        // Ruby's `json` gem `to_json(escape: false)` (`ArgumentError: unknown
        // keyword: escape`). Route it through `ActiveSupport::JSON.encode_without_escape`,
        // leaving Class/Relation/Date receivers to `as_json_poro` / custom `to_json`.
        let has_custom_class = recv
            .as_ref()
            .and_then(|r| r.ty.as_ref())
            .is_some_and(holds_custom_class);
        if escape_false && recv.is_some() && !has_custom_class {
            let receiver = recv.take().expect("checked above");
            *recv = Some(Expr::new(
                span,
                ExprNode::Const { path: vec![Symbol::from("ActiveSupport"), Symbol::from("JSON")] },
            ));
            typed_active_support_json(recv);
            *method = Symbol::from("encode_without_escape");
            args.clear();
            args.push(receiver);
            *parenthesized = true;
            expr.ty = Some(Ty::Str);
        } else if !escape_false && !span.is_synthetic() && !has_custom_class && recv.as_ref().is_some_and(|r| !matches!(r.ty, Some(Ty::Int | Ty::Float | Ty::Bool | Ty::Nil))) {
            let mut call = std::mem::replace(expr, Expr::new(span, ExprNode::Seq { exprs: vec![] }));
            // The walk comes here twice: without its place in the source, the call is not escaped again.
            call.span = crate::span::Span::synthetic();
            *expr = module_call(span, "JsonBuilder", "escape_html_entities", call);
        }
        return;
    }
    // Nor one holding an object: `JSON.generate` asks its `to_json`, which is Ruby's `to_s`, where Rails asks its `as_json`.
    if recv.as_ref().is_some_and(|r| needs_runtime_float_walk(r) || r.ty.as_ref().is_some_and(holds_object)) {
        // Non-literal Hashes or nested/union containers holding Floats cannot
        // be rewritten via Hash#transform_values (unsupported by strict targets
        // like Go); delegate to `ActiveSupport::JSON.encode_without_escape`,
        // whose `jsonable` walk normalizes non-finite Floats recursively across
        // all targets.
        let receiver = recv.take().expect("checked above");
        *recv = Some(Expr::new(
            span,
            ExprNode::Const { path: vec![Symbol::from("ActiveSupport"), Symbol::from("JSON")] },
        ));
        typed_active_support_json(recv);
        *method = Symbol::from(if escape_false { "encode_without_escape" } else { "encode" });
        args.clear();
        args.push(receiver);
        *parenthesized = true;
        expr.ty = Some(Ty::Str);
        return;
    }
    let receiver = finite_floats(recv.take().expect("checked above"));
    let mut generate = module_call(span, "JSON", "generate", receiver);
    if !escape_false {
        generate = module_call(span, "JsonBuilder", "escape_html_entities", generate);
    }
    expr.node = generate.node;
    expr.ty = generate.ty;
}

/// `ActiveSupport::JSON.encode(value)`.
pub(crate) fn encoded(value: Expr) -> Expr {
    let span = value.span;
    let mut recv = Some(Expr::new(span, ExprNode::Const { path: vec![Symbol::from("ActiveSupport"), Symbol::from("JSON")] }));
    typed_active_support_json(&mut recv);
    let mut call = Expr::new(span, ExprNode::Send { recv, method: Symbol::from("encode"), args: vec![value], block: None, parenthesized: true });
    call.ty = Some(Ty::Str);
    call
}

fn module_call(span: crate::span::Span, module: &str, method: &str, arg: Expr) -> Expr {
    let recv = Expr::new(span, ExprNode::Const { path: vec![Symbol::from(module)] });
    let node = ExprNode::Send { recv: Some(recv), method: Symbol::from(method), args: vec![arg], block: None, parenthesized: true };
    let mut call = Expr::new(span, node);
    call.ty = Some(Ty::Str);
    call
}

fn is_translation(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Send { recv, method, .. }
        if matches!(method.as_str(), "t" | "translate")
            && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::Const { path } if path.last().is_some_and(|p| p.as_str() == "I18n"))))
}

/// A String, or one that may be nil: `JSON.generate(nil)` is `null`, as `nil.to_json` is.
fn is_text(ty: &Ty) -> bool {
    match ty {
        Ty::Str => true,
        Ty::Union { variants } => variants.iter().any(|v| matches!(v, Ty::Str)) && variants.iter().all(|v| matches!(v, Ty::Str | Ty::Nil)),
        _ => false,
    }
}


/// Typed so a strict target reports the module it does not load, as it does a written one: not a call that
/// compiles against nothing (`runtime/ruby/active_support_ext.rb` ships to the ruby family and spinel only).
fn typed_active_support_json(recv: &mut Option<Expr>) {
    if let Some(r) = recv.as_mut() {
        r.ty = Some(Ty::Class { id: crate::ident::ClassId(Symbol::from("ActiveSupport::JSON")), args: vec![].into() });
    }
}

fn holds_object(ty: &Ty) -> bool {
    match ty {
        Ty::Class { .. } | Ty::Relation { .. } | Ty::Time | Ty::Date => true,
        Ty::Array { elem } => holds_object(elem),
        Ty::Hash { value, .. } => holds_object(value),
        Ty::Union { variants } => variants.iter().any(holds_object),
        _ => false,
    }
}

fn holds_custom_class(ty: &Ty) -> bool {
    match ty {
        Ty::Class { .. } | Ty::Relation { .. } | Ty::Date => true,
        Ty::Array { elem } => holds_custom_class(elem),
        Ty::Hash { value, .. } => holds_custom_class(value),
        Ty::Union { variants } => variants.iter().any(holds_custom_class),
        _ => false,
    }
}

/// Whether `expr` holds a non-literal Hash or nested/union container carrying
/// `Float` values that `finite_floats` cannot rewrite with portable expressions.
fn needs_runtime_float_walk(expr: &Expr) -> bool {
    match &*expr.node {
        ExprNode::Hash { entries, .. } => entries.iter().any(|(_, v)| needs_runtime_float_walk(v)),
        ExprNode::Array { elements, .. } => elements.iter().any(|e| match &*e.node {
            ExprNode::Splat { value } => needs_runtime_float_walk(value),
            _ => needs_runtime_float_walk(e),
        }),
        _ => match expr.ty.as_ref() {
            Some(t) if float_leaf(t) => false,
            Some(Ty::Array { elem }) if float_leaf(elem) => false,
            Some(t) => contains_float(t),
            None => false,
        },
    }
}

/// `value` with each Float leaf a literal or `Array[Float]` reaches wrapped in `JsonBuilder.finite_float`, so `JSON.generate` writes NaN and the infinities `null`, as Rails does.
pub(crate) fn finite_floats(value: Expr) -> Expr {
    let span = value.span;
    let ty = value.ty.clone();
    match *value.node {
        ExprNode::Hash { entries, kwargs } => {
            let entries = entries.into_iter().map(|(k, v)| (k, finite_floats(v))).collect();
            let mut out = Expr::new(span, ExprNode::Hash { entries, kwargs });
            out.ty = ty.as_ref().map(nullable_floats);
            out
        }
        ExprNode::Array { elements, style } => {
            let elements = elements.into_iter().map(finite_float_element).collect();
            let mut out = Expr::new(span, ExprNode::Array { elements, style });
            // Not the literal's own type: its Float elements are `Float?` now, and Go builds the slice from this type.
            out.ty = ty.as_ref().map(nullable_floats);
            out
        }
        node => {
            let value = Expr { node: Box::new(node), ..value };
            match ty.as_ref() {
                // A literal too, though finite: a Hash of `Float?` and bare `Float` values has no one value type on Rust.
                Some(t) if float_leaf(t) => finite_float_call(value),
                Some(Ty::Array { elem }) if float_leaf(elem) => {
                    let item = Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from("item") });
                    let item = Expr { ty: Some((**elem).clone()), ..item };
                    let block = Expr::new(
                        span,
                        ExprNode::Lambda {
                            extra_params: Vec::new(),
                            rest_param: None,
                            params: vec![Symbol::from("item")],
                            block_param: None,
                            block_locals: Vec::new(),
                            body: finite_float_call(item),
                            block_style: crate::expr::BlockStyle::Brace,
                        },
                    );
                    let mut mapped = Expr::new(
                        span,
                        ExprNode::Send { recv: Some(value), method: Symbol::from("map"), args: vec![], block: Some(block), parenthesized: true },
                    );
                    mapped.ty = Some(Ty::Array { elem: std::sync::Arc::new(nullable_float()) });
                    mapped
                }
                _ => value,
            }
        }
    }
}

/// An element of an Array literal; a splat's operand, not the splat itself, is what holds the Floats.
fn finite_float_element(e: Expr) -> Expr {
    let span = e.span;
    let ty = e.ty.clone();
    match *e.node {
        ExprNode::Splat { value } => {
            let mut out = Expr::new(span, ExprNode::Splat { value: finite_floats(value) });
            out.ty = ty.as_ref().map(nullable_floats);
            out
        }
        node => finite_floats(Expr { node: Box::new(node), ..e }),
    }
}

fn contains_float(ty: &Ty) -> bool {
    match ty {
        Ty::Float => true,
        Ty::Array { elem } => contains_float(elem),
        Ty::Hash { value, .. } => contains_float(value),
        Ty::Union { variants } => variants.iter().any(contains_float),
        _ => false,
    }
}

/// `ty` with each Float a payload can hold made `Float?`, as `finite_floats` leaves its values.
fn nullable_floats(ty: &Ty) -> Ty {
    match ty {
        Ty::Float => nullable_float(),
        Ty::Array { elem } => Ty::Array { elem: std::sync::Arc::new(nullable_floats(elem)) },
        Ty::Hash { key, value } => Ty::Hash { key: key.clone(), value: std::sync::Arc::new(nullable_floats(value)) },
        Ty::Union { variants } => {
            let mut out: Vec<Ty> = Vec::new();
            for v in variants.iter() {
                let v = if matches!(v, Ty::Float) { Ty::Float } else { nullable_floats(v) };
                if !out.contains(&v) {
                    out.push(v);
                }
            }
            if variants.iter().any(|v| matches!(v, Ty::Float)) && !out.contains(&Ty::Nil) {
                out.push(Ty::Nil);
            }
            Ty::Union { variants: out.into() }
        }
        other => other.clone(),
    }
}

fn float_leaf(ty: &Ty) -> bool {
    match ty {
        Ty::Float => true,
        Ty::Union { variants } => {
            variants.iter().any(|v| matches!(v, Ty::Float)) && variants.iter().all(|v| matches!(v, Ty::Float | Ty::Nil))
        }
        _ => false,
    }
}

fn nullable_float() -> Ty {
    Ty::Union { variants: vec![Ty::Float, Ty::Nil].into() }
}

fn finite_float_call(value: Expr) -> Expr {
    let span = value.span;
    // Cast to `Float?`: Rust's param is `Option<f64>`, and the Cast is what its emitter reads as `Some(..)`.
    let value = if matches!(value.ty, Some(Ty::Float)) {
        let mut cast = Expr::new(span, ExprNode::Cast { value, target_ty: nullable_float() });
        cast.ty = Some(nullable_float());
        cast
    } else {
        value
    };
    let mut out = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(Expr::new(span, ExprNode::Const { path: vec![Symbol::from("JsonBuilder")] })),
            method: Symbol::from("finite_float"),
            args: vec![value],
            block: None,
            parenthesized: true,
        },
    );
    out.ty = Some(nullable_float());
    out
}
