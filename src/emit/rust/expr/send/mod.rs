//! Method-call emit — `ExprNode::Send` and its support helpers.
//! Routes call sites by receiver type, applies arg coercion (against
//! callee param types when known), and bridges Ruby stdlib methods to
//! their Rust analogues. The bulk of expr/ emit lives here; the file
//! is large by necessity because `Send` covers method calls, operator
//! desugars, indexing, and most Ruby-stdlib bridging.

use crate::expr::{Expr, ExprNode};

mod coerce;
mod dispatch;
mod index;
mod ops;

pub(crate) use coerce::{coerce_arg_for_param_ty, value_container_literal};
pub(super) use coerce::{generic_value, tuple_component, value_arm};
pub(super) use coerce::{cast_via_value_for_union, coerce_arg_for_field_ty, into_value};

use coerce::coerce_arg_for_class_method;
use dispatch::external_class_method_param_tys;
use index::try_recv_typed_method;
pub(in crate::emit::rust) use index::rust_emits_session_or_flash_get;
pub(super) use ops::renders_option;
use ops::{
    try_array_push, try_binary_operator, try_constructor_field_assign,
    try_stdlib_class_method, try_string_append, try_unary_not,
};

use super::util::{rewrite_method_name, synth_default_for_ty};
use super::{
    current_class_method_param_tys, emit_expr, emit_send_recv, in_class_method, is_static_method,
};

// Both `map[key]` and `map[key] || default` use HashMap::get.
// String parameters are already &str, but fields are owned.
pub(super) fn generic_hash_key(key: &crate::ty::Ty, arg: &Expr) -> String {
    let arg = emit_expr(arg);
    if key.is_stringish() { format!("&*({arg})") } else { format!("&{arg}") }
}

// A parameterized library instance needs the same signature-driven
// argument coercions as a constant call (including owned hash keys).
fn registered_receiver<'a>(recv: &'a Expr, method: &str, actuals: &[Expr]) -> Option<&'a str> {
    if let ExprNode::Const { path } = &*recv.node {
        return path.last().map(|s| s.as_str());
    }
    let crate::ty::Ty::Class { id, args } = recv.ty.as_ref()? else { return None };
    let class = id.0.as_str().rsplit("::").next()?;
    let ctx = super::current_emit_ctx()?;
    // A non-generic sink can also consume a generic argument.
    let typed = (!args.is_empty() && ctx.generic_classes.contains_key(class))
        || actuals.iter().any(|arg| arg.ty.as_ref().is_some_and(crate::ty::Ty::contains_class_param));
    (typed && ctx.global_instance_methods.get(class)?.contains(method)).then_some(class)
}

/// Keep validation and emission on the same positional and keyword slots.
pub(in crate::emit::rust) fn aligned_args(args: &[Expr], params: Option<&[crate::ty::Param]>) -> Vec<Option<Expr>> {
    let slots = argument_slots(args, params);
    let mut aligned = vec![None; params.map_or(args.len(), |p| p.len().max(args.len()))];
    for (i, arg) in slots {
        aligned[i] = Some(arg.clone());
    }
    aligned
}

pub(super) fn emit_send(
    recv: Option<&Expr>,
    method: &str,
    args: &[Expr],
    block: Option<&Expr>,
    expr: &Expr,
) -> String {
    let mut bindings = None;
    let base = emit_send_base(recv, method, args, block, expr, &mut bindings);
    // The block is the last argument to the call, inside any match used
    // to preserve Ruby keyword evaluation order and temporary lifetimes.
    let call = match block {
        Some(b) => super::literal::attach_block(&base, b),
        None => base,
    };
    match bindings {
        Some((names, values)) => format!("match ({values}) {{ ({names}) => {call} }}"),
        None => call,
    }
}

