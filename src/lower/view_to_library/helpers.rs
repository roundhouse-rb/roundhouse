//! View-helper call construction. Translates classified view-helper
//! kinds (`link_to`, `dom_id`, `pluralize`, …) into spinel-shape
//! `ViewHelpers.*` / `RouteHelpers.*` / `Inflector.*` Sends, and
//! handles URL-position argument lowering.

use crate::expr::{Expr, ExprNode, InterpPart, LValue, Literal};
use crate::ident::{Symbol, VarId};
use crate::naming::{singularize, snake_case};
use crate::span::Span;
use crate::ty::Ty;

use crate::lower::view::{
    classify_nested_url_element, classify_view_url_arg, NestedUrlElement, ViewHelperKind,
    ViewUrlArg,
};

use super::attr_parts::{
    append_attr_parts, default_form_class, default_method_sym, lit_str_coerce, string_interp,
    take_opt,
};
use super::walker::rewrite_helpers_in_expr;
use super::{
    bare_record_name, lit_str, lit_sym, route_helpers_call, send, var_ref,
    view_helpers_call, ViewCtx,
};

/// `turbo_stream.<action>(target[, record])` → `Broadcasts
/// .turbo_stream_fragment("<action>", <target>, <html>)`.
///
/// The markup itself stays in each target's hand-written `Broadcasts`
/// (the same composer the model-side `broadcast_append_to` path uses),
/// so a change to the `<turbo-stream>` element has one owner rather than
/// a second copy here.
///
/// TARGET: a bare record is its `dom_id`, which is what Rails does — a
/// Symbol or String is the id verbatim, and anything else (typically an
/// explicit `dom_id(...)`) is already a String.
///
/// HTML: a bare record renders ITS partial, by the same dir/singular
/// convention `render @record` uses — `@message` → `Views::Messages
/// .message(message)`. `remove` carries no `<template>`, so it gets "".
/// Is this receiver the `turbo_stream` builder? Used to tell "not a
/// turbo_stream call at all" from "a turbo_stream call we don't lower",
/// so only the latter files a residue line.
pub(super) fn is_turbo_stream_builder(recv: Option<&Expr>) -> bool {
    match recv.map(|r| &*r.node) {
        Some(ExprNode::Send { recv: None, method, args, block: None, .. }) => {
            method.as_str() == "turbo_stream" && args.is_empty()
        }
        Some(ExprNode::Var { name, .. }) => name.as_str() == "turbo_stream",
        _ => false,
    }
}

/// `turbo_stream.<action> target, partial: "…"` with optional `locals:`,
/// `collection:`, `as:`, and `method:` (`:morph` / `:replace` on `replace` /
/// `update`): the option form, rendering a partial.
pub(super) struct TurboStreamPartial<'a> {
    pub target: &'a Expr,
    pub partial: &'a str,
    pub locals: Option<&'a [(Expr, Expr)]>,
    pub collection: Option<&'a Expr>,
    pub as_name: Option<&'a str>,
    pub method: Option<&'a str>,
}

/// Parse a Turbo 8 stream `method:` option (`:morph` / `:replace`, Symbol or
/// String literal), allowed on `replace` and `update`.
pub(super) fn turbo_stream_method_opt<'a>(action: &str, v: &'a Expr) -> Option<&'a str> {
    // Not one whose own signature has no `method:`, which hands it on to the render.
    if matches!(action, "append" | "prepend" | "before" | "after" | "remove") {
        return None;
    }
    let val = match &*v.node {
        ExprNode::Lit { value: Literal::Sym { value } } => value.as_str(),
        ExprNode::Lit { value: Literal::Str { value } } => value.as_str(),
        _ => return None,
    };
    matches!(val, "morph" | "replace").then_some(val)
}

/// Parse arguments of a block-form `turbo_stream.<action>(target[, method: :morph]) do … end`.
/// Returns `Some(None)` for `[target]`, `Some(Some("morph"))` for `[target, { method: :morph }]`,
/// or `None` when any unrecognized option or extra positional argument is present.
pub(super) fn turbo_stream_block_method<'a>(action: &str, args: &'a [Expr]) -> Option<Option<&'a str>> {
    match args {
        [_] => Some(None),
        [_, opts] => {
            let ExprNode::Hash { entries, .. } = &*opts.node else { return None };
            let mut found = None;
            for (k, v) in entries {
                let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else { return None };
                if key.as_str() == "method" {
                    found = Some(turbo_stream_method_opt(action, v)?);
                } else {
                    return None;
                }
            }
            Some(found)
        }
        _ => None,
    }
}

/// The option form the walker lowers, for it and for the render graph
/// alike, so the graph has an edge exactly where a partial is rendered.
/// None for an option it does not read (`layout:`), a `partial:` or
/// `locals:` that is not a literal, or `as:` without `collection:` —
/// dropping any of them would render the partial wrong.
pub(super) fn turbo_stream_partial<'a>(
    recv: Option<&Expr>,
    method: &'a str,
    args: &'a [Expr],
) -> Option<TurboStreamPartial<'a>> {
    if !is_turbo_stream_builder(recv) {
        return None;
    }
    let (method, _, args) = crate::lower::view::turbo_stream_action(method, args)?;
    turbo_stream_partial_options(method, args)
}

/// [`turbo_stream_partial`] of a call whose action is already read.
pub(super) fn turbo_stream_partial_options<'a>(method: &'a str, args: &'a [Expr]) -> Option<TurboStreamPartial<'a>> {
    if method == "remove" {
        return None;
    }
    let [target, opts] = args else { return None };
    let ExprNode::Hash { entries, .. } = &*opts.node else { return None };
    let (mut partial, mut locals, mut collection, mut as_name, mut turbo_method) = (None, None, None, None, None);
    for (k, v) in entries {
        let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else { return None };
        match (key.as_str(), &*v.node) {
            ("partial", ExprNode::Lit { value: Literal::Str { value } }) => partial = Some(value.as_str()),
            ("locals", ExprNode::Hash { entries, .. }) => locals = Some(entries.as_slice()),
            ("collection", _) => collection = Some(v),
            ("as", ExprNode::Lit { value: Literal::Sym { value } }) => as_name = Some(value.as_str()),
            ("as", ExprNode::Lit { value: Literal::Str { value } }) => as_name = Some(value.as_str()),
            ("method", _) => turbo_method = Some(turbo_stream_method_opt(method, v)?),
            _ => return None,
        }
    }
    if as_name.is_some() && collection.is_none() {
        return None;
    }
    Some(TurboStreamPartial { target, partial: partial?, locals, collection, as_name, method: turbo_method })
}

/// The `<turbo-stream target=…>` value for a `turbo_stream.<action>`
/// call's first argument. Shared by all three spellings — positional,
/// option-hash and block — so they cannot disagree about what a bare
/// record means.
///
/// A bare record is its `dom_id`, which is what Rails does; a Symbol is
/// the id verbatim; anything else (typically an explicit `dom_id(...)`)
/// is already a String.
///
/// Escaped here: `Broadcasts.turbo_stream_fragment` writes it into the tag as given, and it may be the request's.
pub(super) fn turbo_stream_target(target: &Expr, ctx: &ViewCtx) -> Expr {
    let value = turbo_stream_target_value(target, ctx);
    // `h(…)` is html_safe, which Rails' tag helper leaves as it is.
    if matches!(&*target.node, ExprNode::Send { recv: None, method, args, .. } if matches!(method.as_str(), "h" | "html_escape") && args.len() == 1) {
        return value;
    }
    let plain = |e: &Expr| match &*e.node {
        ExprNode::Lit { value: Literal::Sym { value } } => super::html_escape_fold(value.as_str()) == value.as_str(),
        ExprNode::Lit { value: Literal::Str { value } } => super::html_escape_fold(value) == *value,
        _ => false,
    };
    match &*value.node {
        ExprNode::Lit { value: Literal::Str { value } } => lit_str(super::html_escape_fold(value)),
        ExprNode::Send { recv: Some(r), method, args, .. }
            if method.as_str() == "dom_id"
                && args.iter().skip(1).all(plain)
                && matches!(&*r.node, ExprNode::Const { path } if path.last().is_some_and(|s| s.as_str() == "ViewHelpers")) =>
        {
            value
        }
        // A helper that answers escaped text (`truncate`), as `h` does.
        ExprNode::Send { recv: Some(r), method, .. }
            if method.as_str() == "html_escape"
                && matches!(&*r.node, ExprNode::Const { path } if path.last().is_some_and(|s| s.as_str() == "ViewHelpers")) =>
        {
            value
        }
        _ => view_helpers_call("html_escape", vec![send(Some(value), "to_s", Vec::new(), None, false)]),
    }
}

fn turbo_stream_target_value(target: &Expr, ctx: &ViewCtx) -> Expr {
    use crate::expr::Literal;
    match &*target.node {
        ExprNode::Lit { value: Literal::Sym { value } } => lit_str(value.as_str().to_string()),
        ExprNode::Const { path } => {
            let class = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
            match ctx.model_param_keys.get(&class).filter(|_| ctx.model_lineage.contains_key(&class)) {
                Some(key) => lit_str(format!("new_{key}")),
                None => rewrite_helpers_in_expr(target, ctx),
            }
        }
        // `[record, :prefix]`, as `dom_id` takes the two.
        ExprNode::Array { elements, .. }
            if elements.len() <= 2 && elements.first().is_some_and(|e| {
                is_model_typed(e, ctx) || !matches!(e.ty, Some(Ty::Str | Ty::Sym)) && bare_record_name(e).is_some_and(|n| ctx.model_singulars.contains(&n))
            }) =>
        {
            view_helpers_call("dom_id", elements.iter().map(|e| rewrite_helpers_in_expr(e, ctx)).collect())
        }
        _ if is_model_typed(target, ctx) => view_helpers_call("dom_id", vec![rewrite_helpers_in_expr(target, ctx)]),
        ExprNode::Var { name, .. } | ExprNode::Ivar { name } => {
            let is_str = ctx.str_ivars.contains(name.as_str())
                || matches!(
                    target.ty.as_ref().map(|t| t.peel_nilable()),
                    Some(crate::ty::Ty::Str | crate::ty::Ty::Sym)
                );
            if is_str {
                rewrite_helpers_in_expr(target, ctx)
            } else {
                view_helpers_call("dom_id", vec![rewrite_helpers_in_expr(target, ctx)])
            }
        }
        // A local the analyzer knows only as a bare call. Not every such one: an untyped local may be the id itself.
        ExprNode::Send { recv: None, method, args, block: None, .. }
            if args.is_empty()
                && ctx.is_local(method.as_str())
                && !matches!(target.ty.as_ref().map(|t| t.peel_nilable()), Some(crate::ty::Ty::Str | crate::ty::Ty::Sym))
                && ctx.model_classes.contains(&crate::naming::camelize(method.as_str())) =>
        {
            view_helpers_call("dom_id", vec![rewrite_helpers_in_expr(target, ctx)])
        }
        _ => rewrite_helpers_in_expr(target, ctx),
    }
}

/// `Broadcasts.turbo_stream_fragment("<action>", <target>, <html>)`.
/// The markup lives in each target's hand-written `Broadcasts` — the
/// same composer the model-side `broadcast_append_to` path uses — so a
/// change to the `<turbo-stream>` element has one owner.
pub(super) fn turbo_stream_fragment_call(action: &str, target: Expr, html: Expr) -> Expr {
    send(
        Some(Expr::new(
            Span::synthetic(),
            ExprNode::Const { path: vec![Symbol::from("Broadcasts")] },
        )),
        "turbo_stream_fragment",
        vec![lit_str(action.to_string()), target, html],
        None,
        true,
    )
}

/// The element's `target`, or `targets` where `all`: a selector as written, and `#` before a record's id.
pub(super) fn turbo_stream_named(target: &Expr, all: bool, ctx: &ViewCtx) -> Expr {
    let value = turbo_stream_target(target, ctx);
    // Not the text a `dom_id(…)` of the call's own answers, which is the selector as written.
    let called = matches!(&*target.node, ExprNode::Send { method, .. } if method.as_str() == "dom_id");
    let record = match &*turbo_stream_target_value(target, ctx).node {
        ExprNode::Send { method, .. } => method.as_str() == "dom_id" && !called,
        _ => matches!(&*target.node, ExprNode::Const { .. }),
    };
    if !(all && record) {
        return value;
    }
    string_interp(vec![InterpPart::Text { value: "#".to_string() }, InterpPart::Expr { expr: in_an_attribute(value) }])
}

/// Text for an attribute: a record's key may be its users' own.
fn in_an_attribute(value: Expr) -> Expr {
    let settled = match &*value.node {
        ExprNode::Lit { .. } => true,
        ExprNode::Send { method, .. } => method.as_str() == "html_escape",
        _ => false,
    };
    if settled { value } else { view_helpers_call("html_escape", vec![value]) }
}

/// The element with its content: a selector's is written here, as no target's `Broadcasts` takes one.
pub(super) fn turbo_stream_element(action: &str, all: bool, target: Expr, html: Expr, turbo_method: Option<&str>) -> Expr {
    if !all {
        return turbo_stream_fragment_with_method_call(action, target, html, turbo_method);
    }
    let method = turbo_method.map(|m| format!(" method=\"{m}\"")).unwrap_or_default();
    string_interp(vec![
        InterpPart::Text { value: format!("<turbo-stream{method} action=\"{action}\" targets=\"") },
        InterpPart::Expr { expr: target },
        InterpPart::Text { value: "\"><template>".to_string() },
        InterpPart::Expr { expr: html },
        InterpPart::Text { value: "</template></turbo-stream>".to_string() },
    ])
}

