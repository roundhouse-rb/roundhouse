//! `form_with` capture lowering: inline-expand `<%= form_with(opts) do
//! |form| ...inner... %>` at lower time. The lowerer materializes the
//! opening `<form ...>` tag, calls runtime helpers for CSRF + method
//! override, constructs a typed FormBuilder, walks the inner body
//! against the SAME outer accumulator (no inner `body =` capture),
//! and emits the closing `</form>`. This retires the runtime
//! `ViewHelpers.form_with(...)` call shape — its 5-way heterogeneous
//! kwargs hash is the dominant Rust HashMap parity bug.
//!
//! FormBuilder (`form.label`, `form.text_field`, etc.) still
//! dispatches as a runtime instance method — Wedge 1b-ii will inline
//! those too. The per-call-site `opts: Hash[Sym, untyped]` argument
//! on those methods is the smaller-but-still-real heterogeneity
//! remaining after this wedge.

use crate::expr::{Expr, ExprNode, InterpPart, LValue, Literal};
use crate::ident::{Symbol, VarId};
use crate::naming::{last_segment, singularize, snake_case};
use crate::span::Span;

use super::attr_parts::append_attr_parts;
use super::walker::{rewrite_helpers_in_expr, walk_body};
use super::{
    accumulator_append_call, lit_str, lit_sym, send, view_helpers_call,
    FormBuilderBinding, ViewCtx,
};

/// Typed pieces extracted from a `form_with` call's surface kwargs.
/// `model` is the record expression (or `Class.new` for non-persisted
/// nested resources); `model_name` is the form-prefix string;
/// `action` and `method` are computed (often via `.persisted?`
/// conditionals); `opts_entries` carries any leftover non-`model:`
/// kwargs that render as `<form>` tag attributes.
pub(super) struct FormWithComponents {
    pub(super) model: Expr,
    pub(super) model_name: String,
    pub(super) action: Expr,
    pub(super) method: Expr,
    pub(super) opts_entries: Vec<(Expr, Expr)>,
    /// `namespace:` — Rails' generated-id prefix. Empty when absent.
    pub(super) id_prefix: String,
    /// Dynamic `namespace:` expression when not a compile-time literal.
    pub(super) id_prefix_expr: Option<Expr>,
}

/// Inline-expand `<%= form_tag(action, opts) do ...inner... %>` — the
/// builder-less bare form (lobsters' link_post). Same statement-splice
/// shape as `emit_form_with_inline` minus the record/builder
/// machinery: open `<form>` tag (action spliced through html_escape,
/// literal opts as compile-time attributes), the CSRF hidden input
/// (none for a GET form) and the `_method` override, the walked block body against the
/// outer accumulator, `</form>`. Byte-matches the CRuby overlay's
/// runtime form_tag, which the bench replay exercises. The action goes
/// through `route_helperize`, so bare path helpers and model-named
/// records resolve exactly like form_with's `url:`.
pub(super) fn emit_form_tag_inline(args: &[Expr], block: &Expr, ctx: &ViewCtx) -> Vec<Expr> {
    let ExprNode::Lambda { body, .. } = &*block.node else {
        return vec![accumulator_append_call(lit_str(String::new()), ctx)];
    };
    let Some(action_arg) = args.first() else {
        return vec![accumulator_append_call(lit_str(String::new()), ctx)];
    };
    let route_helpers = || {
        Expr::new(
            Span::synthetic(),
            ExprNode::Const { path: vec![Symbol::from("RouteHelpers")] },
        )
    };
    let opts_entries: Vec<(Expr, Expr)> = args
        .iter()
        .skip(1)
        .find_map(|a| match &*a.node {
            ExprNode::Hash { entries, .. } => Some(entries.clone()),
            _ => None,
        })
        .unwrap_or_default();
    let comps = FormWithComponents {
        model: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }),
        model_name: String::new(),
        action: route_helperize(action_arg.clone(), &route_helpers, ctx),
        // Not `tag_option`: `form_tag` stringifies its own options, the last of two wins, and it has no `html:`.
        method: opts_entries
            .iter()
            .rev()
            .find(|(k, _)| str_or_sym_literal(k).as_deref() == Some("method"))
            .map(|(_, v)| v.clone())
            .filter(|m| !matches!(&*m.node, ExprNode::Lit { value: Literal::Nil }) && str_or_sym_literal(m).as_deref() != Some(""))
            .unwrap_or_else(|| lit_sym(Symbol::from("post"))),
        opts_entries,
        id_prefix: String::new(),
        id_prefix_expr: None,
    };
    let mut out: Vec<Expr> = Vec::new();
    let mut comps = bind_action(&mut out, comps, "tag_form_action_rh");
    // Bound once: the tag, the override and the token read one evaluation of `method:`.
    if str_or_sym_literal(&comps.method).is_none() {
        let method_var = Symbol::from("tag_form_method_rh");
        out.push(Expr::new(
            Span::synthetic(),
            ExprNode::Assign { target: LValue::Var { id: VarId(0), name: method_var.clone() }, value: comps.method.clone() },
        ));
        comps.method = Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: method_var });
    }
    let mut empty_lead: Vec<(Expr, Expr)> = Vec::new();
    bind_form_options_if_needed(&mut out, &mut comps.opts_entries, &mut empty_lead, false, ctx);
    let multipart = explicit_multipart(&comps.opts_entries);
    emit_open_form_tag(&mut out, &comps, ctx, multipart);
    if !is_get(&comps.method) {
        out.push(accumulator_append_call(view_helpers_call("method_override_input", vec![comps.method.clone()]), ctx));
        if let Some(token) = csrf_token_input(&comps.opts_entries, &comps.action, &comps.method, ctx, None) {
            let token = match answers_get(&comps.method) {
                Some(get) => Expr::new(Span::synthetic(), ExprNode::If { cond: get, then_branch: lit_str(String::new()), else_branch: token }),
                None => token,
            };
            out.push(accumulator_append_call(token, ctx));
        }
    }
    out.extend(walk_body(body, &ctx.inlined()));
    out.push(accumulator_append_call(lit_str("</form>".to_string()), ctx));
    out
}

/// `ActionView::Base.new.form_with` — the view-context entry a template
/// `form_with` site makes before its macro-expanded markup. Placed in
/// the expansion itself, so a `<% cache %>` hit that skips the body
/// skips the call too. See `runtime/ruby/action_view/base.rb`.
///
/// Ruby family only (`ViewCtx::form_with_entry`): no strict target
/// ships `ActionView::Base`, and none has a spy to observe the call.
fn form_with_entry(ctx: &ViewCtx) -> Option<Expr> {
    if !ctx.form_with_entry {
        return None;
    }
    let base = Expr::new(
        Span::synthetic(),
        ExprNode::Const {
            path: vec![Symbol::from("ActionView"), Symbol::from("Base")],
        },
    );
    Some(send(Some(base), "_form_with_entry", Vec::new(), None, false))
}

/// `<%= form_with url: …, method: :delete, id: … %>` with NO block.
///
/// Rails renders an EMPTY `<form>` — open tag, `_method` override, CSRF
/// input, close tag — and that form exists to be TARGETED: campfire's
/// message editor writes one with `id: dom_id(@message, :delete_form)`
/// so the `button_tag form: dom_id(@message, :delete_form)` a few lines
/// above submits it. The detached-submit-button pattern; the form has no
/// body by design, which is exactly why it has no block.
///
/// `emit_form_with_inline` matches `block: Some(block)` and
/// `emit_form_tag_inline` takes its action positionally, so this
/// spelling fell past both and reached the emit as a bare `form_with`
/// call no target defines — the wall behind `button_tag` on the same
/// template.
///
/// Same pieces the block form emits, minus the body walk, and from the
/// same owners (`emit_open_form_tag`, `method_override_input`,
/// `csrf_token_hidden_input`) so the two cannot drift. `url` and
/// `method` need no filtering out of the attributes: `form_tag_attributes`
/// admits only `id` / `class` / `data` plus an `html:` merge.
///
/// **NO `</form>`, and that is Rails, not an omission.** The block form
/// goes through `form_tag_with_body`, which wraps the content with
/// `content_tag`; the blockless one goes through `form_tag_html`, which
/// is `tag(:form, html_options, true) + extra_tags` — an OPEN tag plus
/// the hidden inputs and nothing else (actionview 8.1.3,
/// `form_tag_helper.rb:1051`). The HTML parser closes it at the
/// enclosing element, and since this form is empty either way the DOM is
/// the same; emitting a closing tag Rails does not would show up as an
/// extra token against a tag-for-tag oracle. `prevent_content_exfiltration`
/// wraps both paths alike and is opt-in, so it changes nothing here.
///
/// DECLINES on a `model:` form — that one derives its action, its field
/// prefix and its method from the record and wants the builder
/// `emit_form_with_inline` binds. Leaving it loud beats guessing.
pub(super) fn emit_form_with_blockless(args: &[Expr], ctx: &ViewCtx) -> Option<Vec<Expr>> {
    let entries = args.iter().find_map(|a| match &*a.node {
        ExprNode::Hash { entries, .. } => Some(entries.clone()),
        _ => None,
    })?;
    let key_of = |k: &Expr| match &*k.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        _ => None,
    };
    let value_for = |name: &str| {
        entries
            .iter()
            .find(|(k, _)| key_of(k).as_deref() == Some(name))
            .map(|(_, v)| v.clone())
    };
    if value_for("model").is_some() {
        return None;
    }
    let url = value_for("url")?;
    let method = tag_option(&entries, "method").unwrap_or_else(|| lit_sym(Symbol::from("post")));

    let route_helpers = || {
        Expr::new(
            Span::synthetic(),
            ExprNode::Const { path: vec![Symbol::from("RouteHelpers")] },
        )
    };
    let comps = FormWithComponents {
        model: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }),
        model_name: String::new(),
        action: route_helperize(url, &route_helpers, ctx),
        method: method.clone(),
        opts_entries: entries,
        id_prefix: String::new(),
        id_prefix_expr: None,
    };
    let mut out: Vec<Expr> = form_with_entry(ctx).into_iter().collect();
    let mut comps = bind_action(&mut out, comps, "form_action_rh");
    let mut empty_lead: Vec<(Expr, Expr)> = Vec::new();
    bind_form_options_if_needed(&mut out, &mut comps.opts_entries, &mut empty_lead, false, ctx);
    let multipart = explicit_multipart(&comps.opts_entries);
    let may_be_get = !is_get(&comps.method) && !is_definitely_non_get(&comps.method);
    let method_var = Symbol::from("form_method_rh");
    let comps = if may_be_get {
        out.push(Expr::new(
            Span::synthetic(),
            ExprNode::Assign { target: LValue::Var { id: VarId(0), name: method_var.clone() }, value: method },
        ));
        let bound_method = Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: method_var.clone() });
        FormWithComponents { method: bound_method, ..comps }
    } else {
        comps
    };
    emit_open_form_tag(&mut out, &comps, ctx, multipart);
    if !is_get(&comps.method) {
        // (bound once: the opening tag, the override, and the token read one evaluation of `method:`)
        let comps = if !may_be_get {
            out.push(Expr::new(
                Span::synthetic(),
                ExprNode::Assign { target: LValue::Var { id: VarId(0), name: method_var.clone() }, value: comps.method.clone() },
            ));
            let bound_method = Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: method_var });
            FormWithComponents { method: bound_method, ..comps }
        } else {
            comps
        };
        out.push(accumulator_append_call(view_helpers_call("method_override_input", vec![comps.method.clone()]), ctx));
        if let Some(token) = csrf_token_input(&comps.opts_entries, &comps.action, &comps.method, ctx, None) {
            let token = if may_be_get {
                match answers_get(&comps.method) {
                    Some(get) => Expr::new(Span::synthetic(), ExprNode::If { cond: get, then_branch: lit_str(String::new()), else_branch: token }),
                    None => token,
                }
            } else {
                token
            };
            out.push(accumulator_append_call(token, ctx));
        }
    }
    Some(out)
}

/// Inline-expand `<%= form_with(opts) do |form| ...inner... %>` at
/// lower time. Returns a Vec of statements the caller splices into
/// the outer accumulator's statement list. Walks the inner block body
/// with the same outer `io` accumulator (no inner capture) so each
/// `<%= form.text_field … %>` lands directly in the parent stream.
pub(super) fn emit_form_with_inline(
    args: &[Expr],
    block: &Expr,
    ctx: &ViewCtx,
) -> Vec<Expr> {
    emit_form_inline(args, block, ctx, None)
}

/// What `form_for(record, as:, html:)` adds to the form_with it lowers to: Rails' `apply_form_for_options!` gives the
/// `<form>` a class and id from the record's state (`new_user`, `edit_user`), under the `html:` the call passes.
pub(super) struct FormForHtml {
    pub(super) html: Vec<(Expr, Expr)>,
    pub(super) named: bool,
}

pub(super) fn emit_form_for_inline(args: &[Expr], block: &Expr, ctx: &ViewCtx, html: FormForHtml) -> Vec<Expr> {
    emit_form_inline(args, block, ctx, Some(html))
}

fn form_for_lead(comps: &FormWithComponents, record_var: &Symbol, form_for: FormForHtml) -> Vec<(Expr, Expr)> {
    let record = || Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: record_var.clone() });
    let persisted = send(Some(record()), "persisted?", Vec::new(), None, false);
    let by_state = |edit: Expr, new: Expr| Expr::new(Span::synthetic(), ExprNode::If { cond: persisted.clone(), then_branch: edit, else_branch: new });
    let name = &comps.model_name;
    let class = by_state(lit_str(format!("edit_{name}")), lit_str(format!("new_{name}")));
    let prefix = if comps.id_prefix.is_empty() { String::new() } else { format!("{}_", comps.id_prefix) };
    // Without `as:` the id is `dom_id(record, :edit)`, which carries the record's key.
    let edit_id = if form_for.named {
        lit_str(format!("{prefix}edit_{name}"))
    } else {
        Expr::new(Span::synthetic(), ExprNode::StringInterp {
            parts: vec![
                InterpPart::Text { value: format!("{prefix}edit_{name}_") },
                InterpPart::Expr { expr: send(Some(record()), "id", Vec::new(), None, false) },
            ],
        })
    };
    let id = by_state(edit_id, lit_str(format!("{prefix}new_{name}")));
    let key = |k: &str| Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Sym { value: Symbol::from(k) } });
    let key_of = |k: &Expr| match &*k.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        _ => None,
    };
    let mut out = vec![(key("class"), class), (key("id"), id)];
    for (k, v) in form_for.html {
        match out.iter().position(|(o, _)| key_of(o).is_some() && key_of(o) == key_of(&k)) {
            Some(i) => out[i].1 = v,
            None => out.push((k, v)),
        }
    }
    out
}

