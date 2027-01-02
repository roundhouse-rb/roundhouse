//! `rust` expression emit — `Expr` IR → Rust source-text.
//!
//! Phase 2.1 scope: minimal handling for the inflector body shape
//! (Lit, Var, Send `==`, StringInterp, If). Extended file-by-file
//! through Phase 2 as each runtime file forces new IR shapes.

use crate::expr::{Expr, ExprNode, InterpPart, LValue};

mod assign;
mod control;
mod core_calls;
pub(crate) mod literal;
mod send;
pub(crate) mod util;
use assign::emit_assign;
use control::{emit_bool_op, emit_case, emit_if, emit_return, emit_seq, emit_while};
use super::ctx::InitializerScope;
use literal::{emit_array, emit_closure, emit_hash, emit_string_interp};
pub(super) use control::{owned_literal, with_case_tail_option};
pub(super) use literal::emit_literal;
use send::{cast_via_value_for_union, coerce_arg_for_field_ty, emit_send};
pub(super) use send::{aligned_args, coerce_arg_for_param_ty, is_array_index_read, rust_emits_session_or_flash_get, value_container_literal};
pub(super) use util::sanitize_ident;
use util::{indent, is_copy_ty, is_option_of, peel_nil, value_narrowing_coercion};

thread_local! {
    /// Pipeline-global emit context — install slot for `with_emit_ctx`.
    /// Holds `None` outside the install scope; `Some(Rc<EmitCtx>)`
    /// inside. All other emit state (per-class, per-method, transient
    /// render flags) lives as fields on the `EmitCtx` and is reachable
    /// via `current_emit_ctx()`.
    ///
    /// This is the only thread-local in rust emit after #24 Phases
    /// 1–4. It cannot itself move onto `EmitCtx` because it's the
    /// install point that publishes the `EmitCtx` to the rest of the
    /// emit code.
    static EMIT_CTX: std::cell::RefCell<Option<std::rc::Rc<super::EmitCtx>>> =
        std::cell::RefCell::new(None);
}

pub(super) fn with_param_types<F, R>(types: crate::det::HashMap<String, crate::ty::Ty>, f: F) -> R
where
    F: FnOnce() -> R,
{
    let ctx = current_emit_ctx().expect("with_param_types called outside with_emit_ctx");
    let prev = std::mem::replace(&mut *ctx.param_types.borrow_mut(), types);
    let r = f();
    *ctx.param_types.borrow_mut() = prev;
    r
}

pub(super) fn param_ty(name: &str) -> Option<crate::ty::Ty> {
    current_emit_ctx().and_then(|ctx| ctx.param_types.borrow().get(name).cloned())
}

/// A block with no parameter of any kind. `|*args|`, `|a = 1|`, `|k:|`
/// and `|&b|` leave `params` empty too, and their body reads a name the
/// `_` closure wouldn't bind.
fn no_params_at_all(
    params: &[crate::ident::Symbol],
    rest_param: &Option<crate::ident::Symbol>,
    extra_params: &[crate::dialect::Param],
    block_param: &Option<crate::ident::Symbol>,
) -> bool {
    params.is_empty() && rest_param.is_none() && extra_params.is_empty() && block_param.is_none()
}

/// Run a method-body emit and return, alongside its result, the params
/// it borrowed with `iter_mut()` (see `EmitCtx::iter_mut_params`).
pub(super) fn with_iter_mut_params<F, R>(f: F) -> (R, crate::det::HashSet<String>)
where
    F: FnOnce() -> R,
{
    let ctx = current_emit_ctx().expect("with_iter_mut_params called outside with_emit_ctx");
    let prev = std::mem::take(&mut *ctx.iter_mut_params.borrow_mut());
    let r = f();
    let used = std::mem::replace(&mut *ctx.iter_mut_params.borrow_mut(), prev);
    (r, used)
}

fn mark_iter_mut_param(name: &str) {
    let ctx = current_emit_ctx().expect("mark_iter_mut_param called outside with_emit_ctx");
    ctx.iter_mut_params.borrow_mut().insert(name.to_string());
}

pub(super) fn is_nil_test(method: &str, args: &[Expr]) -> bool {
    (method == "nil?" && args.is_empty()) || (matches!(method, "==" | "!=")
        && matches!(args, [arg] if matches!(&*arg.node, ExprNode::Lit { value: crate::expr::Literal::Nil })))
}

// These two Ruby reads have the same missing-key and stored-nil
// semantics. Keep the validation pass and the emitted nil test in sync.
pub(super) fn nullable_lookup_value(e: &Expr) -> Option<&crate::Ty> {
    let ExprNode::Send { recv: Some(map), method, args, block: None, .. } = &*e.node else { return None };
    match (method.as_str(), args.as_slice()) {
        ("[]", [_]) => {}
        ("fetch", [_, default]) if matches!(&*default.node, ExprNode::Lit { value: crate::expr::Literal::Nil }) => {}
        _ => return None,
    }
    let crate::Ty::Hash { value, .. } = map.ty.as_ref()?.peel_nilable() else { return None };
    Some(value)
}

fn is_rebound_var(name: &str) -> bool {
    current_emit_ctx()
        .map(|ctx| ctx.rebound_vars.borrow().contains(name))
        .unwrap_or(false)
}

pub(super) fn mark_rebound_var(name: &str) {
    // Not an Option any more: `raise … if err.nil?` leaves the exception itself in `err`
    RESCUED_VARS.with(|v| if let Some(opt) = v.borrow_mut().get_mut(name) { *opt = false });
    let ctx = current_emit_ctx().expect("mark_rebound_var called outside with_emit_ctx");
    ctx.rebound_vars.borrow_mut().insert(name.to_string());
}

pub(super) fn local_var_ty(name: &str) -> Option<crate::ty::Ty> {
    current_emit_ctx().and_then(|ctx| ctx.local_var_types.borrow().get(name).cloned())
}

pub(super) fn mark_local_var_ty(name: &str, ty: crate::ty::Ty) {
    let ctx = current_emit_ctx().expect("mark_local_var_ty called outside with_emit_ctx");
    ctx.local_var_types.borrow_mut().insert(name.to_string(), ty);
}

/// Rust indexing returns the stored element without Ruby's extra nil
/// for a missing index. Follow aliases and branches with matching storage.
pub(super) fn indexed_storage(
    e: &Expr, local: &impl Fn(&str) -> Option<crate::ty::Ty>,
) -> Option<crate::ty::Ty> {
    let ty = e.ty.as_ref()?;
    match &*e.node {
        ExprNode::Var { name, .. } => local(name.as_str())
            .filter(|t| t == ty || is_option_of(ty, t))
            .or_else(|| util::bounded_class_param(ty).map(|_| ty.clone())),
        ExprNode::Seq { exprs } => indexed_storage(exprs.last()?, local),
        ExprNode::If { then_branch, else_branch, .. } => {
            let t = indexed_storage(then_branch, local)?;
            (indexed_storage(else_branch, local)? == t).then_some(t)
        }
        ExprNode::Case { arms, .. } => {
            let (first, rest) = arms.split_first()?;
            let t = indexed_storage(&first.body, local)?;
            rest.iter().all(|arm| indexed_storage(&arm.body, local).as_ref() == Some(&t)).then_some(t)
        }
        _ if is_array_index_read(e) => Some(ty.peel_nilable().clone()),
        // A typed call in the other arm already has its declared result.
        _ => util::bounded_class_param(ty).map(|_| ty.clone()),
    }
}

/// Lookup a Var's declared type. Returns the function param's declared
/// Ty if present, else the most recent local assignment's RHS ty
/// recorded by the Seq emit. Used by the narrowing-aware Var read so
/// the same `.clone().unwrap()` Option-unwrap fires for `params =
/// match_pattern(...)` locals as for function params declared
/// `Option<T>` in RBS.
pub(super) fn var_decl_ty(name: &str) -> Option<crate::ty::Ty> {
    param_ty(name).or_else(|| local_var_ty(name))
}

// A block parameter shadows the method binding only inside the block.
// Use the stored element type: Array[T?] binds Option<T> even if a method
// parameter with the same name is a bare T (and vice versa).
fn emit_array_body(array: &Expr, param: &str, body: impl FnOnce() -> String) -> String {
    if let Some(crate::ty::Ty::Array { elem }) = array.ty.as_ref().map(peel_nil)
        && util::bounded_class_param(elem).is_some()
        && param != "_"
        && var_decl_ty(param).is_some()
        && let Some(ctx) = current_emit_ctx()
    {
        let mut types = ctx.param_types.borrow().clone();
        types.insert(param.to_owned(), (**elem).clone());
        return with_rebound_vars_scope(|| {
            ctx.local_var_types.borrow_mut().remove(param);
            ctx.rebound_vars.borrow_mut().remove(param);
            with_param_types(types, body)
        });
    }
    body()
}

/// Shared narrowing-write-back: when the body-typer narrowed `name`
/// from its declared `Option<T>` to `T` (or from `Untyped`→`T` via
/// `is_a?`), produce the unwrap-shape that exposes the narrowed runtime
/// value to downstream coercion. `narrowed_ty` is the Expr's `.ty`
/// (post-narrowing) at the use site; `name` is the binding identifier.
///
/// Returns `None` when no narrowing transformation applies, leaving the
/// caller to emit the bare identifier.
///
/// Called from both `ExprNode::Var` reads and the bareword param-read
/// shortcut in `emit_send` (`Send { recv: None, method, args: [] }`
/// where the lowerer emits implicit-self param references in view
/// partials).
pub(super) fn narrowed_param_read(
    name: &str,
    narrowed_ty: Option<&crate::ty::Ty>,
) -> Option<String> {
    let narrowed = narrowed_ty?;
    // A local shadow may replace a nullable parameter with a concrete
    // value, or hold a different Option. Narrow the actual Rust binding.
    let declared = if is_declared_var(name) {
        local_var_ty(name).or_else(|| param_ty(name))?
    } else {
        var_decl_ty(name)?
    };
    if is_option_of(&declared, narrowed) && !is_rebound_var(name) {
        return Some(format!("{}.clone().unwrap()", util::escape_rust_keyword(name)));
    }
    if matches!(declared, crate::ty::Ty::Untyped) {
        if let Some(coerce) = value_narrowing_coercion(narrowed) {
            return Some(format!("{}.{coerce}", util::escape_rust_keyword(name)));
        }
    }
    None
}

/// Snapshot the current REBOUND_VARS + LOCAL_VAR_TYPES, run `f`, then
/// restore the snapshot. Used by Seq emit to scope let-Some rebinds
/// and local declarations to the current Seq — nested blocks shouldn't
/// leak their bindings outward, and the surrounding emit shouldn't see
/// declarations from a child Seq.
pub(super) fn with_rebound_vars_scope<F, R>(f: F) -> R
where
    F: FnOnce() -> R,
{
    let ctx = current_emit_ctx().expect("with_rebound_vars_scope called outside with_emit_ctx");
    let prev_rebound = ctx.rebound_vars.borrow().clone();
    let prev_locals = ctx.local_var_types.borrow().clone();
    let r = f();
    *ctx.rebound_vars.borrow_mut() = prev_rebound;
    *ctx.local_var_types.borrow_mut() = prev_locals;
    r
}

pub(super) fn with_current_return_ty<F, R>(ty: Option<crate::ty::Ty>, f: F) -> R
where
    F: FnOnce() -> R,
{
    let ctx = current_emit_ctx().expect("with_current_return_ty called outside with_emit_ctx");
    let prev = std::mem::replace(&mut *ctx.current_return_ty.borrow_mut(), ty);
    let r = f();
    *ctx.current_return_ty.borrow_mut() = prev;
    r
}

pub(super) fn current_return_is_option() -> bool {
    current_emit_ctx()
        .map(|ctx| {
            matches!(
                ctx.current_return_ty.borrow().as_ref(),
                Some(crate::ty::Ty::Union { variants }) if variants.iter().any(|v| matches!(v, crate::ty::Ty::Nil))
            )
        })
        .unwrap_or(false)
}

/// True when the enclosing function returns unit (`()` — declared
/// `-> void` in RBS, `Ty::Nil` in IR). The trailing `nil` of a void-
/// shaped Ruby method's body needs to emit as `()` (or nothing),
/// NOT as `None` (which is the Option::None constructor and would
/// produce an E0308 in a void function context).
pub(super) fn current_return_is_unit() -> bool {
    current_emit_ctx()
        .map(|ctx| matches!(ctx.current_return_ty.borrow().as_ref(), Some(crate::ty::Ty::Nil)))
        .unwrap_or(false)
}

