//! Action-body rewrite passes. Each `rewrite_*` / `expand_*` is an
//! independent IR-to-IR transform composed in declared order by
//! `lower_action_body` in `mod.rs`. Runs after `unwrap_respond_to` /
//! `synthesize_implicit_render` so the synthesized symbol-form render
//! shows up here as a plain `Send`.

use std::collections::BTreeMap;
use crate::det::HashSet;

use crate::dialect::Action;
use crate::expr::{ArrayStyle, Expr, ExprNode, LValue, Literal};
use crate::ident::{Symbol, VarId};
use crate::lower::scope_chain::{AssocBuildTarget, AssocRegistry};
use crate::span::Span;
use crate::ty::Ty;

use super::params::{ParamsSpec, ParamsSpecs};
use super::util::{map_expr, map_expr_mut};

// ---------------------------------------------------------------------------
// Render-template-as-Views-call rewrite. Spinel doesn't have Rails'
// implicit-render-of-eponymous-template; every render goes through an
// explicit `render(Views::<Module>.<method>(<args>))` call. This pass
// handles two source shapes uniformly:
//
//   - `render :show` (synthesized by the upstream pass for actions with
//     no terminal) → `render(Views::Articles.show(@article))`.
//   - `render :new, status: :unprocessable_entity` (explicit, in
//     create's else branch after unwrap_respond_to) →
//     `render(Views::Articles.new(@article), status: :unprocessable_entity)`.
//
// `ivars` is the precomputed scope: every `@x = ...` assignment in the
// action body PLUS every filter target that fires for this action. The
// view-method call gets all of them as positional args, in the order
// they appear in scope. View-side parameter names that don't match
// here are a follow-on lowerer's problem.
// ---------------------------------------------------------------------------

/// `partial: "users/sidebars/rooms/shared", locals: { room: room }` →
/// `Views::Users::Sidebars::Rooms.shared(room)`, bound against the
/// partial's DEF-SITE contract: the record by the partial's record-arg
/// convention, closure ivars as `@<name>` (never a same-named local),
/// extras from `locals:` (nil-filled, trailing-trimmed).
///
/// Shared by the render rewrite and the broadcast rewrite — a broadcast
/// that names a partial renders exactly what `render partial:` renders,
/// and two copies of this binding would be two chances to disagree
/// about a partial's argument order.
///
/// `module_name` is the controller's own view module, used only for a
/// bare (slash-free) partial name. `None` declines rather than guessing.
pub(super) fn partial_view_call(
    partial: &str,
    locals: &[(Symbol, Expr)],
    module_name: Option<&str>,
    partials: &super::PartialMap,
    request: Option<(Option<&str>, &str, bool)>,
    span: Span,
) -> Option<Expr> {
    partial_view_call_with_record(partial, locals, None, module_name, partials, request, span)
}

/// The Views module a bare partial name is found in: the controller's own
/// directory, then each ancestor's, as Rails looks it up.
fn bare_partial_module<'a>(
    name: &str,
    module_name: Option<&'a str>,
    ancestor_modules: &'a [String],
    partials: &super::PartialMap,
) -> Option<&'a str> {
    let stem = name.trim_start_matches('_');
    module_name
        .into_iter()
        .chain(ancestor_modules.iter().map(String::as_str))
        .find(|module| partials.contains_key(&(module.to_string(), stem.to_string())))
}

/// `partial_view_call` with the record supplied directly, for a caller
/// whose record is not in `locals:`.
///
/// `membership.broadcast_prepend_to membership.user, :rooms, partial:
/// "users/sidebars/rooms/direct"` names no locals at all — Rails binds
/// the partial's own local to the RECEIVER. Without the override the
/// record position fell to `nil` and the emit called
/// `Views::…Rooms.direct(nil)`, which renders an empty row instead of
/// failing. `locals:` still wins when it names the record.
pub(crate) fn partial_view_call_with_record(
    partial: &str,
    locals: &[(Symbol, Expr)],
    record_override: Option<&Expr>,
    module_name: Option<&str>,
    partials: &super::PartialMap,
    request: Option<(Option<&str>, &str, bool)>,
    span: Span,
) -> Option<Expr> {
    let (module_dir, base_name) = match partial.rsplit_once('/') {
        // `camelize_PATH`, matching how `partial_call_contracts` spells
        // this key. Plain `camelize` leaves the slashes in
        // (`users/sidebars/rooms` → `Users/sidebars/rooms`) so the
        // contract lookup below missed every NESTED partial and the
        // render stood unrewritten. A single-segment dir spells the same
        // either way, which is why a flat view tree never showed it.
        Some((d, n)) => (
            crate::naming::camelize_path(&crate::naming::snake_case(d)),
            n.to_string(),
        ),
        None => (module_name?.to_string(), partial.to_string()),
    };
    let stem = base_name.trim_start_matches('_').to_string();
    let contract = partials.get(&(module_dir.clone(), stem.clone()))?;
    let lookup = |name: &str| -> Option<Expr> {
        locals
            .iter()
            .find(|(k, _)| k.as_str() == name)
            .map(|(_, v)| v.clone())
    };
    let mut view_args: Vec<Expr> = vec![lookup(&contract.record)
        .or_else(|| record_override.cloned())
        .unwrap_or_else(|| nil_expr(span))];
    for n in &contract.closure {
        view_args.push(ivar(n.as_str(), span));
    }
    // An action's render passes its own action, controller and path parameters, as a view's call passes them to a partial.
    let request_value = |name: &str| -> Option<Expr> {
        let (action, controller, overlaid) = request?;
        // Not over a strict partial's own declared default (`action_name: "fallback"`).
        if contract.declared.iter().any(|d| d == name) {
            return None;
        }
        match name {
            // Not a helper's own name: it is not the action, so the request's is read.
            "action_name" => Some(match action {
                Some(action) => str_lit(span, action),
                None => Expr::new(
                    span,
                    ExprNode::Send { recv: None, method: Symbol::from("action_name"), args: vec![], block: None, parenthesized: false },
                ),
            }),
            // Not a helper's own controller: an inherited one (ApplicationController's) renders for the subclass the request reached.
            "controller_name" => Some(match action {
                Some(_) if !controller.is_empty() => str_lit(span, controller),
                _ => Expr::new(
                    span,
                    ExprNode::Send { recv: None, method: Symbol::from("controller_path"), args: vec![], block: None, parenthesized: false },
                ),
            }),
            "path_parameters" => Some(view_path_parameters(overlaid, span)),
            // The request's flash, as the action's own view gets it
            // (`flash_lookup`): a `render partial: "shared/flash"` in a
            // turbo-stream response reads `notice`. By slot
            // (`flash_slot_of`): the partial may spell it `notice_`, and
            // a `local_assigns[:notice_]` it reads is no slot. A
            // strict-locals partial takes no flash.
            _ => crate::lower::view_to_library::flash_slot_of(&contract.extras, name)
                .filter(|_| !contract.keyword_extras)
                .map(|slot| flash_lookup(span, slot)),
        }
    };
    view_args.extend(contract.extras_args(lookup, request_value, None, || nil_expr(span), span));
    Some(Expr::new(
        span,
        ExprNode::Send {
            recv: Some(const_path(&["Views", &module_dir], span)),
            method: contract.method.clone(),
            args: view_args,
            block: None,
            parenthesized: true,
        },
    ))
}