fn emit_form_inline(
    args: &[Expr],
    block: &Expr,
    ctx: &ViewCtx,
    form_for: Option<FormForHtml>,
) -> Vec<Expr> {
    let ExprNode::Lambda { extra_params, params, body, .. } = &*block.node else {
        return vec![accumulator_append_call(lit_str(String::new()), ctx)];
    };
    if !extra_params.is_empty() {
        // A builder block with optional or keyword parameters has no
        // lowering here, and a view has no dynamic path to fall back to:
        // report it (the transpile fails) rather than render nothing.
        crate::emit::diagnostics::push(crate::diagnostic::Diagnostic::unsupported(
            block.span,
            None,
            crate::ident::Symbol::from("builder block with optional or keyword parameters"),
            "a form or tag builder block takes only required parameters here",
        ));
        return vec![accumulator_append_call(lit_str(String::new()), ctx)];
    }
    let form_param = params.first().cloned().unwrap_or_else(|| {
        // Parameterless `form_with ... do ... end` must not shadow an existing
        // template local or `@ivar` parameter (e.g. `@form` -> `form`). Use a
        // non-underscore-prefixed name so targets like Elixir (--warnings-as-errors)
        // never warn on reads of generated `<name>_method`/`<name>_action` locals.
        let taken = |cand: &str| {
            ctx.locals.iter().any(|l| l == cand)
                || ctx.ivar_params.iter().any(|l| l == cand)
                || ctx.assigned_locals.iter().any(|l| l == cand)
        };
        let collides = |cand: &str| {
            taken(cand)
                || taken(&format!("{cand}_method"))
                || taken(&format!("{cand}_action"))
                || taken(&format!("{cand}_record"))
        };
        if !collides("form") {
            Symbol::from("form")
        } else {
            let mut name = "rh_form".to_string();
            let mut n = 1usize;
            while collides(&name) {
                name = format!("rh_form_{n}");
                n += 1;
            }
            Symbol::from(name)
        }
    });

    // A record is often a helper (Devise's `resource`, `current_reader`), which a local of its name would not call.
    let record_local = find_kwarg_local_name(args).filter(|name| ctx.is_local(name) || (form_for.is_none() && !ctx.app_helper_names.contains(name)));

    let synth_record = format!("{}_record", form_param.as_str());
    let Some(mut comps) = classify_form_with_components(args, ctx, &synth_record) else {
        // Dynamic options Hash / keyword splat (`form_with(**footer) do ... end`)
        // on the Ruby family: render `<form ...>` + hidden inputs at runtime via
        // `ViewHelpers.form_with_open_tag`, walk the block body, and close `</form>`.
        // Skip argument-forwarding nodes (`**`, `...`, `ForwardKeywordsWithPairs`)
        // which are call-argument syntax rather than assignable Ruby expressions.
        let is_assignable_opts = |e: &Expr| -> bool {
            let mut has_forward = false;
            fn scan(n: &Expr, bad: &mut bool) {
                if matches!(
                    &*n.node,
                    ExprNode::ForwardArgs
                        | ExprNode::ForwardKeywords
                        | ExprNode::ForwardKeywordsWithPairs { .. }
                ) {
                    *bad = true;
                    return;
                }
                if let ExprNode::Hash { entries, .. } = &*n.node {
                    for (k, v) in entries {
                        if matches!(
                            &*k.node,
                            ExprNode::KeywordSplat { .. }
                                | ExprNode::ForwardKeywords
                                | ExprNode::ForwardKeywordsWithPairs { .. }
                        ) || matches!(
                            &*v.node,
                            ExprNode::ForwardArgs
                                | ExprNode::ForwardKeywords
                                | ExprNode::ForwardKeywordsWithPairs { .. }
                        ) {
                            *bad = true;
                            return;
                        }
                    }
                }
                n.node.for_each_child(&mut |c| scan(c, bad));
            }
            scan(e, &mut has_forward);
            !has_forward
        };
        if ctx.form_with_entry && form_for.is_none() && args.len() == 1 && is_assignable_opts(&args[0]) {
            let raw_opts = match &*args[0].node {
                ExprNode::KeywordSplat { value } => value,
                _ => &args[0],
            };
            let mut opts_expr = rewrite_helpers_in_expr(raw_opts, ctx);
            opts_expr.decisions &= !crate::expr::ERASED_KEYWORD_SPLAT;
            if let ExprNode::Hash { kwargs, .. } = &mut *opts_expr.node {
                *kwargs = false;
            }
            let opts_var = Symbol::from(format!("{}_opts_rh", form_param.as_str()));
            let mut out: Vec<Expr> = form_with_entry(ctx).into_iter().collect();
            out.push(Expr::new(
                Span::synthetic(),
                ExprNode::Assign {
                    target: LValue::Var { id: VarId(0), name: opts_var.clone() },
                    value: opts_expr,
                },
            ));
            let opts_ref = || Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: opts_var.clone() });
            let dyn_has_file = block_has_file_field(body, form_param.as_str(), ctx);
            let open_args = if dyn_has_file {
                vec![opts_ref(), Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value: true } })]
            } else {
                vec![opts_ref()]
            };
            out.push(accumulator_append_call(
                view_helpers_call("form_with_open_tag", open_args),
                ctx,
            ));
            let inner_ctx = if let Some(param) = params.first() {
                out.push(Expr::new(
                    Span::synthetic(),
                    ExprNode::Assign {
                        target: LValue::Var { id: VarId(0), name: param.clone() },
                        value: view_helpers_call("form_with_builder", vec![opts_ref()]),
                    },
                ));
                ctx.with_locals([param.as_str().to_string()]).inlined()
            } else {
                ctx.inlined()
            };
            out.extend(walk_body(body, &inner_ctx));
            out.push(accumulator_append_call(lit_str("</form>".to_string()), ctx));
            return out;
        }
        // Non-resource form_with (no `model:` kwarg) — fall back to a
        // safe-empty append so the file still parses. Real fixtures
        // always pass `model:`; if this shape becomes load-bearing,
        // synthesize a no-model expansion here.
        return vec![accumulator_append_call(lit_str(String::new()), ctx)];
    };

    let row_name = named_by_row(&comps, args, body, form_param.as_str(), ctx);
    if let Some(row) = &row_name {
        comps.model_name = format!("{}[name]", row.mark);
    }
    let mut out: Vec<Expr> = form_with_entry(ctx).into_iter().collect();

    // Bind locals before emitting the open tag so the open-tag's
    // action interp can read them. `<form_param>_record` holds the
    // model expression — reused as the receiver for `form.X`
    // attribute reads. `<form_param>_method` holds the method symbol
    // — read by `form.submit`'s default-text expansion. Reuse the
    // source local for record when the source already named one
    // (`model: article`); synthesize otherwise (`model: Comment.new`).
    let form_param_str = form_param.as_str();
    let record_var = match record_local.as_deref() {
        Some(name) if !name.is_empty() => Symbol::from(name),
        _ => {
            let synth = format!("{form_param_str}_record");
            out.push(Expr::new(
                Span::synthetic(),
                ExprNode::Assign {
                    target: LValue::Var {
                        id: VarId(0),
                        name: Symbol::from(synth.as_str()),
                    },
                    value: comps.model.clone(),
                },
            ));
            // Not the helper again for the method and the action: one that answers another record each time would mix two.
            if find_kwarg_local_name(args).is_some_and(|name| ctx.app_helper_names.contains(&name)) {
                let mut held = comps.model.clone();
                *held.node = ExprNode::Var { id: VarId(0), name: Symbol::from(synth.as_str()) };
                read_held(&mut comps.method, &comps.model, &held);
                read_held(&mut comps.action, &comps.model, &held);
            }
            Symbol::from(synth)
        }
    };
    if let Some(row) = &row_name {
        out.push(row.bind(&record_var));
    }
    let may_be_get = !is_get(&comps.method) && !is_definitely_non_get(&comps.method);
    let form_method_var = Symbol::from(format!("{form_param_str}_method"));
    out.push(Expr::new(
        Span::synthetic(),
        ExprNode::Assign {
            target: LValue::Var { id: VarId(0), name: form_method_var.clone() },
            value: comps.method.clone(),
        },
    ));

    // 1. Open `<form ...>` tag — built as a StringInterp with the
    //    action expression spliced in. Order matches Rails'
    //    `html_options_for_form`: user opts, enctype, action,
    //    accept-charset, method. The HTML
    //    `method` attribute is "post" for resource forms (PATCH/DELETE
    //    flow through `_method` override below), "get" for a GET form.
    let overridden = custom_builder(args)
        .and_then(|b| match &*b.node {
            ExprNode::Const { path } => {
                let key = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
                ctx.builder_overrides.get(key.trim_start_matches("::")).cloned()
            }
            _ => None,
        })
        .unwrap_or_default();
    let has_custom_builder =
        custom_builder(args).is_some() && calls_unexpanded(body, form_param_str, &overridden);
    let mut comps = bind_action(&mut out, comps, &format!("{form_param_str}_action"));
    if may_be_get {
        comps.method = Expr::new(
            Span::synthetic(),
            ExprNode::Var { id: VarId(0), name: form_method_var.clone() },
        );
    }
    let mut lead = form_for.map(|html| form_for_lead(&comps, &record_var, html)).unwrap_or_default();
    let has_file_field = block_has_file_field(body, form_param_str, ctx);
    bind_form_options_if_needed(&mut out, &mut comps.opts_entries, &mut lead, has_file_field, ctx);
    let mut bound_multipart: Option<(bool, Expr)> = None;
    let multipart = if has_file_field {
        MultipartAttr::True
    } else {
        match explicit_multipart(&comps.opts_entries) {
            MultipartAttr::Dynamic(cond) if has_custom_builder => {
                let from_html = tag_option_in_html(&comps.opts_entries, "multipart").is_some();
                bound_multipart = Some((from_html, cond.clone()));
                MultipartAttr::Dynamic(cond)
            }
            other => other,
        }
    };
    emit_open_form_tag_led(&mut out, &comps, ctx, multipart, &lead);

    // 2. Method override: `<input type="hidden" name="_method"
    //    value="patch" />` for non-get/post methods, empty string
    //    otherwise. Calls the runtime helper with the bound method
    //    local so the conditional evaluates once.
    // 3. CSRF token hidden input, in Rails' position (after _method,
    //    before the body). Neither for a GET form, as Rails writes none.
    let mut bound_auth_token: Option<(bool, Expr)> = None;
    if !is_get(&comps.method) {
        let method_var_ref = Expr::new(
            Span::synthetic(),
            ExprNode::Var { id: VarId(0), name: form_method_var.clone() },
        );
        out.push(accumulator_append_call(
            view_helpers_call("method_override_input", vec![method_var_ref]),
            ctx,
        ));
        if let Some((from_html, raw_tok)) = tag_option_with_origin(&comps.opts_entries, "authenticity_token")
            && !matches!(&*raw_tok.node, ExprNode::Lit { .. })
        {
            let rewritten = super::predicates::rewrite_predicates_in(
                &rewrite_helpers_in_expr(&raw_tok, ctx),
                ctx,
            );
            let mut tok_name = format!("__rh_auth_token_{}", raw_tok.span.start);
            while ctx.locals.iter().any(|l| l == &tok_name)
                || ctx.assigned_locals.iter().any(|l| l == &tok_name)
                || ctx.nested_assigned_locals.iter().any(|l| l == &tok_name)
            {
                tok_name.push('_');
            }
            let tok_sym = Symbol::from(tok_name);
            out.push(Expr::new(
                Span::synthetic(),
                ExprNode::Assign {
                    target: LValue::Var { id: VarId(0), name: tok_sym.clone() },
                    value: rewritten,
                },
            ));
            bound_auth_token = Some((
                from_html,
                Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: tok_sym }),
            ));
        }
        let method_ref = Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: form_method_var.clone() });
        let bound_ref = bound_auth_token.as_ref().map(|(_, e)| e);
        if let Some(token) = csrf_token_input(&comps.opts_entries, &comps.action, &method_ref, ctx, bound_ref) {
            let token = if may_be_get {
                match answers_get(&method_ref) {
                    Some(get) => Expr::new(Span::synthetic(), ExprNode::If { cond: get, then_branch: lit_str(String::new()), else_branch: token }),
                    None => token,
                }
            } else {
                token
            };
            out.push(accumulator_append_call(token, ctx));
        }
    }

    // 4. Walk the block body against the OUTER accumulator. The
    //    binding registered below feeds `form.X` macro expansion
    //    (form_builder.rs::emit_form_builder_inline) — no runtime
    //    FormBuilder construction; the form.X calls inline directly
    //    to `<label>...`/`<input>...` HTML.
    // A builder of another class (`builder: MoneyFormBuilder`) whose own methods the body calls: Rails' object, at
    // request time, for those calls (`form.money_field :title`), as the lowering expands only the stock fields.
    let build_builder_assign = |builder_const: Expr| {
        // Rails' object name is the model's `param_key`, a String.
        let object_name = Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Str { value: comps.model_name.clone() } });
        let template = send(Some(Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("ActionView"), Symbol::from("Base")] })), "new", Vec::new(), None, false);
        let record = Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: record_var.clone() });
        // The form's own options, which Rails hands the builder (`layout: :horizontal` a builder reads).
        let mut entries: Vec<(Expr, Expr)> = args
            .iter()
            .filter_map(|arg| match &*arg.node {
                ExprNode::Hash { entries, .. } => Some(entries.iter()),
                _ => None,
            })
            .flatten()
            .filter(|(k, _)| !matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "builder"))
            .map(|(k, v)| (k.clone(), rewrite_helpers_in_expr(v, ctx)))
            .collect();
        if let Some((from_html, ref var_ref)) = bound_multipart {
            let is_sym = |k: &Expr, want: &str| {
                matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == want)
            };
            if from_html {
                if let Some((_, html_val)) = entries.iter_mut().rev().find(|(k, _)| is_sym(k, "html"))
                    && let ExprNode::Hash { entries: html_entries, .. } = &mut *html_val.node
                    && let Some((_, mp_val)) =
                        html_entries.iter_mut().rev().find(|(k, _)| is_sym(k, "multipart"))
                {
                    *mp_val = var_ref.clone();
                }
            } else if let Some((_, mp_val)) =
                entries.iter_mut().rev().find(|(k, _)| is_sym(k, "multipart"))
            {
                *mp_val = var_ref.clone();
            }
        }
        if let Some((from_html, ref var_ref)) = bound_auth_token {
            let is_sym = |k: &Expr, want: &str| {
                matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == want)
            };
            if from_html {
                if let Some((_, html_val)) = entries.iter_mut().rev().find(|(k, _)| is_sym(k, "html"))
                    && let ExprNode::Hash { entries: html_entries, .. } = &mut *html_val.node
                    && let Some((_, tok_val)) =
                        html_entries.iter_mut().rev().find(|(k, _)| is_sym(k, "authenticity_token"))
                {
                    *tok_val = var_ref.clone();
                }
            } else if let Some((_, tok_val)) =
                entries.iter_mut().rev().find(|(k, _)| is_sym(k, "authenticity_token"))
            {
                *tok_val = var_ref.clone();
            }
        }
        if !entries.iter().any(|(k, _)| {
            matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "allow_method_names_outside_object")
        }) {
            entries.push((
                Expr::new(
                    Span::synthetic(),
                    ExprNode::Lit { value: Literal::Sym { value: Symbol::from("allow_method_names_outside_object") } },
                ),
                Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value: true } }),
            ));
        }
        let options = Expr::new(Span::synthetic(), ExprNode::Hash { entries, kwargs: false });
        Expr::new(
            Span::synthetic(),
            ExprNode::Assign {
                target: LValue::Var { id: VarId(0), name: Symbol::from(form_param_str) },
                value: send(Some(builder_const), "new", vec![object_name, record, template, options], None, true),
            },
        )
    };
    let mut builder_bound = false;
    if let Some(builder) = custom_builder(args)
        && has_custom_builder
    {
        out.push(build_builder_assign(builder));
        builder_bound = true;
    }
    let id_prefix_expr = comps.id_prefix_expr.as_ref().map(|expr| {
        let ns_var = Symbol::from(format!("{form_param_str}_ns_rh"));
        out.push(Expr::new(
            Span::synthetic(),
            ExprNode::Assign {
                target: LValue::Var { id: VarId(0), name: ns_var.clone() },
                value: expr.clone(),
            },
        ));
        Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: ns_var })
    });
    let mut inner_ctx = ctx.with_locals([form_param_str.to_string()]);
    let model_is_lit_falsy = matches!(&*comps.model.node, ExprNode::Lit { value: Literal::Nil | Literal::Bool { value: false } });
    let model_is_new_call = matches!(
        &*comps.model.node,
        ExprNode::Send { recv: Some(r), method, .. }
            if method.as_str() == "new" && matches!(&*r.node, ExprNode::Const { .. })
    );
    let may_be_falsy = !model_is_lit_falsy
        && !model_is_new_call
        && match comps.model.ty.as_ref() {
            None | Some(crate::ty::Ty::Untyped | crate::ty::Ty::Var { .. } | crate::ty::Ty::Bool | crate::ty::Ty::Nil) => true,
            Some(crate::ty::Ty::Union { variants }) => variants.iter().any(|v| {
                matches!(v, crate::ty::Ty::Bool | crate::ty::Ty::Nil | crate::ty::Ty::Untyped)
            }),
            _ => false,
        };
    inner_ctx.form_records.push(FormBuilderBinding {
        form_param: form_param_str.to_string(),
        model_name: comps.model_name.clone(),
        model_class: form_model_class(&comps.model, &comps.model_name, ctx),
        record_var: record_var.clone(),
        form_method_var,
        id_prefix: comps.id_prefix.clone(),
        id_prefix_expr,
        recordless: !comps.model_name.is_empty() && model_is_lit_falsy,
        may_be_falsy,
        builder: (!overridden.is_empty()).then(|| custom_builder(args)).flatten(),
        overridden,
        child_counters: Default::default(),
    });
    let keeps_index = inner_ctx.form_records.last().is_some_and(|b| b.overridden.contains("index"));
    let keeps_field_id = inner_ctx.form_records.last().is_some_and(|b| b.overridden.contains("field_id"));
    // `f.object`, `f.object_name`, and `f.field_id(...)` are FormBuilder readers
    // used in EXPRESSION position (`errors_for f.object`, `param = f.object_name`,
    // `id="<%= f.field_id(attr) %>_error"`) — substitute them before the walk so
    // downstream classifiers see plain values.
    let body = rewrite_form_object_reads(body, form_param_str, &record_var, &comps.model_name);
    let body = if keeps_field_id {
        body
    } else {
        let id_prefix_expr = inner_ctx.form_records.last().and_then(|b| b.id_prefix_expr.as_ref());
        rewrite_form_field_id_reads(
            &body,
            form_param_str,
            &comps.id_prefix,
            id_prefix_expr,
            &comps.model_name,
            ctx.dynamic_form_fields,
        )
    };
    let body = if keeps_index {
        body
    } else {
        let (bind, index) = bind_builder_index(form_param_str, body.span.start, &comps.opts_entries, &["index", "child_index"]);
        out.extend(bind);
        rewrite_form_index_reads(&body, form_param_str, &index)
    };
    let body_stmts = super::walk_counting(&body, &inner_ctx);
    // If the block body still references the builder variable after inlining
    // (e.g. passing `form` to a helper `inbox_shape_fields(form)` or calling a
    // builder method that wasn't macro-inlined), bind a runtime FormBuilder so
    // the local resolves instead of raising NameError. Require at least one
    // accumulator write in `body_stmts` so a bare Ruby-expression brace block
    // like `form_with(url: "/b") { |f| f.text_field(:q) }` (whose return value
    // `walk_counting` does not capture) fails loudly rather than silently
    // rendering an empty `<form>`.
    if !builder_bound
        && !form_param_str.is_empty()
        && body_stmts.iter().any(|s| expr_writes_accumulator(s, &inner_ctx.accumulator))
        && body_stmts.iter().any(|s| expr_references_form_param(s, form_param_str))
    {
        let fallback_builder = custom_builder(args).unwrap_or_else(|| {
            Expr::new(
                Span::synthetic(),
                ExprNode::Const {
                    path: vec![
                        Symbol::from("ActionView"),
                        Symbol::from("Helpers"),
                        Symbol::from("FormBuilder"),
                    ],
                },
            )
        });
        out.push(build_builder_assign(fallback_builder));
    }
    out.extend(body_stmts);

    // 5. Close `</form>`.
    out.push(accumulator_append_call(
        lit_str("</form>".to_string()),
        ctx,
    ));

    if let Some(row) = row_name {
        // No escaping of its own, nor a spelling for an id: a class's name has nothing that needs either.
        let read = Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: row.local });
        for statement in &mut out {
            super::form_builder::mark_text(statement, &format!("{}[name]", row.mark), &read, &read);
            super::form_builder::mark_text(statement, &format!("{}_name", row.mark), &read, &read);
        }
    }
    out
}

/// A form's name that only its row tells: `form_with model: Paper.find(9)` names its fields `memo[…]` where that row is
/// a Memo.
struct RowName {
    mark: String,
    local: Symbol,
    /// The base's own name, and each subclass's `dom_prefix` with its.
    base: String,
    rows: Vec<(String, String)>,
}

impl RowName {
    /// `rh_form_name_0 = record.dom_prefix == "memo" ? "memo" : "paper"`
    fn bind(&self, record: &Symbol) -> Expr {
        let read = || Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: record.clone() });
        let value = self.rows.iter().rev().fold(lit_str(self.base.clone()), |name, (prefix, key)| {
            let cond = send(Some(send(Some(read()), "dom_prefix", Vec::new(), None, true)), "==", vec![lit_str(prefix.clone())], None, false);
            Expr::new(Span::synthetic(), ExprNode::If { cond, then_branch: lit_str(key.clone()), else_branch: name })
        });
        Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Var { id: VarId(0), name: self.local.clone() }, value })
    }
}

/// None for any form but one over a row of an STI base, whose name is written as it is.
fn named_by_row(comps: &FormWithComponents, args: &[Expr], body: &Expr, form_param: &str, ctx: &ViewCtx) -> Option<RowName> {
    let Some(crate::ty::Ty::Class { id, .. }) = comps.model.ty.as_ref().map(crate::ty::Ty::peel_nilable) else { return None };
    let rows = ctx.sti_named_by_row.get(id.0.as_str())?;
    let made = matches!(&*comps.model.node, ExprNode::Send { method, .. } if method.as_str() == "new");
    let scoped = args.iter().any(|arg| matches!(&*arg.node, ExprNode::Hash { entries, .. }
        if entries.iter().any(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "scope"))));
    // Not beside a partial handed the builder: its fields are named once, for the base class.
    fn hands(e: &Expr, param: &str) -> bool {
        let mut found = matches!(&*e.node, ExprNode::Send { recv: None, method, args, .. }
            if method.as_str() == "render" && args.iter().any(|a| super::form_builder::holds_builder(a, param)));
        e.node.for_each_child(&mut |c| found = found || hands(c, param));
        found
    }
    if made || scoped || hands(body, form_param) {
        return None;
    }
    let seq = ctx.temp_seq.get();
    ctx.temp_seq.set(seq + 1);
    let base = comps.model_name.clone();
    Some(RowName { mark: super::form_builder::row_mark(seq, &base), local: Symbol::from(format!("rh_form_name_{seq}")), base, rows: rows.clone() })
}