pub(super) fn turbo_stream_fragment_with_method_call(
    action: &str,
    target: Expr,
    html: Expr,
    turbo_method: Option<&str>,
) -> Expr {
    match turbo_method {
        None => turbo_stream_fragment_call(action, target, html),
        Some(m) => send(
            Some(Expr::new(
                Span::synthetic(),
                ExprNode::Const { path: vec![Symbol::from("Broadcasts")] },
            )),
            "turbo_stream_fragment_with",
            vec![
                lit_str(action.to_string()),
                target,
                html,
                lit_str(format!(" method=\"{m}\"")),
            ],
            None,
            true,
        ),
    }
}

pub(super) fn emit_turbo_stream_fragment(
    ts: &crate::lower::view::TurboStreamCall<'_>,
    ctx: &ViewCtx,
) -> Option<Expr> {
    use crate::naming::pluralize_snake;

    let record_name = |e: &Expr| match &*e.node {
        ExprNode::Var { name, .. } | ExprNode::Ivar { name } => Some(name.as_str().to_string()),
        _ => None,
    };

    let emit_call = |action: &str, target_expr: Expr, html_expr: Expr| -> Expr {
        if ts.targets_attr {
            let mut parts = vec![
                InterpPart::Text { value: format!("<turbo-stream action=\"{action}\" targets=\"") },
                InterpPart::Expr { expr: target_expr },
            ];
            if ts.content.is_some() {
                parts.push(InterpPart::Text { value: "\"><template>".to_string() });
                parts.push(InterpPart::Expr { expr: html_expr });
                parts.push(InterpPart::Text { value: "</template></turbo-stream>".to_string() });
            } else {
                parts.push(InterpPart::Text { value: "\"></turbo-stream>".to_string() });
            }
            Expr::new(Span::synthetic(), ExprNode::StringInterp { parts })
        } else {
            turbo_stream_fragment_call(action, target_expr, html_expr)
        }
    };

    let target = turbo_stream_named(ts.target, ts.targets_attr, ctx);

    let html = match ts.content {
        None => lit_str(String::new()),
        // Markup the controller already rendered
        // (`turbo_stream.append target, @message_html`). turbo-rails'
        // `render_template` renders a record's partial only when the
        // content has a `to_partial_path`; anything else goes into the
        // template as given, marked html_safe, so a String is not
        // escaped.
        Some(content)
            if matches!(content.ty, Some(crate::ty::Ty::Str))
                || record_name(content).is_some_and(|name| ctx.str_ivars.contains(&name)) =>
        {
            rewrite_helpers_in_expr(content, ctx)
        }
        Some(content)
            if matches!(content.ty, Some(crate::ty::Ty::Int | crate::ty::Ty::Float | crate::ty::Ty::Bool)) =>
        {
            send(Some(rewrite_helpers_in_expr(content, ctx)), "to_s", Vec::new(), None, false)
        }
        Some(content) => {
            // Only the render-this-record form when the record's partial
            // actually exists; otherwise Rails writes non-record scalars
            // or computed text expressions directly via `to_s`.
            // turbo-rails renders records `formats: :html` (`render_record`),
            // whatever template the builder is written in.
            if let Some(name) = record_name(content) {
                let dir = pluralize_snake(&name);
                let module_camel = crate::naming::camelize_path(&crate::naming::snake_case(&dir));
                let method_sym = ctx.partial_stems.stem(&module_camel, &name);
                let partial_exists = ctx.view_formats.is_empty()
                    || ctx.view_formats.contains(&(
                        (module_camel, method_sym),
                        super::ViewKind::Partial,
                        "html".to_string(),
                    ));
                if partial_exists {
                    let partial = format!("{dir}/{name}");
                    if let Some(rendered) = super::partial::named_partial_call(
                        &partial,
                        Some(&rewrite_helpers_in_expr(content, ctx)),
                        None,
                        &ctx.in_formats(&["html"]),
                    ) {
                        return Some(emit_call(ts.action, target, rendered));
                    }
                }
            }
            // Its partial is one this pass cannot name; its `to_s` would be `#<Message>`.
            if is_model_typed(content, ctx) {
                return None;
            }
            send(Some(rewrite_helpers_in_expr(content, ctx)), "to_s", Vec::new(), None, false)
        }
    };

    Some(emit_call(ts.action, target, html))
}

/// A bare helper call whose result Rails returns html-safe: an element
/// (`link_to`, `content_tag`, the meta and link tags,
/// `turbo_stream_from`'s source) or `content_for`'s capture. Rails'
/// escape passes such a value through as it is, so `content_tag`'s
/// content and `<%= h(…) %>` write it unescaped.
pub(super) fn is_markup_helper_call(e: &Expr, ctx: &ViewCtx) -> bool {
    use ViewHelperKind::*;
    !super::walker::is_app_helper_call(e) && matches!(&*e.node,
        ExprNode::Send { recv: None, method, args, block: None, parenthesized }
            if matches!(
                super::walker::classify_template_helper(method.as_str(), args, *parenthesized, ctx),
                Some(SelectDate { .. } | LinkTo { .. } | LinkToIf { .. } | ButtonTo { .. } | ContentTag { .. }
                    | CsrfMetaTags | CspMetaTag | TurboRefreshTag { .. } | StylesheetLinkTag { .. } | AssetTags { .. }
                    | JavascriptImportmapTags { .. } | EngineImportmapTags { .. } | SettledImportmap { .. }
                    | TurboStreamFrom { .. } | ContentForGetter { .. })
            ))
}

