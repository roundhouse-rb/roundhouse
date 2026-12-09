//! Synthesize the `process_action(action_name)` dispatcher: conditionally
//! invoke before-action filters and case-dispatch to per-action methods.

use crate::dialect::{AccessorKind, Action, Filter, FilterKind, MethodDef, MethodReceiver, Param};
use crate::effect::EffectSet;
use crate::expr::{Arm, ArrayStyle, Expr, ExprNode, Literal, Pattern, RescueClause};
use crate::ident::{Symbol, VarId};
use crate::span::Span;
use crate::ty::Ty;

use super::rewrites;
use super::util::method_name_for_action;

/// A statement in the synthesized before_action preamble — the filter
/// chain that runs ahead of the case dispatch. `Call` invokes a filter
/// method defined on this controller or an ancestor (`authenticate_user`
/// on ApplicationController firing for every subclass action); `Block`
/// inlines a block-form filter's body (`before_action { @page = page }`).
/// `Lead` is not a filter: an always-on head of `process_action`
/// (ParamsWrapper) that Rails runs outside the callback chain.
/// A `Call` of an `Around` filter is a `prepend_around_action` at its
/// place in the chain's head: everything after it runs in its block.
/// `halt_check` appends `return if performed?` after the statement —
/// Rails' halting semantics: a filter that renders or redirects skips
/// the action. It's set only when the filter body can respond, so
/// pure-assignment filters add no dispatch noise (and filter-free
/// controllers emit byte-identical dispatchers).
pub(super) enum PreambleStmt {
    Call { filter: Filter, halt_check: bool },
    Block {
        body: Expr,
        only: Vec<Symbol>,
        except: Vec<Symbol>,
        /// Same guard vocabulary a Symbol-target filter carries on
        /// `Filter` — a lambda-target filter (`before_action -> { … },
        /// if: :x` / `unless: -> { … }`) needs the same `if:`/`unless:`
        /// a named one does; see `cond_from_guards`.
        if_cond: Option<Symbol>,
        unless_cond: Option<Symbol>,
        if_cond_expr: Option<Expr>,
        unless_cond_expr: Option<Expr>,
        halt_check: bool,
    },
    /// Always-on head of `process_action` — not a before_action.
    Lead { body: Expr },
}

/// Build the `process_action(action_name)` dispatcher:
///
/// ```ruby
/// def process_action(action_name)
///   authenticate_user
///   require_logged_in_user if [:hidden, :saved].include?(action_name)
///   return if performed?
///   case action_name
///   when :index then index
///   when :new then new_action
///   ...
///   end
/// end
/// ```
///
/// The preamble is the before_action chain (inherited filters first,
/// then this controller's own, declaration order); same-controller
/// filters whose targets are private methods are instead inlined into
/// the action bodies upstream (`inline_before_filters`) and don't
/// appear here.
/// `publics` is this controller's OWN public actions; `inherited` names
/// the ones it reaches only through its parent. Both get a dispatch
/// arm, only the former gets a method.
/// One `rescue_from` declaration: the exception classes it names and
/// the body that handles them.
pub(super) struct RescueHandler {
    pub classes: Vec<Expr>,
    pub body: Expr,
}

/// The around and after filters that fire for this controller, each
/// already narrowed by any `skip_*` that names it.
#[derive(Default)]
pub(super) struct WrapFilters {
    /// Declaration order, inherited first — the first is OUTERMOST
    /// (ActiveSupport runs arounds in the order they were set).
    pub around: Vec<Filter>,
    /// Declaration order; emitted REVERSED, since ActiveSupport runs
    /// after callbacks in reverse (`callbacks.rb`: "then runs the after
    /// callbacks in reverse order"). Named targets and block-form
    /// (`after_action only: [...] do … end`) alike.
    pub after: Vec<PreambleStmt>,
}

/// The dispatcher's parameter in a controller that reads `action_name`.
const ROUTED_ACTION: &str = "routed_action";

/// Lower only source expressions. The dispatcher also contains synthesized
/// wrapper code and already lowered action tails, which must not be lowered
/// a second time (a positional response body can look like a template name).
pub(super) fn lower_dispatcher_bodies(
    preamble: &mut [PreambleStmt],
    wraps: &mut WrapFilters,
    rescues: &mut [RescueHandler],
    mut lower: impl FnMut(&Expr) -> Expr,
) {
    fn guards(filter: &mut Filter, lower: &mut impl FnMut(&Expr) -> Expr) {
        for expr in [&mut filter.if_cond_expr, &mut filter.unless_cond_expr].into_iter().flatten() {
            *expr = lower(expr);
        }
    }
    for stmt in preamble.iter_mut().chain(&mut wraps.after) {
        match stmt {
            PreambleStmt::Call { filter, .. } => guards(filter, &mut lower),
            PreambleStmt::Block { body, if_cond_expr, unless_cond_expr, .. } => {
                *body = lower(body);
                for expr in [if_cond_expr, unless_cond_expr].into_iter().flatten() {
                    *expr = lower(expr);
                }
            }
            PreambleStmt::Lead { .. } => {}
        }
    }
    for filter in &mut wraps.around {
        guards(filter, &mut lower);
    }
    for handler in rescues {
        handler.body = lower(&handler.body);
    }
}

