//! Predicate cond rewrite. `blank?` / `present?` become
//! `(recv || "").empty?`: the nil guard from `lower::blank::or_empty_string`,
//! without `strip`. A template receiver is untyped, so the string arm's
//! `strip` would raise on an array, hash, or relation. `any?` /
//! `empty?` / `none?` stay collection `empty?`, with a nil-safe variant
//! for known-nullable locals. A record reference has no `empty?`, so
//! `blank?` / `present?` on one stay a nil test.

use crate::expr::{Expr, ExprNode};

use super::send;

/// Rewrite Rails-style emptiness predicates. Applied to the cond of
/// every template-level `if`:
///   `recv.present?`  →  `!((recv || "").empty?)`
///   `recv.blank?`    →  `(recv || "").empty?`
///   `recv.any?`      →  `!recv.empty?`
///   `recv.empty?` / `recv.none?`  →  `recv.empty?`
/// Recursive through `BoolOp` so `a.present? && b.any?` rewrites both
/// sides; other shapes pass through unchanged.
///
/// `blank?` / `present?` do not take a second nil-check, and they do
/// not `strip`. The `|| ""` already answers nil, and it is the same
/// guard the typed string arm wraps around `strip`. A view has no
/// receiver type: `strip` on `@posts` or `article.errors` raises.
/// Whitespace-only flash text stays the pre-existing view gap.
/// `any?` / `empty?` / `none?` still grow a nil-check when `recv` is a
/// known-nullable local (a view's extra_param with a `nil` default) or
/// a nilable-scalar reader (`nilable_reads`: typed_store attributes
/// with no default):
///   `notice.any?`    →  `!notice.nil? && !notice.empty?`
///   `notice.empty?`  →  `notice.nil? || notice.empty?`
/// Without that check a collection predicate NoMethodErrors when the
/// controller omits the kwarg.
///
/// When `recv` reads a record REFERENCE — a `belongs_to`/`has_one`
/// reader (`story.domain`) or a foreign-key column (`ms.domain_id`),
/// recognized via `refs` (the app's association-reader names) or the
/// `_id` suffix — the value is a record/Integer or nil, and Rails'
/// `present?`/`blank?` degrade to the nil test (`Object#blank?` is
/// `!self` when there's no `empty?`):
///   `story.domain.present?` → `!story.domain.nil?`
///   `ms.domain_id.blank?`   → `ms.domain_id.nil?`
/// `any?`/`empty?`/`none?` keep their collection forms — they're not
/// written against references in the corpus, and silently nil-testing
/// them would change real collection semantics.
pub(super) fn rewrite_predicates_in(cond: &Expr, ctx: &super::ViewCtx) -> Expr {
    rewrite_predicates_with_models(
        cond,
        &ctx.nullable_locals,
        &ctx.reference_reads,
        &ctx.nilable_scalar_reads,
        &ctx.model_classes,
        ctx.app_has_custom_any,
        ctx.app_has_custom_none,
    )
}

fn is_string_or_collection_ty(ty: Option<&crate::ty::Ty>) -> bool {
    matches!(
        ty,
        Some(
            crate::ty::Ty::Str
                | crate::ty::Ty::Array { .. }
                | crate::ty::Ty::Hash { .. }
                | crate::ty::Ty::Relation { .. }
        )
    )
}

fn is_nil_tested_value_ty(
    ty: Option<&crate::ty::Ty>,
    model_classes: &crate::det::HashSet<String>,
) -> bool {
    use crate::ty::Ty;
    let is_scalar_or_model = |t: &Ty| match t {
        Ty::Int | Ty::Float | Ty::Time | Ty::Date => true,
        Ty::Class { id, .. } => model_classes.contains(id.0.as_str()),
        _ => false,
    };
    match ty {
        Some(t) if is_scalar_or_model(t) => true,
        Some(Ty::Union { variants }) => {
            variants.iter().any(is_scalar_or_model)
                && variants.iter().all(|v| matches!(v, Ty::Nil) || is_scalar_or_model(v))
        }
        _ => false,
    }
}