pub(super) fn emit_view_helper_call(kind: &ViewHelperKind<'_>, ctx: &ViewCtx) -> Option<Expr> {
    use ViewHelperKind::*;
    match kind {
        TurboStreamFrom { streamables } => {
            if let Some(refused) = blank_streamables(streamables) {
                return Some(refused);
            }
            let (name, channel) = view_stream_from(streamables, ctx)?;
            if let Some(ExprNode::Hash { entries, .. }) = streamables.last().map(|a| &*a.node)
                && (entries.len() != 1 || channel_option(streamables.last()?).is_none())
            {
                return Some(stream_source(name, entries, ctx));
            }
            Some(view_helpers_call("turbo_stream_from", vec![name, channel]))
        }
        // `attrs` is a Hash literal whose VALUES can themselves be a
        // helper call (the HAML compiler's shortcut-class merge emits
        // `render_attrs({ class: haml_class("g", k), … })`) — thread it
        // back through the walk first, so a nested helper reaches its
        // own `ActionView::ViewHelpers.*` emit instead of surviving as a
        // bare, unqualified call the Views module has no method for.
        RenderAttrs { attrs } => {
            Some(view_helpers_call("render_attrs", vec![rewrite_helpers_in_expr(attrs, ctx)]))
        }
        HamlAttrs { attrs } => Some(view_helpers_call("haml_attrs", vec![rewrite_helpers_in_expr(attrs, ctx)])),
        HamlObject { args } => Some(view_helpers_call("haml_object", args.iter().map(|a| rewrite_helpers_in_expr(a, ctx)).collect())),
        HamlMerge { first, rest } => {
            Some(view_helpers_call("haml_merge", vec![rewrite_helpers_in_expr(first, ctx), rewrite_helpers_in_expr(rest, ctx)]))
        }
        HamlClass { static_classes, value } => Some(view_helpers_call(
            "haml_class",
            vec![rewrite_helpers_in_expr(static_classes, ctx), rewrite_helpers_in_expr(value, ctx)],
        )),
        HamlId { static_id, value } => Some(view_helpers_call(
            "haml_id",
            vec![rewrite_helpers_in_expr(static_id, ctx), rewrite_helpers_in_expr(value, ctx)],
        )),
        DomId { record, prefix } => {
            let mut args = vec![(*record).clone()];
            if let Some(p) = prefix {
                args.push((*p).clone());
            }
            Some(view_helpers_call("dom_id", args))
        }
        // Rails' `pluralize` returns a String that isn't html-safe (the
        // word is the caller's), so the template escapes it, as it does
        // `truncate`'s.
        SelectDate { args } => super::form_builder::select_date(args, ctx),
        Pluralize { count, word, plural } => {
            let count = rewrite_helpers_in_expr(*count, ctx);
            let word = rewrite_helpers_in_expr(*word, ctx);
            let plural = plural.cloned().map(|p| rewrite_helpers_in_expr(&p, ctx));
            let pluralized = crate::lower::view::pluralize_helper_call(
                count, word, plural,
            );
            Some(view_helpers_call("html_escape", vec![pluralized]))
        }
        // Rails' `escape_javascript` answers an html-safe String only for an html-safe text; `<%= %>` escapes the rest.
        // Each branch is html-safe or not by itself.
        EscapeJavascript { text } if matches!(&*text.node, ExprNode::If { .. }) => {
            let ExprNode::If { cond, then_branch, else_branch } = &*text.node else { unreachable!() };
            let js = |text: &Expr| emit_view_helper_call(&EscapeJavascript { text }, ctx);
            let node = ExprNode::If { cond: super::predicates::rewrite_predicates_in(&rewrite_helpers_in_expr(cond, ctx), ctx), then_branch: js(then_branch)?, else_branch: js(else_branch)? };
            Some(Expr { ty: Some(crate::ty::Ty::Str), ..Expr::new(text.span, node) })
        }
        EscapeJavascript { text } => {
            // A receiverless helper (`content_tag`, `link_to`, `raw`) answers markup Rails marks html-safe.
            // Not every helper: one answering plain text (`dom_id`, `pluralize`) is unsafe in Rails and escaped by `<%= %>`.
            let markup = is_markup_helper_call(text, ctx)
                || matches!(&*text.node, ExprNode::Send { recv: None, method, args, .. }
                    if matches!(method.as_str(), "raw" | "h" | "html_escape") && args.len() == 1 && !ctx.is_local(method.as_str()));
            // Not the text as written: a helper inside it (`j truncate(…)`) lowers first, as at the top of `<%= %>`.
            let text = rewrite_helpers_in_expr(text, ctx);
            let raw_arg = |e: &Expr| match &*e.node {
                ExprNode::Send { recv, method, args, .. }
                    if method.as_str() == "raw" && args.len() == 1
                        && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::Const { path } if path.last().is_some_and(|p| p.as_str() == "ViewHelpers"))) =>
                {
                    Some(args[0].clone())
                }
                _ => None,
            };
            let js = |e: Expr| view_helpers_call("escape_javascript", vec![lit_str_coerce(e)]);
            if let Some(safe) = raw_arg(&text).or_else(|| super::walker::safe_buffer_value(&text, ctx)) {
                Some(js(safe))
            } else if markup {
                Some(js(text))
            } else {
                Some(view_helpers_call("html_escape", vec![js(text)]))
            }
        }
        Truncate { text, opts } => {
            // Spinel-blog convention: `truncate` returns a plain
            // (non-html-safe) string, so its output gets wrapped in
            // `html_escape` before going to `io`. Other helpers
            // (link_to / button_to / dom_id / turbo_stream_from /
            // pluralize / content_for_get) return strings that are
            // already escape-correct and pass through raw.
            // `.to_s` on the text for the same reason as link_to's
            // label: it is routinely a nullable column read
            // (`truncate(article.body, length: 100)`) and the runtime
            // helper is monomorphic `(String, …) -> String`. Rails
            // renders nil as the empty string here too.
            let safe = super::walker::truncate_safe_text(text, ctx);
            let markup = safe.is_some();
            let mut args = vec![lit_str_coerce(safe.unwrap_or_else(|| (*text).clone()))];
            if let Some(o) = opts {
                args.push((*o).clone());
            }
            if markup {
                return Some(view_helpers_call("truncate_safe", args));
            }
            let truncated = view_helpers_call("truncate", args);
            Some(view_helpers_call("html_escape", vec![truncated]))
        }
        // Rails' `simple_format` with `sanitize: false` writes the text as
        // it is (`raw`) inside each paragraph's tag and returns an html-safe
        // buffer: appended as it is. The text gets `.to_s` as `truncate`'s
        // does (a nullable column read; Rails renders nil as one empty
        // paragraph, as it does ""). A literal `nil` is that `""` already.
        SimpleFormat { text, html_opts, wrapper_tag } => {
            let text = match &*text.node {
                ExprNode::Lit { value: Literal::Nil } => lit_str(String::new()),
                _ => lit_str_coerce((*text).clone()),
            };
            let mut args = vec![text, lit_sym(wrapper_tag.clone())];
            if let Some(o) = html_opts {
                args.push((*o).clone());
            }
            Some(view_helpers_call("simple_format", args))
        }
        WordWrap { text, opts } => {
            let mut args = vec![lit_str_coerce((*text).clone())];
            if let Some(o) = opts {
                args.push((*o).clone());
            }
            let wrapped = view_helpers_call("word_wrap", args);
            Some(view_helpers_call("html_escape", vec![wrapped]))
        }
        // `content_tag_html` with the content escaped here: the runtime's
        // `content_tag` is that, but its optional `content` makes Go's
        // signature variadic `interface{}`, which takes no options map.
        // The name is checked and the options written through
        // `render_attrs` there, so the String is appended unescaped. The
        // options take the block form's shape: a positional Hash (Crystal
        // binds no keyword to `opts`), with a literal `class:` Array
        // space-joined.
        ContentTag { name, content, opts } => {
            // Rails escapes the content unless it is html-safe: an
            // `x.html_safe` or `raw(x)` (`x.to_s.html_safe`), an escape the
            // template applied (`h(x)`), or a helper
            // whose call here is markup (`link_to`, a nested `content_tag`,
            // `turbo_stream_from`'s element, `content_for`'s capture). A
            // `truncate` or `word_wrap` (an html-safe buffer, alone or in a
            // `+`) is written as it is below, by `safe_buffer_value`; a
            // `pluralize`, a plain String, is escaped once. The other kinds
            // (`dom_id`) are escaped like any String.
            let is_helper_markup = |e: &Expr| is_markup_helper_call(e, ctx);
            let helper_markup = is_helper_markup(content);
            let raw_value = match &*content.node {
                ExprNode::Send { recv: None, method, args, block: None, .. }
                    if method.as_str() == "raw" && args.len() == 1 && !ctx.is_local("raw") =>
                {
                    Some(args[0].clone())
                }
                _ => None,
            };
            // An escape the template already applied (`h(x)`,
            // `ERB::Util.html_escape(x)`) is html-safe in Rails too: escaped
            // here once, through the view helpers' `html_escape`.
            let escaped_value = match &*content.node {
                ExprNode::Send { recv: None, method, args, block: None, .. }
                    if method.as_str() == "h" && args.len() == 1 && !ctx.is_local("h") =>
                {
                    Some(&args[0])
                }
                ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                    if matches!(method.as_str(), "html_escape" | "h")
                        && args.len() == 1
                        && matches!(&*r.node, ExprNode::Const { path } if path.iter().map(|p| p.as_str()).eq(["ERB", "Util"])) =>
                {
                    Some(&args[0])
                }
                _ => None,
            };
            let content = match raw_value.or_else(|| super::walker::html_safe_value(content, ctx)) {
                Some(safe) => lit_str_coerce(rewrite_helpers_in_expr(&safe, ctx)),
                None if helper_markup => lit_str_coerce(rewrite_helpers_in_expr(content, ctx)),
                None => {
                    // `h` leaves an html-safe argument as it is
                    // (`h(x.html_safe)`, `h(raw(x))`, `h(content_tag(…))`,
                    // a helper's markup as the bare content takes it).
                    let safe_arg = escaped_value.and_then(|v| match &*v.node {
                        ExprNode::Send { recv: None, method, args, block: None, .. }
                            if method.as_str() == "raw" && args.len() == 1 && !ctx.is_local("raw") =>
                        {
                            Some(args[0].clone())
                        }
                        _ if is_helper_markup(v) => Some(v.clone()),
                        _ => super::walker::html_safe_value(v, ctx),
                    });
                    match safe_arg {
                        Some(safe) => lit_str_coerce(rewrite_helpers_in_expr(&safe, ctx)),
                        None => {
                            let lowered = rewrite_helpers_in_expr(escaped_value.unwrap_or(content), ctx);
                            // Content Rails holds as an html-safe buffer
                            // (`truncate(x)`, `truncate(x) + "!"`) is written
                            // as it is, and `h` leaves one as it is too; a
                            // `pluralize` or any other String is escaped.
                            match super::walker::safe_buffer_value(&lowered, ctx) {
                                Some(safe) if matches!(&*safe.node, ExprNode::Send { method, .. } if matches!(method.as_str(), "html_escape" | "truncate_safe" | "+")) => safe,
                                Some(safe) => lit_str_coerce(safe),
                                None if super::walker::is_in_view_translate_any(&lowered) => {
                                    let (assign, rendered) = super::walker::translate_any_html_expr(lowered);
                                    Expr {
                                        ty: Some(crate::ty::Ty::Str),
                                        ..Expr::new(assign.span, ExprNode::Seq { exprs: vec![assign, rendered] })
                                    }
                                }
                                None => view_helpers_call("html_escape", vec![lit_str_coerce(lowered)]),
                            }
                        }
                    }
                }
            };
            let mut args = vec![rewrite_helpers_in_expr(name, ctx), content];
            if let Some(o) = opts {
                let o = match &*o.node {
                    ExprNode::Hash { entries, kwargs } => Expr::new(o.span, ExprNode::Hash {
                        entries: entries.iter().map(|(k, v)| (k.clone(), super::form_with::simplify_opts_value(k, v))).collect(),
                        kwargs: *kwargs,
                    }),
                    _ => (*o).clone(),
                };
                args.push(rewrite_helpers_in_expr(&o, ctx));
            }
            Some(view_helpers_call("content_tag_html", args))
        }
        ContentForGetter { slot } => Some(view_helpers_call(
            "content_for_get",
            vec![lit_sym(Symbol::from(*slot))],
        )),
        LinkTo { text, url, opts } => emit_link_to_inline(text, url, *opts, ctx),
        // Inlined as an `if` over the two `link_to` halves rather than
        // dispatched to the runtime helper, so the label is escaped
        // ONCE: a `truncate(…)` label lowers to `html_escape(truncate)`
        // on its own and a runtime `link_to` would escape it again,
        // where Rails' `truncate` is already an html_safe buffer.
        //
        // A url the lowering cannot resolve statically (campfire's
        // `opengraph_embed.href`, a reader on the local) goes to the
        // runtime `link_to`, which escapes its label itself — so a
        // label the Truncate arm already wrapped is handed over
        // unwrapped, and escaped once either way.
        LinkToIf { cond, text, url, opts, negate } => {
            // The label as the template's own helpers lower it: a
            // `truncate(…)` arrives as `html_escape(truncate(…))`,
            // already escape-correct, which the two branches below
            // each take exactly once. Only the view helpers' own
            // `html_escape`: an app's may not escape. `ERB::Util`'s
            // escape (that exact constant) is the same escape, and is
            // written as the view helpers' one.
            // Its argument is kept as the pre-escaped text before the
            // escape is built, since a literal's escape folds to text that
            // no longer looks escaped.
            let erb_util_arg = match &*text.node {
                ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                    if matches!(method.as_str(), "html_escape" | "h")
                        && args.len() == 1
                        && matches!(&*r.node, ExprNode::Const { path } if path.iter().map(|p| p.as_str()).eq(["ERB", "Util"])) =>
                {
                    Some(lit_str_coerce(rewrite_helpers_in_expr(&args[0], ctx)))
                }
                _ => None,
            };
            let (lowered, pre_escaped) = match erb_util_arg {
                Some(arg) => (view_helpers_call("html_escape", vec![arg.clone()]), Some(arg)),
                None => {
                    let lowered = rewrite_helpers_in_expr(text, ctx);
                    let pre_escaped = match &*lowered.node {
                        ExprNode::Send { recv: Some(r), method, args, .. }
                            if method.as_str() == "html_escape"
                                && args.len() == 1
                                && matches!(&*r.node, ExprNode::Const { path } if path.iter().map(|p| p.as_str()).eq(["ActionView", "ViewHelpers"])) =>
                        {
                            Some(args[0].clone())
                        }
                        // The runtime `link_to` escapes its label, as the arm above.
                        ExprNode::Send { recv: Some(r), method, args, .. }
                            if method.as_str() == "truncate_safe"
                                && matches!(&*r.node, ExprNode::Const { path } if path.iter().map(|p| p.as_str()).eq(["ActionView", "ViewHelpers"])) =>
                        {
                            Some(view_helpers_call("truncate", args.clone()))
                        }
                        _ => None,
                    };
                    (lowered, pre_escaped)
                }
            };
            let linked = match emit_link_to_inline(text, url, *opts, ctx) {
                Some(inline) => inline,
                None => {
                    let label = pre_escaped.clone().unwrap_or_else(|| lit_str_coerce(lowered.clone()));
                    // `:back` is Rails' `url_for(:back)`, the referrer, not a String to escape.
                    let href = if matches!(&*url.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "back") {
                        view_helpers_call("back_url", Vec::new())
                    } else {
                        rewrite_helpers_in_expr(url, ctx)
                    };
                    let mut args = vec![label, href];
                    if let Some(o) = opts {
                        args.push((*o).clone());
                    }
                    view_helpers_call("link_to", args)
                }
            };
            // The label as a bare `<%= %>` shows it: a buffer (`x.html_safe`,
            // a marked app method's call, a `truncate`, any of them on the
            // left of a `+`) as it is, the `+`'s plain operand escaped;
            // anything else escaped whole.
            let bare = if pre_escaped.is_some() {
                lowered
            } else {
                match super::walker::safe_buffer_value(&lowered, ctx) {
                    Some(safe) if matches!(&*safe.node, ExprNode::Send { method, .. } if matches!(method.as_str(), "html_escape" | "truncate_safe" | "+")) => safe,
                    Some(safe) => lit_str_coerce(safe),
                    None => view_helpers_call("html_escape", vec![lit_str_coerce(lowered)]),
                }
            };
            // `link_to_unless` links when the condition doesn't hold: the
            // same branches, swapped.
            let (then_branch, else_branch) = if *negate { (bare, linked) } else { (linked, bare) };
            Some(Expr::new(
                Span::synthetic(),
                ExprNode::If {
                    // The condition is a template condition in all but
                    // spelling: the same predicate grounding an `if`
                    // gets (`href.present?` on a nilable reader is a
                    // nil test, not a dispatch no compiled target has).
                    cond: super::predicates::rewrite_predicates_in(
                        &rewrite_helpers_in_expr(cond, ctx),
                        ctx,
                    ),
                    then_branch,
                    else_branch,
                },
            ))
        }
        ButtonTo { text, target, opts } => emit_button_to_inline(text, target, *opts, ctx).or_else(|| {
            // The inline form declines a label and a url computed as a
            // String that both run code (its markup writes the url first).
            // The runtime `button_to_raw` takes them in Ruby's order, the
            // label escaped once as the inline form escapes it; without
            // this the call stayed bare and the view module raised
            // NoMethodError.
            if !matches!(target.ty, Some(crate::ty::Ty::Str)) {
                return None;
            }
            // The options are lowered as the url is: a helper in them (`form_class: truncate(x, length: 4)`) is no
            // method of the view module, and the call that wraps it is not walked again. The runtime escapes each
            // value it writes, so a value already escaped is passed unescaped (`attr_option_values`).
            let mut args = vec![escaped_label(text, ctx), rewrite_helpers_in_expr(target, ctx)];
            if let Some(o) = opts {
                args.push(attr_option_values(o, ctx));
            }
            Some(view_helpers_call("button_to_raw", args))
        }),
        // Layout-`<head>` helpers — bare zero-arg ViewHelpers calls.
        CsrfMetaTags => Some(view_helpers_call("csrf_meta_tags", Vec::new())),
        FormAuthenticityToken => Some(view_helpers_call("form_authenticity_token", Vec::new())),
        CspMetaTag => Some(view_helpers_call("csp_meta_tag", Vec::new())),
        // `tag.meta(name:, content:)`: both values are fixed words, so
        // nothing needs escaping.
        TurboRefreshTag { name, content } => Some(str_lit(format!(r#"<meta name="{name}" content="{content}">"#))),
        // `javascript_importmap_tags` consumes per-app importmap data:
        // emit `Importmap.pins` and `Importmap.entry` as args. Both
        // are class methods on the generated `Importmap` module
        // (lower_importmap_to_library_functions). The runtime helper
        // iterates pins to emit modulepreload links + the importmap-
        // script JSON, matching Rails' shape. Other targets (Rust /
        // Python / Crystal / Go) still consume `Importmap::PINS` as
        // a constant; their per-target emit will migrate to the
        // method form when each target retires its lowered_importmap
        // emitter.
        SettledImportmap { method, args } => {
            Some(view_helpers_call(method, args.iter().map(|a| rewrite_helpers_in_expr(a, ctx)).collect()))
        }
        JavascriptImportmapTags { entry: Some(entry) } => {
            let pins = super::send(
                Some(Expr::new(
                    Span::synthetic(),
                    ExprNode::Const { path: vec![Symbol::from("Importmap")] },
                )),
                "pins",
                vec![],
                None,
                true,
            );
            Some(view_helpers_call("javascript_importmap_tags", vec![pins, (*entry).clone()]))
        }
        EngineImportmapTags { entry, module } => {
            let pins = super::send(
                Some(Expr::new(
                    Span::synthetic(),
                    ExprNode::Const { path: vec![Symbol::from("Importmap")] },
                )),
                &crate::lower::importmap_to_library::engine_pins_name(module),
                vec![],
                None,
                true,
            );
            Some(view_helpers_call("javascript_importmap_tags", vec![pins, (*entry).clone()]))
        }
        JavascriptImportmapTags { entry: None } => {
            let pins = super::send(
                Some(Expr::new(
                    Span::synthetic(),
                    ExprNode::Const { path: vec![Symbol::from("Importmap")] },
                )),
                "pins",
                vec![],
                None,
                true,
            );
            let entry = super::send(
                Some(Expr::new(
                    Span::synthetic(),
                    ExprNode::Const { path: vec![Symbol::from("Importmap")] },
                )),
                "entry",
                vec![],
                None,
                true,
            );
            Some(view_helpers_call("javascript_importmap_tags", vec![pins, entry]))
        }
        // `<%= stylesheet_link_tag :app, "data-turbo-track":
        // "reload" %>` — first arg is the stylesheet group. A SYMBOL
        // names a group rather than a file, and Propshaft resolves a
        // group to one `<link>` per stylesheet on the load path
        // (`app/assets/stylesheets/` + `app/assets/builds/`, which is
        // what `ctx.stylesheets` holds); we mirror that expansion so the
        // rendered head matches structurally. A STRING names one file
        // and passes through.
        //
        // Any symbol, not a hard-coded `:app`. The blog fixture writes
        // `:app` and campfire writes `:all` — Propshaft's own spelling
        // for the same thing — and keying on the blog's spelling meant
        // campfire's twenty-six stylesheets collapsed to a single
        // `<link href="/assets/all.css">` that nothing produced: a chat
        // application served entirely unstyled, at 200.
        //
        // Excluded: a symbol that IS one of the app's stylesheet stems.
        // An app with `all.css` writing `stylesheet_link_tag :all` means
        // that one file, and expanding it would be wrong in the
        // direction that is hard to notice (every stylesheet still
        // arrives, just also the others).
        AssetTags { helper, sources, opts } => {
            // A group first is all Propshaft writes, whatever stands behind it.
            if let (&"stylesheet_link_tag", ExprNode::Lit { value: Literal::Sym { value } }) = (helper, &*sources[0].node)
                && let Some(sheets) = group(value.as_str(), ctx)
            {
                return tag_each(helper, &sheets, *opts);
            }
            tag_each(helper, sources, *opts)
        }
        StylesheetLinkTag { name, opts } => {
            if let ExprNode::Lit { value: Literal::Sym { value } } = &*name.node {
                if let Some(sheets) = group(value.as_str(), ctx) {
                    return tag_each("stylesheet_link_tag", &sheets, *opts);
                }
            }
            let name_expr = match &*name.node {
                ExprNode::Lit { value: Literal::Sym { value } } => {
                    lit_str(value.as_str().to_string())
                }
                _ => (*name).clone(),
            };
            let mut args = vec![name_expr];
            if let Some(o) = opts {
                args.push((*o).clone());
            }
            Some(view_helpers_call("stylesheet_link_tag", args))
        }
        // ContentForSetter is statement-level (handled in walk_stmt);
        // returning None here forwards a TODO so any unexpected
        // `<%= content_for :slot, body %>` form surfaces as a no-op
        // append rather than silent-passing through.
        ContentForSetter { .. } => None,
    }
}

/// The stylesheets a Symbol stands for. Propshaft's groups are two, and an app may have an `all.css` beside them.
fn group(name: &str, ctx: &ViewCtx) -> Option<Vec<Expr>> {
    let sheets = match name {
        "all" if !ctx.every_stylesheet.is_empty() => &ctx.every_stylesheet,
        "app" if !ctx.every_stylesheet.is_empty() => &ctx.stylesheets,
        _ if !ctx.every_stylesheet.is_empty() => return None,
        _ if ctx.stylesheets.iter().any(|s| s == name) => return None,
        _ => &ctx.stylesheets,
    };
    (!sheets.is_empty()).then(|| sheets.iter().map(|sheet| lit_str(sheet.clone())).collect())
}

/// One tag for each source, joined as Rails joins them: with a newline, so only the first takes the template's indent.
fn tag_each(helper: &str, sources: &[Expr], opts: Option<&Expr>) -> Option<Expr> {
    sources
        .iter()
        .map(|source| {
            let source = match &*source.node {
                ExprNode::Lit { value: Literal::Sym { value } } => lit_str(value.as_str().to_string()),
                _ => source.clone(),
            };
            view_helpers_call(helper, std::iter::once(source).chain(opts.cloned()).collect())
        })
        .reduce(|tags, tag| {
            let line = send(Some(tags), "+", vec![lit_str("\n".to_string())], None, false);
            send(Some(line), "+", vec![tag], None, false)
        })
}

/// Spell the stream name for `turbo_stream_from <streamables…>`. The
/// SUBSCRIBE half of the wire whose PUBLISH half is the model-side
/// `broadcast_*_to` lowering; both call `lower::broadcasts::stream_name`
/// so the two names cannot drift apart.
///
/// A bare name matching a model singular is that record (`room` →
/// `room_#{room.id}`) — the same name signal `apply_route_param_lowering`
/// and the view lowerer's `ivar_ty` already commit to. A literal is its
/// own text. Anything else declines the whole call rather than
/// subscribing to a name we guessed at; a `channel:` kwarg is dropped
/// with a ledger line, since our cable transport has no per-channel
/// classes to route to.
/// The whole `turbo_stream_from` call: its stream name and the channel
/// class the subscriber will name.
///
/// TWO HALVES OF ONE ATTRIBUTE SET, kept together because the channel
/// decides whether the stream name is even reachable. turbo-rails 2.0.16
/// spells the default as
/// `attributes[:channel]&.to_s || "Turbo::StreamsChannel"`, and an app
/// naming a custom one is routing the subscription AWAY from the stock
/// channel deliberately: campfire prepends a guard onto
/// `Turbo::StreamsChannel` that refuses its `:messages` streams, so
/// `RoomMessagesChannel` is the only door onto them. Dropping the option
/// used to point the client at the door the app had nailed shut.
fn view_stream_from(streamables: &[Expr], ctx: &ViewCtx) -> Option<(Expr, Expr)> {
    let name = view_stream_name(streamables, ctx)?;
    let channel = streamables
        .iter()
        .find_map(channel_option)
        .unwrap_or_else(|| "Turbo::StreamsChannel".to_string());
    Some((name, str_lit(channel)))
}

/// `turbo_stream_from nil` and its like, which Rails refuses. One that is blank only as it runs is not asked.
fn blank_streamables(streamables: &[Expr]) -> Option<Expr> {
    let blank = |e: &Expr| match &*e.node {
        ExprNode::Lit { value: Literal::Nil } | ExprNode::Hash { .. } => true,
        ExprNode::Lit { value: Literal::Str { value } } => value.trim().is_empty(),
        _ => false,
    };
    streamables.iter().all(blank).then(|| {
        let error = Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("ArgumentError")] });
        send(None, "raise", vec![error, lit_str("streamables can't be blank".to_string())], None, true)
    })
}