/// The expressions that the dispatcher runs in its own body: the filter
/// blocks and lambdas, the `if:`/`unless:` lambdas, and the
/// `rescue_from` handlers. Filter methods and actions are not here,
/// because they run as methods of their own.
pub(super) fn dispatcher_bodies<'a>(
    preamble: &'a [PreambleStmt],
    wraps: &'a WrapFilters,
    rescues: &'a [RescueHandler],
) -> Vec<&'a Expr> {
    let filter_guards =
        |f: &'a Filter| [&f.if_cond_expr, &f.unless_cond_expr].into_iter().flatten();
    let mut out: Vec<&Expr> = Vec::new();
    for stmt in preamble.iter().chain(&wraps.after) {
        match stmt {
            PreambleStmt::Call { filter, .. } => out.extend(filter_guards(filter)),
            PreambleStmt::Block { body, if_cond_expr, unless_cond_expr, .. } => {
                out.push(body);
                out.extend([if_cond_expr, unless_cond_expr].into_iter().flatten());
            }
            PreambleStmt::Lead { body } => out.push(body),
        }
    }
    out.extend(wraps.around.iter().flat_map(filter_guards));
    out.extend(rescues.iter().map(|h| &h.body));
    out
}

pub(super) fn synthesize_process_action(
    preamble: &[PreambleStmt],
    publics: &[Action],
    inherited: &[Symbol],
    enclosing_class: Symbol,
    deferred_tails: &crate::det::HashMap<Symbol, Expr>,
    rescues: &[RescueHandler],
    wraps: &WrapFilters,
    reads_action_name: bool,
    missing: &[Symbol],
    csp_header: bool,
) -> MethodDef {
    let mut stmts: Vec<Expr> = Vec::new();

    // Rails' `action_name` is controller state, not a dispatcher local.
    // Only a controller that reads it gets this call. The Rust emitter
    // adds `assign_action_name` only to a controller that calls it, so
    // the other controllers emit as before. That controller also gets
    // a different parameter name. A filter body runs inside
    // this method, so a parameter named `action_name` would hide the
    // String reader from a bare `action_name` in the body.
    let param = if reads_action_name { ROUTED_ACTION } else { "action_name" };
    if reads_action_name {
        // Explicit `self` so Rust emits `self.assign_action_name(...)`
        // against the shim's `&mut self` method (a receiverless Send
        // becomes a bare function call). Also feeds `mutates_self`
        // propagation so `process_action` is not classified static.
        stmts.push(syn(ExprNode::Send {
            recv: Some(syn(ExprNode::SelfRef)),
            method: Symbol::from("assign_action_name"),
            args: vec![var_ref(param)],
            block: None,
            parenthesized: true,
        }));
    }

    // A route naming an action this controller does not define (no
    // method here or on an ancestor, no template) is Rails'
    // `AbstractController::ActionNotFound`, raised by `process` BEFORE
    // the callback chain and outside `rescue_from`;
    // `ActionDispatch::ExceptionWrapper` answers 404. Without this the
    // `case` below falls through and the request answers 200 with an
    // empty body. Only controllers with such a route get the guard;
    // every other dispatcher is unchanged.
    let not_found_guard = (!missing.is_empty()).then(|| {
        let raise = syn(ExprNode::Send {
            recv: None,
            method: Symbol::from("raise"),
            args: vec![
                syn(ExprNode::Const {
                    path: vec![Symbol::from("AbstractController"), Symbol::from("ActionNotFound")],
                }),
                syn(ExprNode::StringInterp {
                    parts: vec![
                        crate::expr::InterpPart::Text { value: "The action '".to_string() },
                        crate::expr::InterpPart::Expr { expr: var_ref(param) },
                        crate::expr::InterpPart::Text {
                            value: format!("' could not be found for {}", enclosing_class.as_str()),
                        },
                    ],
                }),
            ],
            block: None,
            parenthesized: false,
        });
        syn(ExprNode::If {
            cond: include_check(missing, &[], param),
            then_branch: raise,
            else_branch: empty_seq(),
        })
    });

    // Each `prepend_around_action`, with the index in `stmts` where its
    // block begins; folded once the statements after it are built.
    let mut prepended_arounds: Vec<(usize, &Filter)> = Vec::new();
    for p in preamble {
        let (stmt, halt_check) = match p {
            PreambleStmt::Call { filter, .. } if matches!(filter.kind, FilterKind::Around) => {
                prepended_arounds.push((stmts.len(), filter));
                continue;
            }
            PreambleStmt::Call { filter, halt_check } => {
                (filter_dispatch_stmt(filter, param), *halt_check)
            }
            PreambleStmt::Block {
                body,
                only,
                except,
                if_cond,
                unless_cond,
                if_cond_expr,
                unless_cond_expr,
                halt_check,
            } => {
                let stmt = match cond_from_guards(
                    only,
                    except,
                    if_cond,
                    unless_cond,
                    if_cond_expr,
                    unless_cond_expr,
                    param,
                ) {
                    Some(cond) => syn(ExprNode::If {
                        cond,
                        then_branch: body.clone(),
                        else_branch: empty_seq(),
                    }),
                    None => body.clone(),
                };
                (stmt, *halt_check)
            }
            PreambleStmt::Lead { body } => (body.clone(), false),
        };
        stmts.push(stmt);
        if halt_check {
            stmts.push(halt_if_performed());
        }
    }

    if !publics.is_empty() || !inherited.is_empty() {
        // `around_action :m` — `m` runs the action by yielding, so the
        // dispatch becomes the block it is handed. Under the filter's
        // own guards; where they fail, the action runs unwrapped, which
        // is what Rails' skipped callback does. lobsters'
        // `track_story_reads` loads the story and the read ribbon the
        // story page renders, then bumps the ribbon after it.
        let mut dispatch = case_dispatch(publics, inherited, deferred_tails, param);
        for f in wraps.around.iter().rev() {
            let wrapped = around_call(f, dispatch.clone());
            dispatch = match filter_cond(f, param) {
                Some(cond) => syn(ExprNode::If { cond, then_branch: wrapped, else_branch: dispatch }),
                None => wrapped,
            };
        }
        stmts.push(dispatch);
        // `after_action :m` — after the action returns (a halted chain
        // returned above; an action that raised is in the rescue).
        for a in wraps.after.iter().rev() {
            stmts.push(match a {
                PreambleStmt::Call { filter, .. } => filter_dispatch_stmt(filter, param),
                PreambleStmt::Block {
                    body,
                    only,
                    except,
                    if_cond,
                    unless_cond,
                    if_cond_expr,
                    unless_cond_expr,
                    ..
                } => match cond_from_guards(
                    only,
                    except,
                    if_cond,
                    unless_cond,
                    if_cond_expr,
                    unless_cond_expr,
                    param,
                ) {
                    Some(cond) => syn(ExprNode::If {
                        cond,
                        then_branch: body.clone(),
                        else_branch: empty_seq(),
                    }),
                    None => body.clone(),
                },
                // `Lead` is preamble-only; after filters never carry one.
                PreambleStmt::Lead { body } => body.clone(),
            });
        }
    }
    // A `prepend_around_action` runs everything registered after it,
    // the action and its after filters too, by yielding: those
    // statements become its block, innermost first. A halted chain
    // inside it ends the block, not the dispatcher, so the around's
    // code after `yield` still runs, as Rails' halted chain returns to
    // it.
    for (at, f) in prepended_arounds.into_iter().rev() {
        let inner = halts_as_branches(stmts.split_off(at));
        let wrapped = around_call(f, inner.clone());
        stmts.push(match filter_cond(f, param) {
            Some(cond) => syn(ExprNode::If { cond, then_branch: wrapped, else_branch: inner }),
            None => wrapped,
        });
    }
    // Rails writes the CSP header in middleware, after the controller —
    // including an around_action that served a cached page and did not
    // yield. Only a chain that narrowed (or consulted)
    // `content_security_policy` pays for the call; `write_header`
    // no-ops when the request has no policy.
    if (!publics.is_empty() || !inherited.is_empty()) && (csp_header || chain_mentions_csp(preamble, wraps)) {
        stmts.push(csp_header_stmt());
    }

    let mut body = match stmts.len() {
        0 => syn(ExprNode::Seq { exprs: vec![] }),
        1 => stmts.into_iter().next().unwrap(),
        _ => syn(ExprNode::Seq { exprs: stmts }),
    };
    // `rescue_from` wraps the WHOLE dispatcher, filters included —
    // Rails registers the handlers on `process_action`, so a filter that
    // raises is caught exactly as an action that raises is.
    //
    // LAST DECLARED WINS, which is Rails' order: its `rescue_with_handler`
    // walks the registry in reverse. Ruby matches `rescue` clauses in
    // source order, so the clauses are emitted reversed.
    if !rescues.is_empty() {
        let exc = Symbol::from("__rescued");
        let mut clauses: Vec<RescueClause> = rescues
            .iter()
            .rev()
            .map(|h| RescueClause {
                classes: h.classes.clone(),
                binding: Some(exc.clone()),
                body: h.body.clone(),
            })
            .collect();
        clauses.extend(cause_fallback_clause(rescues, &exc));
        body = syn(ExprNode::BeginRescue {
            body,
            rescues: clauses,
            else_branch: None,
            ensure: None,
            implicit: false,
        });
    }

    if let Some(guard) = not_found_guard {
        body = syn(ExprNode::Seq { exprs: vec![guard, body] });
    }

    // Whole-cloth synthesis — attribute the dispatcher scaffolding to
    // the controller's source via its first public action (same file).
    // The per-arm dispatch Sends built in `case_dispatch` carry their
    // own action's span and win over this coarser stamp.
    if let Some(first) = publics.first() {
        body.inherit_span(first.body.span);
    }

    // Action bodies already run `rewrite_request_format` through
    // `lower_action_body`. Everything *spliced into* this dispatcher —
    // filter `if:`/`unless:` lambdas, block-form filter bodies
    // (`before_action -> { … }`), and `rescue_from` handlers — skips
    // that pipeline. One pass over the finished body closes the class
    // of gap (map_expr walks If / Seq / Lambda / BeginRescue). The
    // transform is idempotent on already-rewritten action-arm Sends.
    body = rewrites::rewrite_request_format(&body);
    // `params` the same way, and for the same reason. Rails runs a block
    // or lambda filter, an `if:`/`unless:` lambda and a `rescue_from`
    // block with `instance_exec` on the controller, so `params` there is
    // the Parameters the action reads. Left raw, `params[:id]` was a
    // Symbol-keyed read on the String-keyed `@params` Hash and answered
    // nil: `Widget.find(nil)` became a 404, and `head :forbidden if
    // params[:deny] == "1"` never fired (rubys/roundhouse#998). The
    // action arms are already rewritten and carry `@params`, which the
    // pass leaves alone.
    body = rewrites::rewrite_params(&body);

    let param_sym = Symbol::from(param);
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from("process_action"),
        receiver: MethodReceiver::Instance,
        params: vec![Param::positional(param_sym.clone())],
        body,
        // process_action dispatches to the named action and returns
        // whatever it returns; concretely each action body terminates
        // in render/redirect (returns Nil), so dispatch returns Nil.
        signature: Some(crate::lower::typing::fn_sig(
            vec![(param_sym, Ty::Sym)],
            Ty::Nil,
        )),
        effects: EffectSet::default(),
        enclosing_class: Some(enclosing_class),
        kind: AccessorKind::Method,
        is_async: false,
        // True when the dispatcher writes `action_name` via the shim.
        mutates_self: reads_action_name,
        block_param: None,
    }
}