/// Which of `form_with`'s options actually become `<form>` attributes,
/// from Rails' own line (`form_helper.rb::html_options_for_form_with`):
///
/// ```ruby
/// html_options = options.slice(:id, :class, :multipart, :method, :data,
///                              :authenticity_token).merge!(html)
/// ```
///
/// So the top-level options are FILTERED to a fixed allowlist and
/// `html:`'s entries are merged over them — everything else is an
/// option to form_with, not an attribute, and Rails renders none of it.
/// We rendered every leftover opt, which is how lobsters' `form_with
/// html: { id: "edit_story" }` reached the tag as a literal `html`
/// attribute holding a stringified hash.
///
/// Three allowlist members are deliberately absent from what we render
/// here because the expansion already owns them: `:method` (the tag
/// hard-codes `post`; PATCH/DELETE ride the `_method` override input),
/// `:authenticity_token` (the CSRF hidden input), and `:multipart`
/// (Rails turns it into `enctype`, which the file-upload path will want
/// when Active Storage lands).
fn form_tag_attributes(opts: &[(Expr, Expr)]) -> Vec<(Expr, Expr)> {
    let key_of = |k: &Expr| match &*k.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        _ => None,
    };
    // Not source order: `slice` answers its keys in the order it was given them.
    let mut out: Vec<(Expr, Expr)> = ["id", "class", "data"]
        .iter()
        .filter_map(|name| opts.iter().rev().find(|(k, _)| key_of(k).as_deref() == Some(*name)).cloned())
        .collect();
    let html: Vec<(Expr, Expr)> = opts
        .iter()
        .rev()
        .find(|(k, _)| key_of(k).as_deref() == Some("html"))
        .and_then(|(_, v)| match &*v.node {
            ExprNode::Hash { entries, .. } => Some(entries.clone()),
            _ => None,
        })
        .unwrap_or_default();
    // `merge!`: an existing key keeps its position and takes html's
    // value; a new key appends.
    for (hk, hv) in html {
        if matches!(key_of(&hk).as_deref(), Some("method" | "authenticity_token" | "multipart")) {
            continue;
        }
        match (key_of(&hk), out.iter().position(|(k, _)| key_of(k) == key_of(&hk))) {
            (Some(_), Some(i)) => out[i].1 = hv,
            _ => out.push((hk, hv)),
        }
    }
    out
}

/// Does the form's block call `form.file_field`? Rails' builder sets
/// `multipart` on itself when it renders one, and `form_with` reads
/// that flag after capturing the block — so a form with a file input
/// is multipart without the template saying so. Same question, asked
/// of the block before it is walked.
///
/// A partial the block renders (`render "accounts/bots/form", form:
/// form`) counts when ITS body has one — the builder travels into it
/// as a local, and Rails' flag travels back out.
fn block_has_file_field(body: &Expr, form_param: &str, ctx: &ViewCtx) -> bool {
    match &*body.node {
        ExprNode::Send { recv: Some(recv), method, .. }
            if method.as_str() == "file_field"
                && matches!(&*recv.node, ExprNode::Var { name, .. } if name.as_str() == form_param) =>
        {
            return true;
        }
        ExprNode::Send { recv: None, method, args, .. } if method.as_str() == "render" => {
            if let Some(ExprNode::Lit { value: Literal::Str { value } }) =
                args.first().map(|a| &*a.node)
            {
                let key =
                    super::partial_name_to_key(value, &ctx.resource_dir, &ctx.partial_stems);
                if ctx.multipart_partials.contains(&key) {
                    return true;
                }
            }
        }
        _ => {}
    }
    let mut found = false;
    body.node.for_each_child(&mut |child| {
        if !found && block_has_file_field(child, form_param, ctx) {
            found = true;
        }
    });
    found
}

/// `method: :get` (or "get") as written: Rails' form then says `method="get"` and carries no
/// `_method` or authenticity token (mission_control-jobs' job filters).
pub(super) fn is_get(method: &Expr) -> bool {
    str_or_sym_literal(method).is_some_and(|m| m.eq_ignore_ascii_case("get"))
}

/// True when `method` is statically known to evaluate only to non-GET HTTP
/// verb literals (e.g. `:post`, `"patch"`, or `if record.persisted? then :patch else :post end`).
fn is_definitely_non_get(method: &Expr) -> bool {
    match &*method.node {
        ExprNode::Lit { value: Literal::Sym { value } } => !value.as_str().eq_ignore_ascii_case("get"),
        ExprNode::Lit { value: Literal::Str { value } } => !value.eq_ignore_ascii_case("get"),
        ExprNode::If { then_branch, else_branch, .. } => {
            is_definitely_non_get(then_branch) && is_definitely_non_get(else_branch)
        }
        _ => false,
    }
}

/// Whether a `form_tag`'s computed `method:`, bound to a local, is GET.
fn answers_get(method: &Expr) -> Option<Expr> {
    matches!(&*method.node, ExprNode::Var { .. }).then(|| {
        let text = send(Some(send(Some(method.clone()), "to_s", Vec::new(), None, false)), "downcase", Vec::new(), None, false);
        send(Some(text), "==", vec![lit_str("get".to_string())], None, false)
    })
}

fn tag_option_in_html(entries: &[(Expr, Expr)], name: &str) -> Option<Expr> {
    let key_is = |k: &Expr, want: &str| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == want);
    entries.iter().rev().find(|(k, _)| key_is(k, "html")).and_then(|(_, v)| match &*v.node {
        ExprNode::Hash { entries, .. } => entries.iter().rev().find(|(k, _)| key_is(k, name)).map(|(_, v)| v.clone()),
        _ => None,
    })
}

/// A `<form>` option as Rails takes it: `html:`'s entry over the top-level one (`options.slice(...).merge!(html)`).
fn tag_option(entries: &[(Expr, Expr)], name: &str) -> Option<Expr> {
    let key_is = |k: &Expr, want: &str| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == want);
    tag_option_in_html(entries, name)
        .or_else(|| entries.iter().rev().find(|(k, _)| key_is(k, name)).map(|(_, v)| v.clone()))
}

/// `authenticity_token: false` drops Rails' token input (a form posting to another site).
/// Binds the form's action to a local the open tag and the token input both read: once, and as a plain read (a
/// model form's `persisted? ? a : b` is no receiver the strict emitters can call `to_s` on).
fn bind_action(out: &mut Vec<Expr>, comps: FormWithComponents, name: &str) -> FormWithComponents {
    let var = Symbol::from(name);
    out.push(Expr::new(
        Span::synthetic(),
        ExprNode::Assign { target: LValue::Var { id: VarId(0), name: var.clone() }, value: comps.action.clone() },
    ));
    FormWithComponents { action: Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: var }), ..comps }
}

/// The form's own token input: Rails' `token_tag(nil, form_options: { action:, method: })`, which passes only for the
/// path and method the form posts to (per-form CSRF tokens).
pub(super) fn csrf_token_input_for(action: &Expr, method: &Expr) -> Expr {
    view_helpers_call(
        "csrf_token_hidden_input_for",
        vec![
            send(Some(action.clone()), "to_s", Vec::new(), None, false),
            send(Some(method.clone()), "to_s", Vec::new(), None, false),
        ],
    )
}

fn tag_option_with_origin(entries: &[(Expr, Expr)], name: &str) -> Option<(bool, Expr)> {
    if let Some(v) = tag_option_in_html(entries, name) {
        return Some((true, v));
    }
    let key_is = |k: &Expr, want: &str| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == want);
    entries.iter().rev().find(|(k, _)| key_is(k, name)).map(|(_, v)| (false, v.clone()))
}

/// Lower a form's `authenticity_token:` option:
/// - absent, `true`, or `nil` literal -> per-form token (`csrf_token_hidden_input_for`)
/// - `false` literal -> omitted (`None`)
/// - string literal, interpolated string, or `form_authenticity_token` ->
///   `csrf_token_hidden_input_with(expr)`
/// - any other dynamic expression -> `csrf_token_hidden_input_option(expr, action, method)`,
///   which evaluates `expr` once and handles runtime `nil`/`true`/`false`/String across all targets.
fn csrf_token_input(
    entries: &[(Expr, Expr)],
    action: &Expr,
    method: &Expr,
    ctx: &ViewCtx,
    bound_token: Option<&Expr>,
) -> Option<Expr> {
    match tag_option(entries, "authenticity_token") {
        None => Some(csrf_token_input_for(action, method)),
        Some(v) => match &*v.node {
            ExprNode::Lit { value: Literal::Bool { value: false } } => None,
            ExprNode::Lit { value: Literal::Bool { value: true } | Literal::Nil } => {
                Some(csrf_token_input_for(action, method))
            }
            _ => {
                let rewritten = super::predicates::rewrite_predicates_in(
                    &rewrite_helpers_in_expr(&v, ctx),
                    ctx,
                );
                let statically_string = matches!(
                    &*rewritten.node,
                    ExprNode::Lit { value: Literal::Str { .. } } | ExprNode::StringInterp { .. }
                ) || matches!(
                    &*rewritten.node,
                    ExprNode::Send { recv: Some(r), method: m, args, block: None, .. }
                        if m.as_str() == "form_authenticity_token"
                            && args.is_empty()
                            && matches!(&*r.node, ExprNode::Const { path } if path.iter().map(|p| p.as_str()).eq(["ActionView", "ViewHelpers"]))
                );
                let token_arg = bound_token.cloned().unwrap_or(rewritten);
                if statically_string {
                    return Some(view_helpers_call("csrf_token_hidden_input_with", vec![token_arg]));
                }
                Some(view_helpers_call(
                    "csrf_token_hidden_input_option",
                    vec![
                        token_arg,
                        send(Some(action.clone()), "to_s", Vec::new(), None, false),
                        send(Some(method.clone()), "to_s", Vec::new(), None, false),
                    ],
                ))
            }
        },
    }
}

enum MultipartAttr {
    False,
    True,
    Dynamic(Expr),
}

fn explicit_multipart(entries: &[(Expr, Expr)]) -> MultipartAttr {
    match tag_option(entries, "multipart") {
        None => MultipartAttr::False,
        Some(v) => match &*v.node {
            ExprNode::Lit { value: Literal::Bool { value: false } | Literal::Nil } => {
                MultipartAttr::False
            }
            ExprNode::Lit { value: Literal::Bool { value: true } } => MultipartAttr::True,
            _ => MultipartAttr::Dynamic(v),
        },
    }
}

/// Bind non-literal form tag option values (and dynamic `multipart:`) in source
/// evaluation order before rendering the open `<form>` tag whenever `multipart`
/// is dynamic or overrides an explicit `enctype:`. Keeps `Hash` and `class`
/// `Array` containers intact so attribute flattening and `simplify_class_array`
/// still see their literal structure.
fn bind_form_options_if_needed(
    out: &mut Vec<Expr>,
    opts_entries: &mut [(Expr, Expr)],
    lead: &mut [(Expr, Expr)],
    has_file_field: bool,
    ctx: &ViewCtx,
) {
    let key_is = |k: &Expr, want: &str| {
        matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == want)
    };
    let raw_multipart = if has_file_field {
        MultipartAttr::True
    } else {
        explicit_multipart(opts_entries)
    };
    let has_enctype = lead.iter().any(|(k, _)| key_is(k, "enctype"))
        || form_tag_attributes(opts_entries).iter().any(|(k, _)| key_is(k, "enctype"));
    let needs_bind = matches!(raw_multipart, MultipartAttr::Dynamic(_))
        || (!matches!(raw_multipart, MultipartAttr::False) && has_enctype);
    if !needs_bind {
        return;
    }

    fn rewrite_opt(e: &Expr, ctx: &ViewCtx) -> Expr {
        super::predicates::rewrite_predicates_in(&rewrite_helpers_in_expr(e, ctx), ctx)
    }
    fn bind_val(
        e: Expr,
        out: &mut Vec<Expr>,
        counter: &mut usize,
        ctx: &ViewCtx,
        preserve_hash: bool,
        preserve_array: bool,
    ) -> Expr {
        if preserve_array && let ExprNode::Array { elements, style } = &*e.node {
            let new_elements = elements
                .iter()
                .map(|el| match &*el.node {
                    ExprNode::Splat { value } => Expr::new(
                        el.span,
                        ExprNode::Splat {
                            value: bind_val(value.clone(), out, counter, ctx, false, false),
                        },
                    ),
                    _ => bind_val(el.clone(), out, counter, ctx, true, true),
                })
                .collect();
            return Expr::new(e.span, ExprNode::Array { elements: new_elements, style: *style });
        }
        if preserve_hash && let ExprNode::Hash { entries, kwargs } = &*e.node {
            let new_entries = entries
                .iter()
                .map(|(k, v)| (k.clone(), bind_val(v.clone(), out, counter, ctx, true, false)))
                .collect();
            return Expr::new(e.span, ExprNode::Hash { entries: new_entries, kwargs: *kwargs });
        }
        if matches!(&*e.node, ExprNode::Lit { .. }) {
            return e;
        }
        let idx = *counter;
        *counter += 1;
        let tmp = Symbol::from(format!("__rh_form_opt_{}_{idx}", e.span.start));
        out.push(Expr::new(
            Span::synthetic(),
            ExprNode::Assign {
                target: LValue::Var { id: VarId(0), name: tmp.clone() },
                value: rewrite_opt(&e, ctx),
            },
        ));
        Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: tmp })
    }

    let mut counter = 0usize;
    for (k, v) in lead.iter_mut() {
        let is_class = key_is(k, "class");
        let is_hash = key_is(k, "data") || key_is(k, "aria");
        let orig = std::mem::replace(v, Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }));
        *v = bind_val(orig, out, &mut counter, ctx, is_hash, is_class);
    }
    for (k, v) in opts_entries.iter_mut() {
        let key_name = match &*k.node {
            ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str()),
            _ => None,
        };
        match key_name {
            Some("id" | "multipart") => {
                let orig = std::mem::replace(v, Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }));
                *v = bind_val(orig, out, &mut counter, ctx, false, false);
            }
            Some("class") => {
                let orig = std::mem::replace(v, Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }));
                *v = bind_val(orig, out, &mut counter, ctx, true, true);
            }
            Some("data") => {
                let orig = std::mem::replace(v, Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }));
                *v = bind_val(orig, out, &mut counter, ctx, true, false);
            }
            Some("html") => {
                if let ExprNode::Hash { entries, .. } = &mut *v.node {
                    for (hk, hv) in entries.iter_mut() {
                        if key_is(hk, "method") || key_is(hk, "authenticity_token") {
                            continue;
                        }
                        let is_class = key_is(hk, "class");
                        let is_hash = key_is(hk, "data") || key_is(hk, "aria");
                        let orig = std::mem::replace(hv, Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }));
                        *hv = bind_val(orig, out, &mut counter, ctx, is_hash, is_class);
                    }
                }
            }
            _ => {}
        }
    }
}

fn emit_open_form_tag(
    out: &mut Vec<Expr>,
    comps: &FormWithComponents,
    ctx: &ViewCtx,
    multipart: MultipartAttr,
) {
    emit_open_form_tag_led(out, comps, ctx, multipart, &[]);
}

/// `lead` renders before `action`: form_for's html options, which Rails merges its defaults under.
fn emit_open_form_tag_led(
    out: &mut Vec<Expr>,
    comps: &FormWithComponents,
    ctx: &ViewCtx,
    multipart: MultipartAttr,
    lead: &[(Expr, Expr)],
) {
    let multipart = match multipart {
        MultipartAttr::Dynamic(cond) => MultipartAttr::Dynamic(
            super::predicates::rewrite_predicates_in(&rewrite_helpers_in_expr(&cond, ctx), ctx),
        ),
        other => other,
    };
    let mut parts: Vec<InterpPart> = vec![InterpPart::Text { value: "<form".to_string() }];
    // The user's opts go through the SHARED attribute renderer — the
    // one link_to, button_to, the tag builder and the form builder all
    // use. This loop used to be its own copy, rendering every value as
    // `key="html_escape(value)"`, so a nested `data:` hash stringified
    // instead of flattening: campfire's
    // `form_with model: […], data: { turbo_frame: …, action: "popup#close" }`
    // emitted `data="{:turbo_frame=>…}"` — one dead attribute in place
    // of the two Stimulus targets that make the reaction buttons work.
    // MEASURED against Rails 8.1: `data-turbo-frame="…" data-action="popup#close"`.
    // Not after `method`: html_options_for_form adds action and accept-charset to the caller's hash, and method last.
    let key_of = |k: &Expr| match &*k.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        _ => None,
    };
    let action_parts = |parts: &mut Vec<InterpPart>| {
        parts.push(InterpPart::Text { value: " action=\"".to_string() });
        parts.push(InterpPart::Expr { expr: view_helpers_call("html_escape", vec![comps.action.clone()]) });
        parts.push(InterpPart::Text { value: "\"".to_string() });
    };
    // `enctype`: what Rails renders for `multipart: true` (top-level or under
    // `html:`), or when a `file_field` in the block sets it on the builder
    // (`block_has_file_field`). Without it the browser posts the file INPUT's
    // value — the bare filename — and nothing uploads.
    let enctype = " enctype=\"multipart/form-data\"";
    let charset = " accept-charset=\"UTF-8\"";
    let (mut placed_action, mut placed_enctype, mut placed_charset) = (false, false, false);
    let attrs = form_tag_attributes(&comps.opts_entries);
    let is_static_multipart = matches!(multipart, MultipartAttr::True);
    for (k, v) in lead.iter().chain(attrs.iter()) {
        // Not a second attribute: Rails assigns these into the caller's Hash, so a named key keeps its slot and loses its value.
        match key_of(k).as_deref() {
            Some("action") if !placed_action => {
                placed_action = true;
                action_parts(&mut parts);
            }
            Some("accept-charset") if !placed_charset => {
                placed_charset = true;
                parts.push(InterpPart::Text { value: charset.to_string() });
            }
            Some("enctype") if is_static_multipart && !placed_enctype => {
                placed_enctype = true;
                parts.push(InterpPart::Text { value: enctype.to_string() });
            }
            Some("enctype") if !placed_enctype && matches!(multipart, MultipartAttr::Dynamic(_)) => {
                if let MultipartAttr::Dynamic(ref cond) = multipart {
                    placed_enctype = true;
                    let mut fallback = Vec::new();
                    append_attr_parts(&mut fallback, std::slice::from_ref(&(k.clone(), v.clone())));
                    let else_branch = if fallback.is_empty() {
                        lit_str(String::new())
                    } else {
                        Expr::new(Span::synthetic(), ExprNode::StringInterp { parts: fallback })
                    };
                    parts.push(InterpPart::Expr {
                        expr: Expr::new(
                            Span::synthetic(),
                            ExprNode::If {
                                cond: cond.clone(),
                                then_branch: lit_str(enctype.to_string()),
                                else_branch,
                            },
                        ),
                    });
                }
            }
            Some("action" | "accept-charset") => {}
            Some("enctype") if !matches!(multipart, MultipartAttr::False) => {}
            _ => append_attr_parts(&mut parts, std::slice::from_ref(&(k.clone(), v.clone()))),
        }
    }
    match multipart {
        MultipartAttr::True if !placed_enctype => {
            parts.push(InterpPart::Text { value: enctype.to_string() });
        }
        MultipartAttr::Dynamic(cond) if !placed_enctype => {
            parts.push(InterpPart::Expr {
                expr: Expr::new(
                    Span::synthetic(),
                    ExprNode::If {
                        cond,
                        then_branch: lit_str(enctype.to_string()),
                        else_branch: lit_str(String::new()),
                    },
                ),
            });
        }
        _ => {}
    }
    if !placed_action {
        action_parts(&mut parts);
    }
    if !placed_charset {
        parts.push(InterpPart::Text { value: charset.to_string() });
    }
    if let Some(get) = answers_get(&comps.method) {
        let verb = ExprNode::If { cond: get, then_branch: lit_str(" method=\"get\"".to_string()), else_branch: lit_str(" method=\"post\"".to_string()) };
        parts.push(InterpPart::Expr { expr: Expr::new(Span::synthetic(), verb) });
    } else {
        parts.push(InterpPart::Text {
            value: format!(" method=\"{}\"", if is_get(&comps.method) { "get" } else { "post" }),
        });
    }
    parts.push(InterpPart::Text {
        value: ">".to_string(),
    });
    out.push(accumulator_append_call(
        Expr::new(Span::synthetic(), ExprNode::StringInterp { parts }),
        ctx,
    ));
}