/// Run `f` with the module-singleton emit mode active. Used by
/// `library.rs` when the class shape signals a Ruby
/// `class << self; ... end` (every method is a class method).
/// `thread_local` selects the request-scoped slot shape (per-ivar
/// `thread_local!` `RefCell<Option<T>>`) over the default global
/// `Mutex<Option<T>>` — see `library.rs::REQUEST_SCOPED_SINGLETONS`.
pub(super) fn with_module_singleton<F, R>(active: bool, thread_local: bool, f: F) -> R
where
    F: FnOnce() -> R,
{
    let ctx = current_emit_ctx().expect("with_module_singleton called outside with_emit_ctx");
    let prev = ctx.in_module_singleton.replace(active);
    let prev_tl = ctx.module_singleton_thread_local.replace(thread_local);
    let r = f();
    ctx.in_module_singleton.set(prev);
    ctx.module_singleton_thread_local.set(prev_tl);
    r
}

pub(super) fn in_module_singleton() -> bool {
    current_emit_ctx()
        .map(|ctx| ctx.in_module_singleton.get())
        .unwrap_or(false)
}

pub(super) fn module_singleton_thread_local() -> bool {
    current_emit_ctx()
        .map(|ctx| ctx.module_singleton_thread_local.get())
        .unwrap_or(false)
}

/// Keyed read on a thread-local module-singleton Hash ivar
/// (`@slots[k]` / `@slots.fetch(k, ...)` inside a request-scoped
/// singleton like ViewHelpers). The generic Ivar-read emit clones the
/// whole map out of the slot before indexing — for the slot store
/// that means copying the entire rendered page body on every
/// `get_yield` (roundhouse#32). This form borrows in place and clones
/// only the looked-up value. Returns the rendered
/// `Option<V>`-producing expression, or `None` when the shape doesn't
/// match (caller falls through to the generic emit).
pub(super) fn module_singleton_hash_get(recv: &Expr, key_s: &str) -> Option<String> {
    if !in_module_singleton() || !module_singleton_thread_local() {
        return None;
    }
    let ExprNode::Ivar { name } = &*recv.node else { return None };
    let slot = module_singleton_slot_name(name.as_str());
    Some(format!(
        "{slot}.with(|__s| __s.borrow().as_ref().and_then(|__m| __m.get({key_s}).cloned()))"
    ))
}

/// Slot identifier for an ivar in module-singleton emit. `@adapter`
/// → `ADAPTER`. Mirrors the SCREAMING_SNAKE Rust convention for
/// statics; the `_` stripping handles Ruby's leading-underscore
/// ivars (`@_foo` → `FOO`) and tail-underscore predicates aren't a
/// shape `attr_accessor` produces.
pub(super) fn module_singleton_slot_name(ivar: &str) -> String {
    ivar.trim_start_matches('_').to_uppercase()
}

/// Look up the declared field type for `name` within the struct
/// currently being emitted. `None` outside class-body scope or for
/// names not in the ivar table. Reads through `EmitCtx::ivar_types`
/// (Phase 2 of #24); returns `None` if no `EmitCtx` is installed
/// (early decide-pass walks run outside `with_emit_ctx` and don't
/// touch ivars).
pub(super) fn ivar_field_ty(name: &str) -> Option<crate::ty::Ty> {
    current_emit_ctx().and_then(|ctx| ctx.ivar_types.borrow().get(name).cloned())
}

/// Run `f` with the supplied ivar→type table active. Used by
/// `library.rs` to scope each `impl` block's emit. Swaps
/// `EmitCtx::ivar_types` with save-restore (Phase 2 of #24).
/// Must be called inside `with_emit_ctx` — panics otherwise.
pub(super) fn with_ivar_types<F, R>(types: crate::det::HashMap<String, crate::ty::Ty>, f: F) -> R
where
    F: FnOnce() -> R,
{
    let ctx = current_emit_ctx().expect("with_ivar_types called outside with_emit_ctx");
    let prev = std::mem::replace(&mut *ctx.ivar_types.borrow_mut(), types);
    let r = f();
    *ctx.ivar_types.borrow_mut() = prev;
    r
}

pub(super) fn with_constructor_mode<F, R>(fields: Vec<String>, f: F) -> R
where
    F: FnOnce() -> R,
{
    let ctx = current_emit_ctx().expect("with_constructor_mode called outside with_emit_ctx");
    let prev_mode = ctx.in_constructor.replace(true);
    let prev_fields = std::mem::replace(&mut *ctx.constructor_fields.borrow_mut(), fields);
    let r = f();
    ctx.in_constructor.set(prev_mode);
    *ctx.constructor_fields.borrow_mut() = prev_fields;
    r
}

/// Per-method emit scope: pre-walks `body` to identify multi-assign
/// VarIds (rendered with `let mut`), resets the declared-vars set,
/// and runs `f`. Used by `method.rs` around the body emit so each
/// method gets its own var-scope without leaking into the next.
pub(super) fn with_method_scope<F, R>(body: &Expr, f: F) -> R
where
    F: FnOnce() -> R,
{
    let mut counts: crate::det::HashMap<String, usize> =
        crate::det::HashMap::default();
    collect_var_assign_counts(body, &mut counts);
    let mut mut_vars: crate::det::HashSet<String> = counts
        .into_iter()
        .filter_map(|(name, n)| if n > 1 { Some(name) } else { None })
        .collect();
    // Vars used as the receiver of any Send call: the method may
    // take `&mut self` (e.g. `instance.save()` on a freshly-bound
    // `let instance = Self::new(...)`). Without `let mut`, the
    // borrow checker rejects with E0596. Conservative — flags every
    // method-receiver use as mut, even read-only ones. Rust emits a
    // benign `unused_mut` warning for those; the alternative would
    // require receiver-aware Ty inspection (whether `save` takes
    // `&mut self` vs `&self`) which the body-typer doesn't surface.
    collect_var_send_receivers(body, &mut mut_vars);
    // The clone-on-multi-read decision is now in
    // `decide::last_use::stamp` — it stamps `CLONE_AT` per Var read
    // node, replacing the per-method `CLONE_VARS` thread-local set
    // that used to live here. See Stage 3 of #22.
    let ctx = current_emit_ctx().expect("with_method_scope called outside with_emit_ctx");
    let prev_mut = std::mem::replace(&mut *ctx.mut_vars.borrow_mut(), mut_vars);
    let prev_declared = std::mem::replace(
        &mut *ctx.declared_vars.borrow_mut(),
        crate::det::HashSet::default(),
    );
    let prev_back_prop = std::mem::replace(
        &mut *ctx.back_propagated_hash_locals.borrow_mut(),
        crate::det::HashSet::default(),
    );
    let prev_rescued = RESCUED_VARS.with(|v| std::mem::take(&mut *v.borrow_mut()));
    let r = f();
    RESCUED_VARS.with(|v| *v.borrow_mut() = prev_rescued);
    *ctx.mut_vars.borrow_mut() = prev_mut;
    *ctx.declared_vars.borrow_mut() = prev_declared;
    *ctx.back_propagated_hash_locals.borrow_mut() = prev_back_prop;
    r
}

/// Emit a Send's *immediate* recv. When the recv is a Var (or a Send
/// shape that resolves to a bare param read — Ruby implicit-self), set
/// `SUPPRESS_VAR_CLONE` for the duration so the Var arm skips its
/// multi-read `.clone()` append. Auto-ref handles `&self`/`&mut self`
/// at recv positions; the explicit clone was breaking `&mut self`
/// setters (fixture loader `instance.set_id(...)`). Falls through to
/// plain `emit_expr` for non-Var recvs — Consts and sub-Sends manage
/// their own recv emission.
pub(super) fn emit_send_recv(r: &Expr) -> String {
    let is_bare_var = matches!(&*r.node, ExprNode::Var { .. });
    let s = if !is_bare_var {
        emit_expr(r)
    } else {
        let ctx = current_emit_ctx().expect("emit_send_recv called outside with_emit_ctx");
        let prev = ctx.suppress_var_clone.replace(true);
        let s = emit_expr(r);
        ctx.suppress_var_clone.set(prev);
        s
    };
    wrap_if_needs_parens(r, s)
}

/// Stage 1 (#22): consult the `NEEDS_PARENS` bit stamped by the
/// decide pass and wrap if set. Used by `emit_send_recv` and by
/// any other site that places an Expr's emit in a Rust *primary-
/// demanding* position (binary-op LHS, `as` cast LHS, unary
/// operand). The bit's semantics are "this Expr's emit shape is
/// non-primary, wrap it when chained as a recv-equivalent".
pub(super) fn wrap_if_needs_parens(e: &Expr, emitted: String) -> String {
    if e.decisions & super::decide::bits::NEEDS_PARENS != 0 {
        format!("({emitted})")
    } else {
        emitted
    }
}

fn collect_var_send_receivers(
    e: &Expr,
    out: &mut crate::det::HashSet<String>,
) {
    match &*e.node {
        ExprNode::Send { recv, args, block, .. } => {
            if let Some(r) = recv {
                if let ExprNode::Var { name, .. } = &*r.node {
                    out.insert(name.as_str().to_string());
                }
                collect_var_send_receivers(r, out);
            }
            args.iter().for_each(|a| collect_var_send_receivers(a, out));
            if let Some(b) = block { collect_var_send_receivers(b, out); }
        }
        ExprNode::Assign { target, value } => {
            if let LValue::Attr { recv, .. } | LValue::Index { recv, .. } = target {
                collect_var_send_receivers(recv, out);
            }
            collect_var_send_receivers(value, out);
        }
        ExprNode::Seq { exprs } => exprs.iter().for_each(|e| collect_var_send_receivers(e, out)),
        ExprNode::If { cond, then_branch, else_branch } => {
            collect_var_send_receivers(cond, out);
            collect_var_send_receivers(then_branch, out);
            collect_var_send_receivers(else_branch, out);
        }
        ExprNode::While { cond, body, .. } => {
            collect_var_send_receivers(cond, out);
            collect_var_send_receivers(body, out);
        }
        ExprNode::Return { value } => collect_var_send_receivers(value, out),
        ExprNode::Hash { entries, .. } => entries.iter().for_each(|(k, v)| {
            collect_var_send_receivers(k, out);
            collect_var_send_receivers(v, out);
        }),
        ExprNode::Array { elements, .. } => {
            elements.iter().for_each(|e| collect_var_send_receivers(e, out))
        }
        ExprNode::StringInterp { parts } => parts.iter().for_each(|p| {
            if let InterpPart::Expr { expr } = p {
                collect_var_send_receivers(expr, out);
            }
        }),
        ExprNode::BoolOp { left, right, .. } => {
            collect_var_send_receivers(left, out);
            collect_var_send_receivers(right, out);
        }
        ExprNode::Lambda { body, .. } => collect_var_send_receivers(body, out),
        _ => {}
    }
}

fn collect_var_assign_counts(
    e: &Expr,
    out: &mut crate::det::HashMap<String, usize>,
) {
    match &*e.node {
        ExprNode::Assign { target: LValue::Var { name, .. }, .. }
        // `x += v` reassigns `x` (it desugars to `x = x + v`), so it
        // counts toward `let mut` exactly as the spelled-out form does.
        | ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } => {
            *out.entry(name.as_str().to_string()).or_insert(0) += 1;
        }
        _ => {}
    }
    // Every child, block bodies included: a block's `x = true` writes
    // the method's `x` from inside the closure it emits as.
    e.node.for_each_child(&mut |c| collect_var_assign_counts(c, out));
}

pub(super) fn render_self_literal() -> String {
    let ctx = current_emit_ctx().expect("render_self_literal called outside with_emit_ctx");
    let fields = ctx.constructor_fields.borrow();
    if fields.is_empty() {
        "Self {}".to_string()
    } else {
        format!("Self {{ {} }}", fields.join(", "))
    }
}

pub(super) fn with_constructor_helpers<F, R>(helpers: crate::det::HashMap<String, String>, f: F) -> R
where F: FnOnce() -> R {
    let ctx = current_emit_ctx().expect("constructor helpers outside emit context");
    let prev = ctx.constructor_helpers.replace(helpers);
    let result = f();
    ctx.constructor_helpers.replace(prev);
    result
}

/// Run `f` with `methods` registered as the current class's static-
/// method set. Used by `library.rs::emit_library_class` to scope the
/// static-method dispatch decision to the impl block being rendered.
pub(super) fn with_static_methods<F, R>(
    methods: crate::det::HashSet<String>,
    f: F,
) -> R
where
    F: FnOnce() -> R,
{
    let ctx = current_emit_ctx().expect("with_static_methods called outside with_emit_ctx");
    let prev = std::mem::replace(&mut *ctx.static_methods.borrow_mut(), methods);
    let r = f();
    *ctx.static_methods.borrow_mut() = prev;
    r
}