/// Lower controller render calls to view invocations or typed inline responses.
pub(super) fn rewrite_render_to_views(
    expr: &Expr,
    module_name: Option<&str>,
    ivars: &[Symbol],
    view_ivars: &super::ViewIvarMap,
    partials: &super::PartialMap,
    current_action: &str,
    // An action's own body, whose name is the request's action; a helper's is not.
    is_action: bool,
    preserve_named_layout: bool,
    // The Views modules of every controller that INHERITS this one —
    // where a template this controller lacks may still live. See the
    // `subclass_template_hook` arm below.
    inheritor_modules: &[String],
    // Whether the controller has `route_param_recall::OVERLAY`, which its views take as the request's path parameters.
    overlaid: bool,
    // Views modules of the controller's ancestors, nearest first: where
    // a bare partial name falls back to when the controller's own
    // directory has none (`partial: "flash"` in `VotesController` finds
    // `application/_flash`).
    ancestor_modules: &[String],
    formals: &[Symbol],
) -> Expr {
    let settled = super::rendered_html::settle(expr, !is_action, formals, module_name, view_ivars);
    let expr = settled.as_ref().unwrap_or(expr);
    // A controller with no Views module of its own (ApplicationController)
    // still renders: `allow_browser`'s fallback is `render template:
    // "sessions/incompatible_browser"` from there, and a slashed name
    // carries its module with it. Only an UNQUALIFIED render has nothing
    // to resolve against, and that one is left as written below.
    let has_own_module = module_name.is_some();
    let module_name_owned = module_name.unwrap_or("").to_string();
    let ivars = ivars.to_vec();
    // Controller-context literals every view can read (see
    // extra_params.rs): the current action name and the controller's
    // resource name (`HomeController` → module "Home" → "home").
    let current_action = current_action.to_string();
    let controller_name = crate::naming::snake_case(&module_name_owned);
    // Expand `render` with no template (inside an action) and `render action_name` /
    // `render self.action_name` (inside an action or helper) into explicit template
    // render calls so the view-dispatch pass below lowers each arm with its own
    // ivars, flash, and layout wrapping.
    let is_action_name_expr = |arg: &Expr| -> bool {
        matches!(
            &*arg.node,
            ExprNode::Send { recv, method, args, block: None, .. }
                if method.as_str() == "action_name"
                    && args.is_empty()
                    && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
        )
    };
    let named = map_expr(expr, &|e| match &*e.node {
        ExprNode::Send { recv: None, method, args, block: None, .. }
            if is_action
                && method.as_str() == "render"
                && (args.is_empty() || only_format_marker(args)) =>
        {
            let mut named = vec![Expr::new(
                e.span,
                ExprNode::Lit { value: Literal::Sym { value: Symbol::from(current_action.as_str()) } },
            )];
            named.extend(args.iter().cloned());
            Some(Expr::new(
                e.span,
                ExprNode::Send {
                    recv: None,
                    method: method.clone(),
                    args: named,
                    block: None,
                    parenthesized: false,
                },
            ))
        }
        ExprNode::Send { recv: None, method, args, block: None, .. }
            if (method.as_str() == "render" || method.as_str() == "render_to_string")
                && !args.is_empty()
                && is_action_name_expr(&args[0])
                && has_own_module =>
        {
            if is_action {
                let mut named = vec![Expr::new(
                    args[0].span,
                    ExprNode::Lit { value: Literal::Sym { value: Symbol::from(current_action.as_str()) } },
                )];
                named.extend(args[1..].iter().cloned());
                return Some(Expr::new(
                    e.span,
                    ExprNode::Send {
                        recv: None,
                        method: method.clone(),
                        args: named,
                        block: None,
                        parenthesized: true,
                    },
                ));
            }
            let mut stems: Vec<String> = view_ivars
                .keys()
                .filter(|(m, stem)| {
                    m == &module_name_owned
                        && !stem.ends_with("_json")
                        && !stem.ends_with("_turbo_stream")
                        && !stem.ends_with("_svg")
                        && !stem.ends_with("_js")
                        && !stem.ends_with("_css")
                        && !stem.ends_with("_md")
                        && !stem.ends_with("_rss")
                        && !stem.ends_with("_atom")
                        && !stem.ends_with("_xml")
                })
                .map(|(_, stem)| stem.clone())
                .collect();
            stems.sort();
            stems.dedup();
            if stems.is_empty() {
                return None;
            }
            let mut arms: Vec<crate::expr::Arm> = stems
                .into_iter()
                .map(|stem| {
                    let mut arm_args = vec![Expr::new(
                        args[0].span,
                        ExprNode::Lit { value: Literal::Sym { value: Symbol::from(stem.as_str()) } },
                    )];
                    arm_args.extend(args[1..].iter().cloned());
                    crate::expr::Arm {
                        pattern: crate::expr::Pattern::Lit { value: Literal::Str { value: stem } },
                        guard: None,
                        body: Expr::new(
                            e.span,
                            ExprNode::Send {
                                recv: None,
                                method: method.clone(),
                                args: arm_args,
                                block: None,
                                parenthesized: true,
                            },
                        ),
                    }
                })
                .collect();
            arms.push(crate::expr::Arm {
                pattern: crate::expr::Pattern::Wildcard,
                guard: None,
                body: Expr::new(
                    e.span,
                    ExprNode::Raise {
                        value: Expr::new(
                            e.span,
                            ExprNode::Send {
                                recv: Some(typed_exception_const(&["ActionView", "MissingTemplate"], e.span)),
                                method: Symbol::from("new"),
                                args: vec![Expr::new(
                                    e.span,
                                    ExprNode::Send {
                                        recv: Some(args[0].clone()),
                                        method: Symbol::from("to_s"),
                                        args: Vec::new(),
                                        block: None,
                                        parenthesized: true,
                                    },
                                )],
                                block: None,
                                parenthesized: true,
                            },
                        ),
                    },
                ),
            });
            Some(Expr::new(
                e.span,
                ExprNode::Case {
                    scrutinee: args[0].clone(),
                    arms,
                },
            ))
        }
        _ => None,
    });
    let expr = &named;
    let used_locals = std::cell::RefCell::new(collect_local_names(expr));
    let alloc_temp = |prefix: &str| -> Symbol {
        let mut used = used_locals.borrow_mut();
        let mut n = 0usize;
        loop {
            let candidate = format!("{prefix}_{n}");
            if used.insert(candidate.clone()) {
                return Symbol::from(candidate.as_str());
            }
            n += 1;
        }
    };
    // Dynamic positional template (`render template, status: :unprocessable_entity`
    // in a controller helper, or `render(frame_template)` calling a helper method):
    // expand to a `case` over this controller's own action templates (matching
    // both bare `"stem"` and controller-qualified `"dir/stem"`), evaluating a
    // non-Var target expression once into a fresh local and keeping the original
    // call as the `else` fallback so an already-rendered HTML body string still
    // passes through untouched.
    let dynamic_expanded;
    let expr = if has_own_module {
        let mut own_templates: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
        for (mod_name, stem) in view_ivars.keys() {
            if mod_name == &module_name_owned
                && !stem.starts_with('_')
                && !stem.ends_with("_turbo_stream")
                && !stem.ends_with("_json")
                && !stem.ends_with("_svg")
                && !stem.ends_with("_js")
                && !stem.ends_with("_css")
                && !stem.ends_with("_md")
                && !stem.ends_with("_rss")
                && !stem.ends_with("_atom")
                && !stem.ends_with("_xml")
            {
                own_templates.insert(stem.as_str());
            }
        }
        if !own_templates.is_empty() {
            let controller_dir = crate::naming::rails_underscore(
                controller_name.strip_suffix("Controller").unwrap_or(controller_name.as_str()),
            );
            let is_dynamic_template_arg = |arg: &Expr| -> bool {
                if arg.decisions & crate::expr::ERASED_KEYWORD_SPLAT != 0 {
                    return false;
                }
                match &*arg.node {
                    ExprNode::Lit { .. }
                    | ExprNode::Hash { .. }
                    | ExprNode::KeywordSplat { .. }
                    | ExprNode::ForwardKeywords
                    | ExprNode::ForwardKeywordsWithPairs { .. } => false,
                    ExprNode::Send { recv: Some(r), .. }
                        if matches!(&*r.node, ExprNode::Const { path }
                            if matches!(path.first().map(|s| s.as_str()), Some("Views" | "ActionView"))) =>
                    {
                        false
                    }
                    ExprNode::Send { recv: None, method, .. }
                        if matches!(method.as_str(), "render_to_string" | "render") =>
                    {
                        false
                    }
                    _ => true,
                }
            };
            dynamic_expanded = map_expr(expr, &|e| match &*e.node {
                ExprNode::Send { recv: None, method, args, block: None, .. }
                    if matches!(method.as_str(), "render" | "render_to_string")
                        && !args.is_empty()
                        && is_dynamic_template_arg(&args[0]) =>
                {
                    let (prelude_assign, target_ref) = if matches!(&*args[0].node, ExprNode::Var { .. }) {
                        (None, args[0].clone())
                    } else {
                        let tmp = alloc_temp("__rh_render_target");
                        let assign = Expr::new(
                            e.span,
                            ExprNode::Assign {
                                target: LValue::Var { id: VarId(0), name: tmp.clone() },
                                value: args[0].clone(),
                            },
                        );
                        let var_ref = Expr::new(e.span, ExprNode::Var { id: VarId(0), name: tmp });
                        (Some(assign), var_ref)
                    };
                    let scrutinee = Expr::new(
                        e.span,
                        ExprNode::Send {
                            recv: Some(target_ref.clone()),
                            method: Symbol::from("to_s"),
                            args: Vec::new(),
                            block: None,
                            parenthesized: false,
                        },
                    );
                    let mut arms: Vec<crate::expr::Arm> = Vec::with_capacity(own_templates.len() * 2 + 1);
                    for stem in &own_templates {
                        let mut arm_args = vec![Expr::new(
                            e.span,
                            ExprNode::Lit { value: Literal::Sym { value: Symbol::from(*stem) } },
                        )];
                        arm_args.extend(args.iter().skip(1).cloned());
                        let body = Expr::new(
                            e.span,
                            ExprNode::Send {
                                recv: None,
                                method: method.clone(),
                                args: arm_args,
                                block: None,
                                parenthesized: true,
                            },
                        );
                        arms.push(crate::expr::Arm {
                            pattern: crate::expr::Pattern::Lit {
                                value: Literal::Str { value: (*stem).to_string() },
                            },
                            guard: None,
                            body: body.clone(),
                        });
                        if !controller_dir.is_empty() {
                            arms.push(crate::expr::Arm {
                                pattern: crate::expr::Pattern::Lit {
                                    value: Literal::Str { value: format!("{controller_dir}/{stem}") },
                                },
                                guard: None,
                                body,
                            });
                        }
                    }
                    let mut fallback_args = vec![target_ref];
                    fallback_args.extend(args.iter().skip(1).cloned());
                    arms.push(crate::expr::Arm {
                        pattern: crate::expr::Pattern::Wildcard,
                        guard: None,
                        body: Expr::new(
                            e.span,
                            ExprNode::Send {
                                recv: None,
                                method: method.clone(),
                                args: fallback_args,
                                block: None,
                                parenthesized: true,
                            },
                        ),
                    });
                    let case_expr = Expr::new(e.span, ExprNode::Case { scrutinee, arms });
                    Some(match prelude_assign {
                        Some(assign) => Expr::new(e.span, ExprNode::Seq { exprs: vec![assign, case_expr] }),
                        None => case_expr,
                    })
                }
                _ => None,
            });
            &dynamic_expanded
        } else {
            expr
        }
    } else {
        expr
    };
    let hoisted: std::cell::RefCell<crate::det::HashSet<Symbol>> = Default::default();
    // `render_to_string` with no target is the action's own template, as `render` is.
    let named;
    let expr = if is_action && !current_action.is_empty() {
        named = map_expr(expr, &|e: &Expr| {
            let ExprNode::Send { recv: None, method, args, block: None, .. } = &*e.node else { return None };
            let options_alone = match args.as_slice() {
                [] => true,
                [one] => matches!(&*one.node, ExprNode::Hash { entries, kwargs: true } if entries.iter().all(|(k, _)| {
                    matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if matches!(value.as_str(), "layout" | "formats" | "status" | "locals"))
                })),
                _ => false,
            };
            if method.as_str() != "render_to_string" || !options_alone {
                return None;
            }
            let mut call = e.clone();
            if let ExprNode::Send { args, parenthesized, .. } = &mut *call.node {
                args.insert(0, Expr::new(e.span, ExprNode::Lit { value: Literal::Sym { value: Symbol::from(current_action.as_str()) } }));
                *parenthesized = true;
            }
            Some(call)
        });
        &named
    } else {
        expr
    };
    let lower = |e: &Expr| match &*e.node {
        ExprNode::Send { recv: None, method, args, block, .. }
            if (method.as_str() == "render" || method.as_str() == "render_to_string")
                && !args.is_empty() =>
        {
            let has_template_target = match &*args[0].node {
                ExprNode::Lit { value: Literal::Sym { .. } } => true,
                ExprNode::Lit { value: Literal::Str { value } } => {
                    !value.rsplit('/').next().unwrap_or(value).starts_with('_')
                }
                ExprNode::Hash { entries, kwargs: true } => entries.iter().any(|(k, _)| {
                    matches!(
                        &*k.node,
                        ExprNode::Lit { value: Literal::Sym { value } }
                            if matches!(value.as_str(), "action" | "template" | "partial")
                    )
                }),
                ExprNode::KeywordSplat { .. } | ExprNode::ForwardKeywordsWithPairs { .. } => {
                    let mut found = false;
                    visit_render_kwarg_entries(&args[0], &mut |entries| {
                        if entries.iter().any(|(k, v)| {
                            matches!(
                                &*k.node,
                                ExprNode::Lit { value: Literal::Sym { value } }
                                    if matches!(value.as_str(), "action" | "template")
                            ) && render_target_symbol(v).is_some()
                        }) {
                            found = true;
                        }
                    });
                    found
                }
                _ if args[0].decisions & crate::expr::ERASED_KEYWORD_SPLAT != 0 => {
                    let mut found = false;
                    visit_render_kwarg_entries(&args[0], &mut |entries| {
                        if entries.iter().any(|(k, v)| {
                            matches!(
                                &*k.node,
                                ExprNode::Lit { value: Literal::Sym { value } }
                                    if matches!(value.as_str(), "action" | "template")
                            ) && render_target_symbol(v).is_some()
                        }) {
                            found = true;
                        }
                    });
                    found
                }
                _ => false,
            };
            if method.as_str() == "render"
                && !has_template_target
                && args.iter().any(|a| {
                    a.decisions & crate::expr::ERASED_KEYWORD_SPLAT != 0
                        || matches!(
                            &*a.node,
                            ExprNode::KeywordSplat { .. }
                                | ExprNode::ForwardKeywords
                                | ExprNode::ForwardKeywordsWithPairs { .. }
                        )
                })
            {
                return Some(Expr::new(
                    e.span,
                    ExprNode::Send {
                        recv: None,
                        method: Symbol::from("render_keyword_options"),
                        args: args.clone(),
                        block: block.clone(),
                        parenthesized: true,
                    },
                ));
            }
            // `render_to_string` renders the same view surface but
            // RETURNS the string (no response, no layout) — the rewrite
            // produces the bare `Views::X.y(...)` call, which IS a
            // string. Trailing options (`layout: false`) are dropped.
            let to_string = method.as_str() == "render_to_string";
            // Only the application layout and literal Boolean selectors
            // are honored by this template path. Preserve every other
            // explicit selector, including nil and computed expressions,
            // instead of silently substituting the application layout.
            // JSON and inline responses do not select a template.
            if preserve_named_layout && args.iter().any(|arg| {
                matches!(&*arg.node, ExprNode::Hash { entries, kwargs: true }
                    if entries.iter().any(|(key, value)| {
                        matches!(&*key.node, ExprNode::Lit { value: Literal::Sym { value } }
                            if value.as_str() == "layout")
                            && !(matches!(&*value.node, ExprNode::Lit { value: Literal::Str { value } }
                                    if value == "application")
                                || matches!(&*value.node, ExprNode::Lit { value: Literal::Bool { .. } }))
                    }))
            }) && !args.iter().any(|arg| {
                matches!(&*arg.node, ExprNode::Hash { entries, kwargs: true }
                    if entries.iter().any(|(key, _)| {
                        matches!(&*key.node, ExprNode::Lit { value: Literal::Sym { value } }
                            if matches!(value.as_str(), "json" | "plain" | "html" | "body"))
                    }))
            }) {
                return None;
            }
            // Controller-side partial render: `render partial:
            // "commentbox", layout: false, content_type: …, locals:
            // {comment: c}` (lobsters' reply). Bind against the
            // partial's def-site contract: record by the partial's
            // record-arg convention, closure ivars as `@<name>` (never
            // a same-named local), extras from locals (nil-filled,
            // trailing-trimmed). `layout:` drops (Rails renders
            // partials without one); other kwargs (content_type:,
            // status:) ride the render.
            if let ExprNode::Hash { entries, kwargs: true } = &*args[0].node {
                let mut partial_name: Option<String> = None;
                let mut locals_entries: Vec<(Symbol, Expr)> = Vec::new();
                let mut rest: Vec<(Expr, Expr)> = Vec::new();
                let mut saw_partial_key = false;
                for (k, v) in entries {
                    let key = match &*k.node {
                        ExprNode::Lit { value: Literal::Sym { value } } => value.as_str(),
                        _ => "",
                    };
                    match key {
                        "partial" => {
                            saw_partial_key = true;
                            if let ExprNode::Lit { value: Literal::Str { value } } = &*v.node {
                                partial_name = Some(value.clone());
                            }
                        }
                        "locals" => {
                            if let ExprNode::Hash { entries: le, .. } = &*v.node {
                                for (lk, lv) in le {
                                    if let ExprNode::Lit {
                                        value: Literal::Sym { value },
                                    } = &*lk.node
                                    {
                                        locals_entries.push((value.clone(), lv.clone()));
                                    }
                                }
                            }
                        }
                        "layout" => {}
                        _ => rest.push((k.clone(), v.clone())),
                    }
                }
                if let Some(pname) = partial_name {
                    let view_call =
                        partial_view_call(&pname, &locals_entries, bare_partial_module(&pname, module_name, ancestor_modules, partials), partials, Some((is_action.then_some(current_action.as_str()), controller_name.as_str(), overlaid)), e.span)?;
                    if to_string {
                        return Some(view_call);
                    }
                    let mut new_args = vec![view_call];
                    // Rails renders partials WITHOUT the layout; keep an
                    // explicit `layout: false` marker for the Ruby emit
                    // layout pass to honor-and-strip.
                    rest.push((
                        Expr::new(
                            e.span,
                            ExprNode::Lit {
                                value: Literal::Sym { value: Symbol::from("layout") },
                            },
                        ),
                        Expr::new(
                            e.span,
                            ExprNode::Lit { value: Literal::Bool { value: false } },
                        ),
                    ));
                    new_args.push(Expr::new(
                        args[0].span,
                        ExprNode::Hash { entries: rest, kwargs: true },
                    ));
                    return Some(Expr::new(
                        e.span,
                        ExprNode::Send {
                            recv: None,
                            method: Symbol::from("render"),
                            args: new_args,
                            block: block.clone(),
                            parenthesized: true,
                        },
                    ));
                }
                // A dynamic partial name (`render partial: @x`) at the
                // CONTROLLER seam isn't modeled — leave untouched.
                if saw_partial_key {
                    return None;
                }
            }
            // `render "_commentbox", locals: {…}` — a PARTIAL file named
            // as a template (lobsters' comment reply page). Rails renders
            // that file as the page, WITH the layout and with the given
            // locals; the partial's lowered function already takes
            // exactly those. So it binds like `render partial:` does,
            // minus the `layout: false` marker that path plants.
            if let ExprNode::Lit { value: Literal::Str { value: tname } } = &*args[0].node {
                let base = tname.rsplit('/').next().unwrap_or(tname);
                if base.starts_with('_') && !to_string {
                    let mut locals_entries: Vec<(Symbol, Expr)> = Vec::new();
                    let mut rest: Vec<(Expr, Expr)> = Vec::new();
                    for a in &args[1..] {
                        let ExprNode::Hash { entries, .. } = &*a.node else { return None };
                        for (k, v) in entries {
                            let key = match &*k.node {
                                ExprNode::Lit { value: Literal::Sym { value } } => value.as_str(),
                                _ => "",
                            };
                            if key == "locals" {
                                let ExprNode::Hash { entries: le, .. } = &*v.node else {
                                    return None;
                                };
                                for (lk, lv) in le {
                                    if let ExprNode::Lit { value: Literal::Sym { value } } = &*lk.node {
                                        locals_entries.push((value.clone(), lv.clone()));
                                    }
                                }
                            } else {
                                rest.push((k.clone(), v.clone()));
                            }
                        }
                    }
                    let view_call =
                        partial_view_call(tname, &locals_entries, bare_partial_module(tname, module_name, ancestor_modules, partials), partials, Some((is_action.then_some(current_action.as_str()), controller_name.as_str(), overlaid)), e.span)?;
                    let mut new_args = vec![view_call];
                    if !rest.is_empty() {
                        new_args.push(Expr::new(e.span, ExprNode::Hash { entries: rest, kwargs: true }));
                    }
                    return Some(Expr::new(
                        e.span,
                        ExprNode::Send {
                            recv: None,
                            method: Symbol::from("render"),
                            args: new_args,
                            block: block.clone(),
                            parenthesized: true,
                        },
                    ));
                }
            }
            // `render turbo_stream: <builders>[, status:]` — turbo-rails'
            // renderer, which answers the builders' markup under
            // `text/vnd.turbo-stream.html; charset=utf-8` (unless the
            // action already named a type). Composed here from the same
            // `Broadcasts.turbo_stream_fragment` the `.turbo_stream.erb`
            // lowering writes, so the `<turbo-stream>` element keeps one
            // owner per target.
            if let ExprNode::Hash { entries, kwargs: true } = &*args[0].node {
                let ts_pos = entries.iter().position(|(k, _)| {
                    matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } }
                        if value.as_str() == "turbo_stream")
                });
                if let Some(pos) = ts_pos {
                    let rest: Vec<(Expr, Expr)> = entries
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| *i != pos)
                        .map(|(_, kv)| kv.clone())
                        .collect();
                    let body = match turbo_stream_render_body(&entries[pos].1, module_name, ancestor_modules, partials, Some((is_action.then_some(current_action.as_str()), controller_name.as_str(), overlaid))) {
                        Ok(body) => body,
                        Err(reason) => {
                            crate::lower::controller::body::report_unrunnable_arm(
                                "turbo_stream",
                                e.span,
                                reason,
                            );
                            return None;
                        }
                    };
                    if to_string {
                        return Some(body);
                    }
                    let mut new_args = vec![body];
                    if !rest.is_empty() {
                        new_args.push(Expr::new(
                            args[0].span,
                            ExprNode::Hash { entries: rest, kwargs: true },
                        ));
                    }
                    merge_or_append_kwarg(
                        &mut new_args,
                        "content_type",
                        crate::lower::controller::body::mime_for_format("turbo_stream"),
                        e.span,
                    );
                    return Some(Expr::new(
                        e.span,
                        ExprNode::Send {
                            recv: None,
                            method: Symbol::from("render"),
                            args: new_args,
                            block: block.clone(),
                            parenthesized: true,
                        },
                    ));
                }
            }
            // View name comes from `render :index` (a Symbol first arg),
            // `render "index"` / `render "articles/index"` (a String
            // first arg — slashed form names another view module), or
            // `render action: "index"` / `render action: :index` (a
            // kwarg hash). The kwarg form may also carry other options
            // (status:, …); those leftover entries ride through as
            // `action_hash_extra`. `module_override` is `Some` for the
            // slashed-String form; `Some("")` names a top-level view
            // (`Views.<stem>` — views/not_found.erb-style trees).
            enum RenderSourceItem {
                OptionEntry { arg_idx: usize, key: Expr, val: Expr },
                TrailingArg { expr: Expr },
                Local(usize),
            }
            let mut source_items: Vec<RenderSourceItem> = Vec::new();
            // (outer_locals_group, key, value_expr, compacted) — outer `locals:` is last-wins,
            // so earlier groups still evaluate their non-literal expressions in
            // source order while only the final group's entries bind template locals.
            // `compacted` records `{ ... }.compact`, where a `nil` value behaves as an
            // omitted key (so template `locals:` defaults apply instead of binding `nil`).
            let mut template_locals: Vec<(usize, Symbol, Expr, bool)> = Vec::new();
            let mut locals_group: usize = 0;
            let mut dynamic_locals_span: Option<Span> = None;
            fn extract_template_locals_value(
                v: &Expr,
                locals_group: &mut usize,
                out: &mut Vec<(usize, Symbol, Expr, bool)>,
                items: &mut Vec<RenderSourceItem>,
                dynamic_span: &mut Option<Span>,
            ) {
                *locals_group += 1;
                let group = *locals_group;
                let (target, compacted) = match &*v.node {
                    ExprNode::Send { recv: Some(inner), method, args, block: None, .. }
                        if method.as_str() == "compact" && args.is_empty() =>
                    {
                        (inner, true)
                    }
                    _ => (v, false),
                };
                match &*target.node {
                    ExprNode::Lit { value: Literal::Nil } if !compacted => {}
                    ExprNode::Hash { entries: le, .. } => {
                        for (lk, lv) in le {
                            match &*lk.node {
                                ExprNode::Lit { value: Literal::Sym { value } } => {
                                    let idx = out.len();
                                    out.push((group, value.clone(), lv.clone(), compacted));
                                    items.push(RenderSourceItem::Local(idx));
                                }
                                ExprNode::Lit { value: Literal::Str { value } } => {
                                    let idx = out.len();
                                    out.push((group, Symbol::from(value.as_str()), lv.clone(), compacted));
                                    items.push(RenderSourceItem::Local(idx));
                                }
                                _ => {
                                    dynamic_span.get_or_insert(lk.span);
                                }
                            }
                        }
                    }
                    _ => {
                        dynamic_span.get_or_insert(v.span);
                    }
                }
            }
            fn decompose_kwarg_entries(
                entries: &[(Expr, Expr)],
                arg_idx: usize,
                strip_target: bool,
                found_target: &mut Option<Symbol>,
                locals_group: &mut usize,
                template_locals: &mut Vec<(usize, Symbol, Expr, bool)>,
                source_items: &mut Vec<RenderSourceItem>,
                dynamic_locals_span: &mut Option<Span>,
            ) {
                for (k, v) in entries {
                    let key = match &*k.node {
                        ExprNode::Lit { value: Literal::Sym { value } } => value.as_str(),
                        _ => "",
                    };
                    match key {
                        "action" | "template" if strip_target => {
                            if let Some(sym) = render_target_symbol(v) {
                                *found_target = Some(sym);
                            }
                        }
                        "format" => {}
                        "formats" if extract_literal_formats(v).is_some() => {}
                        "locals" => {
                            extract_template_locals_value(
                                v,
                                locals_group,
                                template_locals,
                                source_items,
                                dynamic_locals_span,
                            );
                        }
                        _ => source_items.push(RenderSourceItem::OptionEntry {
                            arg_idx,
                            key: k.clone(),
                            val: v.clone(),
                        }),
                    }
                }
            }
            fn decompose_splat_merge(
                expr: &Expr,
                arg_idx: usize,
                is_erased: bool,
                strip_target: bool,
                found_target: &mut Option<Symbol>,
                locals_group: &mut usize,
                template_locals: &mut Vec<(usize, Symbol, Expr, bool)>,
                source_items: &mut Vec<RenderSourceItem>,
                dynamic_locals_span: &mut Option<Span>,
            ) {
                match &*expr.node {
                    ExprNode::Send { recv: Some(recv), method, args, block: None, .. }
                        if method.as_str() == "merge" && args.len() == 1 =>
                    {
                        decompose_splat_merge(
                            recv,
                            arg_idx,
                            is_erased,
                            strip_target,
                            found_target,
                            locals_group,
                            template_locals,
                            source_items,
                            dynamic_locals_span,
                        );
                        decompose_splat_merge(
                            &args[0],
                            arg_idx,
                            is_erased,
                            strip_target,
                            found_target,
                            locals_group,
                            template_locals,
                            source_items,
                            dynamic_locals_span,
                        );
                    }
                    ExprNode::Hash { entries, .. } => {
                        decompose_kwarg_entries(
                            entries,
                            arg_idx,
                            strip_target,
                            found_target,
                            locals_group,
                            template_locals,
                            source_items,
                            dynamic_locals_span,
                        );
                    }
                    _ => {
                        let splat = if is_erased {
                            let mut e = expr.clone();
                            e.decisions |= crate::expr::ERASED_KEYWORD_SPLAT;
                            e
                        } else {
                            Expr::new(
                                expr.span,
                                ExprNode::KeywordSplat { value: expr.clone() },
                            )
                        };
                        source_items.push(RenderSourceItem::TrailingArg { expr: splat });
                    }
                }
            }
            fn decompose_render_arg(
                a: &Expr,
                arg_idx: usize,
                strip_target: bool,
                found_target: &mut Option<Symbol>,
                locals_group: &mut usize,
                template_locals: &mut Vec<(usize, Symbol, Expr, bool)>,
                source_items: &mut Vec<RenderSourceItem>,
                dynamic_locals_span: &mut Option<Span>,
            ) {
                let is_erased = a.decisions & crate::expr::ERASED_KEYWORD_SPLAT != 0;
                match &*a.node {
                    ExprNode::Hash { entries, kwargs: true } => {
                        decompose_kwarg_entries(
                            entries,
                            arg_idx,
                            strip_target,
                            found_target,
                            locals_group,
                            template_locals,
                            source_items,
                            dynamic_locals_span,
                        );
                    }
                    ExprNode::ForwardKeywordsWithPairs { entries } => {
                        decompose_kwarg_entries(
                            entries,
                            arg_idx,
                            strip_target,
                            found_target,
                            locals_group,
                            template_locals,
                            source_items,
                            dynamic_locals_span,
                        );
                        source_items.push(RenderSourceItem::TrailingArg {
                            expr: Expr::new(a.span, ExprNode::ForwardKeywords),
                        });
                    }
                    ExprNode::KeywordSplat { value } => {
                        decompose_splat_merge(
                            value,
                            arg_idx,
                            false,
                            strip_target,
                            found_target,
                            locals_group,
                            template_locals,
                            source_items,
                            dynamic_locals_span,
                        );
                    }
                    _ if is_erased => {
                        decompose_splat_merge(
                            a,
                            arg_idx,
                            true,
                            strip_target,
                            found_target,
                            locals_group,
                            template_locals,
                            source_items,
                            dynamic_locals_span,
                        );
                    }
                    _ => {
                        source_items.push(RenderSourceItem::TrailingArg { expr: a.clone() });
                    }
                }
            }
            let (view_method, module_override): (Symbol, Option<String>) = match &*args[0].node {
                ExprNode::Lit { value: Literal::Sym { value } } => (value.clone(), None),
                ExprNode::Lit { value: Literal::Str { value } } => {
                    match value.rsplit_once('/') {
                        Some((dir, stem)) => (
                            Symbol::from(stem),
                            Some(crate::naming::camelize_path(
                                &crate::naming::snake_case(dir),
                            )),
                        ),
                        // Slashless string: current controller's module,
                        // falling back to a top-level view of that name
                        // when the module has no such template (the
                        // shared-404 idiom), using the format-qualified
                        // stem so a scoped sibling of another format never
                        // shadows the root HTML view.
                        None => {
                            let own_stem = qualified_stem_for_module(
                                args,
                                &module_name_owned,
                                value,
                                view_ivars,
                            );
                            let own_key = (module_name_owned.clone(), own_stem);
                            let root_stem = qualified_stem_for_module(args, "", value, view_ivars);
                            let root_key = (String::new(), root_stem);
                            let module = if has_own_module && view_ivars.contains_key(&own_key) {
                                None
                            } else if view_ivars.contains_key(&root_key) {
                                Some(String::new())
                            } else {
                                None
                            };
                            (Symbol::from(value.as_str()), module)
                        }
                    }
                }
                ExprNode::Hash { entries, kwargs: true } => {
                    let mut name: Option<Symbol> = None;
                    let callback = entries.iter().find_map(|(key, value)| {
                        matches!(&*key.node, ExprNode::Lit { value: Literal::Sym { value } }
                            if value.as_str() == "callback").then_some(value)
                    });
                    let jsonp = callback.is_some_and(|value| matches!(&*value.node,
                        ExprNode::Lit { value: Literal::Str { value } } if !value.trim().is_empty()));
                    // `template:` / `action:` naming a value only the
                    // running program knows (`render(template: template)`
                    // with `template` a local).
                    let mut dynamic_template: Option<Expr> = None;
                    // (expr, content_type-to-tag) — html carries None
                    // (text/html is the runtime default).
                    let mut body: Option<(Expr, Option<&str>)> = None;
                    // Not the last mode written: Rails asks the renderers first, then these in their own order,
                    // and `action:` only names a template when `template:` does not.
                    let mode = |key: &str| render_mode_value(entries, key);
                    let given = render_modes(entries);
                    let winner = given.first().copied().unwrap_or("");
                    let falsy = |v: &Expr| matches!(&*v.node, ExprNode::Lit { value: Literal::Nil | Literal::Bool { value: false } });
                    if render_modes_are_open(entries) {
                        if render_picked_at_run_time(entries) && !to_string && args.len() == 1 {
                            return Some(Expr::new(e.span, ExprNode::Send {
                                recv: None,
                                method: Symbol::from("render_keyword_options"),
                                args: args.clone(),
                                block: None,
                                parenthesized: true,
                            }));
                        }
                        return None;
                    }
                    let mut rest: Vec<(Expr, Expr)> = Vec::new();
                    for (k, v) in entries {
                        let key = match &*k.node {
                            ExprNode::Lit { value: Literal::Sym { value } } => value.as_str(),
                            _ => "",
                        };
                        match key {
                            // `template:` names a template the same way
                            // `action:` does, usually slashed — Rails'
                            // own `allow_browser` fallback is `render
                            // template: "sessions/incompatible_browser"`
                            // in campfire. The slash is resolved below.
                            _ if key != winner && given.contains(&key) => {}
                            "action" | "template" => {
                                name = render_target_symbol(v);
                                if name.is_none() {
                                    dynamic_template = Some(v.clone());
                                }
                            }
                            // `render html:` / `render plain:` — a body
                            // expression, not a template name. Normalized
                            // below to the positional-body form the runtime
                            // render takes. Rails ESCAPES an html: body
                            // unless it's marked safe, and lobsters'
                            // about_controller writes BOTH in one file
                            // (`html: ("<h1>A mystery.")` escaped,
                            // `html: (…).html_safe` not).
                            //
                            // A body that says `.html_safe` right here
                            // answers the escape question at this site, so
                            // the pair cancels: emit the value bare. The
                            // old form leaned on the CRuby overlay's
                            // SafeString to make `html_escape(x.html_safe)`
                            // a pass-through at RUNTIME, which is a
                            // CRuby-only fact — under AOT it was two
                            // separate bugs, `String#html_safe` raising
                            // (every /u visit) and, had it not raised, a
                            // body escaped that Rails leaves alone.
                            "html" => {
                                let safe = unwrap_html_safe(v);
                                let expr = safe.unwrap_or_else(|| html_escape_call(v));
                                body = Some((expr, None))
                            }
                            "plain" => body = Some((v.clone(), Some("text/plain"))),
                            "xml" => {
                                let is_str = matches!(v.ty.as_ref(), Some(Ty::Str))
                                    || matches!(
                                        &*v.node,
                                        ExprNode::Lit { value: Literal::Str { .. } }
                                            | ExprNode::StringInterp { .. }
                                    );
                                if is_str {
                                    body = Some((v.clone(), Some("application/xml")));
                                } else {
                                    let mut d = crate::lower::residue_diagnostic(
                                        "controller_render",
                                        "render_xml_non_string",
                                        k.span,
                                        "xml_serializer_not_modelled",
                                        "`render xml:` with a non-String value is not lowered: XML serialization (`#to_xml`) is not modelled yet".into(),
                                    );
                                    d.severity = crate::diagnostic::Severity::Error;
                                    crate::emit::diagnostics::push(d);
                                    return None;
                                }
                            }
                            // `render body:` sends its value as it is: no
                            // escape and no layout, as `plain:`, under the
                            // response's default type unless the call names
                            // one (an explicit `content_type:` wins below).
                            "body" => {
                                // Rails sends the body as a String (`nil` is "",
                                // 123 is "123"); only a String is sent as it is,
                                // anything else keeps the call as written.
                                if !to_string && matches!(&*v.node, ExprNode::Lit { value: Literal::Nil }) {
                                    body = Some((str_lit(v.span, ""), Some("text/plain")));
                                    continue;
                                }
                                if !string_render_body(v) {
                                    return None;
                                }
                                body = Some((v.clone(), Some("text/plain")))
                            }
                            // Inline `render json: <expr>` — the body is
                            // the JSON encoding of the value. Encoding
                            // happens at runtime (JSON.generate for typed
                            // primitive collections; JsonRender.encode for
                            // values needing as_json/Time handling), because the
                            // value's shape is a runtime fact — for what
                            // reaches here. A value typed as a class with
                            // declared readers never does: `as_json_poro`
                            // has already respelled that site as `render
                            // plain: v.as_json_str, content_type:
                            // "application/json"`, the writer's text.
                            "json" => {
                                // Not encoded again: Rails' json renderer sends a String as it is (`json.to_json unless json.kind_of?(String)`); `json_render_encode`'s other callers encode one.
                                let options = serialization_options(entries);
                                let mut encoded = match &options {
                                    Some(options) if matches!(v.ty.as_ref(), Some(Ty::Str)) => crate::lower::as_json_poro::evaluated_once(options, |_| v.clone()),
                                    // Not by the answer's type: a String an `as_json` returns is quoted, where a String rendered is the body.
                                    Some(options) => json_render_body_as(&crate::lower::as_json_poro::as_json_with(v, options), jsonp, may_be_str(v.ty.as_ref())),
                                    None if matches!(v.ty.as_ref(), Some(Ty::Str)) => v.clone(),
                                    None => json_render_body(v, jsonp),
                                };
                                if jsonp {
                                    encoded = Expr::new(v.span, ExprNode::Send {
                                        recv: Some(Expr::new(v.span, ExprNode::Const { path: vec![Symbol::from("JsonBuilder")] })),
                                        method: Symbol::from("jsonp"), args: vec![encoded, callback.unwrap().clone()],
                                        block: None, parenthesized: true,
                                    });
                                }
                                body = Some((encoded, Some(if jsonp { "text/javascript" } else { JSON_RESPONSE_TYPE })))
                            }
                            // Not the runtime `render`'s: it takes none, and the CRuby one dropped `except:`, sending the column.
                            "only" | "except" | "methods" | "include" if winner == "json" => {}
                            // The flattener's dispatch marker, read by
                            // `render_kwargs_have_format` above.
                            "format" => {}
                            "formats" if extract_literal_formats(v).is_some() => {}
                            "locals" => {
                                extract_template_locals_value(
                                    v,
                                    &mut locals_group,
                                    &mut template_locals,
                                    &mut source_items,
                                    &mut dynamic_locals_span,
                                );
                            }
                            _ => {
                                rest.push((k.clone(), v.clone()));
                                source_items.push(RenderSourceItem::OptionEntry {
                                    arg_idx: 0,
                                    key: k.clone(),
                                    val: v.clone(),
                                });
                            }
                        }
                    }
                    // Not answered as a string: Rails hands back an html-safe buffer, and no runtime marker carries
                    // that to the uses `rendered_html::settle` leaves here.
                    if to_string && winner == "html" {
                        let mut d = crate::lower::residue_diagnostic(
                            "controller_render",
                            "render_to_string_html",
                            e.span,
                            "html_safe_string_not_modelled",
                            "`render_to_string html:` is not lowered here: its result is html-safe, which no runtime marker carries to a use other than text or a `render html:` in the same action".into(),
                        );
                        d.severity = crate::diagnostic::Severity::Error;
                        crate::emit::diagnostics::push(d);
                        return None;
                    }
                    // Rails sends `text/html` beside any `html:` that is not nil or false, over the mode that wins,
                    // the call's own `content_type:` and a type the action set.
                    let html_type = mode("html").is_some_and(|v| !falsy(v));
                    if html_type && (winner != "html" || mode("content_type").is_some_and(plain_render_value)) {
                        rest.retain(|(key, _)| !matches!(&*key.node,
                            ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "content_type"));
                        if let Some((_, tag)) = &mut body {
                            *tag = Some("text/html");
                        }
                    }
                    if entries.iter().any(|(key, _)| matches!(&*key.node,
                        ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "json"))
                    {
                        if jsonp {
                            for (key, value) in &mut rest {
                                if matches!(&*key.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "content_type") {
                                    match &*value.node {
                                        ExprNode::Lit { value: Literal::Str { value: mime } }
                                            if mime == "application/json" || mime.strip_prefix("application/json;")
                                                .is_some_and(|parameters| parameters.trim_start().starts_with("charset=")) => {
                                            // Rails replaces the exact JSON media type, preserving
                                            // its existing charset. Non-charset parameters remain
                                            // part of Rails' media type and pass through unchanged.
                                            let suffix = &mime["application/json".len()..];
                                            *value = str_lit(value.span, &format!("text/javascript{suffix}"));
                                        }
                                        ExprNode::Lit { value: Literal::Str { .. } } => {}
                                        _ => {
                                            let mut d = crate::lower::residue_diagnostic("controller_render", "jsonp_content_type", value.span,
                                                "jsonp_content_type_not_modelled", "JSONP content_type must be a literal media type".into());
                                            d.severity = crate::diagnostic::Severity::Error;
                                            crate::emit::diagnostics::push(d);
                                        }
                                    }
                                }
                            }
                        }
                        // Literal blank callbacks do not wrap a response.
                        // Nonliteral callback options retain previous handling.
                        if callback.is_none_or(|v| matches!(&*v.node,
                            ExprNode::Lit { value: Literal::Str { .. } | Literal::Nil | Literal::Bool { value: false } })) {
                            rest.retain(|(key, _)| !matches!(&*key.node,
                                ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "callback"));
                        }
                        refuse_serializer_options(&mut rest);
                    }
                    if name.is_none() {
                        // Non-template render: `render html: X, layout:
                        // "application"` → `render(X, layout: …)` (the
                        // Ruby emit layout pass honors + strips `layout:`);
                        // `render plain: X, status: N` → `render(X,
                        // status: N, content_type: "text/plain")`. A
                        // `layout: false` entry is dropped (no layout is
                        // already the runtime default for a body render).
                        // Views are compiled to one method each, found by
                        // a name written in the source; one named at run
                        // time has none to call. It raises what a render
                        // of an unemitted template does, naming it.
                        if let (None, Some(template)) = (&body, &dynamic_template) {
                            let span = e.span;
                            return Some(Expr::new(
                                span,
                                ExprNode::Raise {
                                    value: Expr::new(
                                        span,
                                        ExprNode::Send {
                                            recv: Some(typed_exception_const(&["ActionView", "MissingTemplate"], span)),
                                            method: Symbol::from("new"),
                                            args: vec![Expr::new(
                                                span,
                                                ExprNode::Send {
                                                    recv: Some(template.clone()),
                                                    method: Symbol::from("to_s"),
                                                    args: Vec::new(),
                                                    block: None,
                                                    parenthesized: true,
                                                },
                                            )],
                                            block: None,
                                            parenthesized: true,
                                        },
                                    ),
                                },
                            ));
                        }
                        let Some((body_expr, tagged_content_type)) = body else { return None };
                        // `render_to_string(body: x)` is `x`: Rails sends
                        // a body as it is and leaves the response alone.
                        // Not only `body:`: `plain:` and a String `xml:` answer their string the same way, where
                        // `render(…)` would set the response and hand back nil.
                        if to_string {
                            // Rails applies `status:` and the other options
                            // to the response even here, which the bare
                            // body does not say: only a body with no other
                            // option than `layout:` is answered here.
                            if rest.iter().any(|(key, _)| !matches!(&*key.node,
                                ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "layout"))
                            {
                                return None;
                            }
                            // Rails evaluates `layout:` and selects any
                            // layout it names (`true` raises without one),
                            // which the bare body drops: only `false` and
                            // `nil` are dropped.
                            if rest.iter().any(|(_, value)| !matches!(&*value.node,
                                ExprNode::Lit { value: Literal::Bool { value: false } | Literal::Nil }))
                            {
                                return None;
                            }
                            return Some(body_expr);
                        }
                        rest.retain(|(k, v)| {
                            let is_layout_false = matches!(
                                &*k.node,
                                ExprNode::Lit { value: Literal::Sym { value } }
                                    if value.as_str() == "layout"
                            ) && matches!(
                                &*v.node,
                                ExprNode::Lit { value: Literal::Bool { value: false } }
                            );
                            !is_layout_false
                        });
                        let mut new_args = vec![body_expr];
                        if !rest.is_empty() {
                            new_args.push(Expr::new(
                                args[0].span,
                                ExprNode::Hash { entries: rest, kwargs: true },
                            ));
                        }
                        if let Some(ct) = tagged_content_type {
                            merge_or_append_kwarg(&mut new_args, "content_type", ct, e.span);
                        }
                        new_args.extend(args.iter().skip(1).cloned());
                        return Some(Expr::new(
                            e.span,
                            ExprNode::Send {
                                recv: None,
                                method: Symbol::from("render"),
                                args: new_args,
                                block: block.clone(),
                                parenthesized: true,
                            },
                        ));
                    }
                    let Some(n) = name else { return None };
                    // A slashed name names another module's view, as
                    // the slashed String form below does.
                    match n.as_str().rsplit_once('/') {
                        Some((dir, stem)) => (
                            Symbol::from(stem),
                            Some(crate::naming::camelize_path(&crate::naming::snake_case(dir))),
                        ),
                        None => (n, None),
                    }
                }
                ExprNode::KeywordSplat { .. }
                | ExprNode::ForwardKeywordsWithPairs { .. } => {
                    let mut name: Option<Symbol> = None;
                    decompose_render_arg(
                        &args[0],
                        0,
                        true,
                        &mut name,
                        &mut locals_group,
                        &mut template_locals,
                        &mut source_items,
                        &mut dynamic_locals_span,
                    );
                    let Some(n) = name else { return None };
                    match n.as_str().rsplit_once('/') {
                        Some((dir, stem)) => (
                            Symbol::from(stem),
                            Some(crate::naming::camelize_path(&crate::naming::snake_case(dir))),
                        ),
                        None => (n, None),
                    }
                }
                _ if args[0].decisions & crate::expr::ERASED_KEYWORD_SPLAT != 0 => {
                    let mut name: Option<Symbol> = None;
                    decompose_render_arg(
                        &args[0],
                        0,
                        true,
                        &mut name,
                        &mut locals_group,
                        &mut template_locals,
                        &mut source_items,
                        &mut dynamic_locals_span,
                    );
                    let Some(n) = name else { return None };
                    match n.as_str().rsplit_once('/') {
                        Some((dir, stem)) => (
                            Symbol::from(stem),
                            Some(crate::naming::camelize_path(&crate::naming::snake_case(dir))),
                        ),
                        None => (n, None),
                    }
                }
                _ => return None,
            };
            // Which Views module owns the target template — the
            // current controller's by default; the slashed / top-level
            // String forms override (empty string = the root `Views`
            // module).
            if module_override.is_none() && !has_own_module {
                return None;
            }
            let has_module_override = module_override.is_some();
            let render_module: String =
                module_override.unwrap_or_else(|| module_name_owned.clone());
            // View-driven arg list: an action view's params are exactly the
            // @ivars it reads, so pass `@<name>` for each (matching the
            // generated view signature). Look up by the html action stem
            // (before the `_json` rename below). Falls back to the
            // controller's in-scope ivars when the view isn't in the map
            // (json/jbuilder views, or a render with no matching template).
            // The turbo_stream marker has to be read BEFORE the lookup:
            // its contract is keyed by the format-qualified stem
            // (`create_turbo_stream`), the same name the view lowers to.
            let resolved_fmt = resolve_render_format_for_module(
                args,
                &render_module,
                view_method.as_str(),
                view_ivars,
            );
            let is_turbo_stream = resolved_fmt == Some("turbo_stream");
            let is_svg = resolved_fmt == Some("svg");
            let is_js = resolved_fmt == Some("js");
            let is_json = resolved_fmt == Some("json");
            let is_css = resolved_fmt == Some("css");
            let css_qualified = is_css
                && view_ivars.contains_key(&(render_module.clone(), format!("{}_css", view_method.as_str())));
            let is_md = resolved_fmt == Some("md");
            let feed_fmt = resolved_fmt.filter(|f| matches!(*f, "rss" | "atom" | "xml"));
            let feed_qualified = feed_fmt.is_some_and(|f| {
                view_ivars.contains_key(&(render_module.clone(), format!("{}_{f}", view_method.as_str())))
            });
            let contract_stem = if let (Some(f), true) = (feed_fmt, feed_qualified) {
                format!("{}_{f}", view_method.as_str())
            } else if is_turbo_stream {
                format!("{}_turbo_stream", view_method.as_str())
            } else if is_svg {
                format!("{}_svg", view_method.as_str())
            } else if css_qualified {
                format!("{}_css", view_method.as_str())
            } else if is_js {
                format!("{}_js", view_method.as_str())
            } else if is_md {
                format!("{}_md", view_method.as_str())
            } else if is_json {
                // Same reason the two above are qualified: the contract
                // is keyed by the FORMAT-QUALIFIED stem. Asking for the
                // bare stem here found the HTML view's contract when
                // there was one and NOTHING when there wasn't — and
                // "nothing" fell through to the controller's own
                // assigned ivars, which for campfire's autocomplete is
                // the empty set (`@page` is assigned inside a runtime
                // method). The call site then passed no arguments to a
                // view that declared one.
                format!("{}_json", view_method.as_str())
            } else {
                view_method.as_str().to_string()
            };
            let mut contract = view_ivars.get(&(render_module.clone(), contract_stem.clone()));
            // A template that exists ONLY as jbuilder is still a
            // template, and an explicit `render :show` naming one
            // carries no `format:` kwarg to key on — the marker the
            // three qualified stems above rely on is planted by the
            // respond_to flattener, and nothing plants it here.
            // campfire's `Messages::Boosts::ByBotsController#create`
            // ends `render :show, status: :created` and its only `show`
            // is `show.json.jbuilder`: the bare-stem lookup missed, and
            // the render became a MissingTemplate raise for a template
            // that is right there. Same trap the `svg` note above
            // describes, entered from the other side.
            let mut json_only = false;
            if contract.is_none() && !is_json && !is_turbo_stream && !is_svg && !is_css && !is_md {
                let json_stem = format!("{}_json", view_method.as_str());
                if let Some(c) = view_ivars.get(&(render_module.clone(), json_stem)) {
                    contract = Some(c);
                    json_only = true;
                }
            }
            // A render whose target isn't among the emitted action
            // views means the template doesn't exist in the source
            // tree. Rails raises ActionView::MissingTemplate there — and
            // lobsters' about/privacy actions rescue it as their NORMAL
            // path (hardcoded-fallback pages). Emitting the Views call
            // anyway would be a NoMethodError no rescue catches.
            //
            // The `!is_json` escape this used to carry was written when
            // a jbuilder view had NO entry in `view_ivars` to find, so a
            // json render always missed and always had to be let
            // through. It has one now — that is what `contract_stem`
            // qualifies the lookup for — so a json render that finds
            // nothing under the `_json` stem is naming a template that
            // really is absent, and letting it through emits a call to a
            // view method nobody defines. campfire's
            // `MessagesController#update` gained a `format.json { render
            // :show }` and `messages/` holds no `show.json.jbuilder`
            // (only `messages/by_bots/` does), so the emit called
            // `Views::Messages.show_json` — which spinel refuses at
            // compile time and CRuby answers with NoMethodError.
            //
            // Rails renders it for the SUBCLASS, whose view prefixes
            // reach `messages/by_bots/show.json.jbuilder` through an
            // inherited action. That is per-instance template
            // resolution, and this lowering has one body per DEFINING
            // controller. When an inheritor's views DO hold the
            // template, the resolution is a virtual call: the body
            // asks `self.__template_<stem>` for the rendered string,
            // this controller defines that hook as the raise Rails
            // gives it, and each inheritor that has the template
            // overrides it with its own `Views::…` call
            // (`subclass_template_hooks` in mod.rs). Ruby's method
            // lookup is exactly Rails' view-prefix lookup here, and
            // both emit families dispatch it. No inheritor has it
            // either: the honest answer is the raise, not a call that
            // resolves nowhere.
            let mut subclass_hook: Option<Symbol> = None;
            let explicit_fmt: Option<String> = if let (Some(f), true) = (feed_fmt, feed_qualified) {
                Some(f.to_string())
            } else if is_turbo_stream {
                Some("turbo_stream".to_string())
            } else if is_svg {
                Some("svg".to_string())
            } else if css_qualified {
                Some("css".to_string())
            } else if is_js {
                Some("js".to_string())
            } else if is_md {
                Some("md".to_string())
            } else if is_json {
                Some("json".to_string())
            } else {
                None
            };
            if contract.is_none() {
                let mut stems: Vec<(String, bool)> = vec![(contract_stem.clone(), false)];
                if !is_json && !is_turbo_stream && !is_svg && !is_css && !is_md {
                    stems.push((format!("{}_json", view_method.as_str()), true));
                }
                'stems: for (stem, via_json_only) in stems {
                    for m in inheritor_modules {
                        if let Some(c) = view_ivars.get(&(m.clone(), stem.clone())) {
                            contract = Some(c);
                            json_only = via_json_only;
                            let resolved_fmt = if via_json_only {
                                Some("json".to_string())
                            } else {
                                explicit_fmt.clone()
                            };
                            record_subclass_hook_target(&stem, view_method.as_str(), resolved_fmt);
                            subclass_hook = Some(subclass_template_hook_name(&stem));
                            break 'stems;
                        }
                    }
                }
            } else if !has_module_override
                // Not for a parent with a JSON template alone: the hook is named for the other, which this one has not.
                && !json_only
                && !inheritor_modules.is_empty()
                && inheritor_modules
                    .iter()
                    .any(|m| view_ivars.contains_key(&(m.clone(), contract_stem.clone())))
            {
                // A concrete parent AND one or more subclasses both ship this
                // template (e.g. `ComponentPublicationsController` and
                // `PublicationsController < ComponentPublicationsController`
                // both having `new.html.erb`, reached via an inherited
                // `render :new` in a shared concern). Dispatch through
                // `self.__template_<stem>` so the parent renders its own view
                // and subclasses override it with theirs.
                record_subclass_hook_target(&contract_stem, view_method.as_str(), explicit_fmt);
                subclass_hook = Some(subclass_template_hook_name(&contract_stem));
            }
            if contract.is_none() {
                return Some(Expr::new(
                    e.span,
                    ExprNode::Raise {
                        value: Expr::new(
                            e.span,
                            ExprNode::Send {
                                recv: Some(typed_exception_const(
                                    &["ActionView", "MissingTemplate"],
                                    e.span,
                                )),
                                method: Symbol::from("new"),
                                args: vec![str_lit(e.span, view_method.as_str())],
                                block: None,
                                parenthesized: true,
                            },
                        ),
                    },
                ));
            }
            let resolved_ivars: Vec<Symbol> = contract
                .map(|c| c.ivars.clone())
                .unwrap_or_else(|| ivars.clone());
            // Pass action_name/controller_name literals only to views whose
            // contract records that they reference them (so views that don't
            // get no extra args — no arity mismatch).
            let pass_action_name = contract.map(|c| c.uses_action_name).unwrap_or(false);
            let pass_controller_name = contract.map(|c| c.uses_controller_name).unwrap_or(false);
            let pass_path_parameters = contract.map(|c| c.uses_path_parameters).unwrap_or(false);
            // Peek at the trailing kwarg-Hash for a `format: :json`
            // marker that the respond_to flattener planted. If
            // present, route to `<sym>_json` view and tag the outer
            // render with `content_type: "application/json"`. The
            // marker drops out of the rewritten kwargs so it doesn't
            // leak past the lowerer.
            // Format marker planted by the respond_to flattener /
            // implicit-render synthesis. Routes to the format-qualified
            // view method and tags the outer render's content type. The
            // marker drops out of the rewritten kwargs so it doesn't leak
            // past the lowerer.
            // jbuilder templates never reference notice/alert, so the
            // `_json` variant skips the flash extras below. A
            // turbo_stream template is an ordinary ERB view lowered
            // through the normal path, so it takes them like html does.
            let json_format = is_json || json_only;
            let (view_method, content_type) =
                if is_turbo_stream {
                    (
                        Symbol::from(format!("{}_turbo_stream", view_method.as_str())),
                        Some(crate::lower::controller::body::mime_for_format("turbo_stream")),
                    )
                } else if json_format {
                    (
                        Symbol::from(format!("{}_json", view_method.as_str())),
                        Some(JSON_RESPONSE_TYPE),
                    )
                } else if is_svg {
                    // campfire's avatar initials. Same shape as the two
                    // above — format-qualified view method, MIME from the
                    // shared table so this arm and `mime_for_format`
                    // cannot disagree about what an svg is.
                    (
                        Symbol::from(format!("{}_svg", view_method.as_str())),
                        Some(crate::lower::controller::body::mime_for_format("svg")),
                    )
                } else if is_css {
                    // Mastodon's `custom_css#show` — same shape as
                    // `svg`, but the view method is the qualified one
                    // only when `show.css.erb` actually exists
                    // (`css_qualified`); otherwise the action's only
                    // (format-agnostic) template answers, same as
                    // `feed_fmt` below falls back for rss/atom/xml.
                    // The MIME is `text/css` either way — that's the
                    // whole point of `render content_type: :css` with
                    // no template name.
                    let m = if css_qualified {
                        Symbol::from(format!("{}_css", view_method.as_str()))
                    } else {
                        view_method
                    };
                    (m, Some(crate::lower::controller::body::mime_for_format("css")))
                } else if is_js {
                    (
                        Symbol::from(format!("{}_js", view_method.as_str())),
                        Some(crate::lower::controller::body::mime_for_format("js")),
                    )
                } else if is_md {
                    (
                        Symbol::from(format!("{}_md", view_method.as_str())),
                        Some(crate::lower::controller::body::mime_for_format("md")),
                    )
                } else if let Some(f) = feed_fmt {
                    // The feed's MIME either way; the method is the
                    // qualified one only when that template exists.
                    let m = if feed_qualified {
                        Symbol::from(format!("{}_{f}", view_method.as_str()))
                    } else {
                        view_method
                    };
                    (m, Some(crate::lower::controller::body::mime_for_format(f)))
                } else {
                    (view_method, None)
                };
            let mut view_args: Vec<Expr> = resolved_ivars
                .iter()
                .map(|n| ivar(n.as_str(), e.span))
                .collect();
            // Every view's signature carries `notice = nil, alert = nil`
            // as trailing extra params (uniform shape; see
            // `view_to_library/extra_params.rs`). Pass `@flash[:notice]`
            // and `@flash[:alert]` from the controller so views that
            // render flash messages receive them. Views that don't
            // reference flash get unused-local args — harmless under
            // any target's emit.
            //
            // The jbuilder lowerer does NOT plumb flash extras (json
            // templates never reference notice/alert), so for the
            // `_json` view variant we pass just the ivars.
            // Also collect trailing kwargs/options and `locals:` in exact
            // source order so we can preserve left-to-right evaluation between
            // response options (`status:`, `location:`, `**opts`) and `locals:`.
            for (offset, a) in args.iter().skip(1).enumerate() {
                let arg_idx = offset + 1;
                let mut ignored_target = None;
                decompose_render_arg(
                    a,
                    arg_idx,
                    false,
                    &mut ignored_target,
                    &mut locals_group,
                    &mut template_locals,
                    &mut source_items,
                    &mut dynamic_locals_span,
                );
            }
            if let Some(span) = dynamic_locals_span {
                let mut d = crate::lower::residue_diagnostic(
                    "controller_render",
                    "render_locals",
                    span,
                    "dynamic_template_locals_not_modelled",
                    "template render `locals:` must be a Hash literal with literal Symbol or String keys".into(),
                );
                d.severity = crate::diagnostic::Severity::Error;
                crate::emit::diagnostics::push(d);
            }
            let is_jbuilder = contract.map(|c| c.is_jbuilder).unwrap_or(json_format);
            let mut local_eval_binds: Vec<Expr> = Vec::new();
            let mut bound_refs: Vec<Option<Expr>> = vec![None; template_locals.len()];
            let mut hook_winners: Vec<(Symbol, usize)> = Vec::new();
            let mut direct_winners: Vec<Option<usize>> = Vec::new();
            if subclass_hook.is_none() && !is_jbuilder {
                view_args.push(flash_lookup(e.span, "notice"));
                view_args.push(flash_lookup(e.span, "alert"));
                if pass_action_name {
                    view_args.push(if is_action {
                        str_lit(e.span, &current_action)
                    } else {
                        Expr::new(e.span, ExprNode::Send {
                            recv: Some(Expr::new(e.span, ExprNode::SelfRef)),
                            method: Symbol::from("action_name"),
                            args: vec![],
                            block: None,
                            parenthesized: true,
                        })
                    });
                }
                if pass_controller_name {
                    view_args.push(if is_action {
                        str_lit(e.span, &controller_name)
                    } else {
                        Expr::new(e.span, ExprNode::Send {
                            recv: Some(Expr::new(e.span, ExprNode::SelfRef)),
                            method: Symbol::from("controller_name"),
                            args: vec![],
                            block: None,
                            parenthesized: true,
                        })
                    });
                }
                if pass_path_parameters {
                    view_args.push(view_path_parameters(overlaid, e.span));
                }
            }
            // For a virtual subclass hook, build and pass the locals hash
            // independently of the first matching descendant's `is_jbuilder`
            // flag so mixed jbuilder + ERB descendants each bind what they need.
            if subclass_hook.is_some() || !is_jbuilder {
                let non_lit_source: Vec<usize> = template_locals
                    .iter()
                    .enumerate()
                    .filter(|(_, (_, _, v, _))| !matches!(&*v.node, ExprNode::Lit { .. }))
                    .map(|(idx, _)| idx)
                    .collect();
                let local_order_changed = if subclass_hook.is_some() {
                    for (idx, (grp, k, _, _)) in template_locals.iter().enumerate() {
                        if *grp == locals_group
                            && template_locals
                                .iter()
                                .rposition(|(og, ok, _, _)| *og == locals_group && ok == k)
                                == Some(idx)
                        {
                            hook_winners.push((k.clone(), idx));
                        }
                    }
                    let hook_non_lit: Vec<usize> = hook_winners
                        .iter()
                        .map(|(_, idx)| *idx)
                        .filter(|idx| !matches!(&*template_locals[*idx].2.node, ExprNode::Lit { .. }))
                        .collect();
                    hook_non_lit != non_lit_source
                } else if let Some(c) = contract {
                    direct_winners = c
                        .locals
                        .iter()
                        .map(|(local_name, _)| {
                            template_locals
                                .iter()
                                .rposition(|(grp, k, _, _)| *grp == locals_group && k == local_name)
                        })
                        .collect();
                    let non_lit_emitted: Vec<usize> = direct_winners
                        .iter()
                        .flatten()
                        .copied()
                        .filter(|idx| !matches!(&*template_locals[*idx].2.node, ExprNode::Lit { .. }))
                        .collect();
                    non_lit_emitted != non_lit_source
                } else {
                    false
                };
                let has_non_lit_option = source_items.iter().any(|item| match item {
                    RenderSourceItem::OptionEntry { val, .. } => {
                        !matches!(&*val.node, ExprNode::Lit { .. })
                    }
                    RenderSourceItem::TrailingArg { expr } => match &*expr.node {
                        ExprNode::KeywordSplat { value } => {
                            !matches!(&*value.node, ExprNode::Lit { .. })
                        }
                        ExprNode::ForwardKeywordsWithPairs { entries } => entries
                            .iter()
                            .any(|(_, v)| !matches!(&*v.node, ExprNode::Lit { .. })),
                        ExprNode::ForwardKeywords => false,
                        _ => !matches!(&*expr.node, ExprNode::Lit { .. }),
                    },
                    RenderSourceItem::Local(_) => false,
                });
                let has_computed_local = template_locals.iter().any(|(_, _, v, compacted)| {
                    (*compacted && !matches!(&*v.node, ExprNode::Lit { .. }))
                        || !matches!(
                            &*v.node,
                            ExprNode::Lit { .. } | ExprNode::Var { .. } | ExprNode::Ivar { .. }
                        )
                });
                let has_non_lit_formats = source_items.iter().any(|item| match item {
                    RenderSourceItem::OptionEntry { key, val, .. } => {
                        matches!(
                            &*key.node,
                            ExprNode::Lit { value: Literal::Sym { value } }
                                if value.as_str() == "formats"
                        ) && !matches!(&*val.node, ExprNode::Lit { .. })
                    }
                    _ => false,
                });
                let needs_hoist = local_order_changed
                    || has_computed_local
                    || has_non_lit_formats
                    || has_non_lit_option;
                if needs_hoist {
                    for item in &mut source_items {
                        match item {
                            RenderSourceItem::Local(idx) => {
                                let v = &template_locals[*idx].2;
                                if !matches!(&*v.node, ExprNode::Lit { .. }) {
                                    let var_name = alloc_temp("_rh_local");
                                    hoisted.borrow_mut().insert(var_name.clone());
                                    local_eval_binds.push(Expr::new(
                                        v.span,
                                        ExprNode::Assign {
                                            target: LValue::Var {
                                                id: VarId(0),
                                                name: var_name.clone(),
                                            },
                                            value: v.clone(),
                                        },
                                    ));
                                    bound_refs[*idx] = Some(Expr::new(
                                        v.span,
                                        ExprNode::Var {
                                            id: VarId(0),
                                            name: var_name,
                                        },
                                    ));
                                }
                            }
                            RenderSourceItem::OptionEntry { val, .. } => {
                                if !matches!(&*val.node, ExprNode::Lit { .. }) {
                                    let var_name = alloc_temp("_rh_opt");
                                    let span = val.span;
                                    local_eval_binds.push(Expr::new(
                                        span,
                                        ExprNode::Assign {
                                            target: LValue::Var {
                                                id: VarId(0),
                                                name: var_name.clone(),
                                            },
                                            value: val.clone(),
                                        },
                                    ));
                                    *val = Expr::new(
                                        span,
                                        ExprNode::Var {
                                            id: VarId(0),
                                            name: var_name,
                                        },
                                    );
                                }
                            }
                            RenderSourceItem::TrailingArg { expr } => {
                                let is_erased_splat =
                                    expr.decisions & crate::expr::ERASED_KEYWORD_SPLAT != 0;
                                let mut handled = false;
                                match &mut *expr.node {
                                    ExprNode::KeywordSplat { value } => {
                                        handled = true;
                                        if !matches!(&*value.node, ExprNode::Lit { .. }) {
                                            let var_name = alloc_temp("_rh_opt");
                                            let span = value.span;
                                            // Materialize a fresh keyword Hash copy at the splat's
                                            // original position so later local expressions mutating
                                            // the source Hash cannot alter this splat's entries.
                                            let snapshot = materialize_kwarg_splat(value.clone(), span);
                                            local_eval_binds.push(Expr::new(
                                                span,
                                                ExprNode::Assign {
                                                    target: LValue::Var {
                                                        id: VarId(0),
                                                        name: var_name.clone(),
                                                    },
                                                    value: snapshot,
                                                },
                                            ));
                                            *value = Expr::new(
                                                span,
                                                ExprNode::Var {
                                                    id: VarId(0),
                                                    name: var_name,
                                                },
                                            );
                                        }
                                    }
                                    ExprNode::ForwardKeywordsWithPairs { entries } => {
                                        handled = true;
                                        for (_, val) in entries {
                                            if !matches!(&*val.node, ExprNode::Lit { .. }) {
                                                let var_name = alloc_temp("_rh_opt");
                                                let span = val.span;
                                                local_eval_binds.push(Expr::new(
                                                    span,
                                                    ExprNode::Assign {
                                                        target: LValue::Var {
                                                            id: VarId(0),
                                                            name: var_name.clone(),
                                                        },
                                                        value: val.clone(),
                                                    },
                                                ));
                                                *val = Expr::new(
                                                    span,
                                                    ExprNode::Var {
                                                        id: VarId(0),
                                                        name: var_name,
                                                    },
                                                );
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                                if !handled
                                    && !matches!(&*expr.node, ExprNode::Lit { .. } | ExprNode::ForwardKeywords)
                                {
                                    let var_name = alloc_temp("_rh_opt");
                                    let span = expr.span;
                                    let value = if is_erased_splat {
                                        let mut rhs = expr.clone();
                                        rhs.decisions &= !crate::expr::ERASED_KEYWORD_SPLAT;
                                        materialize_kwarg_splat(rhs, span)
                                    } else {
                                        expr.clone()
                                    };
                                    local_eval_binds.push(Expr::new(
                                        span,
                                        ExprNode::Assign {
                                            target: LValue::Var {
                                                id: VarId(0),
                                                name: var_name.clone(),
                                            },
                                            value,
                                        },
                                    ));
                                    let mut replacement = Expr::new(
                                        span,
                                        ExprNode::Var {
                                            id: VarId(0),
                                            name: var_name,
                                        },
                                    );
                                    if is_erased_splat {
                                        replacement.decisions |= crate::expr::ERASED_KEYWORD_SPLAT;
                                    }
                                    *expr = replacement;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                if subclass_hook.is_none()
                    && !is_jbuilder
                    && let Some(c) = contract
                {
                    for ((_, needs_presence), winner) in c.locals.iter().zip(direct_winners.iter())
                    {
                        let (arg, presence) = match winner {
                            Some(idx) => {
                                let val = bound_refs[*idx]
                                    .clone()
                                    .unwrap_or_else(|| template_locals[*idx].2.clone());
                                let is_compacted = template_locals[*idx].3;
                                let pres = if is_compacted {
                                    match &*val.node {
                                        ExprNode::Lit { value: Literal::Nil } => Expr::new(
                                            e.span,
                                            ExprNode::Lit { value: Literal::Bool { value: false } },
                                        ),
                                        ExprNode::Lit { .. } => Expr::new(
                                            e.span,
                                            ExprNode::Lit { value: Literal::Bool { value: true } },
                                        ),
                                        _ => Expr::new(
                                            e.span,
                                            ExprNode::Send {
                                                recv: Some(Expr::new(
                                                    e.span,
                                                    ExprNode::Send {
                                                        recv: Some(val.clone()),
                                                        method: Symbol::from("nil?"),
                                                        args: vec![],
                                                        block: None,
                                                        parenthesized: false,
                                                    },
                                                )),
                                                method: Symbol::from("!"),
                                                args: vec![],
                                                block: None,
                                                parenthesized: false,
                                            },
                                        ),
                                    }
                                } else {
                                    Expr::new(
                                        e.span,
                                        ExprNode::Lit { value: Literal::Bool { value: true } },
                                    )
                                };
                                (val, pres)
                            }
                            None => (
                                Expr::new(e.span, ExprNode::Lit { value: Literal::Nil }),
                                Expr::new(
                                    e.span,
                                    ExprNode::Lit { value: Literal::Bool { value: false } },
                                ),
                            ),
                        };
                        view_args.push(arg);
                        if *needs_presence {
                            view_args.push(presence);
                        }
                    }
                }
            }
            // Digit-leading stems (`about/404`) carry a `_` prefix on the
            // method — must match the def-site naming in view_to_library.
            let view_method = crate::lower::view::view_method_name(view_method.as_str());
            let view_call = match subclass_hook {
                Some(hook) => {
                    let hook_args = if !hook_winners.is_empty() {
                        let any_compacted = hook_winners.iter().any(|(_, idx)| template_locals[*idx].3);
                        let entries: Vec<(Expr, Expr)> = hook_winners
                            .iter()
                            .map(|(k, idx)| {
                                let val = bound_refs[*idx]
                                    .clone()
                                    .unwrap_or_else(|| template_locals[*idx].2.clone());
                                (str_lit(e.span, k.as_str()), val)
                            })
                            .collect();
                        let hash = Expr::new(e.span, ExprNode::Hash { entries, kwargs: false });
                        let hash = if any_compacted {
                            Expr::new(
                                e.span,
                                ExprNode::Send {
                                    recv: Some(hash),
                                    method: Symbol::from("compact"),
                                    args: vec![],
                                    block: None,
                                    parenthesized: false,
                                },
                            )
                        } else {
                            hash
                        };
                        vec![hash]
                    } else {
                        vec![]
                    };
                    Expr::new(
                        e.span,
                        ExprNode::Send {
                            recv: None,
                            method: hook,
                            args: hook_args,
                            block: None,
                            parenthesized: true,
                        },
                    )
                }
                None => Expr::new(
                    e.span,
                    ExprNode::Send {
                        recv: Some(if render_module.is_empty() {
                            const_path(&["Views"], e.span)
                        } else {
                            const_path(&["Views", &render_module], e.span)
                        }),
                        method: view_method,
                        args: view_args,
                        block: None,
                        parenthesized: true,
                    },
                ),
            };
            let wrap_binds = |result: Expr| -> Expr {
                if local_eval_binds.is_empty() {
                    result
                } else {
                    let mut exprs = local_eval_binds;
                    exprs.push(result);
                    Expr::new(e.span, ExprNode::Seq { exprs })
                }
            };
            if to_string {
                // `render_to_string action: "tree"` — the view call IS
                // the string; response options don't apply.
                let mut view_call = view_call;
                let bare = source_items.iter().any(|item| {
                    matches!(item, RenderSourceItem::OptionEntry { key, val, .. }
                        if matches!(&*key.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "layout")
                            && matches!(&*val.node, ExprNode::Lit { value: Literal::Bool { value: false } | Literal::Nil }))
                });
                // Nor a template of another format: the layouts here are HTML's.
                if !bare && content_type.is_none() {
                    view_call.decisions |= crate::expr::STRING_IN_LAYOUT;
                }
                return Some(wrap_binds(view_call));
            }
            let mut new_args = vec![view_call];
            let mut pending_hash: Option<(usize, Vec<(Expr, Expr)>)> = None;
            for item in source_items {
                match item {
                    RenderSourceItem::OptionEntry { arg_idx, key, val } => {
                        match &mut pending_hash {
                            Some((cur_idx, entries)) if *cur_idx == arg_idx => {
                                entries.push((key, val));
                            }
                            _ => {
                                if let Some((prev_idx, entries)) = pending_hash.take() {
                                    new_args.push(Expr::new(
                                        args[prev_idx].span,
                                        ExprNode::Hash { entries, kwargs: true },
                                    ));
                                }
                                pending_hash = Some((arg_idx, vec![(key, val)]));
                            }
                        }
                    }
                    RenderSourceItem::TrailingArg { expr } => {
                        if let Some((prev_idx, entries)) = pending_hash.take() {
                            new_args.push(Expr::new(
                                args[prev_idx].span,
                                ExprNode::Hash { entries, kwargs: true },
                            ));
                        }
                        new_args.push(expr);
                    }
                    RenderSourceItem::Local(_) => {}
                }
            }
            if let Some((prev_idx, entries)) = pending_hash.take() {
                new_args.push(Expr::new(
                    args[prev_idx].span,
                    ExprNode::Hash { entries, kwargs: true },
                ));
            }
            if let Some(ct) = content_type {
                merge_or_append_kwarg(&mut new_args, "content_type", ct, e.span);
            }
            Some(wrap_binds(Expr::new(
                e.span,
                ExprNode::Send {
                    recv: None,
                    method: Symbol::from("render"),
                    args: new_args,
                    block: block.clone(),
                    parenthesized: true,
                },
            )))
        }
        _ => None,
    };
    let expr = &lower_rendered_values(expr, &lower);
    let mut out = map_expr(expr, &lower);
    // `render json: { html: render_to_string(partial: "x") }`: `map_expr` does not enter what it replaces.
    out = map_expr(&out, &|e| match &*e.node {
        ExprNode::Send { recv: None, method, .. } if method.as_str() == "render_to_string" => lower(e),
        _ => None,
    });
    // Each round lowers the renders the last one bound, whose own locals it may bind in turn.
    loop {
        let bound = std::mem::take(&mut *hoisted.borrow_mut());
        if bound.is_empty() {
            return out;
        }
        out = lower_hoisted_renders(&out, &bound, &lower);
    }
}

std::thread_local! {
    static SUBCLASS_HOOK_TARGETS: std::cell::RefCell<crate::det::HashMap<String, (String, Option<String>)>> =
        std::cell::RefCell::new(crate::det::HashMap::default());
}

pub(super) fn clear_subclass_hook_targets() {
    SUBCLASS_HOOK_TARGETS.with(|m| m.borrow_mut().clear());
}

pub(super) fn take_subclass_hook_targets() -> crate::det::HashMap<String, (String, Option<String>)> {
    SUBCLASS_HOOK_TARGETS.with(|m| std::mem::take(&mut *m.borrow_mut()))
}

fn record_subclass_hook_target(stem: &str, template: &str, format: Option<String>) {
    SUBCLASS_HOOK_TARGETS.with(|m| {
        m.borrow_mut()
            .entry(stem.to_string())
            .or_insert_with(|| (template.to_string(), format));
    });
}

/// `render plain: render_to_string(…)`: `map_expr` does not enter what it replaces, so the string a render sends is
/// lowered ahead of the render.
fn lower_rendered_values(expr: &Expr, lower: &dyn Fn(&Expr) -> Option<Expr>) -> Expr {
    fn holds(e: &Expr) -> bool {
        let mut found = matches!(&*e.node, ExprNode::Send { recv: None, method, .. } if method.as_str() == "render_to_string");
        e.node.for_each_child(&mut |c| found = found || holds(c));
        found
    }
    map_expr(expr, &|e| {
        let ExprNode::Send { recv: None, method, args, .. } = &*e.node else { return None };
        if !matches!(method.as_str(), "render" | "render_to_string") || !args.iter().any(holds) {
            return None;
        }
        let mut out = e.clone();
        let ExprNode::Send { args, .. } = &mut *out.node else { return None };
        for arg in args {
            let ExprNode::Hash { entries, .. } = &mut *arg.node else { continue };
            for (key, value) in entries {
                let sent = matches!(&*key.node, ExprNode::Lit { value: Literal::Sym { value } }
                    if matches!(value.as_str(), "plain" | "body" | "html" | "json" | "xml"));
                if sent && holds(value) {
                    let inner = lower_rendered_values(value, lower);
                    *value = map_expr(&inner, &|e| match &*e.node {
                        ExprNode::Send { recv: None, method, .. } if method.as_str() == "render_to_string" => {
                            lower(e).map(|lowered| Expr { ty: e.ty.clone(), ..lowered })
                        }
                        _ => None,
                    });
                }
            }
        }
        Some(out)
    })
}

/// `locals: { heading: render_to_string(:heading) }`: `map_expr` does not enter what it replaces, and the outer render's
/// locals are bound to temporaries by then, so the renders in those are still as written.
fn lower_hoisted_renders(expr: &Expr, bound: &crate::det::HashSet<Symbol>, lower: &dyn Fn(&Expr) -> Option<Expr>) -> Expr {
    map_expr(expr, &|e| match &*e.node {
        ExprNode::Assign { target: LValue::Var { name, id }, value } if bound.contains(name) => {
            let value = map_expr(value, &|inner| lower(inner));
            Some(Expr { node: Box::new(ExprNode::Assign { target: LValue::Var { id: *id, name: name.clone() }, value }), ..e.clone() })
        }
        _ => None,
    })
}

fn materialize_kwarg_splat(inner: Expr, span: Span) -> Expr {
    Expr::new(
        span,
        ExprNode::Send {
            recv: Some(Expr::new(
                span,
                ExprNode::Hash { entries: Vec::new(), kwargs: false },
            )),
            method: Symbol::from("merge"),
            args: vec![Expr::new(span, ExprNode::KeywordSplat { value: inner })],
            block: None,
            parenthesized: true,
        },
    )
}

/// The virtual template hook for a format-qualified view stem:
/// `show_json` → `__template_show_json`. Named by the STEM, not the
/// module, so an inheritor's override and the defining controller's
/// raise are one method under Ruby's lookup.
pub(super) fn subclass_template_hook_name(stem: &str) -> Symbol {
    Symbol::from(format!("__template_{stem}"))
}

/// A String-literal expression (for the action_name/controller_name
/// view args passed from the controller).
/// A render option's value whose evaluation can be skipped: a literal, a
/// variable, constant or `self` read, or a String, Array or Hash built
/// from those. Anything else may do something when Ruby evaluates it.
/// A `body:` value that is a String as written: typed `String`, a String
/// literal, or an interpolation.
fn string_render_body(e: &Expr) -> bool {
    matches!(e.ty.as_ref(), Some(Ty::Str))
        || matches!(&*e.node, ExprNode::Lit { value: Literal::Str { .. } } | ExprNode::StringInterp { .. })
}

fn render_mode_value<'a>(entries: &'a [(Expr, Expr)], key: &str) -> Option<&'a Expr> {
    entries.iter().rev().find_map(|(k, v)| {
        matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == key).then_some(v)
    })
}

/// The modes a `render` names, in the order Rails asks them.
fn render_modes(entries: &[(Expr, Expr)]) -> Vec<&'static str> {
    ["json", "xml", "body", "plain", "html", "template", "action"]
        .into_iter()
        .filter(|key| render_mode_value(entries, key).is_some())
        .collect()
}

fn render_modes_are_open(entries: &[(Expr, Expr)]) -> bool {
    let mode = |key: &str| render_mode_value(entries, key);
    let given = render_modes(entries);
    let winner = given.first().copied().unwrap_or("");
    // Whether `html:` sets the type turns on its value, which a read does not show; and the type it sets replaces a
    // `content_type:` that may run code.
    let html_type = matches!(winner, "json" | "plain")
        && mode("html").is_some_and(|v| match &*v.node {
            ExprNode::Lit { value: Literal::Nil | Literal::Bool { value: false } } => false,
            ExprNode::Lit { .. } | ExprNode::StringInterp { .. } => mode("content_type").is_some_and(|v| !plain_render_value(v)),
            _ => true,
        });
    // The modes the winner beats are not sent, but their values are evaluated; and `partial:` beside a body is what
    // Rails renders.
    given.len() > 1
        && (given.iter().any(|key| *key != winner && !mode(key).is_some_and(plain_render_value))
            || html_type
            || (mode("partial").is_some() && !matches!(winner, "json" | "xml")))
}

/// Whether `render_keyword_options`, which only the Ruby family has, picks what this `render` sends.
pub(crate) fn render_picked_at_run_time(entries: &[(Expr, Expr)]) -> bool {
    render_modes_are_open(entries)
        && entries.iter().all(|(k, _)| matches!(&*k.node,
            ExprNode::Lit { value: Literal::Sym { value } }
                if matches!(value.as_str(), "json" | "plain" | "html" | "status" | "content_type" | "location")))
}

fn plain_render_value(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Lit { .. } | ExprNode::Var { .. } | ExprNode::Ivar { .. } | ExprNode::Const { .. } | ExprNode::SelfRef => true,
        ExprNode::StringInterp { parts } => parts.iter().all(|part| match part {
            crate::expr::InterpPart::Expr { expr } => plain_render_value(expr),
            _ => true,
        }),
        ExprNode::Array { elements, .. } => elements.iter().all(plain_render_value),
        ExprNode::Hash { entries, .. } => entries.iter().all(|(k, v)| plain_render_value(k) && plain_render_value(v)),
        _ => false,
    }
}

fn str_lit(span: Span, s: &str) -> Expr {
    Expr::new(span, ExprNode::Lit { value: Literal::Str { value: s.to_string() } })
}

/// The view name from a `render action:` value — accepts a Symbol
/// (`action: :index`) or a String (`action: "index"`) literal.
fn render_target_symbol(v: &Expr) -> Option<Symbol> {
    match &*v.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(Symbol::from(value.as_str())),
        _ => None,
    }
}

