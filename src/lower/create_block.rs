//! Block-form record-factory inlining: Rails'
//! `X.create! do |kv| ... end` becomes the call-site sequence
//!
//!   kv = X.new(attrs)
//!   <block body>
//!   raise ActiveRecord::RecordInvalid, kv unless kv.save   # bang form
//!   kv
//!
//! The runtime's `create`/`create!` stay BLOCKLESS on purpose — a
//! `yield` there forces a block param onto all twelve transpiled
//! runtimes (breaking their 1-arg callers), and under spinel AOT the
//! inherited-factory yield types the block param as Base rather than
//! the calling subclass (matz/spinel#2158). Inlining sidesteps both:
//! `kv` is a plain local born from `X.new`, typed concretely
//! everywhere. Semantics match the runtime bodies (yield-before-save;
//! the bang form's raise-unless-save).
//!
//! Runs on the post-analyze hook (`apply_post_analyze_lowerings`) so
//! every target consumes the inlined form. A `create`/`create!` whose
//! block isn't the single-param lambda shape stays put and joins the
//! residue ledger: the blockless runtime factory would silently ignore
//! the block (Ruby doesn't fault an unused block), which is a behavior
//! change worth a name, not a silence.

use crate::app::App;
use crate::diagnostic::Diagnostic;
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::Symbol;
use crate::lower::typing::with_ty;
use crate::ty::Ty;

/// Inline block-form `create`/`create!` sends across every hook body.
/// Returns the residue ledger: block-carrying factory calls left in
/// source shape, with the reason.
pub fn apply_create_block_inline(app: &mut App) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    let called_back: crate::det::HashSet<(crate::ident::ClassId, String)> = app
        .models
        .iter()
        .flat_map(|m| m.methods().filter_map(|d| Some((m.name.clone(), d.name.as_str().strip_prefix(ADDS)?.to_string()))))
        .collect();
    let models: crate::det::HashSet<crate::ident::ClassId> = app.models.iter().map(|m| m.name.clone()).collect();
    let non_model_classes: crate::det::HashSet<crate::ident::ClassId> = app
        .library_classes
        .iter()
        .filter(|lc| !models.contains(&lc.name))
        .map(|lc| lc.name.clone())
        .collect();
    if called_back.is_empty() {
        super::for_each_hook_body(app, &mut |body| rewrite_create_block(body, &models, &non_model_classes, &|_| None, &|_| false, &mut diags));
        return diags;
    }
    let scopes: crate::det::HashSet<Symbol> = app.models.iter().flat_map(|m| m.scopes().map(|s| s.name.clone())).collect();
    let narrows = |hop: &Symbol| crate::catalog::is_relation_builder_name(hop.as_str()) || scopes.contains(hop);
    super::for_each_owned_hook_body(app, &mut |class, body| {
        let adder = |recv: &Expr| association_owner(recv, class, &called_back, &narrows);
        let unknown = |recv: &Expr| {
            matches!(&*recv.node, ExprNode::Send { recv: Some(owner), method, args, .. }
                if args.is_empty()
                    && !matches!(owner.ty.as_ref().map(Ty::peel_nilable), Some(Ty::Class { id, .. }) if models.contains(id))
                    && called_back.iter().any(|(_, name)| name == method.as_str()))
        };
        rewrite_create_block(body, &models, &non_model_classes, &adder, &unknown, &mut diags)
    });
    diags
}

/// What `ingest::has_many_hold` names the save that runs an association's callbacks.
const ADDS: &str = "__create_bang_";

