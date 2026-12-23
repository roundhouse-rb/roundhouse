//! Synthesize the `process_action(action_name)` dispatcher: conditionally
//! invoke before-action filters and case-dispatch to per-action methods.

use crate::dialect::{AccessorKind, Action, Filter, FilterKind, MethodDef, MethodReceiver, Param};
use crate::effect::EffectSet;
use crate::expr::{Arm, ArrayStyle, Expr, ExprNode, LValue, Literal, Pattern, RescueClause};
use crate::ident::{Symbol, VarId};
use crate::span::Span;
use crate::ty::Ty;

use super::rewrites;
use super::util::method_name_for_action;

/// A filter in the chain around the case dispatch, in the order the
/// filters were registered. `Call` invokes a filter
/// method defined on this controller or an ancestor (`authenticate_user`
/// on ApplicationController firing for every subclass action); `Block`
/// inlines a block-form filter's body (`before_action { @page = page }`).
/// `Lead` is not a filter: an always-on head of `process_action`
/// (ParamsWrapper) that Rails runs outside the callback chain.
/// Everything after a `Call` of an `Around` filter runs in its block. A
/// `Call` of an `After` filter and a `Block` that is `after` run once the
/// action has, the last registered first, inside the arounds registered
/// before them.
/// `halt_check` appends `return if performed?` after the statement —
/// Rails' halting semantics: a filter that renders or redirects skips
/// the action. It's set only when the filter body can respond, so
/// pure-assignment filters add no dispatch noise (and filter-free
/// controllers emit byte-identical dispatchers).
pub(super) enum PreambleStmt {
    Call { filter: Filter, halt_check: bool },
    Block {
        body: Expr,
        after: bool,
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
    /// The class-body `Rails.env` condition its declaration runs under, as the condition for it being declared.
    pub active: Option<Expr>,
}

/// The dispatcher's parameter in a controller that reads `action_name`.
pub(super) const ROUTED_ACTION: &str = "routed_action";

/// Lower only source expressions. The dispatcher also contains synthesized
/// wrapper code and already lowered action tails, which must not be lowered
/// a second time (a positional response body can look like a template name).
pub(super) fn lower_dispatcher_bodies(
    chain: &mut [PreambleStmt],
    rescues: &mut [RescueHandler],
    mut lower: impl FnMut(&Expr) -> Expr,
) {
    fn guards(filter: &mut Filter, lower: &mut impl FnMut(&Expr) -> Expr) {
        for expr in [&mut filter.if_cond_expr, &mut filter.unless_cond_expr].into_iter().flatten() {
            *expr = lower(expr);
        }
    }
    for stmt in chain {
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
    for handler in rescues {
        handler.body = lower(&handler.body);
    }
}

/// The expressions that the dispatcher runs in its own body: the filter
/// blocks and lambdas, the `if:`/`unless:` lambdas, and the
/// `rescue_from` handlers. Filter methods and actions are not here,
/// because they run as methods of their own.
pub(super) fn dispatcher_bodies<'a>(
    chain: &'a [PreambleStmt],
    rescues: &'a [RescueHandler],
) -> Vec<&'a Expr> {
    let filter_guards =
        |f: &'a Filter| [&f.if_cond_expr, &f.unless_cond_expr].into_iter().flatten();
    let mut out: Vec<&Expr> = Vec::new();
    for stmt in chain {
        match stmt {
            PreambleStmt::Call { filter, .. } => out.extend(filter_guards(filter)),
            PreambleStmt::Block { body, if_cond_expr, unless_cond_expr, .. } => {
                out.push(body);
                out.extend([if_cond_expr, unless_cond_expr].into_iter().flatten());
            }
            PreambleStmt::Lead { body } => out.push(body),
        }
    }
    out.extend(rescues.iter().map(|h| &h.body));
    out
}