/// True when render's args have a trailing kwarg-Hash whose `format:`
/// entry is `:<fmt>`. The marker is planted by the respond_to
/// flattener for the json branch only — html renders never have it.
/// Visit every literal keyword-entry slice reachable inside a `render`
/// keyword argument (`Hash { kwargs: true }`, `ForwardKeywordsWithPairs`,
/// or a `KeywordSplat` / erased splat `.merge(...)` tree) in source order.
fn visit_render_kwarg_entries<'a>(expr: &'a Expr, f: &mut impl FnMut(&'a [(Expr, Expr)])) {
    fn walk_merge<'a>(expr: &'a Expr, f: &mut impl FnMut(&'a [(Expr, Expr)])) {
        match &*expr.node {
            ExprNode::Hash { entries, .. } => f(entries),
            ExprNode::Send { recv: Some(recv), method, args, block: None, .. }
                if method.as_str() == "merge" && args.len() == 1 =>
            {
                walk_merge(recv, f);
                walk_merge(&args[0], f);
            }
            _ => {}
        }
    }
    match &*expr.node {
        ExprNode::Hash { entries, kwargs: true }
        | ExprNode::ForwardKeywordsWithPairs { entries } => f(entries),
        ExprNode::KeywordSplat { value } => walk_merge(value, f),
        _ if expr.decisions & crate::expr::ERASED_KEYWORD_SPLAT != 0 => walk_merge(expr, f),
        _ => {}
    }
}