/// The source element with attributes of the call's own, in the order Rails' merge leaves them: the caller's as written, with
/// `channel` among them, then the name.
fn stream_source(name: Expr, entries: &[(Expr, Expr)], ctx: &ViewCtx) -> Expr {
    let default = || lit_str("Turbo::StreamsChannel".to_string());
    let mut parts = vec![InterpPart::Text { value: "<turbo-cable-stream-source".to_string() }];
    let mut named = false;
    for (k, v) in entries {
        if matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "channel") {
            named = true;
            let hash = Expr::new(v.span, ExprNode::Hash { entries: vec![(k.clone(), v.clone())], kwargs: true });
            let channel = channel_option(&hash).map(lit_str).unwrap_or_else(|| {
                let given = rewrite_helpers_in_expr(v, ctx);
                let read = send(Some(given.clone()), "to_s", Vec::new(), None, false);
                let cond = send(Some(given), "nil?", Vec::new(), None, false);
                Expr::new(v.span, ExprNode::If { cond, then_branch: default(), else_branch: read })
            });
            parts.extend(super::turbo_frames::rendered_attr("channel", channel));
        } else if matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value: name } } if name.as_str() == "signed-stream-name")
            || matches!(&*k.node, ExprNode::Lit { value: Literal::Str { value } } if value == "signed-stream-name")
        {
            // The name's own replaces it.
        } else {
            append_attr_parts(&mut parts, &[(k.clone(), rewrite_helpers_in_expr(v, ctx))]);
        }
    }
    if !named {
        parts.extend(super::turbo_frames::rendered_attr("channel", default()));
    }
    parts.push(InterpPart::Text { value: " signed-stream-name=\"".to_string() });
    parts.push(InterpPart::Expr { expr: view_helpers_call("signed_stream_name", vec![name]) });
    parts.push(InterpPart::Text { value: "\"></turbo-cable-stream-source>".to_string() });
    string_interp(parts)
}

/// `channel:` out of a trailing options hash, as a String.
///
/// Rails accepts a String or a class name (`channel: RoomChannel`) and
/// calls `.to_s` on either, so a constant contributes its own spelling.
/// Anything else — a local, a method call — is a value only the request
/// knows, and there is nothing to fold at lower time, so it declines and
/// the default stands.
fn channel_option(arg: &Expr) -> Option<String> {
    let ExprNode::Hash { entries, .. } = &*arg.node else { return None };
    for (k, v) in entries {
        let key = match &*k.node {
            ExprNode::Lit { value: Literal::Sym { value } } => value.as_str().to_string(),
            ExprNode::Lit { value: Literal::Str { value } } => value.clone(),
            _ => continue,
        };
        if key != "channel" {
            continue;
        }
        return match &*v.node {
            ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
            // `channel: RoomChannel` — a constant path contributes its
            // own spelling, which is what Rails' `.to_s` on the class
            // produces. Joined with `::` so a namespaced channel keeps
            // the name the subscriber will actually send.
            ExprNode::Const { path } => Some(
                path.iter().map(|p| p.as_str()).collect::<Vec<_>>().join("::"),
            ),
            _ => None,
        };
    }
    None
}

fn str_lit(value: String) -> Expr {
    Expr::new(
        crate::span::Span::synthetic(),
        ExprNode::Lit { value: Literal::Str { value } },
    )
}