/// Simplify a single opts entry's value at lower time. Today only
/// `class: [base, {key: pred, ...}]` gets collapsed; other shapes
/// pass through unchanged. Matches the existing FormBuilder-side
/// simplification so per-form-tag and per-input-attr behavior stay
/// in sync.
pub(super) fn simplify_opts_value(k: &Expr, v: &Expr) -> Expr {
    let is_class_key = matches!(
        &*k.node,
        ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "class",
    );
    if is_class_key {
        super::form_builder::simplify_class_array_pub(v)
    } else {
        v.clone()
    }
}

/// Extract the typed pieces of a `form_with(...)` call's surface
/// kwargs. Returns `None` when no `model:` kwarg is present — the
/// non-resource form_with shape isn't exercised by real-blog and
/// would need a separate derivation for `model_name`/`action`.
///
/// `action` and `method` come back as IR expressions, not literal
/// values, because they're typically computed from `record.persisted?`
/// (PATCH for existing records vs POST for new). The polymorphic
/// array-model form (`model: [parent, Class.new]` for nested
/// resources) returns the child as `model`, the child class's
/// singular name as `model_name`, and a nested-collection path
/// helper as `action` (method is :post since `Class.new` is never
/// persisted).
/// Inline-expand ActionView's dynamic tag builder
/// `<%= tag.<element>(opts) do ...inner... %>` — e.g. lobsters'
/// `tag.details class: "boxline actions", open: cond ? true : nil do`.
/// The `tag.<element>` shape is otherwise unmodeled (no runtime `tag`
/// builder), so under spinel AOT it lowered to an `sp_raise_nomethod`
/// token. Same open/walk/close statement-splice pattern as
/// `emit_form_tag_inline`: open `<element ...attrs...>`, splice the
/// block body against the SAME outer accumulator, close `</element>`.
/// Attribute rendering follows Rails' `tag_options`: a `true` value is
/// a bare boolean attribute, `false`/`nil` is omitted, any other value
/// renders `key="html_escape(value)"`.
pub(super) fn emit_tag_builder_inline(
    element: &str,
    args: &[Expr],
    block: &Expr,
    ctx: &ViewCtx,
) -> Vec<Expr> {
    let ExprNode::Lambda { extra_params, params, body, .. } = &*block.node else {
        return vec![accumulator_append_call(lit_str(String::new()), ctx)];
    };
    if !extra_params.is_empty() {
        // A builder block with optional or keyword parameters has no
        // lowering here, and a view has no dynamic path to fall back to:
        // report it (the transpile fails) rather than render nothing.
        crate::emit::diagnostics::push(crate::diagnostic::Diagnostic::unsupported(
            block.span,
            None,
            crate::ident::Symbol::from("builder block with optional or keyword parameters"),
            "a form or tag builder block takes only required parameters here",
        ));
        return vec![accumulator_append_call(lit_str(String::new()), ctx)];
    }

    // Dynamic tag dispatch (`tag.public_send(expr, ...)`, `tag.send(expr, ...)`):
    // the first positional argument is the tag name expression, not an HTML element
    // literally named `<public-send>`.
    let is_dynamic_send = matches!(element, "public_send" | "send" | "__send__");
    let mut dynamic_name_expr: Option<Expr> = None;

    // The builder's attributes come from trailing opts hashes and keyword splats (`**attrs`).
    let mut opts: Vec<(Expr, Expr)> = Vec::new();
    for arg in args {
        match &*arg.node {
            ExprNode::Hash { entries, .. } => {
                for (k, v) in entries {
                    opts.push((k.clone(), v.clone()));
                }
            }
            ExprNode::KeywordSplat { value } => {
                opts.push((arg.clone(), value.clone()));
            }
            _ if (arg.decisions & crate::expr::ERASED_KEYWORD_SPLAT) != 0 => {
                opts.push((
                    Expr::new(arg.span, ExprNode::KeywordSplat { value: arg.clone() }),
                    arg.clone(),
                ));
            }
            _ if is_dynamic_send && dynamic_name_expr.is_none() => {
                dynamic_name_expr = Some(arg.clone());
            }
            _ => {}
        }
    }

    if let Some(name_expr) = dynamic_name_expr {
        let local_name = Symbol::from(format!("__tag_el_{}", name_expr.span.start));
        let rewritten_name = rewrite_helpers_in_expr(&name_expr, ctx);
        let dasherized = send(
            Some(send(Some(rewritten_name), "to_s", Vec::new(), None, false)),
            "tr",
            vec![lit_str("_".to_string()), lit_str("-".to_string())],
            None,
            true,
        );
        let validated = view_helpers_call("content_tag_name", vec![dasherized]);
        let assign = Expr::new(
            Span::synthetic(),
            ExprNode::Assign {
                target: LValue::Var { id: crate::ident::VarId(0), name: local_name.clone() },
                value: validated,
            },
        );
        let mut out: Vec<Expr> = vec![assign];
        out.push(emit_open_dynamic_builder_tag(super::var_ref(local_name.clone()), &opts, ctx));
        let inner_ctx = ctx.with_locals(params.iter().map(|p| p.as_str().to_string()));
        out.extend(walk_body(body, &inner_ctx));
        let close_interp = Expr::new(
            Span::synthetic(),
            ExprNode::StringInterp {
                parts: vec![
                    InterpPart::Text { value: "</".to_string() },
                    InterpPart::Expr { expr: super::var_ref(local_name) },
                    InterpPart::Text { value: ">".to_string() },
                ],
            },
        );
        out.push(accumulator_append_call(close_interp, ctx));
        return out;
    }

    let tag_name = element.replace('_', "-");
    let mut out: Vec<Expr> = Vec::new();
    out.push(emit_open_builder_tag(&tag_name, &opts, ctx));
    let inner_ctx = ctx.with_locals(params.iter().map(|p| p.as_str().to_string()));
    out.extend(walk_body(body, &inner_ctx));
    out.push(accumulator_append_call(lit_str(format!("</{tag_name}>")), ctx));
    out
}

/// The block-less tag builder: `<%= tag.meta name: "x" %>` (a VOID
/// element, no closing tag) and `<%= tag.span "text", class: "y" %>` (a
/// leading positional is the content, escaped as Rails escapes it).
///
/// Shares `emit_open_builder_tag` with the block form above, so the two
/// spellings render attributes identically; only what follows the `>`
/// differs.
pub(super) fn emit_tag_builder_void_or_content(
    element: &str,
    args: &[Expr],
    ctx: &ViewCtx,
) -> Vec<Expr> {
    let is_dynamic_send = matches!(element, "public_send" | "send" | "__send__");
    let mut dynamic_name_expr: Option<Expr> = None;
    let mut opts: Vec<(Expr, Expr)> = Vec::new();
    let mut content: Option<Expr> = None;
    for arg in args {
        match &*arg.node {
            ExprNode::Hash { entries, .. } => {
                for (k, v) in entries {
                    opts.push((k.clone(), v.clone()));
                }
            }
            ExprNode::KeywordSplat { value } => {
                opts.push((arg.clone(), value.clone()));
            }
            _ if (arg.decisions & crate::expr::ERASED_KEYWORD_SPLAT) != 0 => {
                opts.push((
                    Expr::new(arg.span, ExprNode::KeywordSplat { value: arg.clone() }),
                    arg.clone(),
                ));
            }
            _ if is_dynamic_send && dynamic_name_expr.is_none() => {
                dynamic_name_expr = Some(arg.clone());
            }
            _ if content.is_none() => content = Some(arg.clone()),
            _ => {}
        }
    }

    if let Some(name_expr) = dynamic_name_expr {
        let local_name = Symbol::from(format!("__tag_el_{}", name_expr.span.start));
        let rewritten_name = rewrite_helpers_in_expr(&name_expr, ctx);
        let dasherized = send(
            Some(send(Some(rewritten_name), "to_s", Vec::new(), None, false)),
            "tr",
            vec![lit_str("_".to_string()), lit_str("-".to_string())],
            None,
            true,
        );
        let validated = view_helpers_call("content_tag_name", vec![dasherized]);
        let assign = Expr::new(
            Span::synthetic(),
            ExprNode::Assign {
                target: LValue::Var { id: crate::ident::VarId(0), name: local_name.clone() },
                value: validated,
            },
        );
        let mut out: Vec<Expr> = vec![
            assign,
            emit_open_dynamic_builder_tag(super::var_ref(local_name.clone()), &opts, ctx),
        ];
        let mut body_stmts: Vec<Expr> = Vec::new();
        if let Some(c) = content {
            let rewritten = rewrite_helpers_in_expr(&c, ctx);
            let safe = super::walker::safe_buffer_value(&rewritten, ctx);
            let is_safe = safe.is_some();
            let value = safe.unwrap_or(rewritten);
            let text = send(Some(value), "to_s", Vec::new(), None, false);
            let written = if is_safe { text } else { view_helpers_call("html_escape", vec![text]) };
            body_stmts.push(accumulator_append_call(written, ctx));
        }
        let close_interp = Expr::new(
            Span::synthetic(),
            ExprNode::StringInterp {
                parts: vec![
                    InterpPart::Text { value: "</".to_string() },
                    InterpPart::Expr { expr: super::var_ref(local_name.clone()) },
                    InterpPart::Text { value: ">".to_string() },
                ],
            },
        );
        body_stmts.push(accumulator_append_call(close_interp, ctx));
        let void_list = Expr::new(
            Span::synthetic(),
            ExprNode::Array {
                elements: VOID_ELEMENTS.iter().map(|v| lit_str((*v).to_string())).collect(),
                style: Default::default(),
            },
        );
        let is_void = send(Some(void_list), "include?", vec![super::var_ref(local_name)], None, true);
        let non_void_body = if body_stmts.len() == 1 {
            body_stmts.pop().unwrap()
        } else {
            Expr::new(Span::synthetic(), ExprNode::Seq { exprs: body_stmts })
        };
        out.push(Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: is_void,
                then_branch: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }),
                else_branch: non_void_body,
            },
        ));
        return out;
    }

    let tag_name = element.replace('_', "-");
    let site = content.as_ref().map_or(0, |c| c.span.start);
    let time = match &content {
        Some(c) if !is_void_element(&tag_name) => {
            crate::lower::tag_builder::content_ahead(c, &mut opts, &|e| ctx.reads_local(e), &format!("__tag_{site}_time"))
        }
        _ => None,
    };
    let content_first = time.is_some();
    let mut ahead: Vec<Expr> = time.flatten().map(|t| rewrite_helpers_in_expr(&t, ctx)).into_iter().collect();
    let open = emit_open_builder_tag(&tag_name, &opts, ctx);
    if is_void_element(&tag_name) {
        return vec![open];
    }
    let mut out: Vec<Expr> = Vec::new();
    if let Some(c) = content {
        // Content Rails holds as an html-safe buffer (`truncate(x)`,
        // `truncate(x) + "!"`) is written as it is; anything else escaped.
        let rewritten = rewrite_helpers_in_expr(&c, ctx);
        let safe = super::walker::safe_buffer_value(&rewritten, ctx);
        let is_safe = safe.is_some();
        let mut value = safe.unwrap_or(rewritten);
        if content_first {
            let name = Symbol::from(format!("__tag_{site}"));
            let target = LValue::Var { id: crate::ident::VarId(0), name: name.clone() };
            ahead.push(Expr::new(Span::synthetic(), ExprNode::Assign { target, value }));
            value = super::var_ref(name);
        }
        let text = send(Some(value), "to_s", Vec::new(), None, false);
        let written = if is_safe { text } else { view_helpers_call("html_escape", vec![text]) };
        out.push(accumulator_append_call(written, ctx));
    }
    out.insert(0, open);
    out.splice(0..0, ahead);
    out.push(accumulator_append_call(lit_str(format!("</{tag_name}>")), ctx));
    out
}

/// Expression-position block-less `tag.<element>(...)` (e.g. inside a ternary
/// or helper argument): builds the single interpolated HTML string marked
/// html-safe via `ActionView::ViewHelpers.raw(...)`.
pub(super) fn emit_tag_builder_void_or_content_expr(
    element: &str,
    args: &[Expr],
    ctx: &ViewCtx,
) -> Expr {
    let is_dynamic_send = matches!(element, "public_send" | "send" | "__send__");
    let mut dynamic_name_expr: Option<Expr> = None;
    let mut opts: Vec<(Expr, Expr)> = Vec::new();
    let mut content: Option<Expr> = None;
    for arg in args {
        match &*arg.node {
            ExprNode::Hash { entries, .. } => {
                for (k, v) in entries {
                    opts.push((k.clone(), v.clone()));
                }
            }
            ExprNode::KeywordSplat { value } => {
                opts.push((arg.clone(), value.clone()));
            }
            _ if (arg.decisions & crate::expr::ERASED_KEYWORD_SPLAT) != 0 => {
                opts.push((
                    Expr::new(arg.span, ExprNode::KeywordSplat { value: arg.clone() }),
                    arg.clone(),
                ));
            }
            _ if is_dynamic_send && dynamic_name_expr.is_none() => {
                dynamic_name_expr = Some(arg.clone());
            }
            _ if content.is_none() => content = Some(arg.clone()),
            _ => {}
        }
    }
    if let Some(name_expr) = dynamic_name_expr {
        let local_name = Symbol::from(format!("__tag_el_{}", name_expr.span.start));
        let rewritten_name = rewrite_helpers_in_expr(&name_expr, ctx);
        let dasherized = send(
            Some(send(Some(rewritten_name), "to_s", Vec::new(), None, false)),
            "tr",
            vec![lit_str("_".to_string()), lit_str("-".to_string())],
            None,
            true,
        );
        let validated = view_helpers_call("content_tag_name", vec![dasherized]);
        let assign = Expr::new(
            Span::synthetic(),
            ExprNode::Assign {
                target: LValue::Var { id: crate::ident::VarId(0), name: local_name.clone() },
                value: validated,
            },
        );
        let mut open_parts: Vec<InterpPart> = vec![
            InterpPart::Text { value: "<".to_string() },
            InterpPart::Expr { expr: super::var_ref(local_name.clone()) },
        ];
        let rewritten: Vec<(Expr, Expr)> = opts
            .iter()
            .map(|(k, v)| {
                if matches!(&*k.node, ExprNode::KeywordSplat { .. }) {
                    (k.clone(), rewrite_helpers_in_expr(v, ctx))
                } else {
                    (k.clone(), rewrite_helpers_in_expr(&simplify_opts_value(k, v), ctx))
                }
            })
            .collect();
        super::attr_parts::append_attr_parts(&mut open_parts, &rewritten);
        open_parts.push(InterpPart::Text { value: ">".to_string() });
        let mut full_parts = open_parts.clone();
        if let Some(c) = content {
            let rewritten_c = rewrite_helpers_in_expr(&c, ctx);
            let written = match super::walker::safe_buffer_value(&rewritten_c, ctx) {
                Some(safe) => send(Some(safe), "to_s", Vec::new(), None, false),
                None => view_helpers_call("html_escape", vec![send(Some(rewritten_c), "to_s", Vec::new(), None, false)]),
            };
            full_parts.push(InterpPart::Expr { expr: written });
        }
        full_parts.push(InterpPart::Text { value: "</".to_string() });
        full_parts.push(InterpPart::Expr { expr: super::var_ref(local_name.clone()) });
        full_parts.push(InterpPart::Text { value: ">".to_string() });
        let void_list = Expr::new(
            Span::synthetic(),
            ExprNode::Array {
                elements: VOID_ELEMENTS.iter().map(|v| lit_str((*v).to_string())).collect(),
                style: Default::default(),
            },
        );
        let is_void = send(Some(void_list), "include?", vec![super::var_ref(local_name)], None, true);
        let html = Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: is_void,
                then_branch: Expr::new(Span::synthetic(), ExprNode::StringInterp { parts: open_parts }),
                else_branch: Expr::new(Span::synthetic(), ExprNode::StringInterp { parts: full_parts }),
            },
        );
        return view_helpers_call(
            "raw",
            vec![Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![assign, html] })],
        );
    }
    let element = &*element.replace('_', "-");
    let ahead = match &content {
        Some(c) if !is_void_element(element) => {
            let name = format!("__tag_{}_time", c.span.start);
            crate::lower::tag_builder::content_ahead(c, &mut opts, &|e| ctx.reads_local(e), &name)
        }
        _ => None,
    };
    let mut parts: Vec<InterpPart> = Vec::new();
    parts.push(InterpPart::Text { value: format!("<{element}") });
    let rewritten: Vec<(Expr, Expr)> = opts
        .iter()
        .map(|(k, v)| {
            if matches!(&*k.node, ExprNode::KeywordSplat { .. }) {
                (k.clone(), rewrite_helpers_in_expr(v, ctx))
            } else {
                (k.clone(), rewrite_helpers_in_expr(&simplify_opts_value(k, v), ctx))
            }
        })
        .collect();
    if ahead.is_none() {
        super::attr_parts::append_attr_parts(&mut parts, &rewritten);
    }
    parts.push(InterpPart::Text { value: ">".to_string() });
    if !is_void_element(element) {
        if let Some(c) = content {
            let rewritten_c = rewrite_helpers_in_expr(&c, ctx);
            let written = match super::walker::safe_buffer_value(&rewritten_c, ctx) {
                Some(safe) => send(Some(safe), "to_s", Vec::new(), None, false),
                None => view_helpers_call("html_escape", vec![send(Some(rewritten_c), "to_s", Vec::new(), None, false)]),
            };
            if let Some(time) = ahead {
                let time = time.map(|t| rewrite_helpers_in_expr(&t, ctx));
                let call = crate::lower::tag_builder::content_first_call(element, time, written, rewritten, Span::synthetic());
                return view_helpers_call("raw", vec![call]);
            }
            parts.push(InterpPart::Expr { expr: written });
        }
        parts.push(InterpPart::Text { value: format!("</{element}>") });
    }
    view_helpers_call(
        "raw",
        vec![Expr::new(Span::synthetic(), ExprNode::StringInterp { parts })],
    )
}