fn extract_literal_formats(v: &Expr) -> Option<Vec<&str>> {
    match &*v.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(vec![value.as_str()]),
        ExprNode::Lit { value: Literal::Str { value } } => Some(vec![value.as_str()]),
        ExprNode::Array { elements, .. } => {
            if elements.is_empty() {
                return None;
            }
            let mut out = Vec::with_capacity(elements.len());
            for el in elements {
                match &*el.node {
                    ExprNode::Lit { value: Literal::Sym { value } } => out.push(value.as_str()),
                    ExprNode::Lit { value: Literal::Str { value } } => out.push(value.as_str()),
                    _ => return None,
                }
            }
            Some(out)
        }
        _ => None,
    }
}

fn render_kwargs_formats(args: &[Expr]) -> Option<Vec<&str>> {
    let mut last: Option<Vec<&str>> = None;
    for arg in args {
        visit_render_kwarg_entries(arg, &mut |entries| {
            for (k, v) in entries {
                if matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if matches!(value.as_str(), "format" | "formats")) {
                    if let Some(fmts) = extract_literal_formats(v) {
                        last = Some(fmts);
                    }
                }
            }
        });
    }
    last
}

fn stem_for_explicit_format(module: &str, base: &str, fmt: &str, view_ivars: &super::ViewIvarMap) -> String {
    match fmt {
        "rss" | "atom" | "xml" | "css" => {
            let q = format!("{base}_{fmt}");
            if view_ivars.contains_key(&(module.to_string(), q.clone())) {
                q
            } else {
                base.to_string()
            }
        }
        "turbo_stream" | "svg" | "js" | "md" | "json" => format!("{base}_{fmt}"),
        _ => base.to_string(),
    }
}

/// Resolve the winning format from `format:` / `formats:` against available
/// templates in `(module, base)`. For a multi-format fallback list like
/// `formats: [:js, :html]`, pick the first format whose template exists.
fn resolve_render_format_for_module<'a>(
    args: &'a [Expr],
    module: &str,
    base: &str,
    view_ivars: &super::ViewIvarMap,
) -> Option<&'a str> {
    let fmts = render_kwargs_formats(args)?;
    if fmts.len() == 1 {
        return Some(fmts[0]);
    }
    for &fmt in &fmts {
        let stem = stem_for_explicit_format(module, base, fmt, view_ivars);
        if view_ivars.contains_key(&(module.to_string(), stem)) {
            return Some(fmt);
        }
    }
    fmts.first().copied()
}

/// Collect every local variable name read or bound inside `expr` so
/// synthetic render temporaries never shadow or overwrite controller locals.
fn collect_local_names(expr: &Expr) -> HashSet<String> {
    let mut out = HashSet::default();
    fn walk(e: &Expr, out: &mut HashSet<String>) {
        match &*e.node {
            ExprNode::Var { name, .. } => {
                out.insert(name.as_str().to_string());
            }
            ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => {
                if let LValue::Var { name, .. } = target {
                    out.insert(name.as_str().to_string());
                }
            }
            ExprNode::MultiAssign { targets, .. } => {
                for target in targets {
                    if let LValue::Var { name, .. } = target {
                        out.insert(name.as_str().to_string());
                    }
                }
            }
            ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, .. } => {
                for p in params {
                    out.insert(p.as_str().to_string());
                }
                if let Some(r) = rest_param {
                    out.insert(r.as_str().to_string());
                }
                for p in extra_params {
                    if !p.name.as_str().is_empty() {
                        out.insert(p.name.as_str().to_string());
                    }
                }
                if let Some(b) = block_param {
                    out.insert(b.as_str().to_string());
                }
                for l in block_locals {
                    out.insert(l.as_str().to_string());
                }
            }
            ExprNode::BeginRescue { rescues, .. } => {
                for r in rescues {
                    if let Some(b) = &r.binding {
                        out.insert(b.as_str().to_string());
                    }
                }
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| walk(c, out));
    }
    walk(expr, &mut out);
    out
}

/// Format-qualified view stem for `render` args targeting `(module, base)`.
fn qualified_stem_for_module(
    args: &[Expr],
    module: &str,
    base: &str,
    view_ivars: &super::ViewIvarMap,
) -> String {
    match resolve_render_format_for_module(args, module, base, view_ivars) {
        Some(fmt) => stem_for_explicit_format(module, base, fmt, view_ivars),
        None => base.to_string(),
    }
}

/// Merge a single `key: <str-value>` entry into the trailing
/// kwarg-Hash of `args`. If args already ends with a kwarg Hash,
/// append the entry to it; otherwise push a fresh kwarg Hash with
/// just this entry. The runtime's `render(body, status:, content_type:)`
/// expects ONE kwargs hash, not multiple.
/// `ActionController::JsonRender.encode_escaped(<value>)` — the runtime JSON
/// encoder behind inline `render json: <expr>` whose value neither
/// `as_json_poro` nor the primitive-collection path handles. The ruby family
/// answers it via runtime/spinel/action_controller_json_render.rb
/// (as_json-aware recursive encode); a strict target whose
/// app reaches this call surfaces an unresolved-constant gap loudly
/// rather than silently rendering html.
/// `ActionView::ViewHelpers.html_escape(<body>)` — the `render html:`
/// escape Rails applies to non-safe bodies. Runtime-dispatched (not
/// folded) because safety is a runtime fact under the CRuby
/// SafeString overlay.
/// Peel a safety mark off a `render html:` body: `<e>.html_safe` and
/// `raw(<e>)` both mean "Rails, don't escape this", and both answer it
/// statically at the call site. Returns the inner expression, or `None`
/// when the body carries no mark and so has to be escaped.
///
/// Only the mark written HERE is peeled. A method that ends in
/// `.html_safe` (lobsters' `Hat#to_html_label`) is a value-level fact
/// no call site can see, and stays the SafeString overlay's problem.
pub(super) fn unwrap_html_safe(value: &Expr) -> Option<Expr> {
    match &*value.node {
        ExprNode::Send { recv: Some(inner), method, args, block: None, .. }
            if method.as_str() == "html_safe" && args.is_empty() =>
        {
            Some(inner.clone())
        }
        ExprNode::Send { recv: None, method, args, block: None, .. }
            if method.as_str() == "raw" && args.len() == 1 =>
        {
            Some(args[0].clone())
        }
        _ => None,
    }
}

pub(super) fn html_escape_call(value: &Expr) -> Expr {
    let recv = Expr::new(
        value.span,
        ExprNode::Const {
            path: vec![Symbol::from("ActionView"), Symbol::from("ViewHelpers")],
        },
    );
    Expr::new(
        value.span,
        ExprNode::Send {
            recv: Some(recv),
            method: Symbol::from("html_escape"),
            args: vec![value.clone()],
            block: None,
            parenthesized: true,
        },
    )
}

/// active_model_serializers' `render json:` options. The runtime
/// `render(body, status:, content_type:, location:)` takes none of
/// them, so passed through they raised `ArgumentError (unknown
/// keywords)` on the first request, and the body would have been the
/// value's own `to_json` rather than the serializer's. Rendering through
/// the serializer is not modelled: each such render is an error residue
/// (it keeps the route with Rails), and its keywords are not emitted.
const SERIALIZER_OPTIONS: [&str; 4] = ["serializer", "each_serializer", "adapter", "root"];

///
/// The residue sits on the option's key, inside the action alone: the
/// render call's own start is shared by the controller's synthesized
/// methods (`controller_name`, …) every route reaches, so anchored there
/// it would keep the controller's other actions with Rails too.
fn refuse_serializer_options(rest: &mut Vec<(Expr, Expr)>) {
    let key_of = |k: &Expr| match &*k.node {
        ExprNode::Lit { value: Literal::Sym { value } } => SERIALIZER_OPTIONS.iter().position(|o| *o == value.as_str()),
        _ => None,
    };
    let Some((first, span)) = rest.iter().filter_map(|(k, _)| key_of(k).map(|i| (i, k.span))).min_by_key(|(i, _)| *i) else {
        return;
    };
    rest.retain(|(k, _)| key_of(k).is_none());
    let option = SERIALIZER_OPTIONS[first];
    let mut d = crate::lower::residue_diagnostic(
        "controller_render",
        "render_json_serializer",
        span,
        "serializer_render_not_modelled",
        format!(
            "`render json:` with `{option}:` is not lowered: rendering through an active_model_serializers \
             serializer is not modelled, and the runtime `render` takes no serializer options"
        ),
    );
    d.severity = crate::diagnostic::Severity::Error;
    crate::emit::diagnostics::push(d);
}

/// The `only:`/`except:`/`methods:`/`include:` of a `render json:`, as the Hash its value's `as_json` takes.
fn serialization_options(entries: &[(Expr, Expr)]) -> Option<Expr> {
    let is_one = |k: &Expr| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if matches!(value.as_str(), "only" | "except" | "methods" | "include"));
    let given: Vec<(Expr, Expr)> = entries.iter().filter(|(k, _)| is_one(k)).cloned().collect();
    let span = given.first()?.0.span;
    Some(Expr::new(span, ExprNode::Hash { entries: given, kwargs: true }))
}

/// `json_render_encode`, with a value that may be a String at run time sent as it is (`JsonRender.body`).
fn json_render_body(value: &Expr, jsonp: bool) -> Expr {
    json_render_body_as(value, jsonp, may_be_str(value.ty.as_ref()))
}

fn json_render_body_as(value: &Expr, jsonp: bool, may_be_text: bool) -> Expr {
    let mut encoded = json_render_encode(value);
    if let ExprNode::Send { method, .. } = &mut *encoded.node
        && method.as_str() == "encode_escaped"
    {
        *method = Symbol::from("encode");
    }
    if let ExprNode::Send { method, args, .. } = &mut *encoded.node
        && method.as_str() == "escape_html_entities"
    {
        *method = Symbol::from("escape_json_response");
        if jsonp {
            args.push(Expr::new(value.span, ExprNode::Lit { value: Literal::Bool { value: true } }));
        }
    }
    if may_be_text
        && let ExprNode::Send { method, .. } = &mut *encoded.node
        && method.as_str() == "encode"
    {
        *method = Symbol::from("body");
    }
    if jsonp && let ExprNode::Send { method, .. } = &mut *encoded.node {
        match method.as_str() {
            "encode" => *method = Symbol::from("encode_for_callback"),
            "body" => *method = Symbol::from("body_for_callback"),
            _ => {}
        }
    }
    if !jsonp && let ExprNode::Send { method, args, .. } = &mut *encoded.node
        && matches!(method.as_str(), "encode" | "body" | "escape_json_response")
    {
        args.push(Expr::new(value.span, ExprNode::Send {
            recv: None, method: Symbol::from("json_render_escape"), args: vec![], block: None, parenthesized: true,
        }));
    }
    encoded
}

fn may_be_str(ty: Option<&Ty>) -> bool {
    match ty {
        None | Some(Ty::Str | Ty::Untyped | Ty::Var { .. }) => true,
        Some(Ty::Union { variants }) => variants.iter().any(|v| may_be_str(Some(v))),
        _ => false,
    }
}

/// Select the bundled JSON encoder for proven primitive collections; retain
/// Rails serialization for values requiring custom hooks or temporal conversion.
pub(super) fn json_render_encode(value: &Expr) -> Expr {
    // JSON's bundled encoder already handles primitive collections on every
    // target. Keep values that need Rails' as_json hooks (including nested
    // models and Time) on the existing serializer path.
    let collection = matches!(&*value.node, ExprNode::Hash { .. } | ExprNode::Array { .. })
        || value.ty.as_ref().is_some_and(json_collection_type);
    let primitive_collection = collection && json_primitive_value(value);
    let recv = Expr::new(
        value.span,
        ExprNode::Const {
            path: if primitive_collection {
                vec![Symbol::from("JSON")]
            } else {
                vec![Symbol::from("ActionController"), Symbol::from("JsonRender")]
            },
        },
    );
    let encoded = Expr::new(
        value.span,
        ExprNode::Send {
            recv: Some(recv),
            method: Symbol::from(if primitive_collection { "generate" } else { "encode_escaped" }),
            args: vec![if primitive_collection { crate::lower::to_json::finite_floats(value.clone()) } else { value.clone() }],
            block: None,
            parenthesized: true,
        },
    );
    if !primitive_collection {
        return encoded;
    }
    // Rails escapes HTML entities after JSON generation. Keep that behavior
    // in shared typed runtime code, without re-escaping the JSON syntax.
    Expr::new(
        value.span,
        ExprNode::Send {
            recv: Some(Expr::new(
                value.span,
                ExprNode::Const { path: vec![Symbol::from("JsonBuilder")] },
            )),
            method: Symbol::from("escape_html_entities"),
            args: vec![encoded],
            block: None,
            parenthesized: true,
        },
    )
}

/// Recognize collection types, including nonempty unions of only collections.
fn json_collection_type(ty: &Ty) -> bool {
    match ty {
        Ty::Hash { .. } | Ty::Array { .. } | Ty::Record { .. } | Ty::Tuple { .. } => true,
        Ty::Union { variants } => {
            !variants.is_empty() && variants.iter().all(json_collection_type)
        }
        _ => false,
    }
}

/// Prove primitive contents from inferred types or nested literal shapes,
/// including empty literals whose element types remain unconstrained.
pub(crate) fn json_primitive_value(value: &Expr) -> bool {
    if value.ty.as_ref().is_some_and(json_primitive_type) {
        return true;
    }
    // Empty literals have unconstrained element types. Their source shape
    // still proves they contain no value requiring an as_json hook, also
    // when nested inside another literal collection.
    match &*value.node {
        ExprNode::Array { elements, .. } => elements.iter().all(json_primitive_value),
        ExprNode::Hash { entries, .. } => entries.iter().all(|(key, value)| {
            matches!(key.ty.as_ref(), Some(Ty::Str | Ty::Sym)) && json_primitive_value(value)
        }),
        _ => false,
    }
}

/// Accept only scalar JSON values and recursively primitive, closed collections.
fn json_primitive_type(ty: &Ty) -> bool {
    match ty {
        Ty::Str | Ty::Sym | Ty::Int | Ty::Float | Ty::Bool | Ty::Nil | Ty::Bottom => true,
        Ty::Array { elem } => json_primitive_type(elem),
        Ty::Hash { key, value } => {
            matches!(key.as_ref(), Ty::Str | Ty::Sym | Ty::Bottom)
                && json_primitive_type(value)
        }
        Ty::Record { row } => row.rest.is_none() && row.fields.values().all(json_primitive_type),
        Ty::Tuple { elems } | Ty::Union { variants: elems } => elems.iter().all(json_primitive_type),
        _ => false,
    }
}

/// Add `key: value` to the trailing kwargs hash — unless the call site
/// ALREADY passes that key, in which case the author's value stands.
///
/// The content type implied by `plain:`/`html:`/`json:` is a DEFAULT, and
/// Rails lets an explicit `content_type:` override it. Appending
/// unconditionally emitted the key twice; a Ruby hash literal is
/// last-wins, so `render plain: svg, content_type: "image/svg+xml"`
/// shipped as `text/plain` — the author's value written down and then
/// overwritten one entry later, which reads as correct in the emit right
/// up until you check which one Ruby keeps.
fn merge_or_append_kwarg(args: &mut Vec<Expr>, key: &str, value: &str, span: Span) {
    let key_node = Expr::new(
        span,
        ExprNode::Lit {
            value: Literal::Sym {
                value: Symbol::from(key),
            },
        },
    );
    let val_node = Expr::new(
        span,
        ExprNode::Lit {
            value: Literal::Str {
                value: value.to_string(),
            },
        },
    );
    let mut already_set = false;
    for arg in args.iter() {
        visit_render_kwarg_entries(arg, &mut |entries| {
            if entries.iter().any(|(k, _)| {
                matches!(
                    &*k.node,
                    ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == key
                )
            }) {
                already_set = true;
            }
        });
    }
    if already_set {
        return;
    }
    // If an opaque keyword splat (`**opts`, `**`) appears among the trailing
    // arguments, place the default BEFORE the first opaque splat so a
    // forwarded `content_type:` override inside `opts` wins (Ruby kwargs are
    // last-wins), while calls without one still receive the default.
    let first_opaque_splat = args.iter().enumerate().skip(1).find_map(|(idx, arg)| {
        let is_erased = arg.decisions & crate::expr::ERASED_KEYWORD_SPLAT != 0;
        let opaque = match &*arg.node {
            ExprNode::KeywordSplat { .. }
            | ExprNode::ForwardKeywords
            | ExprNode::ForwardKeywordsWithPairs { .. } => true,
            _ if is_erased => true,
            _ => false,
        };
        opaque.then_some(idx)
    });
    if let Some(splat_idx) = first_opaque_splat {
        match &*args[splat_idx].node {
            ExprNode::ForwardKeywords => {
                args[splat_idx] = Expr::new(
                    args[splat_idx].span,
                    ExprNode::ForwardKeywordsWithPairs {
                        entries: vec![(key_node, val_node)],
                    },
                );
                return;
            }
            ExprNode::ForwardKeywordsWithPairs { entries } => {
                let mut new_entries = Vec::with_capacity(entries.len() + 1);
                new_entries.push((key_node, val_node));
                new_entries.extend(entries.iter().cloned());
                args[splat_idx] = Expr::new(
                    args[splat_idx].span,
                    ExprNode::ForwardKeywordsWithPairs {
                        entries: new_entries,
                    },
                );
                return;
            }
            _ => {
                args.insert(
                    splat_idx,
                    Expr::new(
                        span,
                        ExprNode::Hash {
                            entries: vec![(key_node, val_node)],
                            kwargs: true,
                        },
                    ),
                );
                return;
            }
        }
    }
    if let Some(last) = args.last_mut() {
        match &*last.node {
            ExprNode::Hash { entries, kwargs: true } => {
                let mut new_entries = entries.clone();
                new_entries.push((key_node, val_node));
                *last = Expr::new(
                    last.span,
                    ExprNode::Hash {
                        entries: new_entries,
                        kwargs: true,
                    },
                );
                return;
            }
            ExprNode::ForwardKeywords => {
                *last = Expr::new(
                    last.span,
                    ExprNode::ForwardKeywordsWithPairs {
                        entries: vec![(key_node, val_node)],
                    },
                );
                return;
            }
            ExprNode::ForwardKeywordsWithPairs { entries } => {
                let mut new_entries = entries.clone();
                new_entries.push((key_node, val_node));
                *last = Expr::new(
                    last.span,
                    ExprNode::ForwardKeywordsWithPairs {
                        entries: new_entries,
                    },
                );
                return;
            }
            _ => {}
        }
    }
    args.push(Expr::new(
        span,
        ExprNode::Hash {
            entries: vec![(key_node, val_node)],
            kwargs: true,
        },
    ));
}