fn view_stream_name(streamables: &[Expr], ctx: &ViewCtx) -> Option<Expr> {
    use crate::lower::broadcasts::Streamable;
    // Strip trailing options hashes (`channel: ...`) before checking the
    // streamable operands: `turbo_stream_from *parts, channel: Foo` still has
    // a single splatted streamable list.
    let non_hash: Vec<&Expr> = streamables
        .iter()
        .filter(|arg| !matches!(&*arg.node, ExprNode::Hash { .. }))
        .collect();
    if let [only] = non_hash.as_slice() {
        // `turbo_stream_from *expr`: unwrap the splat so `expr` (an Array of
        // streamables) passes as the single `stream` argument to
        // `ActionView::ViewHelpers.turbo_stream_from(stream, channel)` instead
        // of splatting multiple positional args before `channel`.
        if let ExprNode::Splat { value } = &*only.node {
            return Some(value.clone());
        }
        // ONE streamable that is not a bare record name is the app spelling
        // the stream itself — `turbo_stream_from "article_#{@article.id}
        // _comments"` is the blog's, and the name it builds is already the
        // whole convention. Pass it through untouched; only the multi-part
        // form needs a spelling, because only it has parts to join. A sole
        // String-typed value is that too; a Symbol-typed one is not, since
        // the name is its text (`turbo_stream_from Broadcasts::PUBLIC_INDEX`).
        let bare = matches!(&*only.node,
            ExprNode::Lit { value: Literal::Sym { .. } })
            || streamable_record_name(only).is_some_and(|n| ctx.model_singulars.contains(&n))
            || is_model_typed(only, ctx)
            || matches!(only.ty.as_ref(), Some(Ty::Sym));
        if !bare {
            return Some((*only).clone());
        }
    }
    // Mixed splat + other streamables (`turbo_stream_from *parts, :extra`):
    // pack them into a single Array so runtime `stream_name_from` flattens
    // and encodes them with the right `:`-joined stream name.
    if non_hash.iter().any(|arg| matches!(&*arg.node, ExprNode::Splat { .. })) {
        return Some(Expr::new(
            crate::span::Span::synthetic(),
            ExprNode::Array {
                elements: non_hash.into_iter().cloned().collect(),
                style: crate::expr::ArrayStyle::Brackets,
            },
        ));
    }
    let mut parts = Vec::new();
    for arg in streamables {
        match &*arg.node {
            ExprNode::Lit { value: Literal::Sym { value } } => {
                parts.push(Streamable::Literal(value.as_str().to_string()))
            }
            ExprNode::Lit { value: Literal::Str { value } } => {
                parts.push(Streamable::Literal(value.clone()))
            }
            // The trailing options hash (`channel: "RoomMessagesChannel"`),
            // read by the caller — it is an attribute of the whole call,
            // not one more element of the stream name.
            ExprNode::Hash { .. } => {}
            _ => {
                // A record by its name (`room`, `@room`, `Current.user`)
                // or, failing that, by the type the analyzer gave it —
                // a helper method such as `current_user` names no model.
                let named = streamable_record_name(arg).is_some_and(|n| ctx.model_singulars.contains(&n));
                if named || is_model_typed(arg, ctx) {
                    // Spelled here rather than as a `Record`: a nil one
                    // is an empty segment on this side of the wire only.
                    parts.push(Streamable::Text { value: crate::lower::broadcasts::subscribed_gid_param(arg) });
                } else if matches!(arg.ty.as_ref(), Some(Ty::Sym | Ty::Str)) {
                    // Rails' `to_param` of a Symbol or String is its text.
                    parts.push(Streamable::Text { value: arg.clone() });
                } else {
                    // Arbitrary streamable expression (e.g. `row.container, :heartbeat`
                    // where `container` is an association whose model class has a
                    // different name): pack all non-option streamables into an Array so
                    // runtime `Turbo::Streams::StreamName.stream_name_from` resolves
                    // each element (`to_gid_param` for records, `to_s` otherwise).
                    let elems: Vec<Expr> = streamables
                        .iter()
                        .filter(|a| !matches!(&*a.node, ExprNode::Hash { .. }))
                        .map(|a| rewrite_helpers_in_expr(a, ctx))
                        .collect();
                    if elems.is_empty() {
                        return None;
                    }
                    return Some(Expr::new(
                        elems[0].span,
                        ExprNode::Array {
                            elements: elems,
                            style: crate::expr::ArrayStyle::Brackets,
                        },
                    ));
                }
            }
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(crate::lower::broadcasts::stream_name(&parts))
}

/// Whether the analyzer typed `e` as one of the app's models (a nilable
/// one included: a record's GlobalID is what it contributes either way).
pub(super) fn is_model_typed(e: &Expr, ctx: &ViewCtx) -> bool {
    match e.ty.as_ref().map(Ty::peel_nilable) {
        Some(Ty::Class { id, .. }) => ctx.model_lineage.get(id.0.as_str()).is_some_and(|l| !l.is_empty()),
        _ => false,
    }
}

/// Inline-expand `link_to text, url, opts` into a single
/// StringInterp Expr: `<a href="<escaped_href>"<opts>>
/// <html_escape(text)></a>`. Retires the runtime `ViewHelpers.link_to`
/// call (HashMap-shaped opts) — same architectural rationale as the
/// form_with macro-inline (Wedges 1b-i + 1b-ii). The URL position
/// goes through `emit_url_arg` so path-helpers + record refs
/// resolve to `RouteHelpers.<x>_path(...)` calls before lowering
/// into the interp.
fn emit_link_to_inline(
    text: &Expr,
    url: &Expr,
    opts: Option<&Expr>,
    ctx: &ViewCtx,
) -> Option<Expr> {
    let (prefix, suffix) = link_to_wrapper_parts(url, opts, ctx, inert_label(text, ctx))?;
    let mut parts = prefix;
    parts.push(InterpPart::Expr { expr: escaped_label(text, ctx) });
    parts.extend(suffix);
    Some(string_interp(parts))
}

/// Whether a `link_to` / `button_to` label runs no code when evaluated (a
/// literal, a local, an ivar, a constant, or an interpolation of those),
/// so writing it after the url can't change what either does.
fn inert_label(text: &Expr, ctx: &ViewCtx) -> bool {
    match &*text.node {
        ExprNode::Lit { .. } | ExprNode::Var { .. } | ExprNode::Ivar { .. } | ExprNode::Const { .. } | ExprNode::SelfRef => true,
        ExprNode::Send { recv: None, method, args, block: None, parenthesized: false } => {
            args.is_empty() && ctx.binds_local(method.as_str())
        }
        ExprNode::StringInterp { parts } => parts.iter().all(|p| match p {
            InterpPart::Text { .. } => true,
            InterpPart::Expr { expr } => inert_label(expr, ctx),
        }),
        _ => false,
    }
}

/// A `link_to` / `button_to` label, escaped once. Its helpers are lowered
/// as the template's own are, so a `pluralize(…)` or `truncate(…)` label
/// reaches its runtime call on every target; one that lowers to
/// `ActionView::ViewHelpers.html_escape(…)` already is escape-correct and is
/// taken as it is. Only that receiver: an app's own `html_escape` may not
/// escape. Else the same `.to_s` the bare-interpolation path applies: the
/// label can be a nullable column read (`link_to article.title, …`), and
/// `html_escape` is deliberately monomorphic `(String) -> String`.
/// `nil.to_s == ""` is what Rails renders.
fn escaped_label(text: &Expr, ctx: &ViewCtx) -> Expr {
    // An escape the template applied (`h(x)`, `ERB::Util.html_escape(x)`)
    // is html-safe in Rails: escaped here once, before the rewrite folds a
    // literal one to text that no longer looks escaped.
    if let Some(arg) = template_escape_arg(text, ctx) {
        let lowered = rewrite_helpers_in_expr(arg, ctx);
        // `h` hands an html-safe value back as it is: escaping `h(truncate(x))` again wrote `&amp;lt;`.
        if super::walker::safe_buffer_value(&lowered, ctx).is_some() {
            return escaped_label(arg, ctx);
        }
        return view_helpers_call("html_escape", vec![lit_str_coerce(lowered)]);
    }
    // A label Rails holds as an html-safe buffer (an escape the view helpers
    // applied, `truncate(x) + "!"`, `x.html_safe`) is written as it is.
    let lowered = rewrite_helpers_in_expr(text, ctx);
    match super::walker::safe_buffer_value(&lowered, ctx) {
        // The view helpers' escape and a `+` of buffers are Strings already.
        Some(safe) if matches!(&*safe.node, ExprNode::Send { method, .. } if matches!(method.as_str(), "html_escape" | "truncate_safe" | "+")) => safe,
        Some(safe) => lit_str_coerce(safe),
        None => view_helpers_call("html_escape", vec![lit_str_coerce(lowered)]),
    }
}

/// The argument of an escape the template applied (`h(x)`, `ERB::Util.html_escape(x)`, `ERB::Util.h(x)`), read
/// before the rewrite, which folds a literal one to text that no longer looks escaped.
fn template_escape_arg<'a>(e: &'a Expr, ctx: &ViewCtx) -> Option<&'a Expr> {
    match &*e.node {
        ExprNode::Send { recv: None, method, args, block: None, .. }
            if method.as_str() == "h" && args.len() == 1 && !ctx.is_local("h") =>
        {
            Some(&args[0])
        }
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if matches!(method.as_str(), "html_escape" | "h")
                && args.len() == 1
                && matches!(&*r.node, ExprNode::Const { path } if path.iter().map(|p| p.as_str()).eq(["ERB", "Util"])) =>
        {
            Some(&args[0])
        }
        _ => None,
    }
}

/// The options of the runtime `button_to_raw`, lowered as the template's own expressions are. The runtime escapes
/// every value it writes (the form's class, the button's attributes, a `data:` value), so a whole value Rails holds
/// html-safe, an escape the template applied or a helper the rewrite lowers to the view helpers' escape
/// (`truncate(…)`), goes in unescaped: the runtime's escape is then the only one, as Rails writes an html-safe value
/// as it is. A safe value joined with other text is left as it is.
fn attr_option_values(opts: &Expr, ctx: &ViewCtx) -> Expr {
    let ExprNode::Hash { entries, kwargs } = &*opts.node else {
        return rewrite_helpers_in_expr(opts, ctx);
    };
    let entries = entries
        .iter()
        .map(|(k, v)| {
            let value = if matches!(&*v.node, ExprNode::Hash { .. }) {
                attr_option_values(v, ctx)
            } else if let Some(arg) = template_escape_arg(v, ctx) {
                lit_str_coerce(rewrite_helpers_in_expr(arg, ctx))
            } else {
                let lowered = rewrite_helpers_in_expr(v, ctx);
                match &*lowered.node {
                    ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                        if method.as_str() == "html_escape"
                            && args.len() == 1
                            && matches!(&*r.node, ExprNode::Const { path } if path.iter().map(|p| p.as_str()).eq(["ActionView", "ViewHelpers"])) =>
                    {
                        args[0].clone()
                    }
                    // The runtime escapes the attribute, so the cut text goes in unescaped too.
                    ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                        if method.as_str() == "truncate_safe"
                            && matches!(&*r.node, ExprNode::Const { path } if path.iter().map(|p| p.as_str()).eq(["ActionView", "ViewHelpers"])) =>
                    {
                        view_helpers_call("truncate", args.clone())
                    }
                    _ => lowered,
                }
            };
            (rewrite_helpers_in_expr(k, ctx), value)
        })
        .collect();
    Expr { node: Box::new(ExprNode::Hash { entries, kwargs: *kwargs }), ..opts.clone() }
}

/// The anchor both spellings share, split where the link's CONTENT
/// goes. Same division of labour as [`button_to_wrapper_parts`].
fn link_to_wrapper_parts(
    url: &Expr,
    opts: Option<&Expr>,
    ctx: &ViewCtx,
    string_ok: bool,
) -> Option<(Vec<InterpPart>, Vec<InterpPart>)> {
    let url_expr = emit_url_arg(url, ctx, string_ok)?;
    let entries = hash_entries(opts)
        .into_iter()
        .map(|(k, v)| {
            if matches!(&*k.node, ExprNode::KeywordSplat { .. }) {
                (k, rewrite_helpers_in_expr(&v, ctx))
            } else {
                (k, v)
            }
        })
        .collect();
    Some(link_to_wrapper_markup(url_expr, entries))
}

/// The `<a …>` … `</a>` markup, with the URL already resolved —
/// everything in [`link_to_wrapper_parts`] that does not need a view
/// context.
///
/// Split for the same reason its `button_to` sibling is: `link_to url,
/// opts do … end` is written in HELPER MODULES too, where there is no
/// template to walk, and `lower::tag_builder` expands those. One owner
/// for the markup, so the two spellings cannot drift.
pub(crate) fn link_to_wrapper_markup(
    url_expr: Expr,
    opts_entries: Vec<(Expr, Expr)>,
) -> (Vec<InterpPart>, Vec<InterpPart>) {
    // Rails' attribute order: the html options first, `href` LAST
    // (`link_to` adds it with `html_options["href"] ||= url` once the
    // options are in hand). The runtime `ViewHelpers.link_to` renders
    // the same order, so the two spellings agree byte for byte.
    let mut parts: Vec<InterpPart> = Vec::new();
    parts.push(InterpPart::Text {
        value: "<a".to_string(),
    });
    append_attr_parts(&mut parts, &opts_entries);
    parts.push(InterpPart::Text {
        value: " href=\"".to_string(),
    });
    parts.push(InterpPart::Expr {
        expr: view_helpers_call("html_escape", vec![url_expr]),
    });
    parts.push(InterpPart::Text {
        value: "\">".to_string(),
    });
    let suffix = vec![InterpPart::Text { value: "</a>".to_string() }];
    (parts, suffix)
}

/// Inline-expand `button_to text, url, opts` into the wrapping
/// `<form class="<form_class>" method="post" action="...">...</form>`
/// (`action` first when both the class and the url run code: see
/// [`button_to_wrapper_markup`])
/// + method override hidden input + `<button>` + CSRF token hidden
/// input shape Rails' runtime button_to produces. `method:` and
/// `form_class:` are peeled off `opts` at lower time; the rest
/// flow as `<button>` element attributes. CSRF + _method override
/// go through the same runtime primitives form_with uses.
fn emit_button_to_inline(
    text: &Expr,
    url: &Expr,
    opts: Option<&Expr>,
    ctx: &ViewCtx,
) -> Option<Expr> {
    let (_prelude, prefix, suffix) = button_to_wrapper_parts(url, opts, ctx, inert_label(text, ctx), false)?;
    let mut parts = prefix;
    parts.push(InterpPart::Expr { expr: escaped_label(text, ctx) });
    parts.extend(suffix);
    Some(string_interp(parts))
}

/// The BLOCK spelling of a helper whose positional form inline-expands
/// — `<%= button_to url, class: "…" do %> …markup… <% end %>`
/// (campfire's join-code regenerate button) and the same for `link_to`
/// (five campfire templates, `messages/_actions` among them).
///
/// Emits STATEMENTS rather than one expression, the shape
/// `emit_tag_builder_inline` uses: the opening markup appends, the block
/// body walks into the SAME accumulator, then the closing appends. That
/// is not a stylistic choice — the block body is template markup
/// (`image_tag`, a literal `<span>`), and Rails treats what the block
/// yields as the element's HTML content. Routing it through the
/// positional form's `html_escape` would render the markup as visible
/// text.
///
/// `None` when the name is not one of those, or when the URL position
/// is a shape `emit_url_arg` declines — the caller then leaves the site
/// to the generic block arm, exactly as before.
pub(super) fn emit_inline_helper_block(
    method: &str,
    args: &[Expr],
    body: &Expr,
    block_params: &[Symbol],
    ctx: &ViewCtx,
) -> Option<Vec<Expr>> {
    // Both helpers put the URL first and an optional attributes hash
    // second; the block replaces the positional form's leading label.
    let url = args.first()?;
    let opts = args.get(1);
    let (prelude, prefix, suffix) = match method {
        // The url and options (including `params:`) are evaluated before the
        // block's content, matching Ruby call argument order.
        "button_to" => button_to_wrapper_parts(url, opts, ctx, true, true)?,
        "link_to" => {
            let (p, s) = link_to_wrapper_parts(url, opts, ctx, true)?;
            (Vec::new(), p, s)
        }
        _ => return None,
    };
    let mut out = prelude;
    out.push(super::accumulator_append_call(string_interp(prefix), ctx));
    let inner_ctx = ctx.with_locals(block_params.iter().map(|p| p.as_str().to_string()));
    out.extend(super::walker::walk_body(body, &inner_ctx));
    out.push(super::accumulator_append_call(string_interp(suffix), ctx));
    Some(out)
}