const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "keygen", "link", "meta", "source", "track", "wbr",
];

/// Rails' `TagBuilder::VOID_ELEMENTS` — elements that never take
/// content, so they render with no closing tag.
fn is_void_element(name: &str) -> bool {
    VOID_ELEMENTS.contains(&name)
}

fn emit_open_dynamic_builder_tag(name_expr: Expr, opts: &[(Expr, Expr)], ctx: &ViewCtx) -> Expr {
    let mut parts: Vec<InterpPart> = vec![
        InterpPart::Text { value: "<".to_string() },
        InterpPart::Expr { expr: name_expr },
    ];
    let rewritten: Vec<(Expr, Expr)> = opts
        .iter()
        .map(|(k, v)| {
            if matches!(&*k.node, ExprNode::KeywordSplat { .. }) {
                (k.clone(), rewrite_helpers_in_expr(v, ctx))
            } else {
                (k.clone(), rewrite_helpers_in_expr(&simplify_opts_value(k, v), ctx))
            }
        })
        .collect();
    super::attr_parts::append_attr_parts(&mut parts, &rewritten);
    parts.push(InterpPart::Text { value: ">".to_string() });
    accumulator_append_call(
        Expr::new(Span::synthetic(), ExprNode::StringInterp { parts }),
        ctx,
    )
}

/// Build the opening `<element ...attrs...>` tag for the dynamic tag
/// builder as one accumulator append.
///
/// Attributes go through `append_attr_parts` — the ONE renderer that
/// already carries Rails' `tag_options` rules: `data:`/`aria:` hashes
/// flatten to `data-turbo-confirm="…"`, boolean attributes render by
/// presence, nil omits, and a non-literal `data:` defers to the
/// runtime `render_attrs`. This built its own loop until now, and the
/// loop knew none of that: a Hash value fell to its runtime catch-all
/// and rendered as a truthiness-guarded BARE attribute, so campfire's
/// `tag.details class: …, data: { controller: "popup", … }` opened
/// forty message menus as `<details class="position-relative" data>`
/// where Rails writes four `data-*` pairs. Values are helper-rewritten
/// first, which the old loop did only on the branch it guarded.
fn emit_open_builder_tag(element: &str, opts: &[(Expr, Expr)], ctx: &ViewCtx) -> Expr {
    let mut parts: Vec<InterpPart> = Vec::new();
    parts.push(InterpPart::Text { value: format!("<{element}") });
    let rewritten: Vec<(Expr, Expr)> = opts
        .iter()
        .map(|(k, v)| {
            if matches!(&*k.node, ExprNode::KeywordSplat { .. }) {
                (k.clone(), rewrite_helpers_in_expr(v, ctx))
            } else {
                (k.clone(), rewrite_helpers_in_expr(&simplify_opts_value(k, v), ctx))
            }
        })
        .collect();
    super::attr_parts::append_attr_parts(&mut parts, &rewritten);
    parts.push(InterpPart::Text { value: ">".to_string() });
    accumulator_append_call(
        Expr::new(Span::synthetic(), ExprNode::StringInterp { parts }),
        ctx,
    )
}

/// Resolve a `url:` value to a callable action expression. A bare route
/// helper (`login_path` — a no-receiver `*_path`/`*_url` Send) becomes
/// `RouteHelpers.login_path(args)`; anything else (a String literal, an
/// already-qualified call) passes through unchanged.
fn route_helperize(url: Expr, route_helpers: &impl Fn() -> Expr, ctx: &ViewCtx) -> Expr {
    if let ExprNode::Send { recv: None, method, args, block: None, .. } = &*url.node {
        let m = method.as_str();
        // A view local variable (`type_path`) or app helper (`memory_tab_path`)
        // shadows `RouteHelpers` for `*_path`/`*_url`: leave it for normal
        // local / helper resolution, while letting record locals (`url: comment`,
        // `url: new_message`) fall through to the record-path resolver below.
        let is_route_name = m.ends_with("_path") || m.ends_with("_url");
        let known_drawn_route = ctx.route_helper_names.is_empty()
            || ctx.route_helper_names.contains(m)
            || m.strip_suffix("_url")
                .is_some_and(|stem| ctx.route_helper_names.contains(&format!("{stem}_path")));
        if is_route_name
            && !ctx.model_singulars.contains(m)
            && !ctx.ivar_models.contains_key(m)
            && ((args.is_empty()
                && (ctx.locals.iter().any(|l| l == m)
                    || ctx.assigned_locals.iter().any(|l| l == m)))
                || ctx.app_helper_names.contains(m)
                || !known_drawn_route)
        {
            return rewrite_helpers_in_expr(&url, ctx);
        }
        // A record local in segment position projects to its id, the
        // same `rewrite_path_arg` every other url-position helper call
        // goes through. `form_with model: @bot, url: account_bot_path(@bot)`
        // handed the whole record to a helper typed `(Integer id)`:
        // CRuby interpolated its inspect into the action, spinel raised
        // `no implicit conversion of User into Integer` — campfire's
        // bot edit page.
        let (seg_args, trailing_query) =
            super::helpers::split_route_helper_query_arg(m, args, ctx);
        let route_args = super::helpers::rewrite_path_args(m, seg_args, ctx);
        if m.ends_with("_path") {
            let base = send(Some(route_helpers()), m, route_args, None, true);
            return match trailing_query {
                Some(extra) => send(
                    Some(base),
                    "+",
                    vec![send(
                        Some(route_helpers()),
                        "query_suffix",
                        vec![super::helpers::route_query_suffix_arg(extra, ctx)],
                        None,
                        true,
                    )],
                    None,
                    false,
                ),
                None => base,
            };
        }
        // `_url` absolute variants: RouteHelpers only generates `_path`
        // functions — the shared absolute-interp grounding (lobsters'
        // keybase form posts to `keybase_proofs_url`).
        if let Some(stem) = m.strip_suffix("_url") {
            let base = super::absolute_url_interp(stem, route_args);
            return match trailing_query {
                Some(extra) => send(
                    Some(base),
                    "+",
                    vec![send(
                        Some(route_helpers()),
                        "query_suffix",
                        vec![super::helpers::route_query_suffix_arg(extra, ctx)],
                        None,
                        true,
                    )],
                    None,
                    false,
                ),
                None => base,
            };
        }
    }
    // A bare local/ivar `url:` naming a KNOWN MODEL is Rails'
    // polymorphic-record form (`form_with url: comment`), and its
    // action resolves at COMPILE time — `url_for(record)` semantics:
    // member path when persisted, collection path when new (the `url:`
    // form keeps POST either way; only `model:` derives PATCH). The
    // record rides WHOLE into the member helper so a custom `to_param`
    // (lobsters' Comment#short_id) shapes the segment exactly as Rails
    // does. This is the typed replacement for the runtime `url_for`
    // fallback below, whose `is_a?`-dispatch body is CRuby-overlay-only
    // and refuses under spinel AOT.
    let bare_name: Option<&str> = match &*url.node {
        ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() => {
            Some(method.as_str())
        }
        ExprNode::Var { name, .. } | ExprNode::Ivar { name } => Some(name.as_str()),
        _ => None,
    };
    // The record's MODEL, not the binding's name. `model_singulars` alone
    // asks whether the identifier happens to be spelled like a model, which
    // holds for `form_with url: comment` and fails for any binding named
    // anything else — lobsters' `url: new_message` is a partial local holding
    // a `Message`, so the name misses, the record falls through to the runtime
    // `url_for` below, and that fallback is CRuby-overlay-only: under spinel
    // AOT the record reaches a `(String) -> String` signature and the C
    // compiler reinterprets the struct pointer as a char pointer, which is a
    // silent wrong-output miscompile rather than a refusal.
    //
    // `ivar_models` is the analyzer's name → model map, already consulted by
    // the sibling `model:` option through `record_model_name` (which is why
    // that same form names its fields `message[...]` correctly). Consulting it
    // here too keeps one source of truth for "is this binding a record, and of
    // what model" and makes the `url:` arm agree with the `model:` arm.
    if let Some(name) = bare_name {
        let model = if ctx.model_singulars.contains(name) {
            Some(name.to_string())
        } else {
            ctx.ivar_models.get(name).cloned()
        };
        if let Some(name) = model.as_deref() {
            let plural = crate::naming::pluralize_snake(name);
            // The `:id` SEGMENT, not the record. A member helper takes the
            // param Rails would interpolate — `to_param` for a model that
            // overrides it, `id` otherwise — which is what the two sibling
            // arms (the scoped-record form and `model:`) already pass, and
            // what the generated helper is typed for: `message_path` is
            // `(String id) -> String`. Handing it the whole record is the
            // same struct-pointer-as-char-pointer miscompile this arm was
            // reached to avoid, just one call deeper.
            //
            // Keyed on the resolved MODEL rather than the binding name for
            // the same reason the arm is entered that way: `new_message`
            // holds a Message, and Message defines `to_param` (short_id), so
            // a name-keyed lookup would miss the override and pass an
            // Integer `id` into a String param.
            let member_arg = if ctx.slug_models.contains(name) {
                send(Some(url.clone()), "to_param", Vec::new(), None, false)
            } else {
                send(Some(url.clone()), "id", Vec::new(), None, false)
            };
            let member =
                super::member_path_call(ctx, &format!("{name}_path"), member_arg);
            let collection_helper = format!("{}_path", crate::lower::routes::collection_name(name, &plural));
            let collection = super::route_helpers_call(&collection_helper, Vec::new());
            let has_member = ctx.route_helper_names.is_empty()
                || ctx.route_helper_names.contains(&format!("{name}_path"));
            let has_collection = ctx.route_helper_names.is_empty()
                || ctx.route_helper_names.contains(&collection_helper);
            return match (has_member, has_collection) {
                (true, false) => member,
                (false, true) => collection,
                _ => Expr::new(
                    url.span,
                    ExprNode::If {
                        cond: send(Some(url.clone()), "persisted?", Vec::new(), None, false),
                        then_branch: member,
                        else_branch: collection,
                    },
                ),
            };
        }
    }
    // Any other bare local/ivar defers to the runtime's url_for
    // (strings pass through unchanged there; record resolution via
    // class table + persistence is the CRuby overlay's job).
    let is_bareword = matches!(
        &*url.node,
        ExprNode::Send { recv: None, args, block: None, .. } if args.is_empty()
    );
    if is_bareword || matches!(&*url.node, ExprNode::Var { .. } | ExprNode::Ivar { .. }) {
        let span = url.span;
        return Expr::new(
            span,
            ExprNode::Send {
                recv: Some(Expr::new(
                    span,
                    ExprNode::Const {
                        path: vec![
                            crate::ident::Symbol::from("ActionView"),
                            crate::ident::Symbol::from("ViewHelpers"),
                        ],
                    },
                )),
                method: crate::ident::Symbol::from("url_for"),
                args: vec![url],
                block: None,
                parenthesized: true,
            },
        );
    }
    url
}