pub(super) fn synthesize_process_action(
    chain: &[PreambleStmt],
    publics: &[Action],
    inherited: &[Symbol],
    enclosing_class: Symbol,
    deferred_tails: &crate::det::HashMap<Symbol, Expr>,
    rescues: &[RescueHandler],
    reads_action_name: bool,
    missing: &[Symbol],
    csp_header: bool,
    emit_entry_guards: bool,
    preserve_scalar_expect: bool,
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
    if emit_entry_guards && reads_action_name {
        stmts.push(assign_action_name_stmt(param));
    }
    let fsel = if !emit_entry_guards && reads_action_name { Selector::ActionName } else { Selector::Param(param) };

    // A route naming an action this controller does not define (no
    // method here or on an ancestor, no template) is Rails'
    // `AbstractController::ActionNotFound`, raised by `process` BEFORE
    // the callback chain and outside `rescue_from`;
    // `ActionDispatch::ExceptionWrapper` answers 404. Without this the
    // `case` below falls through and the request answers 200 with an
    // empty body. Only controllers with such a route get the guard;
    // every other dispatcher is unchanged.
    let not_found_guard = if emit_entry_guards {
        action_not_found_guard(missing, &enclosing_class, param)
    } else {
        None
    };

    let dispatches = !publics.is_empty() || !inherited.is_empty();
    // Each around with where its block begins: the index in `stmts`, and
    // how many after filters were registered before it. Folded once the
    // statements after it are built.
    let mut arounds: Vec<(usize, usize, &Filter)> = Vec::new();
    let mut afters: Vec<Expr> = Vec::new();
    for p in chain {
        let (stmt, halt_check, is_after) = match p {
            PreambleStmt::Call { filter, .. } if matches!(filter.kind, FilterKind::Around) => {
                arounds.push((stmts.len(), afters.len(), filter));
                continue;
            }
            PreambleStmt::Call { filter, halt_check } => {
                (filter_dispatch_stmt(filter, fsel), *halt_check, matches!(filter.kind, FilterKind::After))
            }
            PreambleStmt::Block {
                body,
                after,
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
                    fsel,
                ) {
                    Some(cond) => syn(ExprNode::If {
                        cond,
                        then_branch: body.clone(),
                        else_branch: empty_seq(),
                    }),
                    None => body.clone(),
                };
                (stmt, *halt_check, *after)
            }
            PreambleStmt::Lead { body } => (body.clone(), false, false),
        };
        if is_after {
            // After the action returns: a halted chain has returned by
            // then, and an action that raised is in the rescue.
            if dispatches {
                afters.push(stmt);
            }
            continue;
        }
        stmts.push(stmt);
        if halt_check {
            stmts.push(halt_if_performed());
        }
    }

    if dispatches {
        stmts.push(case_dispatch(publics, inherited, deferred_tails, param));
    }
    // `around_action :m` — `m` runs everything registered after it, the
    // action and its after filters too, by yielding: those statements
    // become its block, innermost first. Under the filter's own guards;
    // where they fail they run unwrapped, which is what Rails' skipped
    // callback does. lobsters' `track_story_reads` loads the story and the
    // read ribbon the story page renders, then bumps the ribbon after it.
    //
    // A halted chain inside it ends the block, not the dispatcher, so the
    // around's code after `yield` still runs, as Rails' halted chain
    // returns to it. An after filter outside that block asks `halted`,
    // since Rails runs none once the chain is halted.
    let mut halts_inside = false;
    for (at, outer_afters, f) in arounds.into_iter().rev() {
        let inner_afters = afters.split_off(outer_afters);
        let after_inside = !inner_afters.is_empty();
        push_afters(&mut stmts, inner_afters, halts_inside);
        let inner = stmts.split_off(at);
        if inner.is_empty() {
            continue;
        }
        let marks = !afters.is_empty();
        let marked = marks && inner.iter().any(is_halt_if_performed);
        halts_inside |= marked;
        let mut inner = halts_as_branches(inner, marks);
        if after_inside || marked {
            // The around's `yield` answers nil, as it does for an action
            // that renders, and not an after filter's value or the mark.
            // Rails answers the action's own value, which is not kept here
            // (`head` answers true).
            inner = syn(ExprNode::Seq { exprs: vec![inner, syn(ExprNode::Lit { value: Literal::Nil })] });
        }
        let wrapped = around_call(f, inner.clone());
        stmts.push(match filter_cond(f, fsel) {
            Some(cond) => syn(ExprNode::If { cond, then_branch: wrapped, else_branch: inner }),
            None => wrapped,
        });
    }
    push_afters(&mut stmts, afters, halts_inside);
    if halts_inside {
        stmts.insert(0, set_halted(false));
    }
    // Rails writes the CSP header in middleware, after the controller —
    // including an around_action that served a cached page and did not
    // yield. Only a chain that narrowed (or consulted)
    // `content_security_policy` pays for the call; `write_header`
    // no-ops when the request has no policy.
    // A halted chain returns before it gets there, so it writes its own.
    if dispatches && (csp_header || chain_mentions_csp(chain)) {
        for stmt in stmts.iter_mut().filter(|stmt| is_halt_if_performed(stmt)) {
            if let ExprNode::If { then_branch, .. } = &mut *stmt.node {
                *then_branch = syn(ExprNode::Seq { exprs: vec![csp_header_stmt(), then_branch.clone()] });
            }
        }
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
        // Not one clause per handler when a declaration is environment-conditional: a clause catches by class alone, and
        // an undeclared handler's exception must still reach the next one, then its cause, as Rails' search does.
        let clauses: Vec<RescueClause> = if rescues.iter().any(|h| h.active.is_some()) {
            vec![handler_search_clause(rescues, &exc)]
        } else {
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
            clauses
        };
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
    body = rewrites::rewrite_params(&body, preserve_scalar_expect);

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

/// Default internal name for Roundhouse's synthesized dispatcher when a
/// controller hierarchy also defines its own `def process_action(...)` override.
pub(super) const INTERNAL_PROCESS_ACTION: &str = "_roundhouse_process_action";
/// Default internal name for normalized user `process_action` hooks when a
/// controller hierarchy shares/chains overrides across inheritance.
pub(super) const INTERNAL_PROCESS_ACTION_HOOK: &str = "_roundhouse_process_action_hook";

/// Where `super` inside a normalized user `process_action` hook dispatches.
#[derive(Clone, Copy)]
pub(super) enum ProcessActionSuperTarget<'a> {
    /// Call `self.<disp_name>(arg)` — the topmost user hook enters the concrete
    /// controller's synthesized dispatcher.
    Dispatcher(&'a str),
    /// Call `super(arg)` — a subclass hook delegates to its parent controller's
    /// normalized hook method of the same name.
    ParentHook,
}

fn assign_action_name_stmt(param: &str) -> Expr {
    // Explicit `self` so Rust emits `self.assign_action_name(...)`
    // against the shim's `&mut self` method (a receiverless Send
    // becomes a bare function call). Also feeds `mutates_self`
    // propagation so `process_action` is not classified static.
    syn(ExprNode::Send {
        recv: Some(syn(ExprNode::SelfRef)),
        method: Symbol::from("assign_action_name"),
        args: vec![var_ref(param)],
        block: None,
        parenthesized: true,
    })
}

fn action_not_found_guard(missing: &[Symbol], enclosing_class: &Symbol, param: &str) -> Option<Expr> {
    (!missing.is_empty()).then(|| {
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
            cond: include_check(missing, &[], Selector::Param(param)),
            then_branch: raise,
            else_branch: empty_seq(),
        })
    })
}

/// Pick a collision-free internal method name starting from `base`.
pub(super) fn pick_unique_method_name(
    base: &str,
    used: &crate::det::HashSet<Symbol>,
) -> String {
    if !used.contains(&Symbol::from(base)) {
        return base.to_string();
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{base}_{n}");
        if !used.contains(&Symbol::from(candidate.as_str())) {
            return candidate;
        }
        n += 1;
    }
}

/// Synthesize a thin public `process_action(action_name)` entry point for a
/// routed controller participating in an inherited/chained `process_action`
/// hook hierarchy. Validates missing actions and initializes `action_name`
/// once before entering `hook_name`.
pub(super) fn synthesize_process_action_entry(
    enclosing_class: Symbol,
    hook_name: &str,
    missing: &[Symbol],
    reads_action_name: bool,
) -> MethodDef {
    let param = if reads_action_name { ROUTED_ACTION } else { "action_name" };
    let mut stmts: Vec<Expr> = Vec::new();
    if let Some(guard) = action_not_found_guard(missing, &enclosing_class, param) {
        stmts.push(guard);
    }
    if reads_action_name {
        stmts.push(assign_action_name_stmt(param));
    }
    stmts.push(syn(ExprNode::Send {
        recv: Some(syn(ExprNode::SelfRef)),
        method: Symbol::from(hook_name),
        args: vec![var_ref(param)],
        block: None,
        parenthesized: true,
    }));
    let body = if stmts.len() == 1 {
        stmts.pop().unwrap()
    } else {
        syn(ExprNode::Seq { exprs: stmts })
    };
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
        signature: Some(crate::lower::typing::fn_sig(
            vec![(param_sym, Ty::Sym)],
            Ty::Nil,
        )),
        effects: EffectSet::default(),
        enclosing_class: Some(enclosing_class),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: true,
        block_param: None,
    }
}