/// The owner and the name of the association `recv` reads, or narrows, when its adds run callbacks.
/// Not past a call that leaves the association: `tracks.first.notes` is a track's own.
fn association_owner(
    recv: &Expr,
    class: Option<&crate::ident::ClassId>,
    called_back: &crate::det::HashSet<(crate::ident::ClassId, String)>,
    narrows: &dyn Fn(&Symbol) -> bool,
) -> Option<(Expr, String)> {
    let mut read = recv;
    loop {
        let ExprNode::Send { recv, method, args, block, .. } = &*read.node else { return None };
        let owner = recv.clone().unwrap_or_else(|| Expr::new(read.span, ExprNode::SelfRef));
        let model = match (&*owner.node, owner.ty.as_ref().map(Ty::peel_nilable)) {
            (ExprNode::SelfRef, _) => class.cloned(),
            (ExprNode::Var { .. } | ExprNode::Ivar { .. }, Some(Ty::Class { id, .. })) => Some(id.clone()),
            _ => None,
        };
        if args.is_empty() && block.is_none() && model.is_some_and(|m| called_back.contains(&(m, method.as_str().to_string()))) {
            return Some((owner, method.as_str().to_string()));
        }
        if !narrows(method) {
            return None;
        }
        read = recv.as_ref()?;
    }
}

fn is_core_or_stdlib_const(name: &str) -> bool {
    crate::ruby_core::CORE_CONSTANTS.binary_search(&name).is_ok()
}

fn is_non_model_const(
    path: &[Symbol],
    models: &crate::det::HashSet<crate::ident::ClassId>,
    non_model_classes: &crate::det::HashSet<crate::ident::ClassId>,
) -> bool {
    let joined = path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::");
    if is_core_or_stdlib_const(&joined) {
        return true;
    }
    if !models.is_empty() {
        let cid = crate::ident::ClassId(Symbol::from(joined.as_str()));
        if !models.contains(&cid) && non_model_classes.contains(&cid) {
            return true;
        }
    }
    false
}

fn residue(expr: &Expr, reason: &str) -> Diagnostic {
    crate::lower::residue_diagnostic(
        "create_block_inline",
        "create-with-block",
        expr.span,
        reason,
        format!(
            "block-form `create` left uninlined ({reason}) — the runtime \
             factory is blockless and would silently ignore the block"
        ),
    )
}

fn assigns(body: &Expr, owner: &Expr) -> bool {
    use crate::expr::LValue;
    let mut found = match (&*body.node, &*owner.node) {
        (ExprNode::Assign { target: LValue::Var { name, .. }, .. } | ExprNode::OpAssign { target: LValue::Var { name, .. }, .. }, ExprNode::Var { name: own, .. }) => name == own,
        (ExprNode::Assign { target: LValue::Ivar { name, .. }, .. } | ExprNode::OpAssign { target: LValue::Ivar { name, .. }, .. }, ExprNode::Ivar { name: own, .. }) => name == own,
        (ExprNode::MultiAssign { .. }, ExprNode::Var { .. } | ExprNode::Ivar { .. }) => true,
        _ => false,
    };
    body.node.for_each_child(&mut |c| found = found || assigns(c, owner));
    found
}