fn classify_form_with_components(
    args: &[Expr],
    ctx: &ViewCtx,
    record: &str,
) -> Option<FormWithComponents> {
    let mut model_expr: Option<Expr> = None;
    let mut url_expr: Option<Expr> = None;
    let mut method_expr: Option<Expr> = None;
    let mut namespace: Option<String> = None;
    let mut namespace_expr: Option<Expr> = None;
    let mut scope: Option<String> = None;
    let mut opts_entries: Vec<(Expr, Expr)> = Vec::new();

    for arg in args {
        if let ExprNode::Hash { entries, .. } = &*arg.node {
            for (k, v) in entries {
                if let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node {
                    match key.as_str() {
                        "model" => {
                            model_expr = Some(v.clone());
                            continue;
                        }
                        // `url:` is the non-resource action target — kept
                        // out of opts.
                        "url" => {
                            url_expr = Some(v.clone());
                            continue;
                        }
                        // `method:` steers the form verb (feeds the
                        // `_method` override + `form.submit` default text).
                        // It is NOT an HTML attribute — left in opts it
                        // rendered a second literal `method="..."` attr on
                        // top of the builder's own, and a Symbol value
                        // (`method: :post`) crashed html_escape under AOT.
                        // Captured here so every return branch consumes it.
                        "method" => {
                            method_expr = Some(v.clone());
                            continue;
                        }
                        // `scope:` is form_with's field-name prefix option,
                        // not an HTML attribute — left in opts it rendered
                        // a bogus `scope="…"` attr (keybase's
                        // `scope: :keybase_proof`) whose Symbol value
                        // crashed html_escape. A form with no model takes
                        // it as the prefix (`filter[job_class_name]`); a
                        // model form still names its fields after the model.
                        "scope" => {
                            scope = str_or_sym_literal(v);
                            continue;
                        }
                        // form_with's generated-id prefix option, not an
                        // HTML attribute — left in opts it rendered a
                        // bogus namespace="…" attr on /settings. Captured
                        // as the id prefix: Rails ids every field in a
                        // namespaced form `<namespace>_<object>_<field>`
                        // (`edit_user_user_username`) while field NAMES
                        // stay un-prefixed (`user[username]`).
                        "namespace" => {
                            if let Some(ns) = str_or_sym_literal(v) {
                                namespace = Some(ns);
                            } else if ctx.form_with_entry {
                                namespace_expr = Some(rewrite_helpers_in_expr(v, ctx));
                            }
                            continue;
                        }
                        _ => {}
                    }
                }
                opts_entries.push((k.clone(), v.clone()));
            }
        }
    }

    if let Some(method) = tag_option(&opts_entries, "method") {
        method_expr = Some(method);
    }
    // form_with's POST default when no explicit `method:` was given.
    let default_post = || lit_sym(Symbol::from("post"));

    let route_helpers = || {
        Expr::new(
            Span::synthetic(),
            ExprNode::Const { path: vec![Symbol::from("RouteHelpers")] },
        )
    };

    // `form_with url: login_path do |form|` — a non-resource form. No model
    // prefix (fields name bare), action is the given URL (a bare route
    // helper resolves to `RouteHelpers.<x>`), method POST (form_with's
    // default). The record placeholder is nil — non-model fields read no
    // attributes (`field_value_read` returns nil for an empty model_name).
    let model = match model_expr {
        Some(m) => m,
        None => {
            let url = url_expr?;
            return Some(FormWithComponents {
                model: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }),
                model_name: scope.clone().unwrap_or_default(),
                action: route_helperize(url, &route_helpers, ctx),
                method: method_expr.clone().unwrap_or_else(default_post),
                opts_entries,
                id_prefix: namespace.clone().unwrap_or_default(),
                id_prefix_expr: namespace_expr.clone(),
            });
        }
    };

    if let Some((nested_model, nested_name, nested_action, persisted)) =
        nested_resource_form(&model, &route_helpers, record, ctx)
    {
        let method = method_expr.clone().unwrap_or_else(|| match persisted {
            Some(cond) => Expr::new(
                Span::synthetic(),
                ExprNode::If { cond, then_branch: lit_sym(Symbol::from("patch")), else_branch: lit_sym(Symbol::from("post")) },
            ),
            None => default_post(),
        });
        return Some(FormWithComponents {
            model: nested_model,
            model_name: scope.clone().unwrap_or(nested_name),
            // Not the nested route when `url:` is given: Rails' form_with takes the url first. A `nil` is `url ||=`'s
            // fallback; a Hash `url:` keeps the nested route, which `route_helperize` does not resolve (the plain form's gap).
            action: match &url_expr {
                Some(url) if !matches!(&*url.node, ExprNode::Lit { value: Literal::Nil } | ExprNode::Hash { .. }) => {
                    route_helperize(url.clone(), &route_helpers, ctx)
                }
                _ => nested_action,
            },
            method,
            opts_entries,
            id_prefix: namespace.clone().unwrap_or_default(),
            id_prefix_expr: namespace_expr.clone(),
        });
    }

    // `model: [:mod, tag]` — Rails' scope-prefix array (namespace
    // symbol(s) + record). The record is the model for fields and
    // persistence; the symbols only prefix the route helper
    // (`mod_tag_path`/`mod_tags_path`). Left unrecognized, the WHOLE
    // array flowed into the plain-record machinery: `[:mod, tag]
    // .persisted?`, `[:mod, tag].id`, and (with the namespaced view
    // dir) a literal slash in the helper name — three refusals from
    // one hole, found on the lobsters mod forms.
    let scoped = scoped_record_form(&model, ctx);
    // Not left to the plain record below: it would ask the list itself for `persisted?` and `id`.
    if scoped.is_none() && matches!(&*model.node, ExprNode::Array { .. }) {
        crate::emit::diagnostics::push(crate::diagnostic::Diagnostic::unsupported(
            model.span,
            None,
            "form record list",
            "a form whose record is a list with an element of no known model: each names a segment of the form's URL",
        ));
    }
    if let Some((record, record_singular, scope_prefix)) = scoped {
        let record_plural = crate::naming::pluralize_snake(&record_singular);
        let member_name = format!("{scope_prefix}_{record_singular}_path");
        let collection_name = format!(
            "{scope_prefix}_{}_path",
            crate::lower::routes::collection_name(&record_singular, &record_plural)
        );
        let persisted =
            send(Some(record.clone()), "persisted?", Vec::new(), None, false);
        let member_arg = if ctx.slug_models.contains(record_singular.as_str()) {
            send(Some(record.clone()), "to_param", Vec::new(), None, false)
        } else {
            send(Some(record.clone()), "id", Vec::new(), None, false)
        };
        let member_path = super::member_path_call(ctx, &member_name, member_arg.clone());
        let collection_path =
            send(Some(route_helpers()), &collection_name, Vec::new(), None, false);
        let has_member = ctx.route_helper_names.is_empty()
            || ctx.route_helper_names.contains(&member_name);
        let has_collection = ctx.route_helper_names.is_empty()
            || ctx.route_helper_names.contains(&collection_name);
        let action = match (has_member, has_collection) {
            (true, false) => member_path,
            (false, true) => collection_path,
            _ => Expr::new(
                Span::synthetic(),
                ExprNode::If {
                    cond: persisted.clone(),
                    then_branch: member_path,
                    else_branch: collection_path,
                },
            ),
        };
        let action = sti_action(ctx, &record, &record_singular, &persisted, &member_arg, action, (&format!("{scope_prefix}_"), &[]));
        let method = method_expr.clone().unwrap_or_else(|| {
            Expr::new(
                Span::synthetic(),
                ExprNode::If {
                    cond: persisted,
                    then_branch: lit_sym(Symbol::from("patch")),
                    else_branch: lit_sym(Symbol::from("post")),
                },
            )
        });
        return Some(FormWithComponents {
            model: record,
            model_name: scope.clone().unwrap_or(record_singular),
            action,
            method,
            opts_entries,
            id_prefix: namespace.clone().unwrap_or_default(),
            id_prefix_expr: namespace_expr.clone(),
        });
    }

    // Namespaced view dirs (`mod/tags`) carry their namespace with a
    // slash; helper names join with underscores (`mod_tags_path`, never
    // `mod/tag_path` — which reads as division in the emitted Ruby).
    let plural_owned = ctx.resource_dir.replace('/', "_");
    let mut plural_owned = plural_owned;
    // Rails derives a `form_with model:` action from the RECORD's class
    // (`polymorphic_path`), not from the view's directory. The directory
    // is a stand-in that holds while a form lives under its own resource's
    // views, and parts ways as soon as it doesn't — campfire's
    // `rooms/layouts/_form` takes a `room` and emitted
    // `rooms_layout_path`, which no route table has.
    //
    // The ROUTE TABLE is the oracle, not a model registry: prefer the
    // record-derived pair when the routes actually name it, otherwise keep
    // the directory-derived pair (including for the empty helper set that
    // test harnesses without routes carry, where neither can be checked).
    //
    // The record's CLASS when the analyzer typed it, else its local's
    // name. Not only when the directory's pair is missing: users/show's
    // `form_with model: @mod_note` posts to `mod_notes_path` in Rails,
    // and the directory's `user_path` exists too.
    // Then the analyzer's model for the view ivar (`@users` recorded as User where the binding's own type is a collection).
    let typed_full = match model.ty.as_ref().map(crate::ty::Ty::peel_nilable) {
        Some(crate::ty::Ty::Class { id, .. }) => Some(id.0.as_str().to_string()),
        _ => None,
    }
    .or_else(|| record_local_name(&model).and_then(|name| ctx.ivar_models.get(&name).cloned()));
    let typed_class = typed_full.as_deref().map(|full| last_segment(full).to_string());
    // The record's local's name is the fallback route. A typed record
    // takes it only when the directory names no route and its class IS
    // that local's model: campfire's `rooms/layouts/_form` is handed a
    // `Rooms::Open < Room` as `room`, and neither `opens_path` nor
    // `rooms_layouts_path` is a route where `rooms_path` is, while
    // `rooms/directs/new`'s `Rooms::Direct` keeps its directory's
    // `rooms_directs_path`. A `Post` handed as `user` posting to
    // `users_path` would be silently wrong where the unrouted `posts_path`
    // fails loudly. An untyped record has only its name to go by, and it
    // wins over the directory as it always has (`posts/_form` handed a
    // `user` posts to `users_path`); the partial's own emission, which
    // serves every render, types campfire's `room` as nothing.
    let known = |n: &str| ctx.route_helper_names.contains(&format!("{n}_path"));
    let directory_known = known(&plural_owned) || known(&singularize(&plural_owned));
    let by_local = record_local_name(&model)
        .map(|local| strip_yield_local_prefix(&local).to_string())
        .filter(|local| match typed_full.as_deref() {
            None => true,
            Some(full) => !directory_known && {
                let local = singularize(&snake_case(local));
                ctx.model_lineage.get(full).is_some_and(|lineage| lineage.contains(&local))
            },
        });
    for name in typed_class.clone().into_iter().chain(by_local) {
        let rec_singular = singularize(&snake_case(&name));
        let rec_plural = crate::naming::pluralize_snake(&rec_singular);
        // The class naming the directory proves nothing when the directory
        // is no route (`opens/_form` handed a `Rooms::Open` `room`): the
        // local still gets its look.
        if rec_plural == plural_owned {
            continue;
        }
        if known(&rec_plural) || known(&rec_singular) {
            plural_owned = rec_plural;
            break;
        }
    }
    let plural = plural_owned.as_str();
    let singular = singularize(plural);

    // `form_with model: @edit_user, url: settings_path` — an explicit
    // `url:` beside `model:` overrides the resource-convention action
    // (Rails consults url first; lobsters' settings form has no
    // `setting_path` route for the convention to name). Fields still
    // name under the model. Method: an explicit `method:` opt wins;
    // else, for a record the view knows is a model, Rails' own
    // `persisted? ? :patch : :post` (url: does not change the verb, so
    // campfire's message edit form PATCHes); else form_with's POST.
    if let Some(url) = url_expr {
        let method = method_expr.clone().unwrap_or_else(|| {
            if is_known_model_record(&model, ctx) {
                Expr::new(
                    Span::synthetic(),
                    ExprNode::If {
                        cond: send(Some(model.clone()), "persisted?", Vec::new(), None, false),
                        then_branch: lit_sym(Symbol::from("patch")),
                        else_branch: lit_sym(Symbol::from("post")),
                    },
                )
            } else {
                default_post()
            }
        });
        return Some(FormWithComponents {
            model_name: scope.clone().unwrap_or_else(|| record_model_name(&model, ctx, &singular)),
            model,
            action: route_helperize(url, &route_helpers, ctx),
            method,
            opts_entries,
            id_prefix: namespace.clone().unwrap_or_default(),
            id_prefix_expr: namespace_expr.clone(),
        });
    }

    // record.persisted?
    let persisted = send(Some(model.clone()), "persisted?", Vec::new(), None, false);

    // RouteHelpers.<singular>_path(<member>) when persisted, else
    // RouteHelpers.<plural>_path for new records. The member is the
    // value Rails feeds the `:id` segment: `record.to_param` when the
    // model overrides it (Story→short_id, Domain→domain — a bare
    // `.id` builds `/domains/73` where the route matches the slug),
    // `record.id` otherwise. A typed scalar either way — passing the
    // record whole would widen the helper's param on strict targets
    // (go types `article_path(int64)`).
    //
    // The slug lookup keys on the RECORD's own name (`@domain` →
    // domain), not the view-directory `singular`: the two diverge when
    // a form's model is a foreign resource (users/show's `form_with
    // model: @mod_note` — directory says user, a to_param model, but
    // ModNote has no to_param and the record is what the member reads
    // from). That foreign-resource form's action helper is itself
    // directory-derived and Rails-divergent (it renders only for
    // moderators, off-replay) — a pre-existing gap this pass leaves
    // as-was rather than turning into a compile stop.
    // The record's class when typed (`@author` holding a User), else its local's name.
    let record_name: Option<String> = typed_class
        .map(|class| singularize(&snake_case(&class)))
        .or_else(|| record_local_name(&model));
    let slug_key = record_name.as_deref().unwrap_or(singular.as_str());
    let member_arg = if ctx.slug_models.contains(slug_key) {
        send(Some(model.clone()), "to_param", Vec::new(), None, false)
    } else {
        send(Some(model.clone()), "id", Vec::new(), None, false)
    };
    let member_path =
        super::member_path_call(ctx, &format!("{singular}_path"), member_arg.clone());
    let collection_helper = format!("{}_path", crate::lower::routes::collection_name(&singular, plural));
    let collection_path = send(
        Some(route_helpers()),
        &collection_helper,
        Vec::new(),
        None,
        false,
    );
    // Emit only the arms whose route helper EXISTS (domains has a
    // member route but no collection; an unconditional ternary calls
    // an undefined RouteHelpers method). An empty helper set (test
    // harnesses without routes) keeps both arms. A one-armed form is
    // Rails-honest: submitting the missing arm's case would be a
    // routing error there too.
    let has_member = ctx.route_helper_names.is_empty()
        || ctx.route_helper_names.contains(&format!("{singular}_path"));
    let has_collection = ctx.route_helper_names.is_empty()
        || ctx.route_helper_names.contains(&collection_helper);
    let action = match (has_member, has_collection) {
        (true, false) => member_path,
        (false, true) => collection_path,
        _ => Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: persisted.clone(),
                then_branch: member_path,
                else_branch: collection_path,
            },
        ),
    };
    let action = sti_action(ctx, &model, &singular, &persisted, &member_arg, action, ("", &[]));
    // An explicit `method:` wins (Rails honors it verbatim); otherwise
    // the resource convention — PATCH for a persisted record, POST for a
    // new one. Feeds both the `<form>`'s `_method` override and
    // `form.submit`'s default text.
    let method = method_expr.unwrap_or_else(|| {
        Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: persisted,
                then_branch: lit_sym(Symbol::from("patch")),
                else_branch: lit_sym(Symbol::from("post")),
            },
        )
    });

    Some(FormWithComponents {
        model_name: scope.unwrap_or_else(|| record_model_name(&model, ctx, &singular)),
        model,
        action,
        method,
        opts_entries,
        id_prefix: namespace.unwrap_or_default(),
        id_prefix_expr: namespace_expr,
    })
}

/// Rails routes `form_with model: record` through the record's CLASS
/// (`polymorphic_path`): a new `Rooms::Open` posts to `rooms_opens_path`,
/// a persisted one to `rooms_open_path(id)`. A record typed as the
/// subclass takes its routes directly; one typed as an STI base asks
/// `dom_prefix` at run time, one arm per subclass the routes declare,
/// the base action last (as `tag_builder` does for `link_to [:edit, @room]`).
/// `under` is what a list names ahead of the record: the start of the helper's name, and the parents' keys.
fn sti_action(ctx: &ViewCtx, record: &Expr, singular: &str, persisted: &Expr, member_arg: &Expr, base: Expr, under: (&str, &[Expr])) -> Expr {
    let (prefix, keys) = under;
    let has = |n: &str| ctx.route_helper_names.contains(n);
    let arm = |stem: &str| {
        let member_name = format!("{prefix}{stem}_path");
        let collection_name = format!("{prefix}{}_path", crate::lower::routes::collection_name(stem, &crate::naming::pluralize_snake(stem)));
        let member = has(&member_name).then(|| {
            if keys.is_empty() {
                super::member_path_call(ctx, &member_name, member_arg.clone())
            } else {
                super::route_helpers_call(&member_name, keys.iter().cloned().chain([member_arg.clone()]).collect())
            }
        });
        let collection = has(&collection_name).then(|| super::route_helpers_call(&collection_name, keys.to_vec()));
        match (member, collection) {
            (Some(m), Some(c)) => Some(Expr::new(Span::synthetic(), ExprNode::If { cond: persisted.clone(), then_branch: m, else_branch: c })),
            (m, c) => m.or(c),
        }
    };
    if let Some(crate::ty::Ty::Class { id, .. }) = record.ty.as_ref().map(crate::ty::Ty::peel_nilable) {
        let stem = crate::lower::tag_builder::class_route_stem(id.0.as_str());
        if stem != singular && ctx.sti_route_stems.values().any(|stems| stems.contains(&stem)) {
            return arm(&stem).unwrap_or(base);
        }
    }
    let Some(stems) = ctx.sti_route_stems.get(singular) else { return base };
    let mut dispatch = base;
    for stem in stems.iter().rev() {
        let Some(arm) = arm(stem) else { continue };
        let prefix = send(Some(record.clone()), "dom_prefix", Vec::new(), None, true);
        let cond = send(Some(prefix), "==", vec![lit_str(stem.clone())], None, false);
        dispatch = Expr::new(Span::synthetic(), ExprNode::If { cond, then_branch: arm, else_branch: dispatch });
    }
    dispatch
}

/// The typed record class used for metadata, independent of its field prefix.
pub(super) fn form_model_class(model: &Expr, parameter: &str, ctx: &ViewCtx) -> Option<String> {
    if let Some(crate::ty::Ty::Class { id, .. }) = model.ty.as_ref().map(crate::ty::Ty::peel_nilable) {
        return Some(id.0.as_str().to_owned());
    }
    if let ExprNode::Send { recv: Some(recv), method, .. } = &*model.node {
        if method.as_str() == "new" {
            if let ExprNode::Const { path } = &*recv.node {
                return Some(path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("::"));
            }
        }
    }
    let name = match &*model.node {
        ExprNode::Var { name, .. } | ExprNode::Ivar { name } => Some(name.as_str()),
        _ => None,
    };
    name.and_then(|name| ctx.record_classes.get(name).cloned())
        .or_else(|| ctx.i18n.model_class(parameter).map(str::to_owned))
}

/// The form's object name — what Rails calls `param_key`. Rails names
/// fields after the RECORD's model (`user[username]` for a User), never
/// after the view directory; the two agree for a conventional resource
/// form and diverge whenever the ivar's name isn't the model's
/// (lobsters' `form_with model: @edit_user` under `settings/`, which
/// Rails names `user[...]`). Consults the analyzer's ivar types and
/// falls back to the directory singular when the record's type isn't a
/// known model — that fallback is the whole pre-existing behavior, so an
/// untyped record is no worse off than before.
/// The model expression is a record of a model the view's ivar-type map
/// knows (an ivar, local or bare reader), so `persisted?` is defined on
/// it. A constructed `X.new` is never persisted and form objects aren't
/// known models, so both keep the POST default.
pub(super) fn is_known_model_record(model: &Expr, ctx: &ViewCtx) -> bool {
    let name = match &*model.node {
        ExprNode::Var { name, .. } | ExprNode::Ivar { name } => name.as_str(),
        ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() => {
            method.as_str()
        }
        _ => return false,
    };
    // The expression's own type first: a local can share a name with a model ivar and hold a form object.
    if let Some(crate::ty::Ty::Class { id, .. }) = model.ty.as_ref().map(crate::ty::Ty::peel_nilable) {
        // An STI subclass is a library class, so its own key is not among the models'.
        let stem = crate::lower::tag_builder::class_route_stem(id.0.as_str());
        return ctx.model_param_keys.get(id.0.as_str()).is_some_and(|key| ctx.model_singulars.contains(key))
            || ctx.sti_route_stems.values().any(|stems| stems.contains(&stem));
    }
    // Not every typed ivar: a form object (`SearchForm`) has no `persisted?`, and keeps POST as in Rails.
    ctx.ivar_models.get(name).is_some_and(|key| ctx.model_singulars.contains(key))
}

fn record_model_name(model: &Expr, ctx: &ViewCtx, fallback: &str) -> String {
    // `model: Message.new` — a record CONSTRUCTED in the form call,
    // which is what a form for a not-yet-persisted resource looks like
    // when it lives in a HELPER rather than beside its controller.
    // campfire's composer is that shape (`form_with model: Message.new,
    // url: room_messages_path(room)` in `MessagesHelper`), and it has
    // no ivar for the ivar-type map to answer about — so the fallback
    // named every field after the VIEW that reached the helper and the
    // composer posted `rooms_show[body]` where Rails posts
    // `message[body]`. The class is right there in the expression;
    // Rails' default `param_key` underscores the complete class name,
    // joining namespace segments with underscores too.
    if let ExprNode::Send { recv: Some(recv), method, .. } = &*model.node {
        if method.as_str() == "new" {
            if let ExprNode::Const { path } = &*recv.node {
                let name = path.iter().map(|part| part.as_str()).filter(|part| !part.is_empty()).collect::<Vec<_>>().join("::");
                return ctx.model_param_keys.get(&name).cloned().unwrap_or_else(|| crate::naming::model_param_key(&name));
            }
        }
    }
    // A view's own local (`<% comment = article.comments.first %>`) is in no ivar map: its type names the model too.
    let typed = match model.ty.as_ref().map(|t| t.peel_nilable()) {
        Some(crate::ty::Ty::Class { id, .. }) => ctx.model_param_keys.get(id.0.as_str()).cloned(),
        _ => None,
    };
    let name = match &*model.node {
        ExprNode::Var { name, .. } | ExprNode::Ivar { name } => name.as_str(),
        ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() => {
            method.as_str()
        }
        // `model: @owner.things.first`: a wrong name here posts the fields under another model's.
        _ => return typed.unwrap_or_else(|| fallback.to_string()),
    };
    ctx.ivar_models
        .get(name)
        .cloned()
        .or(typed)
        .or_else(|| {
            let bare = strip_yield_local_prefix(name);
            ctx.model_param_keys.values().find(|k| k.as_str() == bare).cloned()
        })
        .unwrap_or_else(|| fallback.to_string())
}

/// A `namespace:`/`scope:`-style option's literal value — Rails accepts
/// either a String or a Symbol there. A computed value can't prefix
/// compile-time ids, so it yields None and the option is ignored (the
/// pre-existing behavior).
pub(super) fn str_or_sym_literal(e: &Expr) -> Option<String> {
    match &*e.node {
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        _ => None,
    }
}

/// Strip synthetic `__yield<digits>_` prefixes added by `yield_partials` when
/// renaming block-captured locals (`__yield25_squad` → `squad`) so form model
/// and route inference recovers the original local name.
pub(super) fn strip_yield_local_prefix(mut name: &str) -> &str {
    while let Some(rest) = name.strip_prefix("__yield") {
        let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits > 0 && rest.as_bytes().get(digits) == Some(&b'_') && digits + 1 < rest.len() {
            name = &rest[digits + 1..];
        } else {
            break;
        }
    }
    name
}

/// Match `model: [:scope, record]` (symbol namespace prefix(es) + an
/// existing record — Rails' scoped-route form) and produce
/// `(record, record_singular, scope_prefix)` where `scope_prefix` is
/// the underscore-joined symbol chain (`[:mod, :admin]` → "mod_admin").
/// The record must be a bare local/ivar so its singular can be read
/// from the name; anything else returns None and falls through.
fn scoped_record_form(model: &Expr, ctx: &ViewCtx) -> Option<(Expr, String, String)> {
    let ExprNode::Array { elements, .. } = &*model.node else {
        return None;
    };
    if elements.len() < 2 {
        return None;
    }
    let (record, scopes) = elements.split_last()?;
    let mut prefix_parts: Vec<String> = Vec::new();
    for s in scopes {
        let ExprNode::Lit { value: Literal::Sym { value } } = &*s.node else {
            return None;
        };
        prefix_parts.push(value.as_str().to_string());
    }
    if crate::ingest::form_record_lists::held(record) {
        return None;
    }
    let record_name = match &*record.node {
        ExprNode::Var { name, .. } | ExprNode::Ivar { name } => name.as_str().to_string(),
        ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() => {
            method.as_str().to_string()
        }
        _ => return None,
    };
    // By its model: `@other` holding a Loan routes as `loan`.
    let record_singular = if is_known_model_record(record, ctx) {
        parent_model_key(record, &record_name, ctx)
    } else {
        singularize(&snake_case(strip_yield_local_prefix(&record_name)))
    };
    Some((record.clone(), record_singular, prefix_parts.join("_")))
}