/// Internal name for Roundhouse's synthesized dispatcher when the controller
/// also defines its own `def process_action(...)` override.
pub(super) const INTERNAL_PROCESS_ACTION: &str = "_roundhouse_process_action";

/// Wire a user-defined `def process_action(...)` hook around Roundhouse's
/// synthesized dispatcher on the same controller.
///
/// Without this, both methods land on the class as `process_action` — which
/// fails strict targets (`--rbs declares Foo#process_action twice`) and lets
/// the user method overwrite the synthesized dispatcher on Ruby targets.
/// Renaming the synthesized dispatcher to `_roundhouse_process_action` and
/// rewriting `super` in the user's hook to `self._roundhouse_process_action(action)`
/// preserves Rails' `process_action` wrapping semantics (code before/after
/// `super`, `request.set_header`, `begin`/`ensure`, etc.) while keeping a
/// single `(Symbol) -> nil` `process_action` entry point for all targets.
pub(super) fn wrap_user_process_action(
    dispatcher: &mut MethodDef,
    mut user: MethodDef,
) -> MethodDef {
    dispatcher.name = Symbol::from(INTERNAL_PROCESS_ACTION);
    let dispatcher_param = dispatcher
        .params
        .first()
        .map(|p| p.name.clone())
        .unwrap_or_else(|| Symbol::from("action_name"));
    let used_locals = collect_method_local_names(&user);

    // Normalize the user's formals to the single routed action symbol param
    // that every dispatcher caller passes (`controller.process_action(sym)`).
    // When we synthesize the parameter name (forwarding `...`, leading `*rest`,
    // keyword-only, or zero-arg hooks), pick a fresh name that cannot collide
    // with any binding in the hook (`def process_action(*action_name)`).
    let (param_name, rest_binding, tail_start): (Symbol, Option<(Symbol, bool)>, usize) =
        if user.params.first().is_some_and(|p| p.forwarding) {
            (pick_fresh_param(&dispatcher_param, &used_locals), None, 1)
        } else if user.params.first().is_some_and(|p| p.rest && !p.keyword) {
            let rest = user.params[0].name.clone();
            let rest_binding = (!rest.as_str().is_empty()).then_some((rest, true));
            (pick_fresh_param(&dispatcher_param, &used_locals), rest_binding, 1)
        } else if user.params.first().is_some_and(|p| !p.keyword && !p.rest && !p.forwarding) {
            let first = if user.params[0].name.as_str().is_empty() {
                pick_fresh_param(&dispatcher_param, &used_locals)
            } else {
                user.params[0].name.clone()
            };
            let rest = user.params[1..]
                .iter()
                .find(|p| p.rest && !p.keyword && !p.name.as_str().is_empty())
                .map(|p| (p.name.clone(), false));
            (first, rest, 1)
        } else {
            (pick_fresh_param(&dispatcher_param, &used_locals), None, 0)
        };

    let rest_ref = rest_binding.as_ref().map(|(n, inc)| (n, *inc));
    rewrite_process_action_super(&mut user.body, &param_name, rest_ref);

    // Materialize omitted rest, optional, keyword, and block parameters in
    // source order so stripping them from the `(Symbol) -> nil` entry point
    // never leaves dangling local reads. Reject additional required parameters
    // that Rails' single-argument `process_action(action_name)` call cannot
    // satisfy.
    let mut prelude: Vec<Expr> = Vec::new();
    let tail_params: Vec<crate::dialect::Param> = user.params[tail_start..].to_vec();
    let tail_reads = |name: &Symbol, after_idx: usize, body: &Expr| -> bool {
        expr_reads_local(body, name)
            || tail_params[after_idx..]
                .iter()
                .filter_map(|p| p.default.as_ref())
                .any(|d| expr_reads_local(d, name))
    };

    if let Some((ref rest_name, true)) = rest_binding {
        if tail_reads(rest_name, 0, &user.body) {
            let rhs = syn(ExprNode::Array {
                elements: vec![var_ref(param_name.as_str())],
                style: ArrayStyle::Brackets,
            });
            prelude.push(syn(ExprNode::Assign {
                target: crate::expr::LValue::Var { id: VarId(0), name: rest_name.clone() },
                value: rhs,
            }));
        }
    }

    for (idx, p) in tail_params.iter().enumerate() {
        if p.forwarding {
            continue;
        }
        if p.rest && !p.keyword {
            if !p.name.as_str().is_empty() && tail_reads(&p.name, idx + 1, &user.body) {
                let rhs = syn(ExprNode::Array { elements: vec![], style: ArrayStyle::Brackets });
                prelude.push(syn(ExprNode::Assign {
                    target: crate::expr::LValue::Var { id: VarId(0), name: p.name.clone() },
                    value: rhs,
                }));
            }
        } else if p.rest && p.keyword {
            if !p.name.as_str().is_empty() && tail_reads(&p.name, idx + 1, &user.body) {
                let rhs = syn(ExprNode::Hash { entries: vec![], kwargs: false });
                prelude.push(syn(ExprNode::Assign {
                    target: crate::expr::LValue::Var { id: VarId(0), name: p.name.clone() },
                    value: rhs,
                }));
            }
        } else if let Some(default_expr) = &p.default {
            if !p.name.as_str().is_empty() {
                prelude.push(syn(ExprNode::Assign {
                    target: crate::expr::LValue::Var { id: VarId(0), name: p.name.clone() },
                    value: default_expr.clone(),
                }));
            }
        } else if !p.name.as_str().is_empty() {
            let kind = crate::diagnostic::DiagnosticKind::Unsupported {
                construct: Symbol::from("process_action"),
                detail: format!(
                    "process_action override requires unsupported additional parameter `{}`",
                    p.name.as_str()
                ),
                target: None,
            };
            crate::emit::diagnostics::push(crate::diagnostic::Diagnostic {
                span: user.name_span,
                severity: crate::diagnostic::Severity::Error,
                message: format!(
                    "unsupported process_action override: additional required parameter `{}` cannot be supplied by controller dispatch",
                    p.name.as_str()
                ),
                kind,
            });
        }
    }

    if let Some(ref blk) = user.block_param {
        if !blk.name.as_str().is_empty() && expr_reads_local(&user.body, &blk.name) {
            prelude.push(syn(ExprNode::Assign {
                target: crate::expr::LValue::Var { id: VarId(0), name: blk.name.clone() },
                value: syn(ExprNode::Lit { value: Literal::Nil }),
            }));
        }
    }

    if !prelude.is_empty() {
        let prev = std::mem::replace(&mut user.body, empty_seq());
        user.body = match *prev.node {
            ExprNode::Seq { mut exprs } => {
                prelude.append(&mut exprs);
                syn(ExprNode::Seq { exprs: prelude })
            }
            other => {
                prelude.push(Expr::new(prev.span, other));
                syn(ExprNode::Seq { exprs: prelude })
            }
        };
    }

    if !tail_returns_nil_or_dispatcher(&user.body) {
        let prev = std::mem::replace(&mut user.body, empty_seq());
        let nil_expr = syn(ExprNode::Lit { value: Literal::Nil });
        user.body = match *prev.node {
            ExprNode::Seq { mut exprs } => {
                exprs.push(nil_expr);
                syn(ExprNode::Seq { exprs })
            }
            other => syn(ExprNode::Seq { exprs: vec![Expr::new(prev.span, other), nil_expr] }),
        };
    }

    user.visibility = crate::dialect::MethodVisibility::Public;
    user.params = vec![Param::positional(param_name.clone())];
    user.unsupported_formals = None;
    user.has_anonymous_block = false;
    user.block_param = None;
    user.signature = Some(crate::lower::typing::fn_sig(
        vec![(param_name, Ty::Sym)],
        Ty::Nil,
    ));
    user.mutates_self = user.mutates_self || dispatcher.mutates_self;
    user
}