fn rewrite_create_block(
    expr: &mut Expr,
    models: &crate::det::HashSet<crate::ident::ClassId>,
    non_model_classes: &crate::det::HashSet<crate::ident::ClassId>,
    adder: &dyn Fn(&Expr) -> Option<(Expr, String)>,
    unknown: &dyn Fn(&Expr) -> bool,
    diags: &mut Vec<Diagnostic>,
) {
    expr.node
        .for_each_child_mut(&mut |c| rewrite_create_block(c, models, non_model_classes, adder, unknown, diags));
    let recognized = matches!(
        &*expr.node,
        ExprNode::Send { method, block: Some(_), .. }
            if matches!(method.as_str(), "create" | "create!")
    );
    if !recognized {
        return;
    }
    // Never inline Ruby core/stdlib classes (e.g. `Tempfile.create { |f| ... }`)
    // or non-model library classes: their `.create` is not an ActiveRecord
    // record factory, and rewriting it to `.new` + `.save` breaks runtime calls
    // even when analysis leaves the expression type open or as the block value.
    if let ExprNode::Send { recv: Some(r), .. } = &*expr.node {
        if let ExprNode::Const { path } = &*r.node {
            if is_non_model_const(path, models, non_model_classes) {
                return;
            }
        }
        if let Some(Ty::Class { id, args }) = &r.ty {
            let id = match (id.0.as_str(), args.as_slice()) {
                ("Class", [Ty::Class { id: inner, .. }]) => inner,
                _ => id,
            };
            if is_core_or_stdlib_const(id.0.as_str())
                || (!models.is_empty() && non_model_classes.contains(id))
            {
                return;
            }
        }
    }
    // Not a `create` analysis typed as another class than a model's (sitemap_generator's LinkSet#create, which
    // yields itself): it is no record factory, and its own block runs where it is.
    if matches!(&expr.ty, Some(Ty::Class { id, .. }) if !models.contains(id)) {
        return;
    }
    if let ExprNode::Send { block: Some(b), .. } = &*expr.node {
        if let ExprNode::Lambda { params, extra_params, body, .. } = &*b.node {
            if params.len() == 1 && extra_params.is_empty() {
                if let Some(Ty::Class { id, .. }) = find_var_ty(body, &params[0]) {
                    if is_core_or_stdlib_const(id.0.as_str())
                        || (!models.is_empty() && !models.contains(&id))
                    {
                        return;
                    }
                }
            }
        }
    }
    let matches = matches!(
        &*expr.node,
        ExprNode::Send { block: Some(b), .. }
            if matches!(&*b.node, ExprNode::Lambda { params, extra_params, .. } if params.len() == 1 && extra_params.is_empty())
    );
    if !matches {
        diags.push(residue(expr, "block is not a single-param lambda"));
        return;
    }
    if let ExprNode::Send { recv: Some(recv), block: Some(block), .. } = &*expr.node
        && let Some((owner, _)) = adder(recv)
        && assigns(block, &owner)
    {
        diags.push(residue(expr, "the block assigns the association's owner, which the save after it reads"));
        return;
    }
    // Inlined, the record would be added where it is built: with no type for its owner, nothing can add it after the block.
    if let ExprNode::Send { recv: Some(recv), .. } = &*expr.node
        && adder(recv).is_none()
        && unknown(recv)
    {
        diags.push(residue(expr, "the association runs callbacks and its owner has no type"));
        return;
    }
    let span = expr.span;
    // Analysis typed the `create` call as the record it builds.
    let created_ty = expr.ty.clone();
    let node = std::mem::replace(&mut *expr.node, ExprNode::Seq { exprs: vec![] });
    let ExprNode::Send { recv, method, args, block: Some(block), .. } = node else {
        unreachable!()
    };
    let ExprNode::Lambda { extra_params, params, body, .. } = *block.node else { unreachable!() };
    if !extra_params.is_empty() {
        unreachable!()
    }
    let name = params.into_iter().next().expect("single param checked");
    // Reuse the block body's own VarId for the binding so the body's
    // reads reference the local we assign.
    let var_id = find_var_id(&body, &name).unwrap_or(crate::ident::VarId(0));
    // This runs after analysis, so what it builds is typed here: the
    // record (the `create` call's type, else the block parameter's) and
    // `save`'s Bool. An untyped `X.new` reads to the post-lowering
    // diagnostics as a method the class does not have.
    let record_ty = created_ty
        .filter(|t| matches!(t, Ty::Class { .. }))
        .or_else(|| find_var_ty(&body, &name));
    let typed = |e: Expr, ty: Option<Ty>| match ty {
        Some(t) => with_ty(e, t),
        None => e,
    };
    let var = |sp| typed(Expr::new(sp, ExprNode::Var { id: var_id, name: name.clone() }), record_ty.clone());

    // In a class-method body `self.new` and bare `new` are identical
    // Ruby; emit the bare form (spinel's explicit-self dispatch fix
    // doesn't cover the builtin `new` yet — noted on matz/spinel#2157).
    let new_recv = match &recv {
        Some(r) if matches!(&*r.node, ExprNode::SelfRef) => None,
        other => other.clone(),
    };
    let added = recv.as_ref().and_then(adder);
    let assign = Expr::new(
        span,
        ExprNode::Assign {
            target: crate::expr::LValue::Var { id: var_id, name: name.clone() },
            value: Expr::new(
                span,
                ExprNode::Send {
                    recv: new_recv,
                    method: Symbol::from(if added.is_some() { "build" } else { "new" }),
                    args,
                    block: None,
                    parenthesized: true,
                },
            ),
        },
    );
    let assign = match (assign, &record_ty) {
        (mut a, Some(t)) => {
            if let ExprNode::Assign { value, .. } = &mut *a.node {
                value.ty = Some(t.clone());
                if added.is_some() {
                    value.decisions |= crate::expr::ADDED_AFTER_BLOCK;
                }
            }
            with_ty(a, t.clone())
        }
        (a, None) => a,
    };
    let save = with_ty(
        Expr::new(
            span,
            ExprNode::Send {
                recv: Some(var(span)),
                method: Symbol::from("save"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        ),
        Ty::Bool,
    );
    let save_step = if let Some((owner, name)) = added.filter(|_| record_ty.is_some()) {
        let prefix = if method.as_str() == "create!" { ADDS } else { "__create_" };
        Expr::new(
            span,
            ExprNode::Send {
                recv: (!matches!(&*owner.node, ExprNode::SelfRef)).then_some(owner),
                method: Symbol::from(format!("{prefix}{name}")),
                args: vec![var(span)],
                block: None,
                parenthesized: true,
            },
        )
    } else if method.as_str() == "create!" {
        // raise ActiveRecord::RecordInvalid, kv unless kv.save
        Expr::new(
            span,
            ExprNode::If {
                cond: save,
                then_branch: Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
                else_branch: Expr::new(
                    span,
                    ExprNode::Send {
                        recv: None,
                        method: Symbol::from("raise"),
                        args: vec![
                            Expr::new(
                                span,
                                ExprNode::Const {
                                    path: vec![
                                        Symbol::from("ActiveRecord"),
                                        Symbol::from("RecordInvalid"),
                                    ],
                                },
                            ),
                            var(span),
                        ],
                        block: None,
                        parenthesized: false,
                    },
                ),
            },
        )
    } else {
        save
    };
    *expr.node = ExprNode::Seq { exprs: vec![assign, body, save_step, var(span)] };
    expr.ty = record_ty;
}

/// The type analysis gave a read of the local `name` in `e`,
/// ignoring nested scopes that shadow `name`.
fn find_var_ty(e: &Expr, name: &Symbol) -> Option<Ty> {
    match &*e.node {
        ExprNode::Var { name: n, .. } if n == name && e.ty.is_some() => return e.ty.clone(),
        ExprNode::Let { name: bound, value, body, .. } => {
            if let Some(ty) = find_var_ty(value, name) {
                return Some(ty);
            }
            return if bound == name { None } else { find_var_ty(body, name) };
        }
        ExprNode::Lambda {
            params,
            rest_param,
            extra_params,
            block_param,
            block_locals,
            body,
            ..
        } => {
            for p in extra_params {
                if let Some(default) = &p.default {
                    if let Some(ty) = find_var_ty(default, name) {
                        return Some(ty);
                    }
                }
            }
            let shadows = params.iter().any(|p| p == name)
                || rest_param.as_ref() == Some(name)
                || extra_params.iter().any(|p| &p.name == name)
                || block_param.as_ref() == Some(name)
                || block_locals.iter().any(|p| p == name);
            return if shadows { None } else { find_var_ty(body, name) };
        }
        _ => {}
    }
    let mut found = None;
    e.node.for_each_child(&mut |c| {
        if found.is_none() {
            found = find_var_ty(c, name);
        }
    });
    found
}

pub(crate) fn find_var_id(e: &Expr, name: &Symbol) -> Option<crate::ident::VarId> {
    if let ExprNode::Var { id, name: n } = &*e.node {
        if n == name {
            return Some(*id);
        }
    }
    let mut found = None;
    e.node.for_each_child(&mut |c| {
        if found.is_none() {
            found = find_var_id(c, name);
        }
    });
    found
}