/// Match `model: [parent, Class.new(...)]` (the polymorphic-array form
/// Rails uses for nested resources) and produce `(child, child_singular,
/// nested_action_expr)` where the action targets the nested collection
/// path. Returns None for any other shape so the caller falls through
/// to plain-record handling.
fn nested_resource_form(
    model: &Expr,
    route_helpers: &dyn Fn() -> Expr,
    record: &str,
    ctx: &ViewCtx,
) -> Option<(Expr, String, Expr, Option<Expr>)> {
    let ExprNode::Array { elements, .. } = &*model.node else {
        return None;
    };
    // A held element is named by its model alone, where any other local's name may tell it.
    let held = crate::ingest::form_record_lists::held;
    if elements.len() < 2 && !elements.iter().any(held) || elements.iter().any(|e| held(e) && !is_known_model_record(e, ctx)) {
        return None;
    }
    let (child, prefix) = elements.split_last()?;
    // Rails' `polymorphic_path` reads every element ahead of the record: a scope symbol (`:admin`) names a route
    // segment and takes no argument, a parent record (`article`) names one and takes its key. Not the first element
    // alone: `[:admin, article, comment]` and `[project, task, note]` route through all of them.
    let mut segments: Vec<Segment> = Vec::new();
    for element in prefix {
        match &*element.node {
            ExprNode::Lit { value: Literal::Sym { value } } => segments.push(Segment { name: value.as_str().to_string(), record: None }),
            // An ivar would have been pre-rewritten to a local.
            ExprNode::Var { name, .. } => {
                let singular = parent_model_key(element, name.as_str(), ctx);
                segments.push(Segment { name: singular, record: Some(element.clone()) });
            }
            ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() => {
                let singular = parent_model_key(element, method.as_str(), ctx);
                segments.push(Segment { name: singular, record: Some(element.clone()) });
            }
            // `@card.loan`: its model names the segment, never the method (`loan.owner` holding a Reader is `reader`).
            _ if matches!(element.ty.as_ref().map(|t| t.peel_nilable()), Some(crate::ty::Ty::Class { .. })) => {
                let singular = parent_model_key(element, "", ctx);
                segments.push(Segment { name: singular, record: Some(element.clone()) });
            }
            _ => return None,
        }
    }
    // Scope symbols alone are `scoped_record_form`'s, where the record is a name.
    let named = match &*child.node {
        ExprNode::Var { .. } => !held(child),
        ExprNode::Ivar { .. } => true,
        ExprNode::Send { recv: None, args, block: None, .. } => args.is_empty(),
        _ => false,
    };
    if segments.iter().all(|segment| segment.record.is_none()) && named {
        return None;
    }

    // `Class.new(...)`, by definition not persisted: the nested collection path with method :post.
    let constructed = match &*child.node {
        ExprNode::Send { recv: Some(child_recv), method, .. } if method.as_str() == "new" => match &*child_recv.node {
            ExprNode::Const { path } => Some(path.iter().map(|p| p.as_str()).collect::<Vec<_>>().join("::")),
            _ => None,
        },
        _ => None,
    };
    // A record of a known model (`comment`): the member path once persisted, as Rails' `polymorphic_path` picks.
    let typed = match child.ty.as_ref().map(|t| t.peel_nilable()) {
        Some(crate::ty::Ty::Class { id, .. }) if constructed.is_none() && !matches!(&*child.node, ExprNode::Send { method, .. } if method.as_str() == "new") => {
            Some(id.0.as_str().to_string())
        }
        _ => None,
    };
    let class_name = constructed.clone().or(typed)?;
    let child_singular = ctx.model_param_keys.get(&class_name).cloned().unwrap_or_else(|| crate::naming::model_param_key(&class_name));
    let child_plural = crate::naming::pluralize_snake(&child_singular);
    let child_collection = crate::lower::routes::collection_name(&child_singular, &child_plural);

    let key = |e: Expr, singular: &str| send(Some(e), if ctx.slug_models.contains(singular) { "to_param" } else { "id" }, Vec::new(), None, false);
    // Not the child again: the form binds it to `record` first, and a `comments.build` read three times builds three.
    let mut read = Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: Symbol::from(record) });
    read.ty = child.ty.clone();
    let persisted = send(Some(read.clone()), "persisted?", Vec::new(), None, false);
    let has = |name: &str| ctx.route_helper_names.contains(name);
    // RouteHelpers.<prefix>_<child>_path(parent.id, …, record.id) once persisted, else <prefix>_<children>_path(parent.id, …).
    let action_under = |kept: &[Segment]| -> (Expr, bool) {
        let prefix: String = kept.iter().map(|segment| format!("{}_", segment.name)).collect();
        let keys: Vec<Expr> = kept.iter().filter_map(|segment| Some(key(segment.record.clone()?, &segment.name))).collect();
        let (collection_name, member_name) = (format!("{prefix}{child_collection}_path"), format!("{prefix}{child_singular}_path"));
        let collection = send(Some(route_helpers()), &collection_name, keys.clone(), None, true);
        if constructed.is_some() {
            return (collection, has(&collection_name));
        }
        let record_key = key(read.clone(), &child_singular);
        let member = send(Some(route_helpers()), &member_name, keys.iter().cloned().chain([record_key.clone()]).collect(), None, true);
        // Only the arms the route table defines, as the plain record's form does.
        let action = match (has(&member_name), has(&collection_name)) {
            (true, false) => member,
            (false, true) => collection,
            _ => Expr::new(Span::synthetic(), ExprNode::If { cond: persisted.clone(), then_branch: member, else_branch: collection }),
        };
        // The record's own class picks its route.
        let action = sti_action(ctx, &read, &child_singular, &persisted, &record_key, action, (&prefix, &keys));
        (action, has(&member_name) || has(&collection_name))
    };
    let action = without_nil_parents(&segments, Vec::new(), &action_under).0;
    let persisted = constructed.is_none().then_some(persisted);
    Some((child.clone(), child_singular, action, persisted))
}

/// What one element ahead of the record adds to the route: a scope's name, or a parent's and its key.
#[derive(Clone)]
struct Segment {
    name: String,
    record: Option<Expr>,
}

/// The action under `rest`, with a route of its own for each parent that is nil: Rails drops a nil from the list before
/// it names the route.
fn without_nil_parents(rest: &[Segment], kept: Vec<Segment>, action_under: &dyn Fn(&[Segment]) -> (Expr, bool)) -> (Expr, bool) {
    let Some((next, rest)) = rest.split_first() else { return action_under(&kept) };
    let mut with = kept.clone();
    with.push(next.clone());
    let present = without_nil_parents(rest, with, action_under);
    let nilable = next.record.as_ref().filter(|parent| {
        matches!(parent.ty.as_ref(), Some(crate::ty::Ty::Union { variants }) if variants.iter().any(|v| matches!(v, crate::ty::Ty::Nil)))
    });
    let Some(parent) = nilable else { return present };
    // Not where the shorter route does not exist: Rails raises there, and so does the nil's key.
    let absent = without_nil_parents(rest, kept, action_under);
    if !absent.1 {
        return present;
    }
    let cond = send(Some(parent.clone()), "nil?", Vec::new(), None, false);
    (Expr::new(Span::synthetic(), ExprNode::If { cond, then_branch: absent.0, else_branch: present.0 }), true)
}

/// A parent record's route segment and `slug_models` key: its model's, not its local's spelling (`parent_article`
/// holding an Article routes as `article`). The analyzer's model for the binding first, then the element's type, then
/// the name, which matches the model only by convention.
fn parent_model_key(element: &Expr, name: &str, ctx: &ViewCtx) -> String {
    if let Some(model) = ctx.ivar_models.get(name) {
        return model.clone();
    }
    // Not the class's last segment: a namespaced model keeps its namespace (`Billing::Article` is `billing_article`).
    match element.ty.as_ref().map(|t| t.peel_nilable()) {
        Some(crate::ty::Ty::Class { id, .. }) => ctx
            .model_param_keys
            .get(id.0.as_str())
            .cloned()
            .unwrap_or_else(|| crate::naming::model_param_key(id.0.as_str())),
        _ => singularize(&snake_case(strip_yield_local_prefix(name))),
    }
}

/// True when the receiver is a `<x>.errors` Send — i.e. the iterable
/// of an errors-each loop. Spinel surfaces errors as `Vec<String>`,
/// which is what triggers the `full_message` rewrite below.
pub(super) fn is_errors_each(recv: &Expr) -> bool {
    matches!(
        &*recv.node,
        ExprNode::Send { method, args, block: None, .. }
            if method.as_str() == "errors" && args.is_empty()
    )
}

/// Substitute `<var>.full_message` (with no args, no block) with a bare
/// `<var>` reference, recursively through the body. Other `<var>.*`
/// projections pass through — only `full_message` is the Rails-side
/// adapter Spinel-runtime errors don't expose.
pub(super) fn rewrite_errors_each_body(body: &Expr, var_name: &str) -> Expr {
    let new_node = match &*body.node {
        ExprNode::Send {
            recv: Some(r),
            method,
            args,
            block,
            parenthesized,
        } => {
            let r_is_var = matches!(
                &*r.node,
                ExprNode::Var { name, .. } if name.as_str() == var_name
            ) || matches!(
                &*r.node,
                ExprNode::Send { recv: None, method: m, args: a, block: None, .. }
                    if m.as_str() == var_name && a.is_empty()
            );
            if r_is_var && method.as_str() == "full_message" && args.is_empty() && block.is_none() {
                return r.clone();
            }
            ExprNode::Send {
                recv: Some(rewrite_errors_each_body(r, var_name)),
                method: method.clone(),
                args: args.iter().map(|a| rewrite_errors_each_body(a, var_name)).collect(),
                block: block.as_ref().map(|b| rewrite_errors_each_body(b, var_name)),
                parenthesized: *parenthesized,
            }
        }
        ExprNode::Send { recv: None, method, args, block, parenthesized } => ExprNode::Send {
            recv: None,
            method: method.clone(),
            args: args.iter().map(|a| rewrite_errors_each_body(a, var_name)).collect(),
            block: block.as_ref().map(|b| rewrite_errors_each_body(b, var_name)),
            parenthesized: *parenthesized,
        },
        ExprNode::Hash { entries, kwargs } => ExprNode::Hash {
            entries: entries
                .iter()
                .map(|(k, v)| {
                    (
                        rewrite_errors_each_body(k, var_name),
                        rewrite_errors_each_body(v, var_name),
                    )
                })
                .collect(),
            kwargs: *kwargs,
        },
        ExprNode::Array { elements, style } => ExprNode::Array {
            elements: elements
                .iter()
                .map(|e| rewrite_errors_each_body(e, var_name))
                .collect(),
            style: *style,
        },
        ExprNode::Seq { exprs } => ExprNode::Seq {
            exprs: exprs.iter().map(|e| rewrite_errors_each_body(e, var_name)).collect(),
        },
        ExprNode::If { cond, then_branch, else_branch } => ExprNode::If {
            cond: rewrite_errors_each_body(cond, var_name),
            then_branch: rewrite_errors_each_body(then_branch, var_name),
            else_branch: rewrite_errors_each_body(else_branch, var_name),
        },
        ExprNode::StringInterp { parts } => ExprNode::StringInterp {
            parts: parts
                .iter()
                .map(|p| match p {
                    InterpPart::Expr { expr } => InterpPart::Expr {
                        expr: rewrite_errors_each_body(expr, var_name),
                    },
                    other => other.clone(),
                })
                .collect(),
        },
        ExprNode::Lambda { rest_param, extra_params, params, block_param, block_locals, body, block_style } => ExprNode::Lambda { rest_param: rest_param.clone(), extra_params: extra_params.clone(),
            params: params.clone(),
            block_param: block_param.clone(),
            block_locals: block_locals.clone(),
            body: rewrite_errors_each_body(body, var_name),
            block_style: *block_style,
        },
        ExprNode::Assign { target, value } => ExprNode::Assign {
            target: target.clone(),
            value: rewrite_errors_each_body(value, var_name),
        },
        ExprNode::BoolOp { op, surface, left, right } => ExprNode::BoolOp {
            op: *op,
            surface: *surface,
            left: rewrite_errors_each_body(left, var_name),
            right: rewrite_errors_each_body(right, var_name),
        },
        ExprNode::Apply { fun, args, block } => ExprNode::Apply {
            fun: rewrite_errors_each_body(fun, var_name),
            args: args.iter().map(|a| rewrite_errors_each_body(a, var_name)).collect(),
            block: block.as_ref().map(|b| rewrite_errors_each_body(b, var_name)),
        },
        other => other.clone(),
    };
    let mut out = Expr::new(body.span, new_node);
    // `TRY_FALLBACK_GUARD` shares its bit with `WRITTEN_EMPTY_PARENS` on Send/Hash;
    // propagate it only when the expression is a `BoolOp::And`.
    if matches!(&*body.node, ExprNode::BoolOp { op: crate::expr::BoolOpKind::And, .. }) {
        out.decisions |= body.decisions & crate::expr::TRY_FALLBACK_GUARD;
    }
    out.ty = body.ty.clone();
    out.set_hint(*body.hint());
    out
}

/// Find the `model:` kwarg in a Hash arg of a form_with call and
/// return the local name it binds to (when the value is a Var or a
/// bareword Send). Returns None for other shapes (Class.new for
/// new-records, complex expressions). Used to seed
/// `ctx.form_records` so FormBuilder method dispatch can resolve
/// attribute lookups.
/// The `builder:` a form names, when it is a class of its own.
fn custom_builder(args: &[Expr]) -> Option<Expr> {
    args.iter().find_map(|arg| {
        let ExprNode::Hash { entries, .. } = &*arg.node else { return None };
        entries.iter().find_map(|(k, v)| {
            (matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "builder")
                && matches!(&*v.node, ExprNode::Const { .. }))
            .then(|| v.clone())
        })
    })
}

/// Whether the body calls a method of the builder the form lowering does not expand, or hands the builder to a call
/// (`render_money(form)`), which may call one.
fn calls_unexpanded(body: &Expr, form_param: &str, overridden: &crate::det::HashSet<String>) -> bool {
    let mut found = false;
    fn walk(e: &Expr, form_param: &str, overridden: &crate::det::HashSet<String>, found: &mut bool) {
        let is_form = |e: &Expr| matches!(&*e.node, ExprNode::Var { name, .. } if name.as_str() == form_param);
        // A render's locals hash (`render "x", f: form`) hands the builder too, which a partial of an overriding builder takes.
        let hands = |e: &Expr| {
            is_form(e)
                || (!overridden.is_empty()
                    && matches!(&*e.node, ExprNode::Hash { entries, .. } if entries.iter().any(|(_, v)| is_form(v))))
        };
        if let ExprNode::Send { recv, method, args, .. } = &*e.node
            && (recv.as_ref().is_some_and(|r| is_form(r))
                && method.as_str() != "object"
                && method.as_str() != "object_name"
                && (method.as_str() != "field_id" || overridden.contains("field_id"))
                && (method.as_str() != "index" || overridden.contains("index"))
                && (crate::lower::classify_form_builder_method(method.as_str()).is_none() || overridden.contains(method.as_str()))
                || args.iter().any(hands))
        {
            *found = true;
        }
        e.node.for_each_child(&mut |c| walk(c, form_param, overridden, found));
    }
    walk(body, form_param, overridden, &mut found);
    found
}

/// Each copy of `record` in `e` as a read of the local `held` it is in. Not a call the template writes again, which
/// stands at another place.
fn read_held(e: &mut Expr, record: &Expr, held: &Expr) {
    if e.span == record.span && e.node == record.node {
        *e = held.clone();
        return;
    }
    e.node.for_each_child_mut(&mut |c| read_held(c, record, held));
}

fn find_kwarg_local_name(args: &[Expr]) -> Option<String> {
    for arg in args {
        let ExprNode::Hash { entries, .. } = &*arg.node else {
            continue;
        };
        for (k, v) in entries {
            let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else {
                continue;
            };
            if key.as_str() != "model" {
                continue;
            }
            return match &*v.node {
                ExprNode::Var { name, .. } => Some(name.as_str().to_string()),
                ExprNode::Send {
                    recv: None,
                    method,
                    args,
                    block: None,
                    ..
                } if args.is_empty() => Some(method.as_str().to_string()),
                _ => None,
            };
        }
    }
    None
}


/// True when `expr` writes to the ERB accumulator (`<acc> << ...`), distinguishing
/// template blocks from bare single-expression Ruby blocks.
fn expr_writes_accumulator(expr: &Expr, acc: &str) -> bool {
    if let ExprNode::Send { recv: Some(r), method, .. } = &*expr.node
        && method.as_str() == "<<"
        && matches!(&*r.node, ExprNode::Var { name, .. } if name.as_str() == acc)
    {
        return true;
    }
    let mut found = false;
    expr.node.for_each_child(&mut |c| {
        if !found && expr_writes_accumulator(c, acc) {
            found = true;
        }
    });
    found
}

/// True when `expr` still reads `form_param` as a `Var` or bare 0-arg `Send`
/// (not shadowed by a nested lambda parameter of the same name).
pub(super) fn expr_references_form_param(expr: &Expr, form_param: &str) -> bool {
    if form_param_ref_name(expr) == Some(form_param) {
        return true;
    }
    if let ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, .. } = &*expr.node {
        let shadows = params.iter().any(|p| p.as_str() == form_param)
            || rest_param.as_ref().is_some_and(|p| p.as_str() == form_param)
            || extra_params.iter().any(|p| p.name.as_str() == form_param)
            || block_param.as_ref().is_some_and(|p| p.as_str() == form_param)
            || block_locals.iter().any(|p| p.as_str() == form_param);
        if shadows {
            return false;
        }
    }
    let mut found = false;
    expr.node.for_each_child(&mut |c| {
        if !found && expr_references_form_param(c, form_param) {
            found = true;
        }
    });
    found
}

/// Replace `<form_param>.object` reads with the record local (`f.object` →
/// `f_record`) and `<form_param>.object_name` reads with the model name
/// literal (`f.object_name` → `"connector"`). Runs over the form block body
/// before the walk; every other `f.<method>` stays for macro-inline dispatch.
pub(super) fn rewrite_form_object_reads(
    body: &Expr,
    form_param: &str,
    record_var: &Symbol,
    model_name: &str,
) -> Expr {
    fn walk(e: &Expr, form_param: &str, record_var: &Symbol, model_name: &str) -> Expr {
        if let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*e.node
            && args.is_empty()
            && form_param_ref_name(r).is_some_and(|n| n == form_param)
        {
            if method.as_str() == "object" {
                return Expr::new(
                    e.span,
                    ExprNode::Var { id: crate::ident::VarId(0), name: record_var.clone() },
                );
            }
            if method.as_str() == "object_name" && !model_name.is_empty() {
                let name = Expr::new(e.span, ExprNode::Lit { value: Literal::Str { value: model_name.to_string() } });
                if !super::form_builder::named_when_run(model_name) {
                    return name;
                }
                // Not the literal: written into the page as one, it would go unescaped with what is put in it.
                return Expr {
                    ty: Some(crate::ty::Ty::Str),
                    ..Expr::new(e.span, ExprNode::Send { recv: Some(name), method: Symbol::from("to_s"), args: Vec::new(), block: None, parenthesized: false })
                };
            }
        }
        // Not past a block that names its own builder the same: `f.fields_for … do |f|` reads the nested one.
        if let ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, .. } = &*e.node
            && (params.iter().chain(rest_param).chain(block_param).chain(block_locals).any(|p| p.as_str() == form_param)
                || extra_params.iter().any(|p| p.name.as_str() == form_param))
        {
            return e.clone();
        }
        let mut out = e.clone();
        out.node.for_each_child_mut(&mut |c| {
            *c = walk(c, form_param, record_var, model_name);
        });
        out
    }
    walk(body, form_param, record_var, model_name)
}