fn pick_fresh_param(base: &Symbol, used: &crate::det::HashSet<Symbol>) -> Symbol {
    if !used.contains(base) {
        return base.clone();
    }
    let fallback = Symbol::from("__rh_action_name");
    if !used.contains(&fallback) {
        return fallback;
    }
    let mut n = 1usize;
    loop {
        let candidate = Symbol::from(format!("__rh_action_name_{n}"));
        if !used.contains(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

fn collect_method_local_names(method: &MethodDef) -> crate::det::HashSet<Symbol> {
    let mut out = crate::det::HashSet::default();
    for p in &method.params {
        if !p.name.as_str().is_empty() {
            out.insert(p.name.clone());
        }
        if let Some(d) = &p.default {
            collect_expr_local_names(d, &mut out);
        }
    }
    if let Some(blk) = &method.block_param {
        if !blk.name.as_str().is_empty() {
            out.insert(blk.name.clone());
        }
    }
    collect_expr_local_names(&method.body, &mut out);
    out
}

fn collect_expr_local_names(expr: &Expr, out: &mut crate::det::HashSet<Symbol>) {
    match &*expr.node {
        ExprNode::Var { name, .. } => {
            out.insert(name.clone());
        }
        ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => {
            if let crate::expr::LValue::Var { name, .. } = target {
                out.insert(name.clone());
            }
        }
        ExprNode::MultiAssign { targets, .. } => {
            for target in targets {
                if let crate::expr::LValue::Var { name, .. } = target {
                    out.insert(name.clone());
                }
            }
        }
        ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, .. } => {
            for p in params {
                out.insert(p.clone());
            }
            if let Some(r) = rest_param {
                out.insert(r.clone());
            }
            for p in extra_params {
                if !p.name.as_str().is_empty() {
                    out.insert(p.name.clone());
                }
            }
            if let Some(b) = block_param {
                out.insert(b.clone());
            }
            for l in block_locals {
                out.insert(l.clone());
            }
        }
        ExprNode::BeginRescue { rescues, .. } => {
            for r in rescues {
                if let Some(b) = &r.binding {
                    out.insert(b.clone());
                }
            }
        }
        _ => {}
    }
    expr.node.for_each_child(&mut |child| collect_expr_local_names(child, out));
}

fn rewrite_process_action_super(
    expr: &mut Expr,
    param_name: &Symbol,
    rest_binding: Option<(&Symbol, bool)>,
) {
    expr.node.for_each_child_mut(&mut |child| {
        rewrite_process_action_super(child, param_name, rest_binding);
    });
    if let ExprNode::Super { args } = &mut *expr.node {
        let call_arg = match args {
            None => var_ref(param_name.as_str()),
            Some(list) if list.is_empty() => var_ref(param_name.as_str()),
            Some(list) => match &*list[0].node {
                ExprNode::ForwardArgs => var_ref(param_name.as_str()),
                ExprNode::Splat { value }
                    if matches!(
                        &*value.node,
                        ExprNode::Var { name, .. } if rest_binding.is_some_and(|(rn, _)| rn == name)
                    ) =>
                {
                    let (rest_name, includes_action) = rest_binding.expect("matched above");
                    if includes_action {
                        syn(ExprNode::Send {
                            recv: Some(var_ref(rest_name.as_str())),
                            method: Symbol::from("first"),
                            args: vec![],
                            block: None,
                            parenthesized: false,
                        })
                    } else {
                        var_ref(param_name.as_str())
                    }
                }
                _ => list[0].clone(),
            },
        };
        *expr.node = ExprNode::Send {
            recv: Some(syn(ExprNode::SelfRef)),
            method: Symbol::from(INTERNAL_PROCESS_ACTION),
            args: vec![call_arg],
            block: None,
            parenthesized: true,
        };
    }
}

fn expr_reads_local(expr: &Expr, target: &Symbol) -> bool {
    let mut found = false;
    fn walk(e: &Expr, target: &Symbol, found: &mut bool) {
        if *found {
            return;
        }
        if let ExprNode::Var { name, .. } = &*e.node {
            if name == target {
                *found = true;
                return;
            }
        }
        e.node.for_each_child(&mut |child| walk(child, target, found));
    }
    walk(expr, target, &mut found);
    found
}

fn tail_returns_nil_or_dispatcher(expr: &Expr) -> bool {
    match &*expr.node {
        ExprNode::Lit { value: Literal::Nil } => true,
        ExprNode::Send { method, .. } => method.as_str() == INTERNAL_PROCESS_ACTION,
        ExprNode::Seq { exprs } => exprs.last().is_some_and(tail_returns_nil_or_dispatcher),
        ExprNode::BeginRescue { body, rescues, else_branch, .. } => {
            tail_returns_nil_or_dispatcher(body)
                && rescues.iter().all(|r| tail_returns_nil_or_dispatcher(&r.body))
                && else_branch.as_deref().is_none_or(tail_returns_nil_or_dispatcher)
        }
        _ => false,
    }
}

/// Rails' `rescue_with_handler` falls back to the exception's `cause`
/// (then the cause's cause) when no handler names the exception
/// itself, and calls the handler it finds with that cause. An error
/// raised inside a `rescue` gets the rescued one as its cause, so a
/// handler for the original error still answers:
///
/// ```ruby
/// rescue StandardError => __unhandled
///   __rescued = __unhandled.cause
///   until __rescued.nil? || __rescued.is_a?(A) || __rescued.is_a?(B)
///     __rescued = __rescued.cause
///   end
///   if __rescued.is_a?(B) then <B's handler>   # last declared wins
///   elsif __rescued.is_a?(A) then <A's handler>
///   else raise __unhandled
///   end
/// ```
///
/// After the per-class clauses, so an exception a handler names is
/// still caught by its own clause first. `StandardError`, not Rails'
/// `Exception`: what an app wraps and re-raises is an application
/// error. No clause when a handler already covers every
/// `StandardError` (the fallback could never run).
fn cause_fallback_clause(rescues: &[RescueHandler], exc: &Symbol) -> Option<RescueClause> {
    let catch_all = rescues.iter().flat_map(|h| h.classes.iter()).any(|c| {
        matches!(&*c.node, ExprNode::Const { path }
            if path.len() == 1 && matches!(path[0].as_str(), "StandardError" | "Exception"))
    });
    if catch_all {
        return None;
    }
    let unhandled = "__unhandled";
    let rescued = || var_ref(exc.as_str());
    let cause_of = |recv: Expr| {
        syn(ExprNode::Send { recv: Some(recv), method: Symbol::from("cause"), args: vec![], block: None, parenthesized: false })
    };
    let assign_rescued = |value: Expr| {
        syn(ExprNode::Assign {
            target: crate::expr::LValue::Var { id: VarId(0), name: exc.clone() },
            value,
        })
    };
    let is_a = |class: &Expr| {
        syn(ExprNode::Send {
            recv: Some(rescued()),
            method: Symbol::from("is_a?"),
            args: vec![class.clone()],
            block: None,
            parenthesized: true,
        })
    };
    let or = |left: Expr, right: Expr| {
        syn(ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, surface: Default::default(), left, right })
    };
    let matches_any = |classes: &[Expr]| {
        let mut tests = classes.iter().map(is_a);
        let first = tests.next().expect("a rescue_from names at least one class");
        tests.fold(first, or)
    };
    let all_classes: Vec<Expr> = rescues.iter().flat_map(|h| h.classes.iter().cloned()).collect();
    let nil_check = syn(ExprNode::Send {
        recv: Some(rescued()),
        method: Symbol::from("nil?"),
        args: vec![],
        block: None,
        parenthesized: false,
    });
    let walk = syn(ExprNode::While {
        cond: or(nil_check, matches_any(&all_classes)),
        body: assign_rescued(cause_of(rescued())),
        until_form: true,
    });
    let reraise = syn(ExprNode::Send {
        recv: None,
        method: Symbol::from("raise"),
        args: vec![var_ref(unhandled)],
        block: None,
        parenthesized: false,
    });
    let dispatch = rescues.iter().fold(reraise, |else_branch, h| {
        syn(ExprNode::If { cond: matches_any(&h.classes), then_branch: h.body.clone(), else_branch })
    });
    Some(RescueClause {
        classes: vec![syn(ExprNode::Const { path: vec![Symbol::from("StandardError")] })],
        binding: Some(Symbol::from(unhandled)),
        body: syn(ExprNode::Seq {
            exprs: vec![assign_rescued(cause_of(var_ref(unhandled))), walk, dispatch],
        }),
    })
}

/// `target do … end`: an around filter's call, `body` the block it
/// yields to.
fn around_call(f: &Filter, body: Expr) -> Expr {
    syn(ExprNode::Send {
        recv: None,
        method: f.target.clone(),
        args: vec![],
        block: Some(syn(ExprNode::Lambda {
            extra_params: Vec::new(),
            params: vec![],
            rest_param: None,
            block_param: None,
            block_locals: Vec::new(),
            body,
            block_style: crate::expr::BlockStyle::Do,
        })),
        parenthesized: false,
    })
}

/// `stmts` as one body with each [`halt_if_performed`] turned into
/// `if performed? then (nothing) else <the statements after it>`: a
/// halted chain skips the rest of a block without a `return`, which
/// would leave the dispatcher from inside it.
fn halts_as_branches(stmts: Vec<Expr>) -> Expr {
    let mut out: Vec<Expr> = Vec::new();
    let mut rest = stmts.into_iter();
    while let Some(stmt) = rest.next() {
        if is_halt_if_performed(&stmt) {
            let ExprNode::If { cond, .. } = *stmt.node else { unreachable!() };
            out.push(syn(ExprNode::If {
                cond,
                then_branch: empty_seq(),
                else_branch: halts_as_branches(rest.collect()),
            }));
            break;
        }
        out.push(stmt);
    }
    match out.len() {
        1 => out.pop().unwrap(),
        _ => syn(ExprNode::Seq { exprs: out }),
    }
}

fn is_halt_if_performed(stmt: &Expr) -> bool {
    matches!(
        &*stmt.node,
        ExprNode::If { cond, then_branch, .. }
            if matches!(&*then_branch.node, ExprNode::Return { .. })
                && matches!(&*cond.node, ExprNode::Send { recv: None, method, args, .. }
                    if method.as_str() == "performed?" && args.is_empty())
    )
}

/// `return if performed?` — the halting check after a filter that can
/// render or redirect.
/// `return if performed?` — Rails' halting semantics, as one statement.
/// Shared with `inline_before_filters`, which needs the same guard
/// after a filter body it prepended into an action.
pub(super) fn halt_if_performed() -> Expr {
    let performed = syn(ExprNode::Send {
        recv: None,
        method: Symbol::from("performed?"),
        args: vec![],
        block: None,
        parenthesized: false,
    });
    syn(ExprNode::If {
        cond: performed,
        then_branch: syn(ExprNode::Return {
            value: syn(ExprNode::Lit { value: Literal::Nil }),
        }),
        else_branch: empty_seq(),
    })
}

/// `set_X if [:a, :b, ...].include?(action_name)` — or unconditionally
/// (no filter `only:` / `except:`) just `set_X`. `param` names the
/// dispatcher parameter that holds the action Symbol.
fn filter_dispatch_stmt(f: &Filter, param: &str) -> Expr {
    let target_call = syn(ExprNode::Send {
        recv: None,
        method: f.target.clone(),
        args: vec![],
        block: None,
        parenthesized: false,
    });
    match filter_cond(f, param) {
        Some(cond) => syn(ExprNode::If {
            cond,
            then_branch: target_call,
            else_branch: empty_seq(),
        }),
        None => target_call,
    }
}

/// The guard a filter runs under, `None` when it always runs.
fn filter_cond(f: &Filter, param: &str) -> Option<Expr> {
    cond_from_guards(
        &f.only,
        &f.except,
        &f.if_cond,
        &f.unless_cond,
        &f.if_cond_expr,
        &f.unless_cond_expr,
        param,
    )
}

/// The guard vocabulary a filter target runs under — shared between a
/// Symbol-target `Filter` (`filter_cond`, above) and a lambda-target
/// `PreambleStmt::Block` (`synthesize_process_action`), since Rails
/// gives both the same `only:`/`except:`/`if:`/`unless:` options.
/// `None` when the filter always runs.
///
/// Guard conjunction, in Rails' own order: the only/except action
/// check, then the `if:` / `unless:` conditions in BOTH spellings.
///
/// The lambda spelling has been enforced since lobsters gated
/// dev-only filters with `if: -> { Rails.env.development? }`. The
/// SYMBOL spelling was carried and not enforced, which is a filter
/// that runs when Rails would have skipped it — campfire's
/// `before_action :reject_banned_ip, unless: :safe_request?` meant
/// every GET from a banned IP got a 429 where the app allows it, and
/// `block_banned_requests_test` said so in as many words: `expected
/// response :success, got status=429`.
///
/// A symbol guard is a zero-arg predicate on the controller — the
/// same self-send the filter target itself is — so it builds the
/// same shape the lambda branch builds from a body expression. If
/// the predicate does not resolve, that is a real gap surfacing at
/// the call Rails also makes, not a new one.
fn cond_from_guards(
    only: &[Symbol],
    except: &[Symbol],
    if_cond: &Option<Symbol>,
    unless_cond: &Option<Symbol>,
    if_cond_expr: &Option<Expr>,
    unless_cond_expr: &Option<Expr>,
    param: &str,
) -> Option<Expr> {
    let mut conds: Vec<Expr> = Vec::new();
    if !(only.is_empty() && except.is_empty()) {
        conds.push(include_check(only, except, param));
    }
    let predicate = |name: &Symbol| {
        syn(ExprNode::Send {
            recv: None,
            method: name.clone(),
            args: vec![],
            block: None,
            parenthesized: false,
        })
    };
    let negate = |e: Expr| {
        syn(ExprNode::Send {
            recv: Some(e),
            method: Symbol::from("!"),
            args: vec![],
            block: None,
            parenthesized: false,
        })
    };
    if let Some(name) = if_cond {
        conds.push(predicate(name));
    }
    if let Some(name) = unless_cond {
        conds.push(negate(predicate(name)));
    }
    // `request.format.<pred>?` in these exprs is rewritten once over
    // the finished `process_action` body in `synthesize_process_action`
    // (same helper action bodies get via `lower_action_body`). Do not
    // re-apply here — that would special-case only the guard combiner
    // and leave block-form filter / rescue bodies still raw.
    if let Some(c) = if_cond_expr {
        conds.push(c.clone());
    }
    if let Some(c) = unless_cond_expr {
        conds.push(negate(c.clone()));
    }
    conds.into_iter().reduce(|l, r| {
        syn(ExprNode::BoolOp {
            op: crate::expr::BoolOpKind::And,
            surface: crate::expr::BoolOpSurface::Symbol,
            left: l,
            right: r,
        })
    })
}

/// `[:a, :b].include?(action_name)` — or for `except:`,
/// `![:a, :b].include?(action_name)` (we pass the list through `not`
/// upstream; this helper just builds the include? form).
fn include_check(only: &[Symbol], except: &[Symbol], param: &str) -> Expr {
    let (syms, negate) = if !only.is_empty() {
        (only, false)
    } else {
        (except, true)
    };
    let array = syn(ExprNode::Array {
        elements: syms.iter().map(|s| sym_lit(s.as_str())).collect(),
        style: ArrayStyle::Brackets,
    });
    let include = syn(ExprNode::Send {
        recv: Some(array),
        method: Symbol::from("include?"),
        args: vec![var_ref(param)],
        block: None,
        parenthesized: true,
    });
    if negate {
        syn(ExprNode::Send {
            recv: Some(include),
            method: Symbol::from("!"),
            args: vec![],
            block: None,
            parenthesized: false,
        })
    } else {
        include
    }
}

/// `case action_name; when :foo then foo; ...; end` — one arm per
/// public action. The `:new` action dispatches to `new_action` (Ruby
/// `def new` would shadow `Object#new`).
///
/// INHERITED actions get an arm too, and that is not a nicety. Rails
/// dispatches an action a controller reaches only through its parent —
/// campfire's `Rooms::DirectsController < RoomsController` defines
/// new/create/edit and inherits `destroy`, overriding just `room_scope`
/// and `ensure_can_administer` to widen who may run it. With no arm the
/// dispatcher fell off the end of the `case` and answered 200 with no
/// body, so `destroy only allowed for all room users` saw neither the
/// redirect nor the deleted row.
///
/// The preamble above already knew: `build_filter_preamble` emits
/// `set_room if [:show, :destroy].include?(action_name)` in that very
/// method. Two halves of one dispatcher disagreeing about which actions
/// exist is the shape of the bug.
///
/// An inherited arm needs no method here — Ruby finds the parent's, and
/// re-emitting it on the subclass would shadow an override rather than
/// use it.
fn case_dispatch(
    publics: &[Action],
    inherited: &[Symbol],
    deferred_tails: &crate::det::HashMap<Symbol, Expr>,
    param: &str,
) -> Expr {
    // The default render for an action whose body must not carry it —
    // see `actions_reached_by_super`. Already lowered: it was
    // synthesized into the body, rode every rewrite there (the render
    // rewrite above all, which is what binds `render :create` to
    // `Views::Messages.create_turbo_stream(@message, …)`), and was split
    // back off. Emitted INSIDE the arm rather than after the whole
    // `case`, so only the deferred action changes shape.
    let arm_for = |action_name: &str, span: Option<crate::span::Span>| {
        let method_name = method_name_for_action(action_name);
        let mut dispatch = syn(ExprNode::Send {
            recv: None,
            method: Symbol::from(method_name),
            args: vec![],
            block: None,
            parenthesized: false,
        });
        // Each dispatch Send attributes to the action it invokes.
        if let Some(span) = span {
            dispatch.inherit_span(span);
        }
        Arm {
            pattern: Pattern::Lit {
                value: Literal::Sym { value: Symbol::from(action_name) },
            },
            guard: None,
            body: dispatch,
        }
    };
    let mut arms: Vec<Arm> = publics
        .iter()
        .map(|a| {
            let mut arm = arm_for(a.name.as_str(), Some(a.body.span));
            if let Some(tail) = deferred_tails.get(&a.name).cloned() {
                arm.body = syn(ExprNode::Seq { exprs: vec![arm.body, tail] });
            }
            arm
        })
        .collect();
    arms.extend(inherited.iter().map(|n| arm_for(n.as_str(), None)));
    syn(ExprNode::Case {
        scrutinee: var_ref(param),
        arms,
    })
}

// ---------------------------------------------------------------------------
// Synthetic-Expr helpers — every node a synthesized span and default
// effects/ty so the rest of the pipeline doesn't choke on them.
// ---------------------------------------------------------------------------

fn chain_mentions_csp(preamble: &[PreambleStmt], wraps: &WrapFilters) -> bool {
    preamble.iter().chain(&wraps.after).any(|stmt| match stmt {
        PreambleStmt::Block { body, if_cond_expr, unless_cond_expr, .. } => {
            expr_calls(body, "content_security_policy")
                || if_cond_expr.as_ref().is_some_and(|e| expr_calls(e, "content_security_policy"))
                || unless_cond_expr
                    .as_ref()
                    .is_some_and(|e| expr_calls(e, "content_security_policy"))
        }
        PreambleStmt::Call { filter, .. } => {
            filter.if_cond_expr.as_ref().is_some_and(|e| expr_calls(e, "content_security_policy"))
                || filter
                    .unless_cond_expr
                    .as_ref()
                    .is_some_and(|e| expr_calls(e, "content_security_policy"))
        }
        PreambleStmt::Lead { body } => expr_calls(body, "content_security_policy"),
    })
}

pub(super) fn expr_calls(expr: &Expr, name: &str) -> bool {
    let mut found = false;
    fn walk(e: &Expr, name: &str, found: &mut bool) {
        if *found {
            return;
        }
        if let ExprNode::Send { method, .. } = &*e.node {
            if method.as_str() == name {
                *found = true;
                return;
            }
        }
        e.node.for_each_child(&mut |child| walk(child, name, found));
    }
    walk(expr, name, &mut found);
    found
}

fn csp_header_stmt() -> Expr {
    syn(ExprNode::Send {
        recv: Some(syn(ExprNode::Const {
            path: vec![Symbol::from("ActionDispatch"), Symbol::from("ContentSecurityPolicy")],
        })),
        method: Symbol::from("write_header"),
        args: vec![syn(ExprNode::SelfRef)],
        block: None,
        parenthesized: true,
    })
}

fn syn(node: ExprNode) -> Expr {
    Expr::new(Span::synthetic(), node)
}

fn sym_lit(s: &str) -> Expr {
    syn(ExprNode::Lit { value: Literal::Sym { value: Symbol::from(s) } })
}

fn var_ref(name: &str) -> Expr {
    syn(ExprNode::Var {
        id: VarId(0),
        name: Symbol::from(name),
    })
}

fn empty_seq() -> Expr {
    syn(ExprNode::Seq { exprs: vec![] })
}