pub(super) fn rewrite_predicates_with_models(
    cond: &Expr,
    nullable: &crate::det::HashSet<String>,
    refs: &crate::det::HashSet<String>,
    nilable_reads: &crate::det::HashSet<String>,
    model_classes: &crate::det::HashSet<String>,
    app_has_custom_any: bool,
    app_has_custom_none: bool,
) -> Expr {
    let new_node = match &*cond.node {
        ExprNode::Send {
            recv: Some(r),
            method,
            args,
            block: None,
            ..
        } if args.is_empty() => {
            let rewritten_recv = rewrite_predicates_with_models(
                r,
                nullable,
                refs,
                nilable_reads,
                model_classes,
                app_has_custom_any,
                app_has_custom_none,
            );
            // Bareword references (Rails flash helpers like `notice`) are
            // parsed as `Send { recv: None, method: <name>, args: [] }`
            // until something binds them as Vars; accept either shape.
            let recv_is_nullable = match &*rewritten_recv.node {
                ExprNode::Var { name, .. } => nullable.contains(name.as_str()),
                ExprNode::Send {
                    recv: None,
                    method,
                    args,
                    block: None,
                    ..
                } if args.is_empty() => nullable.contains(method.as_str()),
                // An index read (`flash[f]`, `params[:x]`) yields nil on a
                // missing key. Collection predicates (`empty?` / `any?`)
                // need the nil-check; `blank?` / `present?` already carry
                // `|| ""` and do not read this flag.
                ExprNode::Send { recv: Some(_), method, .. }
                    if method.as_str() == "[]" => true,
                // A nilable-scalar reader through a record — a
                // typed_store attribute with no default reads nil when
                // unset, so a collection predicate on it needs the guard.
                ExprNode::Send { recv: Some(_), method, args, block: None, .. }
                    if args.is_empty() =>
                {
                    nilable_reads.contains(method.as_str())
                }
                _ => false,
            };
            // Record-reference read: a receiver statically typed as an AR
            // model/scalar (or `| Nil`), or an association-reader / `_id`
            // read through a method, ivar, local var, or bareword send.
            let recv_is_reference = is_nil_tested_value_ty(rewritten_recv.ty.as_ref(), model_classes)
                || (!is_string_or_collection_ty(rewritten_recv.ty.as_ref())
                    && match &*rewritten_recv.node {
                        ExprNode::Send { recv: Some(_), method, args, block: None, .. }
                            if args.is_empty() =>
                        {
                            refs.contains(method.as_str()) || method.as_str().ends_with("_id")
                        }
                        ExprNode::Ivar { name } => {
                            refs.contains(name.as_str()) || name.as_str().ends_with("_id")
                        }
                        ExprNode::Var { name, .. } => {
                            refs.contains(name.as_str()) || name.as_str().ends_with("_id")
                        }
                        ExprNode::Send { recv: None, method, args, block: None, .. }
                            if args.is_empty() =>
                        {
                            refs.contains(method.as_str()) || method.as_str().ends_with("_id")
                        }
                        _ => false,
                    });
            if recv_is_reference && matches!(method.as_str(), "present?" | "blank?") {
                let nil_call =
                    send(Some(rewritten_recv), "nil?", Vec::new(), None, false);
                return if method.as_str() == "present?" {
                    send(None, "!", vec![nil_call], None, false)
                } else {
                    nil_call
                };
            }
            match method.as_str() {
                "present?" | "blank?" => {
                    // When the receiver is provably a String (e.g. a local bound
                    // from `yield` / `capture` / `content_for` / `raw(...)`), use
                    // ActiveSupport's whitespace-aware predicate so whitespace-only
                    // captured layout blocks (`"\n      \n    "`) read as blank.
                    // `flash[key]` can store non-String values (such as Array) on Ruby/Spinel,
                    // even though the shared Flash RBS types `[]` as `String?`. Never assume
                    // `.strip` is available on a flash subscript.
                    let is_flash_subscript = matches!(
                        &*rewritten_recv.node,
                        ExprNode::Send { recv: Some(r), method: m, .. }
                            if m.as_str() == "[]"
                                && matches!(
                                    &*r.node,
                                    ExprNode::Send { method: fm, .. } if fm.as_str() == "flash"
                                )
                    );
                    let known_string = !is_flash_subscript
                        && (matches!(
                            rewritten_recv.ty.as_ref().map(crate::ty::Ty::peel_nilable),
                            Some(crate::ty::Ty::Str)
                        ) || matches!(
                            &*rewritten_recv.node,
                            ExprNode::Lit { value: crate::expr::Literal::Str { .. } }
                                | ExprNode::StringInterp { .. }
                                | ExprNode::Yield { .. }
                        ) || matches!(
                            &*rewritten_recv.node,
                            ExprNode::Send { recv: Some(av), method: m, .. }
                                if m.as_str() == "raw"
                                    && matches!(
                                        &*av.node,
                                        ExprNode::Const { path }
                                            if path.iter().map(|s| s.as_str()).eq(["ActionView", "ViewHelpers"])
                                    )
                        ));
                    if known_string {
                        // `(recv || "").strip.empty?` — portable across all
                        // targets (including strict targets like Rust that do
                        // not ship `ActiveSupport.present?`), while treating
                        // whitespace-only captured strings as blank.
                        let span = rewritten_recv.span;
                        let guarded = crate::lower::blank::or_empty_string(
                            span,
                            rewritten_recv,
                            crate::ty::Ty::Str,
                        );
                        let mut stripped = send(Some(guarded), "strip", Vec::new(), None, true);
                        stripped.ty = Some(crate::ty::Ty::Str);
                        let mut empty_call = send(Some(stripped), "empty?", Vec::new(), None, false);
                        empty_call.ty = Some(crate::ty::Ty::Bool);
                        return if method.as_str() == "present?" {
                            let mut not_empty = send(None, "!", vec![empty_call], None, false);
                            not_empty.ty = Some(crate::ty::Ty::Bool);
                            not_empty
                        } else {
                            empty_call
                        };
                    }
                    // Nil guard in the IR, no `strip`: the receiver is untyped.
                    let span = rewritten_recv.span;
                    let guarded = crate::lower::blank::or_empty_string(
                        span,
                        rewritten_recv,
                        crate::ty::Ty::Untyped,
                    );
                    let empty_call = send(Some(guarded), "empty?", Vec::new(), None, false);
                    return if method.as_str() == "present?" {
                        send(None, "!", vec![empty_call], None, false)
                    } else {
                        empty_call
                    };
                }
                // `x.presence` in template statements (`<% chosen = typed[:mode].presence || "app" %>`)
                // and conditions: `walker::rewrite_helpers_in_expr` grounds `<%= ... %>` outputs,
                // while `<% ... %>` assignments and `if` conditions pass through here.
                "presence" => {
                    let mut call = Expr::new(
                        cond.span,
                        ExprNode::Send {
                            recv: Some(Expr::new(
                                cond.span,
                                ExprNode::Const {
                                    path: vec![crate::ident::Symbol::from("ActiveSupport")],
                                },
                            )),
                            method: crate::ident::Symbol::from("presence"),
                            args: vec![rewritten_recv],
                            block: None,
                            parenthesized: true,
                        },
                    );
                    call.ty = cond.ty.clone();
                    return call;
                }
                "any?" => {
                    // When the app defines a class/Data with a custom `def any?`
                    // and no `def empty?`, rewriting an untyped or nominal-class
                    // `r.any?` to `!r.empty?` raises NoMethodError at runtime.
                    let known_collection = matches!(
                        r.ty.as_ref().map(crate::ty::Ty::peel_nilable),
                        Some(
                            crate::ty::Ty::Array { .. }
                                | crate::ty::Ty::Hash { .. }
                                | crate::ty::Ty::Relation { .. }
                        )
                    );
                    let predicate = if app_has_custom_any && !known_collection {
                        send(
                            Some(rewritten_recv.clone()),
                            "any?",
                            Vec::new(),
                            None,
                            false,
                        )
                    } else {
                        let empty_call = send(
                            Some(rewritten_recv.clone()),
                            "empty?",
                            Vec::new(),
                            None,
                            false,
                        );
                        send(None, "!", vec![empty_call], None, false)
                    };
                    if recv_is_nullable {
                        let nil_call = send(
                            Some(rewritten_recv),
                            "nil?",
                            Vec::new(),
                            None,
                            false,
                        );
                        let not_nil = send(None, "!", vec![nil_call], None, false);
                        return Expr::new(
                            cond.span,
                            ExprNode::BoolOp {
                                op: crate::expr::BoolOpKind::And,
                                surface: crate::expr::BoolOpSurface::Symbol,
                                left: not_nil,
                                right: predicate,
                            },
                        );
                    }
                    return predicate;
                }
                "empty?" | "none?" => {
                    let known_collection = matches!(
                        r.ty.as_ref().map(crate::ty::Ty::peel_nilable),
                        Some(
                            crate::ty::Ty::Array { .. }
                                | crate::ty::Ty::Hash { .. }
                                | crate::ty::Ty::Relation { .. }
                        )
                    );
                    let pred_name = if method.as_str() == "none?" && app_has_custom_none && !known_collection {
                        "none?"
                    } else {
                        "empty?"
                    };
                    let empty_call = send(
                        Some(rewritten_recv.clone()),
                        pred_name,
                        Vec::new(),
                        None,
                        false,
                    );
                    if recv_is_nullable {
                        let nil_call = send(
                            Some(rewritten_recv),
                            "nil?",
                            Vec::new(),
                            None,
                            false,
                        );
                        return Expr::new(
                            cond.span,
                            ExprNode::BoolOp {
                                op: crate::expr::BoolOpKind::Or,
                                surface: crate::expr::BoolOpSurface::Symbol,
                                left: nil_call,
                                right: empty_call,
                            },
                        );
                    }
                    return empty_call;
                }
                _ => ExprNode::Send {
                    recv: Some(rewritten_recv),
                    method: method.clone(),
                    args: Vec::new(),
                    block: None,
                    parenthesized: false,
                },
            }
        }
        ExprNode::BoolOp { op, surface, left, right } => ExprNode::BoolOp {
            op: *op,
            surface: *surface,
            left: rewrite_predicates_with_models(left, nullable, refs, nilable_reads, model_classes, app_has_custom_any, app_has_custom_none),
            right: rewrite_predicates_with_models(right, nullable, refs, nilable_reads, model_classes, app_has_custom_any, app_has_custom_none),
        },
        ExprNode::Send { recv, method, args, block, parenthesized } => ExprNode::Send {
            recv: recv.as_ref().map(|r| rewrite_predicates_with_models(r, nullable, refs, nilable_reads, model_classes, app_has_custom_any, app_has_custom_none)),
            method: method.clone(),
            args: args.iter().map(|a| rewrite_predicates_with_models(a, nullable, refs, nilable_reads, model_classes, app_has_custom_any, app_has_custom_none)).collect(),
            block: block.as_ref().map(|b| rewrite_predicates_with_models(b, nullable, refs, nilable_reads, model_classes, app_has_custom_any, app_has_custom_none)),
            parenthesized: *parenthesized,
        },
        // `list.filter(&:present?)` — ingest expands the symbol-to-proc
        // to `{ |x| x.present? }`, over elements the view knows nothing
        // about (lobsters' story classes: `[:story, klass, cond && "upvoted",
        // …].filter(&:present?)`, Symbols, Strings and `false`). The
        // `.empty?` rewrite above would be wrong for a Symbol or `false`,
        // so the predicate is the runtime helper, which answers every kind
        // as Rails does (runtime/ruby/active_support_ext.rb). Only the
        // whole-body `param.present?` / `param.blank?` shape; any other
        // block is left alone.
        ExprNode::Lambda { params, extra_params, body, .. }
            if params.len() == 1
                && extra_params.is_empty()
                && matches!(&*body.node,
                    ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                        if args.is_empty()
                            && matches!(method.as_str(), "present?" | "blank?")
                            && matches!(&*r.node, ExprNode::Var { name, .. } if *name == params[0])) =>
        {
            let ExprNode::Send { recv: Some(r), method, .. } = &*body.node else { unreachable!() };
            let mut node = (*cond.node).clone();
            if let ExprNode::Lambda { body, .. } = &mut node {
                *body = Expr::new(
                    body.span,
                    ExprNode::Send {
                        recv: Some(Expr::new(
                            body.span,
                            ExprNode::Const { path: vec![crate::ident::Symbol::from("ActiveSupport")] },
                        )),
                        method: method.clone(),
                        args: vec![r.clone()],
                        block: None,
                        parenthesized: true,
                    },
                );
            }
            node
        }
        other => other.clone(),
    };
    let mut out = Expr::new(cond.span, new_node);
    out.decisions |= cond.decisions
        & (crate::expr::CONST_PATH
            | crate::expr::GROUNDED_TIME_FORMAT
            | crate::expr::ERASED_KEYWORD_SPLAT
            | crate::expr::APP_HELPER_CALL);
    // `TRY_FALLBACK_GUARD` shares its bit with `WRITTEN_EMPTY_PARENS` on Send/Hash;
    // propagate it only when the expression is a `BoolOp::And`.
    if matches!(&*cond.node, ExprNode::BoolOp { op: crate::expr::BoolOpKind::And, .. }) {
        out.decisions |= cond.decisions & crate::expr::TRY_FALLBACK_GUARD;
    }
    out.ty = cond.ty.clone();
    out.set_hint(*cond.hint());
    out
}