/// Set the current class's method-name → positional-param-Tys
/// table for the duration of `f`. Used by `library.rs` to seed the
/// `Self::method(args)` arg-coercion lookup in emit_send. Swaps
/// `EmitCtx::class_method_param_tys` with save-restore (Phase 2 of
/// #24). Must be called inside `with_emit_ctx`.
pub(super) fn with_class_method_param_tys<F, R>(
    name: &str,
    map: crate::det::HashMap<String, Vec<crate::ty::Ty>>,
    defaults: crate::det::HashMap<String, Vec<Option<Expr>>>,
    f: F,
) -> R
where
    F: FnOnce() -> R,
{
    let ctx = current_emit_ctx().expect("with_class_method_param_tys called outside with_emit_ctx");
    let enclosing = ctx.enclosing_class.replace(name.to_owned());
    let prev = std::mem::replace(&mut *ctx.class_method_param_tys.borrow_mut(), map);
    let prev_defaults = std::mem::replace(&mut *ctx.class_method_defaults.borrow_mut(), defaults);
    let r = f();
    ctx.enclosing_class.replace(enclosing);
    *ctx.class_method_param_tys.borrow_mut() = prev;
    *ctx.class_method_defaults.borrow_mut() = prev_defaults;
    r
}

pub(super) fn class_method_param_default(method: &str, idx: usize) -> Option<Expr> {
    current_emit_ctx().and_then(|ctx| ctx.class_method_defaults.borrow().get(method)?.get(idx)?.clone())
}

/// Look up the current class's method param types by method name.
/// Returns None outside any class scope or when the method isn't
/// in the current class's table. Reads through
/// `EmitCtx::class_method_param_tys` (Phase 2 of #24).
pub(super) fn class_method_param_ty(method: &str, idx: usize) -> Option<crate::ty::Ty> {
    current_emit_ctx().and_then(|ctx| {
        ctx.class_method_param_tys
            .borrow()
            .get(method)
            .and_then(|tys| tys.get(idx).cloned())
    })
}

/// Return the full Vec of positional param Tys for a method in the
/// current class. Used by the Const-recv dispatch to check arity
/// + pad missing trailing args with defaults — Ruby's `def
/// initialize(attrs = {})` accepts zero-arg `Article.new`, but
/// Rust requires the explicit `HashMap::new()` default.
pub(super) fn current_class_method_param_tys(method: &str) -> Option<Vec<crate::ty::Ty>> {
    current_emit_ctx()
        .and_then(|ctx| ctx.class_method_param_tys.borrow().get(method).cloned())
}

/// Run `f` with the `EmitCtx` installed. Used by `rust.rs::emit`
/// to wrap the per-file emit loop once the global registries are
/// built. Save-restore semantics: nested calls (rare — only the
/// outermost emit invocation today) cleanly stack.
pub(crate) fn with_emit_ctx<F, R>(ctx: super::EmitCtx, f: F) -> R
where
    F: FnOnce() -> R,
{
    let ctx = std::rc::Rc::new(ctx);
    let prev = EMIT_CTX.with(|c| c.replace(Some(ctx)));
    let r = f();
    EMIT_CTX.with(|c| *c.borrow_mut() = prev);
    r
}

/// Borrow the currently-installed `EmitCtx`, if any. Used by
/// decide-pass walkers (#22 Stage 4) that run inside `with_emit_ctx`
/// and consult the global registries by reference rather than via
/// the per-accessor thread-local pattern. Returns `None` outside
/// the `with_emit_ctx` scope.
pub(crate) fn current_emit_ctx() -> Option<std::rc::Rc<super::EmitCtx>> {
    EMIT_CTX.with(|c| c.borrow().clone())
}

/// Per-position default lookup for a callee in another class.
pub(super) fn global_class_method_param_default(
    class: &str,
    method: &str,
    idx: usize,
) -> Option<Expr> {
    EMIT_CTX.with(|c| {
        c.borrow()
            .as_ref()
            .and_then(|ctx| ctx.lookup_param_default(class, method, idx))
    })
}

/// Cross-class lookup: `(ClassName, method) → Vec<Ty>` for a callee
/// in a different LC than the currently-emitting class. Used by the
/// Const-recv dispatch as a fallback when the local
/// `current_class_method_param_tys` misses (the callee isn't a
/// sibling method on the same class). Returns the full positional-
/// param Ty list; emit_send pads missing trailing args via
/// `synth_default_for_ty`.
pub(super) fn global_class_method_param_tys(
    class: &str,
    method: &str,
) -> Option<Vec<crate::ty::Ty>> {
    EMIT_CTX.with(|c| {
        c.borrow()
            .as_ref()
            .and_then(|ctx| ctx.lookup_param_tys(class, method))
    })
}

/// Rich variant of `global_class_method_param_tys` returning the
/// full `Param` list (name + ty + kind). The kwargs-unpack pre-pass
/// in send-dispatch uses this to map a trailing-kwargs Hash literal
/// onto Keyword-param positions by name.
pub(super) fn global_class_method_params(
    class: &str,
    method: &str,
) -> Option<Vec<crate::ty::Param>> {
    EMIT_CTX.with(|c| {
        c.borrow()
            .as_ref()
            .and_then(|ctx| ctx.lookup_params(class, method))
    })
}

fn in_constructor() -> bool {
    current_emit_ctx()
        .map(|ctx| ctx.in_constructor.get())
        .unwrap_or(false)
}