fn emit_send_base(
    recv: Option<&Expr>,
    method: &str,
    args: &[Expr],
    block: Option<&Expr>,
    expr: &Expr,
    bindings: &mut Option<(String, String)>,
) -> String {
    if args.is_empty()
        && block.is_none()
        && let Some(r) = recv
        && super::current_emit_ctx()
            .is_some_and(|c| c.bound_library || c.bound_inputs.contains(&expr.span))
        && (matches!(r.ty, Some(crate::Ty::Untyped))
            || matches!(&*r.node,ExprNode::Var{name,..} if super::param_ty(name.as_str())==Some(crate::Ty::Untyped)))
    {
        match method {
            "empty?" => return format!("crate::param_value::is_empty(&({}))", super::emit_expr(r)),
            _ => {}
        }
    }
    // Bound library symbols are identifiers. Preserve the leading colon
    // when the library includes the symbol in a diagnostic.
    if method == "inspect" && args.is_empty() && block.is_none()
        && super::current_emit_ctx().is_some_and(|c| c.bound_library)
        && let Some(r) = recv
        && r.ty == Some(crate::Ty::Sym)
    {
        return format!(r#"format!(":{{}}", {})"#, emit_expr(r));
    }
    let outer_ty = expr.ty.as_ref();
    let ret = (method == "new" && super::in_return_tail()).then(super::current_return_ty).flatten();
    let outer_ty = if ret.is_some() {
        outer_ty.map(|t| crate::ty::constructor_storage(t, ret.as_ref()))
    } else { outer_ty };
    if let Some(recv) = crate::emit::shared::fn_call::function_receiver(recv, method, block) {
        let args_s: Vec<String> = args.iter().map(emit_expr).collect();
        return format!("{}({})", emit_expr(recv), args_s.join(", "));
    }
    if let Some(answer) = model_respond_to(recv, method, args, block) {
        return answer;
    }
    // Ruby implicit-self resolves a bare identifier to the enclosing
    // method's parameter when one shares the name (e.g. view partial
    // `def self.article(article, ...)` body references `article` as
    // the local, not as `Articles::article` recursion). The view
    // lowerer emits these as `Send { recv: None, method, args: [] }`
    // — same shape as a zero-arg static method call. Without this
    // filter, `ViewHelpers::dom_id(article)` emits as
    // `ViewHelpers::dom_id(article())`, which Rust rejects with
    // E0618 (expected function, found `Article`). Match the
    // enclosing-param-name shape and emit the bare Var read.
    //
    // Mirrors `is_enclosing_param_name` in `src/emit/typescript/expr.rs`.
    //
    // Apply the same narrowing-write-back that `ExprNode::Var` reads
    // use: when the body-typer narrowed the param from `Option<T>` to
    // `T` (e.g. inside an `if !notice.nil? && !notice.empty?` body),
    // emit `notice.clone().unwrap()` so the downstream `&str` site
    // sees `String` (auto-derefs via `&`). Without this, the Send
    // shape stayed as a bare `notice` while `Var` reads got unwrapped,
    // breaking calls like `html_escape(&(notice))`.
    if recv.is_none() && args.is_empty() && super::param_ty(method).is_some() {
        if let Some(s) = super::narrowed_param_read(method, outer_ty) {
            return s;
        }
        return super::util::sanitize_ident(method);
    }
    // Temporal reader intrinsic: `ActiveSupport.parse_db_time(s)` parses
    // stored ISO-8601 text into a native `chrono::DateTime<Utc>`. Maps to
    // the hand-written rust datetime runtime helper, which is nil-safe
    // (empty String → None) and returns `Option<DateTime<Utc>>`
    // *directly* — so this matches the reader's `Option<...>` return type
    // with no `Some(...)` wrap. The stored value is a `String` ivar, so
    // the arg is borrowed (`&self.<col>`) to match the helper's `&str`.
    if method == "parse_db_time" && args.len() == 1 {
        if let Some(r) = recv {
            if let ExprNode::Const { path } = &*r.node {
                if path.last().map(|s| s.as_str()) == Some("ActiveSupport") {
                    let arg = match &*args[0].node {
                        ExprNode::Ivar { name } => format!("&self.{}", crate::emit::rust::expr::util::escape_rust_keyword(name.as_str())),
                        _ => format!("&({})", emit_expr(&args[0])),
                    };
                    return format!("crate::rh_datetime::parse_db_time({arg})");
                }
            }
        }
    }
    // Temporal writer intrinsic: `ActiveSupport.db_now` — current UTC
    // time in Rails' exact sqlite storage form ("YYYY-MM-DD
    // HH:MM:SS.ffffff": space separator, zero-padded 6-digit fractional
    // seconds, no zone marker). `fill_timestamps` stamps with it so a
    // column's TEXT values stay homogeneous — and lexicographically
    // ordered — when a roundhouse-emitted app shares a database with a
    // real Rails app. The runtime helper returns an OWNED `String`, so
    // the `str_color` ownership pass sees the same owned-expression
    // shape as the previous `Time.now.utc.iso8601` chain and inserts
    // clones for the two-site `now` local exactly as before.
    if method == "db_now" && args.is_empty() {
        if let Some(r) = recv {
            if let ExprNode::Const { path } = &*r.node {
                if path.last().map(|s| s.as_str()) == Some("ActiveSupport") {
                    return "crate::rh_datetime::db_now()".to_string();
                }
            }
        }
    }
    // Temporal writer normalize intrinsic: `ActiveSupport.
    // format_db_time(v)` — `DateTime<Utc>` → the same owned storage
    // `String` that `db_now` produces. The runtime helper is
    // non-optional in and out; the argument's stamped optionality
    // picks the call form: a NOT NULL column's writer passes a plain
    // `Time` (direct call, `String`), a nullable column's passes
    // `Time|Nil` (`Option<DateTime<Utc>>` — map the helper over it,
    // `Option<String>`). Both align with the raw storage field's own
    // nullability-derived type.
    if method == "format_db_time" && args.len() == 1 {
        if let Some(r) = recv {
            if let ExprNode::Const { path } = &*r.node {
                if path.last().map(|s| s.as_str()) == Some("ActiveSupport") {
                    return if matches!(args[0].ty, Some(crate::ty::Ty::Time)) {
                        format!(
                            "crate::rh_datetime::format_db_time({})",
                            emit_expr(&args[0])
                        )
                    } else {
                        format!(
                            "{}.map(crate::rh_datetime::format_db_time)",
                            emit_expr(&args[0])
                        )
                    };
                }
            }
        }
    }

    // Generic instance methods live on Box<T>, singleton methods on
    // Box<()>. Use the ordinary constant receiver for self.class calls
    // and factories so keyword order, defaults and aliases stay identical.
    let class_of_self = matches!(recv.map(|r| &*r.node),
        Some(ExprNode::Send { recv: Some(inner), method, args, .. })
            if method.as_str() == "class" && args.is_empty() && matches!(&*inner.node, ExprNode::SelfRef));
    let factory = method == "new" && in_class_method()
        && recv.is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef));
    if (class_of_self || factory) && let Some(ctx) = super::current_emit_ctx() {
        let name = ctx.enclosing_class.borrow();
        if ctx.generic_classes.contains_key(name.as_str()) {
            let class = Expr::new(crate::span::Span::synthetic(), ExprNode::Const {
                path: vec![crate::ident::Symbol::new(name.as_str())],
            });
            return emit_send_base(Some(&class), method, args, block, expr, bindings);
        }
    }
    if let Some(s) = try_stdlib_class_method(recv, method, args) { return s; }
    if let Some(s) = try_binary_operator(recv, method, args) { return s; }
    if let Some(s) = try_unary_not(recv, method, args) { return s; }
    if let Some(s) = try_array_push(recv, method, args) { return s; }
    if let Some(s) = try_string_append(recv, method, args) { return s; }
    let class_method = super::current_emit_ctx().and_then(|ctx| {
        if ctx.generic_classes.is_empty() { return None; }
        let enclosing = ctx.enclosing_class.borrow();
        let class = match recv.map(|r| &*r.node) {
            Some(ExprNode::Const { path }) => path.last()?.as_str(),
            None | Some(ExprNode::SelfRef) if in_class_method() => enclosing.as_str(),
            _ => return None,
        };
        let info = ctx.generic_classes.get(class)?;
        if let Some(alias) = info.aliases.get(method) {
            return Some((alias.clone(), Some(format!("self.{method}"))));
        }
        // A singleton-only [] has no alias, but it is still a static
        // method. Don't let the fallback for collection indexing take it.
        if !(method == "[]" || super::super::method::is_writer_name(method))
            || ctx.global_instance_methods.get(class)?.contains(method)
            || !ctx.global_class_methods.get(class)?.contains_key(method)
        {
            return None;
        }
        Some((super::util::sanitize_ident(method), None))
    });
    let constructor_alias = if recv.is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
    {
        super::current_emit_ctx().and_then(|ctx| ctx.constructor_helpers.borrow().get(method).cloned())
    } else { None };
    if constructor_alias.is_none() && let Some(s) = try_constructor_field_assign(recv, method, args) {
        return s;
    }
    // A user-defined class index or constructor helper must reach the
    // registered alias before the generic indexing fallback can claim it.
    if class_method.is_none() && constructor_alias.is_none()
        && let Some(s) = try_recv_typed_method(recv, method, args, outer_ty)
    {
        return s;
    }
    if let Some(s) = try_view_helpers_dom_id(recv, method, args) { return s; }
    if let Some(s) = try_view_helpers_const_escape(recv, method, args) { return s; }
    // Ruby/Rust method-name bridge. Sanitize predicates (`foo?` →
    // `foo`, `foo!` → `foo`) since Rust identifiers reject those
    // suffixes. The user-defined HWIA methods `key?`/`has_key?`/etc.
    // pair with the matching `pub fn` rename in `method.rs` so def
    // and call sites stay aligned. A small set of Ruby stdlib calls
    // (`to_s`, `length`, `nil?`, `key?` on Hash, etc.) needs a
    // different Rust name; rewrite those here. Caveat: receiver-type-
    // sensitive bridges (Hash#key? vs user-defined `key?`) collapse
    // to the generic form — Rust's `contains_key` for HashMap vs
    // the user's stripped `key` may emit ambiguously when the recv
    // is untyped serde_json::Value. Live with the noise until type-
    // aware bridging lands.
    // Arity-disambiguate `render` for AC::Base shim:
    //   self.render(content)            → self.render(content)
    //   self.render(content, opts_hash) → self.render_with(content, opts)
    // Rust forbids two methods of the same name with different
    // arities, but Ruby's `render` is overloaded by call shape. The
    // shim provides both methods under different names; this rewrite
    // routes the 2-arg form to `render_with`. Conservative — only
    // applies when recv is SelfRef (in a controller body) and method
    // is exactly "render". Other render-named methods on other
    // recvs (e.g. a hypothetical `template.render`) stay unchanged.
    let effective_method: String = if method == "render"
        && args.len() == 2
        && matches!(recv, Some(r) if matches!(&*r.node, ExprNode::SelfRef))
    {
        "render_with".to_string()
    } else {
        method.to_string()
    };
    // `self.empty?` names the class's own method (`empty_pred`), not
    // the collection builtin the bridge table maps `empty?` to.
    let rewritten_method = if matches!(recv, Some(r) if matches!(&*r.node, ExprNode::SelfRef))
        && effective_method == "empty?"
    {
        super::util::sanitize_ident(&effective_method)
    } else {
        rewrite_method_name(&effective_method)
    };
    let writer = (class_method.is_some() || constructor_alias.is_some()) && super::super::method::is_writer_name(method)
        && expr.decisions & crate::expr::DISCARDED_VALUE == 0
        && !(super::in_return_tail() && matches!(super::current_return_ty(), None | Some(crate::ty::Ty::Nil)));
    let (rewritten_method, class_key) = class_method.unwrap_or((rewritten_method, None));
    let effective_method = class_key.as_deref().unwrap_or(&effective_method);
    let rewritten_method = constructor_alias.clone().unwrap_or(rewritten_method);
    if writer {
        let (path, params) = if let Some(receiver) = recv && let ExprNode::Const { path } = &*receiver.node {
            let params = path.last().and_then(|c| super::global_class_method_param_tys(c.as_str(), effective_method));
            (emit_send_recv(receiver), params)
        } else {
            ("Self".to_owned(), current_class_method_param_tys(effective_method))
        };
        if let Some(params) = params
            && let Some(value) = writer_expression(&path, &rewritten_method, args, &params)
        {
            return value;
        }
    }
    // Typed calls render arguments against their parameter types below.
    // Rendering twice can consume a local declaration in a discarded pass.
    let render_args = || args.iter().map(emit_expr).collect::<Vec<_>>();
    // Free functions / module functions (Inflector.pluralize → bare
    // pluralize() in the inflector module). Implicit-self bare calls
    // emit as bare function calls.
    if recv.is_none() {
        let args_s = render_args();
        // `require "X"` inside a method body — Ruby's lazy load
        // statement. Rust resolves cross-file deps through top-level
        // `use` imports (the runtime_loader's `imports` field), so
        // the inline `require` has nothing to do at runtime. Emit as
        // a comment so the line stays inert.
        if method == "require" {
            let arg_repr = args_s.join(", ");
            return format!("/* require({arg_repr}) — no-op in rust2 */");
        }
        // Ruby's class-method `new` (implicit-self call to Class#new
        // inside a `def self.X` body). Lowers to `Send { recv: None,
        // method: "new" }`. Rust analog inside an `impl Type` is
        // `Self::new(args)` — the constructor's canonical Rust name
        // (matches `emit_instance_method`'s `is_init` lowering).
        if method == "new" && in_class_method() {
            return format!("Self::new({})", args_s.join(", "));
        }
        // Ruby's ONE-argument `raise "msg"` — a RuntimeError with that
        // message. The runtime's `errors_ext::raise` models the
        // two-argument `raise Klass, payload` form only, so the bare
        // call emitted `raise(msg)` and failed to compile ("this
        // function takes 2 arguments"). Same `panic!` the `Raise` IR
        // node emits (assertion failures arrive that way), so the two
        // spellings of the same Ruby end up as the same Rust.
        if method == "raise" && args.len() == 1 {
            return format!("panic!(\"{{}}\", {})", args_s[0]);
        }
        // Not the payload-dropping `raise(KIND, payload)` when the message is a String: a rescuer reads `e.message`, and a class the runtime has no kind for is named as Ruby names it
        if method == "raise" && args.len() == 2 && args[1].ty.as_ref().is_some_and(|t| t.is_stringish()) {
            if let ExprNode::Const { path } = &*args[0].node {
                let last = path.last().map(|s| s.as_str()).unwrap_or("");
                let msg = format!("({}).to_string()", args_s[1]);
                if matches!(last, "NotImplementedError" | "RecordNotFound" | "RecordInvalid" | "ArgumentError" | "RuntimeError" | "IndexError") {
                    return format!("crate::errors_ext::raise_msg(crate::errors_ext::{last}, {msg})");
                }
                return format!("crate::errors_ext::raise_class({:?}, {msg})", raised_class_name(path));
            }
        }
        if constructor_alias.is_some() || class_key.is_some() {
            return format!("Self::{rewritten_method}({})", args_s.join(", "));
        }
        return format!("{}({})", rewritten_method, args_s.join(", "));
    }
    let r = recv.unwrap();
    // `x.to_s` where `x` is nilable. Ruby's `nil.to_s` is `""`, so the
    // generic `to_s` → `to_string` bridge is wrong on an Option: the
    // method doesn't exist there, and the semantic we want is
    // "render the value, empty for nil". The lowering leans on this —
    // a nullable column read reaching a monomorphic `(String)` helper
    // is coerced with `.to_s` rather than unwrapped.
    if method == "to_s" && args.is_empty() {
        // Only where the emitted Rust type is genuinely an Option. The
        // expression's own `ty` is not enough: a local can carry a
        // nilable body-typer Ty while rust renders it as a plain
        // `&str` (the router's path segments), and `.map()` on that
        // doesn't compile. Ivars answer from the field table, locals
        // from their declared type; anything else keeps the plain
        // `to_string` bridge it had before.
        let recv_is_option = match &*r.node {
            ExprNode::Let { .. } => super::literal::is_held_as_option(r) && r.ty.as_ref().is_some_and(super::util::is_option_ty),
            // Field table — authoritative for the struct's own slots.
            ExprNode::Ivar { name } => super::ivar_field_ty(name.as_str())
                .map(|t| super::util::is_option_ty(&t))
                .unwrap_or(false),
            // Array#[] types as `T | Nil` (past-the-end), but rust
            // emits a bare `T` (`vec[i].clone()`). Prefer the field-
            // table elem type when the recv is an ivar — HeaderStore
            // `@keys` is `Array[String]` (no Option) while `@vals` is
            // `Array[String?]` (Option). Body-typer `String?` on both
            // would Option-map a plain `String` and fail to compile.
            // Mirrors `ruby_to_s_emit`'s ivar-array preference.
            ExprNode::Send {
                method: m,
                recv: Some(inner),
                ..
            } if m.as_str() == "[]" => {
                array_element_is_optional(inner)
                    .unwrap_or_else(|| r.ty.as_ref().is_some_and(super::util::is_option_ty))
            }
            // A call's `ty` comes from the callee's declared signature
            // (`article.title()` on a nullable column reads `Option
            // <String>`), so it is trustworthy here.
            ExprNode::Send { .. } => r
                .ty
                .as_ref()
                .map(super::util::is_option_ty)
                .unwrap_or(false),
            // A declared parameter is authoritative: its RBS type is
            // the emitted Rust type (`value: Option<String>`).
            // Skipped once the read is narrowed to a non-Option type
            // (the Var arm then emits an unwrapped value).
            ExprNode::Var { name, .. } => {
                super::param_ty(name.as_str())
                    .map(|t| super::util::is_option_ty(&t))
                    .unwrap_or(false)
                    && r.ty.as_ref().map_or(true, super::util::is_option_ty)
            }
            // Other locals are NOT trustworthy: rust can render a local
            // with a nilable body-typer Ty as a plain `&str` (the
            // router's path segments), where `.map()` doesn't compile.
            _ => false,
        };
        if recv_is_option {
            // `.as_ref()` borrows: a param read again later (a partial
            // handed the caller's `notice`) must not be moved by `map`.
            return format!("{}.as_ref().map(|v| v.to_string()).unwrap_or_default()", emit_expr(r));
        }
    }
    // Static-method routing: `self.method(args)` where `method` was
    // classified as not-reading-self emits as `Self::method(args)`.
    // Required inside `pub fn new` (no instance yet), and also a
    // valid choice elsewhere for inherently-static helpers — Rust
    // accepts both `obj.foo()` and `T::foo(...)` when `foo` doesn't
    // take a receiver, but the static form is unambiguous.
    //
    // The same routing applies unconditionally inside class methods
    // (`def self.X` bodies): Ruby's `self` *is* the class there, so
    // every `self.method(args)` is class-level dispatch.
    if matches!(&*r.node, ExprNode::SelfRef) && (constructor_alias.is_some() || is_static_method(method) || in_class_method()) {
        // Callee-back-propagation: when the callee's declared param[i]
        // is `Hash<K, V>` and the arg expression is a Var whose
        // `local_var_ty` is a different `Hash<K', V'>` (or
        // body-typer-derived but with mismatched K/V), insert a
        // `into_iter().map().collect()` transform. A local Hash of
        // Strings handed to `render_attrs` is the canonical case: the
        // local is `HashMap<&str, String>` (from a `{k: "v"}.to_h`
        // literal), render_attrs takes `HashMap<String, serde_json::Value>`.
        let mut coerced: Vec<String> = args
            .iter()
            .enumerate()
            .map(|(i, a)| coerce_arg_for_class_method(effective_method, i, a))
            .collect();
        // Trailing default-arg pad for sibling class-method calls that
        // omit a param carrying a source-level default. Ruby
        // `image_path(source)` relies on `def self.image_path(source,
        // skip_pipeline: false)`, but rust emits `skip_pipeline` as a
        // required positional — so the omitted arg must be filled with
        // its Ty default (`false`). Mirrors the controller-shim pad
        // below and the Const-recv branch's `param_tys` padding, which
        // this self-call branch previously lacked (→ E0061).
        // `current_class_method_param_tys` is keyed by method name and
        // keeps Keyword params, so the trailing `skip_pipeline` slot is
        // present; the range is empty (a no-op) when the caller already
        // supplies every positional.
        if let Some(param_tys) = current_class_method_param_tys(effective_method) {
            for i in coerced.len()..param_tys.len() {
                match omitted_arg(super::class_method_param_default(effective_method, i), &param_tys[i], None) {
                    Some(d) => coerced.push(d),
                    None => break,
                }
            }
        }
        // A module-mode method is a free function: there is no `Self`
        // to dispatch through, and its siblings are reached through the
        // module — `self::name`, which a parameter or local of the same
        // name cannot shadow, as it would a bare `name(…)`.
        let path = if super::in_free_function() { "self::" } else { "Self::" };
        return format!("{path}{rewritten_method}({})", coerced.join(", "));
    }
    // Callee-back-propagation for two recv shapes:
    //
    // 1. **SelfRef instance method** (`self.set_id(arg)`): callee is
    //    a sibling method on the current class. Use
    //    `CLASS_METHOD_PARAM_TYS` (populated by `library.rs` at class
    //    emit start) to look up the param Tys. Closes the lowered
    //    model `self.set_id(row["id"])` shape (Value → i64 coercion).
    // 2. **Const class method** (`Db::escape_string(self.body)`):
    //    callee is in a hand-written runtime module not surfaced
    //    through the per-class registry. Hardcoded
    //    `external_class_method_param_tys` covers Db today; future
    //    modules add entries as their sites surface.
    let mut recv_s = emit_send_recv(r);
    // A bare parameter receives the call directly. Its binding must allow
    // an &mut self borrow even when Ruby never reassigns the local.
    if let ExprNode::Var { name, .. } = &*r.node
        && let Some(crate::ty::Ty::Class { id, .. }) = super::param_ty(name.as_str())
        && super::current_emit_ctx().is_some_and(|ctx| {
            let class = id.0.as_str().rsplit("::").next().unwrap();
            ctx.generic_classes.get(class).is_some_and(|info| info.mutating.contains(method))
        })
    {
        super::mark_iter_mut_param(name.as_str());
    }
    let final_args: Vec<String> = if matches!(&*r.node, ExprNode::SelfRef) {
        let mut out: Vec<String> = args
            .iter()
            .enumerate()
            .map(|(i, a)| coerce_arg_for_class_method(effective_method, i, a))
            .collect();
        // Trailing default-arg pad for AC::Base controller shims —
        // Ruby `head :sym` (no kwargs) and `head :sym, content_type:`
        // (with kwargs) call the same method, but the rust shim has
        // fixed arity. `controller_shim_arity` reports the declared
        // count; `controller_shim_method_param_ty` gives the Ty per
        // index. `synth_default_for_ty` produces the literal
        // (`HashMap::new()` for trailing opts). Without this padding,
        // 1-arg `self.head(:not_found)` sites trip E0061 once the shim
        // signature gains the kwargs param to absorb 2-arg calls.
        if let Some(arity) = dispatch::controller_shim_arity(effective_method) {
            for i in out.len()..arity {
                if let Some(pt) = dispatch::controller_shim_method_param_ty(effective_method, i) {
                    if let Some(d) = super::util::synth_default_for_ty(&pt) {
                        out.push(d);
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
        }
        // Sibling instance methods with omitted trailing defaults —
        // e.g. Base#lock! → `self.reload()` after #730 made
        // `reload(options = nil)`. Class-method SelfRef already pads
        // via `current_class_method_param_tys` above; instance SelfRef
        // previously only padded controller shims, so lock!'s bare
        // reload call emitted zero-arg against a one-arg rust sig
        // (Full-val compare(rust) E0061).
        if let Some(param_tys) = current_class_method_param_tys(effective_method) {
            for i in out.len()..param_tys.len() {
                match omitted_arg(super::class_method_param_default(effective_method, i), &param_tys[i], None) {
                    Some(d) => out.push(d),
                    None => break,
                }
            }
        }
        out
    } else if let Some(class) = registered_receiver(r, method, args) {
        let method = class_key.as_deref().unwrap_or(method);
        // Hand-written runtime sigs first (Db, Broadcasts), then the
        // cross-LC global registry keyed by (ClassName, method). No
        // current-class fallback: that table ignores the Const path, so
        // `AssociationReflection::new` inside Base would inherit
        // Base#initialize's arity and emit `None` for a Value param
        // (#832). Same-class Const calls resolve via the global registry.
        let param_tys = external_class_method_param_tys(class, method)
            .or_else(|| super::global_class_method_param_tys(class, method));
        if let Some(param_tys) = param_tys {
            let rich_params = super::global_class_method_params(class, method);
            let slots = argument_slots(args, rich_params.as_deref());
            let constant = matches!(&*r.node, ExprNode::Const { .. });
            let receiver = if method == "new" && constant { outer_ty } else { r.ty.as_ref() };

            // Ruby evaluates the receiver and arguments once in source order.
            // If Rust's positional call would reorder them, bind that tuple first.
            let reordered = slots.windows(2).any(|w| w[0].0 >= w[1].0);
            let (mut names, mut values) = (Vec::new(), Vec::new());
            // The match arm contains the receiver and the attached closure.
            // Avoid hiding a captured Ruby local with a generated binding.
            let mut prefix = "__rh_".to_owned();
            if reordered {
                while recv_s.contains(&prefix) || block.is_some_and(|b| uses_prefix(b, &prefix)) {
                    prefix.push('_');
                }
            }
            // Evaluate computed receivers first. Borrowing a local or field
            // this early would conflict with arguments that read from it.
            if reordered && !constant && !matches!(&*r.node,
                ExprNode::Var { .. } | ExprNode::Ivar { .. } | ExprNode::SelfRef)
            {
                let borrow = if super::is_global_mutating_method(method) { "&mut " } else { "&" };
                values.push(format!("{borrow}({recv_s})"));
                recv_s = format!("{prefix}recv");
                names.push(recv_s.clone());
            }
            let arity = slots.iter().map(|(i, _)| i + 1).max().unwrap_or(0);
            let mut out = vec![None; param_tys.len().max(arity)];
            for (n, (i, arg)) in slots.into_iter().enumerate() {
                let value = match param_tys.get(i) {
                    Some(pt) => registered_arg(arg, pt, receiver),
                    None => emit_expr(arg),
                };
                out[i] = Some(if reordered {
                    let name = format!("{prefix}arg{n}");
                    names.push(name.clone());
                    values.push(value);
                    name
                } else { value });
            }
            if reordered {
                *bindings = Some((names.join(", "), values.join(", ")));
            }
            for (i, pt) in param_tys.iter().enumerate() {
                if out[i].is_none() {
                    let default = super::global_class_method_param_default(class, method, i);
                    out[i] = omitted_arg(default, pt, receiver);
                    if out[i].is_none() { break; }
                }
            }
            out.into_iter().flatten().collect()
        } else {
            render_args()
        }
    } else if matches!(r.ty.as_ref(), Some(crate::ty::Ty::Class { .. }))
        && method.ends_with('=')
        && args.len() == 1
    {
        // Setter convention coercion for instance-Send recvs whose Ty
        // is a known class: `instance.set_<col>(value)` came from the
        // model lowerer's `attr_writer` shim, where the setter param
        // ty equals the column ty. rust emits `Ty::Str/Sym` params
        // as `&str`, but the lowerer hands String-shaped args at
        // sites like `instance.set_body(row.body())` (where
        // `row.body()` returns owned `String`). Wrap owned-String
        // sources with `&(...)` so the borrow matches. Non-Str
        // setter args (`set_id(i64)`) pass through unchanged.
        //
        // Heuristic — the Const-recv arm above uses an explicit
        // param-Tys table; for instance-Sends we don't have a global
        // sibling registry yet, so the setter-name + arg-Ty + owned-
        // node combo carries the same signal. Limited to one-arg
        // calls because that's the AR `set_<col>` shape; broader
        // setter shapes (multi-arg) can opt in later.
        let mut out: Vec<String> = Vec::with_capacity(1);
        let coerced = coerce_arg_for_param_ty(
            &args[0],
            // Use the arg's body-typer Ty as the param Ty: setter
            // params for Str cols are typed Str, matching the row
            // accessor's return Ty. For non-Str args the coerce
            // function returns the bare emit.
            args[0].ty.as_ref().unwrap_or(&crate::ty::Ty::Untyped),
        );
        out.push(coerced);
        out
    } else {
        render_args()
    };
    // No value constrains T in Maybe.new(nil). Make the inferred fallback
    // explicit when a chained call also supplies no expected result type.
    if method == "new" && matches!(&*r.node, ExprNode::Const { .. })
        && let Some(crate::ty::Ty::Class { id, args }) = outer_ty
        && args.iter().any(|a| matches!(a, crate::ty::Ty::Untyped))
        && id.0.as_str().rsplit("::").next() == Some(recv_s.as_str())
        && super::current_emit_ctx().is_some_and(|c| c.generic_classes.contains_key(&recv_s))
    {
        let types = args.iter().map(super::super::ty::rust_ty).collect::<Vec<_>>();
        recv_s.push_str(&format!("::<{}>", types.join(", ")));
    }
    // Static method dispatch — `Type.method(args)` in Ruby becomes
    // `Type::method(args)` in Rust when the receiver is a Const
    // (class/module reference). The `.` form binds to a value
    // receiver; `::` binds to a type.
    let dispatch = if matches!(&*r.node, ExprNode::Const { .. }) {
        "::"
    } else {
        "."
    };
    format!("{recv_s}{dispatch}{rewritten_method}({})", final_args.join(", "))
}

// A Ruby assignment yields its original RHS, even when the writer takes
// a wider type or reassigns the parameter. Bind the indices and RHS in
// order before converting the value for the unit-returning Rust writer.
fn writer_expression(path: &str, method: &str, args: &[Expr], params: &[crate::Ty]) -> Option<String> {
    let (rhs, indices) = args.split_last()?;
    let (formal, keys) = params.split_last()?;
    if indices.len() != keys.len() { return None; }
    // An ivar read may carry an extra nil layer from analysis. Ruby
    // returns the original RHS, whose storage is the declared field.
    let field = match &*rhs.node {
        ExprNode::Ivar { name } => super::ivar_field_ty(name.as_str()),
        _ => None,
    };
    let actual = field.as_ref().or(rhs.ty.as_ref()).unwrap_or(formal);
    let mut values = indices.iter().zip(keys)
        .map(|(index, ty)| coerce_arg_for_param_ty(index, ty)).collect::<Vec<_>>();
    let nil_tail = matches!(actual, crate::Ty::Nil) && super::in_return_tail()
        && super::current_return_ty().as_ref().is_some_and(super::util::is_option_ty);
    values.push(generic_value(rhs, actual));
    let mut names = (0..indices.len()).map(|i| format!("__rh_idx{i}")).collect::<Vec<_>>();
    names.push("__rh_rhs".into());
    let pattern = names.join(", ");
    *names.last_mut()? = if formal.is_stringish() {
        "&__rh_rhs".into()
    } else {
        tuple_component("__rh_rhs.clone()".into(), actual, formal)
    };
    let result = if nil_tail { "None" } else { "__rh_rhs" };
    Some(format!("match ({},) {{ ({pattern},) => {{ {path}::{method}({}); {result} }} }}",
        values.join(", "), names.join(", ")))
}

fn uses_prefix(e: &Expr, prefix: &str) -> bool {
    use crate::expr::LValue;
    match &*e.node {
        ExprNode::Var { name, .. }
        | ExprNode::Assign { target: LValue::Var { name, .. }, .. }
        | ExprNode::OpAssign { target: LValue::Var { name, .. }, .. }
            if name.as_str().starts_with(prefix) => return true,
        _ => {}
    }
    let mut found = false;
    e.node.for_each_child(&mut |child| found = found || uses_prefix(child, prefix));
    found
}

/// Inline `ViewHelpers::dom_id(record, suffix)` when `record`'s type
/// is a known concrete model. Rust2 emits per-model structs (Article,
/// Comment, …) but the runtime's `dom_id(record: Base, ...)` only
/// accepts the abstract `Base` struct — there's no enum/trait bridge
/// in either direction. The Ruby body is a one-liner format, so
/// inlining at the call site lets the per-model `.id()` accessor +
/// the snake_case'd class name (= the dom_prefix the lowerer
/// synthesizes for each model) carry the result directly.
///
/// Returns `None` for any non-matching shape — opaque-typed recv,
/// non-Const recv, recv-class without a Class Ty, etc. — so the
/// regular dispatch loop runs.
/// Resolve `ViewHelpers::html_escape(...)` at transpile time when the
/// argument is compile-time constant: a string literal, an integer
/// literal's `.to_s`, or an if/else whose branches are both string
/// literals. The runtime call scans + allocates a fresh `String` per
/// invocation (regex machinery included), paid on every render for
/// values that never change (roundhouse#32). The fold applies the
/// exact same character map as the runtime
/// (`runtime/ruby/action_view/view_helpers.rb` HTML_ESCAPES), so
/// emitted bytes are identical — the work just moves to emit time.
///
/// Returns `None` for dynamic args (model fields, helper results) —
/// those keep the runtime escape.
fn try_view_helpers_const_escape(
    recv: Option<&Expr>,
    method: &str,
    args: &[Expr],
) -> Option<String> {
    if method != "html_escape" || args.len() != 1 {
        return None;
    }
    let r = recv?;
    let ExprNode::Const { path } = &*r.node else { return None };
    if path.last().map(|s| s.as_str()) != Some("ViewHelpers") {
        return None;
    }
    fold_const_escape(&args[0])
}

/// Matches Ruby's CGI.escapeHTML map (HTML_ESCAPES in
/// `runtime/ruby/action_view/view_helpers.rb`): `'` becomes the
/// numeric `&#39;`, not the named `&apos;`.
fn html_escape_const(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

fn fold_const_escape(arg: &Expr) -> Option<String> {
    // Peek through Cast wrappers (same pattern as the dom_id peephole).
    let inner = if let ExprNode::Cast { value, .. } = &*arg.node {
        value
    } else {
        arg
    };
    match &*inner.node {
        ExprNode::Lit { value: crate::expr::Literal::Str { value } } => {
            // `{:?}` renders a valid Rust string literal with quotes
            // and escapes.
            Some(format!("{:?}", html_escape_const(value)))
        }
        // `4.to_s` — digits never need escaping; fold to the rendered
        // literal.
        ExprNode::Send { recv: Some(r), method, args, .. }
            if method.as_str() == "to_s" && args.is_empty() =>
        {
            match &*r.node {
                ExprNode::Lit { value: crate::expr::Literal::Int { value } } => {
                    Some(format!("{:?}", value.to_string()))
                }
                _ => None,
            }
        }
        // `if cond { "a" } else { "b" }` with literal branches — escape
        // each branch at emit time, keep the cond dynamic.
        ExprNode::If { cond, then_branch, else_branch } => {
            let t = fold_const_escape(then_branch)?;
            let f = fold_const_escape(else_branch)?;
            Some(format!("if {} {{ {t} }} else {{ {f} }}", emit_expr(cond)))
        }
        _ => None,
    }
}

// Source defaults occupy the same storage as explicit arguments, including
// class parameters inferred from other arguments to the constructor.
fn bound_param(param_ty: &crate::ty::Ty, receiver: Option<&crate::ty::Ty>) -> Option<crate::ty::Ty> {
    let bound @ crate::ty::Ty::Class { id, args } = receiver? else { return None };
    (!args.is_empty() && param_ty.class_binder(id).is_some()).then(|| param_ty.subst_self(bound))
}

fn registered_arg(arg: &Expr, param_ty: &crate::ty::Ty, receiver: Option<&crate::ty::Ty>) -> String {
    match bound_param(param_ty, receiver) {
        Some(storage) => generic_value(arg, &storage),
        None => coerce_arg_for_param_ty(arg, param_ty),
    }
}

fn omitted_arg(default: Option<Expr>, param_ty: &crate::ty::Ty, receiver: Option<&crate::ty::Ty>) -> Option<String> {
    let Some(default) = default else {
        return synth_default_for_ty(bound_param(param_ty, receiver).as_ref().unwrap_or(param_ty));
    };
    if !is_constant_default(&default) {
        // Not the type's own empty value: `size = compute` is not 0.
        return Some(crate::emit::diagnostics::report_unsupported(
            default.span,
            "rust",
            "default argument",
            "a call leaves this parameter to a default that is computed, which Rust has no place to compute",
        ));
    }
    Some(registered_arg(&default, param_ty, receiver))
}

fn is_constant_default(default: &Expr) -> bool {
    match &*default.node {
        ExprNode::Lit { .. } => true,
        ExprNode::Array { elements, .. } => elements.iter().all(is_constant_default),
        ExprNode::Hash { entries, .. } => entries.iter().all(|(k, v)| is_constant_default(k) && is_constant_default(v)),
        _ => false,
    }
}

fn try_view_helpers_dom_id(
    recv: Option<&Expr>,
    method: &str,
    args: &[Expr],
) -> Option<String> {
    if method != "dom_id" {
        return None;
    }
    let r = recv?;
    let ExprNode::Const { path } = &*r.node else { return None };
    if path.last().map(|s| s.as_str()) != Some("ViewHelpers") {
        return None;
    }
    if args.is_empty() || args.len() > 2 {
        return None;
    }
    let record = &args[0];
    let class_name = match record.ty.as_ref()? {
        crate::ty::Ty::Class { id, .. } => id.0.as_str().to_string(),
        _ => return None,
    };
    // Skip the runtime Base itself — when called with `Base`, fall
    // through to the runtime helper (the abstract method raises, but
    // that's the runtime's contract, not the peephole's concern).
    if class_name == "Base" || class_name == "ActiveRecord::Base" {
        return None;
    }
    let prefix = crate::naming::snake_case(
        class_name.rsplit("::").next().unwrap_or(class_name.as_str()),
    );
    let record_s = emit_expr(record);
    // Not the id of an unsaved record, which is 0: Rails answers `new_article`, or the suffix in place of `new`
    let named = |unsaved: &str, saved: &str| {
        format!("match {record_s}.clone().id() {{ 0 => \"{unsaved}_{prefix}\".to_string(), __id => format!(\"{saved}{prefix}_{{}}\", __id) }}")
    };
    if args.len() == 1 {
        return Some(named("new", ""));
    }
    // 2-arg `dom_id(record, suffix)`. Suffix at IR level is either a
    // literal Sym/Str (the lowerer threads `:comments_count` through
    // as-is) or — rarely — a dynamic expression. Inline the literal
    // form into the format! string for the cleanest emit; bail on
    // dynamic shapes so the call falls back to the runtime helper
    // (which we'd need to make generic for those to compile, but no
    // real-blog site hits them today).
    let suffix = &args[1];
    // Peek through Cast wrappers — `lower::ty_coerce_insertion` may have
    // wrapped the literal suffix in `Cast(arg, Option<Sym>)` since
    // `dom_id`'s second param is declared `Symbol?`. The peephole's
    // suffix-literal extraction needs to see the inner Lit shape.
    let suffix_inner = if let ExprNode::Cast { value, .. } = &*suffix.node {
        value
    } else {
        suffix
    };
    let suffix_lit: Option<&str> = match &*suffix_inner.node {
        ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => Some(value.as_str()),
        ExprNode::Lit { value: crate::expr::Literal::Str { value } } => Some(value.as_str()),
        _ => None,
    };
    let suffix_lit = suffix_lit?;
    Some(named(suffix_lit, &format!("{suffix_lit}_")))
}

/// Keep source order, tagging each argument with its destination slot.
/// Without declared keywords a trailing hash is an ordinary positional value.
fn argument_slots<'a>(
    args: &'a [Expr],
    params: Option<&[crate::ty::Param]>,
) -> Vec<(usize, &'a Expr)> {
    use crate::expr::Literal;
    use crate::ty::ParamKind;
    let positional = || args.iter().enumerate().collect();
    let (head, entries) = crate::emit::shared::args::split_trailing_kwargs(args);
    let (Some(entries), Some(params)) = (entries, params) else { return positional() };
    let keywords: crate::det::HashMap<_, _> = params.iter().enumerate().skip(head.len())
        .filter(|(_, p)| matches!(p.kind, ParamKind::Keyword { .. }))
        .map(|(i, p)| (p.name.as_str(), i))
        .collect();
    if keywords.is_empty() { return positional(); }
    let mut slots: Vec<_> = head.iter().enumerate().collect();
    for (key, arg) in entries {
        let name = match &*key.node {
            ExprNode::Lit { value: Literal::Sym { value } } => value.as_str(),
            ExprNode::Lit { value: Literal::Str { value } } => value.as_str(),
            _ => return positional(),
        };
        if let Some(&i) = keywords.get(name) {
            slots.push((i, arg));
        }
    }
    slots
}

// Indexing returns the stored element. The extra nil for a missing
// Ruby index does not create an Option around the Rust element.
pub(super) fn array_element_is_optional(array: &Expr) -> Option<bool> {
    let field = match &*array.node {
        ExprNode::Ivar { name } => super::ivar_field_ty(name.as_str()),
        _ => None,
    };
    match field.as_ref().or(array.ty.as_ref()).map(super::util::peel_nil) {
        Some(crate::ty::Ty::Array { elem }) => Some(super::util::is_option_ty(elem)),
        _ => None,
    }
}

/// Does `arg` read an element out of an Array by integer index?
///
/// Ruby's `Array#[]` answers nil past the end, so the IR types every
/// such read `T | Nil` — accurately. rust does NOT emit an Option for
/// it, though: `vec[(i) as usize].clone()` panics out of range and
/// hands back an owned `T`. The two facts together make the nilable
/// TYPE a lie about the emitted VALUE, and any Option-shaped coercion
/// keyed off it (`.as_deref()`, `.unwrap_or`) lands on a `String` that
/// has no such method.
///
/// The router's `dotted[dotted.length - 1]` is the case that found
/// this: passed to a `(String) -> bool` predicate, it emitted
/// `ext.clone().as_deref().unwrap_or("")`.
pub(crate) fn is_array_index_read(arg: &Expr) -> bool {
    use crate::ty::Ty;
    // `emit_expr` renders a Var read as `name.clone()`, so an index read
    // reaches here either bare or already assigned to a local. Only the
    // direct form is decidable here; a local's recorded type is the
    // body-typer's business.
    let ExprNode::Send { recv: Some(r), method, args, .. } = &*arg.node else {
        return false;
    };
    method.as_str() == "[]"
        && args.len() == 1
        && matches!(r.ty.as_ref(), Some(Ty::Array { .. }))
        && matches!(args[0].ty.as_ref(), Some(Ty::Int))
}

/// A raised constant's Ruby name, nested in the class being emitted when
/// written bare inside it (`raise InvalidLocale` inside `I18n`).
fn raised_class_name(path: &[crate::ident::Symbol]) -> String {
    let joined = path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::");
    if path.len() > 1 {
        return joined;
    }
    match super::current_ruby_class_name() {
        Some(owner) if !owner.is_empty() && !is_core_exception(&joined) => format!("{owner}::{joined}"),
        _ => joined,
    }
}

fn is_core_exception(name: &str) -> bool {
    matches!(name, "StandardError" | "Exception" | "TypeError" | "NameError" | "NoMethodError" | "KeyError" | "RangeError" | "ZeroDivisionError" | "FrozenError" | "StopIteration")
}

/// `record.respond_to?(:name)` on a model, answered at emit time from
/// the emitted program, as `defined_const_fold` answers `defined?`: the
/// model's lowered methods (its column readers and writers, associations
/// and the app's own `def`s), the transpiled `ActiveRecord::Base`, and
/// the methods the Rust model shim adds. A Rust struct has no runtime
/// method table to ask. The receiver is still evaluated once, for any
/// effect it has. Anything else (a computed name, a receiver that is not
/// a model) keeps the ordinary dispatch.
fn model_respond_to(recv: Option<&Expr>, method: &str, args: &[Expr], block: Option<&Expr>) -> Option<String> {
    use crate::expr::Literal;
    if method != "respond_to?" || block.is_some() {
        return None;
    }
    let recv = recv?;
    let [arg] = args else { return None };
    let ExprNode::Lit { value: Literal::Sym { value: name } } = &*arg.node else { return None };
    let Some(crate::ty::Ty::Class { id, .. }) = recv.ty.as_ref() else { return None };
    let ctx = super::current_emit_ctx()?;
    let class = id.0.as_str().rsplit("::").next().unwrap_or(id.0.as_str());
    let methods = ctx.global_class_methods.get(class)?;
    // A model: the lowered class carries its table.
    if !methods.contains_key("table_name") {
        return None;
    }
    // Instance methods only: `global_class_methods` also holds class
    // methods (`Shelf.labelled`, `Base.find`), which an instance does
    // not respond to.
    let name = name.as_str();
    let instance_has = |class: &str| {
        ctx.global_instance_methods.get(class).is_some_and(|ms| ms.contains(name))
    };
    let responds = instance_has(class)
        || instance_has("Base")
        || crate::emit::rust::MODEL_SHIM_INSTANCE_METHODS.contains(&name);
    Some(format!("{{ let _ = &({}); {responds} }}", emit_expr(recv)))
}