// ---------------------------------------------------------------------------
// Has-many-through-parent rewrite. Rails' `@article.comments.build(args)`
// and `@article.comments.find(args)` both go through the association
// proxy: build pre-fills the FK from the parent, find scopes the lookup
// to children of the parent. Spinel doesn't have association proxies;
// the parent linkage has to be made explicit at the call site.
//
//   @x = @parent.<assoc>.build(<args>)   (or `.new(<args>)`)
//   ─────────────────────────────────────────────────────────────────
//   attrs = <args>.to_h
//   attrs[:<foreign_key>] = @parent.id
//   @x = <Target>.new(attrs)
//
//   @x = @parent.<assoc>.find(<args>)
//   ─────────────────────────────────────────────────────────────────
//   @x = <Target>.find(<args>)
//   if @x.<foreign_key> != @parent.id
//     head(:not_found)
//     return
//   end
//
// <Target> and <foreign_key> are the class and foreign key of the
// declaration the parent's model reads (its own, else its nearest
// superclass's; the last one when a model declares the name twice, as
// with a concern's `has_many` and the model's own after the `include`).
// A parent of no known model reads the declaration of the model its name
// gives, when that model has the association, else the one every
// declarer agrees on. An association no model declares keeps the
// name-derived form (`<Singular>`, `<parent>_id`). One declared in a way
// this call cannot reproduce (a scope that changes what it builds or
// finds), one whose extension defines this call (`find`, `build`, …), or
// one the parent's model does not declare (or, for a parent typed as a
// union of models, does not declare alike) is left as written.
//
// A `.new` here is one `association_new` left as written. Where the
// extension defines `build`, the proxy's `new` is Rails' own `build`
// still, so it expands as one; an extension defining `new` declines it,
// and a read not analyzed as the target's collection is left alone, as
// `association_new` leaves it.
//
// One Assign expands to a Seq of multiple Exprs — the outer Seq the
// emitter walks for line-per-statement output flattens implicitly.
// ---------------------------------------------------------------------------

pub(super) fn rewrite_assoc_through_parent_typed(
    expr: &Expr,
    privs: &[Action],
    params_specs: &ParamsSpecs,
    assocs: &AssocRegistry,
) -> Expr {
    let helper_specs = super::params::helper_spec_map(privs, params_specs);
    let sources = super::params_sources::ParamsSources::new(
        expr,
        helper_specs.iter().map(|(name, spec)| (name.clone(), spec.class_id.clone())).collect(),
        params_specs,
    );
    let mut names = HashSet::default();
    collect_build_local_names(expr, &mut names);
    let names = std::cell::RefCell::new(names);
    let mut expression_assigns = HashSet::default();
    collect_expression_assigns(expr, true, &mut expression_assigns);
    let mut expanded = map_expr(expr, &|e| {
        let ExprNode::Assign { target, value } = &*e.node else {
            return None;
        };
        // Find/Create retain their instance-variable destination contract.
        // Declared builds and the single-statement FindBy also admit locals.
        let lhs = match target {
            LValue::Ivar { name } => Some(name),
            _ => None,
        };
        let ExprNode::Send {
            recv: Some(outer_recv),
            method: outer_method,
            args: outer_args,
            block: None,
            ..
        } = &*value.node
        else {
            return None;
        };
        let kind = match outer_method.as_str() {
            "build" | "new" => AssocKind::Build,
            // Rails' `create` on an association is `build` + save, over
            // an attribute HASH. A typed params object handed to the
            // runtime's `create` would be indexed like a Hash and
            // NoMethodError, so recognize the composition here — the
            // same reason `<Model>.create(<params>)` needs its own
            // typed factory.
            "create" => AssocKind::Create { bang: false },
            "create!" => AssocKind::Create { bang: true },
            "find" => AssocKind::Find,
            "find_by" => AssocKind::FindBy,
            _ => return None,
        };
        let local_build = matches!(target, LValue::Var { .. }) && matches!(kind, AssocKind::Build);
        if lhs.is_none() && !local_build && !matches!(kind, AssocKind::FindBy) {
            return None;
        }
        // `find` needs its id arg; `build` may be bare (`@story.comments.
        // build` — new child for a form, FK pre-filled, no attributes).
        let max_args = 1;
        if outer_args.len() > max_args
            || (outer_args.is_empty() && !matches!(kind, AssocKind::Build))
        {
            return None;
        }
        let ExprNode::Send {
            recv: Some(inner_recv),
            method: assoc_method,
            args: inner_args,
            block: None,
            ..
        } = &*outer_recv.node
        else {
            return None;
        };
        if !inner_args.is_empty() {
            return None;
        }
        // The owner is an ivar (`@article.comments`) or, for `build`, a
        // helper the action calls bare (`current_user.auctions.build`):
        // the expansion captures the owner once, before the attributes,
        // so the call runs once as Rails' does. Create/Find/FindBy name
        // the owner again in their expansion, so they keep to ivars.
        let parent_name = match &*inner_recv.node {
            ExprNode::Ivar { name } => name,
            ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() && matches!(kind, AssocKind::Build) => method,
            _ => return None,
        };
        // The class and foreign key come from the declaration
        // (`class_name:`, `foreign_key:`) the parent's analyzed class
        // (or, untyped, its name) reads, the parent's value from `.id`.
        // A declaration that expansion cannot reproduce (`primary_key:`,
        // `through:`, `as:`, a scope that changes what this call builds
        // or finds), an extension method by this call's name, or a
        // parent model without the association (any of a union's) is
        // declined, and the typed association seed handles or refuses
        // the call instead.
        // `find_by(id: …)`: at most one row, whatever the scope's order.
        // Not an Array or Range of ids, which can match several, so the
        // order still picks among them.
        let by_id = matches!(kind, AssocKind::FindBy)
            && outer_args.first().is_some_and(|arg| match &*arg.node {
                ExprNode::Hash { entries, kwargs: true } => entries.iter().any(|(k, v)| {
                    matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "id")
                        && !matches!(&*v.node, ExprNode::Array { .. } | ExprNode::Range { .. })
                        && !matches!(v.ty.as_ref(), Some(crate::ty::Ty::Array { .. }))
                        && !matches!(v.ty.as_ref(), Some(crate::ty::Ty::Class { id, .. }) if id.0.as_str() == "Range")
                }),
                _ => false,
            });
        let (model_class, fk) = match assocs.build_target(inner_recv, assoc_method, outer_method, by_id) {
            AssocBuildTarget::Declared { target, foreign_key } => {
                (target.0.as_str().to_string(), foreign_key.as_str().to_string())
            }
            AssocBuildTarget::Declined => return None,
            AssocBuildTarget::Undeclared if local_build || outer_method.as_str() == "new" => return None,
            AssocBuildTarget::Undeclared => (
                crate::naming::singularize_camelize(assoc_method.as_str()),
                format!("{}_id", parent_name.as_str()),
            ),
        };
        // `association_new`'s guard, for the `.new` it left: a method
        // named like an association may return an unrelated class.
        if outer_method.as_str() == "new" && !reads_collection_of(outer_recv, &model_class) {
            return None;
        }
        Some(match kind {
            AssocKind::Build => {
                let spec = outer_args.first().and_then(|arg| {
                    let class = sources.class(arg, params_specs)?;
                    params_specs.iter().find(|spec| spec.class_id == class)
                });
                if let Some(spec) = spec {
                    if !has_typed_factory(&model_class, spec) {
                        return None;
                    }
                } else if outer_args.first().is_some_and(|arg| !sources.is_hash(arg)) {
                    return None;
                }
                // Resolve the owner before evaluating attributes, which may
                // reassign the parent ivar. Generated names cannot capture
                // a written local or block parameter in this action.
                let mut names = names.borrow_mut();
                let owner_name = fresh_build_local("owner", &mut names);
                let owner = Expr::new(e.span, ExprNode::Var { id: VarId(0), name: owner_name.clone() });
                let mut owner_read = inner_recv.clone();
                owner_read.decisions |= crate::expr::BUILD_OWNER;
                let capture = Expr::new(e.span, ExprNode::Assign {
                    target: LValue::Var { id: VarId(0), name: owner_name },
                    value: owner_read,
                });
                let build_target = if spec.is_some() || outer_args.is_empty() {
                    LValue::Var { id: VarId(0), name: fresh_build_local("record", &mut names) }
                } else {
                    target.clone()
                };
                let built = if outer_args.is_empty() {
                    expand_build_bare(&model_class, &fk, &owner, &build_target, e.span)
                } else if let Some(spec) = spec {
                    expand_build_typed(
                        &model_class,
                        &fk,
                        &owner,
                        &build_target,
                        &outer_args[0],
                        super::params::model_from_params_name(spec),
                        e.span,
                    )
                } else {
                    expand_build(&model_class, &fk, &owner, target, &outer_args[0], e.span)
                };
                let ExprNode::Seq { mut exprs } = *built.node else { unreachable!("build sequence") };
                if assocs.calls_back(inner_recv, assoc_method) {
                    // After the record is there: a Hash's sequence is its assignment alone, the others end by handing the record on.
                    let at = if spec.is_some() || outer_args.is_empty() { exprs.len() - 1 } else { exprs.len() };
                    exprs.insert(at, hand_to_owner("__hold_", assoc_method, &owner, build_target_read(&build_target, e.span), e.span));
                }
                if spec.is_some() || outer_args.is_empty() {
                    // The source destination is assigned only after the
                    // constructor and FK setter have both completed.
                    let value = exprs.pop().expect("build result");
                    exprs.push(Expr::new(e.span, ExprNode::Assign { target: target.clone(), value }));
                }
                let body = Expr::new(e.span, ExprNode::Seq {
                    exprs: std::iter::once(capture).chain(exprs).collect(),
                });
                if !expression_assigns.contains(&e.span) {
                    return Some(body);
                }
                // A local assignment can itself be a call argument or a
                // short-circuit operand. Keep its statements at that exact
                // evaluation site and return the assigned record.
                Expr::new(e.span, ExprNode::BeginRescue {
                    body, rescues: vec![], else_branch: None, ensure: None, implicit: false,
                })
            }
            // Only the TYPED arm is recognized. An attribute-Hash
            // `create` already works through the runtime, and turning it
            // into build+save here would only restate it.
            AssocKind::Create { bang } => {
                let lhs = lhs.expect("checked above");
                let spec = match_params_helper(&outer_args[0], &helper_specs, params_specs)?;
                if !has_typed_factory(&model_class, spec) {
                    return None;
                }
                let created = expand_create_typed(
                    &model_class,
                    &fk,
                    parent_name,
                    lhs,
                    &outer_args[0],
                    super::params::model_from_params_name(spec),
                    bang,
                    e.span,
                );
                if !assocs.calls_back(inner_recv, assoc_method) {
                    return Some(created);
                }
                let ExprNode::Seq { mut exprs } = *created.node else { unreachable!("create sequence") };
                exprs.pop().expect("the save");
                let prefix = if bang { "__create_bang_" } else { "__create_" };
                exprs.push(hand_to_owner(prefix, assoc_method, inner_recv, ivar(lhs.as_str(), e.span), e.span));
                Expr::new(e.span, ExprNode::Seq { exprs })
            }
            AssocKind::Find => {
                let lhs = lhs.expect("checked above");
                expand_find(&model_class, &fk, parent_name, lhs, &outer_args[0], e.span)
            }
            // `<lhs> = @parent.<assoc>.find_by(id: x)` — the assoc scope
            // folds into the conditions hash: `<Class>.find_by(id: x,
            // <fk>: @parent.id)`. One query, nil on missing OR foreign
            // rows — exactly the source's nil-returning contract, so no
            // ownership branch and any LHS shape works.
            AssocKind::FindBy => {
                let ExprNode::Hash { entries, kwargs: true } = &*outer_args[0].node else {
                    return None;
                };
                let mut new_entries = entries.clone();
                new_entries.push((
                    Expr::new(
                        e.span,
                        ExprNode::Lit {
                            value: Literal::Sym { value: Symbol::from(fk.as_str()) },
                        },
                    ),
                    Expr::new(
                        e.span,
                        ExprNode::Send {
                            recv: Some(ivar(parent_name.as_str(), e.span)),
                            method: Symbol::from("id"),
                            args: vec![],
                            block: None,
                            parenthesized: false,
                        },
                    ),
                ));
                Expr::new(
                    e.span,
                    ExprNode::Assign {
                        target: target.clone(),
                        value: Expr::new(
                            e.span,
                            ExprNode::Send {
                                recv: Some(model_const(&model_class, e.span)),
                                method: Symbol::from("find_by"),
                                args: vec![Expr::new(
                                    e.span,
                                    ExprNode::Hash { entries: new_entries, kwargs: true },
                                )],
                                block: None,
                                parenthesized: true,
                            },
                        ),
                    },
                )
            }
        })
    });
    copy_proven_attributes(&mut expanded, &sources, assocs);
    expanded
}

// Not expanded here: the scope lowering merges the owner wherever the call stands, and knows a proved Hash by its `merge`.
fn copy_proven_attributes(e: &mut Expr, sources: &super::params_sources::ParamsSources, assocs: &AssocRegistry) {
    e.node.for_each_child_mut(&mut |c| copy_proven_attributes(c, sources, assocs));
    let ExprNode::Send { recv: Some(read), method, args, .. } = &mut *e.node else { return };
    if !matches!(method.as_str(), "build" | "create" | "create!") {
        return;
    }
    let ExprNode::Send { recv: Some(owner), method: assoc, args: none, block: None, .. } = &*read.node else { return };
    let [attributes] = args.as_mut_slice() else { return };
    if !none.is_empty()
        || !sources.is_plain_hash(attributes)
        || !matches!(assocs.build_target(owner, assoc, method, false), AssocBuildTarget::Declared { .. })
    {
        return;
    }
    let span = attributes.span;
    let ty = attributes.ty.clone();
    let nothing = Expr::new(span, ExprNode::Hash { entries: vec![], kwargs: true });
    *attributes = Expr::new(span, ExprNode::Send {
        recv: Some(attributes.clone()),
        method: Symbol::from("merge"),
        args: vec![nothing],
        block: None,
        parenthesized: true,
    });
    attributes.ty = ty;
}

/// True-when-Some: `arg` evaluates to a params object. Returns the spec,
/// so the caller reaches the right class even when the helper's name
/// doesn't match its resource (`bot_params` permits `:user`) or when the
/// resource carries several lists.
///
/// Three spellings, because a call site is free to use any of them and
/// they all arrive at the same typed object:
///   - a bare call to one of this controller's `<x>_params` helpers;
///   - the typed factory the permit chain has ALREADY become — this runs
///     after `rewrite_to_from_raw`, so a chain written inline at the call
///     site reads `<Class>.from_raw(@params)` by now;
///   - either of those under a filter (`.except(:reason)`, `.compact`)
///     returning the same params class. lobsters writes exactly that:
///     `@hat_request.update!(params.require(:hat_request)
///     .permit(:hat, :link, :reason).except(:reason))`. Matching only the
///     first spelling left the typed object in a plain `update!`, whose
///     parameter is Rails' attribute Hash — a mismatch no dynamic target
///     notices and every strict one refuses.
fn match_params_helper<'a>(
    arg: &Expr,
    helper_specs: &BTreeMap<Symbol, &'a ParamsSpec>,
    params_specs: &'a ParamsSpecs,
) -> Option<&'a ParamsSpec> {
    if let ExprNode::Send { recv: Some(recv), method, block: None, .. } = &*arg.node {
        if matches!(method.as_str(), "except" | "slice" | "compact") {
            return match_params_helper(recv, helper_specs, params_specs);
        }
        if method.as_str() == "from_raw" {
            let ExprNode::Const { path } = &*recv.node else { return None };
            let class = path.last()?;
            return params_specs.iter().find(|s| &s.class_id.0 == class);
        }
    }
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*arg.node else {
        return None;
    };
    if !args.is_empty() {
        return None;
    }
    helper_specs.get(method).copied()
}

/// Whether `<model_class>.<factory>` exists for this params class: the
/// model lowerer synthesizes the typed factories only on the model a
/// list's resource names, so `has_many :comments, class_name:
/// "Feedback"` building from `comment_params` has none to call.
fn has_typed_factory(model_class: &str, spec: &ParamsSpec) -> bool {
    crate::naming::snake_case(model_class) == spec.resource.as_str()
}

/// Whether `read` is analyzed as a collection of `model_class`, the
/// reader of an association to it.
fn reads_collection_of(read: &Expr, model_class: &str) -> bool {
    match read.ty.as_ref().map(Ty::peel_nilable) {
        Some(Ty::Array { elem }) => {
            matches!(elem.peel_nilable(), Ty::Class { id, .. } if id.0.as_str() == model_class)
        }
        Some(Ty::Relation { of }) => of.0.as_str() == model_class,
        _ => false,
    }
}

/// `<owner>.<prefix><assoc>(<record>)`: the owner's own add, which runs the association's callbacks (`ingest::has_many_hold`).
fn hand_to_owner(prefix: &str, assoc: &Symbol, owner: &Expr, record: Expr, span: Span) -> Expr {
    Expr::new(
        span,
        ExprNode::Send {
            recv: Some(owner.clone()),
            method: Symbol::from(format!("{prefix}{assoc}")),
            args: vec![record],
            block: None,
            parenthesized: true,
        },
    )
}

enum AssocKind {
    Build,
    /// `@parent.<assoc>.create!(<params>)` — `Build` plus the save it
    /// composes to. `bang` picks `save!` over `save`.
    Create { bang: bool },
    Find,
    FindBy,
}

/// Typed-factory build expansion:
///
/// ```ruby
/// @<lhs> = <Class>.from_params(<arg>)
/// @<lhs>.<fk> = @<parent>.id
/// ```
///
/// `<arg>` is the typed `<resource>_params` helper call (returning
/// `<Resource>Params`); `<Class>.from_params` is the per-model factory
/// added by `model_to_library/schema.rs`. The FK setter follows the
/// model's `attr_writer` for the foreign key column.
pub(super) fn expand_build_typed(
    model_class: &str,
    fk: &str,
    parent: &Expr,
    lhs: &LValue,
    arg: &Expr,
    factory: Symbol,
    span: Span,
) -> Expr {
    let from_params_call = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(model_const(model_class, span)),
            method: factory,
            args: vec![arg.clone()],
            block: None,
            parenthesized: true,
        },
    );
    let lhs_assign = Expr::new(
        span,
        ExprNode::Assign {
            target: lhs.clone(),
            value: from_params_call,
        },
    );

    let parent_id = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(parent.clone()),
            method: Symbol::from("id"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let fk_setter = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(build_target_read(lhs, span)),
            method: Symbol::from(format!("{fk}=")),
            args: vec![parent_id],
            block: None,
            parenthesized: false,
        },
    );

    Expr::new(span, ExprNode::Seq { exprs: vec![lhs_assign, fk_setter, build_target_read(lhs, span)] })
}

/// `@<lhs> = @<parent>.<assoc>.create!(<params>)` — the typed build,
/// then the save `create` composes. Statement-shaped: this replaces an
/// `Assign` statement, and `flatten_seqs` splices the Seq into the
/// action body (a Seq left in expression position renders as
/// newline-joined lines and binds the wrong value).
#[allow(clippy::too_many_arguments)]
fn expand_create_typed(
    model_class: &str,
    fk: &str,
    parent: &Symbol,
    lhs: &Symbol,
    arg: &Expr,
    factory: Symbol,
    bang: bool,
    span: Span,
) -> Expr {
    let built = expand_build_typed(
        model_class, fk, &ivar(parent.as_str(), span),
        &LValue::Ivar { name: lhs.clone() }, arg, factory, span,
    );
    let ExprNode::Seq { exprs } = &*built.node else { unreachable!("build expands to a Seq") };
    let mut exprs = exprs.clone();
    exprs.pop().expect("typed build result");
    exprs.push(Expr::new(
        span,
        ExprNode::Send {
            recv: Some(ivar(lhs.as_str(), span)),
            method: Symbol::from(if bang { "save!" } else { "save" }),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    ));
    Expr::new(span, ExprNode::Seq { exprs })
}

/// Zero-arg build expansion (`@comment = @story.comments.build`):
///
/// ```ruby
/// @<lhs> = <Class>.new
/// @<lhs>.<fk> = @<parent>.id
/// ```
///
/// No attributes to absorb — just the bare constructor and the parent
/// linkage through the model's foreign-key writer.
fn expand_build_bare(
    model_class: &str,
    fk: &str,
    parent: &Expr,
    lhs: &LValue,
    span: Span,
) -> Expr {
    let new_call = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(model_const(model_class, span)),
            method: Symbol::from("new"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let lhs_assign = Expr::new(
        span,
        ExprNode::Assign { target: lhs.clone(), value: new_call },
    );
    let parent_id = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(parent.clone()),
            method: Symbol::from("id"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let fk_setter = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(build_target_read(lhs, span)),
            method: Symbol::from(format!("{fk}=")),
            args: vec![parent_id],
            block: None,
            parenthesized: false,
        },
    );
    Expr::new(span, ExprNode::Seq { exprs: vec![lhs_assign, fk_setter, build_target_read(lhs, span)] })
}

pub(super) fn expand_build(
    model_class: &str,
    fk: &str,
    parent: &Expr,
    lhs: &LValue,
    arg: &Expr,
    span: Span,
) -> Expr {
    // Hash#merge copies the caller's attributes and lets the declared
    // owner key win. Both the attributes and the owner id run once.
    let mut value = arg.clone();
    if let ExprNode::Hash { kwargs, .. } = &mut *value.node {
        *kwargs = false;
    }
    let parent_id = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(parent.clone()),
            method: Symbol::from("id"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let fk_sym = Expr::new(
        span,
        ExprNode::Lit { value: Literal::Sym { value: Symbol::from(fk) } },
    );
    let attributes = Expr::new(span, ExprNode::Send {
        recv: Some(value), method: Symbol::from("merge"),
        args: vec![Expr::new(span, ExprNode::Hash {
            entries: vec![(fk_sym, parent_id)], kwargs: true,
        })], block: None, parenthesized: true,
    });
    let new_call = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(model_const(model_class, span)),
            method: Symbol::from("new"),
            args: vec![attributes],
            block: None,
            parenthesized: true,
        },
    );
    let final_assign = Expr::new(
        span,
        ExprNode::Assign {
            target: lhs.clone(),
            value: new_call,
        },
    );

    Expr::new(
        span,
        ExprNode::Seq { exprs: vec![final_assign] },
    )
}

fn build_target_read(target: &LValue, span: Span) -> Expr {
    Expr::new(span, match target {
        LValue::Var { id, name } => ExprNode::Var { id: *id, name: name.clone() },
        LValue::Ivar { name } => ExprNode::Ivar { name: name.clone() },
        _ => unreachable!("build destination is a local or instance variable"),
    })
}

fn fresh_build_local(role: &str, names: &mut HashSet<Symbol>) -> Symbol {
    // No leading underscore: Elixir reads `_name` as "deliberately
    // ignored" and warns when the body then uses it; the elixir
    // toolchain compiles with `--warnings-as-errors`. Same rule as
    // `synth_has_many_id_reader`'s `rh_id_record`.
    for n in 0.. {
        let name = Symbol::from(format!("rh_build_{role}_{n}"));
        if names.insert(name.clone()) { return name; }
    }
    unreachable!("local name space exhausted")
}

fn collect_build_local_names(expr: &Expr, names: &mut HashSet<Symbol>) {
    match &*expr.node {
        ExprNode::Var { name, .. } | ExprNode::Let { name, .. } => { names.insert(name.clone()); }
        ExprNode::Assign { target: LValue::Var { name, .. }, .. }
        | ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } => { names.insert(name.clone()); }
        ExprNode::MultiAssign { targets, .. } => {
            for target in targets {
                if let LValue::Var { name, .. } = target { names.insert(name.clone()); }
            }
        }
        ExprNode::Lambda { params, rest_param, extra_params, block_param, .. } => {
            names.extend(params.iter().chain(rest_param.iter()).chain(block_param.iter()).cloned());
            names.extend(extra_params.iter().map(|p| p.name.clone()));
        }
        ExprNode::BeginRescue { rescues, .. } => {
            names.extend(rescues.iter().filter_map(|r| r.binding.clone()));
        }
        _ => {}
    }
    expr.node.for_each_child(&mut |child| collect_build_local_names(child, names));
}

fn collect_expression_assigns(expr: &Expr, statement: bool, spans: &mut HashSet<Span>) {
    if !statement && matches!(&*expr.node, ExprNode::Assign { .. }) {
        spans.insert(expr.span);
    }
    match &*expr.node {
        ExprNode::Seq { exprs } => {
            for child in exprs { collect_expression_assigns(child, true, spans); }
        }
        ExprNode::If { cond, then_branch, else_branch } => {
            collect_expression_assigns(cond, false, spans);
            collect_expression_assigns(then_branch, true, spans);
            collect_expression_assigns(else_branch, true, spans);
        }
        ExprNode::While { cond, body, .. } => {
            collect_expression_assigns(cond, false, spans);
            collect_expression_assigns(body, true, spans);
        }
        ExprNode::Lambda { body, extra_params, .. } => {
            for param in extra_params {
                if let Some(default) = &param.default { collect_expression_assigns(default, false, spans); }
            }
            collect_expression_assigns(body, true, spans);
        }
        ExprNode::Case { scrutinee, arms } => {
            collect_expression_assigns(scrutinee, false, spans);
            for arm in arms { collect_expression_assigns(&arm.body, true, spans); }
        }
        ExprNode::BeginRescue { body, rescues, else_branch, ensure, .. } => {
            collect_expression_assigns(body, true, spans);
            for rescue in rescues {
                for class in &rescue.classes { collect_expression_assigns(class, false, spans); }
                collect_expression_assigns(&rescue.body, true, spans);
            }
            if let Some(branch) = else_branch { collect_expression_assigns(branch, true, spans); }
            if let Some(branch) = ensure { collect_expression_assigns(branch, true, spans); }
        }
        _ => expr.node.for_each_child(&mut |child| collect_expression_assigns(child, false, spans)),
    }
}

pub(super) fn expand_find(
    model_class: &str,
    fk: &str,
    parent: &Symbol,
    lhs: &Symbol,
    arg: &Expr,
    span: Span,
) -> Expr {
    // @<lhs> = <Class>.find(<arg>)
    let find_call = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(model_const(model_class, span)),
            method: Symbol::from("find"),
            args: vec![arg.clone()],
            block: None,
            parenthesized: true,
        },
    );
    let lhs_assign = Expr::new(
        span,
        ExprNode::Assign {
            target: LValue::Ivar { name: lhs.clone() },
            value: find_call,
        },
    );

    // if @<lhs>.<fk> != @<parent>.id; head(:not_found); return; end
    let lhs_fk = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(ivar(lhs.as_str(), span)),
            method: Symbol::from(fk),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let parent_id = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(ivar(parent.as_str(), span)),
            method: Symbol::from("id"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let cond = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(lhs_fk),
            method: Symbol::from("!="),
            args: vec![parent_id],
            block: None,
            parenthesized: false,
        },
    );
    let head_call = Expr::new(
        span,
        ExprNode::Send {
            recv: None,
            method: Symbol::from("head"),
            args: vec![Expr::new(
                span,
                ExprNode::Lit { value: Literal::Sym { value: Symbol::from("not_found") } },
            )],
            block: None,
            parenthesized: true,
        },
    );
    let return_stmt = Expr::new(
        span,
        ExprNode::Return {
            value: Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
        },
    );
    let if_body = Expr::new(
        span,
        ExprNode::Seq { exprs: vec![head_call, return_stmt] },
    );
    let if_stmt = Expr::new(
        span,
        ExprNode::If {
            cond,
            then_branch: if_body,
            else_branch: Expr::new(span, ExprNode::Seq { exprs: vec![] }),
        },
    );

    Expr::new(span, ExprNode::Seq { exprs: vec![lhs_assign, if_stmt] })
}