/// The wrapper both spellings share, split where the button's CONTENT
/// goes: everything up to the open `<button …>` and everything from
/// `</button>` on. One owner for the markup, so the two forms cannot
/// drift.
fn button_to_wrapper_parts(
    url: &Expr,
    opts: Option<&Expr>,
    ctx: &ViewCtx,
    string_ok: bool,
    bind_params_before_block: bool,
) -> Option<(Vec<Expr>, Vec<InterpPart>, Vec<InterpPart>)> {
    let url_expr = match emit_url_arg(url, ctx, string_ok) {
        Some(u) => u,
        None if string_ok
            && ctx.form_with_entry
            && opts.is_none_or(|o| matches!(&*o.node, ExprNode::Hash { .. })) =>
        {
            view_helpers_call("url_for", vec![rewrite_helpers_in_expr(url, ctx)])
        }
        None => return None,
    };
    let mut entries = hash_entries(opts);
    // Rails' `method_for_options`: a saved record is updated.
    let given = |k: &Expr| matches!(&*k.node, ExprNode::KeywordSplat { .. }) || matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "method");
    if super::form_with::is_known_model_record(url, ctx)
        && opts.is_none_or(|o| matches!(&*o.node, ExprNode::Hash { .. }))
        && !entries.iter().any(|(k, _)| given(k))
    {
        let persisted = Expr::new(url.span, ExprNode::Send { recv: Some(url.clone()), method: Symbol::from("persisted?"), args: vec![], block: None, parenthesized: false });
        let verb = |name: &str| lit_sym(Symbol::from(name));
        let method = Expr::new(url.span, ExprNode::If { cond: persisted, then_branch: verb("patch"), else_branch: verb("post") });
        entries.push((verb("method"), method));
    }
    Some(button_to_wrapper_markup(url_expr, entries, bind_params_before_block))
}

/// The markup itself, with the URL already resolved — everything in
/// [`button_to_wrapper_parts`] that does not need a view context.
///
/// Split out because the same `button_to url, opts do … end` is
/// written in HELPER MODULES too, where there is no `ViewCtx` and no
/// template to walk; `lower::tag_builder` expands those beside its
/// `button_tag` sibling and calls in here for the bytes. One owner for
/// the markup, so a `<form>` shape measured against Rails once cannot
/// drift between the two spellings.
pub(crate) fn button_to_wrapper_markup(
    mut url_expr: Expr,
    mut opts_entries: Vec<(Expr, Expr)>,
    bind_params_before_block: bool,
) -> (Vec<Expr>, Vec<InterpPart>, Vec<InterpPart>) {
    fn is_lit_only(e: &Expr) -> bool {
        match &*e.node {
            ExprNode::Lit { .. } => true,
            ExprNode::Hash { entries, .. } => {
                entries.iter().all(|(k, v)| is_lit_only(k) && is_lit_only(v))
            }
            ExprNode::Array { elements, .. } => elements.iter().all(is_lit_only),
            _ => false,
        }
    }
    fn is_lit_or_var(e: &Expr) -> bool {
        match &*e.node {
            ExprNode::Lit { .. } | ExprNode::Var { .. } => true,
            ExprNode::Hash { entries, .. } => {
                entries.iter().all(|(k, v)| is_lit_or_var(k) && is_lit_or_var(v))
            }
            ExprNode::Array { elements, .. } => elements.iter().all(is_lit_or_var),
            _ => false,
        }
    }
    fn is_sym_key(k: &Expr, want: &str) -> bool {
        matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == want)
    }
    fn bind_in_order(
        e: Expr,
        prelude: &mut Vec<Expr>,
        counter: &mut usize,
        recurse_hash: bool,
        preserve_array: bool,
    ) -> Expr {
        if preserve_array && let ExprNode::Array { elements, style } = &*e.node {
            let new_elements = elements
                .iter()
                .map(|el| match &*el.node {
                    ExprNode::Splat { value } => Expr::new(
                        el.span,
                        ExprNode::Splat {
                            value: bind_in_order(value.clone(), prelude, counter, false, false),
                        },
                    ),
                    _ => bind_in_order(el.clone(), prelude, counter, true, true),
                })
                .collect();
            return Expr::new(e.span, ExprNode::Array { elements: new_elements, style: *style });
        }
        if recurse_hash && let ExprNode::Hash { entries, kwargs } = &*e.node {
            let new_entries = entries
                .iter()
                .map(|(k, v)| {
                    let is_class = is_sym_key(k, "class");
                    (
                        bind_in_order(k.clone(), prelude, counter, false, false),
                        bind_in_order(v.clone(), prelude, counter, true, is_class),
                    )
                })
                .collect();
            return Expr::new(e.span, ExprNode::Hash { entries: new_entries, kwargs: *kwargs });
        }
        if matches!(&*e.node, ExprNode::Lit { .. }) {
            return e;
        }
        let idx = *counter;
        *counter += 1;
        let tmp = Symbol::from(format!("__rh_bt_opt_{}_{idx}", e.span.start));
        prelude.push(Expr::new(
            Span::synthetic(),
            ExprNode::Assign {
                target: LValue::Var { id: VarId(0), name: tmp.clone() },
                value: e,
            },
        ));
        Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: tmp })
    }

    let mut prelude = Vec::new();
    let has_non_lit_params = opts_entries
        .iter()
        .any(|(k, v)| is_sym_key(k, "params") && !is_lit_only(v));
    let non_lit_count = usize::from(!is_lit_only(&url_expr))
        + opts_entries.iter().filter(|(_, v)| !is_lit_only(v)).count();
    let has_impure_arg = !is_lit_or_var(&url_expr)
        || opts_entries.iter().any(|(_, v)| !is_lit_or_var(v));
    if bind_params_before_block && (has_non_lit_params || (has_impure_arg && non_lit_count > 1)) {
        let mut counter = 0usize;
        url_expr = bind_in_order(url_expr, &mut prelude, &mut counter, false, false);
        for (k, v) in &mut opts_entries {
            let is_params = is_sym_key(k, "params");
            let is_class = is_sym_key(k, "class");
            let orig = std::mem::replace(
                v,
                Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }),
            );
            *v = bind_in_order(orig, &mut prelude, &mut counter, !is_params, is_class);
        }
    }

    let method_expr = take_opt(&mut opts_entries, "method").unwrap_or_else(default_method_sym);
    // `form:` — the `<form>`'s own attributes (`form: { data: { turbo:
    // false } }`); a `class:` among them is the form's class, and then
    // Rails leaves `form_class:` in the button's options. A computed
    // Hash renders through `render_attrs`.
    let form_opts = take_opt(&mut opts_entries, "form");
    let mut form_entries: Vec<(Expr, Expr)> = Vec::new();
    let mut form_computed: Option<Expr> = None;
    match form_opts {
        Some(f) => match &*f.node {
            ExprNode::Hash { entries, .. } => form_entries = entries.clone(),
            _ => form_computed = Some(f),
        },
        None => {}
    }
    let form_class_expr = match take_opt(&mut form_entries, "class") {
        Some(class) => class,
        None => take_opt(&mut opts_entries, "form_class").unwrap_or_else(default_form_class),
    };
    // `params:` — hidden inputs after the button and the token
    // (`ViewHelpers.button_to_params`, Rails' `to_form_params`).
    let params_expr = take_opt(&mut opts_entries, "params");
    // Remaining entries become `<button>` attributes.
    let button_opts = opts_entries;

    // Rails' GET form carries neither a method override nor the token (`button_to_html` reads a computed one).
    let get = super::form_with::is_get(&method_expr);
    let token_input = super::form_with::csrf_token_input_for(&url_expr, &method_expr);
    let form_method = if get { "get" } else { "post" };
    let literal = |e: &Expr| matches!(&*e.node, ExprNode::Lit { .. });
    let class_first = literal(&form_class_expr) || literal(&url_expr);
    let class_part = InterpPart::Expr { expr: view_helpers_call("html_escape", vec![form_class_expr]) };
    let url_part = InterpPart::Expr { expr: view_helpers_call("html_escape", vec![url_expr]) };
    let mut parts: Vec<InterpPart> = Vec::new();
    if class_first {
        // <form class="<form_class>" method="post" action="<href>">, the order of Rails' `form_options`. Only where
        // a literal class (the default `button_to` among them) or a literal url makes the order unobservable: the
        // markup evaluates what it writes in that order, and Ruby evaluates the url, an argument, before the options.
        parts.push(InterpPart::Text { value: "<form class=\"".to_string() });
        parts.push(class_part);
        parts.push(InterpPart::Text { value: format!("\" method=\"{form_method}\" action=\"") });
        parts.push(url_part);
    } else {
        // A computed `form_class:` with a computed url stays after the url it follows in the call: `action` first.
        parts.push(InterpPart::Text { value: "<form action=\"".to_string() });
        parts.push(url_part);
        parts.push(InterpPart::Text { value: format!("\" method=\"{form_method}\" class=\"") });
        parts.push(class_part);
    }
    parts.push(InterpPart::Text {
        value: "\"".to_string(),
    });
    append_attr_parts(&mut parts, &form_entries);
    if let Some(computed) = form_computed {
        parts.push(InterpPart::Expr { expr: view_helpers_call("render_attrs", vec![computed]) });
    }
    parts.push(InterpPart::Text {
        value: ">".to_string(),
    });
    // _method hidden input (empty string when method is :get/:post).
    parts.push(InterpPart::Expr {
        expr: view_helpers_call("method_override_input", vec![method_expr]),
    });
    // <button type="submit" <button_opts>>
    parts.push(InterpPart::Text {
        value: "<button type=\"submit\"".to_string(),
    });
    append_attr_parts(&mut parts, &button_opts);
    parts.push(InterpPart::Text {
        value: ">".to_string(),
    });
    let mut suffix = vec![InterpPart::Text { value: "</button>".to_string() }];
    if !get {
        // CSRF authenticity_token hidden input.
        suffix.push(InterpPart::Expr { expr: token_input });
    }
    // Hidden `<input>` fields from `button_to ..., params: { ... }`, matching
    // Rails' `UrlHelper#to_form_params`.
    if let Some(params_expr) = params_expr {
        suffix.push(InterpPart::Expr {
            expr: view_helpers_call("button_to_params", vec![params_expr]),
        });
    }
    suffix.push(InterpPart::Text { value: "</form>".to_string() });
    (prelude, parts, suffix)
}

/// Extract the entries Vec from a `Hash` literal opts arg, or empty
/// when no opts were passed. Real-fixture call sites always pass
/// literal Hash kwargs; a non-Hash opts arg falls through as empty
/// (the helper renders with no extra attrs).
fn hash_entries(opts: Option<&Expr>) -> Vec<(Expr, Expr)> {
    let Some(o) = opts else {
        return Vec::new();
    };
    match &*o.node {
        ExprNode::Hash { entries, .. } => entries.clone(),
        ExprNode::KeywordSplat { value } => vec![(o.clone(), value.clone())],
        _ if (o.decisions & crate::expr::ERASED_KEYWORD_SPLAT) != 0 => {
            vec![(
                Expr::new(o.span, ExprNode::KeywordSplat { value: o.clone() }),
                o.clone(),
            )]
        }
        _ => Vec::new(),
    }
}

/// `RouteHelpers.<model>_path(record.<param>)` for a record whose TYPE
/// (not name) says which model it is — when that model has a one-member
/// route. Projected here rather than left to the ruby emit's route-param
/// pass: a view's analyzer types do not survive to that pass, and a
/// whole record interpolated into the path renders `#<User…>`. The
/// projection is Rails' `to_param`: the model's own override when it
/// has one (lobsters' User → username), else the id.
fn typed_record_path(ctx: &ViewCtx, model: &str, record: &Expr) -> Option<Expr> {
    let singular = snake_case(model);
    let helper = format!("{singular}_path");
    if ctx.route_helper_arity.get(helper.as_str()).is_none_or(|n| *n != 1) {
        return None;
    }
    let param = if ctx.slug_models.contains(&singular) { "to_param" } else { "id" };
    let member = send(Some(record.clone()), param, Vec::new(), None, false);
    Some(super::member_path_call(ctx, &helper, member))
}

pub(super) fn record_url(record: &Expr, ctx: &ViewCtx) -> Option<Expr> {
    if let ExprNode::Send { recv: Some(class), method, .. } = &*record.node
        && method.as_str() == "new"
        && let ExprNode::Const { path } = &*class.node
    {
        // One with no row has no page of its own: its collection's.
        let name = path.iter().map(|s| snake_case(s.as_str())).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("_");
        let helper = format!("{}_path", crate::naming::pluralize_snake(&name));
        return (ctx.route_helper_arity.get(helper.as_str()) == Some(&0)).then(|| route_helpers_call(&helper, Vec::new()));
    }
    let by_type = match record.ty.as_ref().map(Ty::peel_nilable) {
        Some(Ty::Class { id, .. }) => typed_record_path(ctx, id.0.as_str(), record),
        _ => None,
    };
    let member = by_type.or_else(|| emit_url_arg(record, ctx, true))?;
    let Some(Ty::Class { id, .. }) = record.ty.as_ref().map(Ty::peel_nilable) else { return Some(member) };
    let collection = format!("{}_path", crate::naming::pluralize_snake(&snake_case(id.0.as_str()).replace("::", "_")));
    // Not one a call answers, which would be made again to be asked.
    if ctx.route_helper_arity.get(collection.as_str()) != Some(&0) || bare_record_name(record).is_none() {
        return Some(member);
    }
    let mut saved = send(Some(record.clone()), "persisted?", Vec::new(), None, false);
    saved.ty = Some(Ty::Bool);
    let either = ExprNode::If { cond: saved, then_branch: member, else_branch: route_helpers_call(&collection, Vec::new()) };
    Some(Expr { ty: Some(Ty::Str), ..Expr::new(record.span, either) })
}