/// Replace `<form_param>.field_id(method, *suffixes)` reads with either a
/// compile-time String literal (when every argument is a String/Symbol literal)
/// or `ActionView::ViewHelpers.form_field_id(...)` on dynamic-field targets.
pub(super) fn rewrite_form_field_id_reads(
    body: &Expr,
    form_param: &str,
    id_prefix: &str,
    id_prefix_expr: Option<&Expr>,
    model_name: &str,
    dynamic_form_fields: bool,
) -> Expr {
    fn walk(
        e: &Expr,
        form_param: &str,
        id_prefix: &str,
        id_prefix_expr: Option<&Expr>,
        model_name: &str,
        dynamic_form_fields: bool,
    ) -> Expr {
        if let ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, .. } = &*e.node
            && (params.iter().chain(rest_param).chain(block_param).chain(block_locals).any(|p| p.as_str() == form_param)
                || extra_params.iter().any(|p| p.name.as_str() == form_param))
        {
            return e.clone();
        }
        if let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*e.node
            && method.as_str() == "field_id"
            && !args.is_empty()
            && form_param_ref_name(r).is_some_and(|n| n == form_param)
        {
            let (pos_args, kw_ns_lit, kw_ns_expr, has_explicit_ns): (&[Expr], Option<String>, Option<&Expr>, bool) =
                match args.last().map(|a| &*a.node) {
                    Some(ExprNode::Hash { entries, kwargs: true }) => {
                        let only_ns = entries.iter().all(|(k, _)| {
                            matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "namespace")
                        });
                        if only_ns {
                            let val = entries.iter().rev().map(|(_, v)| v).next();
                            let lit = val.and_then(str_or_sym_literal);
                            let dyn_expr = if lit.is_none() { val } else { None };
                            (&args[..args.len() - 1], lit, dyn_expr, val.is_some())
                        } else {
                            (args, None, None, false)
                        }
                    }
                    _ => (args, None, None, false),
                };
            if !pos_args.is_empty()
                && !pos_args.iter().any(|a| {
                    matches!(
                        &*a.node,
                        ExprNode::Hash { kwargs: true, .. }
                            | ExprNode::Splat { .. }
                            | ExprNode::KeywordSplat { .. }
                    )
                })
            {
                let dyn_prefix_expr = if has_explicit_ns { kw_ns_expr } else { id_prefix_expr };
                let effective_prefix = kw_ns_lit.as_deref().unwrap_or(id_prefix);
                let all_literals: Option<Vec<String>> = pos_args.iter().map(str_or_sym_literal).collect();
                if dyn_prefix_expr.is_none()
                    && let Some(parts) = all_literals
                {
                    let mut id = super::field_id(effective_prefix, model_name, &parts[0]);
                    for suffix in &parts[1..] {
                        if !suffix.is_empty() {
                            if !id.is_empty() {
                                id.push('_');
                            }
                            id.push_str(suffix);
                        }
                    }
                    return Expr::new(e.span, ExprNode::Lit { value: Literal::Str { value: id } });
                }
                if dynamic_form_fields {
                    let prefix_arg = match dyn_prefix_expr {
                        Some(pe) => walk(pe, form_param, id_prefix, id_prefix_expr, model_name, dynamic_form_fields),
                        None => lit_str(effective_prefix.to_string()),
                    };
                    let mut call_args = vec![prefix_arg, lit_str(model_name.to_string())];
                    for a in pos_args {
                        call_args.push(walk(a, form_param, id_prefix, id_prefix_expr, model_name, dynamic_form_fields));
                    }
                    return view_helpers_call("form_field_id", call_args);
                }
            }
        }
        let mut out = e.clone();
        out.node.for_each_child_mut(&mut |c| {
            *c = walk(c, form_param, id_prefix, id_prefix_expr, model_name, dynamic_form_fields);
        });
        out
    }
    walk(body, form_param, id_prefix, id_prefix_expr, model_name, dynamic_form_fields)
}

/// Replace `<form_param>.index` reads with what Rails' builder holds as its `index`: a nested collection child's
/// index, an `index:`/`child_index:` option, or nil.
pub(super) fn rewrite_form_index_reads(body: &Expr, form_param: &str, index: &Expr) -> Expr {
    fn walk(e: &Expr, form_param: &str, index: &Expr) -> Expr {
        if let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*e.node
            && method.as_str() == "index"
            && args.is_empty()
            && form_param_ref_name(r).is_some_and(|n| n == form_param)
        {
            return Expr::new(e.span, index.node.as_ref().clone());
        }
        // Not past a block that names its own builder the same: `f.fields_for … do |f|` reads the nested one.
        if let ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, .. } = &*e.node
            && (params.iter().chain(rest_param).chain(block_param).chain(block_locals).any(|p| p.as_str() == form_param)
                || extra_params.iter().any(|p| p.name.as_str() == form_param))
        {
            return e.clone();
        }
        let mut out = e.clone();
        out.node.for_each_child_mut(&mut |c| {
            *c = walk(c, form_param, index);
        });
        out
    }
    walk(body, form_param, index)
}

/// The builder's `index` as Rails reads it, `options[:index] || options[:child_index]`, bound once to a local as the
/// options Hash is evaluated once: the binding, if any option is given, and what its reads become.
pub(super) fn bind_builder_index(form_param: &str, tag: u32, opts: &[(Expr, Expr)], keys: &[&str]) -> (Option<Expr>, Expr) {
    let given: Vec<Expr> = keys
        .iter()
        .filter_map(|key| {
            opts.iter().find_map(|(k, v)| {
                matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == *key).then(|| v.clone())
            })
        })
        .collect();
    let last_given = keys.last().is_some_and(|last| {
        opts.iter().any(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == *last))
    });
    let mut given = given;
    // Not the option as given: Rails reads `options[:index] || options[:child_index]`, so a lone `index: false` is nil.
    if !given.is_empty() && !last_given {
        given.push(Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }));
    }
    let Some(value) = given.into_iter().reduce(|left, right| {
        Expr::new(Span::synthetic(), ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, surface: Default::default(), left, right })
    }) else {
        return (None, Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }));
    };
    // Not one name per builder parameter: a nested block naming its builder the same binds its own (`tag`, its source offset).
    let name = Symbol::from(format!("rh_{form_param}_index{tag}"));
    let bind = Expr::new(Span::synthetic(), ExprNode::Assign { target: super::LValue::Var { id: VarId(0), name: name.clone() }, value });
    (Some(bind), Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name }))
}

/// The name a form-builder receiver reference carries: a `Var` (block
/// param inside form_with) or a bare zero-arg `Send` (a bound
/// partial's form local — dropped from its params, so undeclared).
pub(super) fn form_param_ref_name(e: &Expr) -> Option<&str> {
    match &*e.node {
        ExprNode::Var { name, .. } => Some(name.as_str()),
        ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() => {
            Some(method.as_str())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::det::{HashMap, HashSet};
    use std::rc::Rc;

    fn kw(entries: Vec<(&str, Expr)>) -> Expr {
        let pairs = entries
            .into_iter()
            .map(|(k, v)| {
                (
                    Expr::new(
                        Span::synthetic(),
                        ExprNode::Lit { value: Literal::Sym { value: Symbol::from(k) } },
                    ),
                    v,
                )
            })
            .collect();
        Expr::new(Span::synthetic(), ExprNode::Hash { entries: pairs, kwargs: true })
    }

    /// Flatten the emitted statements into the literal text they append,
    /// with non-literal parts marked.
    fn emitted_text(stmts: &[Expr]) -> String {
        fn walk(e: &Expr, out: &mut String) {
            match &*e.node {
                ExprNode::Lit { value: Literal::Str { value } } => out.push_str(value),
                ExprNode::StringInterp { parts } => {
                    for p in parts {
                        match p {
                            InterpPart::Text { value } => out.push_str(value),
                            InterpPart::Expr { .. } => out.push('\u{0}'),
                        }
                    }
                }
                ExprNode::Send { method, .. } => {
                    out.push('<');
                    out.push_str(method.as_str());
                    out.push('>');
                    e.node.for_each_child(&mut |c| walk(c, out));
                }
                _ => e.node.for_each_child(&mut |c| walk(c, out)),
            }
        }
        let mut out = String::new();
        for s in stmts {
            walk(s, &mut out);
        }
        out
    }

    /// campfire's message editor writes an EMPTY form purely so the
    /// detached `button_tag form: dom_id(@message, :delete_form)` above
    /// it has something to submit.
    #[test]
    fn a_blockless_form_with_emits_the_open_tag_and_the_hidden_inputs() {
        let ctx = ctx_with(&[], &[]);
        let args = vec![kw(vec![
            ("url", bare_local("path")),
            ("method", lit_sym(Symbol::from("delete"))),
            ("id", bare_local("form_id")),
        ])];
        let out = emit_form_with_blockless(&args, &ctx).expect("url-only form_with lowers");
        let text = emitted_text(&out);
        // Rails slices `id` ahead of the `action` it adds (html_options_for_form_with).
        assert!(text.contains("<form\u{0} action="), "{text:?}");
        assert!(text.contains("<_form_with_entry>"), "{text}");
        assert!(text.contains("method_override_input"), "{text}");
        assert!(text.contains("csrf_token_hidden_input"), "{text}");
    }

    /// Rails' blockless path is `form_tag_html` = `tag(:form, opts,
    /// true) + extra_tags` — an OPEN tag and the hidden inputs, with no
    /// closing tag (actionview 8.1.3, form_tag_helper.rb:1051), which a
    /// live render confirms. Emitting one Rails does not would be an
    /// extra token against a tag-for-tag oracle.
    #[test]
    fn a_blockless_form_with_emits_no_closing_tag() {
        let ctx = ctx_with(&[], &[]);
        let args = vec![kw(vec![("url", bare_local("path"))])];
        let out = emit_form_with_blockless(&args, &ctx).expect("url-only form_with lowers");
        assert!(!emitted_text(&out).contains("</form>"), "{}", emitted_text(&out));
    }

    /// A `model:` form derives its action, field prefix and method from
    /// the record and wants the builder the BLOCK form binds. Declining
    /// leaves the site loud instead of guessing.
    #[test]
    fn a_model_form_with_is_declined_rather_than_guessed() {
        let ctx = ctx_with(&[], &[]);
        let args = vec![kw(vec![
            ("model", bare_local("message")),
            ("url", bare_local("path")),
        ])];
        assert!(emit_form_with_blockless(&args, &ctx).is_none());
    }

    fn ctx_with_slugs(
        model_singulars: &[&str],
        ivar_models: &[(&str, &str)],
        slug_models: &[&str],
    ) -> ViewCtx {
        let mut ctx = ctx_with(model_singulars, ivar_models);
        ctx.slug_models =
            Rc::new(slug_models.iter().map(|s| s.to_string()).collect::<HashSet<_>>());
        ctx
    }

    fn ctx_with(model_singulars: &[&str], ivar_models: &[(&str, &str)]) -> ViewCtx {
        ViewCtx {
            in_kept_block: false,
            locals: Vec::new(),
            ivar_params: Vec::new(),
            assigned_locals: Vec::new(),
            captured_locals: Default::default(),
            nested_assigned_locals: Vec::new(),
            arg_name: String::new(),
            resource_dir: String::new(),
            synthetic_view_call: false,
            lookup_prefixes: Vec::new(),
            view_name: String::new(),
            accumulator: "io".to_string(),
            form_records: Vec::new(),
            nullable_locals: Default::default(),
            reference_reads: Default::default(),
            model_classes: Default::default(),
            reference_targets: Default::default(),
            nested_record_classes: Default::default(),
            nilable_scalar_reads: Default::default(),
            html_safe_methods: Default::default(),
            model_singulars: Rc::new(
                model_singulars.iter().map(|s| s.to_string()).collect::<HashSet<_>>(),
            ),
            model_lineage: Default::default(),
            slug_models: Default::default(),
            sti_route_stems: Default::default(),
            sti_named_by_row: Default::default(),
            bool_readers: Default::default(),
            int_readers: Default::default(),
            scalar_columns: Default::default(),
            column_names: Default::default(),
            kept_empty_columns: Default::default(),
            time_columns: Default::default(),
            store_readers: Default::default(),
            route_helper_names: Default::default(),
            app_helper_names: Default::default(),
            view_context_helpers: Default::default(),
            custom_turbo_stream_actions: Default::default(),
            direct_route_helpers: Default::default(),
            i18n: Default::default(),
            route_helper_arity: Default::default(),
            route_helper_max_arity: Default::default(),
            form_wrappers: Default::default(),
            builder_overrides: Default::default(),
            hidden_autocomplete: false,
            nested_attributes: Default::default(),
            form_with_entry: true,
            dynamic_form_fields: false,
            app_has_custom_any: false,
            app_has_custom_none: false,
            app_has_own_blank: false,
            ground_blank_calls: false,
            model_param_keys: Default::default(),
            stylesheets: Vec::new(),
            every_stylesheet: Vec::new(),
            lexxy: false,
            lexxy_editor_adapter: false,
            partial_ivars: Default::default(),
            partial_record_locals: Default::default(),
            ivar_records: Default::default(),
            formats: vec!["html".to_string()],
            view_formats: Default::default(),
            multipart_partials: Default::default(),
            dyn_pools: Default::default(),
            partial_stems: Default::default(),
            partial_extras: Default::default(),
            strict_locals: Default::default(),
            yielding_partials: Default::default(),
            record_carries_yield: false,
            record_classes: Default::default(),
            str_ivars: Default::default(),
            ivar_locals: Default::default(),
            own_flash: Default::default(),
            held_ivars: Vec::new(),
            non_model_locals: Vec::new(),
            temp_seq: Default::default(),
            ivar_models: Rc::new(
                ivar_models
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect::<HashMap<_, _>>(),
            ),
            nilable_ivar_models: Default::default(),
        }
    }

    fn route_helpers() -> Expr {
        Expr::new(
            Span::synthetic(),
            ExprNode::Const { path: vec![Symbol::from("RouteHelpers")] },
        )
    }

    fn bare_local(name: &str) -> Expr {
        Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: Symbol::from(name) })
    }

    /// The shape of the lowering: a `persisted?` ternary over the model's
    /// member and collection path helpers, with the record riding WHOLE
    /// into the member arm.
    /// `member_arg` is the `:id` segment reader the member helper is typed
    /// for — never the record itself, which is the miscompile this whole
    /// arm exists to avoid.
    fn assert_persisted_ternary(out: &Expr, member: &str, member_arg: &str, collection: &str) {
        let ExprNode::If { cond, then_branch, else_branch } = &*out.node else {
            panic!("expected a persisted? If, got {:?}", out.node);
        };
        let ExprNode::Send { method, .. } = &*cond.node else {
            panic!("expected persisted? cond");
        };
        assert_eq!(method.as_str(), "persisted?");
        for (arm, want) in [(then_branch, member), (else_branch, collection)] {
            let ExprNode::Send { method, .. } = &*arm.node else {
                panic!("expected a RouteHelpers call, got {:?}", arm.node);
            };
            assert_eq!(method.as_str(), want);
        }
        let ExprNode::Send { args, .. } = &*then_branch.node else { unreachable!() };
        let arg = args.first().expect("member helper takes the :id segment");
        let ExprNode::Send { method, .. } = &*arg.node else {
            panic!("member arg must be a reader off the record, got {:?}", arg.node);
        };
        assert_eq!(method.as_str(), member_arg);
        let ExprNode::Send { args, .. } = &*else_branch.node else { unreachable!() };
        assert!(args.is_empty(), "collection helper takes no argument");
    }

    #[test]
    fn form_url_bare_record_named_like_its_model_resolves_at_compile_time() {
        // The pre-existing path: `form_with url: comment`, where the binding
        // is spelled exactly like the model.
        // Comment overrides to_param (short_id), so the segment is to_param.
        let ctx = ctx_with_slugs(&["comment"], &[], &["comment"]);
        let out = route_helperize(bare_local("comment"), &route_helpers, &ctx);
        assert_persisted_ternary(&out, "comment_path", "to_param", "comments_path");
    }

    #[test]
    fn form_url_bare_record_without_to_param_passes_id() {
        // No to_param override — Rails interpolates `id`, and the helper's
        // param is the scalar rather than a slug String.
        let ctx = ctx_with_slugs(&["widget"], &[], &[]);
        let out = route_helperize(bare_local("widget"), &route_helpers, &ctx);
        assert_persisted_ternary(&out, "widget_path", "id", "widgets_path");
    }

    #[test]
    fn form_url_bare_record_named_anything_else_still_resolves_at_compile_time() {
        // lobsters `messages/_form`: `form_with url: new_message`, where the
        // binding is a partial local holding a Message. The NAME is not a
        // model singular, so a name-only gate defers to the runtime
        // `url_for` — whose signature is `(String) -> String`, making this a
        // silent wrong-output miscompile under spinel AOT rather than a
        // refusal. The analyzer's name → model map is what makes it typed.
        // Message defines to_param (short_id), so the slug lookup must key on
        // the resolved MODEL — keying on the binding name would miss the
        // override and pass an Integer id into a `(String id)` helper.
        let ctx = ctx_with_slugs(&["message"], &[("new_message", "message")], &["message"]);
        let out = route_helperize(bare_local("new_message"), &route_helpers, &ctx);
        assert_persisted_ternary(&out, "message_path", "to_param", "messages_path");
    }

    #[test]
    fn form_url_bare_non_record_still_defers_to_the_runtime_url_for() {
        // A String `url:` must keep the passthrough — the runtime helper's
        // declared signature is exactly this case, and widening the gate
        // must not swallow it.
        let ctx = ctx_with(&["message"], &[("new_message", "message")]);
        let out = route_helperize(bare_local("some_path_string"), &route_helpers, &ctx);
        let ExprNode::Send { method, recv, .. } = &*out.node else {
            panic!("expected a url_for send, got {:?}", out.node);
        };
        assert_eq!(method.as_str(), "url_for");
        let ExprNode::Const { path } = &*recv.as_ref().expect("receiver").node else {
            panic!("expected ActionView::ViewHelpers receiver");
        };
        assert_eq!(path.last().map(|s| s.as_str()), Some("ViewHelpers"));
    }
}

/// The identifier a `form_with model:` record is bound to — a local, an
/// ivar, or the bare no-arg Send Prism produces for a partial-scope
/// local before scope analysis. `None` for any other shape (an array, a
/// call chain, a literal).
fn record_local_name(model: &Expr) -> Option<String> {
    match &*model.node {
        ExprNode::Var { name, .. } | ExprNode::Ivar { name } => Some(name.as_str().to_string()),
        ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() => {
            Some(method.as_str().to_string())
        }
        _ => None,
    }
}