thread_local! {
    static CURRENT_RUBY_CLASS: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// The Ruby name of the library class being emitted, for a raise that names a sibling bare.
pub(crate) fn set_current_ruby_class_name(name: &str) {
    CURRENT_RUBY_CLASS.with(|c| *c.borrow_mut() = name.to_string());
}

pub(super) fn current_ruby_class_name() -> Option<String> {
    CURRENT_RUBY_CLASS.with(|c| Some(c.borrow().clone()).filter(|s| !s.is_empty()))
}

fn in_class_method() -> bool {
    current_emit_ctx()
        .map(|ctx| ctx.in_class_method.get())
        .unwrap_or(false)
}

pub(super) fn with_class_method_scope<F, R>(f: F) -> R
where
    F: FnOnce() -> R,
{
    let ctx = current_emit_ctx().expect("with_class_method_scope called outside with_emit_ctx");
    let prev = ctx.in_class_method.replace(true);
    let r = f();
    ctx.in_class_method.set(prev);
    r
}

pub(super) fn in_free_function() -> bool {
    current_emit_ctx()
        .map(|ctx| ctx.in_free_function.get())
        .unwrap_or(false)
}

pub(super) fn with_free_function_scope<F, R>(f: F) -> R
where
    F: FnOnce() -> R,
{
    let ctx = current_emit_ctx().expect("with_free_function_scope called outside with_emit_ctx");
    let prev = ctx.in_free_function.replace(true);
    let r = f();
    ctx.in_free_function.set(prev);
    r
}

pub(super) fn current_return_ty() -> Option<crate::ty::Ty> {
    current_emit_ctx().and_then(|ctx| ctx.current_return_ty.borrow().clone())
}

pub(super) fn is_declared_var(name: &str) -> bool {
    current_emit_ctx()
        .map(|ctx| ctx.declared_vars.borrow().contains(name))
        .unwrap_or(false)
}

pub(super) fn declare_var(name: String) {
    let ctx = current_emit_ctx().expect("declare_var called outside with_emit_ctx");
    ctx.declared_vars.borrow_mut().insert(name);
}

pub(super) fn is_mut_var(name: &str) -> bool {
    current_emit_ctx()
        .map(|ctx| ctx.mut_vars.borrow().contains(name))
        .unwrap_or(false)
}

/// Program-global: is `name` a `mutates_self`-flagged method on any
/// class? Populated by `collect_global_class_methods`. See
/// `EmitCtx::global_mutating_methods`.
pub(super) fn is_global_mutating_method(name: &str) -> bool {
    current_emit_ctx()
        .map(|ctx| ctx.global_mutating_methods.contains(name))
        .unwrap_or(false)
}

/// True when an `each`-block body mutates its element — it calls a
/// `mutates_self`-flagged method on the block param. Canonical case is
/// the eager-load distribute loop's `a._preload_<assoc>(group)`. Such a
/// block must iterate the receiver with `iter_mut()` over the ORIGINAL
/// (no defensive `.clone()`); otherwise the `&mut self` writes land on
/// a throwaway clone and are silently dropped (roundhouse#40). Walks
/// the structural node kinds an `each` block uses; unrecognized shapes
/// return `false`, conservatively falling back to the cloning path.
fn each_block_mutates_param(body: &Expr, param: &str) -> bool {
    fn walk(e: &Expr, param: &str) -> bool {
        match &*e.node {
            ExprNode::Send { recv, method, args, block, .. } => {
                if let Some(r) = recv {
                    if matches!(&*r.node, ExprNode::Var { name, .. } if name.as_str() == param)
                        && is_global_mutating_method(method.as_str())
                    {
                        return true;
                    }
                    if walk(r, param) {
                        return true;
                    }
                }
                args.iter().any(|a| walk(a, param))
                    || block.as_ref().map(|b| walk(b, param)).unwrap_or(false)
            }
            ExprNode::Seq { exprs } => exprs.iter().any(|x| walk(x, param)),
            ExprNode::If { cond, then_branch, else_branch } => {
                walk(cond, param) || walk(then_branch, param) || walk(else_branch, param)
            }
            ExprNode::Assign { value, .. } | ExprNode::OpAssign { value, .. } => walk(value, param),
            ExprNode::Lambda { body, .. } => walk(body, param),
            ExprNode::Let { value, body, .. } => walk(value, param) || walk(body, param),
            ExprNode::Return { value }
            | ExprNode::Raise { value }
            | ExprNode::Splat { value }
            | ExprNode::KeywordSplat { value } => {
                walk(value, param)
            }
            ExprNode::BoolOp { left, right, .. } => walk(left, param) || walk(right, param),
            ExprNode::While { cond, body, .. } => walk(cond, param) || walk(body, param),
            ExprNode::Array { elements, .. } => elements.iter().any(|x| walk(x, param)),
            ExprNode::Hash { entries, .. } => {
                entries.iter().any(|(k, v)| walk(k, param) || walk(v, param))
            }
            _ => false,
        }
    }
    walk(body, param)
}

pub(super) fn record_back_propagated_hash(name: String) {
    let ctx = current_emit_ctx().expect("record_back_propagated_hash called outside with_emit_ctx");
    ctx.back_propagated_hash_locals.borrow_mut().insert(name);
}

pub(super) fn is_back_propagated_hash(name: &str) -> bool {
    current_emit_ctx()
        .map(|ctx| ctx.back_propagated_hash_locals.borrow().contains(name))
        .unwrap_or(false)
}

pub(super) fn in_return_tail() -> bool {
    current_emit_ctx()
        .map(|ctx| ctx.in_return_tail.get())
        .unwrap_or(false)
}

/// Set the return-tail flag and run `f`. Used by `method.rs` around
/// the body emit of non-constructor instance methods, so the body's
/// top-level expression (or `Seq` tail / `Return` value) is recognized
/// as the function's return value.
pub(super) fn with_return_tail<F, R>(value: bool, f: F) -> R
where
    F: FnOnce() -> R,
{
    let ctx = current_emit_ctx().expect("with_return_tail called outside with_emit_ctx");
    let prev = ctx.in_return_tail.replace(value);
    let r = f();
    ctx.in_return_tail.set(prev);
    r
}

pub(super) fn is_static_method(name: &str) -> bool {
    current_emit_ctx()
        .map(|ctx| ctx.static_methods.borrow().contains(name))
        .unwrap_or(false)
}

pub(super) fn emit_expr(e: &Expr) -> String {
    // Public entry clears IN_RETURN_TAIL: any caller recursing into a
    // child expression is, by default, not in return tail. The Seq /
    // Return / If arms re-enable the flag for their tail children via
    // `emit_expr_tail`.
    let raw = with_return_tail(false, || emit_expr_inner(e));
    apply_str_coercion(raw, e)
}

/// Tail-preserving emit. Caller is responsible for ensuring this is
/// invoked only at tail positions of the enclosing function (e.g.,
/// `Seq`'s last expression, `Return`'s value, `If`'s branches when
/// the `If` itself is in tail position).
pub(super) fn emit_expr_tail(e: &Expr) -> String {
    if discarded_initializer_tail() {
        match &*e.node {
            ExprNode::Ivar { .. } | ExprNode::Var { .. } | ExprNode::Lit { .. } => return "()".into(),
            // No aggregate escapes initialize. Evaluate its children in Ruby
            // order without moving fields into a temporary Vec or HashMap.
            ExprNode::Array { .. } | ExprNode::Hash { .. } => {
                let mut statements = Vec::new();
                e.node.for_each_child(&mut |child| {
                    let text = emit_expr_tail(child);
                    if text != "()" {
                        statements.push(text);
                    }
                });
                // A local introduced in an element remains visible after
                // the literal. Do not introduce a Rust block around it.
                return if statements.is_empty() { "()".into() } else { statements.join("; ") };
            }
            _ => {}
        }
    }
    // String coloring doesn't propagate an owned expectation into lambdas.
    // A literal or captured parameter may be borrowed on either exit path.
    if in_return_tail() && matches!(&*e.node, ExprNode::Lit { .. } | ExprNode::Var { .. })
        && current_emit_ctx().is_some_and(|ctx| ctx.initializer_scope.get() == Some(InitializerScope::Lambda))
        && current_return_ty().is_some_and(|ty| ty.is_stringish())
        && e.ty.as_ref().is_some_and(|ty| ty.is_stringish()) && !has_str_coercion(e)
    {
        return format!("{}.to_string()", emit_send_recv(e));
    }
    apply_str_coercion(emit_expr_inner(e), e)
}

fn discarded_initializer_tail() -> bool {
    in_return_tail() && current_emit_ctx().is_some_and(|ctx| ctx.initializer_scope.get() == Some(InitializerScope::Method))
}

/// Wrap `raw` with the str-coercion shape stamped by the decide
/// pass (`emit/rust/decide/str_color.rs`). Single application
/// point so per-node match arms in `emit_expr_inner` can keep
/// producing the natural non-coerced shape; coercions land here
/// based on the `STR_TO_OWNED` / `STR_BORROW` bits once and don't
/// have to be re-derived per node kind.
///
/// Defensive parens around the inner emit keep the surrounding
/// expression context safe — `&` and `.to_string()` both have
/// surprising precedence when the inner is a method-call chain or
/// arithmetic expression.
fn apply_str_coercion(raw: String, e: &Expr) -> String {
    if e.decisions & super::decide::bits::STR_TO_OWNED != 0 {
        format!("({raw}).to_string()")
    } else if e.decisions & super::decide::bits::STR_BORROW != 0 {
        format!("&({raw})")
    } else {
        raw
    }
}

/// `true` when the str_color decide pass stamped a coercion bit
/// (`STR_TO_OWNED` or `STR_BORROW`) on `e`. Peephole gates in
/// `literal.rs`, `assign.rs`, `control.rs`, `send/coerce.rs` use
/// this to skip their own ad-hoc `.to_string()` insertions —
/// otherwise the literal site would double-coerce on top of the
/// decide pass's wrap.
pub(super) fn has_str_coercion(e: &Expr) -> bool {
    e.decisions
        & (super::decide::bits::STR_TO_OWNED | super::decide::bits::STR_BORROW)
        != 0
}

fn with_native_loop<R>(active: bool, f: impl FnOnce() -> R) -> R {
    let ctx = current_emit_ctx().expect("native loop outside with_emit_ctx");
    let previous = ctx.in_native_loop.replace(active);
    let result = f();
    ctx.in_native_loop.set(previous);
    result
}

// A borrowed iterator element cannot be stored in an output container
// or passed to an owned Value parameter. Do not change the borrow mode
// for calls on the element itself (in particular, mutation of model rows).
fn item_passed_by_value(body: &Expr, param: &str) -> bool {
    if let ExprNode::Assign { target: crate::expr::LValue::Index { index, .. }, value } = &*body.node
        && [index, value].iter().any(|e| matches!(&*e.node, ExprNode::Var { name, .. } if name.as_str() == param))
    {
        return true;
    }
    // A captured Value is cloned inside a nested iterator. Match its owned
    // representation on either side of equality (no Value == &Value impl).
    if let ExprNode::Send { recv: Some(recv), method, args, .. } = &*body.node
        && matches!(method.as_str(), "==" | "!=")
        && matches!(&*recv.node, ExprNode::Var { name, .. } if name.as_str() == param)
        && recv.ty.as_ref().is_some_and(super::ty::rust_value_shaped)
        && args.first().and_then(|arg| arg.ty.as_ref()).is_some_and(super::ty::rust_value_shaped)
    {
        return true;
    }
    if let ExprNode::Send { recv, method, args, .. } = &*body.node
        // Hash#include? probes a borrowed key. Array#include? compares an owned item.
        && !(method.as_str() == "include?"
            && matches!(recv.as_ref().and_then(|r| r.ty.as_ref()).map(crate::Ty::peel_nilable),
                Some(crate::Ty::Hash { .. })))
        && args.iter().any(|arg| {
            matches!(&*arg.node, ExprNode::Var { name, .. } if name.as_str() == param)
                && (matches!(method.as_str(), "[]=" | "<<" | "push" | "include?")
                    || arg
                        .ty
                        .as_ref()
                        .is_some_and(super::ty::rust_value_shaped))
        })
    {
        return true;
    }
    if matches!(&*body.node, ExprNode::Lambda { .. }) {
        return false;
    }
    let mut found = false;
    body.node
        .for_each_child(&mut |child| found = found || item_passed_by_value(child, param));
    found
}

// Like initialize itself, a loop discards its body's value on each
// iteration. A predicate or a strict lambda still consumes its result.
fn emit_iteration_body(body: &Expr) -> String {
    if current_emit_ctx().is_some_and(|ctx| ctx.initializer_scope.get() == Some(InitializerScope::Method)) {
        with_return_tail(true, || emit_expr_tail(body))
    } else {
        emit_expr(body)
    }
}

fn emit_loop_body(body: &Expr, param: Option<&str>) -> String {
    with_native_loop(true, || with_declared_vars_scope(|| {
        if let Some(name) = param {
            declare_var(name.to_owned());
        }
        emit_iteration_body(body)
    }))
}

/// A generic read keeps its concrete storage up to the method boundary.
/// Match the same return sites when collecting serialization bounds.
pub(super) fn boxes_generic_return(e: &Expr, ret: Option<&crate::ty::Ty>) -> bool {
    let Some(ty) = e.ty.as_ref() else { return false };
    matches!(ret, Some(crate::ty::Ty::Untyped))
        && ty.contains_class_param()
        && match &*e.node {
            ExprNode::Array { .. } | ExprNode::Hash { .. } => true,
            // A mixed union is already stored as Value. Preserve the normal
            // tail read, including the clone required by a borrowed field.
            ExprNode::Ivar { .. } | ExprNode::Var { .. } | ExprNode::Send { .. } =>
                !super::ty::rust_value_shaped(ty),
            _ => false,
        }
}

/// Render a Rust expression node after shared complete-call primitive classification.
fn emit_expr_inner(e: &Expr) -> String {
    if in_return_tail() && boxes_generic_return(e, current_return_ty().as_ref()) {
        // Analysis may add nil to a field read even when the declared
        // field already stores the whole union as a JSON value.
        if let ExprNode::Ivar { name } = &*e.node
            && ivar_field_ty(name.as_str()).as_ref().is_some_and(super::ty::rust_value_shaped)
        {
            return format!("{}.clone()", emit_expr(e));
        }
        // emit_expr clears the tail flag, so the read is borrowed only once.
        return send::into_value(e, &emit_expr);
    }
    let native_loop = current_emit_ctx().is_some_and(|ctx| ctx.in_native_loop.get());
    if native_loop && matches!(&*e.node, ExprNode::Lambda { .. } | ExprNode::Send { block: Some(_), .. }) {
        return with_native_loop(false, || emit_expr_inner(e));
    }
    if let Some(s) = rescued_expr(e) {
        return s;
    }
    if let Some(s) = crate::emit::shared::utf8_chr::emit(e, crate::emit::shared::utf8_chr::Target::Rust, emit_expr) {
        return s;
    }
    if let Some(s) = crate::emit::shared::string_bytes::emit(e, crate::emit::shared::string_bytes::Target::Rust, emit_expr) {
        return s;
    }
    if let Some(s) = core_calls::emit(e) {
        return s;
    }
    // Without an enclosing sequence the whole test (including both
    // branches of an if) is the scope that needs the receiver's locals.
    if matches!(&*e.node, ExprNode::If { .. } | ExprNode::Send { .. })
        && let Some((prefix, test)) = control::split_nil_test(e)
    {
        return with_declared_vars_scope(|| {
            let mut lines: Vec<_> = prefix.iter().map(|stmt| format!("{};", emit_expr(stmt))).collect();
            lines.push(emit_expr_inner(&test));
            format!("{{ {} }}", lines.join("\n"))
        });
    }
    match &*e.node {
        ExprNode::Lit { value } => emit_literal(value),
        ExprNode::Var { name, .. } => {
            // Narrowing write-back: when the body-typer narrows
            // `content_type` (Option<String>) to `String` inside an
            // `unless content_type.nil?` body, e.ty reflects the
            // narrowed type but the Rust binding is still
            // `Option<String>` (per the function signature). Insert
            // `.clone().unwrap()` so the rendered RHS matches what
            // downstream coercion paths see in `e.ty`. Only fires when
            // the param table declares Option-shape AND the narrowed
            // e.ty is the unwrapped variant — the common nil-narrowing
            // pattern. The `.clone()` keeps the binding usable on
            // multiple reads in the same scope.
            let n = name.as_str();
            if let Some(s) = narrowed_param_read(n, e.ty.as_ref()) {
                return s;
            }
            // Local-Var narrowing-from-Value: when the body-typer
            // narrows a Value-storage local (declared as
            // `serde_json::Value` / `Roundhouse::ParamValue`) to a
            // primitive via `is_a?(String/Integer/…)`, emit the
            // `serde_json::Value::as_<primitive>().unwrap()` conversion
            // at the Var read so the surrounding `if … { var } else
            // { default }` branches unify on the primitive's borrowed
            // form. Without this, the then-branch produces bare
            // `Value` and the else-branch produces the primitive — the
            // E0308 mismatch the `synth_from_raw`-emitted
            // `if raw_field.is_a?(String) { raw_field } else { "" }`
            // shape would otherwise trip. Restricted to primitive
            // narrowings (Str/Sym/Int/Bool/Float) — Hash/Array
            // narrowings keep their existing Cast-wrapped path.
            if let (Some(narrowed), Some(declared)) = (
                e.ty.as_ref(),
                local_var_ty(n).as_ref(),
            ) {
                use crate::ty::Ty;
                let declared_peeled = crate::emit::rust::expr::util::peel_nil(declared);
                let declared_is_value = matches!(declared_peeled, Ty::Untyped | Ty::Record { .. })
                    || matches!(
                        declared_peeled,
                        Ty::Class { id, .. } if id.0.as_str() == "Roundhouse::ParamValue"
                    );
                if declared_is_value {
                    let coercion = match narrowed {
                        Ty::Str | Ty::Sym => Some("as_str().unwrap()"),
                        Ty::Int => Some("as_i64().unwrap()"),
                        Ty::Float => Some("as_f64().unwrap()"),
                        Ty::Bool => Some("as_bool().unwrap()"),
                        _ => None,
                    };
                    if let Some(c) = coercion {
                        return format!("{}.{c}", util::escape_rust_keyword(n));
                    }
                }
            }
            // Stage 3 (#22): the `CLONE_AT` decide-pass bit is set
            // when this read site needs `.clone()` — the var is
            // read more than once in the method, this read is not
            // the lexically-last use of the name, and the value
            // type is non-Copy. Render appends `.clone()` unless we
            // are at a Send recv slot (auto-ref handles borrowing
            // there). Strict improvement over the prior name-set
            // approach, which over-cloned the lexically-last read.
            let at_send_recv = current_emit_ctx()
                .map(|ctx| ctx.suppress_var_clone.get())
                .unwrap_or(false);
            if e.decisions & super::decide::bits::CLONE_AT != 0 && !at_send_recv {
                return format!("{}.clone()", util::escape_rust_keyword(n));
            }
            util::escape_rust_keyword(n)
        }
        ExprNode::Ivar { name } => {
            if in_module_singleton() {
                // Module-singleton ivar read — pull through the
                // Mutex<Option<T>> slot emitted alongside the impl.
                // `clone().unwrap_or_default()` matches Ruby's "nil
                // until set" semantics: every read after a `set_X`
                // sees the latest value, reads before init return a
                // default (the field type's `Default::default()`).
                // Callers expect a non-Option return type per RBS;
                // `Option<T>` ivars stay None-able via the inner T.
                let slot = module_singleton_slot_name(name.as_str());
                if module_singleton_thread_local() {
                    // Request-scoped slot: borrow the thread-local
                    // RefCell instead of locking a process-wide mutex
                    // (which profiled as the dominant render-path
                    // serializer at c=64 — roundhouse#32).
                    return format!(
                        "{slot}.with(|__s| __s.borrow().clone()).unwrap_or_default()"
                    );
                }
                return format!(
                    "{slot}.lock().unwrap().clone().unwrap_or_default()"
                );
            }
            let name = crate::emit::rust::expr::util::escape_rust_keyword(name.as_str());
            if in_constructor() {
                name
            } else if in_return_tail()
                && matches!(e.ty.as_ref(), Some(t) if !is_copy_ty(t))
            {
                // Tail-position read of a non-Copy field would move
                // out of `&self`. `attr_reader`-shaped getters are the
                // canonical case (`def body; @body; end`); also kicks
                // in for any tail-`@x` body.
                format!("self.{name}.clone()")
            } else {
                format!("self.{name}")
            }
        }
        ExprNode::SelfRef => {
            if in_class_method() { "Self".to_string() } else { "self".to_string() }
        }
        ExprNode::Const { path } => {
            if let [namespace, class] = path.as_slice()
                && namespace.as_str() == "ActiveRecord"
                && let Some(runtime) = super::ty::bound_runtime_type(&format!("ActiveRecord::{class}"))
            {
                return runtime.to_owned();
            }
            // Rust uses file-as-module — `ActiveSupport::HashWithIndifferentAccess`
            // in source becomes `crate::hash_with_indifferent_access::
            // HashWithIndifferentAccess` at import time, while in-file
            // self-references use the bare type name. Strip the
            // namespace and emit the last segment; cross-file refs
            // surface as missing imports in later phases (Phase 3+
            // when the module-tree resolver lands).
            path.last().map(|s| s.to_string()).unwrap_or_default()
        }
        ExprNode::StringInterp { parts } => emit_string_interp(parts),
        ExprNode::If { cond, then_branch, else_branch } => emit_if(cond, then_branch, else_branch),
        ExprNode::Send { recv, method, args, block, .. } => {
            if is_nil_test(method.as_str(), args) && let Some(r) = recv {
                let predicate = if method.as_str() == "!=" { "is_some" } else { "is_none" };
                // A narrowed read can unwrap the stored Option. A hash
                // lookup also adds an Option for a missing key, even if
                // the value itself is a non-nullable collection.
                let optional = |ty: &crate::Ty| util::is_option_ty(ty) && ty.contains_class_param();
                // [] materializes a missing entry as JSON null. For
                // fetch(key, nil), both None and Some(Null) mean nil.
                if let ExprNode::Send { method: lookup, .. } = &*r.node
                    && nullable_lookup_value(r).is_some_and(|v| v.contains_class_param() && super::ty::rust_value_shaped(v))
                {
                    let negation = if method.as_str() == "!=" { "!" } else { "" };
                    let check = if lookup.as_str() == "fetch" { "is_none_or(|v| v.is_null())" } else { "is_null()" };
                    return format!("{negation}{}.{check}", emit_expr(r));
                }
                let test_option = match &*r.node {
                    ExprNode::Var { name, .. } => !is_rebound_var(name.as_str())
                        && local_var_ty(name.as_str()).or_else(|| param_ty(name.as_str())).as_ref().is_some_and(optional),
                    ExprNode::Ivar { name } => ivar_field_ty(name.as_str()).as_ref().is_some_and(optional),
                    _ => nullable_lookup_value(r).is_some_and(crate::Ty::contains_class_param)
                        || r.ty.as_ref().is_some_and(optional),
                };
                if test_option {
                    let value = match &*r.node {
                        ExprNode::Var { name, .. } => util::escape_rust_keyword(name.as_str()).to_string(),
                        _ => emit_expr(r),
                    };
                    return format!("{value}.{predicate}()");
                }
            }
            if method.as_str() == "any?"
                && args.is_empty()
                && let (Some(r), Some(b)) = (recv, block)
                && matches!(r.ty, Some(crate::Ty::Array { .. }))
                && current_emit_ctx().is_some_and(|c| c.bound_library)
                && let ExprNode::Lambda { params, body, .. } = &*b.node
                && params.len() == 1
                && body.ty == Some(crate::Ty::Bool)
            {
                return format!(
                    "{}.iter().any({})",
                    emit_expr(r),
                    literal::emit_closure(params, body, false)
                );
            }
            // `recv.each { ... }` on Hash / Vec — Ruby returns the
            // receiver after iterating; Rust has no `each` method on
            // these types. Emit as `.iter().for_each(...)` (Hash) /
            // `.iter_mut().for_each(...)` (Vec) so the closure
            // attaches against a stdlib method that accepts an
            // FnMut. For Hash, the closure params reshape into a
            // tuple destructure `|(k, v)|` to match `iter()`'s pair
            // yield. Recv-type-aware: only fires on the explicit
            // Vec/Hash receivers; untyped (serde_json::Value)
            // receivers fall through to the generic path (their
            // `.each` shape needs a per-value-shape bridge that's
            // separate work).
            let each = recv.as_ref().filter(|_| method.as_str() == "each" && args.is_empty());
            let (was_option, declared) = each.map(each_storage).unwrap_or_default();
            let native = each.is_some() && native_each_loop(e, was_option, declared.as_ref());
            if !native && let Some(block) = block
                && !is_strict_lambda(block)
                && let ExprNode::Lambda { body, .. } = &*block.node
                && let Some(ctx) = current_emit_ctx()
                && let Some(scope @ (InitializerScope::Method | InitializerScope::Lambda)) = ctx.initializer_scope.get()
                && has_return(body, |_| true)
            {
                let owner = if scope == InitializerScope::Lambda { "lambda" } else { "initialize" };
                ctx.initializer_scope.set(Some(InitializerScope::Intercepted(owner)));
            }
            let block_body = |body: &Expr| {
                if block.as_ref().is_some_and(is_strict_lambda) {
                    emit_lambda_body(body)
                } else if each.is_some() {
                    emit_iteration_body(body)
                } else {
                    emit_expr(body)
                }
            };
            if let Some(r) = each {
                let block_lambda: Option<(&[crate::ident::Symbol], &Expr, bool)> =
                    block.as_ref().and_then(|b| match &*b.node {
                        ExprNode::Lambda { params, rest_param, extra_params, block_param, body, .. } => {
                            Some((params.as_slice(), body, no_params_at_all(params, rest_param, extra_params, block_param)))
                        }
                        _ => None,
                    });
                if let Some((params, body, no_params)) = block_lambda {
                    if matches!(r.ty.as_ref(), Some(crate::ty::Ty::Hash { .. })) && params.len() == 2 {
                        let recv_s = emit_expr(r);
                        let k = params[0].as_str();
                        let v = params[1].as_str();
                        let mut body_s = block_body(body);
                        // Iteration borrows the map. A typed library value stored in
                        // another map needs the same ownership transfer as a JSON value.
                        if let Some(crate::ty::Ty::Hash { key, value }) = r.ty.as_ref()
                            && (super::ty::rust_value_shaped(value)
                                || (current_emit_ctx().is_some_and(|c| c.bound_library)
                                    && matches!(**value, crate::ty::Ty::Class { .. })))
                        {
                            if item_passed_by_value(body, v) {
                                body_s = format!("let {v} = {v}.clone();\n{body_s}");
                            }
                            if matches!(**key, crate::ty::Ty::Str | crate::ty::Ty::Sym)
                                && item_passed_by_value(body, k)
                            {
                                body_s = format!("let {k} = {k}.clone();\n{body_s}");
                            }
                        }
                        let closure = if body_s.contains('\n') {
                            let end = if body_s.trim_end().ends_with(';') { "" } else { ";" };
                            format!("|({k}, {v})| {{\n{}{end}\n}}", indent(&body_s, 1))
                        } else {
                            // Trailing `;` on the body so the closure
                            // produces `()`. `.for_each` requires
                            // `FnMut(&T) -> ()`; without the `;` the
                            // body's tail expression value becomes
                            // the closure return, which fails the
                            // unit-return signature on e.g.
                            // `records.each { |r| r.destroy }`.
                            format!("|({k}, {v})| {{ {body_s}; }}")
                        };
                        // `Hash<Untyped, Untyped>` is the post-narrowing
                        // shape `is_a?(Hash)` produces for a Value-typed
                        // var (analyze/body/narrowing.rs:122). Runtime
                        // storage stays `serde_json::Value`, which has
                        // no `.iter()` — route through `.as_object()`
                        // for a `serde_json::Map<String, Value>` whose
                        // `.iter()` yields `(&String, &Value)`.
                        let decl_value_shaped = matches!(
                            &*r.node,
                            ExprNode::Var { name, .. }
                                if var_decl_ty(name.as_str())
                                    .is_some_and(|t| super::ty::rust_value_shaped(&t))
                        );
                        let value_shaped = decl_value_shaped
                            || matches!(
                                r.ty.as_ref(),
                                Some(crate::ty::Ty::Hash { key, value })
                                    if matches!(**key, crate::ty::Ty::Untyped)
                                        && matches!(**value, crate::ty::Ty::Untyped)
                            );
                        if value_shaped {
                            // `.as_object()` yields a serde_json `Map`,
                            // which is a BTreeMap — iteration is already
                            // key-sorted (deterministic). Cloning the Map
                            // yields owned `(String, Value)` pairs so both
                            // read-only loops (`render_attrs`) and map
                            // inserts (`attrs[k] = v`) typecheck cleanly.
                            return format!(
                                "{recv_s}.as_object().unwrap().clone().into_iter().for_each({closure})"
                            );
                        }
                        // String-keyed `HashMap` iterates in a random
                        // per-run order. Several runtime-Ruby surfaces
                        // render observable output from a `Hash#each` —
                        // notably `render_attrs`, whose HTML attribute
                        // order feeds Turbo's `data-turbo-track="reload"`
                        // element comparison; an unstable order makes
                        // Turbo force a full page reload after every form
                        // submit, defeating Drive (the e2e turbo/cable
                        // specs). Iterate sorted keys for a stable order.
                        // Sorted≠Rails insertion order, but compare's DOM
                        // diff is attribute-order-insensitive (BTreeMap),
                        // so byte-parity is unaffected. Bind `_m` so the
                        // collected borrow outlives the (possibly cloned)
                        // temporary receiver. Mirrors the go fix.
                        // Both `Ty::Str` and `Ty::Sym` keys render as a
                        // `String` HashMap key (see ty.rs: `Ty::Sym =>
                        // String`), so a Symbol-keyed hash iterates in the
                        // same random per-run order and needs the same
                        // sort for deterministic attribute output (e.g.
                        // render_attrs, whose param is `Hash[Symbol, …]`).
                        let key_is_str = matches!(
                            r.ty.as_ref(),
                            Some(crate::ty::Ty::Hash { key, .. })
                                if matches!(**key, crate::ty::Ty::Str | crate::ty::Ty::Sym)
                        );
                        if key_is_str {
                            // A return in an ordinary block leaves the containing method.
                            // Preserve deterministic key order without a closure boundary.
                            if current_emit_ctx().is_some_and(|c| c.bound_library)
                                && block.as_ref().is_some_and(|b| !is_strict_lambda(b))
                                && has_return(body, |_| true)
                            {
                                return format!(
                                    "{{ let _m = {recv_s}; \
                                     let mut _items: Vec<_> = _m.iter().collect(); \
                                     _items.sort_by(|a, b| a.0.cmp(b.0)); \
                                     for ({k}, {v}) in _items {{ {body_s}; }} }}"
                                );
                            }
                            return format!(
                                "{{ let _m = {recv_s}; \
                                 let mut _items: Vec<_> = _m.iter().collect(); \
                                 _items.sort_by(|a, b| a.0.cmp(b.0)); \
                                 _items.into_iter().for_each({closure}); }}"
                            );
                        }
                        return format!("{recv_s}.iter().for_each({closure})");
                    }
                    let is_array_after_peel = matches!(
                        r.ty.as_ref().map(peel_nil),
                        Some(crate::ty::Ty::Array { .. })
                    );
                    // A block with no parameter runs once per element
                    // and binds none: the closure's parameter is `_`.
                    if is_array_after_peel && (params.len() == 1 || no_params) {
                        let p = params.first().map_or("_", |s| s.as_str());
                        // A block that mutates its element (calls a
                        // `mutates_self` method on the param — the
                        // `_preload_<assoc>` distribute loop) must
                        // iterate the ORIGINAL via `iter_mut()` with no
                        // defensive `.clone()`, or the `&mut self`
                        // writes land on a throwaway temporary and are
                        // silently dropped (roundhouse#40). Suppress the
                        // multi-read clone the way every Send recv does
                        // (`emit_send_recv`). Read-only blocks keep the
                        // cloning path: it's harmless there and the
                        // clone supplies the mutable temporary that
                        // non-`mut` bindings (view params) need for
                        // `iter_mut()`. Guarded on the receiver being a
                        // `mut` bare Var (the distribute loop's freshly
                        // built `let mut results`) so we never emit
                        // `iter_mut()` against a binding the borrow
                        // checker would reject.
                        let recv_mutated = !was_option
                            && each_block_mutates_param(body, p)
                            && matches!(&*r.node, ExprNode::Var { name, .. } if is_mut_var(name.as_str()));
                        let recv_s = if recv_mutated { emit_send_recv(r) } else { emit_expr(r) };
                        if native {
                            let param = (p != "_").then_some(p);
                            let mut assignments = crate::det::HashMap::default();
                            collect_var_assign_counts(body, &mut assignments);
                            let mutable = if param.is_some() && assignments.contains_key(p) { "mut " } else { "" };
                            let name = util::escape_rust_keyword(p);
                            if initializer_field_loop(r) {
                                // Borrow only for the current read. A helper can take
                                // &mut self, and the next iteration sees the live array.
                                let mut index = "__rh_index".to_string();
                                let mut reads = crate::det::HashSet::default();
                                collect_var_reads(body, &mut reads);
                                while index == p || reads.contains(&index) || assignments.contains_key(&index) {
                                    index.push('_');
                                }
                                let test = if param.is_some() {
                                    format!("let Some({mutable}{name}) = {recv_s}.get({index}).copied()")
                                } else {
                                    format!("{index} < {recv_s}.len()")
                                };
                                let body = emit_loop_body(body, param);
                                return format!(
                                    "{{ let mut {index} = 0; while {test} {{\n    {index} += 1;\n{};\n}} }}",
                                    indent(&body, 1)
                                );
                            }
                            let body = emit_loop_body(body, param);
                            let iter = match r.ty.as_ref() {
                                Some(crate::ty::Ty::Array { elem }) if is_copy_ty(elem) => "iter().copied()",
                                _ => "iter()",
                            };
                            return format!(
                                "for {mutable}{name} in ({recv_s}).{iter} {{\n{};\n}}",
                                indent(&body, 1)
                            );
                        }
                        let body_s = emit_array_body(r, p, || block_body(body));
                        let closure = if body_s.contains('\n') {
                            format!("|{p}| {{\n{};\n}}", indent(&body_s, 1))
                        } else {
                            format!("|{p}| {{ {body_s}; }}")
                        };
                        if let Some(declared) = declared {
                            // Not a second `.as_array()` for a param declared `Untyped`: its narrowed read already extracts the Vec.
                            if matches!(declared, crate::ty::Ty::Untyped) {
                                return format!("{recv_s}.into_iter().for_each({closure})");
                            }
                            return format!("{recv_s}.as_array().unwrap().clone().into_iter().for_each({closure})");
                        }
                        // `.iter().flatten().for_each(...)` for the
                        // Option recv so the closure receives `&T` from
                        // the inner Vec rather than `Vec<T>` from
                        // Option's iter (one item if Some). Read-only
                        // `iter()` because mutating-through-Option needs
                        // an as_mut + unwrap chain that's overkill for
                        // the read-only `parts << ...` framework Ruby.
                        let iter_chain = if was_option {
                            ".iter().flatten()"
                        } else if recv_mutated || !matches!(&*r.node, ExprNode::Ivar { .. }) {
                            ".iter_mut()"
                        } else {
                            // A field read in a `&self` method can't be
                            // borrowed mutably; the block only reads it.
                            ".iter()"
                        };
                        // No clone to borrow from (a single read, or a
                        // mutating block): the param binding itself is
                        // borrowed mutably, so the signature must
                        // declare it `mut`. A view reads a bare param
                        // as a receiverless Send (`emit_send`).
                        if iter_chain == ".iter_mut()" {
                            let param = match &*r.node {
                                ExprNode::Var { name, .. } => Some(name),
                                ExprNode::Send { recv: None, method, args, block: None, .. }
                                    if args.is_empty() => Some(method),
                                _ => None,
                            };
                            if let Some(name) = param {
                                if recv_s == util::escape_rust_keyword(name.as_str())
                                    && param_ty(name.as_str()).is_some()
                                {
                                    mark_iter_mut_param(name.as_str());
                                }
                            }
                        }
                        return format!("{recv_s}{iter_chain}.for_each({closure})");
                    }
                }
            }
            // `vec.map { |x| ... }` — Ruby returns a new Array of the
            // block's return value. Rust Vec has no `.map`; emit as
            // `.into_iter().map(...).collect::<Vec<_>>()`. The block's
            // body becomes a closure passed to Iterator::map.
            //
            // `into_iter` (not `iter`) so the closure receives the
            // element by value — matches Ruby's pass-by-value yield
            // and avoids forcing the block to `.clone()` everything
            // it reads from `x`. The receiver's owned-vs-borrowed
            // nature determines whether `into_iter` consumes; for
            // function-return Vec receivers (the common case here,
            // `adapter.all(...).map { ... }`) the temporary is moved
            // anyway.
            // `vec.find { |x| ... }`: the first element the block holds true for, or nil. Rust Vec has no `.find`
            if matches!(method.as_str(), "find" | "detect") && args.is_empty() {
                if let (Some(r), Some(b)) = (recv.as_ref(), block.as_ref()) {
                    if let (Some(crate::ty::Ty::Array { .. }), ExprNode::Lambda { params, body, .. }) = (r.ty.as_ref().map(peel_nil), &*b.node) {
                        if params.len() == 1 {
                            let p = params[0].as_str();
                            let field_ty = match &*r.node {
                                ExprNode::Ivar { name } => ivar_field_ty(name.as_str()),
                                _ => None,
                            };
                            let was_option = field_ty.or_else(|| r.ty.clone()).is_some_and(|t| util::is_option_ty(&t));
                            let iter = if was_option { ".iter().flatten()" } else { ".iter()" };
                            // Not the closure's own `&&T`: the body reads the element as the `&T` every other block here binds
                            return format!("{}{iter}.find(|__x| {{ let {p} = *__x; {} }}).cloned()", emit_expr(r), emit_array_body(r, p, || block_body(body)));
                        }
                    }
                }
            }
            if method.as_str() == "map" && args.is_empty() && recv.is_some() {
                let r = recv.as_ref().unwrap();
                if matches!(r.ty.as_ref().map(peel_nil), Some(crate::ty::Ty::Array { .. })) {
                    let block_lambda: Option<(&[crate::ident::Symbol], &Expr, bool)> =
                        block.as_ref().and_then(|b| match &*b.node {
                            ExprNode::Lambda { params, rest_param, extra_params, block_param, body, .. } => {
                                Some((params.as_slice(), body, no_params_at_all(params, rest_param, extra_params, block_param)))
                            }
                            _ => None,
                        });
                    if let Some((params, body, no_params)) = block_lambda {
                        // A block with no parameter maps each element
                        // to its value and binds none: `_`, as `each`.
                        if params.len() == 1 || no_params {
                            let recv_s = emit_expr(r);
                            let p = params.first().map_or("_", |s| s.as_str());
                            let body_s = emit_array_body(r, p, || block_body(body));
                            let closure = if body_s.contains('\n') {
                                format!("|{p}| {{\n{}\n}}", indent(&body_s, 1))
                            } else {
                                format!("|{p}| {{ {body_s} }}")
                            };
                            // `Option<Vec<T>>` recv — `.iter().flatten()`
                            // borrows the Option, yields `&Vec<T>` then
                            // `&T`. `iter` (not `into_iter`) so a follow-
                            // up `recv.each` against the same Option
                            // (the `javascript_importmap_tags` shape:
                            // `pins.map { ... }; pins.each { ... }`)
                            // doesn't trip a borrow-after-move. The
                            // closure receives `&T`; Display/Index on
                            // `&Value` matches Ruby's by-value yield.
                            let was_option = matches!(
                                r.ty.as_ref(),
                                Some(crate::ty::Ty::Union { variants })
                                    if variants.iter().any(|v| matches!(v, crate::ty::Ty::Nil))
                            );
                            let iter_chain = if was_option {
                                ".iter().flatten()"
                            } else if matches!(&*r.node, ExprNode::Ivar { .. }) {
                                // `into_iter` would move the field out of `self`, which the method only borrows.
                                ".iter().cloned()"
                            } else {
                                ".into_iter()"
                            };
                            return format!(
                                "{recv_s}{iter_chain}.map({closure}).collect::<Vec<_>>()"
                            );
                        }
                    }
                }
            }
            let call = emit_send(recv.as_ref(), method.as_str(), args, block.as_ref(), e);
            // The declaration retains its Rust storage layers, but the
            // caller sees the same single nil as receiver substitution.
            if let Some(bound @ crate::ty::Ty::Class { id, args }) = recv.as_ref()
                .and_then(|r| r.ty.as_ref()).map(crate::ty::Ty::peel_nilable)
                && args.iter().any(|t| matches!(t, crate::ty::Ty::Nil) || util::is_option_ty(t))
                && let Some(ctx) = current_emit_ctx()
                && let Some(info) = ctx.generic_classes.get(id.0.as_str().rsplit("::").next().unwrap())
                && let Some(result) = info.results.get(method.as_str())
            {
                let stored = result.subst_self(bound);
                if let Some(visible) = stored.normalized_result() {
                    return send::tuple_component(call, &stored, &visible);
                }
            }
            call
        }
        ExprNode::Lambda { params, block_param: _, body, .. } => {
            // Standalone lambda (e.g. `-> { ... }` or `lambda { |x| x }`)
            // emits as a Rust closure literal. Block params are
            // re-emitted as bare names; type inference at the call
            // site fills in the rest. Multi-line bodies wrap in `{}`.
            emit_closure(params, body, true)
        }
        ExprNode::Yield { args } => {
            // `yield x, y` in Ruby calls the implicit block param.
            // rust represents this as a call to a closure-typed
            // parameter named `f` injected by the signature pass
            // (next commit). Until that pass lands, the call site
            // emits but won't compile — the body shape is right.
            let args_s: Vec<String> = args.iter().map(emit_expr).collect();
            format!("f({})", args_s.join(", "))
        }
        ExprNode::Seq { exprs } => emit_seq(exprs),
        ExprNode::Assign { target, value } => emit_assign(target, value),
        // `x += v` / `x ||= v` — desugared to the plain Assign (or the
        // `If` for `||=`/`&&=`) the arms above already emit, as Go and
        // TypeScript do. Without this arm the catch-all dropped the
        // whole statement, so every `i += 1` loop counter in a
        // transpiled runtime body never advanced.
        ExprNode::OpAssign { target, op, value } => {
            // Rust requires both sides of a floating-point update to agree.
            if let LValue::Var { name, .. } = target
                && matches!(e.ty, Some(crate::ty::Ty::Float))
                && matches!(value.ty, Some(crate::ty::Ty::Int))
                && let Some(binary @ ("+" | "-" | "*" | "/")) = op.binary_op()
            {
                // A guard may narrow an Option in place or bind a plain
                // Float. Use the normal local read and write-back for both.
                let lhs = narrowed_param_read(name.as_str(), e.ty.as_ref())
                    .unwrap_or_else(|| util::escape_rust_keyword(name.as_str()));
                let rhs = format!("{lhs} {binary} ({}) as f64", emit_expr(value));
                return assign::emit_rendered_assign(target, e, rhs);
            }
            emit_expr(&crate::expr::desugar_op_assign(target, *op, value, e.span))
        }
        // Ruby ignores initialize's result, but evaluates it before exiting.
        // Keep ordinary return-tail ownership inside compound expressions.
        ExprNode::Return { value }
            if current_emit_ctx().is_some_and(|ctx| ctx.initializer_scope.get() == Some(InitializerScope::Method)) =>
        {
            if matches!(&*value.node, ExprNode::Ivar { .. } | ExprNode::Lit { value: crate::expr::Literal::Nil }) {
                return "return".into();
            }
            let result = with_return_tail(true, || emit_expr_tail(value));
            format!("{{ {result}; return; }}")
        }
        ExprNode::Return { value } => emit_return(value),
        ExprNode::Next { value: None } if native_loop => "continue".to_string(),
        ExprNode::Break { value: None } if native_loop => "break".to_string(),
        ExprNode::While { cond, body, until_form } => emit_while(cond, body, *until_form),
        ExprNode::Hash { entries, .. } => emit_hash(entries, e),
        ExprNode::Array { elements, .. } => emit_array(elements, e.ty.as_ref()),
        ExprNode::Range { begin, end, exclusive } => {
            // Ruby `..` is inclusive end; Rust `..=` is inclusive end.
            // Ruby `...` is exclusive end; Rust `..` is exclusive end.
            // Mapping swaps the operator-shape: Ruby inclusive uses
            // two dots, Rust inclusive uses two-dots-equals.
            let op = if *exclusive { ".." } else { "..=" };
            let b = begin.as_ref().map(emit_expr).unwrap_or_default();
            let e = end.as_ref().map(emit_expr).unwrap_or_default();
            // Endless ranges (`1..`, `..5`) — Ruby inclusive endless
            // is `1..` (no end). Rust `1..` is also endless but
            // exclusive-shaped; the `..=` form requires a right
            // operand, so endless-inclusive collapses to plain `..`
            // unconditionally. Slice indexing (`pp[1..]`) is the
            // common case; semantics match either way for "from i
            // to end."
            if end.is_none() {
                return format!("{b}..");
            }
            if begin.is_none() {
                return format!("..{e}");
            }
            format!("{b}{op}{e}")
        }
        ExprNode::BoolOp { op, left, right, .. } => emit_bool_op(e, op, left, right),
        // `case scrutinee; when Pat; body; …; end` → Rust `match`.
        // Used by the model lowerer's `synth_index_read` /
        // `synth_index_write` (get_index / set_index), which dispatch
        // on a Symbol-typed `name` param against per-column literal
        // patterns. The scrutinee's rust storage is `&str` (Sym
        // params lower to `&str`), so Sym-literal patterns emit as
        // `"name"` string literals.
        //
        // Wildcard arm: synthesized based on the enclosing return
        // type — `Value::Null` for `Value`-returning fns
        // (`get_index`), `()` for unit-returning fns (`set_index`).
        // Without an `_` arm, the match isn't exhaustive over `&str`
        // and Rust rejects with E0004.
        //
        // For `Value`-returning fns each arm's body is a concrete
        // primitive (an Ivar read of `String`/`i64`/etc.); wrap with
        // `serde_json::Value::from(...)` so the match unifies on
        // `Value` regardless of which arm fired.
        ExprNode::Case { scrutinee, arms } => emit_case(scrutinee, arms, None),
        // `Cast { value, target_ty }` — explicit type narrowing the
        // model lowerer emits at adapter-row sites. The lowerer's
        // `synth_from_row` wraps each `row.<col>` accessor with a
        // Cast to the column's declared type; `synth_index_write`
        // wraps the per-arm `value` (column-union → emits as
        // `serde_json::Value` in rust) with a Cast to the column
        // type so `@<col> = value.as(T)` gets the concrete shape.
        //
        // First try the body-typer-aware `coerce_arg_for_field_ty`;
        // if that returns the raw value unchanged AND the target is
        // a primitive AND the value's rust-emit type is Value
        // (Untyped OR multi-variant non-Nilable Union), apply the
        // Value→primitive coercion explicitly. The body-typer's
        // Union-of-columns Ty doesn't peel to Untyped, but rust
        // renders it as `serde_json::Value` at the param site —
        // `value.as(i64)` then needs `.as_i64().unwrap()`.
        ExprNode::Cast { value, target_ty } => {
            if current_emit_ctx().is_some_and(|c| c.bound_library)
                && matches!(target_ty, crate::ty::Ty::Array{elem} if **elem==crate::ty::Ty::Untyped)
                && value.ty.as_ref().is_some_and(super::ty::rust_value_shaped)
            {
                return format!(
                    "({}).as_array().expect(\"expected array\").clone()",
                    emit_expr(value)
                );
            }
            // Narrowing a nilable to its scalar (`Cast(@col, Int)` where
            // `@col` is `Option<i64>`): the IR only emits this where a
            // preceding `!nil?` conjunct guarantees the value, and `&&`
            // short-circuits here as it does in Ruby. `.clone()` because
            // the receiver is a field behind `&self`.
            // The struct field is the authority, not the expression's
            // `ty`: the body-typer narrows the inner read to the cast's
            // target, so by emit time only the field table still knows
            // the slot is an Option.
            let nilable_field = match &*value.node {
                ExprNode::Ivar { name } => ivar_field_ty(name.as_str())
                    .map(|t| is_option_of(&t, target_ty))
                    .unwrap_or(false),
                // `arr[i]` types as `T | nil`, as Ruby's does, but a
                // typed Vec index renders as the element itself
                // (`send/index.rs`: `v[(i) as usize]`), never an Option.
                ExprNode::Send { recv: Some(r), method, args, .. }
                    if method.as_str() == "[]"
                        && args.len() == 1
                        && matches!(r.ty.as_ref().map(peel_nil), Some(crate::ty::Ty::Array { .. }))
                        && matches!(args[0].ty.as_ref().map(peel_nil), Some(crate::ty::Ty::Int)) =>
                {
                    false
                }
                _ => matches!(
                    value.ty.as_ref(),
                    Some(t) if is_option_of(t, target_ty)
                ),
            };
            if nilable_field {
                return format!("({}).clone().unwrap()", emit_expr(value));
            }
            // A model with only integer columns takes a plain i64 in
            // `[]=`, even when the particular column is nullable.
            if let ExprNode::Var { name, .. } = &*value.node
                && is_option_of(target_ty, &crate::ty::Ty::Int)
                && param_ty(name.as_str()) == Some(crate::ty::Ty::Int)
            {
                return format!("Some({})", emit_expr(value));
            }
            // Cast INTO a nilable slot over an ivar (`[]`'s per-column
            // arms read `Cast(@col, Union{[T, Nil]})`): the value stays
            // an Option, but it is behind `&self`, so it has to be
            // cloned rather than moved. Wrapping the read in a Cast
            // bypassed the ivar-read clone the bare read would have got.
            if let ExprNode::Ivar { name } = &*value.node {
                if matches!(
                    target_ty,
                    crate::ty::Ty::Union { variants } if variants.iter().any(|v| matches!(v, crate::ty::Ty::Nil))
                ) && ivar_field_ty(name.as_str())
                    .map(|t| util::is_option_ty(&t))
                    .unwrap_or(false)
                {
                    return format!("{}.clone()", emit_expr(value));
                }
            }
            // A Hash literal cast to a Hash whose values rust renders as
            // a Value (the lowered `record.slice`): its values need not share a type,
            // so each is boxed as it lands rather than after a
            // `HashMap::from` that could not unify them.
            if let (ExprNode::Hash { entries, .. }, crate::ty::Ty::Hash { key, value: value_ty }) = (&*value.node, target_ty) {
                if !entries.is_empty() && key.is_stringish() && super::ty::rust_value_shaped(value_ty) {
                    let pairs: Vec<String> = entries
                        .iter()
                        .map(|(k, v)| format!("(({}).to_string(), {})", emit_expr(k), coerce_arg_for_param_ty(v, value_ty)))
                        .collect();
                    return format!("std::collections::HashMap::from([{}])", pairs.join(", "));
                }
            }
            let coerced = coerce_arg_for_field_ty(value, target_ty);
            let raw = emit_expr(value);
            if coerced != raw {
                coerced
            } else if let Some(c) = cast_via_value_for_union(value, target_ty) {
                c
            } else {
                coerced
            }
        }
        // Ruby `raise "msg"` → Rust `panic!("{}", "msg")`. Cross-
        // target shape matches the TS IIFE/`throw` and Crystal `raise`
        // arms; `panic!` is a macro that diverges to `!`, so it
        // works in any expression position without an IIFE wrap.
        // Assertion failures (produced by the test_module lowerer's
        // `inline_assertions` pass) reach here as
        // `Raise { value: Lit::Str { ... } }`; emit them verbatim
        // so test bodies actually fail when assertions don't hold.
        ExprNode::Raise { value } => {
            format!("panic!(\"{{}}\", {})", emit_expr(value))
        }
        // Not reported: the struct literal a constructor ends in already starts every field the parent's `initialize` would
        ExprNode::Super { .. } if current_emit_ctx().map(|c| c.in_constructor.get()).unwrap_or(false) => String::new(),
        ExprNode::Let { name, value, body, .. } => {
            let mut value_s = emit_expr(value);
            // Not moved out of `self`: the binding reads the field, which the method still holds.
            if matches!(&*value.node, ExprNode::Ivar { .. }) && !value_s.ends_with(".clone()") {
                value_s.push_str(".clone()");
            }
            let name_s = name.as_str().to_string();
            if let Some(ty) = value.ty.clone() {
                mark_local_var_ty(&name_s, ty);
            }
            declare_var(name_s.clone());
            let body_s = control::emit_nil_guard(name, body).unwrap_or_else(|| emit_expr(body));
            format!("{{ let {name_s} = {value_s}; {body_s} }}")
        }
        ExprNode::BeginRescue { body, rescues, else_branch: None, ensure: Some(en), .. }
            if rescues.is_empty() && !contains_jump(body) && !contains_each_return(body) =>
        {
            emit_ensure_only(body, en)
        }
        ExprNode::BeginRescue { body, rescues, else_branch: None, ensure: None, .. } if rescues.is_empty() => {
            let tail = in_return_tail();
            let body_s = with_declared_vars_scope(|| match () {
                _ if tail => emit_expr_tail(body),
                // Not under the method's own `-> ()`, which would end the block's value in a `;`.
                _ if !contains_jump(body) => with_current_return_ty(None, || emit_expr(body)),
                _ => emit_expr(body),
            });
            format!("{{\n{}\n}}", indent(&body_s, 1))
        }
        // Not with an ensure or an else: the ensure runs after the rescue's own body, which the closure has already left
        ExprNode::BeginRescue { body, rescues, else_branch: None, ensure: None, .. }
            if !rescues.is_empty()
                && rescues.iter().all(|r| r.classes.iter().all(|c| matches!(&*c.node, ExprNode::Const { .. })))
                && (in_return_tail() || !contains_jump(body))
                && !contains_each_return(body) =>
        {
            emit_begin_rescue(body, rescues)
        }
        other => crate::emit::diagnostics::report_unsupported(e.span, "rust", other.kind_str(), ""),
    }
}

/// If `arg` is a Var (possibly wrapped in `.clone()`) with a recorded
/// Hash local_var_ty, return (K, V). Used by send.rs's Self::method
/// callee-back-propagation: when the callee's param is `Hash<_,
/// Untyped>` we need to know the arg's local-typed shape to decide
/// whether to insert the value-coercion transform.
pub(super) fn arg_hash_var_local_ty(arg: &Expr) -> Option<(crate::ty::Ty, crate::ty::Ty)> {
    let inner: &Expr = match &*arg.node {
        ExprNode::Send { recv: Some(r), method, args, .. }
            if method.as_str() == "clone" && args.is_empty() =>
        {
            r
        }
        _ => arg,
    };
    let name = match &*inner.node {
        ExprNode::Var { name, .. } => name.as_str().to_string(),
        _ => return None,
    };
    match local_var_ty(&name)? {
        crate::ty::Ty::Hash { key, value } => Some((std::sync::Arc::unwrap_or_clone(key), std::sync::Arc::unwrap_or_clone(value))),
        _ => None,
    }
}

/// If `recv` is a Var whose `local_var_ty` was set via back-propagation
/// (`empty_hash_return_ty` in assign.rs), return its (K, V) types.
/// Gated on the back-propagation set so the Send `[]=` peephole only
/// coerces args when the recorded type is authoritative.
pub(super) fn recv_var_back_propagated_hash_kv(recv: &Expr) -> Option<(crate::ty::Ty, crate::ty::Ty)> {
    let name = match &*recv.node {
        ExprNode::Var { name, .. } => name.as_str().to_string(),
        _ => return None,
    };
    if !is_back_propagated_hash(&name) {
        return None;
    }
    match local_var_ty(&name)? {
        crate::ty::Ty::Hash { key, value } => Some((std::sync::Arc::unwrap_or_clone(key), std::sync::Arc::unwrap_or_clone(value))),
        _ => None,
    }
}

/// Snapshot the DECLARED_VARS set, run `f`, then restore the snapshot.
/// Used around each If/While/loop branch's body emit so a `let x = …`
/// inside one branch doesn't suppress the `let` on a fresh `x = …` in
/// the next branch or after the if. Rust scopes are per-block; the
/// emit tracker mirrors that.
pub(super) fn with_declared_vars_scope<R>(f: impl FnOnce() -> R) -> R {
    let ctx = current_emit_ctx().expect("with_declared_vars_scope called outside with_emit_ctx");
    let snapshot = ctx.declared_vars.borrow().clone();
    let r = f();
    *ctx.declared_vars.borrow_mut() = snapshot;
    r
}

fn emit_ensure_only(body: &Expr, ensure: &Expr) -> String {
    let mut ensure_reads = crate::det::HashSet::default();
    collect_var_reads(ensure, &mut ensure_reads);
    let stmts: Vec<&Expr> = match &*body.node {
        ExprNode::Seq { exprs } => exprs.iter().collect(),
        _ => vec![body],
    };
    let mut lines = Vec::new();
    for st in &stmts {
        if let ExprNode::Assign { target: LValue::Var { name, .. }, value } = &*st.node {
            let n = name.as_str().to_string();
            if ensure_reads.contains(&n) && !is_declared_var(&n) {
                let ty = value.ty.clone().unwrap_or(crate::ty::Ty::Untyped);
                lines.push(format!("let mut {n}: {} = Default::default();", super::ty::rust_ty(&ty)));
                mark_local_var_ty(&n, ty);
                declare_var(n);
            }
        }
    }
    let body_s = with_declared_vars_scope(|| emit_expr(body));
    let ensure_s = with_declared_vars_scope(|| emit_expr(ensure));
    // Not a Drop guard: the ensure reads locals the body assigns, which a guard would hold borrowed across the body
    lines.push(format!("let __ensured = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {{ {body_s} }}));"));
    lines.push(format!("{ensure_s};"));
    lines.push("match __ensured { Ok(__v) => __v, Err(__p) => std::panic::resume_unwind(__p) }".to_string());
    format!("{{\n{}\n}}", lines.join("\n"))
}

pub(super) fn collect_var_reads(e: &Expr, out: &mut crate::det::HashSet<String>) {
    if let ExprNode::Var { name, .. } = &*e.node {
        out.insert(name.as_str().to_string());
    }
    e.node.for_each_child(&mut |c| collect_var_reads(c, out));
}

// A field's actual storage wins over the type at a narrowed read. A
// narrowed JSON value still needs the JSON iterator bridge.
fn each_storage(r: &Expr) -> (bool, Option<crate::ty::Ty>) {
    let optional = |ty: &crate::ty::Ty| matches!(ty, crate::ty::Ty::Union { variants }
        if variants.iter().any(|v| matches!(v, crate::ty::Ty::Nil)));
    let field = match &*r.node {
        ExprNode::Ivar { name } => ivar_field_ty(name.as_str()),
        _ => None,
    };
    let declared = match &*r.node {
        ExprNode::Var { name, .. } => var_decl_ty(name.as_str()).filter(super::ty::rust_value_shaped),
        _ => None,
    };
    (field.as_ref().or(r.ty.as_ref()).is_some_and(optional), declared)
}

fn initializer_field_loop(recv: &Expr) -> bool {
    matches!(&*recv.node, ExprNode::Ivar { .. })
        && current_emit_ctx().is_some_and(|ctx| matches!(ctx.initializer_scope.get(),
            Some(InitializerScope::Method | InitializerScope::Lambda)))
}

// Only a native loop lets a Ruby block return from the enclosing method.
// Keep the initializer check and the choice of iterator in agreement.
fn native_each_loop(e: &Expr, optional: bool, declared: Option<&crate::ty::Ty>) -> bool {
    let ExprNode::Send { recv: Some(r), method, args, block: Some(block), .. } = &*e.node else { return false };
    let ExprNode::Lambda { params, rest_param, extra_params, block_param, body, .. } = &*block.node else { return false };
    let unused = no_params_at_all(params, rest_param, extra_params, block_param);
    // A callback can return directly from a loop over borrowed elements
    // when it binds none of them, including elements that are not Copy.
    let borrow = unused && current_emit_ctx().is_some_and(|ctx| ctx.initializer_scope.get() == Some(InitializerScope::Lambda));
    method.as_str() == "each" && args.is_empty() && !optional && declared.is_none()
        && matches!(r.ty.as_ref(), Some(crate::ty::Ty::Array { elem }) if is_copy_ty(elem) || borrow)
        && (params.len() == 1 || unused)
        && !is_strict_lambda(block)
        && (initializer_field_loop(r) || contains_jump(body) || contains_each_return(body))
}

// A local's storage is known only after emitting its assignment. Check
// each block when choosing its iterator, not in a prepass over the body.
pub(super) fn emit_initializer_body(body: &Expr) -> Result<String, String> {
    let ctx = current_emit_ctx().expect("initializer outside with_emit_ctx");
    let previous = ctx.initializer_scope.replace(Some(InitializerScope::Method));
    let code = with_current_return_ty(Some(crate::ty::Ty::Nil), || {
        with_return_tail(true, || emit_expr_tail(body))
    });
    if let Some(InitializerScope::Intercepted(owner)) = ctx.initializer_scope.replace(previous) {
        return Err(format!("{owner}: return from a block emitted as a Rust closure is unsupported"));
    }
    Ok(code)
}

fn emit_lambda_body(body: &Expr) -> String {
    let Some(ctx) = current_emit_ctx() else { return emit_expr(body) };
    let Some(owner @ (InitializerScope::Method | InitializerScope::Lambda)) = ctx.initializer_scope.get() else {
        return emit_expr(body);
    };
    ctx.initializer_scope.set(Some(InitializerScope::Lambda));
    // A bare return needs a unit tail. Otherwise the callback owns its
    // result type, even inside a unit initializer or another callback.
    let bare = has_return(body, |v| matches!(&*v.node, ExprNode::Lit { value: crate::expr::Literal::Nil }));
    let ret = if bare { Some(crate::ty::Ty::Nil) } else { body.ty.clone() };
    let code = with_current_return_ty(ret, || with_return_tail(true, || emit_expr_tail(body)));
    if ctx.initializer_scope.get() == Some(InitializerScope::Lambda) {
        ctx.initializer_scope.set(Some(owner));
    }
    code
}

// A return also crosses any enclosing ordinary blocks, including
// a native each nested inside a closure. A lambda owns its returns.
fn has_return(e: &Expr, accepts: fn(&Expr) -> bool) -> bool {
    match &*e.node {
        ExprNode::Return { value } if accepts(value) => return true,
        ExprNode::Lambda { .. } => return false,
        ExprNode::Send { block: Some(block), .. } if !is_strict_lambda(block) => {
            if let ExprNode::Lambda { body, .. } = &*block.node && has_return(body, accepts) {
                return true;
            }
        }
        _ => {}
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| found = found || has_return(c, accepts));
    found
}

fn is_strict_lambda(block: &Expr) -> bool {
    matches!(block.hint(), Some(crate::expr::IrHint::StrictLambdaBlock))
}

// An ordinary each block owns its break and next, but a return still
// targets the method. No enclosing for_each or catch_unwind closure
// may intercept it. Strict lambdas own their returns as well.
fn contains_each_return(e: &Expr) -> bool {
    fn visit(e: &Expr, inside_each: bool) -> bool {
        match &*e.node {
            ExprNode::Return { .. } if inside_each => return true,
            ExprNode::Lambda { .. } => return false,
            ExprNode::Send { method, block: Some(block), .. }
                if method.as_str() == "each" && !is_strict_lambda(block) =>
            {
                if let ExprNode::Lambda { body, .. } = &*block.node
                    && visit(body, true)
                {
                    return true;
                }
            }
            _ => {}
        }
        let mut found = false;
        e.node.for_each_child(&mut |c| found = found || visit(c, inside_each));
        found
    }
    visit(e, false)
}

// Not emitted inside the closure: a `return`/`break`/`next` there would leave the closure, not the method or loop it names
fn contains_jump(e: &Expr) -> bool {
    if matches!(&*e.node, ExprNode::Return { .. } | ExprNode::Break { .. } | ExprNode::Next { .. }) {
        return true;
    }
    if matches!(&*e.node, ExprNode::Lambda { .. }) {
        return false;
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| found |= contains_jump(c));
    found
}

thread_local! {
    /// Locals bound to a rescued exception, `true` for the `Option` a `cause` read answers.
    static RESCUED_VARS: std::cell::RefCell<crate::det::HashMap<String, bool>> = std::cell::RefCell::new(crate::det::HashMap::default());
}

fn rescued_var(e: &Expr) -> Option<(String, bool)> {
    let ExprNode::Var { name, .. } = &*e.node else { return None };
    RESCUED_VARS.with(|v| v.borrow().get(name.as_str()).map(|opt| (name.as_str().to_string(), *opt)))
}

fn rescued_cause(name: &str, opt: bool) -> String {
    if opt { format!("{name}.as_ref().and_then(|__x| __x.cause())") } else { format!("{name}.cause()") }
}

fn rescued_expr(e: &Expr) -> Option<String> {
    match &*e.node {
        ExprNode::Assign { target: LValue::Var { name, .. }, value } => {
            let name_s = util::escape_rust_keyword(name.as_str());
            // Not a plain assignment: the `err = nil` before the `begin` declared an Option
            if let Some((rv, opt)) = rescued_var(value) {
                if !is_declared_var(name.as_str()) || rv == name.as_str() {
                    return None;
                }
                RESCUED_VARS.with(|v| v.borrow_mut().insert(name.as_str().to_string(), true));
                return Some(if opt { format!("{name_s} = {rv}.clone()") } else { format!("{name_s} = Some({rv}.clone())") });
            }
            if let ExprNode::BeginRescue { body, rescues, else_branch: None, ensure: None, .. } = &*value.node {
                let ExprNode::Seq { exprs } = &*body.node else { return None };
                if !rescues.is_empty() || is_declared_var(name.as_str()) || !rescues_into(exprs, exprs.last()?) {
                    return None;
                }
                let block = emit_expr(value);
                let kept = rescued_var(exprs.last()?).is_none_or(|(_, opt)| opt);
                RESCUED_VARS.with(|v| v.borrow_mut().insert(name.as_str().to_string(), kept));
                declare_var(name.as_str().to_string());
                return Some(format!("let {name_s} = {block}"));
            }
            let ExprNode::Send { recv: Some(r), method, args, .. } = &*value.node else { return None };
            let (rv, opt) = rescued_var(r)?;
            if method.as_str() != "cause" || !args.is_empty() {
                return None;
            }
            let cause = rescued_cause(&rv, opt);
            let known = RESCUED_VARS.with(|v| v.borrow().get(name.as_str()).copied());
            Some(match known {
                Some(true) => format!("{name} = {cause}"),
                _ => {
                    RESCUED_VARS.with(|v| v.borrow_mut().insert(name.as_str().to_string(), true));
                    format!("let mut {name}: Option<crate::errors_ext::Rescued> = {cause}")
                }
            })
        }
        ExprNode::Send { recv: Some(r), method, args, .. } => {
            let (rv, opt) = rescued_var(r)?;
            match (method.as_str(), args.as_slice()) {
                ("cause", []) => Some(rescued_cause(&rv, opt)),
                ("nil?", []) => Some(if opt { format!("{rv}.is_none()") } else { "false".to_string() }),
                ("is_a?" | "kind_of?", [c]) => {
                    let ExprNode::Const { path } = &*c.node else { return None };
                    let class = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
                    Some(if opt { format!("{rv}.as_ref().map_or(false, |__x| __x.is_a({class:?}))") } else { format!("{rv}.is_a({class:?})") })
                }
                ("message" | "to_s", []) => Some(if opt {
                    format!("{rv}.as_ref().map(|__x| __x.message.clone()).unwrap_or_default()")
                } else {
                    format!("{rv}.message.clone()")
                }),
                _ => None,
            }
        }
        ExprNode::Send { recv: None, method, args, .. } if method.as_str() == "raise" => match args.as_slice() {
            [a] => match rescued_var(a)? {
                (rv, false) => Some(format!("{rv}.raise()")),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    }
}

fn rescues_into(exprs: &[Expr], read: &Expr) -> bool {
    let ExprNode::Var { name, .. } = &*read.node else { return false };
    exprs.iter().any(|e| match &*e.node {
        ExprNode::BeginRescue { rescues, .. } => rescues.iter().any(|r| keeps_exception_in(r).as_ref() == Some(name)),
        _ => false,
    })
}

fn keeps_exception_in(clause: &crate::expr::RescueClause) -> Option<crate::ident::Symbol> {
    let last = match &*clause.body.node {
        ExprNode::Seq { exprs } => exprs.last()?,
        _ => &clause.body,
    };
    let ExprNode::Assign { target: LValue::Var { name, .. }, value } = &*last.node else { return None };
    let ExprNode::Var { name: read, .. } = &*value.node else { return None };
    (Some(read) == clause.binding.as_ref()).then(|| name.clone())
}

fn emit_begin_rescue(body: &Expr, rescues: &[crate::expr::RescueClause]) -> String {
    let tail = in_return_tail();
    // Not the body's value: a rescue that ends in an assignment has none in Rust to match it
    let kept: Vec<crate::ident::Symbol> = rescues.iter().filter_map(keeps_exception_in).filter(|n| is_declared_var(n.as_str())).collect();
    let valued = tail || kept.is_empty();
    let emit_arm = |x: &Expr| with_declared_vars_scope(|| if tail { emit_expr_tail(x) } else { emit_expr(x) });
    let body_s = emit_arm(body);
    let mut arms = Vec::new();
    for r in rescues {
        let classes: Vec<String> = if r.classes.is_empty() {
            vec!["StandardError".to_string()]
        } else {
            r.classes
                .iter()
                .filter_map(|c| match &*c.node {
                    ExprNode::Const { path } => Some(path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::")),
                    _ => None,
                })
                .collect()
        };
        let cond = classes.iter().map(|c| format!("__e.is_a({c:?})")).collect::<Vec<_>>().join(" || ");
        let saved = RESCUED_VARS.with(|v| v.borrow().clone());
        let bind = match &r.binding {
            Some(b) => {
                RESCUED_VARS.with(|v| v.borrow_mut().insert(b.as_str().to_string(), false));
                format!("let {b} = __e.clone();\n")
            }
            None => String::new(),
        };
        let rbody = emit_arm(&r.body);
        RESCUED_VARS.with(|v| *v.borrow_mut() = saved);
        let end = if valued { "" } else { ";" };
        arms.push(format!("if {cond} {{\n{bind}{rbody}{end}\n}}"));
    }
    RESCUED_VARS.with(|v| v.borrow_mut().extend(kept.iter().map(|n| (n.as_str().to_string(), true))));
    let ok = if valued { "Ok(__v) => __v" } else { "Ok(_) => ()" };
    // Not a Drop guard or a Result: a Ruby raise is a panic here, and catch_unwind is what stops one
    format!(
        "match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {{ {body_s} }})) {{\n{ok},\nErr(__p) => {{\nlet __e = crate::errors_ext::Rescued::from_panic(&*__p);\n{} else {{ std::panic::resume_unwind(__p) }}\n}}\n}}",
        arms.join(" else ")
    )
}