/// Translate the URL-position argument (`link_to text, URL, opts`)
/// into spinel shape: literal strings pass through, path-helper calls
/// rewrite to `RouteHelpers.<name>(...)`, bare local records rewrite
/// to `RouteHelpers.<singular>_path(name.id)`. Nested arrays defer
/// to a later slice (form_with's nested-resource fixture forces them).
fn emit_url_arg(url: &Expr, ctx: &ViewCtx, string_ok: bool) -> Option<Expr> {
    // A CONDITIONAL url (`@root_path ? "/page/#{n}" : {controller: …}`
    // — every lobsters index's pagination link) is two urls, not one.
    // Resolve each branch on its own; the classifier below sees only the
    // whole `If` and gives up on it, which is how the options-hash
    // branch reached the tag renderer as attributes.
    if let ExprNode::If { cond, then_branch, else_branch } = &*url.node {
        let then_url = emit_url_arg(then_branch, ctx, string_ok)?;
        let else_url = emit_url_arg(else_branch, ctx, string_ok)?;
        return Some(Expr::new(
            url.span,
            ExprNode::If {
                cond: cond.clone(),
                then_branch: then_url,
                else_branch: else_url,
            },
        ));
    }
    // An INTERPOLATED literal path (`"/page/#{@page - 1}"`) is already
    // the url — there is nothing to resolve. The classifier only knows
    // the plain-`Lit::Str` case, so this shape fell all the way through
    // to the runtime `link_to`, taking its ternary sibling with it.
    if matches!(&*url.node, ExprNode::StringInterp { .. }) {
        return Some(rewrite_helpers_in_expr(url, ctx));
    }
    // An Active Storage Blob, Attachment or Attached links where Rails'
    // `resolve("ActiveStorage::Blob")` / `resolve("ActiveStorage::Attachment")`
    // route it: `rails_blob_path`, the blob's redirect route. Keyed off
    // the type, ahead of the name convention below, which read a `blob`
    // local as `blob_path(blob.id)`. A nilable one (`Attached#blob` is
    // `Blob?`) too: the runtime answers "" for nil rather than raising.
    if let Some(crate::ty::Ty::Class { id, .. }) = url.ty.as_ref().map(crate::ty::Ty::peel_nilable)
        && matches!(id.0.as_str(), "ActiveStorage::Blob" | "ActiveStorage::Attachment" | "ActiveStorage::Attached" | "ActiveStorage::OneAttachment")
    {
        return Some(route_helpers_call("rails_blob_path", vec![rewrite_helpers_in_expr(url, ctx)]));
    }
    // The `active_storage/blobs/_blob` override's own record local, which
    // stays untyped (`record_arg_ty`): a Blob from the app's own render,
    // or Action Text's Attachment, which answers `blob` as Rails' delegates
    // to it. Either links to the blob's redirect route.
    let is_record_local = match &*url.node {
        ExprNode::Var { name, .. } => name.as_str() == ctx.arg_name,
        ExprNode::Send { recv: None, method, args, .. } => args.is_empty() && method.as_str() == ctx.arg_name,
        _ => false,
    };
    if ctx.resource_dir == "active_storage/blobs" && !ctx.arg_name.is_empty() && is_record_local {
        return Some(route_helpers_call("rails_blob_path", vec![rewrite_helpers_in_expr(url, ctx)]));
    }
    // A read `case_class_narrow` pinned to a model (`ma.item` inside
    // `when ModMail`) links through that model's route.
    if let ExprNode::Cast { target_ty: crate::ty::Ty::Class { id, .. }, .. } = &*url.node {
        if let Some(call) = typed_record_path(ctx, id.0.as_str(), url) {
            return Some(call);
        }
    }
    // `{controller: …, action: …, page: …}` — Rails' url-options hash.
    // Resolves through the generated route-table lookup (see
    // `lower_url_option_helpers`).
    if let Some(resolved) = emit_url_options_hash(url, ctx) {
        return Some(resolved);
    }
    // A Hash known only at run time resolves there, against this request
    // (`routes_to_library::lower_dynamic_url_helper`).
    if super::dynamic_url_hash(url) {
        let local = |name: &str| var_ref(Symbol::from(name));
        let recall = if ctx.locals.iter().any(|l| l == "path_parameters") {
            local("path_parameters")
        } else {
            Expr::new(Span::synthetic(), ExprNode::Hash { entries: vec![], kwargs: false })
        };
        return Some(route_helpers_call(
            "path_for_params",
            vec![local("controller_name"), local("action_name"), rewrite_helpers_in_expr(url, ctx), recall],
        ));
    }
    // Association-reader record URL (`link_to text,
    // showing_user.invited_by_user`) — Rails resolves the record
    // polymorphically through its named route. The reader's target
    // model comes from `reference_targets`; the record rides WHOLE
    // into the route helper (not `.id`) so a custom `to_param`
    // (lobsters' User#to_param = username) shapes the segment exactly
    // as Rails does. Without this arm the call fell back to the
    // runtime `link_to`, which interpolated the record as
    // `#<User:0x…>` into href.
    if let ExprNode::Send { recv: Some(_), method, args, block: None, .. } = &*url.node {
        if args.is_empty() {
            // A POLYMORPHIC reader's declared target is the association
            // name (`item`), which names no route; the analyzer's type
            // for the read — narrowed by a `case ma.item when ModMail`
            // arm — names the one that does (lobsters' mod activity log).
            if let Some(crate::ty::Ty::Class { id, .. }) =
                url.ty.as_ref().map(crate::ty::Ty::peel_nilable)
            {
                if let Some(call) = typed_record_path(ctx, id.0.as_str(), url) {
                    return Some(call);
                }
            }
            if !matches!(url.ty, Some(crate::ty::Ty::Str))
                && let Some(target) = ctx.reference_targets.get(method.as_str())
            {
                let helper = format!("{target}_path");
                if ctx.route_helper_arity.is_empty()
                    || ctx.route_helper_arity.get(helper.as_str()).copied().is_some_and(|a| a <= 1)
                {
                    return Some(super::member_path_call(
                        ctx,
                        &helper,
                        url.clone(),
                    ));
                }
            }
        }
    }
    // An app helper of the name is what the bare call reaches first:
    // Rails mixes the app's helpers in above the url helpers, so
    // `link_to name, device_path(id)` links to what the helper answers.
    // A bare read of a template local of that name is the local.
    if let ExprNode::Send { recv: None, method, block: None, .. } = &*url.node
        && ctx.app_helper_names.contains(method.as_str())
        && !ctx.reads_local(url)
    {
        return Some(rewrite_helpers_in_expr(url, ctx));
    }
    // Bare `<x>_url` absolute helpers (`button_to "Verify",
    // twofa_verify_url`) — RouteHelpers has no `_url` functions;
    // ground to the shared absolute interp. A bare read of a template
    // local of that name is the local.
    if let ExprNode::Send { recv: None, method, args, block: None, .. } = &*url.node
        && !ctx.reads_local(url)
    {
        if let Some(stem) = method.as_str().strip_suffix("_url") {
            let path_helper = format!("{stem}_path");
            if ctx.route_helper_names.is_empty() || ctx.route_helper_names.contains(&path_helper) {
                return Some(super::absolute_url_interp(stem, args.clone()));
            }
        }
    }
    // A url the template computes as a String (`"/x" + "y"`, a String
    // local, `"/X".downcase`, `articles_path + "?p=1"`) is the url, as an
    // interpolated one is: Rails' `url_for` returns a String unchanged.
    // Without this it fell through to a `link_to` no compiled runtime
    // defines (#1865). A record local's name convention doesn't apply to
    // a String either. Only where the label before it is inert
    // (`string_ok`): the markup writes the href first, and Rails
    // evaluates the label first, so a label and a url that both run code
    // keep the runtime helper, which evaluates them in order.
    let string_url = || (string_ok && matches!(url.ty, Some(crate::ty::Ty::Str))).then(|| rewrite_helpers_in_expr(url, ctx));
    let is_local = |n: &str| ctx.is_local(n);
    let Some(kind) = classify_view_url_arg(url, &is_local) else {
        return string_url();
    };
    if matches!(kind, ViewUrlArg::RecordRef { .. })
        && let Some(url) = string_url()
    {
        return Some(url);
    }
    match kind {
        ViewUrlArg::Literal { value } => Some(lit_str(value.to_string())),
        // The local already holds the url — read it.
        ViewUrlArg::LocalUrl { name } => Some(var_ref(Symbol::from(name))),
        ViewUrlArg::PathHelper { name, args } => {
            if !ctx.route_helper_names.is_empty() && !ctx.route_helper_names.contains(name) {
                return Some(rewrite_helpers_in_expr(url, ctx));
            }
            Some(emit_route_helper_path_call(name, args, ctx))
        }
        ViewUrlArg::RecordRef { name } => {
            let singular = singularize(name);
            let helper = format!("{singular}_path");
            // The NAME is the convention; when it names no route
            // (lobsters' `link_to recipient.username, recipient` over
            // `mod_mail.recipients`), the analyzer's type for the local
            // names the one Rails' polymorphic_path would pick. The
            // record rides whole, like the association-reader arm above.
            if !ctx.route_helper_arity.contains_key(helper.as_str()) {
                if let Some(crate::ty::Ty::Class { id, .. }) =
                    url.ty.as_ref().map(crate::ty::Ty::peel_nilable)
                {
                    if let Some(call) = typed_record_path(ctx, id.0.as_str(), url) {
                        return Some(call);
                    }
                }
                // When the route table is populated and neither a route helper
                // nor a model matches this local name (e.g. `each do |_, label, path|
                // link_to label, path`), the local holds a URL string directly.
                // Gate on `string_ok` so a label with side effects evaluates before
                // the URL local through the runtime helper.
                if !ctx.route_helper_arity.is_empty() && !ctx.model_singulars.contains(&singular) {
                    return string_ok.then(|| var_ref(Symbol::from(name)));
                }
            }
            let param = if ctx.slug_models.contains(&singular) { "to_param" } else { "id" };
            let id_expr = send(
                Some(var_ref(Symbol::from(name))),
                param,
                Vec::new(),
                None,
                false,
            );
            Some(super::member_path_call(
                ctx,
                &helper,
                id_expr,
            ))
        }
        // `[comment.article, comment]` — nested-resource array. Each
        // element resolves to a (singular_name, id_expr) pair via
        // `classify_nested_url_element`; the path-helper name is the
        // underscore-joined singulars + `_path`, and the args are
        // each element's id expression. So `[comment.article,
        // comment]` → `RouteHelpers.article_comment_path
        // (comment.article_id, comment.id)`. Returns None if any
        // element doesn't classify (literals, complex chains).
        ViewUrlArg::NestedArray { elements } => {
            let is_local = |n: &str| ctx.is_local(n);
            let mut singulars: Vec<String> = Vec::new();
            let mut path_args: Vec<Expr> = Vec::new();
            for el in elements {
                let kind = classify_nested_url_element(el, &is_local)?;
                let (singular, id_expr) = nested_element_parts(&kind, el, ctx);
                singulars.push(singular);
                path_args.push(id_expr);
            }
            let path_name = format!("{}_path", singulars.join("_"));
            Some(route_helpers_call(&path_name, path_args))
        }
    }
}