// ---------------------------------------------------------------------------
// `<Model>.new(<resource>_params)` → `<Model>.from_params(<resource>_params)`.
//
// The typed-factory rewrite that replaces the legacy `.to_h`-wrap pass.
// Now that the `<resource>_params` helper returns a typed `<Resource>Params`
// (synthesized from the controller's `permit` declaration via
// `controller_to_library::params`), the model's `new(attrs: Hash)`
// constructor isn't the right entry point — `from_params` takes the
// typed instance and assigns each permitted field through the named
// accessor.
//
// `create` / `create!` ride the same rewrite. Rails composes them as
// `new(attrs)` + save over an attribute HASH, so a typed params object
// reaching the runtime's `create` would be indexed like a Hash and
// NoMethodError. `create_from_params` is that composition over the typed
// factory (`model_to_library::schema::push_create_from_params_method`).
//
// Match shape: `<Const>.new|create|create!(<bare _params helper call>)`
// where the helper's name is in `privs` and ends with `_params`, and
// `<Const>` is the model the helper's resource names — the condition the
// model lowerer synthesizes the factory under. Any other argument shape
// (Hash literal, Array, …) flows through unchanged.
// ---------------------------------------------------------------------------

pub(super) fn rewrite_model_new_to_from_params(
    expr: &Expr,
    privs: &[Action],
    params_specs: &ParamsSpecs,
) -> Expr {
    // No empty-map bail: `match_params_helper` also recognizes the
    // permit chain written inline at the call site (by now a
    // `<Class>.from_raw(@params)`), and a controller that writes it that
    // way defines no `<x>_params` helper at all.
    let helper_specs = super::params::helper_spec_map(privs, params_specs);
    map_expr(expr, &|e| {
        let ExprNode::Send {
            recv: Some(model_recv),
            method,
            args,
            block: None,
            parenthesized,
        } = &*e.node
        else {
            return None;
        };
        if args.len() != 1 {
            return None;
        }
        // Only rewrite `<Const>.…` shapes — leaves `instance.new(...)`
        // (rare but legal) untouched.
        let ExprNode::Const { path } = &*model_recv.node else {
            return None;
        };
        let spec = match_params_helper(&args[0], &helper_specs, params_specs)?;
        // The typed factories live on the model whose resource this list
        // permits; `Membership.create(boost_params)` has none to reach.
        let model = path.last()?;
        if crate::naming::snake_case(model.as_str()) != spec.resource.as_str() {
            return None;
        }
        let target = match method.as_str() {
            "new" => super::params::model_from_params_name(spec),
            "create" => super::params::model_create_from_params_name(spec, false),
            "create!" => super::params::model_create_from_params_name(spec, true),
            _ => return None,
        };
        Some(Expr::new(
            e.span,
            ExprNode::Send {
                recv: Some(model_recv.clone()),
                method: target,
                args: vec![args[0].clone()],
                block: None,
                parenthesized: *parenthesized,
            },
        ))
    })
}

// ---------------------------------------------------------------------------
// `<record>.update(<resource>_params)` → `<record>.update_from_<class>(...)`
// for EVERY permit list.
//
// The model's plain `update` / `update!` take an attribute Hash (Rails'
// own contract). A controller handing one a typed params object is the
// site the lowerer already owns, so it is the site that moves: each
// permit list has a typed update sized to exactly its fields, and this
// rewrite points the call at it by the helper's name. Two lists for one
// resource (campfire's `Users::ProfilesController` adds `:bio` to the
// four fields `UsersController` permits) are unrelated types on every
// strict target and could never have shared a method anyway.
// ---------------------------------------------------------------------------

pub(super) fn rewrite_update_to_typed_variant(
    expr: &Expr,
    privs: &[Action],
    params_specs: &ParamsSpecs,
) -> Expr {
    // No empty-map bail: `match_params_helper` also recognizes the
    // permit chain written inline at the call site (by now a
    // `<Class>.from_raw(@params)`), and a controller that writes it that
    // way defines no `<x>_params` helper at all.
    let helper_specs = super::params::helper_spec_map(privs, params_specs);
    let classes = helper_specs.iter().map(|(name, spec)| (name.clone(), spec.class_id.clone())).collect();
    let sources = super::params_sources::ParamsSources::new(expr, classes, params_specs);
    map_expr(expr, &|e| {
        let ExprNode::Send { recv: Some(recv), method, args, block: None, parenthesized } =
            &*e.node
        else {
            return None;
        };
        let bang = match method.as_str() {
            "update" => false,
            "update!" => true,
            _ => return None,
        };
        if args.len() != 1 {
            return None;
        }
        let spec = match_params_helper(&args[0], &helper_specs, params_specs)
            // Not a Hash's own `update`.
            .or_else(|| params_specs.by_class(&sources.class(&args[0], params_specs).filter(|_| !sources.is_hash(recv))?))?;
        // The variant exists only on the model the resource is named
        // after. With none (a record wrapped under another key), the
        // call stays Rails' `update` / `update!`; once the body is typed,
        // `typed_update::hand_update_the_attrs` gives it the attribute Hash
        // when the argument turns out to be the params object (#856).
        if !super::typed_update::has_typed_update(params_specs, spec) {
            return None;
        }
        Some(Expr::new(
            e.span,
            ExprNode::Send {
                recv: Some(recv.clone()),
                method: super::params::model_update_name(spec, bang),
                args: vec![args[0].clone()],
                block: None,
                parenthesized: *parenthesized,
            },
        ))
    })
}

pub(super) fn rewrite_assign_to_typed_variant(
    expr: &Expr,
    privs: &[Action],
    params_specs: &ParamsSpecs,
) -> Expr {
    let helpers: BTreeMap<Symbol, crate::ident::ClassId> = super::params::helper_spec_map(privs, params_specs)
        .into_iter()
        .map(|(name, spec)| (name, spec.class_id.clone()))
        .collect();
    let sources = super::params_sources::ParamsSources::new(expr, helpers, params_specs);
    map_expr(expr, &|e| {
        let (recv, value) = super::params::attributes_assignment(e)?;
        let class = super::params::assigned_params_class(value, &|v| sources.class(v, params_specs))?;
        let spec = params_specs.by_class(&class)?;
        if !spec.wants_assign || !super::typed_update::has_typed_update(params_specs, spec) {
            return None;
        }
        Some(Expr::new(
            e.span,
            ExprNode::Send {
                recv: Some(recv.clone()),
                method: super::params::model_assign_name(spec),
                args: vec![value.clone()],
                block: None,
                parenthesized: true,
            },
        ))
    })
}

// ---------------------------------------------------------------------------
// `destroy!` → `destroy`. Spinel's runtime model exposes one destroy
// method (raise-on-failure semantics); the bang form has no separate
// behavior to preserve, so the surface gets normalized here. Applies to
// any Send (any recv shape) whose method name is exactly `destroy!`.
// ---------------------------------------------------------------------------

pub(super) fn rewrite_destroy_bang(expr: &Expr) -> Expr {
    map_expr(expr, &|e| match &*e.node {
        ExprNode::Send { recv, method, args, block, parenthesized }
            if method.as_str() == "destroy!" =>
        {
            Some(Expr::new(
                e.span,
                ExprNode::Send {
                    recv: recv.as_ref().map(rewrite_destroy_bang),
                    method: Symbol::from("destroy"),
                    args: args.iter().map(rewrite_destroy_bang).collect(),
                    block: block.as_ref().map(rewrite_destroy_bang),
                    parenthesized: *parenthesized,
                },
            ))
        }
        _ => None,
    })
}

/// `request.format.html?` → `self.request_format == :html`,
/// `request.format.to_s` → its Mime string, and
/// `request.format = :html` → `self.pin_request_format(:html)`: a later
/// `respond_to` reads the pinned format before the request's.
///
/// Rails' `request.format` is a `Mime::Type` whose predicates answer
/// "is this the negotiated format"; the controller already carries that
/// answer as `request_format`, the Symbol main.rb seeds from the path
/// suffix and the route's `format:` and every flattened `respond_to`
/// branches on. Asking the Request object instead reached a different
/// question on each lane — the CRuby overlay Request has no `format`,
/// so the call fell through to `Kernel#format` (private: a NoMethodError
/// on lobsters' story page, which canonicalizes its title only for
/// html), and the shared Request's is a String with no predicates.
pub(super) fn rewrite_request_format(expr: &Expr) -> Expr {
    fn is_request_format(e: &Expr) -> bool {
        let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*e.node else {
            return false;
        };
        method.as_str() == "format"
            && args.is_empty()
            && matches!(&*r.node, ExprNode::Send { recv: None, method, args, block: None, .. }
                if method.as_str() == "request" && args.is_empty())
    }
    fn request_format(span: Span) -> Expr {
        Expr::new(
            span,
            ExprNode::Send {
                recv: Some(Expr::new(span, ExprNode::SelfRef)),
                method: Symbol::from("request_format"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        )
    }
    map_expr(expr, &|e| match &*e.node {
        // `request.format.to_s` — the negotiated Mime::Type's string
        // (`"text/html"`), which campfire folds into its cache keys.
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if args.is_empty() && method.as_str() == "to_s" && is_request_format(r) =>
        {
            let lookup = Expr::new(
                e.span,
                ExprNode::Send {
                    recv: Some(Expr::new(
                        e.span,
                        ExprNode::Const { path: vec![Symbol::from("Mime"), Symbol::from("Type")] },
                    )),
                    method: Symbol::from("lookup_by_extension"),
                    args: vec![request_format(e.span)],
                    block: None,
                    parenthesized: true,
                },
            );
            Some(Expr::new(
                e.span,
                ExprNode::Send {
                    recv: Some(lookup),
                    method: Symbol::from("to_s"),
                    args: vec![],
                    block: None,
                    parenthesized: false,
                },
            ))
        }
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if args.is_empty() && method.as_str().ends_with('?') && is_request_format(r) =>
        {
            let fmt = method.as_str().trim_end_matches('?');
            Some(Expr::new(
                e.span,
                ExprNode::Send {
                    recv: Some(request_format(e.span)),
                    method: Symbol::from("=="),
                    args: vec![Expr::new(
                        e.span,
                        ExprNode::Lit { value: Literal::Sym { value: Symbol::from(fmt) } },
                    )],
                    block: None,
                    parenthesized: false,
                },
            ))
        }
        ExprNode::Assign { target: LValue::Attr { recv, name }, value }
            if name.as_str() == "format"
                && matches!(&*recv.node, ExprNode::Send { recv: None, method, args, block: None, .. }
                    if method.as_str() == "request" && args.is_empty())
                && matches!(&*value.node, ExprNode::Lit { value: Literal::Sym { .. } }) =>
        {
            Some(Expr::new(
                e.span,
                ExprNode::Send {
                    recv: Some(Expr::new(e.span, ExprNode::SelfRef)),
                    method: Symbol::from("pin_request_format"),
                    args: vec![value.clone()],
                    block: None,
                    parenthesized: true,
                },
            ))
        }
        ExprNode::Send { recv: Some(recv), method, args, block: None, .. }
            if method.as_str() == "format="
                && args.len() == 1
                && matches!(&*recv.node, ExprNode::Send { recv: None, method, args, block: None, .. }
                    if method.as_str() == "request" && args.is_empty())
                && matches!(&*args[0].node, ExprNode::Lit { value: Literal::Sym { .. } }) =>
        {
            Some(Expr::new(
                e.span,
                ExprNode::Send {
                    recv: Some(Expr::new(e.span, ExprNode::SelfRef)),
                    method: Symbol::from("pin_request_format"),
                    args: vec![args[0].clone()],
                    block: None,
                    parenthesized: true,
                },
            ))
        }
        _ => None,
    })
}

// ---------------------------------------------------------------------------
// `params` rewrites. Spinel controllers don't have the magic `params`
// method — request params arrive as a plain Hash on `@params`. The two
// Rails 8 idioms encountered here:
//
//   - `params.expect(:id)` → `@params[:id].to_i` (single-symbol form;
//     coerces because @params holds string values from the URL).
//   - `params.expect(post: [ :title, :body ])` → `@params.require(:post)
//     .permit(:title, :body)` (the older strong-params form, which
//     spinel's runtime implements).
//
// And bare `params` references (with no method call) lower to `@params`.
// ---------------------------------------------------------------------------

pub(super) fn rewrite_params(expr: &Expr, preserve_scalar_expect: bool) -> Expr {
    map_expr(expr, &|e| match &*e.node {
        // `params.expect(...)` — recognized first so the recv is still
        // the original params receiver, before recursive rewrites change it.
        ExprNode::Send { recv: Some(recv), method, args, block, parenthesized }
            if method.as_str() == "expect"
                && is_bare_params(recv) =>
        {
            Some(rewrite_expect(args, block.as_ref(), *parenthesized, e.span, preserve_scalar_expect))
        }
        ExprNode::Send { recv: Some(recv), method, args, .. }
            if method.as_str() == "expect"
                && matches!(&*recv.node, ExprNode::Ivar { name } if name.as_str() == "params") =>
        {
            let [arg] = args.as_slice() else { return None };
            let ExprNode::Hash { entries, .. } = &*arg.node else { return None };
            params_expect_array(entries, e.span)
        }
        // Chained `params[:a][:b]...` — Rails' `ActionController::Parameters`
        // accesses nested hashes indifferently, while `@params` holds plain
        // String-keyed hashes. Matched top-down before single-level `params[:k]`
        // so nested Symbol keys stringify at every depth (`@params["comment"]["images"]`).
        ExprNode::Send { recv: Some(recv), method, args, block: None, .. }
            if method.as_str() == "[]"
                && args.len() == 1
                && is_params_index_chain(recv) =>
        {
            rewrite_params_index_chain(e, preserve_scalar_expect)
        }
        // Not left to the emitter's typed key coercion: a guard or filter body spliced in after analysis reaches it with `@params` typed as the controller's ivar, not the String-keyed store.
        ExprNode::Send { recv: Some(recv), method, args, block: None, parenthesized }
            if method.as_str() == "[]" && args.len() == 1 && is_bare_params(recv) && sym_arg(&args[0]).is_some() =>
        {
            let key = sym_arg(&args[0])?;
            Some(Expr::new(
                e.span,
                ExprNode::Send {
                    recv: Some(Expr::new(recv.span, ExprNode::Ivar { name: Symbol::from("params") })),
                    method: method.clone(),
                    args: vec![Expr::new(args[0].span, ExprNode::Lit { value: Literal::Str { value: key } })],
                    block: None,
                    parenthesized: *parenthesized,
                },
            ))
        }
        // Bare `params` (no recv, no args, no block) → `@params`.
        ExprNode::Send { recv: None, method, args, block: None, .. }
            if method.as_str() == "params" && args.is_empty() =>
        {
            Some(Expr::new(e.span, ExprNode::Ivar { name: Symbol::from("params") }))
        }
        // `params.require(:r).permit(...)` — NOT ours. That chain belongs
        // to the permit rewrite, and half-rewriting it would leave
        // `.permit` hanging off a plain Hash: one NoMethodError traded
        // for another, with the emit looking fixed. Matched here, ahead
        // of the `require` arm below, and returned with only the bare
        // `params` swapped for `@params` — `map_expr` is top-down and
        // does not recurse into a replacement, so this shields the
        // inner `require` from the arm that follows.
        ExprNode::Send { recv: Some(permit_recv), method, args, block, parenthesized }
            if method.as_str() == "permit" =>
        {
            let ExprNode::Send {
                recv: Some(inner_recv),
                method: inner,
                args: inner_args,
                block: None,
                parenthesized: inner_paren,
            } = &*permit_recv.node
            else {
                return None;
            };
            if inner.as_str() != "require" || !is_bare_params(inner_recv) {
                return None;
            }
            let shielded = Expr::new(
                permit_recv.span,
                ExprNode::Send {
                    recv: Some(Expr::new(
                        inner_recv.span,
                        ExprNode::Ivar { name: Symbol::from("params") },
                    )),
                    method: inner.clone(),
                    args: inner_args.clone(),
                    block: None,
                    parenthesized: *inner_paren,
                },
            );
            Some(Expr::new(
                e.span,
                ExprNode::Send {
                    recv: Some(shielded),
                    method: method.clone(),
                    args: args.clone(),
                    block: block.clone(),
                    parenthesized: *parenthesized,
                },
            ))
        }
        // `params.require(:user)[:role]` — an INDEX on the required
        // sub-hash. Rails' `require` answers an
        // `ActionController::Parameters`, whose access is indifferent;
        // `@params` is a plain String-keyed Hash, so a Symbol key finds
        // nothing and the read answers nil. That is a SILENT wrong
        // answer, not an error: campfire's
        // `params.require(:user)[:role].presence_in(%w[…]) || "member"`
        // would have quietly demoted every role change to the default
        // if the `||` had come first — what it did instead was die on
        // `presence_in` for nil, one method later.
        //
        // Matched AHEAD of the standalone-`require` arm and rebuilt
        // whole, because `map_expr` is top-down and does not recurse
        // into a replacement: the index is the outer node, so the
        // require underneath it has to be lowered here or not at all.
        // The type-directed index coercion in the Ruby expr emitter
        // cannot serve this — it keys on a `Hash[String, _]` receiver,
        // and `require_key` is declared to answer a `ParamValue`.
        ExprNode::Send { recv: Some(idx_recv), method, args, block: None, parenthesized }
            if method.as_str() == "[]"
                && args.len() == 1
                && sym_arg(&args[0]).is_some()
                && matches!(&*idx_recv.node,
                    ExprNode::Send { recv: Some(r), method: m, args: a, block: None, .. }
                        if m.as_str() == "require"
                            && a.len() == 1
                            && is_bare_params(r)
                            && sym_or_str_arg(&a[0]).is_some()) =>
        {
            let ExprNode::Send { args: require_args, .. } = &*idx_recv.node else {
                return None;
            };
            let key = sym_or_str_arg(&require_args[0])?;
            let required = Expr::new(
                idx_recv.span,
                ExprNode::Send {
                    recv: Some(const_path(&["Params"], idx_recv.span)),
                    method: Symbol::from("require_key"),
                    args: vec![
                        Expr::new(idx_recv.span, ExprNode::Ivar { name: Symbol::from("params") }),
                        Expr::new(
                            idx_recv.span,
                            ExprNode::Lit { value: Literal::Str { value: key } },
                        ),
                    ],
                    block: None,
                    parenthesized: true,
                },
            );
            let field = sym_arg(&args[0])?;
            Some(Expr::new(
                e.span,
                ExprNode::Send {
                    recv: Some(required),
                    method: method.clone(),
                    args: vec![Expr::new(
                        args[0].span,
                        ExprNode::Lit { value: Literal::Str { value: field } },
                    )],
                    block: None,
                    parenthesized: *parenthesized,
                },
            ))
        }
        // `params.require(:url)` STANDING ALONE — Rails' assertion that a
        // parameter was supplied, answering the value. `@params` is a
        // plain Hash and `require` on one reaches Kernel's PRIVATE
        // method, which is how this announced itself: "private method
        // 'require' called for an instance of Hash", in four tests
        // across three files.
        //
        // Only when it is not the receiver of a `.permit` — that chain
        // is the permit rewrite's, and half-rewriting it would leave
        // `.permit` hanging off a Hash, trading one NoMethodError for
        // another while looking fixed.
        ExprNode::Send { recv: Some(recv), method, args, block: None, .. }
            if method.as_str() == "require"
                && args.len() == 1
                && is_bare_params(recv)
                && sym_or_str_arg(&args[0]).is_some() =>
        {
            let key = sym_or_str_arg(&args[0])?;
            Some(Expr::new(
                e.span,
                ExprNode::Send {
                    recv: Some(const_path(&["Params"], e.span)),
                    method: Symbol::from("require_key"),
                    args: vec![
                        Expr::new(e.span, ExprNode::Ivar { name: Symbol::from("params") }),
                        Expr::new(
                            e.span,
                            ExprNode::Lit { value: Literal::Str { value: key } },
                        ),
                    ],
                    block: None,
                    parenthesized: true,
                },
            ))
        }
        _ => None,
    })
}

/// The literal name of a `[:sym]` index argument.
fn sym_arg(arg: &Expr) -> Option<String> {
    match &*arg.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        _ => None,
    }
}

/// The literal key of a `require(:sym)` / `require("str")` argument.
pub(super) fn sym_or_str_arg(arg: &Expr) -> Option<String> {
    match &*arg.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// `redirect_to` polymorphic rewrite. Rails' `redirect_to @article` does
// implicit polymorphic resolution to `article_path(@article)`; spinel
// requires the explicit form. The IR-level shape:
//
//   Send { method: "redirect_to", args: [Ivar{name}, ...kwargs] }
//
// becomes:
//
//   Send { method: "redirect_to", args: [
//     Send { recv: Const(RouteHelpers), method: "<name>_path",
//            args: [Send { recv: Ivar{name}, method: "id" }] },
//     ...kwargs
//   ], parenthesized: true }
//
// Only the first positional arg is rewritten; trailing keyword-hash
// args (notice:, status:) pass through unchanged.
// ---------------------------------------------------------------------------

pub(super) fn rewrite_redirect_to(
    expr: &Expr,
    shadowed: &HashSet<Symbol>,
    route_helpers: &crate::det::HashMap<String, Vec<bool>>,
) -> Expr {
    map_expr(expr, &|e| match &*e.node {
        ExprNode::Send { recv: None, method, args, block, .. }
            if method.as_str() == "redirect_to" && !args.is_empty() =>
        {
            // Two recognized first-arg shapes:
            //   - `@x` (Ivar) → wrap as `RouteHelpers.<x>_path(@x.id)`.
            //   - Unshadowed `<x>_path` (no-recv Send) → prefix
            //     with RouteHelpers so all redirect_to call sites
            //     render uniformly with the parenthesized form.
            //
            // Other shapes (string URL, hash, …) leave the call alone
            // so we don't accidentally mangle an idiom we don't handle.
            let first = &args[0];
            let new_first = match &*first.node {
                // Not a String (`redirect_to @url`), nor a name no route has: both are the runtime's to answer.
                ExprNode::Ivar { name }
                    if !matches!(first.ty, Some(crate::ty::Ty::Str))
                        // Empty where the target does not hand its routes over.
                        && (route_helpers.is_empty() || route_helpers.contains_key(&format!("{}_path", name.as_str()))) =>
                {
                    polymorphic_path(name, e.span, route_helpers)
                }
                // `redirect_to @mod_mail_message.mod_mail` — a reader on
                // an ivar, polymorphic the same way, when a one-segment
                // `<reader>_path` helper exists to name it. That gate is
                // what keeps `redirect_to @story.url` (a String) intact.
                // The record goes in whole: emit's route-param pass
                // projects it (`id`, or `to_param` for a slug model).
                ExprNode::Send { recv: Some(r), method: m, args: m_args, block: None, .. }
                    if m_args.is_empty()
                        && matches!(&*r.node, ExprNode::Ivar { .. })
                        && route_helpers
                            .get(&format!("{}_path", m.as_str()))
                            .is_some_and(|segs| segs.len() == 1) =>
                {
                    Expr::new(
                        first.span,
                        ExprNode::Send {
                            recv: Some(const_path(&["RouteHelpers"], first.span)),
                            method: Symbol::from(format!("{}_path", m.as_str())),
                            args: vec![first.clone()],
                            block: None,
                            parenthesized: true,
                        },
                    )
                }
                ExprNode::Send { recv: None, method: m, args: m_args, block: m_block, parenthesized }
                    if m.as_str().ends_with("_path")
                        && !shadowed.contains(m)
                        && route_helper_query_splat_index(m.as_str(), m_args, route_helpers).is_none() =>
                {
                    Expr::new(
                        first.span,
                        ExprNode::Send {
                            recv: Some(const_path(&["RouteHelpers"], first.span)),
                            method: m.clone(),
                            args: m_args.clone(),
                            block: m_block.clone(),
                            parenthesized: *parenthesized,
                        },
                    )
                }
                _ => first.clone(),
            };
            let mut new_args = vec![new_first];
            let mut dropped = false;
            for a in args.iter().skip(1) {
                if let ExprNode::Hash { entries, kwargs: true } = &*a.node {
                    // Not passed on: a key that is no flash type the app registered (lobsters' `success:` with no `add_flash_types`) is one Rails' redirect_to ignores, and the runtime's takes no such keyword.
                    let kept: Vec<_> = entries
                        .iter()
                        .filter(|(k, _)| match &*k.node {
                            ExprNode::Lit { value: Literal::Sym { value } } => {
                                matches!(value.as_str(), "notice" | "alert" | "status" | "flash" | "allow_other_host")
                            }
                            _ => true,
                        })
                        .cloned()
                        .collect();
                    if kept.len() != entries.len() {
                        dropped = true;
                        if !kept.is_empty() {
                            new_args.push(Expr::new(a.span, ExprNode::Hash { entries: kept, kwargs: true }));
                        }
                        continue;
                    }
                }
                new_args.push(a.clone());
            }
            if !dropped && new_args[0] == args[0] {
                return None;
            }
            Some(Expr::new(
                e.span,
                ExprNode::Send {
                    recv: None,
                    method: Symbol::from("redirect_to"),
                    args: new_args,
                    block: block.clone(),
                    parenthesized: true,
                },
            ))
        }
        // Rails passes these two's options to `redirect_to`, which ignores a key it does not know.
        ExprNode::Send { recv: None, method, args, block, parenthesized }
            if matches!(method.as_str(), "redirect_back" | "redirect_back_or_to") =>
        {
            let (last, before) = args.split_last()?;
            let ExprNode::Hash { entries, kwargs: true } = &*last.node else { return None };
            let known = |k: &Expr| match &*k.node {
                ExprNode::Lit { value: Literal::Sym { value } } => {
                    matches!(value.as_str(), "fallback_location" | "notice" | "alert" | "status" | "flash" | "allow_other_host")
                }
                _ => true,
            };
            if entries.iter().all(|(k, _)| known(k)) {
                return None;
            }
            let kept: Vec<_> = entries.iter().filter(|(k, _)| known(k)).cloned().collect();
            // Not dropped with the option: Ruby runs its value whatever Rails does with it.
            let mut run: Vec<Expr> = entries
                .iter()
                .filter(|(k, v)| !known(k) && !matches!(&*v.node, ExprNode::Lit { .. } | ExprNode::Var { .. } | ExprNode::Ivar { .. } | ExprNode::Const { .. }))
                .map(|(_, v)| v.clone())
                .collect();
            let mut new_args = before.to_vec();
            if !kept.is_empty() {
                new_args.push(Expr::new(last.span, ExprNode::Hash { entries: kept, kwargs: true }));
            }
            let call = Expr::new(
                e.span,
                ExprNode::Send { recv: None, method: method.clone(), args: new_args, block: block.clone(), parenthesized: *parenthesized },
            );
            if run.is_empty() {
                return Some(call);
            }
            run.push(call);
            Some(Expr::new(e.span, ExprNode::Seq { exprs: run }))
        }
        _ => None,
    })
}

/// `render(:show, …, location: @article)` or
/// `head :created, location: @article` — Rails' POST-201 idioms.
/// The kwarg value is a polymorphic record reference; rewrite to
/// `RouteHelpers.<singular>_path(@x.id)` so the runtime's
/// response location handling sees a path string. Mirrors the
/// `redirect_to @x` polymorphic rewrite below; runs over render/head
/// Sends specifically (not redirect_to, which has its own pass).
pub(super) fn rewrite_response_location_kwarg(expr: &Expr, route_helpers: &crate::det::HashMap<String, Vec<bool>>) -> Expr {
    map_expr(expr, &|e| match &*e.node {
        ExprNode::Send { recv: None, method, args, block, parenthesized }
            if (method.as_str() == "render" || method.as_str() == "head") && !args.is_empty() =>
        {
            let new_args: Vec<Expr> = args
                .iter()
                .map(|a| rewrite_location_in_kwargs(a, route_helpers))
                .collect();
            if new_args
                .iter()
                .zip(args.iter())
                .all(|(a, b)| std::ptr::eq(a.node.as_ref(), b.node.as_ref()))
            {
                // No change — let map_expr recurse normally.
                return None;
            }
            Some(Expr::new(
                e.span,
                ExprNode::Send {
                    recv: None,
                    method: method.clone(),
                    args: new_args,
                    block: block.clone(),
                    parenthesized: *parenthesized,
                },
            ))
        }
        _ => None,
    })
}

fn rewrite_location_entries(
    entries: &[(Expr, Expr)],
    route_helpers: &crate::det::HashMap<String, Vec<bool>>,
) -> Option<Vec<(Expr, Expr)>> {
    let mut changed = false;
    let new_entries: Vec<(Expr, Expr)> = entries
        .iter()
        .map(|(k, v)| {
            let is_location = matches!(
                &*k.node,
                ExprNode::Lit { value: Literal::Sym { value } }
                    if value.as_str() == "location"
            );
            if !is_location {
                return (k.clone(), v.clone());
            }
            match &*v.node {
                ExprNode::Ivar { name } => {
                    changed = true;
                    (k.clone(), polymorphic_path(name, v.span, route_helpers))
                }
                _ => (k.clone(), v.clone()),
            }
        })
        .collect();
    changed.then_some(new_entries)
}

fn rewrite_location_in_splat(
    expr: &Expr,
    route_helpers: &crate::det::HashMap<String, Vec<bool>>,
) -> Option<Expr> {
    match &*expr.node {
        ExprNode::Hash { entries, kwargs } => {
            let new_entries = rewrite_location_entries(entries, route_helpers)?;
            let mut out = Expr::new(
                expr.span,
                ExprNode::Hash { entries: new_entries, kwargs: *kwargs },
            );
            out.decisions = expr.decisions;
            Some(out)
        }
        ExprNode::Send { recv: Some(recv), method, args, block: None, parenthesized }
            if method.as_str() == "merge" && args.len() == 1 =>
        {
            let new_recv = rewrite_location_in_splat(recv, route_helpers);
            let new_arg = rewrite_location_in_splat(&args[0], route_helpers);
            if new_recv.is_none() && new_arg.is_none() {
                return None;
            }
            let mut out = Expr::new(
                expr.span,
                ExprNode::Send {
                    recv: Some(new_recv.unwrap_or_else(|| recv.clone())),
                    method: method.clone(),
                    args: vec![new_arg.unwrap_or_else(|| args[0].clone())],
                    block: None,
                    parenthesized: *parenthesized,
                },
            );
            out.decisions = expr.decisions;
            Some(out)
        }
        _ => None,
    }
}

/// If `arg` is a kwarg-Hash (or keyword splat / forwarded kwargs) with a
/// `location:` entry whose value is a polymorphic record ref (Ivar), rewrite
/// that entry's value to a path-helper call. Other shapes pass through untouched.
fn rewrite_location_in_kwargs(arg: &Expr, route_helpers: &crate::det::HashMap<String, Vec<bool>>) -> Expr {
    match &*arg.node {
        ExprNode::Hash { entries, kwargs: true } => {
            let Some(new_entries) = rewrite_location_entries(entries, route_helpers) else {
                return arg.clone();
            };
            Expr::new(
                arg.span,
                ExprNode::Hash { entries: new_entries, kwargs: true },
            )
        }
        ExprNode::ForwardKeywordsWithPairs { entries } => {
            let Some(new_entries) = rewrite_location_entries(entries, route_helpers) else {
                return arg.clone();
            };
            Expr::new(
                arg.span,
                ExprNode::ForwardKeywordsWithPairs { entries: new_entries },
            )
        }
        ExprNode::KeywordSplat { value } => {
            let Some(new_val) = rewrite_location_in_splat(value, route_helpers) else {
                return arg.clone();
            };
            Expr::new(arg.span, ExprNode::KeywordSplat { value: new_val })
        }
        _ if arg.decisions & crate::expr::ERASED_KEYWORD_SPLAT != 0 => {
            rewrite_location_in_splat(arg, route_helpers).unwrap_or_else(|| arg.clone())
        }
        _ => arg.clone(),
    }
}

/// `RouteHelpers.<ivar_name>_path(@<ivar_name>.id)` — the explicit form
/// that replaces Rails' polymorphic `redirect_to @x`. A model with its
/// own `to_param` passes the record whole
/// (`ruby_family_helper_id_segments` marks its segment), which the
/// route-param projection sends `to_param`.
fn polymorphic_path(ivar_name: &Symbol, span: Span, route_helpers: &crate::det::HashMap<String, Vec<bool>>) -> Expr {
    let helper_name = format!("{}_path", ivar_name.as_str());
    let record = ivar(ivar_name.as_str(), span);
    let ivar_id = if route_helpers.get(&helper_name).is_some_and(|segs| segs == &[false]) { record } else { read_of(&record, "id") };
    Expr::new(
        span,
        ExprNode::Send {
            recv: Some(const_path(&["RouteHelpers"], span)),
            method: Symbol::from(helper_name),
            args: vec![ivar_id],
            block: None,
            parenthesized: true,
        },
    )
}

// ---------------------------------------------------------------------------
// `<x>_path` / `<x>_url` route-helper prefix. Bare calls to route
// helpers (`Send` with no recv whose method ends in `_path` or `_url`)
// get the `RouteHelpers.` receiver added. Spinel's runtime defines
// every helper as a module function on `RouteHelpers`; controllers
// and tests must reach them through that namespace, since the
// `xxx_path` / `xxx_url` magic Rails injects via include doesn't
// exist here.
//
// This pass runs AFTER `rewrite_redirect_to` so the polymorphic
// rewrite's freshly-synthesized `RouteHelpers.x_path(...)` calls (which
// have a recv) are skipped — only original bare calls get the prefix.
//
// `shadowed` are names the caller's own scope DEFINES as methods — a
// controller's (or its ancestors') own `def post_authenticating_url`,
// `def logo_path(filename)`, `def next_page_url`. The suffix alone is a
// heuristic, and Ruby's answer is not a heuristic: a defined method wins
// over anything Rails injects. Without the set, campfire's
// `redirect_to post_authenticating_url` — a private method on the
// Authentication concern — became `RouteHelpers.post_authenticating_path`
// and raised NoMethodError on a module that has no such route. Mastodon
// has 120 controller methods with this shape.
// ---------------------------------------------------------------------------

/// The `Rails.application.routes.url_helpers` receiver chain — Rails'
/// spelling for reaching a path helper from somewhere with no helper
/// mixin (a model, a job, a test body).
pub(crate) fn is_rails_url_helpers_chain(e: &Expr) -> bool {
    let mut node = &*e.node;
    for step in ["url_helpers", "routes", "application"] {
        let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = node else {
            return false;
        };
        if method.as_str() != step || !args.is_empty() {
            return false;
        }
        node = &*r.node;
    }
    matches!(node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "Rails")
}

/// Drop that receiver, leaving the BARE call the rewrite below already
/// knows how to ground.
///
/// A pre-pass rather than another arm in the map: the arm would have to
/// reproduce the id-projection the bare form gets, because `map_expr`
/// does not descend into a replacement it just made. Normalizing first
/// means the two spellings take exactly one path, which is the point —
/// campfire's `Webhook#message_path` and its own test write the same
/// call, and only the model's was grounded.
fn strip_url_helpers_receiver(expr: &Expr) -> Expr {
    map_expr(expr, &|e| {
        let ExprNode::Send { recv: Some(r), method, args, block, parenthesized } = &*e.node
        else {
            return None;
        };
        if !(method.as_str().ends_with("_path") || method.as_str().ends_with("_url")) {
            return None;
        }
        if !is_rails_url_helpers_chain(r) {
            return None;
        }
        let mut bare = Expr::new(
            e.span,
            ExprNode::Send {
                recv: None,
                method: method.clone(),
                args: args.iter().map(strip_url_helpers_receiver).collect(),
                block: block.as_ref().map(strip_url_helpers_receiver),
                parenthesized: *parenthesized,
            },
        );
        // Not left to `route_url_options`: it ran while the receiver was on, and its chained form is the library emit's.
        // Only with a `host:`: without one it would drop a `protocol:` that `url_from_path` cannot take.
        let names_host = args.last().is_some_and(|a| matches!(&*a.node, ExprNode::Hash { entries, .. }
            if entries.iter().any(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "host"))));
        if names_host {
            let helper: crate::det::HashSet<String> = std::iter::once(method.as_str().to_string()).collect();
            crate::lower::route_url_options::rewrite_node(&mut bare, &helper);
        }
        Some(bare)
    })
}

pub fn rewrite_route_helpers(
    expr: &Expr,
    shadowed: &HashSet<Symbol>,
    id_segments: &crate::det::HashMap<String, Vec<bool>>,
) -> Expr {
    rewrite_route_helpers_with(expr, shadowed, id_segments, false)
}

/// `rewrite_route_helpers` for a CONTROLLER body, where a `_url` helper
/// answers an absolute URL: `articles_url` →
/// `url_from_path(RouteHelpers.articles_path)`. `ActionController::Base
/// #url_from_path` (runtime/ruby/action_controller/base.rb) builds it
/// the way Rails' `url_for` does — the request's protocol, host and
/// optional port, each overridden by the controller's own
/// `default_url_options`. The helper runs on `self`, which is what lets
/// an app's `default_url_options` override reach it.
///
/// Folding onto the bare path, as test bodies still do, made
/// `render plain: articles_url` answer `/articles` where Rails answers
/// `http://www.example.com/articles`, and `head :created, location:
/// message_url(@message)` a relative Location.
pub fn rewrite_controller_route_helpers(
    expr: &Expr,
    shadowed: &HashSet<Symbol>,
    id_segments: &crate::det::HashMap<String, Vec<bool>>,
) -> Expr {
    rewrite_route_helpers_with(expr, shadowed, id_segments, true)
}

fn rewrite_route_helpers_with(
    expr: &Expr,
    shadowed: &HashSet<Symbol>,
    id_segments: &crate::det::HashMap<String, Vec<bool>>,
    absolute_urls: bool,
) -> Expr {
    let expr = &strip_url_helpers_receiver(expr);
    map_expr(expr, &|e| match &*e.node {
        // `controller_path` is ActionController::Base's underscored
        // namespace path (`"admin/users"`), never a route helper — the
        // `_path` suffix alone would otherwise steal bare calls into
        // `RouteHelpers.controller_path` and leave the synthesized
        // Base override unreachable.
        ExprNode::Send { recv: None, method, args, block, parenthesized }
            if (method.as_str().ends_with("_path")
                || method.as_str().ends_with("_url"))
                && method.as_str() != "controller_path"
                && !shadowed.contains(method) =>
        {
            // `RouteHelpers` only emits `_path` helpers — Rails'
            // `_url` form differs by host prefix. Dispatch `_url` onto
            // its `_path` twin; a controller body then adds the host
            // half (`to_url` below), and a test body keeps the path,
            // which its harness resolves against the session's host.
            let raw = method.as_str();
            let dispatch_method = Symbol::from(path_twin(raw));
            // Polymorphic AR-instance → `.id` extraction. Rails
            // accepts `article_url(@article)` and dispatches via
            // implicit `.id`; the route_helpers in this codebase take
            // an `id: number` directly. Extract `.id` for:
            //   - Ivar args (`@article` → `@article.id`)
            //   - Class-method calls on capital-named Const recvs
            //     (`Article.last`, `Article.find(1)` → `<x>.id`).
            //     Heuristic at lower time: a Send whose recv is a
            //     Const with capitalized first segment is almost
            //     always a model class method returning an instance.
            // Already-projected args (`@article.id`) pass through
            // since they're Sends with method `id` — adding another
            // `.id` would double-wrap, so detect that shape.
            // …and only where the SEGMENT this argument fills is
            // id-shaped. campfire's `join_url(@join_code)` fills
            // `:join_code`, a string column, and the blind projection
            // emitted `@join_code.id` — `undefined method 'id' for an
            // instance of String`, on the page every join link points
            // at. A helper this table does not know keeps the old
            // blind behaviour: the table is built from the app's own
            // routes, so a miss means the call is not a route helper
            // and the shape test below is the only signal there is.
            let shape = id_segments.get(dispatch_method.as_str());
            // An erased `**splat` of query options. Split it off the
            // positional list and render it at run time — see
            // `routes_to_library::build_query_suffix_helper` for why the
            // keys cannot be read statically.
            let splat_at =
                route_helper_query_splat_index(raw, args, id_segments);
            let args_all = args;
            let args: &[Expr] = match splat_at {
                Some(i) => &args[..i],
                None => args.as_slice(),
            };
            let mut projected_args: Vec<Expr> = args
                .iter()
                .enumerate()
                .map(|(i, arg)| {
                    if fills_id_segment(shape, i) && passes_a_record(arg) {
                        Expr::new(
                            arg.span,
                            ExprNode::Send {
                                recv: Some(arg.clone()),
                                method: Symbol::from("id"),
                                args: vec![],
                                block: None,
                                parenthesized: false,
                            },
                        )
                    } else {
                        rewrite_route_helpers_with(arg, shadowed, id_segments, absolute_urls)
                    }
                })
                .collect();
            // The path, with its query suffix when the call carried one;
            // a controller's `_url` then takes the host half on top.
            let absolute = absolute_urls && raw.ends_with("_url");
            // Not query keys: a `_url`'s `protocol:` and `port:` are the host half, over the class's `default_url_options`.
            let mut call_protocol: Option<Expr> = None;
            let mut call_port: Option<Expr> = None;
            if absolute
                && let Some(last) = projected_args.last_mut()
                && let ExprNode::Hash { entries, kwargs: true } = &mut *last.node
            {
                let mut take = |key: &str| {
                    entries
                        .iter()
                        .position(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == key))
                        .map(|i| entries.remove(i).1)
                };
                call_protocol = take("protocol");
                call_port = take("port");
                if entries.is_empty() {
                    projected_args.pop();
                }
            }
            let call = Expr::new(
                e.span,
                ExprNode::Send {
                    recv: Some(const_path(&["RouteHelpers"], e.span)),
                    method: dispatch_method,
                    args: projected_args,
                    block: block
                        .as_ref()
                        .map(|b| rewrite_route_helpers_with(b, shadowed, id_segments, absolute_urls)),
                    parenthesized: *parenthesized,
                },
            );
            let to_url = |path: Expr| {
                if !absolute {
                    return path;
                }
                let nil = || Expr::new(e.span, ExprNode::Lit { value: Literal::Nil });
                let mut url_args = vec![path];
                if call_protocol.is_some() || call_port.is_some() {
                    url_args.push(call_protocol.clone().unwrap_or_else(nil));
                }
                if let Some(port) = call_port.clone() {
                    // Not the port alone: an explicit `port: nil` clears the class's port, as an omitted one does not.
                    url_args.push(port);
                    url_args.push(Expr { ty: Some(crate::ty::Ty::Bool), ..Expr::new(e.span, ExprNode::Lit { value: Literal::Bool { value: true } }) });
                }
                Expr::new(
                    e.span,
                    ExprNode::Send {
                        recv: None,
                        method: Symbol::from("url_from_path"),
                        args: url_args,
                        block: None,
                        parenthesized: true,
                    },
                )
            };
            let Some(i) = splat_at else { return Some(to_url(call)) };
            let splat = rewrite_route_helpers_with(
                route_helper_query_splat_value(&args_all[i]),
                shadowed,
                id_segments,
                absolute_urls,
            );
            let splat = query_suffix_argument(&args_all[i], splat);
            let anchor = route_helper_query_splat_anchor(&args_all[i])
                .map(|a| rewrite_route_helpers_with(a, shadowed, id_segments, absolute_urls));
            Some(to_url(query_suffix_after(call, splat, anchor, e.span)))
        }
        _ => None,
    })
}