/// `x.presence` / `x.present?` / `x.blank?` anywhere in a helper's argument, as the runtime's
/// `ActiveSupport.presence(x)`. Only the CRuby overlay reopens Object with them; elsewhere the call raises on nil.
/// The runtime predicate answers every kind of value as Rails does, which matters here: an argument, unlike a
/// condition, is often a Boolean or a number, where `rewrite_predicates`'s `.empty?` form would raise.
pub(super) fn ground_blank_calls(e: &mut Expr, app_has_own_blank: bool) {
    e.node.for_each_child_mut(&mut |child| ground_blank_calls(child, app_has_own_blank));
    let span = e.span;
    let ExprNode::Send { recv, method, args, block: None, parenthesized } = &mut *e.node else { return };
    if !args.is_empty() || !matches!(method.as_str(), "presence" | "present?" | "blank?") {
        return;
    }
    let is_string = |r: &Expr| matches!(r.ty.as_ref().map(crate::ty::Ty::peel_nilable), Some(crate::ty::Ty::Str));
    let Some(r) = recv.take_if(|r| !app_has_own_blank || is_string(r)) else { return };
    args.push(r);
    *recv = Some(Expr::new(span, ExprNode::Const { path: vec![crate::ident::Symbol::from("ActiveSupport")] }));
    *parenthesized = true;
}