/// `{controller: controller_name, action: action_name, page: @page + 1}`
/// → `RouteHelpers.path_for_controller_action_page(controller_name,
/// action_name, (@page + 1).to_s)`. The resolver is generated from the
/// app's own route table (`lower_url_option_helpers`), keyed on the same
/// extra-key set, so the two sides agree by construction.
///
/// Every value goes through `.to_s`: the resolver's params are String
/// (a path segment is text) while `page:` arrives as an Integer
/// expression. Returns None for any hash that isn't this form, so an
/// ordinary opts hash in url position still falls through.
fn emit_url_options_hash(url: &Expr, ctx: &ViewCtx) -> Option<Expr> {
    // `{controller:, action:, page:}.merge(extra)` — current lobsters
    // carries its last-read marker across pages this way
    // (`.merge(@next_page_params || {})`). The literal keys resolve
    // exactly as below; the merged keys are known only at run time,
    // and none of them is a segment of any route this shape reaches
    // (those take `page` alone), so Rails renders them as the query
    // string — `RouteHelpers.query_suffix`, the same helper a
    // `**splat` into a route helper goes through.
    if let ExprNode::Send { recv: Some(base), method, args, block: None, .. } = &*url.node {
        if method.as_str() == "merge" && args.len() == 1 {
            // The merged keys could name the action, so a base without
            // one is not the index here.
            if !crate::lower::routes_to_library::url_hash_names_action(base) {
                return None;
            }
            let path = emit_url_options_hash(base, ctx)?;
            let extra = rewrite_helpers_in_expr(&args[0], ctx);
            return Some(send(
                Some(path),
                "+",
                vec![route_helpers_call("query_suffix", vec![extra])],
                None,
                false,
            ));
        }
    }
    let ExprNode::Hash { entries, .. } = &*url.node else {
        return None;
    };
    let mut by_key: Vec<(String, Expr)> = Vec::new();
    for (k, v) in entries {
        let ExprNode::Lit { value: Literal::Sym { value } } = &*k.node else {
            return None;
        };
        by_key.push((value.as_str().to_string(), v.clone()));
    }
    let take = |name: &str| -> Option<Expr> {
        by_key.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
    };
    let controller = take("controller")?;
    // Rails' route set normalizes a Hash that names a controller:
    // `action ||= "index"`, so no action, or a nil one, is the index.
    let index = || Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Str { value: "index".to_string() } });
    let action = match take("action") {
        None => index(),
        Some(a) if matches!(&*a.node, ExprNode::Lit { value: Literal::Nil }) => index(),
        Some(a) => a,
    };
    let mut extras: Vec<(String, Expr)> = by_key
        .iter()
        .filter(|(k, _)| k != "controller" && k != "action")
        .cloned()
        .collect();
    extras.sort_by(|a, b| a.0.cmp(&b.0));
    let extra_names: Vec<String> = extras.iter().map(|(k, _)| k.clone()).collect();
    let to_s = |e: Expr| send(Some(e), "to_s", Vec::new(), None, false);
    let mut args = vec![to_s(controller), to_s(action)];
    args.extend(extras.into_iter().map(|(_, v)| to_s(v)));
    let mut args: Vec<Expr> = args
        .into_iter()
        .map(|a| rewrite_helpers_in_expr(&a, ctx))
        .collect();
    // The request's path parameters, for the segments the hash leaves
    // out (Rails' recall). An action view takes them as a param
    // (`extra_params`); anywhere else they are not in scope, and an
    // empty Hash recalls nothing.
    args.push(if ctx.locals.iter().any(|l| l == "path_parameters") {
        var_ref(Symbol::from("path_parameters"))
    } else {
        Expr::new(Span::synthetic(), ExprNode::Hash { entries: Vec::new(), kwargs: false })
    });
    Some(route_helpers_call(
        &crate::lower::url_options_helper_name(&extra_names),
        args,
    ))
}

/// Each element of a nested URL array resolves to `(singular, id_expr)`.
/// `DirectLocal { name: "comment" }` → `("comment", comment.id)`.
/// `Association { owner: "comment", assoc: "article" }` →
/// `("article", comment.article_id)` — the FK column on the owner is
/// the load-bearing source so we don't have to dereference the
/// belongs_to read just to get the id. A model that writes its own
/// `to_param` fills its segment with that, which only the record answers.
fn nested_element_parts(kind: &NestedUrlElement<'_>, el: &Expr, ctx: &ViewCtx) -> (String, Expr) {
    let (NestedUrlElement::DirectLocal { name } | NestedUrlElement::Association { assoc: name, .. }) = kind;
    let slug = match super::walker::record_segment_method(el, ctx) {
        Some(method) => method == "to_param",
        None => ctx.slug_models.contains(*name),
    };
    if slug {
        let record = match kind {
            NestedUrlElement::DirectLocal { name } => var_ref(Symbol::from(*name)),
            NestedUrlElement::Association { .. } => rewrite_helpers_in_expr(el, ctx),
        };
        return ((*name).to_string(), send(Some(record), "to_param", Vec::new(), None, false));
    }
    match kind {
        NestedUrlElement::DirectLocal { name } => {
            let id_expr = send(
                Some(var_ref(Symbol::from(*name))),
                "id",
                Vec::new(),
                None,
                false,
            );
            ((*name).to_string(), id_expr)
        }
        NestedUrlElement::Association { owner, assoc } => {
            let fk = format!("{assoc}_id");
            let id_expr = send(
                Some(var_ref(Symbol::from(*owner))),
                &fk,
                Vec::new(),
                None,
                false,
            );
            ((*assoc).to_string(), id_expr)
        }
    }
}

/// `link_to`'s `edit_article_path(article)` argument: the bare local
/// `article` should pass as `article.id`, mirroring how nav links flow
/// through Rails url-for. Accepts both `Var` (the post-ivar-rewrite
/// shape) and the bareword `Send { recv: None, args: [], block: None }`
/// shape Prism produces for partial-scope locals. Anything else
/// passes through unchanged.
/// [`rewrite_path_arg`] over a helper's arguments. A lone record handed
/// to the member helper of a model that overrides `to_param` (lobsters'
/// `user_path(user)`, a username) projects to that, as Rails renders it.
/// An argument that isn't a bound local projects by its type, as a nested
/// call's does (`walker::record_segment_method`): a local the template
/// assigns (`<% rec = @article %>`) is typed as the record. Not for a
/// helper whose body the app wrote, an app helper of the name or a
/// `direct` route, which reads the record.
/// Split a route helper's positional arguments into required path segments and
/// an optional trailing runtime options Hash (`settings_tags_path(back)` with
/// arity 0, or `properties_settings_tag_path(@entry.name, back)` with arity 1),
/// matching `controller_to_library::rewrites::route_helper_query_splat_index`.
pub(super) fn split_route_helper_query_arg<'a>(
    name: &str,
    args: &'a [Expr],
    ctx: &ViewCtx,
) -> (&'a [Expr], Option<&'a Expr>) {
    if ctx.app_helper_names.contains(name) || ctx.direct_route_helpers.contains(name) {
        return (args, None);
    }
    let path_name = if let Some(stem) = name.strip_suffix("_url") {
        format!("{stem}_path")
    } else {
        name.to_string()
    };
    let Some(&required_arity) = ctx.route_helper_arity.get(&path_name) else {
        return (args, None);
    };
    let max_arity = ctx
        .route_helper_max_arity
        .get(&path_name)
        .copied()
        .unwrap_or(required_arity);
    if let Some(last) = args.last() {
        let is_non_kw_literal = matches!(
            &*last.node,
            ExprNode::Hash { kwargs: true, .. } | ExprNode::Lit { .. } | ExprNode::Splat { .. }
        );
        if args.len() == max_arity + 1 && !is_non_kw_literal {
            let query = match &*last.node {
                ExprNode::KeywordSplat { value } => value,
                _ => last,
            };
            return (&args[..max_arity], Some(query));
        }
        // When a route has optional positional segments (`top(/:length)`), a
        // trailing scalar/untyped argument fills the optional segment rather
        // than being split as a query Hash; only split an explicit Hash value
        // or keyword splat.
        if args.len() > required_arity && args.len() <= max_arity {
            if let ExprNode::KeywordSplat { value } = &*last.node {
                return (&args[..args.len() - 1], Some(value));
            }
            let is_hash_value = !matches!(&*last.node, ExprNode::Hash { kwargs: true, .. })
                && (matches!(&*last.node, ExprNode::Hash { kwargs: false, .. })
                    || last
                        .ty
                        .as_ref()
                        .map(Ty::peel_nilable)
                        .is_some_and(|ty| matches!(ty, Ty::Hash { .. } | Ty::Record { .. })));
            if is_hash_value {
                return (&args[..args.len() - 1], Some(last));
            }
        }
    }
    (args, None)
}

pub(super) fn route_query_suffix_arg(extra: &Expr, ctx: &ViewCtx) -> Expr {
    let inner = match &*extra.node {
        ExprNode::KeywordSplat { value } => value,
        _ => extra,
    };
    let mut arg = rewrite_helpers_in_expr(inner, ctx);
    // `RouteHelpers.query_suffix(hash)` takes the query Hash positionally;
    // clear `ERASED_KEYWORD_SPLAT` so Ruby emit does not re-splat `**{}`
    // into 0 positional arguments.
    arg.decisions &= !crate::expr::ERASED_KEYWORD_SPLAT;
    arg
}

pub(super) fn emit_route_helper_path_call(name: &str, args: &[Expr], ctx: &ViewCtx) -> Expr {
    let (seg_args, trailing_query) = split_route_helper_query_arg(name, args, ctx);
    let route_args = rewrite_path_args(name, seg_args, ctx);
    let base = route_helpers_call(name, route_args);
    match trailing_query {
        Some(extra) => send(
            Some(base),
            "+",
            vec![route_helpers_call("query_suffix", vec![route_query_suffix_arg(extra, ctx)])],
            None,
            false,
        ),
        None => base,
    }
}

pub(super) fn rewrite_path_args(helper: &str, args: &[Expr], ctx: &ViewCtx) -> Vec<Expr> {
    if ctx.direct_route_helpers.contains(helper) {
        return args.to_vec();
    }
    let resource = helper.trim_end_matches("_path").trim_end_matches("_url");
    let resource = resource.strip_prefix("edit_").unwrap_or(resource);
    let param = if args.len() == 1 && ctx.slug_models.iter().any(|m| m == resource) { "to_param" } else { "id" };
    let typed = !(ctx.app_helper_names.contains(helper) || ctx.direct_route_helpers.contains(helper));
    args.iter().map(|a| project_path_arg(a, resource, ctx, param, typed)).collect()
}

pub(super) fn rewrite_path_arg(arg: &Expr, ctx: &ViewCtx) -> Expr {
    project_path_arg(arg, "", ctx, "id", false)
}

fn is_scalar_param_local(name: &str) -> bool {
    matches!(name, "id" | "name" | "slug" | "key")
        || name.ends_with("_id")
        || name.ends_with("_name")
        || name.ends_with("_slug")
        || name.ends_with("_key")
}

fn resource_names_model(resource: &str, model_singulars: &crate::det::HashSet<String>) -> bool {
    if resource.is_empty() {
        return true;
    }
    if model_singulars.contains(resource) || model_singulars.contains(&singularize(resource)) {
        return true;
    }
    model_singulars.iter().any(|m| {
        resource.starts_with(&format!("{m}_")) || resource.ends_with(&format!("_{m}"))
    })
}

fn project_path_arg(arg: &Expr, resource: &str, ctx: &ViewCtx, param: &str, typed: bool) -> Expr {
    let local_name = match &*arg.node {
        ExprNode::Var { name, .. } if ctx.is_local(name.as_str()) => Some(name.clone()),
        ExprNode::Send {
            recv: None,
            method,
            args,
            block: None,
            ..
        } if args.is_empty() && ctx.is_local(method.as_str()) => Some(method.clone()),
        _ => None,
    };
    match local_name {
        Some(name) => {
            // An ivar the controller typed as a String (or scalar) is not a
            // model record even when its name matches a model (`@tag` as a
            // tag-name String when model `Tag` exists).
            if ctx.str_ivars.contains(name.as_str()) {
                return arg.clone();
            }
            if ctx.non_model_locals.iter().any(|l| l == name.as_str()) {
                return match super::walker::record_segment_method(arg, ctx) {
                    Some(method) => send(Some(var_ref(name)), method, Vec::new(), None, false),
                    None => arg.clone(),
                };
            }
            if let Some(ty) = arg.ty.as_ref().map(Ty::peel_nilable) {
                if matches!(ty, Ty::Str | Ty::Int | Ty::Float | Ty::Sym | Ty::Bool) {
                    return arg.clone();
                }
                if matches!(ty, Ty::Class { .. }) {
                    return match super::walker::record_segment_method(arg, ctx) {
                        Some(method) => send(Some(var_ref(name)), method, Vec::new(), None, false),
                        None => arg.clone(),
                    };
                }
            }
            if is_scalar_param_local(name.as_str()) {
                return arg.clone();
            }
            let singular = singularize(name.as_str());
            if !ctx.model_singulars.contains(&singular) && !resource_names_model(resource, &ctx.model_singulars) {
                return arg.clone();
            }
            // The record's own `to_param` whatever the helper (`edit_mod_domain_path(domain)` is a domain name).
            let own = ctx.slug_models.iter().any(|m| *m == singular);
            send(Some(var_ref(name)), if own { "to_param" } else { param }, Vec::new(), None, false)
        }
        None if typed => match super::walker::record_segment_method(arg, ctx) {
            Some(method) => send(Some(arg.clone()), method, Vec::new(), None, false),
            None => arg.clone(),
        },
        None => arg.clone(),
    }
}

/// The model singular a `turbo_stream_from` streamable names, if it
/// names one.
///
/// `bare_record_name`'s three shapes (local, ivar, bare call) plus
/// `Current.<name>` — campfire's sidebar subscribes with
/// `turbo_stream_from Current.user, :rooms`, and `Current` is the app's
/// own `CurrentAttributes`, so the METHOD is the model singular there
/// the way the variable name is elsewhere. Declining it declined the
/// whole call, and an unlowered `turbo_stream_from` in a view body is a
/// NoMethodError at render — the subscribe half of the wire simply
/// missing while its publish half worked.
///
/// Kept local rather than folded into `bare_record_name`: this asks
/// "what record does this expression denote", which is the streamable
/// question. `bare_record_name`'s other callers ask narrower ones.
fn streamable_record_name(e: &Expr) -> Option<String> {
    if let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*e.node {
        if args.is_empty() {
            if let ExprNode::Const { path } = &*r.node {
                if path.last().map(|s| s.as_str()) == Some("Current") {
                    return Some(method.as_str().to_string());
                }
            }
        }
    }
    bare_record_name(e)
}