/// Whether a route-helper argument is taken for a record, by shape: an
/// ivar, or a call on a capitalized constant (`Article.last`), that is
/// not typed a scalar and is not already an `id` read.
/// (A call answering a String or an Integer is its own `to_param`:
/// `shelf_path(Links.locale_for(user), 4)`.)
pub(crate) fn passes_a_record(arg: &Expr) -> bool {
    !types_to_a_scalar(arg)
        && match &*arg.node {
            ExprNode::Ivar { .. } => true,
            ExprNode::Send { recv: Some(r), method, .. } if method.as_str() != "id" => matches!(
                &*r.node,
                ExprNode::Const { path }
                    if path.first().is_some_and(|s| s.as_str().chars().next().is_some_and(|c| c.is_ascii_uppercase()))
            ),
            _ => false,
        }
}

/// The helper a route-helper call dispatches on: `RouteHelpers` emits
/// only `_path` helpers, so a `_url` names its `_path` twin.
fn path_twin(method: &str) -> String {
    method.strip_suffix("_url").map_or_else(|| method.to_string(), |stem| format!("{stem}_path"))
}

/// Whether argument `i` fills an id segment of its helper's `shape`
/// (`routes::helper_id_segments`): a helper or position the table does
/// not know is id-shaped.
fn fills_id_segment(shape: Option<&Vec<bool>>, i: usize) -> bool {
    shape.map_or(true, |s| s.get(i).copied().unwrap_or(true))
}

/// Index of an erased `**splat` in a route-helper call's argument list,
/// or None when the call has none.
///
/// A route helper takes SEGMENTS positionally and everything else as
/// keywords, so one positional beyond the route's segment count, when it
/// is not a keyword hash, could only have been written `**h`: the ingest
/// desugar rewrites a double splat into a merge chain, which loses the
/// `kwargs` flag and renders as a positional (the same erasure
/// `lower::kwsplat` recovers for app methods, and by the same argument).
///
/// A literal is excluded: an app that really does pass one extra
/// positional is passing a broken call, and turning a String into a
/// query string would bury that rather than let it surface.
///
/// Returns None when the helper is not in the table — a miss means the
/// call is not a route helper this app declares, and the shape test is
/// the only signal there is.
///
/// THE OTHER SPELLING OF THE SAME THING: `x_path(…, params: h)`.
/// `params:` is one of `url_for`'s reserved options, and the one that
/// IS the query — Rails merges its value into the generated query
/// string (`route_set.rb`, `options[:params]`), which is what `**h`
/// renders too. So a trailing keyword hash whose only key is `params`
/// is the splat, at whatever arity: campfire's
/// `user_push_subscriptions_url(params: {…})` fills its one segment
/// from the route's default and has no positional at all, so the count
/// test above cannot see it. `route_helper_query_splat_value` is the
/// expression to render.
pub fn route_helper_query_splat_index(
    method: &str,
    args: &[Expr],
    id_segments: &crate::det::HashMap<String, Vec<bool>>,
) -> Option<usize> {
    let dispatch = path_twin(method);
    if !dispatch.ends_with("_path") {
        return None;
    }
    let shape = id_segments.get(dispatch.as_str())?;
    let last = args.last()?;
    if params_option_value(last).is_some() {
        return Some(args.len() - 1);
    }
    if args.len() != shape.len() + 1 {
        return None;
    }
    match &*last.node {
        ExprNode::Hash { kwargs: true, .. } | ExprNode::Lit { .. } => None,
        _ => Some(args.len() - 1),
    }
}

/// The Hash a splat position renders: the argument itself, or the
/// value under `params:` when that is how it was written.
pub fn route_helper_query_splat_value(arg: &Expr) -> &Expr {
    params_option_value(arg).unwrap_or(arg)
}

/// `value` as `query_suffix`'s argument. A written `params: h` is marked: a `host` or `format` in it is a query parameter
/// of that name, where one among the helper's own options is not.
pub fn query_suffix_argument(arg: &Expr, mut value: Expr) -> Expr {
    if params_option_value(arg).is_some_and(|h| !h.cold().url_options) {
        crate::expr::ExprCold::update(&mut value.cold, |c| c.query_data = true);
    }
    value
}

/// `params: h` as the only entry of a keyword hash (beside an `anchor:`) → `h`.
fn params_option_value(arg: &Expr) -> Option<&Expr> {
    let ExprNode::Hash { entries, kwargs: true } = &*arg.node else { return None };
    if entries.iter().any(|(k, _)| !matches!(option_key_name(k), Some("params" | "anchor"))) {
        return None;
    }
    // Not any anchor: the rewrite reads it twice (its `nil?` and its text), so only one a second read cannot change.
    if entries.iter().any(|(k, v)| {
        option_key_name(k) == Some("anchor") && !rereadable(v)
    }) {
        return None;
    }
    entries.iter().find(|(k, _)| option_key_name(k) == Some("params")).map(|(_, v)| v)
}

/// `render(format: :turbo_stream)`: a bare `render` its `respond_to` arm marked (`mark_render_format`).
fn only_format_marker(args: &[Expr]) -> bool {
    matches!(args, [arg] if matches!(&*arg.node, ExprNode::Hash { entries, kwargs: true }
        if matches!(entries.as_slice(), [(k, _)] if option_key_name(k) == Some("format"))))
}

fn rereadable(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Lit { .. } | ExprNode::Var { .. } | ExprNode::Ivar { .. } | ExprNode::Const { .. } => true,
        ExprNode::Send { recv: Some(r), method, args, block: None, .. } if method.as_str() == "[]" => {
            matches!(args.as_slice(), [k] if matches!(&*k.node, ExprNode::Lit { .. })) && rereadable(r)
        }
        _ => false,
    }
}

fn option_key_name(k: &Expr) -> Option<&str> {
    match &*k.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str()),
        _ => None,
    }
}

/// The `anchor:` beside a `params:` splat (`route_helper_query_splat_index`), which renders after the query.
pub fn route_helper_query_splat_anchor(arg: &Expr) -> Option<&Expr> {
    params_option_value(arg)?;
    let ExprNode::Hash { entries, .. } = &*arg.node else { return None };
    entries
        .iter()
        .find(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "anchor"))
        .map(|(_, v)| v)
}

/// `path + query_suffix(params)`, then `#anchor` when the call passed one: `path_for` adds the params before the
/// fragment.
pub fn query_suffix_after(path: Expr, params: Expr, anchor: Option<Expr>, span: crate::span::Span) -> Expr {
    let plus = |l: Expr, r: Expr| {
        Expr::new(span, ExprNode::Send { recv: Some(l), method: Symbol::from("+"), args: vec![r], block: None, parenthesized: false })
    };
    let suffix = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(const_path(&["RouteHelpers"], span)),
            method: Symbol::from("query_suffix"),
            args: vec![params],
            block: None,
            parenthesized: true,
        },
    );
    let joined = plus(path, suffix);
    let Some(anchor) = anchor else { return joined };
    let send = |recv: Expr, method: &str, args: Vec<Expr>| {
        Expr::new(span, ExprNode::Send { recv: Some(recv), method: Symbol::from(method), args, block: None, parenthesized: true })
    };
    let escaped = send(const_path(&["ActionView", "ViewHelpers"], span), "escape_fragment", vec![send(anchor.clone(), "to_s", vec![])]);
    let fragment = Expr::new(
        span,
        ExprNode::StringInterp {
            parts: vec![crate::expr::InterpPart::Text { value: "#".to_string() }, crate::expr::InterpPart::Expr { expr: escaped }],
        },
    );
    let arm = Expr::new(
        span,
        ExprNode::If {
            cond: send(anchor, "nil?", vec![]),
            then_branch: Expr::new(span, ExprNode::Lit { value: Literal::Str { value: String::new() } }),
            else_branch: fragment,
        },
    );
    plus(joined, arm)
}

/// A RECORD reaching a route helper projects to its id.
///
/// `rewrite_route_helpers` above already does this, shape-directed, at
/// the moment it adds the `RouteHelpers.` receiver. But shape is not
/// enough in a test body: at that moment `room_path(rooms(:watercooler))`
/// still holds a bare fixture call (no receiver at all), and
/// `room_path(users(:david).rooms.original)` holds a chain whose head is
/// not a Const either. Both are records, and both reached the helper
/// whole — campfire's rooms tests asserted a redirect to
/// `/rooms/#<Room:0x000000012339eda0>`.
///
/// So this pass asks the TYPE instead, which means it must run after the
/// body-typer. A route helper's segment parameter is an id; an argument
/// that types to a class is a record standing where its id belongs.
/// Idempotent — a projected argument types `Integer`, not a class.
///
/// `direct_helpers` (`routes::direct_helper_names`) are the app's
/// `direct` helpers: a block that receives its options hash as written
/// (`options[:preview]`, where `"false"` would be truthy), so a scalar
/// under one of their keys is left as it is.
///
/// A record whose model is in `own_to_param` sends `to_param` only at a
/// segment `id_segments` (`routes::ruby_family_helper_id_segments`)
/// marks not id-shaped: the controller's `rewrite_route_helpers` reads the same
/// table, so a test's `assert_redirected_to` builds the URL its
/// controller redirects to.
pub fn project_route_helper_ids(
    expr: &Expr,
    direct_helpers: &crate::det::HashSet<String>,
    own_to_param: &crate::det::HashSet<String>,
    id_segments: &crate::det::HashMap<String, Vec<bool>>,
) -> Expr {
    map_expr(expr, &|e: &Expr| project_route_helper_ids_node(e, direct_helpers, own_to_param, id_segments))
}

/// In-place twin. Returns whether any argument was projected so the
/// test lowerer can skip a follow-up typing pass.
pub fn project_route_helper_ids_in_place(
    expr: &mut Expr,
    direct_helpers: &crate::det::HashSet<String>,
    own_to_param: &crate::det::HashSet<String>,
    id_segments: &crate::det::HashMap<String, Vec<bool>>,
) -> bool {
    map_expr_mut(expr, &|e: &Expr| project_route_helper_ids_node(e, direct_helpers, own_to_param, id_segments))
}

fn project_route_helper_ids_node(
    e: &Expr,
    direct_helpers: &crate::det::HashSet<String>,
    own_to_param: &crate::det::HashSet<String>,
    id_segments: &crate::det::HashMap<String, Vec<bool>>,
) -> Option<Expr> {
    let ExprNode::Send { recv: Some(r), method, args, block, parenthesized } = &*e.node else {
        return None;
    };
    if !matches!(&*r.node, ExprNode::Const { path }
        if path.len() == 1 && path[0].as_str() == "RouteHelpers")
    {
        return None;
    }
    if !(method.as_str().ends_with("_path") || method.as_str().ends_with("_url")) {
        return None;
    }
    let direct = direct_helpers.contains(method.as_str());
    if !args.iter().any(arg_carries_a_model) && (direct || !args.iter().any(query_carries_a_scalar)) {
        return None;
    }
    // A helper call nested in an argument (`next: inner_path(flag: true)`)
    // is projected first: the walk doesn't revisit a replacement, so once
    // this call is rebuilt the nested one would keep its own options.
    let shape = id_segments.get(&path_twin(method.as_str()));
    let projected: Vec<Expr> = args
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let id_segment = fills_id_segment(shape, i);
            project_arg(&project_route_helper_ids(a, direct_helpers, own_to_param, id_segments), direct, own_to_param, id_segment)
        })
        .collect();
    Some(Expr::new(
        e.span,
        ExprNode::Send {
            recv: Some(r.clone()),
            method: method.clone(),
            args: projected,
            block: block.clone(),
            parenthesized: *parenthesized,
        },
    ))
}

/// Is `arg` typed as a String, Symbol, number or boolean (or a union of
/// them, nil included)? Rails renders such a value with its own
/// `to_param`; it has no `id`.
fn types_to_a_scalar(arg: &Expr) -> bool {
    use crate::ty::Ty;
    fn scalar(t: &Ty) -> bool {
        match t {
            Ty::Str | Ty::Sym | Ty::Int | Ty::Float | Ty::Bool | Ty::Nil => true,
            Ty::Union { variants } => variants.iter().all(scalar),
            _ => false,
        }
    }
    arg.ty.as_ref().is_some_and(scalar)
}