/// Abstract dispatcher stub emitted on an unrouted base controller (e.g.
/// `ApplicationController`) whose normalized `process_action` hook calls
/// `self.<disp_name>(arg)`, so every target sees the method on that base class.
pub(super) fn synthesize_abstract_process_action_dispatcher(
    enclosing_class: Symbol,
    disp_name: &str,
) -> MethodDef {
    let param_sym = Symbol::from("_action_name");
    let body = syn(ExprNode::Seq {
        exprs: vec![
            syn(ExprNode::Send {
                recv: None,
                method: Symbol::from("raise"),
                args: vec![
                    syn(ExprNode::Const { path: vec![Symbol::from("NotImplementedError")] }),
                    syn(ExprNode::Lit {
                        value: Literal::Str {
                            value: "process_action must be overridden by subclass".to_string(),
                        },
                    }),
                ],
                block: None,
                parenthesized: false,
            }),
            syn(ExprNode::Lit { value: Literal::Nil }),
        ],
    });
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from(disp_name),
        receiver: MethodReceiver::Instance,
        params: vec![Param::positional(param_sym.clone())],
        body,
        signature: Some(crate::lower::typing::fn_sig(
            vec![(param_sym, Ty::Sym)],
            Ty::Nil,
        )),
        effects: EffectSet::default(),
        enclosing_class: Some(enclosing_class),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

/// Normalize a user-defined `def process_action(...)` hook into a `(Symbol) -> nil`
/// method named `emitted_name` (`"process_action"` for a standalone leaf
/// controller, or `hook_name` when chained across controller inheritance).
///
/// Rewrites `super` (in both body and materialized parameter defaults) to
/// `super_target`, eliminates leftover `...`/`**` forwarding args after
/// normalizing formals, keeps implicit `super` tied to the method binding when
/// shadowed by block parameters, forwards mutated `*rest` arrays on bare `super`,
/// and (when `entry_guards` is `Some`) validates missing actions and initializes
/// `action_name` before executing the hook.
pub(super) fn normalize_user_process_action(
    mut user: MethodDef,
    emitted_name: &str,
    super_target: ProcessActionSuperTarget<'_>,
    default_param_base: &Symbol,
    entry_guards: Option<(&[Symbol], &Symbol, bool)>,
    dispatcher_mutates_self: bool,
) -> MethodDef {
    let mut used_locals = collect_method_local_names(&user);
    let forwarding_includes_action = user.params.first().is_some_and(|p| p.forwarding);

    // Normalize the user's formals to the single routed action symbol param
    // that every dispatcher caller passes (`controller.process_action(sym)`).
    // When we synthesize the parameter name (forwarding `...`, leading `*rest`,
    // keyword-only, or zero-arg hooks), pick a fresh name that cannot collide
    // with any binding in the hook (`def process_action(*action_name)`).
    let (mut param_name, mut rest_binding, tail_start): (Symbol, Option<(Symbol, bool)>, usize) =
        if forwarding_includes_action {
            (pick_fresh_param(default_param_base, &used_locals), None, 1)
        } else if user.params.first().is_some_and(|p| p.rest && !p.keyword) {
            let rest = user.params[0].name.clone();
            let rest_binding = (!rest.as_str().is_empty()).then_some((rest, true));
            (pick_fresh_param(default_param_base, &used_locals), rest_binding, 1)
        } else if user.params.first().is_some_and(|p| !p.keyword && !p.rest && !p.forwarding) {
            let first = if user.params[0].name.as_str().is_empty() {
                pick_fresh_param(default_param_base, &used_locals)
            } else {
                user.params[0].name.clone()
            };
            let rest = user.params[1..]
                .iter()
                .find(|p| p.rest && !p.keyword && !p.name.as_str().is_empty())
                .map(|p| (p.name.clone(), false));
            (first, rest, 1)
        } else {
            (pick_fresh_param(default_param_base, &used_locals), None, 0)
        };
    used_locals.insert(param_name.clone());

    let mut tail_params: Vec<crate::dialect::Param> = user.params[tail_start..].to_vec();

    // If a block parameter shadows `param_name` around an implicit-forwarding
    // `super` (`def process_action(name); [:show].each { |name| super }; end`),
    // rename the method-level binding to a fresh non-shadowed local so bare
    // `super` still forwards the method parameter while explicit `super(name)`
    // keeps reading the block local.
    let param_shadowed = block_shadows_local_around_implicit_super(&user.body, &param_name)
        || tail_params
            .iter()
            .filter_map(|p| p.default.as_ref())
            .any(|d| block_shadows_local_around_implicit_super(d, &param_name));
    if param_shadowed {
        let fresh = pick_fresh_param(&Symbol::from("__rh_action_name"), &used_locals);
        used_locals.insert(fresh.clone());
        rename_unshadowed_local(&mut user.body, &param_name, &fresh);
        for p in &mut tail_params {
            if let Some(d) = &mut p.default {
                rename_unshadowed_local(d, &param_name, &fresh);
            }
        }
        param_name = fresh;
    }

    // Same shadow protection when a leading `*rest` binding holds the routed
    // action and a nested block shadows that rest name around bare `super`.
    if let Some((ref rest_name, true)) = rest_binding {
        let rest_shadowed = block_shadows_local_around_implicit_super(&user.body, rest_name)
            || tail_params
                .iter()
                .filter_map(|p| p.default.as_ref())
                .any(|d| block_shadows_local_around_implicit_super(d, rest_name));
        if rest_shadowed {
            let fresh = pick_fresh_param(&Symbol::from("__rh_action_rest"), &used_locals);
            used_locals.insert(fresh.clone());
            rename_unshadowed_local(&mut user.body, rest_name, &fresh);
            for p in &mut tail_params {
                if let Some(d) = &mut p.default {
                    rename_unshadowed_local(d, rest_name, &fresh);
                }
            }
            rest_binding = Some((fresh, true));
        }
    }

    // Check whether the leading `*rest` array must be materialized before the
    // hook body runs: whenever any default or the body reads it (including
    // `OpAssign` targets and index/attr writes), OR assigns to it alongside a
    // bare `super` (`args = [:show]; super`).
    let has_bare_super = expr_has_bare_super(&user.body)
        || tail_params
            .iter()
            .filter_map(|p| p.default.as_ref())
            .any(expr_has_bare_super);
    let materialize_leading_rest = match &rest_binding {
        Some((rest_name, true)) => {
            expr_reads_local(&user.body, rest_name)
                || tail_params
                    .iter()
                    .filter_map(|p| p.default.as_ref())
                    .any(|d| expr_reads_local(d, rest_name))
                || (has_bare_super
                    && (expr_writes_local(&user.body, rest_name)
                        || tail_params
                            .iter()
                            .filter_map(|p| p.default.as_ref())
                            .any(|d| expr_writes_local(d, rest_name))))
        }
        _ => false,
    };

    let rest_ref = rest_binding.as_ref().map(|(n, inc)| (n, *inc, materialize_leading_rest));
    let kwrest_name = tail_params
        .iter()
        .find(|p| p.rest && p.keyword && !p.name.as_str().is_empty())
        .map(|p| p.name.clone());
    rewrite_process_action_super(
        &mut user.body,
        &param_name,
        rest_ref,
        rest_ref,
        kwrest_name.as_ref(),
        super_target,
        forwarding_includes_action,
    );

    // Materialize entry guards (ActionNotFound + assign_action_name) first,
    // then omitted rest, optional, keyword, and block parameters in source
    // order so stripping them from the `(Symbol) -> nil` entry point never
    // leaves dangling local reads. Reject additional required parameters that
    // Rails' single-argument `process_action(action_name)` call cannot satisfy.
    let mut prelude: Vec<Expr> = Vec::new();
    let mut entry_mutates_self = false;
    if let Some((missing, enclosing_class, reads_action_name)) = entry_guards {
        if let Some(guard) = action_not_found_guard(missing, enclosing_class, param_name.as_str()) {
            prelude.push(guard);
        }
        if reads_action_name {
            prelude.push(assign_action_name_stmt(param_name.as_str()));
            entry_mutates_self = true;
        }
    }

    let tail_reads = |name: &Symbol, after_idx: usize, body: &Expr| -> bool {
        expr_reads_local(body, name)
            || tail_params[after_idx..]
                .iter()
                .filter_map(|p| p.default.as_ref())
                .any(|d| expr_reads_local(d, name))
    };

    if materialize_leading_rest {
        if let Some((ref rest_name, true)) = rest_binding {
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
                let mut rewritten_default = default_expr.clone();
                rewrite_process_action_super(
                    &mut rewritten_default,
                    &param_name,
                    rest_ref,
                    rest_ref,
                    kwrest_name.as_ref(),
                    super_target,
                    forwarding_includes_action,
                );
                prelude.push(syn(ExprNode::Assign {
                    target: crate::expr::LValue::Var { id: VarId(0), name: p.name.clone() },
                    value: rewritten_default,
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

    if !tail_returns_nil_or_target(&user.body, super_target) {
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

    user.name = Symbol::from(emitted_name);
    user.visibility = crate::dialect::MethodVisibility::Public;
    user.params = vec![Param::positional(param_name.clone())];
    user.unsupported_formals = None;
    user.has_anonymous_block = false;
    user.block_param = None;
    user.signature = Some(crate::lower::typing::fn_sig(
        vec![(param_name, Ty::Sym)],
        Ty::Nil,
    ));
    user.mutates_self = user.mutates_self || dispatcher_mutates_self || entry_mutates_self;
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

fn block_shadows_local_around_implicit_super(expr: &Expr, target: &Symbol) -> bool {
    fn walk(e: &Expr, target: &Symbol, shadowed: bool) -> bool {
        match &*e.node {
            ExprNode::Super { args, .. } if shadowed => match args {
                None => return true,
                Some(list)
                    if list.first().is_some_and(|a| matches!(&*a.node, ExprNode::ForwardArgs)) =>
                {
                    return true;
                }
                _ => {}
            },
            ExprNode::Send { args, .. } if shadowed => {
                if args.iter().any(|a| matches!(&*a.node, ExprNode::ForwardArgs)) {
                    return true;
                }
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
                let here = shadowed
                    || params.contains(target)
                    || rest_param.as_ref() == Some(target)
                    || extra_params.iter().any(|ep| &ep.name == target)
                    || block_param.as_ref() == Some(target)
                    || block_locals.contains(target);
                for ep in extra_params {
                    if let Some(d) = &ep.default {
                        if walk(d, target, shadowed) {
                            return true;
                        }
                    }
                }
                return walk(body, target, here);
            }
            _ => {}
        }
        let mut found = false;
        e.node.for_each_child(&mut |c| found = found || walk(c, target, shadowed));
        found
    }
    walk(expr, target, false)
}

fn rename_unshadowed_local(expr: &mut Expr, from: &Symbol, to: &Symbol) {
    fn walk_lv(lv: &mut crate::expr::LValue, from: &Symbol, to: &Symbol) {
        match lv {
            crate::expr::LValue::Var { name, .. } if name == from => *name = to.clone(),
            crate::expr::LValue::Attr { recv, .. } => rename_unshadowed_local(recv, from, to),
            crate::expr::LValue::Index { recv, index } => {
                rename_unshadowed_local(recv, from, to);
                rename_unshadowed_local(index, from, to);
            }
            _ => {}
        }
    }
    match &mut *expr.node {
        ExprNode::Var { name, .. } if name == from => {
            *name = to.clone();
        }
        ExprNode::Assign { target, value } | ExprNode::OpAssign { target, value, .. } => {
            walk_lv(target, from, to);
            rename_unshadowed_local(value, from, to);
        }
        ExprNode::MultiAssign { targets, value } => {
            for target in targets.iter_mut() {
                walk_lv(target, from, to);
            }
            rename_unshadowed_local(value, from, to);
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
            // Match Ruby's left-to-right parameter scope: required positionals,
            // then optional positionals, then `*rest`, then keywords, then `&block`
            // and `; block_locals`. A default referencing an earlier parameter of
            // the same block must stay bound to the block parameter.
            let mut shadowed = params.contains(from);
            for ep in extra_params.iter_mut() {
                if !ep.keyword {
                    if !shadowed {
                        if let Some(d) = &mut ep.default {
                            rename_unshadowed_local(d, from, to);
                        }
                    }
                    if &ep.name == from {
                        shadowed = true;
                    }
                }
            }
            if rest_param.as_ref() == Some(from) {
                shadowed = true;
            }
            for ep in extra_params.iter_mut() {
                if ep.keyword {
                    if !shadowed {
                        if let Some(d) = &mut ep.default {
                            rename_unshadowed_local(d, from, to);
                        }
                    }
                    if &ep.name == from {
                        shadowed = true;
                    }
                }
            }
            if block_param.as_ref() == Some(from) || block_locals.contains(from) {
                shadowed = true;
            }
            if !shadowed {
                rename_unshadowed_local(body, from, to);
            }
        }
        ExprNode::BeginRescue { body, rescues, else_branch, ensure, .. } => {
            rename_unshadowed_local(body, from, to);
            for r in rescues.iter_mut() {
                if r.binding.as_ref() == Some(from) {
                    r.binding = Some(to.clone());
                }
                for cls in r.classes.iter_mut() {
                    rename_unshadowed_local(cls, from, to);
                }
                rename_unshadowed_local(&mut r.body, from, to);
            }
            if let Some(el) = else_branch {
                rename_unshadowed_local(el, from, to);
            }
            if let Some(en) = ensure {
                rename_unshadowed_local(en, from, to);
            }
        }
        _ => {
            expr.node
                .for_each_child_mut(&mut |child| rename_unshadowed_local(child, from, to));
        }
    }
}

/// Report a `super(:name)` in a user `process_action` hook whose literal action has no arm in this controller's
/// dispatcher: Rails would run that public method, while the dispatcher's `case` falls through and the request
/// answers with nothing.
pub(super) fn report_unrouted_super_targets(expr: &Expr, arms: &crate::det::HashSet<Symbol>) {
    if let ExprNode::Super { args: Some(list), .. } = &*expr.node
        && let Some(first) = list.first()
        && let ExprNode::Lit { value: Literal::Sym { value } } = &*first.node
        && !arms.contains(value)
    {
        crate::emit::diagnostics::push(crate::diagnostic::Diagnostic {
            span: expr.span,
            severity: crate::diagnostic::Severity::Error,
            message: format!(
                "unsupported process_action override: `super(:{})` names an action no route reaches, which the dispatcher has no arm for",
                value.as_str()
            ),
            kind: crate::diagnostic::DiagnosticKind::Unsupported {
                construct: Symbol::from("process_action"),
                detail: "process_action `super` hands the dispatcher an unrouted action".to_string(),
                target: None,
            },
        });
    }
    // A String action never matches the dispatcher's Symbol arms, routed or not.
    if let ExprNode::Super { args: Some(list), .. } = &*expr.node
        && let Some(first) = list.first()
        && let ExprNode::Lit { value: Literal::Str { value } } = &*first.node
    {
        crate::emit::diagnostics::push(crate::diagnostic::Diagnostic {
            span: expr.span,
            severity: crate::diagnostic::Severity::Error,
            message: format!(
                "unsupported process_action override: `super(\"{value}\")` hands the dispatcher a String, which its Symbol arms do not match"
            ),
            kind: crate::diagnostic::DiagnosticKind::Unsupported {
                construct: Symbol::from("process_action"),
                detail: "process_action `super` hands the dispatcher a String action".to_string(),
                target: None,
            },
        });
    }
    expr.node.for_each_child(&mut |c| report_unrouted_super_targets(c, arms));
}

/// Whether a hook can hand the dispatcher an action other than the routed one: any `super` but a bare one, `super(...)`
/// or `super(<first parameter>)` with that parameter never reassigned, and any `super` in a parameter default.
pub(super) fn hook_may_redirect(body: &Expr, first: Option<&Symbol>, defaults: &[&Expr]) -> bool {
    if defaults.iter().any(|d| expr_has_super(d)) {
        return true;
    }
    let reassigned = first.is_some_and(|p| expr_writes_local(body, p));
    fn walk(e: &Expr, first: Option<&Symbol>, reassigned: bool) -> bool {
        if let ExprNode::Super { args, .. } = &*e.node {
            let passes_through = match args {
                None => !reassigned,
                Some(list) => match list.first().map(|a| &*a.node) {
                    Some(ExprNode::ForwardArgs) => true,
                    Some(ExprNode::Var { name, .. }) => list.len() == 1 && !reassigned && first == Some(name),
                    _ => false,
                },
            };
            if !passes_through {
                return true;
            }
        }
        let mut found = false;
        e.node.for_each_child(&mut |c| found = found || walk(c, first, reassigned));
        found
    }
    walk(body, first, reassigned)
}

/// Whether `expr` calls `super` in any form (bare, with arguments, or `super()`).
pub(super) fn expr_has_super(expr: &Expr) -> bool {
    if matches!(&*expr.node, ExprNode::Super { .. }) {
        return true;
    }
    let mut found = false;
    expr.node.for_each_child(&mut |c| found = found || expr_has_super(c));
    found
}

fn expr_has_bare_super(expr: &Expr) -> bool {
    if matches!(&*expr.node, ExprNode::Super { args: None, .. }) {
        return true;
    }
    let mut found = false;
    expr.node.for_each_child(&mut |c| found = found || expr_has_bare_super(c));
    found
}

pub(super) fn expr_writes_local(expr: &Expr, target: &Symbol) -> bool {
    let mut found = false;
    fn walk(e: &Expr, target: &Symbol, found: &mut bool) {
        if *found {
            return;
        }
        match &*e.node {
            ExprNode::Assign { target: crate::expr::LValue::Var { name, .. }, .. }
            | ExprNode::OpAssign { target: crate::expr::LValue::Var { name, .. }, .. }
                if name == target =>
            {
                *found = true;
                return;
            }
            ExprNode::MultiAssign { targets, .. }
                if targets
                    .iter()
                    .any(|lv| matches!(lv, crate::expr::LValue::Var { name, .. } if name == target)) =>
            {
                *found = true;
                return;
            }
            ExprNode::BeginRescue { rescues, .. }
                if rescues.iter().any(|r| r.binding.as_ref() == Some(target)) =>
            {
                *found = true;
                return;
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| walk(c, target, found));
    }
    walk(expr, target, &mut found);
    found
}

fn rewrite_process_action_super(
    expr: &mut Expr,
    param_name: &Symbol,
    bare_super_rest: Option<(&Symbol, bool, bool)>,
    splat_rest: Option<(&Symbol, bool, bool)>,
    kwrest_name: Option<&Symbol>,
    super_target: ProcessActionSuperTarget<'_>,
    forwarding_includes_action: bool,
) {
    if let ExprNode::Lambda {
        params,
        rest_param,
        extra_params,
        block_param,
        block_locals,
        body,
        ..
    } = &mut *expr.node
    {
        let mut active_splat_rest = splat_rest;
        let mut active_kwrest = kwrest_name;
        let shadow_name = |name: &Symbol, sr: &mut Option<(&Symbol, bool, bool)>, kr: &mut Option<&Symbol>| {
            if sr.is_some_and(|(rn, _, _)| rn == name) {
                *sr = None;
            }
            if *kr == Some(name) {
                *kr = None;
            }
        };
        for p in params.iter() {
            shadow_name(p, &mut active_splat_rest, &mut active_kwrest);
        }
        for ep in extra_params.iter_mut() {
            if !ep.keyword {
                if let Some(d) = &mut ep.default {
                    rewrite_process_action_super(
                        d,
                        param_name,
                        bare_super_rest,
                        active_splat_rest,
                        active_kwrest,
                        super_target,
                        forwarding_includes_action,
                    );
                }
                shadow_name(&ep.name, &mut active_splat_rest, &mut active_kwrest);
            }
        }
        if let Some(r) = rest_param.as_ref() {
            shadow_name(r, &mut active_splat_rest, &mut active_kwrest);
        }
        for ep in extra_params.iter_mut() {
            if ep.keyword {
                if let Some(d) = &mut ep.default {
                    rewrite_process_action_super(
                        d,
                        param_name,
                        bare_super_rest,
                        active_splat_rest,
                        active_kwrest,
                        super_target,
                        forwarding_includes_action,
                    );
                }
                shadow_name(&ep.name, &mut active_splat_rest, &mut active_kwrest);
            }
        }
        if let Some(bp) = block_param.as_ref() {
            shadow_name(bp, &mut active_splat_rest, &mut active_kwrest);
        }
        for bl in block_locals.iter() {
            shadow_name(bl, &mut active_splat_rest, &mut active_kwrest);
        }
        rewrite_process_action_super(
            body,
            param_name,
            bare_super_rest,
            active_splat_rest,
            active_kwrest,
            super_target,
            forwarding_includes_action,
        );
        return;
    }

    expr.node.for_each_child_mut(&mut |child| {
        rewrite_process_action_super(
            child,
            param_name,
            bare_super_rest,
            splat_rest,
            kwrest_name,
            super_target,
            forwarding_includes_action,
        );
    });
    match &mut *expr.node {
        ExprNode::Send { args, .. } => {
            let mut rewritten: Vec<Expr> = Vec::with_capacity(args.len());
            for arg in std::mem::take(args) {
                match *arg.node {
                    ExprNode::ForwardArgs => {
                        if forwarding_includes_action {
                            rewritten.push(var_ref(param_name.as_str()));
                        }
                    }
                    ExprNode::ForwardKeywords => {}
                    ExprNode::ForwardKeywordsWithPairs { entries } => {
                        if !entries.is_empty() {
                            rewritten.push(Expr::new(
                                arg.span,
                                ExprNode::Hash { entries, kwargs: true },
                            ));
                        }
                    }
                    other => rewritten.push(Expr::new(arg.span, other)),
                }
            }
            *args = rewritten;
        }
        ExprNode::Super { args, .. } => {
            let call_first = |target: Expr| {
                syn(ExprNode::Send {
                    recv: Some(target),
                    method: Symbol::from("first"),
                    args: vec![],
                    block: None,
                    parenthesized: false,
                })
            };
            let rest_first = |rest_name: &Symbol| call_first(var_ref(rest_name.as_str()));
            let is_empty_forwarded_extra = |arg: &Expr| -> bool {
                match &*arg.node {
                    ExprNode::ForwardArgs | ExprNode::ForwardKeywords => true,
                    ExprNode::Splat { value } => matches!(
                        &*value.node,
                        ExprNode::Var { name, .. }
                            if splat_rest.is_some_and(|(rn, includes_action, _)| !includes_action && rn == name)
                    ),
                    ExprNode::KeywordSplat { value } => matches!(
                        &*value.node,
                        ExprNode::Var { name, .. } if kwrest_name == Some(name)
                    ),
                    _ => false,
                }
            };
            if let Some(list) = args.as_ref()
                && list.len() > 1
                && list[1..].iter().any(|a| !is_empty_forwarded_extra(a))
            {
                let kind = crate::diagnostic::DiagnosticKind::Unsupported {
                    construct: Symbol::from("process_action"),
                    detail: "process_action `super` call passes explicit extra arguments beyond the routed action name".to_string(),
                    target: None,
                };
                crate::emit::diagnostics::push(crate::diagnostic::Diagnostic {
                    span: expr.span,
                    severity: crate::diagnostic::Severity::Error,
                    message: "unsupported process_action override: `super` with explicit extra arguments beyond the action name cannot be forwarded through the single-argument hook".to_string(),
                    kind,
                });
            }
            let call_arg = match args {
                None => match bare_super_rest {
                    Some((rest_name, true, true)) => rest_first(rest_name),
                    _ => var_ref(param_name.as_str()),
                },
                Some(list) if list.is_empty() => var_ref(param_name.as_str()),
                Some(list) => match &*list[0].node {
                    ExprNode::ForwardArgs => var_ref(param_name.as_str()),
                    ExprNode::Splat { value }
                        if matches!(
                            &*value.node,
                            ExprNode::Var { name, .. } if splat_rest.is_some_and(|(rn, _, _)| rn == name)
                        ) =>
                    {
                        let (rest_name, includes_action, _) = splat_rest.expect("matched above");
                        if includes_action {
                            rest_first(rest_name)
                        } else {
                            var_ref(param_name.as_str())
                        }
                    }
                    // Explicit splat of a non-rest or block-shadowed local
                    // (e.g. `[[:show]].each { |args| super(*args) }`): pass
                    // its first element rather than substituting `param_name`.
                    ExprNode::Splat { value } => call_first(value.clone()),
                    _ => list[0].clone(),
                },
            };
            match super_target {
                ProcessActionSuperTarget::Dispatcher(disp_name) => {
                    *expr.node = ExprNode::Send {
                        recv: Some(syn(ExprNode::SelfRef)),
                        method: Symbol::from(disp_name),
                        args: vec![call_arg],
                        block: None,
                        parenthesized: true,
                    };
                }
                ProcessActionSuperTarget::ParentHook => {
                    *args = Some(vec![call_arg]);
                }
            }
        }
        _ => {}
    }
}

fn expr_reads_local(expr: &Expr, target: &Symbol) -> bool {
    let mut found = false;
    fn walk_lv_reads(lv: &crate::expr::LValue, target: &Symbol, found: &mut bool) {
        match lv {
            crate::expr::LValue::Attr { recv, .. } => walk(recv, target, found),
            crate::expr::LValue::Index { recv, index } => {
                walk(recv, target, found);
                walk(index, target, found);
            }
            _ => {}
        }
    }
    fn walk(e: &Expr, target: &Symbol, found: &mut bool) {
        if *found {
            return;
        }
        match &*e.node {
            ExprNode::Var { name, .. } if name == target => {
                *found = true;
                return;
            }
            ExprNode::OpAssign { target: crate::expr::LValue::Var { name, .. }, .. }
                if name == target =>
            {
                *found = true;
                return;
            }
            ExprNode::Assign { target: lv, .. } | ExprNode::OpAssign { target: lv, .. } => {
                walk_lv_reads(lv, target, found);
            }
            ExprNode::MultiAssign { targets, .. } => {
                for lv in targets {
                    walk_lv_reads(lv, target, found);
                }
            }
            _ => {}
        }
        e.node.for_each_child(&mut |child| walk(child, target, found));
    }
    walk(expr, target, &mut found);
    found
}

fn tail_returns_nil_or_target(expr: &Expr, super_target: ProcessActionSuperTarget<'_>) -> bool {
    match &*expr.node {
        ExprNode::Lit { value: Literal::Nil } => true,
        ExprNode::Send { method, .. } => match super_target {
            ProcessActionSuperTarget::Dispatcher(disp_name) => method.as_str() == disp_name,
            ProcessActionSuperTarget::ParentHook => false,
        },
        ExprNode::Super { .. } => matches!(super_target, ProcessActionSuperTarget::ParentHook),
        ExprNode::Seq { exprs } => {
            exprs.last().is_some_and(|e| tail_returns_nil_or_target(e, super_target))
        }
        ExprNode::BeginRescue { body, rescues, else_branch, .. } => {
            tail_returns_nil_or_target(body, super_target)
                && rescues.iter().all(|r| tail_returns_nil_or_target(&r.body, super_target))
                && else_branch
                    .as_deref()
                    .is_none_or(|e| tail_returns_nil_or_target(e, super_target))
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

/// Rails' `rescue_with_handler` over handlers some of which an environment condition leaves undeclared: the
/// exception, then each `cause`, until one an active handler names (the last declared first), and that handler with it:
///
/// ```ruby
/// rescue Exception => __unhandled
///   __rescued = __unhandled
///   until __rescued.nil? || (<B active> && __rescued.is_a?(B)) || __rescued.is_a?(A)
///     __rescued = __rescued.cause
///   end
///   if <B active> && __rescued.is_a?(B) then <B's handler> elsif __rescued.is_a?(A) then <A's handler>
///   else raise __unhandled
///   end
/// ```
fn handler_search_clause(rescues: &[RescueHandler], exc: &Symbol) -> RescueClause {
    let unhandled = "__unhandled";
    let rescued = || var_ref(exc.as_str());
    let or = |left: Expr, right: Expr| syn(ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, surface: Default::default(), left, right });
    let and = |left: Expr, right: Expr| syn(ExprNode::BoolOp { op: crate::expr::BoolOpKind::And, surface: Default::default(), left, right });
    let names = |h: &RescueHandler| {
        let mut tests = h.classes.iter().map(|class| syn(ExprNode::Send {
            recv: Some(rescued()),
            method: Symbol::from("is_a?"),
            args: vec![class.clone()],
            block: None,
            parenthesized: true,
        }));
        let first = tests.next().expect("a rescue_from names at least one class");
        let named = tests.fold(first, or);
        // Not the class first: an undeclared handler's class may not exist in this environment, so it is not read.
        match &h.active {
            Some(active) => and(active.clone(), named),
            None => named,
        }
    };
    let assign_rescued = |value: Expr| syn(ExprNode::Assign { target: crate::expr::LValue::Var { id: VarId(0), name: exc.clone() }, value });
    let nil_check = syn(ExprNode::Send { recv: Some(rescued()), method: Symbol::from("nil?"), args: vec![], block: None, parenthesized: false });
    let any_active = rescues.iter().map(names).fold(nil_check, or);
    let walk = syn(ExprNode::While {
        cond: any_active,
        body: assign_rescued(syn(ExprNode::Send { recv: Some(rescued()), method: Symbol::from("cause"), args: vec![], block: None, parenthesized: false })),
        until_form: true,
    });
    let reraise = syn(ExprNode::Send { recv: None, method: Symbol::from("raise"), args: vec![var_ref(unhandled)], block: None, parenthesized: false });
    let dispatch = rescues.iter().fold(reraise, |else_branch, h| syn(ExprNode::If { cond: names(h), then_branch: h.body.clone(), else_branch }));
    // Not the handlers' classes: a conditional one is not read where it is undeclared, so the clause takes what Rails'
    // `process_action` takes, every `Exception`, and re-raises what no active handler names.
    RescueClause {
        classes: vec![syn(ExprNode::Const { path: vec![Symbol::from("Exception")] })],
        binding: Some(Symbol::from(unhandled)),
        body: syn(ExprNode::Seq { exprs: vec![assign_rescued(var_ref(unhandled)), walk, dispatch] }),
    }
}

/// `target do … end`: an around filter's call, `body` the block it
/// yields to.
fn around_call(f: &Filter, body: Expr) -> Expr {
    syn(ExprNode::Send {
        recv: None,
        method: Symbol::from(method_name_for_action(f.target.as_str())),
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
/// would leave the dispatcher from inside it. With `marks` it says so in
/// [`HALTED`], for the after filters outside the block.
fn halts_as_branches(stmts: Vec<Expr>, marks: bool) -> Expr {
    let mut out: Vec<Expr> = Vec::new();
    let mut rest = stmts.into_iter();
    while let Some(stmt) = rest.next() {
        if is_halt_if_performed(&stmt) {
            let ExprNode::If { cond, .. } = *stmt.node else { unreachable!() };
            out.push(syn(ExprNode::If {
                cond,
                then_branch: if marks { set_halted(true) } else { empty_seq() },
                else_branch: halts_as_branches(rest.collect(), marks),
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

/// The dispatcher's local that a chain halted inside an around's block
/// sets.
const HALTED: &str = "__halted";

fn set_halted(value: bool) -> Expr {
    syn(ExprNode::Assign {
        target: LValue::Var { id: VarId(0), name: Symbol::from(HALTED) },
        value: syn(ExprNode::Lit { value: Literal::Bool { value } }),
    })
}

/// `afters`, given in the order they were registered, in the order Rails
/// runs them: the last one first (`callbacks.rb`: "then runs the after
/// callbacks in reverse order").
fn push_afters(stmts: &mut Vec<Expr>, afters: Vec<Expr>, unless_halted: bool) {
    let afters = afters.into_iter().rev();
    if unless_halted && afters.len() > 0 {
        stmts.push(syn(ExprNode::If {
            cond: var_ref(HALTED),
            then_branch: empty_seq(),
            else_branch: syn(ExprNode::Seq { exprs: afters.collect() }),
        }));
    } else {
        stmts.extend(afters);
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

/// What a filter's `only:`/`except:` tests: the dispatcher's action parameter, or the request's `action_name`.
#[derive(Clone, Copy)]
enum Selector<'a> {
    Param(&'a str),
    /// Behind a user `process_action` hook, the parameter is the action the hook handed to `super`; Rails selects
    /// filters by `action_name`, which stays on the routed action, so a hook's `super(:show)` cannot skip
    /// `before_action :authenticate, only: :index`.
    ActionName,
}

/// `set_X if [:a, :b, ...].include?(action_name)` — or unconditionally
/// (no filter `only:` / `except:`) just `set_X`. `param` names the
/// dispatcher parameter that holds the action Symbol.
fn filter_dispatch_stmt(f: &Filter, sel: Selector<'_>) -> Expr {
    let target_call = syn(ExprNode::Send {
        recv: None,
        method: Symbol::from(method_name_for_action(f.target.as_str())),
        args: vec![],
        block: None,
        parenthesized: false,
    });
    match filter_cond(f, sel) {
        Some(cond) => syn(ExprNode::If {
            cond,
            then_branch: target_call,
            else_branch: empty_seq(),
        }),
        None => target_call,
    }
}

/// The guard a filter runs under, `None` when it always runs.
fn filter_cond(f: &Filter, sel: Selector<'_>) -> Option<Expr> {
    cond_from_guards(
        &f.only,
        &f.except,
        &f.if_cond,
        &f.unless_cond,
        &f.if_cond_expr,
        &f.unless_cond_expr,
        sel,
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
    sel: Selector<'_>,
) -> Option<Expr> {
    let mut conds: Vec<Expr> = Vec::new();
    if !(only.is_empty() && except.is_empty()) {
        conds.push(include_check(only, except, sel));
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
    if let Some(name) = if_cond {
        conds.push(predicate(name));
    }
    // `request.format.<pred>?` in these exprs is rewritten once over
    // the finished `process_action` body in `synthesize_process_action`
    // (same helper action bodies get via `lower_action_body`). Do not
    // re-apply here — that would special-case only the guard combiner
    // and leave block-form filter / rescue bodies still raw.
    if let Some(c) = if_cond_expr {
        conds.push(c.clone());
    }
    if let Some(name) = unless_cond {
        conds.push(negate(predicate(name)));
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

fn negate(e: Expr) -> Expr {
    match &*e.node {
        // Not `!(a || b)`: the typed targets emit an `||` as a nil default, which drops its right side.
        ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, left, right, .. } => syn(ExprNode::BoolOp {
            op: crate::expr::BoolOpKind::And,
            surface: crate::expr::BoolOpSurface::Symbol,
            left: negate(left.clone()),
            right: negate(right.clone()),
        }),
        ExprNode::Send { recv: Some(inner), method, args, block: None, .. } if method.as_str() == "!" && args.is_empty() => {
            inner.clone()
        }
        _ => syn(ExprNode::Send {
            recv: Some(e),
            method: Symbol::from("!"),
            args: vec![],
            block: None,
            parenthesized: false,
        }),
    }
}

/// `[:a, :b].include?(action_name)` — or for `except:`,
/// `![:a, :b].include?(action_name)` (we pass the list through `not`
/// upstream; this helper just builds the include? form).
fn include_check(only: &[Symbol], except: &[Symbol], sel: Selector<'_>) -> Expr {
    let (syms, negate) = if !only.is_empty() {
        (only, false)
    } else {
        (except, true)
    };
    let (elements, subject) = match sel {
        Selector::Param(param) => (syms.iter().map(|s| sym_lit(s.as_str())).collect(), var_ref(param)),
        Selector::ActionName => (
            syms.iter().map(|s| syn(ExprNode::Lit { value: Literal::Str { value: s.as_str().to_string() } })).collect(),
            // `self.` so a block filter's local `action_name` in the same dispatcher does not answer for the reader.
            syn(ExprNode::Send {
                recv: Some(syn(ExprNode::SelfRef)),
                method: Symbol::from("action_name"),
                args: vec![],
                block: None,
                parenthesized: false,
            }),
        ),
    };
    let array = syn(ExprNode::Array { elements, style: ArrayStyle::Brackets });
    let include = syn(ExprNode::Send {
        recv: Some(array),
        method: Symbol::from("include?"),
        args: vec![subject],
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

fn chain_mentions_csp(chain: &[PreambleStmt]) -> bool {
    chain.iter().any(|stmt| match stmt {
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