/// A route-helper argument with every model instance in it projected
/// to its id — the argument itself, or the VALUES of a trailing kwargs
/// hash.
///
/// The hash is Rails' query-string half: `room_messages_url(@room,
/// before: @messages.third)` renders `?before=<param>`, and Rails puts
/// each value through `to_param`, which on a record is its id. The
/// generated helper calls `.to_s`, so a record reaching one rendered
/// `?before=%23%3CMessage%3A0x...%3E` and the router matched no route
/// at all — campfire's `messages_controller_test` pages this way twice.
///
/// Only the VALUES move. A key is a Symbol by construction.
fn project_arg(a: &Expr, direct: bool, own_to_param: &crate::det::HashSet<String>, id_segment: bool) -> Expr {
    let query_text = |k: &Expr, v: &Expr| !direct && query_text_in_slot(k, v);
    if let ExprNode::Hash { entries, kwargs } = &*a.node {
        if entries.iter().any(|(k, v)| records_a_model(v) || query_text(k, v)) {
            // `to_param`, not `id`: a query value is a String on the
            // wire and the helper's option is typed `String?` (the
            // name-based rule in `routes_to_library::param_ty` — only
            // `id`/`*_id` keys are Integer). A bare `.id` reached spinel
            // as an Integer in a String slot — `no implicit conversion
            // of Integer into String` — and so does a written-out
            // Integer (`after: messages(:tenth).id`); the helper calls
            // `to_s` on the option either way, so this is that call,
            // one hop earlier.
            let projected = entries
                .iter()
                .map(|(k, v)| {
                    let v = if records_a_model(v) {
                        to_s_of(param_of(v, own_to_param))
                    } else if query_text(k, v) {
                        to_s_of(v.clone())
                    } else {
                        v.clone()
                    };
                    (k.clone(), v)
                })
                .collect();
            return Expr::new(a.span, ExprNode::Hash { entries: projected, kwargs: *kwargs });
        }
        return a.clone();
    }
    // A `direct` helper's block is given the record itself; its own
    // `route_for` takes the id where a segment wants one.
    if records_a_model(a) && !direct {
        return if id_segment { read_of(a, "id") } else { param_of(a, own_to_param) };
    }
    a.clone()
}

/// How a scalar under a query key reaches a helper that types the key
/// `String?` — every key but `id` / `*_id` (Integer segments) and
/// `format`. Rails writes a query value with `to_param`, which on a
/// scalar is its `to_s` (`featured: true` is `?featured=true`, `ratio:
/// 1.5` is `?ratio=1.5`), and leaves a nil value out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QueryScalar {
    /// An Integer, Float or boolean: its `to_s`.
    Text,
    /// One of those or nil: its `to_s` when it isn't nil, so the helper
    /// still leaves the key out for a nil.
    TextOrNil,
}

pub(crate) fn scalar_in_query_slot(k: &Expr, v: &Expr) -> Option<QueryScalar> {
    let ExprNode::Lit { value: crate::expr::Literal::Sym { value: key } } = &*k.node else {
        return None;
    };
    let key = key.as_str();
    if key == "id" || key.ends_with("_id") || key == "format" {
        return None;
    }
    scalar_value(v)
}

/// What a scalar value needs to reach a `String?` query slot: its
/// `to_s`, or its `to_s` with nil kept. `None` for anything else.
pub(crate) fn scalar_value(v: &Expr) -> Option<QueryScalar> {
    use crate::ty::Ty;
    let scalar = |t: &Ty| matches!(t, Ty::Int | Ty::Float | Ty::Bool);
    match v.ty.as_ref()? {
        t if scalar(t) => Some(QueryScalar::Text),
        Ty::Union { variants }
            if variants.contains(&Ty::Nil)
                && variants.iter().any(|t| scalar(t))
                && variants.iter().all(|t| scalar(t) || *t == Ty::Nil) =>
        {
            Some(QueryScalar::TextOrNil)
        }
        _ => None,
    }
}

/// A value under a query key that `project_arg` turns into its `to_s`.
/// A test body has no fresh local to keep a nil in, so only a value
/// that can't be nil counts here.
fn query_text_in_slot(k: &Expr, v: &Expr) -> bool {
    scalar_in_query_slot(k, v) == Some(QueryScalar::Text)
}

/// Is there a scalar in a String-typed query slot anywhere
/// `project_arg` would reach?
fn query_carries_a_scalar(a: &Expr) -> bool {
    match &*a.node {
        ExprNode::Hash { entries, .. } => entries.iter().any(|(k, v)| query_text_in_slot(k, v)),
        _ => false,
    }
}

/// Is there a model instance anywhere `project_arg` would reach?
fn arg_carries_a_model(a: &Expr) -> bool {
    match &*a.node {
        ExprNode::Hash { entries, .. } => entries.iter().any(|(_, v)| records_a_model(v)),
        _ => records_a_model(a),
    }
}

pub(crate) fn to_s_of(a: Expr) -> Expr {
    Expr::new(
        a.span,
        ExprNode::Send {
            recv: Some(a),
            method: Symbol::from("to_s"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    )
}

/// A record's route segment, as Rails renders it: its model's own `to_param`, else its id.
fn param_of(a: &Expr, own_to_param: &crate::det::HashSet<String>) -> Expr {
    let own = |t: &crate::ty::Ty| matches!(t, crate::ty::Ty::Class { id, .. } if own_to_param.contains(id.0.as_str()));
    let slug = a.ty.as_ref().is_some_and(|t| match t {
        crate::ty::Ty::Union { variants } => variants.iter().any(own),
        t => own(t),
    });
    read_of(a, if slug { "to_param" } else { "id" })
}

/// `a.<method>`, a no-argument read at `a`'s span.
pub(crate) fn read_of(a: &Expr, method: &str) -> Expr {
    Expr::new(
        a.span,
        ExprNode::Send {
            recv: Some(a.clone()),
            method: Symbol::from(method),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    )
}

/// Does this argument carry a model instance? Only a positively
/// class-typed expression counts — an unknown type stays untouched
/// rather than guessing, which is the half `rewrite_route_helpers`'
/// shape heuristic already covers for the ivar and `Model.find(…)`
/// forms it can see.
fn records_a_model(arg: &Expr) -> bool {
    // A bare constant (`TagCards::PAGE_SIZE`, `Board::VISIBILITIES`, a class
    // name) is never a record instance, even if its inferred type carries a
    // class placeholder.
    if matches!(&*arg.node, ExprNode::Const { .. }) {
        return false;
    }
    fn is_record(t: &crate::ty::Ty) -> bool {
        match t {
            crate::ty::Ty::Class { .. } => true,
            // `user.rooms.last` types `Room | Nil` — the catalog's
            // SelfOrNil. Still a record standing where an id belongs;
            // Rails would fail on the nil too.
            crate::ty::Ty::Union { variants } => {
                variants.iter().any(|v| matches!(v, crate::ty::Ty::Class { .. }))
                    && variants
                        .iter()
                        .all(|v| matches!(v, crate::ty::Ty::Class { .. } | crate::ty::Ty::Nil))
            }
            _ => false,
        }
    }
    arg.ty.as_ref().is_some_and(is_record)
}

pub(crate) fn const_path(segments: &[&str], span: Span) -> Expr {
    Expr::new(
        span,
        ExprNode::Const {
            path: segments.iter().map(|s| Symbol::from(*s)).collect(),
        },
    )
}

/// The type a json RENDER goes out under: Rails stamps the charset on
/// `render json:` and on a json template, but not on a bodyless `head`
/// (`head :ok, content_type: :json` is bare `application/json`, which
/// is why `mime_for_format` keeps that spelling).
pub(crate) const JSON_RESPONSE_TYPE: &str = "application/json; charset=utf-8";

/// The String a `render turbo_stream: <value>` answers: one
/// `Broadcasts.turbo_stream_fragment` per builder call, joined without a
/// separator (turbo-rails hands the renderer an Array and Rails
/// concatenates it). `Err` carries why this value is not one the
/// lowering can write down EXACTLY; the caller reports it as an error.
///
/// Supported: `turbo_stream.<append|prepend|replace|update|before|after>
/// (target, partial: "p"[, locals: {…}][, method: :morph | :replace])` and
/// `turbo_stream.remove(target)`, with a String/Symbol target or a
/// `dom_id(…)` / `helpers.dom_id(…)` call, singly or as an Array literal.
/// Everything else needs turbo-rails behavior the runtime does not carry:
/// the `*_all` actions (`targets=`), arbitrary custom attributes, block and
/// positional-content forms, `refresh`/custom actions, and values built by
/// app code (`responder.render(view_context)`).
fn turbo_stream_render_body(
    value: &Expr,
    module_name: Option<&str>,
    ancestor_modules: &[String],
    partials: &super::PartialMap,
    request: Option<(Option<&str>, &str, bool)>,
) -> Result<Expr, &'static str> {
    let span = value.span;
    if let ExprNode::Array { elements, .. } = &*value.node {
        let parts = elements
            .iter()
            .map(|el| turbo_stream_render_body(el, module_name, ancestor_modules, partials, request))
            .collect::<Result<Vec<_>, _>>()?;
        return Ok(Expr::new(
            span,
            ExprNode::Send {
                recv: Some(Expr::new(
                    span,
                    ExprNode::Array { elements: parts, style: crate::expr::ArrayStyle::Brackets },
                )),
                method: Symbol::from("join"),
                args: vec![],
                block: None,
                parenthesized: true,
            },
        ));
    }
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*value.node else {
        return Err("the value is not a `turbo_stream.<action>(…)` builder call; markup built by \
                    app code (a responder, a helper) is not lowered");
    };
    let is_builder = match &*recv.node {
        ExprNode::Send { recv: None, method, args, block: None, .. } => {
            method.as_str() == "turbo_stream" && args.is_empty()
        }
        ExprNode::Var { name, .. } => name.as_str() == "turbo_stream",
        _ => false,
    };
    if !is_builder {
        return Err("the value is not a `turbo_stream.<action>(…)` builder call; markup built by \
                    app code (a responder, a helper) is not lowered");
    }
    let action = method.as_str();
    if !matches!(action, "append" | "prepend" | "replace" | "update" | "before" | "after" | "remove") {
        return Err("only append, prepend, replace, update, before, after and remove are \
                    lowered (`*_all` targets a selector, and the rest are custom actions)");
    }
    let Some(target) = args.first() else {
        return Err("the builder call names no target");
    };
    let target = match &*target.node {
        ExprNode::Lit { value: Literal::Str { .. } } => target.clone(),
        // The element's `target` attribute is escaped by turbo-rails' tag
        // helper; the runtime composer writes it as given.
        ExprNode::StringInterp { .. } => html_escape_call(target),
        ExprNode::Lit { value: Literal::Sym { value } } => {
            Expr::new(span, ExprNode::Lit { value: Literal::Str { value: value.as_str().to_string() } })
        }
        ExprNode::Send { recv: r, method, args: dom_args, block: None, .. }
            if method.as_str() == "dom_id"
                && (1..=2).contains(&dom_args.len())
                && r.as_ref().is_none_or(|r| {
                    matches!(&*r.node, ExprNode::Send { recv: None, method, args, .. }
                        if method.as_str() == "helpers" && args.is_empty())
                }) =>
        {
            crate::lower::view_to_library::view_helpers_call("dom_id", dom_args.clone())
        }
        _ => {
            return Err("the target is not a String (literal or interpolated), a Symbol, or a `dom_id(…)` call");
        }
    };
    let mut turbo_method: Option<&str> = None;
    let html = if action == "remove" {
        if args.len() != 1 {
            return Err("`remove` takes only a target");
        }
        Expr::new(span, ExprNode::Lit { value: Literal::Str { value: String::new() } })
    } else {
        let [_, options] = args.as_slice() else {
            return Err("the builder call takes a target and `partial:`/`locals:` options only");
        };
        let ExprNode::Hash { entries, .. } = &*options.node else {
            return Err("positional content and the block form are not lowered; use \
                        `partial:` (+ `locals:`)");
        };
        let mut partial_name: Option<String> = None;
        let mut locals: Vec<(Symbol, Expr)> = Vec::new();
        for (k, v) in entries {
            let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else {
                return Err("an option key is not a Symbol literal");
            };
            match key.as_str() {
                "partial" => match &*v.node {
                    ExprNode::Lit { value: Literal::Str { value } } => partial_name = Some(value.clone()),
                    _ => return Err("`partial:` is not a String literal"),
                },
                "locals" => {
                    let ExprNode::Hash { entries: le, .. } = &*v.node else {
                        return Err("`locals:` is not a Hash literal");
                    };
                    for (lk, lv) in le {
                        let ExprNode::Lit { value: Literal::Sym { value } } = &*lk.node else {
                            return Err("a `locals:` key is not a Symbol literal");
                        };
                        locals.push((value.clone(), lv.clone()));
                    }
                }
                "method" if matches!(action, "replace" | "update") => {
                    let val = match &*v.node {
                        ExprNode::Lit { value: Literal::Sym { value } } => value.as_str(),
                        ExprNode::Lit { value: Literal::Str { value } } => value.as_str(),
                        _ => return Err("`method:` must be a literal `:morph` or `:replace`"),
                    };
                    if matches!(val, "morph" | "replace") {
                        turbo_method = Some(val);
                    } else {
                        return Err("`method:` must be `:morph` or `:replace`");
                    }
                }
                _ => {
                    return Err("only `partial:`, `locals:`, and `method:` (`:morph` / `:replace` on replace/update) are lowered");
                }
            }
        }
        let Some(partial_name) = partial_name else {
            return Err("the builder call names no `partial:`");
        };
        // Rails looks a bare name up in the controller's own directory,
        // then each ancestor's. A slashed name names its directory.
        let (module, stem) = match partial_name.rsplit_once('/') {
            Some((dir, name)) => (
                crate::naming::camelize_path(&crate::naming::snake_case(dir)),
                name.trim_start_matches('_').to_string(),
            ),
            None => {
                let stem = partial_name.trim_start_matches('_').to_string();
                match bare_partial_module(&stem, module_name, ancestor_modules, partials) {
                    Some(m) => (m.to_string(), stem),
                    None => return Err("the partial is not a template this app defines (or is not \
                                        reachable from this controller)"),
                }
            }
        };
        let Some(contract) = partials.get(&(module.clone(), stem.clone())) else {
            return Err("the partial is not a template this app defines");
        };
        // A local the partial does not declare would be silently dropped
        // (the partial's lowered function has no parameter for it).
        if locals.iter().any(|(name, _)| {
            let n = name.as_str();
            n != contract.record
                && !contract.closure.iter().any(|c| c == n)
                && !contract.extras.iter().any(|c| c == n)
        }) {
            return Err("`locals:` names a local the partial does not declare");
        }
        let qualified = format!("{}/{}", crate::naming::underscore(&module), stem);
        match partial_view_call(&qualified, &locals, Some(&module), partials, request, span) {
            Some(call) => call,
            None => return Err("the partial is not a template this app defines (or is not \
                                reachable from this controller)"),
        }
    };
    let (fn_name, mut call_args) = if let Some(m) = turbo_method {
        (
            "turbo_stream_fragment_with",
            vec![
                Expr::new(span, ExprNode::Lit { value: Literal::Str { value: action.to_string() } }),
                target,
                html,
                Expr::new(span, ExprNode::Lit { value: Literal::Str { value: format!(" method=\"{m}\"") } }),
            ],
        )
    } else {
        (
            "turbo_stream_fragment",
            vec![
                Expr::new(span, ExprNode::Lit { value: Literal::Str { value: action.to_string() } }),
                target,
                html,
            ],
        )
    };
    let _ = &mut call_args;
    Ok(Expr::new(
        span,
        ExprNode::Send {
            recv: Some(const_path(&["Broadcasts"], span)),
            method: Symbol::from(fn_name),
            args: call_args,
            block: None,
            parenthesized: true,
        },
    ))
}

/// A model class as a constant, one path segment per `::`-separated
/// name (`class_name: "Push::Subscription"`).
fn model_const(model_class: &str, span: Span) -> Expr {
    const_path(&model_class.split("::").collect::<Vec<_>>(), span)
}

/// Like `const_path`, but stamps `Ty::Class` so the emit-time
/// ruby-family availability gate sees lowers-added raises
/// (`MissingTemplate` from a missing `render`).
pub(crate) fn typed_exception_const(segments: &[&str], span: Span) -> Expr {
    let name = segments.join("::");
    let mut expr = const_path(segments, span);
    expr.ty = Some(crate::ty::Ty::Class {
        id: crate::ident::ClassId(Symbol::from(name)),
        args: vec![].into(),
    });
    expr
}

/// True when `e` is a bare `params` send: no receiver, no args, no
/// block. This is the recv shape `params.expect(...)` parses to.
fn is_bare_params(e: &Expr) -> bool {
    matches!(
        &*e.node,
        ExprNode::Send { recv: None, method, args, block: None, .. }
            if method.as_str() == "params" && args.is_empty()
    )
}

/// True when `e` is a `params[k1][k2]...` chain of depth >= 1 (so indexing it
/// again produces depth >= 2) whose keys are simple literals/vars/ivars/consts.
fn is_params_index_chain(e: &Expr) -> bool {
    let mut cur = e;
    let mut depth = 0usize;
    while let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*cur.node {
        if method.as_str() != "[]" || args.len() != 1 {
            return false;
        }
        if !matches!(&*args[0].node, ExprNode::Lit { .. } | ExprNode::Var { .. } | ExprNode::Ivar { .. } | ExprNode::Const { .. }) {
            return false;
        }
        depth += 1;
        cur = r;
    }
    depth >= 1 && is_bare_params(cur)
}

/// Rewrite `params[:a][:b]...` → `@params["a"]["b"]...`, stringifying every
/// Symbol key along the chain when at least one key at any depth is a Symbol.
fn rewrite_params_index_chain(e: &Expr, preserve_scalar_expect: bool) -> Option<Expr> {
    let mut steps: Vec<(crate::span::Span, Expr, bool)> = Vec::new();
    let mut cur = e;
    let mut any_sym = false;
    while let ExprNode::Send { recv: Some(r), method, args, block: None, parenthesized } = &*cur.node {
        if method.as_str() != "[]" || args.len() != 1 {
            return None;
        }
        let arg = if let Some(sym) = sym_arg(&args[0]) {
            any_sym = true;
            Expr::new(args[0].span, ExprNode::Lit { value: Literal::Str { value: sym } })
        } else {
            rewrite_params(&args[0], preserve_scalar_expect)
        };
        steps.push((cur.span, arg, *parenthesized));
        cur = r;
    }
    if steps.len() < 2 || !any_sym || !is_bare_params(cur) {
        return None;
    }
    let mut acc = Expr::new(cur.span, ExprNode::Ivar { name: Symbol::from("params") });
    for (span, arg, parenthesized) in steps.into_iter().rev() {
        acc = Expr::new(
            span,
            ExprNode::Send {
                recv: Some(acc),
                method: Symbol::from("[]"),
                args: vec![arg],
                block: None,
                parenthesized,
            },
        );
    }
    Some(acc)
}

/// Lower `params.expect(...)` based on its argument shape:
/// - `params.expect(:id)` → `@params[:id].to_i`
/// - `params.expect(post: [:title, :body])` → `@params.require(:post).permit(:title, :body)`
/// - `params.expect(posts: [[:title]])` → `Params.expect_array(...)`
///
/// Anything else (no args, multi-arg, unrecognized arg shape) is left
/// as `@params.expect(args...)` so we don't silently drop an idiom we
/// don't yet understand. The lowerer's job is rewrite, not erasure.
fn rewrite_expect(
    args: &[Expr],
    block: Option<&Expr>,
    parenthesized: bool,
    span: Span,
    preserve_scalar_expect: bool,
) -> Expr {
    if args.len() == 1 {
        let arg = &args[0];
        // On CRuby/JRuby (where `Hash#expect` is in the overlay), single-symbol scalar
        // `params.expect(:sym)` (including `:id` / `:*_id`) stays `@params.expect(:sym)`
        // so non-integer IDs (ISO dates, domains, slugs) keep their String values and
        // absent keys raise ActionController::ParameterMissing. Spinel and strict targets
        // keep the legacy `.to_i` lowering for single-symbol expect.
        if let ExprNode::Lit { value: Literal::Sym { value } } = &*arg.node
            && !preserve_scalar_expect
        {
            return params_index_to_i(value, span);
        }
        // Single-keyword-hash form → @params.require(:k).permit(:f1, :f2, ...)
        if let ExprNode::Hash { entries, .. } = &*arg.node {
            if let Some(array) = params_expect_array(entries, span) {
                return array;
            }
            if let Some(pair) = single_resource_hash(entries) {
                return params_require_permit(pair.0, pair.1, span);
            }
        }
    }
    // Fallback: keep .expect with @params recv. Rewrite the args
    // recursively so any nested `params` references inside them get
    // lowered too.
    let recv = ivar("params", span);
    Expr::new(
        span,
        ExprNode::Send {
            recv: Some(recv),
            method: Symbol::from("expect"),
            args: args.iter().map(|a| rewrite_params(a, preserve_scalar_expect)).collect(),
            block: block.map(|b| rewrite_params(b, preserve_scalar_expect)),
            parenthesized,
        },
    )
}

/// `@params.fetch("sym", "0").to_i` — used for the single-symbol
/// expect shape. `fetch` with a default returns non-nil so the
/// `.to_i` chain compiles under strict targets (Crystal). Default
/// `"0"` parses to integer 0 — matches the spinel-blog convention
/// for missing-id-as-unsaved-sentinel. String key matches the
/// request-body parser's String-keyed Hash; a Symbol key would miss.
fn params_index_to_i(sym: &Symbol, span: Span) -> Expr {
    // `@params.fetch("<sym>", "0").to_s.to_i` — the leading `.to_s`
    // bridges the recursive `Roundhouse::ParamValue` union (String |
    // Hash | Array) into a single String, so the subsequent `.to_i`
    // type-checks on strict targets. For the only access pattern
    // this rewrite covers (`params.expect(:id)` scalar lookup), the
    // value is always a String leaf at runtime — the `.to_s` is a
    // no-op on String (Ruby/Crystal) / `String(x)` coercion (TS),
    // matching Rails' string-default param semantics.
    let fetched = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(ivar("params", span)),
            method: Symbol::from("fetch"),
            args: vec![
                Expr::new(
                    span,
                    ExprNode::Lit {
                        value: Literal::Str { value: sym.as_str().to_string() },
                    },
                ),
                Expr::new(
                    span,
                    ExprNode::Lit { value: Literal::Str { value: "0".to_string() } },
                ),
            ],
            block: None,
            parenthesized: true,
        },
    );
    let to_s = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(fetched),
            method: Symbol::from("to_s"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    Expr::new(
        span,
        ExprNode::Send {
            recv: Some(to_s),
            method: Symbol::from("to_i"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    )
}

fn params_expect_array(entries: &[(Expr, Expr)], span: Span) -> Option<Expr> {
    use crate::lower::typing::with_ty;
    use crate::ty::Ty;
    let [(key, value)] = entries else { return None };
    let name = |expr: &Expr| match &*expr.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
        _ => None,
    };
    let key = name(key)?;
    let ExprNode::Array { elements, .. } = &*value.node else { return None };
    let [inner] = elements.as_slice() else { return None };
    let ExprNode::Array { elements, .. } = &*inner.node else { return None };
    let mut fields = Vec::new();
    let mut scalar_arrays = Vec::new();
    for field in elements {
        if let Some(field) = name(field) {
            fields.push(field);
        } else if let ExprNode::Hash { entries, .. } = &*field.node {
            for (key, filter) in entries {
                let ExprNode::Array { elements, .. } = &*filter.node else { return None };
                if !elements.is_empty() { return None; }
                scalar_arrays.push(name(key)?);
            }
        } else {
            return None;
        }
    }
    let string = |value: String| with_ty(
        Expr::new(span, ExprNode::Lit { value: Literal::Str { value } }), Ty::Str,
    );
    let strings = |values: Vec<String>| with_ty(
        Expr::new(span, ExprNode::Array { elements: values.into_iter().map(string).collect(), style: ArrayStyle::Brackets }),
        Ty::Array { elem: Ty::Str.into() },
    );
    let hash_ty = Ty::Hash {
        key: Ty::Str.into(),
        value: Ty::Class { id: crate::ident::ClassId(Symbol::from("Roundhouse::ParamValue")), args: vec![].into() }.into(),
    };
    Some(with_ty(Expr::new(span, ExprNode::Send {
        recv: Some(const_path(&["Params"], span)),
        method: Symbol::from("expect_array"),
        args: vec![with_ty(ivar("params", span), hash_ty.clone()), string(key), strings(fields), strings(scalar_arrays)],
        block: None,
        parenthesized: true,
    }), Ty::Array { elem: hash_ty.into() }))
}

/// `@params.require(:resource).permit(:f1, :f2, ...)` — the strong-
/// params chain spinel's runtime implements. Returns None at the call
/// site if the entries don't match the single-resource shape.
fn single_resource_hash(entries: &[(Expr, Expr)]) -> Option<(Symbol, Vec<Symbol>)> {
    if entries.len() != 1 {
        return None;
    }
    let (k, v) = &entries[0];
    let resource = match &*k.node {
        ExprNode::Lit { value: Literal::Sym { value } } => value.clone(),
        _ => return None,
    };
    let fields = match &*v.node {
        ExprNode::Array { elements, .. } if !elements.is_empty() => {
            let mut out = Vec::with_capacity(elements.len());
            for el in elements {
                match &*el.node {
                    ExprNode::Lit { value: Literal::Sym { value } } => out.push(value.clone()),
                    _ => return None,
                }
            }
            out
        }
        _ => return None,
    };
    Some((resource, fields))
}

fn params_require_permit(resource: Symbol, fields: Vec<Symbol>, span: Span) -> Expr {
    let require_sym = Expr::new(
        span,
        ExprNode::Lit { value: Literal::Sym { value: resource } },
    );
    let require_call = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(ivar("params", span)),
            method: Symbol::from("require"),
            args: vec![require_sym],
            block: None,
            parenthesized: true,
        },
    );
    // Emit `permit([:f1, :f2, ...])` — single Array arg, not splat.
    // Monomorphic parameter slot for spinel + type-strict targets;
    // every per-target Parameters runtime takes Array[Symbol] here.
    let permit_array_elems: Vec<Expr> = fields
        .into_iter()
        .map(|f| Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: f } }))
        .collect();
    let permit_array = Expr::new(
        span,
        ExprNode::Array {
            elements: permit_array_elems,
            style: ArrayStyle::Brackets,
        },
    );
    let mut permit = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(require_call),
            method: Symbol::from("permit"),
            args: vec![permit_array],
            block: None,
            parenthesized: true,
        },
    );
    // Remember the source form: `expect` and `require.permit` refuse a
    // malformed request differently (see `FROM_PARAMS_EXPECT`).
    permit.decisions |= crate::expr::FROM_PARAMS_EXPECT;
    permit
}

fn nil_expr(span: Span) -> Expr {
    Expr::new(span, ExprNode::Lit { value: Literal::Nil })
}

/// The path parameters an action hands its views: the request's, with
/// `default_url_options`' segments laid over them when the controller
/// has the `route_param_recall::OVERLAY` method.
fn view_path_parameters(overlaid: bool, span: Span) -> Expr {
    if !overlaid {
        return ivar("path_parameters", span);
    }
    let method = Symbol::from(crate::lower::route_param_recall::OVERLAY);
    Expr::new(span, ExprNode::Send { recv: None, method, args: vec![], block: None, parenthesized: false })
}

fn ivar(name: &str, span: Span) -> Expr {
    Expr::new(span, ExprNode::Ivar { name: Symbol::from(name) })
}

/// `@flash[:<key>]` — used by render-rewrite to pass the controller's
/// flash slots through to view extra_params.
fn flash_lookup(span: Span, key: &str) -> Expr {
    Expr::new(
        span,
        ExprNode::Send {
            recv: Some(ivar("flash", span)),
            method: Symbol::from("[]"),
            args: vec![Expr::new(
                span,
                ExprNode::Lit {
                    value: Literal::Sym { value: Symbol::from(key) },
                },
            )],
            block: None,
            parenthesized: false,
        },
    )
}
