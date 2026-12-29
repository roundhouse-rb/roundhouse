//! Action-body normalization — the pre-emit pipeline that reshapes
//! an action's body `Expr` so every target emitter can walk it
//! without per-target special cases:
//!
//!   1. Inline applicable `before_action` callback bodies
//!      (`actions::resolve_before_actions`).
//!   2. Flatten `respond_to { format.html {…} format.json {…} }` into
//!      an `if request_format == :json; …; else …; end` dispatch
//!      (when both branches use the `render :sym` shape); fall back
//!      to html-only when either branch has a more complex shape
//!      (`unwrap_respond_to`).
//!   3. Append a synthetic `render :<action>` when the body has no
//!      explicit response terminal (`synthesize_implicit_render`).
//!
//! Per-target ivar/params rewrites run AFTER this pipeline.

use crate::diagnostic::{Diagnostic, DiagnosticKind};
use crate::dialect::Controller;
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::Symbol;
use crate::span::Span;

use super::actions::resolve_before_actions;
use super::util::{is_format_binding, unwrap_lambda};

/// Flatten every `respond_to do |format| ... end` block in `expr`
/// into just its HTML branch — the legacy behavior used by the
/// per-target paths (`normalize_action_body`) that don't yet know
/// how to emit the format dispatch. Group 1 emitters (Ruby /
/// Crystal / TS, via `lower_controllers_with_arel_and_views`) call
/// `unwrap_respond_to_with_format_dispatch` instead, which
/// preserves the json branch as a `request_format == :json`
/// conditional.
pub fn unwrap_respond_to(expr: &Expr) -> Expr {
    unwrap_respond_to_inner(expr, /*with_format_dispatch=*/ false, FormatBreadth::NARROW, ActionFormats::NONE)
}

/// What the lowering knows about the action a `respond_to` belongs to,
/// for the arms that name no body of their own: a bare
/// `format.turbo_stream` renders THE ACTION's `<action>.turbo_stream`
/// template, so the flattener has to know which action it is flattening
/// and whether that template exists. `NONE` is the answer for a body
/// that is not a public action (a filter, a helper, a rescue handler):
/// Rails resolves the implicit template of the action being PROCESSED,
/// which no static name reaches from there.
#[derive(Clone, Copy, Debug)]
pub struct ActionFormats<'a> {
    /// The public action's name.
    pub action: Option<&'a str>,
    /// The non-html formats the action has a template for, as
    /// `controller_to_library` scans them: `json`, `turbo_stream`, `js`.
    pub variants: &'a [&'a str],
    /// The action has an html template. A bare `format.html` then renders
    /// it explicitly: the implicit render behind the arm chain negotiates
    /// over every template that exists, and would pick the turbo_stream one
    /// for an `Accept` that lists it first, whichever arm ran.
    pub html_template: bool,
}

impl ActionFormats<'static> {
    pub const NONE: Self = Self { action: None, variants: &[], html_template: false };
}

/// Which non-html `respond_to` arms an emit path can carry. The two
/// widenings are independent because they cost different things:
///
/// `json_any` preserves `format.json` branches of ANY shape — inline
/// `render json: <expr>` normalizes downstream to an
/// `ActionController::JsonRender.encode` body render, and JsonRender
/// is a CRuby-overlay module (`respond_to?`-dispatching, heterogeneous
/// containers) that the AOT compile cannot type. CRuby/JRuby only.
/// With it off, the pre-existing narrow rule still admits the simple
/// `render :sym` json arms, which route to an emitted `<sym>_json`
/// view and need no encoder.
///
/// `rss` preserves `format.rss` branches under a `request_format ==
/// :rss` arm (lobsters' /rss feed). Everything such an arm reaches is
/// already on every ruby-family tree — the emitted `Views::<X>.rss`
/// template and the shared `Rails.cache.fetch_str` — so the spinel
/// tree carries this one too. Without it the route-pinned rss entries
/// fall through to the html arm and the feed serves the HTML page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FormatBreadth {
    pub json_any: bool,
    pub rss: bool,
    /// The tree raises `ActionController::ParameterMissing` from
    /// `params.expect` / `params.require` and its dispatcher answers an
    /// unrescued one with 400, as Rails does. Ruby family only: the
    /// strict targets have no exception control flow and hand-written
    /// `Params` primitives, so a missing resource reads as `{}` there
    /// (ledgered in docs/pipeline/runtime.md).
    pub raises_param_missing: bool,
    /// The tree wraps a JSON request body under the controller's model
    /// name, as Rails' ParamsWrapper does (`Params.wrap`, and the body
    /// params the ruby-family dispatchers hand the request). The strict
    /// targets read no JSON body (Rust, Python) or no body params apart
    /// (TypeScript), so they do not.
    pub wraps_json_params: bool,
    /// The tree carries `ActionController::Base#negotiate_format` and its
    /// dispatcher answers `ActionController::UnknownFormat` with 406, as
    /// Rails does. A `respond_to` then lowers to Rails' own selection
    /// rule (the registered arms, tested in source order against the
    /// request's Accept list) instead of a path-suffix sniff with an
    /// html default, `format.turbo_stream` joins the arms it can carry,
    /// and an arm the tree cannot run is an ERROR rather than a dropped
    /// warning. Ruby family only: the other trees have no negotiation in
    /// their runtimes and keep the legacy `request_format` dispatch.
    pub negotiates: bool,
}

impl FormatBreadth {
    /// html only (plus the simple-`render :sym` json arms) — the emit
    /// paths that don't recognize `request_format` at all.
    pub const NARROW: Self = Self {
        json_any: false,
        rss: false,
        raises_param_missing: false,
        wraps_json_params: false,
        negotiates: false,
    };
    /// The spinel/AOT tree: rss dispatch, no JsonRender.
    pub const RSS_ONLY: Self =
        Self { json_any: false, rss: true, raises_param_missing: true, wraps_json_params: true, negotiates: true };
    /// The CRuby/JRuby trees, whose overlay answers the full surface.
    pub const FULL: Self =
        Self { json_any: true, rss: true, raises_param_missing: true, wraps_json_params: true, negotiates: true };
}

/// Format-dispatching variant of `unwrap_respond_to`.
///
/// When both the html and json branches use the simple `render :sym`
/// shape, the respond_to becomes an `if request_format == :json` /
/// `else` dispatch with the json branch's render carrying a `format:
/// :json` kwarg (consumed downstream by `rewrite_render_to_views` to
/// route to the `<sym>_json` view and tag `content_type:
/// "application/json"`). For all other json-branch shapes — inline
/// `render json: <expr>`, `head :no_content`, redirects in error
/// branches — we fall back to html-only flattening so the HTTP-HTML
/// paths every emitter targets stay lossless.
///
/// `breadth` widens the dispatch, one format at a time, because the
/// two widenings have different runtime costs (see `FormatBreadth`).
/// A fully-narrow breadth keeps the legacy behavior so an emit that
/// asks for nothing stays byte-identical.
///
/// Handles both scaffold shapes:
///   - Simple:    `respond_to { format.html { a }; format.json { b } }` → `if c; b' else a end`
///   - Branched:  `respond_to { if c; format.html { a1 }; format.json { b1 }
///                              else;  format.html { a2 }; format.json { b2 } end }`
///                 → `if c; <a1+b1 dispatch> else <a2+b2 dispatch> end`
///
/// Walks recursively — nested `respond_to` calls (rare) flatten
/// bottom-up, and non-respond_to sub-expressions pass through their
/// structural variants so anything already at the top level is
/// preserved.
pub fn unwrap_respond_to_with_format_dispatch(expr: &Expr, breadth: FormatBreadth) -> Expr {
    with_action_locals(expr, || unwrap_respond_to_inner(expr, /*with_format_dispatch=*/ true, breadth, ActionFormats::NONE))
}

/// Runs `f` with `ACTION_LOCALS` filled as its statements are walked in order.
fn with_action_locals(_body: &Expr, f: impl FnOnce() -> Expr) -> Expr {
    let saved = ACTION_LOCALS.with(|l| l.replace(Vec::new()));
    let out = f();
    ACTION_LOCALS.with(|l| l.replace(saved));
    out
}

/// `unwrap_respond_to_with_format_dispatch` for a body that is a public
/// action, so its bare format arms can name the action's templates.
pub fn unwrap_respond_to_for_action(
    expr: &Expr,
    breadth: FormatBreadth,
    ctx: ActionFormats<'_>,
) -> Expr {
    if breadth.negotiates {
        report_request_format_assignments(expr);
    }
    with_action_locals(expr, || unwrap_respond_to_inner(expr, /*with_format_dispatch=*/ true, breadth, ctx))
}

thread_local! {
    /// The locals the action being lowered assigns outside any block: a transaction block's write to one is already
    /// the action's, and hoisting it would reset the value it held.
    static ACTION_LOCALS: std::cell::RefCell<Vec<Symbol>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// `request.format = <a value the source does not name>` in an action. A
/// Symbol written there is `pin_request_format`
/// (`rewrites::rewrite_request_format`); another value may be a String, a
/// `Mime::Type` or nil, which that does not read. An error at compile time.
fn report_request_format_assignments(expr: &Expr) {
    fn is_request(e: &Expr) -> bool {
        matches!(&*e.node, ExprNode::Send { recv: None, method, args, .. }
            if method.as_str() == "request" && args.is_empty())
    }
    fn walk(e: &Expr) {
        let named = |value: &Expr| matches!(&*value.node, ExprNode::Lit { value: Literal::Sym { .. } });
        let hit = match &*e.node {
            ExprNode::Assign { target: LValue::Attr { recv, name }, value } => {
                name.as_str() == "format" && is_request(recv) && !named(value)
            }
            ExprNode::Send { recv: Some(recv), method, args, .. } => {
                method.as_str() == "format=" && is_request(recv) && !args.first().is_some_and(named)
            }
            _ => false,
        };
        if hit {
            report_respond_to_error(
                "request.format=",
                e.span,
                "not modeled",
                "`request.format = …` cannot be lowered: only a Symbol written there names the \
                 format that a later `respond_to` is to choose"
                    .to_string(),
            );
        }
        e.node.for_each_child(&mut |c| walk(c));
    }
    walk(expr);
}

/// `respond_to do |wants| wants.html … end`: the arms are recognised by
/// the binding being named `format`, so a block that names it otherwise
/// has the name rewritten to `format` before anything reads the arms.
/// Why the respond_to block parameter cannot be renamed to `format`, if
/// it cannot: the block writes to the parameter (`f = "x"`). Renamed, that
/// write would land on the action's own `format` local, if it has one,
/// where Rails rebinds only the block's parameter. Reads of a `format`
/// local are safe: the arms are flattened into the negotiated dispatch, so
/// no binding named `format` is left to shadow it (`shadow_local`).
fn rename_conflict(block: &Expr) -> Option<&'static str> {
    let ExprNode::Lambda { params, body, .. } = &*block.node else { return None };
    if params.first().is_some_and(|p| p.as_str() == "format") {
        return None;
    }
    let from = params.first().cloned();
    fn scan(e: &Expr, from: &Option<Symbol>, found: &mut Option<&'static str>) {
        if found.is_some() {
            return;
        }
        if let ExprNode::Assign { target: LValue::Var { name, .. }, .. }
        | ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } = &*e.node
        {
            if from.as_ref() == Some(name) {
                *found = Some("assigns to its own parameter");
                return;
            }
        }
        e.node.for_each_child(&mut |c| scan(c, from, found));
    }
    let mut found = None;
    scan(body, &from, &mut found);
    found
}

fn rename_format_binding(block: &Expr) -> Expr {
    let ExprNode::Lambda { params, .. } = &*block.node else { return block.clone() };
    // `respond_to do _1.html … end` / `do it.html … end`: no declared
    // parameter, the implicit one is read as `_1` or `it`.
    let implicit = params.is_empty();
    let from = match params.first() {
        Some(first) if first.as_str() == "format" => return block.clone(),
        Some(first) => first.clone(),
        None => Symbol::from(""),
    };
    // The binding as the arm calls read it: `f` / `wants`, or the implicit
    // `_1` / `it` (a bare send, no receiver, no arguments).
    fn is_binding(e: &Expr, from: &Symbol, implicit: bool) -> bool {
        match &*e.node {
            ExprNode::Var { name, .. } => {
                if implicit { matches!(name.as_str(), "_1" | "it") } else { name == from }
            }
            ExprNode::Send { recv: None, method, args, block, .. } => {
                implicit && args.is_empty() && block.is_none() && matches!(method.as_str(), "_1" | "it")
            }
            _ => false,
        }
    }
    fn rename(e: &mut Expr) {
        *e.node = ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from("format") };
    }
    // Only the arm calls (`f.html { … }`) and their bodies are rewritten.
    // A block nested inside an arm that declares the same name (`rows.map
    // { |f| f.id }`) or, in the implicit form, any nested block (its own
    // `it` / `_1` is not ours) keeps its binding.
    fn walk(e: &mut Expr, from: &Symbol, implicit: bool) {
        if let ExprNode::Lambda { params, rest_param, extra_params, block_param, .. } = &*e.node {
            // Any binding the nested block declares: positional, `*rest`,
            // optional / keyword / `**kwrest`, or `&blk`.
            let rebinds = params.contains(from)
                || rest_param.as_ref() == Some(from)
                || block_param.as_ref() == Some(from)
                || extra_params.iter().any(|p| &p.name == from);
            if implicit || rebinds {
                return;
            }
        }
        if is_binding(e, from, implicit) {
            rename(e);
            return;
        }
        let arm_call = matches!(&*e.node, ExprNode::Send { recv: Some(r), .. } if is_binding(r, from, implicit));
        if arm_call {
            if let ExprNode::Send { recv: Some(r), args, block, .. } = &mut *e.node {
                rename(r);
                for a in args.iter_mut() {
                    walk(a, from, implicit);
                }
                if let Some(blk) = block {
                    // The arm's own block: its body, not the Lambda node.
                    if let ExprNode::Lambda { body, .. } = &mut *blk.node {
                        walk(body, from, implicit);
                    } else {
                        walk(blk, from, implicit);
                    }
                }
            }
            return;
        }
        e.node.for_each_child_mut(&mut |c| walk(c, from, implicit));
    }
    let mut copy = block.clone();
    if let ExprNode::Lambda { params, body, .. } = &mut *copy.node {
        walk(body, &from, implicit);
        if !implicit {
            params[0] = Symbol::from("format");
        }
    }
    copy
}

fn unwrap_respond_to_inner(
    expr: &Expr,
    with_format_dispatch: bool,
    breadth: FormatBreadth,
    ctx: ActionFormats<'_>,
) -> Expr {
    let mut out = expr.clone();
    unwrap_respond_to_in_place(&mut out, with_format_dispatch, breadth, ctx);
    out
}

fn unwrap_respond_to_in_place(
    expr: &mut Expr,
    with_format_dispatch: bool,
    breadth: FormatBreadth,
    ctx: ActionFormats<'_>,
) {
    // Top-level `respond_to` with a block — replace the whole Send
    // with its flattened body. This short-circuits the structural
    // recursion so we don't re-enter the respond_to's Send/Lambda
    // children via the generic path.
    if let ExprNode::Send { recv: None, method, block: Some(block), .. } = &*expr.node {
        if method.as_str() == "respond_to" {
            if let Some(reason) = rename_conflict(block) {
                report_respond_to_error(
                    "respond_to",
                    expr.span,
                    "block parameter cannot be renamed",
                    format!(
                        "a `respond_to` block whose parameter is not named `format` {reason}; \
                         the lowering reads the arms through `format`, and renamed, that \
                         write would land on the action's own `format` local"
                    ),
                );
                return;
            }
            let renamed = rename_format_binding(block);
            let lambda_body = unwrap_lambda(&renamed);
            *expr = if with_format_dispatch && breadth.negotiates {
                flatten_negotiated(lambda_body, breadth, ctx)
            } else {
                flatten_respond_to_body(lambda_body, with_format_dispatch, breadth, ctx)
            };
            return;
        }
    }
    let mut walk = |e: &mut Expr| unwrap_respond_to_in_place(e, with_format_dispatch, breadth, ctx);
    match &mut *expr.node {
        // In source order, each statement adding the locals it assigns: a later `respond_to` sees them as the
        // action's, an earlier one does not (Ruby binds a local from its first assignment on).
        ExprNode::Seq { exprs } => {
            for e in exprs.iter_mut() {
                let mut assigned = Vec::new();
                collect_assigned(e, &mut assigned);
                walk(e);
                ACTION_LOCALS.with(|l| l.borrow_mut().extend(assigned));
            }
        }
        // The condition runs, and binds what it assigns, before either branch.
        ExprNode::If { cond, then_branch, else_branch } => {
            let mut assigned = Vec::new();
            collect_assigned(cond, &mut assigned);
            walk(cond);
            ACTION_LOCALS.with(|l| l.borrow_mut().extend(assigned));
            walk(then_branch);
            walk(else_branch);
        }
        // A block's own assignments are its locals, not the action's.
        ExprNode::Lambda { body, .. } => {
            let saved = ACTION_LOCALS.with(|l| l.borrow().clone());
            walk(body);
            ACTION_LOCALS.with(|l| l.replace(saved));
        }
        _ => expr.node.for_each_child_mut(&mut walk),
    }
}

/// Flatten the immediate body of a `respond_to` block. Recognized
/// shapes at this level are `Seq` (the `format.html/.json` pair) and
/// `If` (conditional branching to different format pairs); anything
/// else is handled via `flatten_format_pair_or_drop` directly.
///
/// `with_format_dispatch=false` keeps just the html branch (legacy
/// behavior, used by Group 2 emit paths). `true` emits the
/// `if request_format == :json; …; else; …; end` shape.
fn flatten_respond_to_body(
    body: &Expr,
    with_format_dispatch: bool,
    breadth: FormatBreadth,
    ctx: ActionFormats<'_>,
) -> Expr {
    let recurse_outer = |e: &Expr| unwrap_respond_to_inner(e, with_format_dispatch, breadth, ctx);
    match &*body.node {
        ExprNode::Seq { exprs } => {
            let mut html: Option<Expr> = None;
            let mut json: Option<Expr> = None;
            let mut rss: Option<Expr> = None;
            let mut other: Vec<Expr> = Vec::new();
            for e in exprs {
                match classify_format_stmt(e) {
                    Some((fmt, branch_body)) if fmt.as_str() == "html" => {
                        html = Some(recurse_outer(&branch_body));
                    }
                    // `format.any` answers every format no earlier arm
                    // claimed — for the dispatch that is the html
                    // fallback, unless an explicit `format.html` has it.
                    Some((fmt, branch_body)) if fmt.as_str() == "any" => {
                        if html.is_none() {
                            html = Some(recurse_outer(&branch_body));
                        }
                    }
                    Some((fmt, branch_body)) if fmt.as_str() == "json" => {
                        // Narrow mode preserves only simple `render :sym
                        // [, kwargs]` shapes — others fall through and
                        // effectively drop (the html branch alone covers
                        // the response). Breadth mode (CRuby) keeps ANY
                        // body: inline `render json: <expr>` normalizes
                        // downstream. Group 2 emit doesn't carry the
                        // dispatch (its emitters don't recognize
                        // `request_format`), so we drop unconditionally
                        // when `with_format_dispatch=false`.
                        match json_arm_drop_reason(&branch_body, with_format_dispatch, breadth) {
                            None => json = Some(recurse_outer(&branch_body)),
                            Some(reason) => report_dropped_format_arm("json", e.span, reason),
                        }
                    }
                    Some((fmt, branch_body)) if fmt.as_str() == "rss" => {
                        if breadth.rss {
                            rss = Some(mark_render_format(&recurse_outer(&branch_body), "rss"));
                        } else {
                            report_dropped_format_arm(
                                "rss",
                                e.span,
                                "this tree does not carry the rss dispatch",
                            );
                        }
                    }
                    // Unknown format (e.g. format.xml) — no lowering
                    // models it, so it drops. Ledgered so the gap is
                    // visible rather than inferred from a parity diff.
                    Some((fmt, _)) => {
                        report_dropped_format_arm(fmt.as_str(), e.span, "format not modeled")
                    }
                    None => other.push(recurse_outer(e)),
                }
            }
            build_format_dispatch(html, json, rss, other, body.span)
        }
        ExprNode::If { cond, then_branch, else_branch } => Expr::new(
            body.span,
            ExprNode::If {
                cond: recurse_outer(cond),
                then_branch: flatten_respond_to_body(then_branch, with_format_dispatch, breadth, ctx),
                else_branch: flatten_respond_to_body(else_branch, with_format_dispatch, breadth, ctx),
            },
        ),
        // A single expression at respond_to-body scope — either a
        // lone `format.html`/`format.json`, or some unrelated shape
        // the pass leaves to the generic walker.
        _ => match classify_format_stmt(body) {
            Some((fmt, branch_body)) if matches!(fmt.as_str(), "html" | "any") => {
                recurse_outer(&branch_body)
            }
            Some((fmt, branch_body))
                if fmt.as_str() == "json"
                    && json_arm_drop_reason(&branch_body, with_format_dispatch, breadth).is_none() =>
            {
                build_format_dispatch(
                    None,
                    Some(recurse_outer(&branch_body)),
                    None,
                    Vec::new(),
                    body.span,
                )
            }
            Some((fmt, branch_body)) if fmt.as_str() == "rss" && breadth.rss => {
                build_format_dispatch(
                    None,
                    None,
                    Some(mark_render_format(&recurse_outer(&branch_body), "rss")),
                    Vec::new(),
                    body.span,
                )
            }
            // Lone arm that survived none of the gates above. Same
            // ledger as the Seq path — a `respond_to` whose only arm is
            // json/rss/xml drops to an empty body, which is the most
            // silent shape of all.
            Some((fmt, branch_body)) => {
                let reason = if fmt.as_str() == "json" {
                    json_arm_drop_reason(&branch_body, with_format_dispatch, breadth)
                        .unwrap_or("dropped")
                } else if fmt.as_str() == "rss" {
                    "this tree does not carry the rss dispatch"
                } else {
                    "format not modeled"
                };
                report_dropped_format_arm(fmt.as_str(), body.span, reason);
                Expr::new(body.span, ExprNode::Seq { exprs: vec![] })
            }
            None => recurse_outer(body),
        },
    }
}

/// `respond_to` on a tree that negotiates (`FormatBreadth::negotiates`).
///
/// Rails does not branch on the path suffix with an html default. It
/// registers the arms in source order, then `negotiate_mime`s them
/// against the request's format list (a pinned `.json` / route format,
/// else the parsed `Accept` header, else html): the first requested
/// format that has an arm wins, a bare `*/*` takes the FIRST arm, and a
/// request no arm answers raises `ActionController::UnknownFormat`
/// (406). Measured against actionpack 8.1.3.1 + turbo-rails 2.0.23 in
/// `tests/turbo_stream_respond_to.rs`. So the flattened shape is
///
/// ```ruby
/// if negotiate_format(["html", "turbo_stream"]) == "turbo_stream"
///   <turbo_stream arm>
/// elsif negotiate_format(["html", "turbo_stream"]) == "html"
///   <html arm>
/// else
///   raise ActionController::UnknownFormat
/// end
/// ```
///
/// with `negotiate_format` the runtime's (runtime/ruby/action_controller
/// /base.rb). An arm this tree cannot run is a LOWERING ERROR — never a
/// warning that drops it. A dropped arm answers the html branch to a
/// request that asked for something else, with the strict gate green.
fn flatten_negotiated(body: &Expr, breadth: FormatBreadth, ctx: ActionFormats<'_>) -> Expr {
    if needs_registration_log(body) {
        return flatten_registered(body, breadth, ctx);
    }
    let recurse_outer = |e: &Expr| unwrap_respond_to_inner(e, true, breadth, ctx);
    match &*body.node {
        ExprNode::Seq { exprs } => {
            let mut arms: Vec<NegotiatedArm> = Vec::new();
            let mut other: Vec<Expr> = Vec::new();
            let mut branched = false;
            let direct_arms = exprs.iter().any(|e| {
                matches!(
                    classify_negotiated_stmt(e, true),
                    NegotiatedStmt::Arm(..) | NegotiatedStmt::Arms(..) | NegotiatedStmt::Dynamic(..)
                )
            });
            for e in exprs {
                match classify_negotiated_stmt(e, false) {
                    NegotiatedStmt::Arm(fmt, arm_body) => {
                        register_arm(&mut arms, fmt.as_str(), arm_body, e.span)
                    }
                    NegotiatedStmt::Arms(fmts, arm_body) => {
                        for fmt in fmts {
                            register_arm(&mut arms, fmt.as_str(), arm_body.clone(), e.span)
                        }
                    }
                    NegotiatedStmt::Dynamic(list, arm_body) => {
                        register_dynamic_arm(&mut arms, recurse_outer(&list), arm_body, e.span)
                    }
                    NegotiatedStmt::Refused => {}
                    NegotiatedStmt::Other => other.push(recurse_outer(e)),
                    // `if c; format.html …; else; format.html …; end` after
                    // other statements: Rails registers whichever branch
                    // ran, so the branch is its own negotiation, exactly as
                    // when the `if` is the whole block.
                    NegotiatedStmt::Branches(_) if !direct_arms => {
                        branched = true;
                        other.push(flatten_negotiated(e, breadth, ctx))
                    }
                    NegotiatedStmt::Branches(true) => report_respond_to_error(
                        "format.<arm>",
                        e.span,
                        "arms in a branch beside direct arms",
                        "a `respond_to` block that registers arms inside an if/else AND directly \
                         cannot be lowered: the lowering negotiates one arm set per branch"
                            .to_string(),
                    ),
                    NegotiatedStmt::Branches(false) => report_respond_to_error(
                        "format.<arm>",
                        e.span,
                        "not a direct arm",
                        "a `respond_to` arm registered conditionally (`format.json { … } if cond`) \
                         beside direct arms cannot be lowered; arms must be direct statements of \
                         the block"
                            .to_string(),
                    ),
                }
            }
            // A path that registers no arm at all (`if ok; format.html …;
            // end` with no else, an else that only `head`s) ends in
            // UnknownFormat: the collector is empty, so Rails raises after
            // whatever the path ran.
            if arms.is_empty() && !branched {
                other.push(raise_unknown_format(body.span));
            }
            build_negotiated_dispatch(arms, other, body.span, breadth, ctx)
        }
        ExprNode::If { cond, then_branch, else_branch } => Expr::new(
            body.span,
            ExprNode::If {
                cond: recurse_outer(cond),
                then_branch: flatten_negotiated(then_branch, breadth, ctx),
                else_branch: flatten_negotiated(else_branch, breadth, ctx),
            },
        ),
        _ => match classify_negotiated_stmt(body, false) {
            NegotiatedStmt::Arm(fmt, arm_body) => {
                let mut arms = Vec::new();
                register_arm(&mut arms, fmt.as_str(), arm_body, body.span);
                build_negotiated_dispatch(arms, Vec::new(), body.span, breadth, ctx)
            }
            NegotiatedStmt::Arms(fmts, arm_body) => {
                let mut arms = Vec::new();
                for fmt in fmts {
                    register_arm(&mut arms, fmt.as_str(), arm_body.clone(), body.span);
                }
                build_negotiated_dispatch(arms, Vec::new(), body.span, breadth, ctx)
            }
            NegotiatedStmt::Dynamic(list, arm_body) => {
                let mut arms = Vec::new();
                register_dynamic_arm(&mut arms, recurse_outer(&list), arm_body, body.span);
                build_negotiated_dispatch(arms, Vec::new(), body.span, breadth, ctx)
            }
            NegotiatedStmt::Refused | NegotiatedStmt::Branches(_) => {
                Expr::new(body.span, ExprNode::Seq { exprs: vec![] })
            }
            NegotiatedStmt::Other => Expr::new(
                body.span,
                ExprNode::Seq { exprs: vec![recurse_outer(body), raise_unknown_format(body.span)] },
            ),
        },
    }
}

/// True when an arm sits where the static flattening cannot see which
/// arms a path registers: inside a block (`Model.transaction do`, a loop),
/// a `rescue`, a modifier `if`, or an `if` beside direct arms.
fn needs_registration_log(body: &Expr) -> bool {
    fn stmt_needs(e: &Expr, beside_direct: bool) -> bool {
        if is_arm_call(e) || !mentions_format_binding(e) {
            return false;
        }
        match &*e.node {
            ExprNode::If { cond, then_branch, else_branch } => {
                beside_direct
                    || mentions_format_binding(cond)
                    || needs_registration_log(then_branch)
                    || needs_registration_log(else_branch)
            }
            _ => true,
        }
    }
    match &*body.node {
        ExprNode::Seq { exprs } => {
            let direct = exprs.iter().any(is_arm_call);
            // Two statements that each register only on some paths: which arms a request ends with is their union.
            let partial = exprs.iter().filter(|e| !is_arm_call(e) && mentions_format_binding(e)).count();
            (!direct && partial > 1) || exprs.iter().any(|e| stmt_needs(e, direct))
        }
        _ => stmt_needs(body, false),
    }
}

fn is_arm_call(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Send { recv: Some(recv), .. } if is_format_binding(recv))
}

const REGISTERED_ARMS: &str = "__rh_respond_arms";

/// `respond_to` whose arms are registered from inside other code, as Rails
/// registers them: the block runs to its end (a transaction commits, a
/// rescue recovers), each `format.<x>` it reaches records its site in
/// order, and only then is one arm chosen and run.
///
/// ```ruby
/// __rh_respond_arms = []
/// Model.transaction do
///   __rh_respond_arms << 0   # format.html { … }
///   __rh_respond_arms << 1   # format.json { … }
/// end
/// case negotiate_registered(__rh_respond_arms, ["html", "json"])
/// when 0 then <html arm> when 1 then <json arm> else raise UnknownFormat
/// ```
///
/// The site list, not a static order, because which arms register and in
/// what order is only known when the block has run (`Collector#custom`
/// keeps a mime's FIRST registration; `*/*` takes the first registered).
fn flatten_registered(body: &Expr, breadth: FormatBreadth, ctx: ActionFormats<'_>) -> Expr {
    let span = body.span;
    let mut sites: Vec<NegotiatedArm> = Vec::new();
    let mut logged = body.clone();
    let mut hoisted = Vec::new();
    // A name two transaction blocks assign is a local of each in Ruby; one action local would join them.
    let mut shared = Vec::new();
    transaction_assignments(body, &mut Vec::new(), &mut shared);
    log_registrations(&mut logged, &mut sites, &mut shared.clone(), &mut hoisted);
    hoisted.retain(|n| !shared.contains(n));
    let logged = unwrap_respond_to_inner(&logged, true, breadth, ctx);
    let var = || Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from(REGISTERED_ARMS) });
    let int = |n: usize| Expr::new(span, ExprNode::Lit { value: Literal::Int { value: n as i64 } });
    let str_lit = |s: &str| Expr::new(span, ExprNode::Lit { value: Literal::Str { value: s.to_string() } });
    let init = Expr::new(
        span,
        ExprNode::Assign {
            target: LValue::Var { id: crate::ident::VarId(0), name: Symbol::from(REGISTERED_ARMS) },
            value: Expr::new(span, ExprNode::Array { elements: vec![], style: crate::expr::ArrayStyle::Brackets }),
        },
    );
    let outcomes: Vec<ArmOutcome> = sites.iter().map(|a| lower_negotiated_arm(a, breadth, ctx)).collect();
    let table = || {
        Expr::new(
            span,
            ExprNode::Array {
                elements: sites.iter().map(|a| str_lit(&a.fmt)).collect(),
                style: crate::expr::ArrayStyle::Brackets,
            },
        )
    };
    let site_is = |name: &Symbol, i: usize| {
        Expr::new(
            span,
            ExprNode::Send {
                recv: Some(Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: name.clone() })),
                method: Symbol::from("=="),
                args: vec![int(i)],
                block: None,
                parenthesized: false,
            },
        )
    };
    // The arm a json arm this tree cannot encode falls back to is the html site that REGISTERED first, else the
    // first registered `format.any`, as the static dispatch falls back to `any` without an html arm.
    let html_var = Symbol::from("__rh_respond_html_arm");
    let html_sites: Vec<(usize, Expr)> = sites
        .iter()
        .zip(&outcomes)
        .enumerate()
        .filter_map(|(i, (a, o))| match o {
            ArmOutcome::Body(b) if a.fmt == "html" || a.fmt == "any" => Some((i, b.clone())),
            _ => None,
        })
        .collect();
    let html_body = (!html_sites.is_empty()).then(|| {
        let mut chain = raise_unknown_format(span);
        for (i, body) in html_sites.iter().rev() {
            chain = Expr::new(span, ExprNode::If { cond: site_is(&html_var, *i), then_branch: body.clone(), else_branch: chain });
        }
        let first_html = Expr::new(
            span,
            ExprNode::Send {
                recv: None,
                method: Symbol::from("registered_site"),
                args: vec![var(), table(), str_lit("html")],
                block: None,
                parenthesized: true,
            },
        );
        let assign = Expr::new(
            span,
            ExprNode::Assign { target: LValue::Var { id: crate::ident::VarId(0), name: html_var.clone() }, value: first_html },
        );
        let first_any = Expr::new(
            span,
            ExprNode::Send {
                recv: None,
                method: Symbol::from("registered_site"),
                args: vec![var(), table(), str_lit("any")],
                block: None,
                parenthesized: true,
            },
        );
        let html_missing = Expr::new(
            span,
            ExprNode::Send {
                recv: Some(Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: html_var.clone() })),
                method: Symbol::from("<"),
                args: vec![int(0)],
                block: None,
                parenthesized: false,
            },
        );
        let or_any = Expr::new(
            span,
            ExprNode::If {
                cond: html_missing,
                then_branch: Expr::new(
                    span,
                    ExprNode::Assign { target: LValue::Var { id: crate::ident::VarId(0), name: html_var.clone() }, value: first_any },
                ),
                else_branch: Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
            },
        );
        Expr::new(span, ExprNode::Seq { exprs: vec![assign, or_any, chain] })
    });
    let chosen = Expr::new(
        span,
        ExprNode::Send {
            recv: None,
            method: Symbol::from("negotiate_registered"),
            args: vec![var(), table()],
            block: None,
            parenthesized: true,
        },
    );
    let chosen_var = Symbol::from("__rh_respond_arm");
    let mut chain = raise_unknown_format(span);
    for (i, (site, outcome)) in sites.iter().zip(outcomes).enumerate().rev() {
        let arm_body = match outcome {
            ArmOutcome::Body(b) => b,
            ArmOutcome::Refused => continue,
            ArmOutcome::FallsBackToHtml(reason) => match &html_body {
                Some(h) => {
                    report_dropped_format_arm(&site.fmt, site.span, reason);
                    h.clone()
                }
                None => {
                    report_unrunnable_arm(&site.fmt, site.span, reason);
                    continue;
                }
            },
        };
        chain = Expr::new(span, ExprNode::If { cond: site_is(&chosen_var, i), then_branch: arm_body, else_branch: chain });
    }
    let pick = Expr::new(
        span,
        ExprNode::Assign { target: LValue::Var { id: crate::ident::VarId(0), name: chosen_var }, value: chosen },
    );
    let mut exprs: Vec<Expr> = hoisted
        .into_iter()
        .map(|name| {
            Expr::new(
                span,
                ExprNode::Assign {
                    target: LValue::Var { id: crate::ident::VarId(0), name },
                    value: Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
                },
            )
        })
        .collect();
    exprs.extend([init, logged, pick, chain]);
    Expr::new(span, ExprNode::Seq { exprs })
}

/// Replaces every arm call under `e` with `__rh_respond_arms << <site>`,
/// pushing the site. `block_locals` holds the names bound by the blocks
/// around `e`: an arm body that reads one would run after its block has
/// returned, where Ruby no longer binds it, so it is refused.
fn log_registrations(e: &mut Expr, sites: &mut Vec<NegotiatedArm>, block_locals: &mut Vec<Symbol>, hoisted: &mut Vec<Symbol>) {
    if is_arm_call(e) {
        let span = e.span;
        let push_site = |fmt: &str, body: Expr, sites: &mut Vec<NegotiatedArm>| -> Expr {
            sites.push(NegotiatedArm { fmt: fmt.to_string(), body, span, dynamic: None });
            let site = Expr::new(span, ExprNode::Lit { value: Literal::Int { value: (sites.len() - 1) as i64 } });
            Expr::new(
                span,
                ExprNode::Send {
                    recv: Some(Expr::new(
                        span,
                        ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from(REGISTERED_ARMS) },
                    )),
                    method: Symbol::from("<<"),
                    args: vec![site],
                    block: None,
                    parenthesized: false,
                },
            )
        };
        let reads_block_local = |body: &Expr| reads_any(body, block_locals) || jumps_out_of_arm(body);
        let replacement = match classify_negotiated_stmt(e, false) {
            NegotiatedStmt::Arm(fmt, body) if reads_block_local(&body) => {
                report_unrunnable_arm(
                    fmt.as_str(),
                    span,
                    "its block reads a local of the block it is registered in, or leaves its own block \
                     with `next`/`break`; neither holds once the arm runs after the `respond_to` block",
                );
                Expr::new(span, ExprNode::Seq { exprs: vec![] })
            }
            NegotiatedStmt::Arm(fmt, body) => push_site(fmt.as_str(), body, sites),
            NegotiatedStmt::Arms(fmts, body) => {
                if reads_block_local(&body) {
                    report_unrunnable_arm(
                        "any",
                        span,
                        "its block reads a local of the block it is registered in, or leaves its own \
                         block with `next`/`break`; neither holds once the arm runs after the \
                         `respond_to` block",
                    );
                    Expr::new(span, ExprNode::Seq { exprs: vec![] })
                } else {
                    let pushes = fmts.iter().map(|f| push_site(f.as_str(), body.clone(), sites)).collect();
                    Expr::new(span, ExprNode::Seq { exprs: pushes })
                }
            }
            NegotiatedStmt::Dynamic(..) => {
                report_unrunnable_arm(
                    "any",
                    span,
                    "a `format.any(*list)` arm registered inside other code; its formats are \
                     only known when the request runs",
                );
                Expr::new(span, ExprNode::Seq { exprs: vec![] })
            }
            NegotiatedStmt::Refused | NegotiatedStmt::Other | NegotiatedStmt::Branches(_) => {
                Expr::new(span, ExprNode::Seq { exprs: vec![] })
            }
        };
        *e = replacement;
        return;
    }
    // An inner `respond_to` negotiates on its own; its arms are not the outer block's.
    if let ExprNode::Send { recv: None, method, block: Some(_), .. } = &*e.node
        && method.as_str() == "respond_to"
    {
        report_respond_to_error(
            "respond_to",
            e.span,
            "nested respond_to",
            "a `respond_to` inside the block of another whose arms register inside other code cannot be lowered: \
             each negotiates its own arms"
                .to_string(),
        );
        return;
    }
    // `Model.transaction do … end` (ActiveRecord's) yields exactly once, so its block's locals can live in the action instead, where an
    // arm that reads one after the block still finds the value the block left.
    let once = matches!(&*e.node, ExprNode::Send { recv: Some(recv), method, block: Some(block), .. }
        if method.as_str() == "transaction"
            && matches!(&*recv.node, ExprNode::Const { .. })
            && matches!(&*block.node, ExprNode::Lambda { .. })
            && lambda_bindings(block).is_empty());
    if once && let ExprNode::Send { recv, args, block: Some(block), .. } = &mut *e.node {
        for c in recv.iter_mut().chain(args.iter_mut()) {
            log_registrations(c, sites, block_locals, hoisted);
        }
        if let ExprNode::Lambda { body, .. } = &mut *block.node {
            let mut assigned = Vec::new();
            collect_assigned(body, &mut assigned);
            // A name an enclosing iterator already binds stays that iterator's.
            let action_locals = ACTION_LOCALS.with(|l| l.borrow().clone());
            for name in assigned.into_iter().filter(|n| !block_locals.contains(n) && !action_locals.contains(n)) {
                if !hoisted.contains(&name) {
                    hoisted.push(name);
                }
            }
            log_registrations(body, sites, block_locals, hoisted);
        }
        return;
    }
    if matches!(&*e.node, ExprNode::Lambda { .. }) {
        let before = block_locals.len();
        block_locals.extend(lambda_bindings(e));
        if let ExprNode::Lambda { body, .. } = &mut *e.node {
            collect_assigned(body, block_locals);
            log_registrations(body, sites, block_locals, hoisted);
        }
        block_locals.truncate(before);
        return;
    }
    e.node.for_each_child_mut(&mut |c| log_registrations(c, sites, block_locals, hoisted));
}

/// Names assigned by more than one `Model.transaction` block under `e`, into `shared`.
fn transaction_assignments(e: &Expr, seen: &mut Vec<Symbol>, shared: &mut Vec<Symbol>) {
    if let ExprNode::Send { recv: Some(recv), method, block: Some(block), .. } = &*e.node
        && method.as_str() == "transaction"
        && matches!(&*recv.node, ExprNode::Const { .. })
        && let ExprNode::Lambda { body, .. } = &*block.node
    {
        let mut assigned = Vec::new();
        collect_assigned(body, &mut assigned);
        let mut once: Vec<Symbol> = Vec::new();
        for name in assigned {
            if !once.contains(&name) {
                once.push(name);
            }
        }
        for name in once {
            if seen.contains(&name) {
                if !shared.contains(&name) {
                    shared.push(name);
                }
            } else {
                seen.push(name);
            }
        }
    }
    e.node.for_each_child(&mut |c| transaction_assignments(c, seen, shared));
}

/// The names a block binds itself: positional, `*rest`, optional / keyword / `**kwrest`, `&blk`, and `; locals`.
pub(crate) fn lambda_bindings(e: &Expr) -> Vec<Symbol> {
    let ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, .. } = &*e.node else {
        return Vec::new();
    };
    params
        .iter()
        .chain(rest_param.iter())
        .chain(block_param.iter())
        .chain(block_locals.iter())
        .cloned()
        .chain(extra_params.iter().map(|p| p.name.clone()))
        .collect()
}

/// The locals a block's own statements assign, not those of a block nested in it or of an arm's body.
/// A `next` or `break` the arm's own block owns: moved out of the block, it has nothing to leave.
fn jumps_out_of_arm(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Next { .. } | ExprNode::Break { .. } => true,
        ExprNode::Lambda { .. } | ExprNode::While { .. } => false,
        _ => {
            let mut found = false;
            e.node.for_each_child(&mut |c| found = found || jumps_out_of_arm(c));
            found
        }
    }
}

fn collect_assigned(e: &Expr, out: &mut Vec<Symbol>) {
    if is_arm_call(e) || matches!(&*e.node, ExprNode::Lambda { .. }) {
        return;
    }
    match &*e.node {
        ExprNode::Assign { target: LValue::Var { name, .. }, .. }
        | ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } => out.push(name.clone()),
        ExprNode::MultiAssign { targets, .. } => {
            out.extend(targets.iter().filter_map(|t| match t {
                LValue::Var { name, .. } => Some(name.clone()),
                _ => None,
            }))
        }
        _ => {}
    }
    e.node.for_each_child(&mut |c| collect_assigned(c, out));
}

/// Whether `e` reads one of `names` where a block inside it does not bind that name again.
fn reads_any(e: &Expr, names: &[Symbol]) -> bool {
    fn walk(e: &Expr, names: &[Symbol], found: &mut bool) {
        if *found {
            return;
        }
        if let ExprNode::Var { name, .. } = &*e.node {
            if names.contains(name) {
                *found = true;
                return;
            }
        }
        if let ExprNode::Lambda { params, extra_params, rest_param, body, .. } = &*e.node {
            // A default reads the bindings declared before it, not the ones after (`|x = i, i = 0|`); `*rest` comes
            // before the keywords.
            let mut bound: Vec<Symbol> = params.clone();
            for p in extra_params {
                if p.keyword {
                    bound.extend(rest_param.iter().cloned());
                }
                if let Some(default) = &p.default {
                    let visible: Vec<Symbol> = names.iter().filter(|n| !bound.contains(n)).cloned().collect();
                    walk(default, &visible, found);
                }
                bound.push(p.name.clone());
            }
            let own = lambda_bindings(e);
            let outer: Vec<Symbol> = names.iter().filter(|n| !own.contains(n)).cloned().collect();
            if !outer.is_empty() {
                walk(body, &outer, found);
            }
            return;
        }
        e.node.for_each_child(&mut |c| walk(c, names, found));
    }
    if names.is_empty() {
        return false;
    }
    let mut found = false;
    walk(e, names, &mut found);
    found
}

/// What one statement of a negotiated `respond_to` block is.
enum NegotiatedStmt {
    /// A direct `format.<x> [{ … }]` registration.
    Arm(Symbol, Expr),
    /// `format.any(:a, :b) { … }`: one registration per named format, sharing the block.
    Arms(Vec<Symbol>, Expr),
    /// `format.any(*list) { … }`: a registration per format of `list`, read at request time.
    Dynamic(Expr, Expr),
    /// A registration this lowering cannot honor; an error is reported.
    Refused,
    /// Anything else: ordinary code that runs before negotiation.
    Other,
    /// An `if` with arms in a branch (`true`: in both).
    Branches(bool),
}

/// `classify_format_stmt`, plus the registrations that look like arms
/// but are not: `format.any(:json, :turbo_stream) { … }` (the mime list
/// would be dropped and the arm answer formats it never named) and an
/// arm registered conditionally (`format.json { … } if cond`, or inside
/// any other construct), which would otherwise be emitted verbatim with
/// `format` unbound. Both are errors, never silent.
fn classify_negotiated_stmt(e: &Expr, quiet: bool) -> NegotiatedStmt {
    if let ExprNode::Send { recv: Some(recv), method, args, .. } = &*e.node {
        if is_format_binding(recv) {
            // Rails' `alias all any`: with no list, the arm answers every format no other arm claims.
            if matches!(method.as_str(), "any" | "all") && !args.is_empty() {
                let (_, body) = classify_format_stmt(e).expect("a format binding call");
                let names: Option<Vec<Symbol>> = args
                    .iter()
                    .map(|a| match &*a.node {
                        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
                        ExprNode::Lit { value: Literal::Str { value } } => Some(Symbol::from(value.as_str())),
                        _ => None,
                    })
                    .collect();
                if let Some(names) = names {
                    return NegotiatedStmt::Arms(names, body);
                }
                // `format.any(*navigational_formats)` (Devise): the list is only known when the request runs.
                if let [one] = args.as_slice()
                    && let ExprNode::Splat { value } = &*one.node
                {
                    return NegotiatedStmt::Dynamic(value.clone(), body);
                }
                if !quiet {
                    report_unrunnable_arm(
                        method.as_str(),
                        e.span,
                        "a mime list other than literal formats or one splatted list would be \
                         dropped, and the arm would answer formats it never named",
                    );
                }
                return NegotiatedStmt::Refused;
            }
            if registers_variants(e) {
                if !quiet {
                    report_unrunnable_arm(
                        method.as_str(),
                        e.span,
                        "its block registers an arm per request variant (`html.phone { … }`), which is not modeled",
                    );
                }
                return NegotiatedStmt::Refused;
            }
            if let Some((fmt, body)) = classify_format_stmt(e) {
                let fmt = if fmt.as_str() == "all" { Symbol::from("any") } else { fmt };
                return NegotiatedStmt::Arm(fmt, body);
            }
        }
    }
    if mentions_format_binding(e) {
        if let ExprNode::If { then_branch, else_branch, .. } = &*e.node {
            return NegotiatedStmt::Branches(
                mentions_format_binding(then_branch) && mentions_format_binding(else_branch),
            );
        }
        if quiet {
            return NegotiatedStmt::Refused;
        }
        report_respond_to_error(
            "format.<arm>",
            e.span,
            "not a direct arm",
            "a `respond_to` arm registered conditionally (`format.json { … } if cond`) or inside \
             another construct cannot be lowered; arms must be direct statements of the block"
                .to_string(),
        );
        return NegotiatedStmt::Refused;
    }
    NegotiatedStmt::Other
}

/// `format.html { |html| html.phone { … } }`: Rails yields the arm's block a collector of variants.
fn registers_variants(arm: &Expr) -> bool {
    fn sends_to(e: &Expr, name: &Symbol) -> bool {
        if lambda_bindings(e).contains(name) {
            return false;
        }
        if let ExprNode::Send { recv: Some(recv), .. } = &*e.node
            && matches!(&*recv.node, ExprNode::Var { name: n, .. } if n == name)
        {
            return true;
        }
        let mut found = false;
        e.node.for_each_child(&mut |c| found |= sends_to(c, name));
        found
    }
    let ExprNode::Send { block: Some(block), .. } = &*arm.node else { return false };
    let ExprNode::Lambda { params, body, .. } = &*block.node else { return false };
    params.first().is_some_and(|collector| sends_to(body, collector))
}

/// True when `e` calls a method on the `respond_to` block's `format`.
fn mentions_format_binding(e: &Expr) -> bool {
    fn walk(e: &Expr, found: &mut bool) {
        if *found {
            return;
        }
        if let ExprNode::Send { recv: Some(recv), .. } = &*e.node {
            if is_format_binding(recv) {
                *found = true;
                return;
            }
        }
        e.node.for_each_child(&mut |c| walk(c, found));
    }
    let mut found = false;
    walk(e, &mut found);
    found
}

/// One `format.<x>` registration, in source order.
struct NegotiatedArm {
    fmt: String,
    body: Expr,
    span: Span,
    /// `Some(list)` for a `format.any(*list)` arm (`fmt` is then empty).
    dynamic: Option<Expr>,
}

/// Rails' `Collector#custom` keeps the FIRST registration of a mime
/// type (`@responses[mime_type] ||= …`), so a repeated arm is dead code.
fn register_arm(arms: &mut Vec<NegotiatedArm>, fmt: &str, body: Expr, span: Span) {
    if arms.iter().any(|a| a.dynamic.is_none() && a.fmt == fmt) {
        return;
    }
    arms.push(NegotiatedArm { fmt: fmt.to_string(), body, span, dynamic: None });
}

/// A `format.any(*list)` arm. Which of its formats an earlier arm already
/// claimed is only known at request time; the dispatch chain checks the
/// arms in source order, so the earlier registration still wins.
fn register_dynamic_arm(arms: &mut Vec<NegotiatedArm>, list: Expr, body: Expr, span: Span) {
    arms.push(NegotiatedArm { fmt: String::new(), body, span, dynamic: Some(list) });
}

fn build_negotiated_dispatch(
    arms: Vec<NegotiatedArm>,
    other: Vec<Expr>,
    span: Span,
    breadth: FormatBreadth,
    ctx: ActionFormats<'_>,
) -> Expr {
    if arms.is_empty() {
        return Expr::new(span, ExprNode::Seq { exprs: other });
    }
    let order = negotiated_order(&arms, span);
    let outcomes: Vec<(String, Span, ArmOutcome, Option<Expr>)> = arms
        .iter()
        .map(|a| {
            let outcome = match &a.dynamic {
                Some(_) => lower_dynamic_arm(a, breadth, ctx),
                None => lower_negotiated_arm(a, breadth, ctx),
            };
            (a.fmt.clone(), a.span, outcome, a.dynamic.as_ref().map(|l| format_names_call(l, span)))
        })
        .collect();
    // The html arm (or `format.any`, which answers html when nothing
    // else claims it) is what a json arm the tree cannot encode falls
    // back to — the behavior the warning on that arm has always named.
    let html_body: Option<Expr> = outcomes.iter().find_map(|(fmt, _, o, _)| match o {
        ArmOutcome::Body(b) if fmt == "html" => Some(b.clone()),
        _ => None,
    });
    let html_body = html_body.or_else(|| {
        outcomes.iter().find_map(|(fmt, _, o, _)| match o {
            ArmOutcome::Body(b) if fmt == "any" => Some(b.clone()),
            _ => None,
        })
    });
    // Innermost first: whatever no arm answers is UnknownFormat.
    // A format arm in Ruby is a block (`format.html { next redirect_to(...) if cond }`),
    // so `next` inside the arm exits only the format branch (while `return` still
    // exits the enclosing action). Once flattened into an `if`/`elsif` branch, a
    // top-level `next` would be a Ruby syntax error (`Invalid next`); wrap any
    // such branch body in `1.times { ... }` so both `next` and `return` keep
    // their exact Ruby semantics.
    fn has_top_level_next(e: &Expr) -> bool {
        match &*e.node {
            ExprNode::Next { .. } => true,
            ExprNode::Lambda { .. } | ExprNode::While { .. } => false,
            _ => {
                let mut found = false;
                e.node.for_each_child(&mut |c| found |= has_top_level_next(c));
                found
            }
        }
    }
    let wrap_if_next = |b: Expr, arm_span: Span| -> Expr {
        if has_top_level_next(&b) {
            let mut lambda = Expr::new(
                arm_span,
                ExprNode::Lambda {
                    params: Vec::new(),
                    rest_param: None,
                    extra_params: Vec::new(),
                    block_param: None,
                    block_locals: Vec::new(),
                    body: b,
                    block_style: Default::default(),
                },
            );
            crate::expr::ExprCold::update(&mut lambda.cold, |c| c.format_next_wrapper = true);
            Expr::new(
                arm_span,
                ExprNode::Send {
                    recv: Some(Expr::new(arm_span, ExprNode::Lit { value: Literal::Int { value: 1 } })),
                    method: Symbol::from("times"),
                    args: Vec::new(),
                    block: Some(lambda),
                    parenthesized: false,
                },
            )
        } else {
            b
        }
    };
    let mut chain = raise_unknown_format(span);
    for (fmt, arm_span, outcome, names) in outcomes.into_iter().rev() {
        let body = match outcome {
            ArmOutcome::Body(b) => wrap_if_next(b, arm_span),
            ArmOutcome::Refused => continue,
            ArmOutcome::FallsBackToHtml(reason) => match &html_body {
                Some(h) => {
                    report_dropped_format_arm(&fmt, arm_span, reason);
                    h.clone()
                }
                None => {
                    report_unrunnable_arm(&fmt, arm_span, reason);
                    continue;
                }
            },
        };
        let cond = match names {
            Some(names) => negotiated_format_in(span, &order, names),
            None => negotiated_format_is(span, &order, &fmt, false),
        };
        chain = Expr::new(span, ExprNode::If { cond, then_branch: body, else_branch: chain });
    }
    if other.is_empty() {
        chain
    } else {
        let mut all = other;
        all.push(chain);
        Expr::new(span, ExprNode::Seq { exprs: all })
    }
}

/// What lowering one arm produced.
enum ArmOutcome {
    /// The arm's body.
    Body(Expr),
    /// The tree cannot run this arm and an error has been reported.
    Refused,
    /// A json arm whose body needs an encoder this tree lacks. Its
    /// requests are answered by the html arm and the drop is ledgered as
    /// a warning, exactly as before negotiation existed: `render json:
    /// @article.errors` is every Rails scaffold's failure arm, the shared
    /// runtime's `errors` is a flat Array rather than ActiveModel's
    /// Hash-by-attribute, and an error here would fail the strict gate
    /// for all of them. Only json takes this road.
    FallsBackToHtml(&'static str),
}

/// The body one arm runs, or why this tree cannot run it.
fn lower_negotiated_arm(arm: &NegotiatedArm, breadth: FormatBreadth, ctx: ActionFormats<'_>) -> ArmOutcome {
    let recurse_outer = |e: &Expr| unwrap_respond_to_inner(e, true, breadth, ctx);
    let bare = matches!(&*arm.body.node, ExprNode::Seq { exprs } if exprs.is_empty());
    let or_refused = |e: Option<Expr>| e.map_or(ArmOutcome::Refused, ArmOutcome::Body);
    match arm.fmt.as_str() {
        // `format.html` with no block renders the action's html template
        // through the implicit render that follows; `format.any` runs
        // whatever it was given for every format no arm above claimed.
        "html" => ArmOutcome::Body(html_arm_body(&answer_in_arm_type(recurse_outer(&arm.body), "html"), bare, arm.span, ctx)),
        "any" => ArmOutcome::Body(recurse_outer(&arm.body)),
        "json" => {
            if bare {
                return or_refused(implicit_template_arm("json", arm.span, ctx));
            }
            match negotiated_json_drop_reason(&arm.body, breadth) {
                None => ArmOutcome::Body(mark_render_format(&answer_in_arm_type(recurse_outer(&arm.body), "json"), "json")),
                Some(reason) => ArmOutcome::FallsBackToHtml(reason),
            }
        }
        "rss" if breadth.rss => {
            ArmOutcome::Body(mark_render_format(&answer_in_arm_type(recurse_outer(&arm.body), "rss"), "rss"))
        }
        // `format.js` renders the action's `.js.erb` as `text/javascript`, as `format.turbo_stream` renders its own: a
        // bare arm the template, a block what it performs, or the template after a block that performed nothing. A GET
        // that no XMLHttpRequest asked for is refused after it renders (`verify_same_origin_request`).
        fmt @ ("turbo_stream" | "js") => {
            if bare {
                return or_refused(implicit_template_arm(fmt, arm.span, ctx));
            }
            let marked = mark_render_format(&answer_in_arm_type(recurse_outer(&arm.body), fmt), fmt);
            if has_toplevel_terminal(&marked) {
                return ArmOutcome::Body(marked);
            }
            if contains_terminal(&marked) {
                report_unrunnable_arm(
                    fmt,
                    arm.span,
                    "a response that only some paths of the block perform; the arm needs a final \
                     render, or none at all",
                );
                return ArmOutcome::Refused;
            }
            // Side effects only (`flash.now[:notice] = …`), or delegation to a
            // private controller helper (`render_board` / `back_to_page`) that
            // performs the response itself: append the action's template when
            // one exists, otherwise run the block as written.
            match implicit_template_arm(fmt, arm.span, ctx) {
                Some(render) => ArmOutcome::Body(guarded_default_render(&marked, render, arm.span)),
                None => ArmOutcome::Body(marked),
            }
        }
        other if !bare && arm_media_type(other).is_some() => {
            let marked = mark_render_format(&recurse_outer(&arm.body), other);
            let typed = prepend_statement(set_content_type(arm_media_type(other).unwrap_or_default(), arm.span), marked);
            if has_toplevel_terminal(&typed) {
                return ArmOutcome::Body(typed);
            }
            // A path of the block or its helper may answer; where none does, the action's template would.
            if contains_terminal(&typed) || ends_in_own_call(&arm.body) {
                return ArmOutcome::Body(guarded_default_render(&typed, raise_unknown_format(arm.span), arm.span));
            }
            report_unrunnable_arm(other, arm.span, "its block answers nothing, and the action's template in this format is not modeled");
            ArmOutcome::Refused
        }
        other => {
            let reason = if other == "rss" {
                "this tree does not carry the rss dispatch"
            } else {
                "format not modeled"
            };
            report_unrunnable_arm(other, arm.span, reason);
            ArmOutcome::Refused
        }
    }
}

/// `respond_to` sets the arm's type before its block runs, and `render plain:`, `body:`, `json:` or `xml:` gives its own
/// only to a response that has none.
fn answer_in_arm_type(mut body: Expr, fmt: &str) -> Expr {
    fn walk(e: &mut Expr, mime: &str) {
        // `render json:` in its own arm names its type already.
        let own = mime.starts_with("application/json");
        let names = |entries: &[(Expr, Expr)], keys: &[&str]| {
            entries.iter().any(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if keys.contains(&value.as_str())))
        };
        let span = e.span;
        // `render_content_type` has already asked the runtime which type stands: the arm's is then the one it falls to.
        if let ExprNode::Send { recv: None, method, args, .. } = &mut *e.node
            && method.as_str() == "rendered_content_type"
            && let [default] = args.as_mut_slice()
            && !(own && matches!(&*default.node, ExprNode::Lit { value: Literal::Str { value } } if value.starts_with("application/json")))
        {
            *default.node = ExprNode::Lit { value: Literal::Str { value: mime.to_string() } };
            return;
        }
        if let ExprNode::Send { recv: None, method, args, .. } = &mut *e.node
            && method.as_str() == "render"
            && let [arg] = args.as_slice()
            && let ExprNode::Hash { entries, .. } = &*arg.node
            && names(entries, if own { &["plain", "body", "xml"] } else { &["plain", "body", "json", "xml"] })
            // Not beside `html:`, whose type Rails sends over the arm's, nor JSONP, which is a script in any arm.
            && !names(entries, &["content_type", "html", "callback"])
        {
            *args = add_content_type_kwarg(args, mime, span);
        }
        // The other arms' `head` is typed by `mark_render_format`; html's fell to the request's own format.
        if let ExprNode::Send { recv: None, method, args, .. } = &mut *e.node
            && method.as_str() == "head"
            && !args.is_empty()
            && mime.starts_with("text/html")
            && !args.iter().any(|arg| matches!(&*arg.node, ExprNode::Hash { entries, .. } if names(entries, &["content_type"])))
        {
            *args = add_content_type_kwarg(args, "text/html", span);
        }
        e.node.for_each_child_mut(&mut |c| walk(c, mime));
    }
    let mime = mime_for_format(fmt);
    walk(&mut body, mime);
    body
}

/// The type a `respond_to` arm gives the response before its block runs, for a format whose block answers by itself
/// (`format.csv { send_data … }`). These are names `Mime::Type` registers, less the ones
/// with an arm of their own. Not an extension that stands for one: `format.jpg` and `format.txt` raise on Rails.
pub(crate) fn arm_media_type(fmt: &str) -> Option<&'static str> {
    Some(match fmt {
        "atom" => "application/atom+xml",
        "css" => "text/css",
        "csv" => "text/csv",
        "gif" => "image/gif",
        "ics" => "text/calendar",
        "jpeg" => "image/jpeg",
        "md" => "text/markdown",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "svg" => "image/svg+xml",
        "text" => "text/plain",
        "xml" => "application/xml",
        "yaml" => "application/x-yaml",
        "zip" => "application/zip",
        _ => return None,
    })
}

fn ends_in_own_call(body: &Expr) -> bool {
    match &*body.node {
        ExprNode::Seq { exprs } => exprs.last().is_some_and(ends_in_own_call),
        ExprNode::Send { recv, .. } => recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)),
        _ => false,
    }
}

/// `self.content_type = "<mime>"`.
fn set_content_type(mime: &str, span: Span) -> Expr {
    Expr::new(
        span,
        ExprNode::Assign {
            target: LValue::Attr { recv: Expr::new(span, ExprNode::SelfRef), name: Symbol::from("content_type") },
            value: Expr::new(span, ExprNode::Lit { value: Literal::Str { value: mime.to_string() } }),
        },
    )
}

fn prepend_statement(first: Expr, body: Expr) -> Expr {
    let span = body.span;
    let mut exprs = vec![first];
    match *body.node {
        ExprNode::Seq { exprs: rest } => exprs.extend(rest),
        node => exprs.push(Expr::new(span, node)),
    }
    Expr::new(span, ExprNode::Seq { exprs })
}

/// A `format.any(*list)` arm's body. With no block, Rails renders the
/// action's template in whichever format was negotiated, which the list
/// leaves unknown until the request runs.
fn lower_dynamic_arm(arm: &NegotiatedArm, breadth: FormatBreadth, ctx: ActionFormats<'_>) -> ArmOutcome {
    if matches!(&*arm.body.node, ExprNode::Seq { exprs } if exprs.is_empty()) {
        report_unrunnable_arm(
            "any",
            arm.span,
            "a `format.any(*list)` arm with no block renders a template per negotiated format",
        );
        return ArmOutcome::Refused;
    }
    ArmOutcome::Body(unwrap_respond_to_inner(&arm.body, true, breadth, ctx))
}

/// The html arm, finished the way Rails finishes it.
///
/// `respond_to` pins the template lookup to the arm that ran, so an html
/// arm that does not respond renders the action's HTML template, never
/// whichever template the implicit render behind the chain would have
/// negotiated for the same `Accept` (a Turbo list names turbo_stream
/// first). The arm therefore ends in its own default render:
///
/// - the action has an html template: `render :<action>`, guarded by
///   `performed?` when the block may already have responded;
/// - it has none but another format's template exists: Rails'
///   `default_render` raises `UnknownFormat` (406), and so does the arm,
///   rather than serve the other template;
/// - no template at all: unchanged (the implicit tail's `head
///   :no_content`).
///
/// An arm outside a public action (`ctx.action` is `None`) is left as
/// written; the unrunnable bare arms of that shape are refused elsewhere.
fn html_arm_body(lowered: &Expr, bare: bool, span: Span, ctx: ActionFormats<'_>) -> Expr {
    let Some(action) = ctx.action else { return lowered.clone() };
    if !bare && has_toplevel_terminal(lowered) {
        return lowered.clone();
    }
    let default = if ctx.html_template {
        render_symbol_send(action, span)
    } else if !ctx.variants.is_empty() {
        raise_unknown_format(span)
    } else {
        return lowered.clone();
    };
    if bare {
        return default;
    }
    guarded_default_render(lowered, default, span)
}

/// `<lowered>; render <default> unless performed?`: the arm's default
/// render, after whatever the block did. ALWAYS guarded: a block that
/// shows no render or redirect of its own may still call a helper that
/// responds (`format.html { fail_it }` with `fail_it` rendering), and a
/// syntactic search cannot see into the callee. Rails' own default
/// render is `performed?`, not syntax.
fn guarded_default_render(lowered: &Expr, default: Expr, span: Span) -> Expr {
    let guarded = Expr::new(
        span,
        ExprNode::If {
            cond: Expr::new(
                span,
                ExprNode::Send {
                    recv: None,
                    method: Symbol::from("performed?"),
                    args: Vec::new(),
                    block: None,
                    parenthesized: false,
                },
            ),
            then_branch: Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
            else_branch: default,
        },
    );
    append_statement(lowered, guarded)
}

/// `render :<action>, format: :<fmt>` for an arm with no body of its
/// own. Rails renders `<action>.<fmt>.erb` (or `.jbuilder`); with no
/// such template a POST answers `head :no_content` and a browser GET
/// raises `MissingExactTemplate`, a split this lowering does not model,
/// so a missing template is refused rather than guessed.
fn implicit_template_arm(fmt: &str, span: Span, ctx: ActionFormats<'_>) -> Option<Expr> {
    let Some(action) = ctx.action else {
        report_unrunnable_arm(
            fmt,
            span,
            "a bare arm renders the processed action's template, and this respond_to is not in a \
             public action body",
        );
        return None;
    };
    if !ctx.variants.contains(&fmt) {
        report_unrunnable_arm(
            fmt,
            span,
            "the action has no template in this format for the bare arm to render",
        );
        return None;
    }
    Some(mark_render_format(&render_symbol_send(action, span), fmt))
}

/// Why a json arm cannot run on a negotiating tree, or `None`.
///
/// The simple shapes keep their rule (`render :sym`, `head`, an already
/// encoded `render plain:`), and CRuby's `json_any` keeps everything.
/// What this adds is the inline `render json: <literal-or-primitive
/// collection>` the tree CAN encode: `rewrite_render_to_views` spells it
/// `JSON.generate`, which every target has. Anything else needs the
/// as_json-aware encoder the AOT trees lack.
fn negotiated_json_drop_reason(body: &Expr, breadth: FormatBreadth) -> Option<&'static str> {
    if json_arm_drop_reason(body, true, breadth).is_none() || is_inline_primitive_json_render(body) {
        return None;
    }
    Some("inline `render json: <expr>` needs an encoder this tree has none for")
}

/// `render json: V[, status: …]` where `V` is a closed collection of
/// primitives, the shape `json_render_encode` writes as `JSON.generate`.
fn is_inline_primitive_json_render(body: &Expr) -> bool {
    let body = match &*body.node {
        ExprNode::Seq { exprs } if exprs.len() == 1 => &exprs[0],
        _ => body,
    };
    let ExprNode::Send { recv: None, method, args, .. } = &*body.node else { return false };
    if method.as_str() != "render" || args.len() != 1 {
        return false;
    }
    let ExprNode::Hash { entries, .. } = &*args[0].node else { return false };
    let mut json_value = None;
    for (k, v) in entries {
        let ExprNode::Lit { value: Literal::Sym { value } } = &*k.node else { return false };
        match value.as_str() {
            "json" => json_value = Some(v),
            // Response options that ride along unchanged.
            "status" | "content_type" | "location" => {}
            _ => return false,
        }
    }
    json_value.is_some_and(crate::lower::controller_to_library::rewrites::json_primitive_value)
}

/// The arms' format names in registration order: `["a", "b"]`, with a
/// `format.any(*list)` arm's names spliced in where it registers
/// (`["a"] + MimeNegotiation.format_names(list) + ["b"]`).
fn negotiated_order(arms: &[NegotiatedArm], span: Span) -> Expr {
    let str_lit = |s: &str| Expr::new(span, ExprNode::Lit { value: Literal::Str { value: s.to_string() } });
    let array = |names: Vec<Expr>| {
        Expr::new(span, ExprNode::Array { elements: names, style: crate::expr::ArrayStyle::Brackets })
    };
    let mut parts: Vec<Expr> = Vec::new();
    let mut statics: Vec<Expr> = Vec::new();
    for a in arms {
        match &a.dynamic {
            None => statics.push(str_lit(&a.fmt)),
            Some(list) => {
                if !statics.is_empty() {
                    parts.push(array(std::mem::take(&mut statics)));
                }
                parts.push(format_names_call(list, span));
            }
        }
    }
    if !statics.is_empty() || parts.is_empty() {
        parts.push(array(statics));
    }
    let mut parts = parts.into_iter();
    let first = parts.next().expect("at least one part");
    parts.fold(first, |acc, part| {
        Expr::new(
            span,
            ExprNode::Send { recv: Some(acc), method: Symbol::from("+"), args: vec![part], block: None, parenthesized: false },
        )
    })
}

/// `ActionDispatch::MimeNegotiation.format_names(list)`: a runtime list's formats as names.
fn format_names_call(list: &Expr, span: Span) -> Expr {
    Expr::new(
        span,
        ExprNode::Send {
            recv: Some(Expr::new(
                span,
                ExprNode::Const { path: vec![Symbol::from("ActionDispatch"), Symbol::from("MimeNegotiation")] },
            )),
            method: Symbol::from("format_names"),
            args: vec![list.clone()],
            block: None,
            parenthesized: true,
        },
    )
}

/// `negotiate_format(order)`; with `template`, the implicit render's
/// variant, `negotiate_template_format(order)`, which reads a pinned format
/// no template could carry the way Rails' template lookup does (see
/// `Base#negotiate_format`).
fn negotiate_call(span: Span, order: &Expr, template: bool) -> Expr {
    Expr::new(
        span,
        ExprNode::Send {
            recv: None,
            method: Symbol::from(if template { "negotiate_template_format" } else { "negotiate_format" }),
            args: vec![order.clone()],
            block: None,
            parenthesized: true,
        },
    )
}

/// `names.include?(negotiate_format(order))`, for a `format.any(*list)` arm.
fn negotiated_format_in(span: Span, order: &Expr, names: Expr) -> Expr {
    Expr::new(
        span,
        ExprNode::Send {
            recv: Some(names),
            method: Symbol::from("include?"),
            args: vec![negotiate_call(span, order, false)],
            block: None,
            parenthesized: true,
        },
    )
}

/// `negotiate_format(["a", "b"]) == "<fmt>"`.
fn negotiated_format_is(span: Span, order: &Expr, fmt: &str, template: bool) -> Expr {
    let str_lit = |s: &str| Expr::new(span, ExprNode::Lit { value: Literal::Str { value: s.to_string() } });
    let negotiate = negotiate_call(span, order, template);
    Expr::new(
        span,
        ExprNode::Send {
            recv: Some(negotiate),
            method: Symbol::from("=="),
            args: vec![str_lit(fmt)],
            block: None,
            parenthesized: false,
        },
    )
}

/// `raise ActionController::UnknownFormat` — what Rails raises when no
/// registered arm answers the request. The dispatchers map it to 406.
fn raise_unknown_format(span: Span) -> Expr {
    Expr::new(
        span,
        ExprNode::Raise {
            value: Expr::new(
                span,
                ExprNode::Send {
                    recv: Some(crate::lower::controller_to_library::rewrites::typed_exception_const(
                        &["ActionController", "UnknownFormat"],
                        span,
                    )),
                    method: Symbol::from("new"),
                    args: vec![],
                    block: None,
                    parenthesized: true,
                },
            ),
        },
    )
}

/// A `respond_to` construct the negotiating tree cannot run, as an ERROR.
fn report_respond_to_error(construct: &str, span: Span, reason: &'static str, message: String) {
    crate::emit::diagnostics::push(Diagnostic {
        span,
        severity: crate::diagnostic::Severity::Error,
        kind: DiagnosticKind::LowerResidue {
            pass: Symbol::from("respond_to_negotiate"),
            construct: Symbol::from(construct),
            reason: Symbol::from(reason),
        },
        message,
    });
}

/// An arm the negotiating tree cannot run. An ERROR: the arm's absence
/// would not be modeling debt, it would answer the wrong body to a
/// request that asked for this format.
pub(crate) fn report_unrunnable_arm(format: &str, span: Span, reason: &'static str) {
    let kind = DiagnosticKind::LowerResidue {
        pass: Symbol::from("respond_to_negotiate"),
        construct: Symbol::from(format!("format.{format}")),
        reason: Symbol::from(reason),
    };
    crate::emit::diagnostics::push(Diagnostic {
        span,
        severity: crate::diagnostic::Severity::Error,
        kind,
        message: format!(
            "`respond_to` arm `format.{format}` cannot be lowered ({reason}); dropping it would \
             answer the html branch to a request that negotiated `{format}`"
        ),
    });
}

/// Ledger a `respond_to` arm that the flattening discarded.
///
/// Dropping an arm is SILENT otherwise, and silence here is expensive:
/// the only downstream evidence is a parity report showing HTML where
/// Rails sent JSON, which reads like a routing bug and sends you to the
/// route ingester. `/hottest` cost exactly that detour — it is
/// `get "/hottest" => "home#index", :format => "json"`, so Rails serves
/// JSON and the emit served the HTML arm, with nothing in the emit log
/// naming the discarded branch.
///
/// Warning, not error: a dropped arm is modeling debt, not a broken
/// build — the html arm still answers the request. The span points at
/// the `respond_to` body, which is enough to name the action.
fn report_dropped_format_arm(format: &str, span: Span, reason: &'static str) {
    let kind = DiagnosticKind::LowerResidue {
        pass: Symbol::from("respond_to_flatten"),
        construct: Symbol::from(format!("format.{format}")),
        reason: Symbol::from(reason),
    };
    let d = Diagnostic {
        span,
        severity: Diagnostic::default_severity(&kind),
        kind,
        message: format!(
            "`respond_to` arm `format.{format}` dropped ({reason}) — this action answers \
             every format with its html branch, so a request that negotiates `{format}` \
             (including a route pinned with `:format => \"{format}\"`) gets HTML back"
        ),
    };
    crate::emit::diagnostics::push(d);
}

/// Which `reason` string a json arm was dropped for, or `None` when it
/// survives. Keeping the gate in one place is what stops the predicate
/// and the diagnostic drifting apart — they must agree exactly, or the
/// ledger reports drops that did not happen (or misses ones that did).
fn json_arm_drop_reason(
    branch_body: &Expr,
    with_format_dispatch: bool,
    breadth: FormatBreadth,
) -> Option<&'static str> {
    if !with_format_dispatch {
        return Some("this emit path does not dispatch on request_format");
    }
    // A BARE `format.json` (empty body) renders the action's own JSON
    // template — the simplest render there is, and exactly what a
    // `render :sym` arm would bind.
    let bare = matches!(&*branch_body.node, ExprNode::Seq { exprs } if exprs.is_empty());
    if bare || breadth.json_any || is_simple_render_sym(branch_body) || is_encoded_render(branch_body) {
        return None;
    }
    Some("inline `render json: <expr>` needs an encoder this tree has none for")
}

/// Pull `(format_name, block_body)` out of a `format.<x> { body }`
/// Send. Returns `None` for any statement that isn't a format
/// binding. The bare-form `format.html` (no block) returns an empty
/// Seq body so callers can treat block-form and bare-form uniformly.
fn classify_format_stmt(e: &Expr) -> Option<(Symbol, Expr)> {
    if let ExprNode::Send { recv: Some(recv), method, block, .. } = &*e.node {
        if is_format_binding(recv) {
            let body = match block.as_ref() {
                Some(b) => unwrap_lambda(b).clone(),
                None => Expr::new(e.span, ExprNode::Seq { exprs: vec![] }),
            };
            return Some((method.clone(), body));
        }
    }
    None
}

/// True when `body` is a shape the json dispatch supports today:
/// either `render :sym [, kwargs]` (simple view-template) or
/// `head :sym` (status-only terminal). Inline renders (`render
/// json: <expr>`) and redirects in error branches don't qualify
/// and the json branch gets dropped (html alone covers the
/// response).
fn is_simple_render_sym(body: &Expr) -> bool {
    match &*body.node {
        ExprNode::Send { recv: None, method, args, .. }
            if method.as_str() == "render" && !args.is_empty() =>
        {
            matches!(&*args[0].node, ExprNode::Lit { value: Literal::Sym { .. } })
        }
        ExprNode::Send { recv: None, method, args, .. }
            if method.as_str() == "head" && !args.is_empty() =>
        {
            matches!(&*args[0].node, ExprNode::Lit { value: Literal::Sym { .. } })
                || matches!(&*args[0].node, ExprNode::Lit { value: Literal::Int { .. } })
        }
        _ => false,
    }
}

/// True when `body` renders text that is ALREADY encoded —
/// `render plain: <str>, …` or `body:`. `lower::as_json_poro` respells a `render
/// json:` it could write down this way (`<v>.as_json_str`), so the arm
/// no longer reaches the runtime encoder the narrow breadths exclude and
/// travels like any other plain render.
fn is_encoded_render(body: &Expr) -> bool {
    // Not the one statement alone: lobsters' `format.json { @comments = @comments.includes(…); render json: … }` sets
    // a value up first, and a statement that responds on its own is the case to decline.
    let body = match &*body.node {
        ExprNode::Seq { exprs } if !exprs.is_empty() => {
            let (last, before) = exprs.split_last().expect("not empty");
            if before.iter().any(|e| contains_terminal(e)) {
                return false;
            }
            last
        }
        _ => body,
    };
    let ExprNode::Send { recv: None, method, args, .. } = &*body.node else { return false };
    if method.as_str() != "render" || args.len() != 1 {
        return false;
    }
    let ExprNode::Hash { entries, .. } = &*args[0].node else { return false };
    let has = |name: &str| {
        entries.iter().any(|(k, _)| {
            matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == name)
        })
    };
    (has("plain") || has("body")) && !has("json")
}

/// Build the `if request_format == :json; <json>; else; <html>; end`
/// dispatch. Drop branches that are `None`: a missing json branch
/// falls through to html on both paths; a missing html branch
/// (uncommon — the source action defined only `format.json`) uses
/// the same empty Seq on the else.
fn build_format_dispatch(
    html: Option<Expr>,
    json: Option<Expr>,
    rss: Option<Expr>,
    other: Vec<Expr>,
    span: Span,
) -> Expr {
    // Innermost-first: the html branch is the else-default, an rss arm
    // (breadth mode only) wraps it, and the json arm wraps outermost —
    // so the no-rss shape stays byte-identical to the legacy two-way
    // dispatch.
    let mut dispatch = match (&html, &json, &rss) {
        (Some(h), None, None) => h.clone(),
        (None, None, None) => Expr::new(span, ExprNode::Seq { exprs: vec![] }),
        _ => html.unwrap_or_else(|| Expr::new(span, ExprNode::Seq { exprs: vec![] })),
    };
    if let Some(r) = rss {
        dispatch = Expr::new(
            span,
            ExprNode::If {
                cond: request_format_eq(span, "rss"),
                then_branch: r,
                else_branch: dispatch,
            },
        );
    }
    if let Some(j) = json {
        let json_body = mark_render_format(&j, "json");
        dispatch = Expr::new(
            span,
            ExprNode::If {
                cond: request_format_eq(span, "json"),
                then_branch: json_body,
                else_branch: dispatch,
            },
        );
    }
    if other.is_empty() {
        dispatch
    } else {
        let mut all = other;
        all.push(dispatch);
        Expr::new(span, ExprNode::Seq { exprs: all })
    }
}

/// `request_format == :<fmt>` — the predicate every dispatched action
/// branches on. `request_format` is a Base accessor populated by the
/// CGI driver from a path-suffix sniff (`.json` → `:json`). Emitted
/// with an explicit `self` receiver so Group 2 emitters (Elixir,
/// Python, Go, Rust) that distinguish methods from locals at the
/// emit layer route it to the accessor rather than to a bare
/// variable lookup.
fn request_format_eq(span: Span, fmt: &str) -> Expr {
    let recv = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(Expr::new(span, ExprNode::SelfRef)),
            method: Symbol::from("request_format"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let fmt_sym = Expr::new(
        span,
        ExprNode::Lit {
            value: Literal::Sym {
                value: Symbol::from(fmt),
            },
        },
    );
    Expr::new(
        span,
        ExprNode::Send {
            recv: Some(recv),
            method: Symbol::from("=="),
            args: vec![fmt_sym],
            block: None,
            parenthesized: false,
        },
    )
}

/// Walk `body` and tag terminals with format-aware kwargs:
///   - `render(<sym>, …)` gets a `format: :<fmt>` marker; the kwarg
///     flows into `rewrite_render_to_views`, which strips it and
///     uses it to route to the `<sym>_<fmt>` view + tag the outer
///     render with `content_type: "<mime>"`.
///   - `head(<sym>, …)` gets a `content_type: "<mime>"` kwarg
///     directly. head doesn't go through view rewriting (its body
///     is empty regardless of format), so the lowerer plants the
///     MIME marker here rather than via the render-rewrite path.
fn mark_render_format(body: &Expr, fmt: &str) -> Expr {
    let new_node = match &*body.node {
        ExprNode::Send {
            recv: None,
            method,
            args,
            block,
            parenthesized,
        } if method.as_str() == "render" && args.is_empty() && block.is_none() => {
            // Not left unmarked: the action's own template is named later (`rewrite_render_to_views`), in this arm's format.
            ExprNode::Send {
                recv: None,
                method: method.clone(),
                args: add_format_kwarg(args, fmt, body.span),
                block: None,
                parenthesized: *parenthesized,
            }
        }
        ExprNode::Send {
            recv: None,
            method,
            args,
            block,
            parenthesized,
        } if matches!(method.as_str(), "render" | "render_to_string")
            && !args.is_empty() =>
        {
            // `render action: "stories", layout: false` names its
            // template inside the Hash; the marker joins that Hash.
            let names_template = matches!(&*args[0].node, ExprNode::Hash { entries, .. }
                if entries.iter().any(|(k, _)| matches!(&*k.node,
                    ExprNode::Lit { value: Literal::Sym { value } }
                        if matches!(value.as_str(), "action" | "template"))));
            // `render plain:` / `body:` in a negotiated arm: `respond_to` set the arm's type before the block ran.
            let plain_untyped = matches!(&*args[0].node, ExprNode::Hash { entries, .. }
                if entries.iter().any(|(k, _)| matches!(&*k.node,
                    ExprNode::Lit { value: Literal::Sym { value } } if matches!(value.as_str(), "plain" | "body")))
                && !entries.iter().any(|(k, _)| matches!(&*k.node,
                    ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "content_type")));
            // Respect an explicit `format:` / `formats:` option already passed
            // to `render` / `render_to_string` instead of appending the arm's
            // default after it (where a trailing duplicate would override it).
            // Normalize a literal `formats:` option (`formats: :turbo_stream`
            // or `formats: [:turbo_stream]`) into the singular `format:` marker
            // that downstream template selection reads.
            let (normalized_args, has_explicit_format, rewrote_formats) =
                normalize_explicit_render_format(args);
            if !has_explicit_format
                && (matches!(
                    &*args[0].node,
                    ExprNode::Lit {
                        value: Literal::Sym { .. } | Literal::Str { .. },
                    }
                ) || names_template)
            {
                let new_args = add_format_kwarg(args, fmt, body.span);
                ExprNode::Send {
                    recv: None,
                    method: method.clone(),
                    args: new_args,
                    block: block.clone(),
                    parenthesized: *parenthesized,
                }
            } else if plain_untyped && matches!(fmt, "json" | "turbo_stream" | "js") {
                let mime = if fmt == "js" { mime_for_format(fmt).to_string() } else { format!("{}; charset=utf-8", mime_for_format(fmt)) };
                let base_args = if rewrote_formats { &normalized_args } else { args };
                ExprNode::Send {
                    recv: None,
                    method: method.clone(),
                    args: add_content_type_kwarg(base_args, &mime, body.span),
                    block: block.clone(),
                    parenthesized: *parenthesized,
                }
            } else if rewrote_formats {
                ExprNode::Send {
                    recv: None,
                    method: method.clone(),
                    args: normalized_args,
                    block: block.clone(),
                    parenthesized: *parenthesized,
                }
            } else {
                return body.clone();
            }
        }
        ExprNode::Send {
            recv: None,
            method,
            args,
            block,
            parenthesized,
        } if method.as_str() == "head" && !args.is_empty() => {
            let new_args = add_content_type_kwarg(args, mime_for_format(fmt), body.span);
            ExprNode::Send {
                recv: None,
                method: method.clone(),
                args: new_args,
                block: block.clone(),
                parenthesized: *parenthesized,
            }
        }
        // `self.response_body = …` in a js arm answers the arm's type, which `respond_to` set before the block ran.
        ExprNode::Send { recv: Some(r), method, args, .. }
            if fmt == "js" && method.as_str() == "response_body=" && args.len() == 1 && matches!(&*r.node, ExprNode::SelfRef) =>
        {
            let set_type = Expr::new(
                body.span,
                ExprNode::Send {
                    recv: Some(Expr::new(body.span, ExprNode::SelfRef)),
                    method: Symbol::from("content_type="),
                    args: vec![Expr::new(body.span, ExprNode::Lit { value: Literal::Str { value: mime_for_format(fmt).to_string() } })],
                    block: None,
                    parenthesized: false,
                },
            );
            ExprNode::Seq { exprs: vec![set_type, body.clone()] }
        }
        ExprNode::Seq { exprs } => ExprNode::Seq {
            exprs: exprs.iter().map(|e| mark_render_format(e, fmt)).collect(),
        },
        ExprNode::If {
            cond,
            then_branch,
            else_branch,
        } => ExprNode::If {
            cond: cond.clone(),
            then_branch: mark_render_format(then_branch, fmt),
            else_branch: mark_render_format(else_branch, fmt),
        },
        // Into assignments and blocks, for a feed branch's
        // `content = Rails.cache.fetch("rss") { render_to_string action:
        // "stories", layout: false }` — the render sits in a block, under
        // an assignment. Only the rss/atom/xml marking walks this far;
        // the json/turbo_stream/svg callers keep their exact reach.
        _ if matches!(fmt, "rss" | "atom" | "xml") => {
            let mut out = body.clone();
            out.node.for_each_child_mut(&mut |c| *c = mark_render_format(c, fmt));
            return out;
        }
        _ => return body.clone(),
    };
    Expr::new(body.span, new_node)
}

/// `head(:no_content)` — Rails' answer when an action falls off the end
/// with no template to render.
fn head_no_content(span: Span) -> Expr {
    Expr::new(
        span,
        ExprNode::Send {
            recv: None,
            method: Symbol::from("head"),
            args: vec![Expr::new(
                span,
                ExprNode::Lit { value: Literal::Sym { value: Symbol::from("no_content") } },
            )],
            block: None,
            parenthesized: true,
        },
    )
}

/// Map a Rails format symbol to its canonical MIME string.
///
/// `pub(crate)` so the render-to-views rewrite tags a format-marked
/// render from the same table this one uses — two copies of a MIME
/// string is how the pair drifts.
pub(crate) fn mime_for_format(fmt: &str) -> &'static str {
    match fmt {
        "json" => "application/json",
        // What Turbo sends in `Accept` and expects back on a form
        // submission it drives.
        "turbo_stream" => "text/vnd.turbo-stream.html; charset=utf-8",
        // campfire renders a user's initials as an SVG avatar; the
        // response is an image and browsers treat it as one only with
        // this type.
        "svg" => "image/svg+xml",
        // A service worker (campfire's raw `pwa/service_worker.js`):
        // browsers refuse to register a script served as anything else.
        "js" => "text/javascript; charset=utf-8",
        // Feeds (Mime::Type's registrations): lobsters' /rss.
        "rss" => "application/rss+xml; charset=utf-8",
        "atom" => "application/atom+xml; charset=utf-8",
        "xml" => "application/xml; charset=utf-8",
        // Mastodon's `custom_css#show` — Rails' own Mime::Type
        // registration for `:css`, no charset.
        "css" => "text/css",
        "md" => "text/markdown; charset=utf-8",
        _ => "text/html; charset=utf-8",
    }
}

/// Reverse of [`mime_for_format`], for a bare `render content_type:
/// "<mime>"` (no `formats:`/`format:` marker) to resolve to the
/// format-qualified template the way `formats: :svg` already does —
/// `resolve_formats_only_render` is the caller. Limited to the MIME
/// strings a controller plausibly writes BARE: `mime_for_format`'s own
/// entries that carry no charset suffix, since nobody hand-writes one
/// of those verbatim as a literal.
pub(crate) fn format_for_mime(mime: &str) -> Option<&'static str> {
    match mime {
        "text/css" => Some("css"),
        "application/json" => Some("json"),
        "image/svg+xml" => Some("svg"),
        _ => None,
    }
}

/// Append (or merge into) a trailing kwarg-Hash carrying
/// `content_type: "<mime>"`. Used to tag head call sites in the
/// json branch — render call sites take the format-kwarg path so
/// the view-rewrite layer can decide the MIME.
fn add_content_type_kwarg(args: &[Expr], mime: &str, span: Span) -> Vec<Expr> {
    let pair = (
        Expr::new(
            span,
            ExprNode::Lit {
                value: Literal::Sym {
                    value: Symbol::from("content_type"),
                },
            },
        ),
        Expr::new(
            span,
            ExprNode::Lit {
                value: Literal::Str {
                    value: mime.to_string(),
                },
            },
        ),
    );
    let mut out = args.to_vec();
    if let Some(last) = out.last_mut() {
        // A braced Hash too: `head(status, options = nil)` takes no third argument.
        if let ExprNode::Hash { entries, kwargs } = &*last.node {
            let mut new_entries = entries.clone();
            new_entries.push(pair);
            *last = Expr::new(
                last.span,
                ExprNode::Hash {
                    entries: new_entries,
                    kwargs: *kwargs,
                },
            );
            return out;
        }
    }
    out.push(Expr::new(
        span,
        ExprNode::Hash {
            entries: vec![pair],
            kwargs: true,
        },
    ));
    out
}

/// Check whether `render` / `render_to_string` already carries an explicit
/// `format:` or `formats:` option, normalizing literal `formats:` values
/// (`formats: :turbo_stream`, `formats: [:turbo_stream]`) into the singular
/// `format:` marker consumed by downstream template selection.
fn normalize_explicit_render_format(args: &[Expr]) -> (Vec<Expr>, bool, bool) {
    let mut has_explicit = false;
    let mut rewrote = false;
    let new_args = args
        .iter()
        .map(|arg| {
            let ExprNode::Hash { entries, kwargs } = &*arg.node else {
                return arg.clone();
            };
            let mut changed = false;
            let new_entries: Vec<(Expr, Expr)> = entries
                .iter()
                .map(|(k, v)| {
                    let key_name = match &*k.node {
                        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str()),
                        _ => None,
                    };
                    match key_name {
                        Some("format") => {
                            has_explicit = true;
                            (k.clone(), v.clone())
                        }
                        Some("formats") => {
                            has_explicit = true;
                            let extracted = match &*v.node {
                                ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str()),
                                ExprNode::Lit { value: Literal::Str { value } } => Some(value.as_str()),
                                // Only collapse single-element `formats: [:fmt]` into `format: :fmt`;
                                // multi-element fallback lists (`formats: [:js, :html]`) must remain
                                // intact so template lookup can select the first available template.
                                ExprNode::Array { elements, .. } if elements.len() == 1 => {
                                    match &*elements[0].node {
                                        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str()),
                                        ExprNode::Lit { value: Literal::Str { value } } => Some(value.as_str()),
                                        _ => None,
                                    }
                                }
                                _ => None,
                            };
                            if let Some(name) = extracted {
                                changed = true;
                                rewrote = true;
                                (
                                    Expr::new(
                                        k.span,
                                        ExprNode::Lit { value: Literal::Sym { value: Symbol::from("format") } },
                                    ),
                                    Expr::new(
                                        v.span,
                                        ExprNode::Lit { value: Literal::Sym { value: Symbol::from(name) } },
                                    ),
                                )
                            } else {
                                (k.clone(), v.clone())
                            }
                        }
                        _ => (k.clone(), v.clone()),
                    }
                })
                .collect();
            if changed {
                Expr::new(
                    arg.span,
                    ExprNode::Hash {
                        entries: new_entries,
                        kwargs: *kwargs,
                    },
                )
            } else {
                arg.clone()
            }
        })
        .collect();
    (new_args, has_explicit, rewrote)
}

/// Append (or merge into) a trailing kwarg-Hash carrying `format:
/// :<fmt>`. Render call args have the shape `[symbol, ...kwarg_hash?]`
/// — if a trailing Hash already exists we merge `format:` into it;
/// otherwise we append a new kwarg Hash.
fn add_format_kwarg(args: &[Expr], fmt: &str, span: Span) -> Vec<Expr> {
    let fmt_pair = (
        Expr::new(
            span,
            ExprNode::Lit {
                value: Literal::Sym {
                    value: Symbol::from("format"),
                },
            },
        ),
        Expr::new(
            span,
            ExprNode::Lit {
                value: Literal::Sym {
                    value: Symbol::from(fmt),
                },
            },
        ),
    );
    let mut out = args.to_vec();
    if let Some(last) = out.last_mut() {
        if let ExprNode::Hash { entries, kwargs: true } = &*last.node {
            let mut new_entries = entries.clone();
            new_entries.push(fmt_pair);
            *last = Expr::new(
                last.span,
                ExprNode::Hash {
                    entries: new_entries,
                    kwargs: true,
                },
            );
            return out;
        }
    }
    out.push(Expr::new(
        span,
        ExprNode::Hash {
            entries: vec![fmt_pair],
            kwargs: true,
        },
    ));
    out
}

/// Append a synthesized `render :<action_name>` Send to `body` when
/// `body` has no top-level render / redirect_to / head terminal.
/// Encodes the Rails convention that an action falling off the end
/// renders its eponymous view.
///
/// When `has_json_variant` is true, the synthesized render expands
/// to a format dispatch — `if request_format == :json; render
/// :<action>, format: :json; else; render :<action>; end` — so
/// requests with a stripped `.json` suffix render the
/// `<action>.json.jbuilder` template. Without a json variant the
/// dispatch would reference an undefined `<action>_json` view at
/// emit time, so we only synthesize it when the variant exists.
///
/// Target-neutral — every emitter walking the result sees an explicit
/// terminal that `classify_controller_send` resolves to `Render`.
/// Before this pass, each scaffold template synthesized the terminal
/// ad-hoc at emit time; after, the walker path needs no special case.
/// `variants` are the NON-html formats this action has a template for,
/// in the order they should be tested. Each becomes a
/// `request_format == :<fmt>` arm ahead of the html fallback, so an
/// action with both a jbuilder and a `.turbo_stream.erb` template gets
/// both. Empty means html only.
pub fn synthesize_implicit_render(body: &Expr, action_name: &str, variants: &[&str]) -> Expr {
    synthesize_implicit_render_with_html(body, action_name, variants, true, true, false, false)
}

/// `html_template_exists = false` makes the HTML fallback `head
/// :no_content` instead of a render that would resolve to nothing.
///
/// Rails' `default_render` raises `MissingTemplate` only for an EXPLICIT
/// `render :foo`; falling off the end of an action with no template
/// logs "No template found … rendering head :no_content" and returns
/// 204. We raised in both cases, so campfire's `Messages::Boosts#destroy`
/// — a turbo_stream DELETE with no template, asserting `:success` —
/// died on a template Rails never looks for.
///
/// The explicit path keeps raising, which is what lobsters' about/privacy
/// actions rescue as their normal flow.
///
/// `may_have_responded` guards the render where no terminal is in sight:
/// a conditional GET may have answered 304.
pub fn synthesize_implicit_render_with_html(
    body: &Expr,
    action_name: &str,
    variants: &[&str],
    html_template_exists: bool,
    html_exists: bool,
    negotiate: bool,
    may_have_responded: bool,
) -> Expr {
    synthesize_implicit_render_inner(
        body,
        action_name,
        variants,
        html_template_exists,
        html_exists,
        negotiate,
        may_have_responded,
    )
}

/// Like [`synthesize_implicit_render_with_html`], but always guards the
/// synthesized default render on `performed?` (for actions that may respond
/// through a private helper and are not split into the dispatcher).
pub fn synthesize_guarded_implicit_render(
    body: &Expr,
    action_name: &str,
    variants: &[&str],
    html_template_exists: bool,
    html_exists: bool,
    negotiate: bool,
) -> Expr {
    synthesize_implicit_render_inner(
        body,
        action_name,
        variants,
        html_template_exists,
        html_exists,
        negotiate,
        true,
    )
}

fn synthesize_implicit_render_inner(
    body: &Expr,
    action_name: &str,
    variants: &[&str],
    html_template_exists: bool,
    html_exists: bool,
    negotiate: bool,
    always_guard: bool,
) -> Expr {
    if returns_early(body) && returns_inside_ensure(body) {
        let span = body.span;
        let terminal = implicit_terminal(
            action_name, span, variants, html_template_exists, html_exists, negotiate,
        );
        let raised_sym = Symbol::from("__rh_action_raised");
        let raised_var = || {
            Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: raised_sym.clone() })
        };
        let init_raised = Expr::new(
            span,
            ExprNode::Assign {
                target: LValue::Var { id: crate::ident::VarId(0), name: raised_sym.clone() },
                value: Expr::new(span, ExprNode::Lit { value: Literal::Bool { value: false } }),
            },
        );
        let set_raised = Expr::new(
            span,
            ExprNode::Assign {
                target: LValue::Var { id: crate::ident::VarId(0), name: raised_sym.clone() },
                value: Expr::new(span, ExprNode::Lit { value: Literal::Bool { value: true } }),
            },
        );
        let reraise = Expr::new(
            span,
            ExprNode::Send {
                recv: None,
                method: Symbol::from("raise"),
                args: Vec::new(),
                block: None,
                parenthesized: false,
            },
        );
        let rescue_clause = crate::expr::RescueClause {
            classes: vec![Expr::new(
                span,
                ExprNode::Const { path: vec![Symbol::from("Exception")] },
            )],
            binding: None,
            body: Expr::new(span, ExprNode::Seq { exprs: vec![set_raised, reraise] }),
        };
        let ensure_body = Expr::new(
            span,
            ExprNode::If {
                cond: raised_var(),
                then_branch: Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
                else_branch: performed_guard(span, terminal),
            },
        );
        let wrapped = Expr::new(
            span,
            ExprNode::BeginRescue {
                body: body.clone(),
                rescues: vec![rescue_clause],
                else_branch: None,
                ensure: Some(Box::new(ensure_body)),
                implicit: false,
            },
        );
        return Expr::new(span, ExprNode::Seq { exprs: vec![init_raised, wrapped] });
    }
    let routed;
    let body = if returns_early(body) {
        let terminal = implicit_terminal(action_name, body.span, variants, html_template_exists, html_exists, negotiate);
        routed = render_before_returns(body, &performed_guard(body.span, terminal));
        &routed
    } else {
        body
    };
    if has_toplevel_terminal(body) {
        return body.clone();
    }
    let terminal = implicit_terminal(
        action_name, body.span, variants, html_template_exists, html_exists, negotiate,
    );
    // A body with SOME response terminal that isn't guaranteed at top
    // level (a render inside begin/rescue, or behind a condition the
    // detector can't prove) may already have responded by the time the
    // synthesized default runs — Rails' own default-render check is
    // `performed?`, not syntax. Guard the synthesized render the same
    // way. Bodies with no terminal at all (the common case — every
    // conventional index/show) keep the bare unguarded shape unless a
    // helper or conditional GET may have responded (`always_guard`).
    let terminal = if always_guard || contains_terminal(body) {
        performed_guard(body.span, terminal)
    } else {
        terminal
    };
    append_statement(body, terminal)
}

/// The format choice of an implicit render: the chain that renders
/// `<action>.<fmt>` for the format the request negotiated.
///
/// `negotiate` (ruby-family trees): Rails' `default_render` hands the
/// template lookup `request.formats`, and the first requested format with
/// a template wins, so this is `negotiate_format` over the templates that
/// EXIST, in the order a bare `*/*` expands to (html, js, json,
/// turbo_stream: Mime registration order). A request none of them answers
/// is `UnknownFormat` (406) when the action has some template, and
/// `head :no_content` when it has none. Measured in
/// `tests/support/turbo_respond_to` (the `plain_*` probes). The
/// dispatcher's `request_format` Accept sniff is NOT consulted.
///
/// Otherwise (trees without `negotiate_format`, and callers that know no
/// template set) the legacy `request_format` chain stands.
fn implicit_terminal(
    action_name: &str,
    span: Span,
    variants: &[&str],
    any_template_exists: bool,
    html_exists: bool,
    negotiate: bool,
) -> Expr {
    if !negotiate {
        let mut terminal = html_fallback(action_name, span, variants, any_template_exists, html_exists);
        for fmt in variants.iter().rev() {
            let branch = mark_render_format(&render_symbol_send(action_name, span), fmt);
            terminal = Expr::new(
                span,
                ExprNode::If {
                    cond: request_format_eq(span, fmt),
                    then_branch: branch,
                    else_branch: terminal,
                },
            );
        }
        return terminal;
    }
    let mut order: Vec<&str> = Vec::new();
    if html_exists {
        order.push("html");
    }
    for fmt in ["js", "json", "turbo_stream"] {
        if variants.contains(&fmt) {
            order.push(fmt);
        }
    }
    // The action's other templates (`show.md.erb` under a route pinning `format: "md"`) are candidates too.
    for fmt in variants {
        if !order.contains(fmt) {
            order.push(fmt);
        }
    }
    if order.is_empty() {
        // "No template found": a POST answers 204.
        return head_no_content(span);
    }
    let order_expr = Expr::new(
        span,
        ExprNode::Array {
            elements: order
                .iter()
                .map(|f| Expr::new(span, ExprNode::Lit { value: Literal::Str { value: f.to_string() } }))
                .collect(),
            style: crate::expr::ArrayStyle::Brackets,
        },
    );
    let mut terminal = raise_unknown_format(span);
    for fmt in order.iter().rev() {
        let render = render_symbol_send(action_name, span);
        let branch = if *fmt == "html" { render } else { mark_render_format(&render, fmt) };
        terminal = Expr::new(
            span,
            ExprNode::If {
                cond: negotiated_format_is(span, &order_expr, fmt, true),
                then_branch: branch,
                else_branch: terminal,
            },
        );
    }
    terminal
}

/// What the implicit render does when no variant arm matched — the
/// request is html as far as the arms can tell.
///
/// - An html template exists: render it.
/// - Some other format's template exists (`any_template_exists`):
///   Rails' `default_render` renders a template when one exists for a
///   format the request accepts. A bare `Accept: */*` — an
///   `XMLHttpRequest` or `fetch` that set none, campfire's attachment
///   uploader — accepts every format, so the action's other template
///   renders (`create.turbo_stream.erb` answering an upload, which
///   Rails serves 200). Chosen in Rails' Mime registration order, js
///   before json before turbo_stream. Asked of the controller as
///   `accepts_any_format`, which the dispatcher sets. Any other request
///   keeps the render that resolves to MissingTemplate — Rails'
///   UnknownFormat, approximated (see `controller_to_library`).
/// - No template at all: `head :no_content`, Rails' "No template found".
fn html_fallback(
    action_name: &str,
    span: Span,
    variants: &[&str],
    any_template_exists: bool,
    html_exists: bool,
) -> Expr {
    if html_exists {
        return render_symbol_send(action_name, span);
    }
    if !any_template_exists {
        return head_no_content(span);
    }
    let any_fmt = ["js", "json", "turbo_stream"]
        .into_iter()
        .find(|f| variants.contains(f));
    let Some(fmt) = any_fmt else {
        return render_symbol_send(action_name, span);
    };
    Expr::new(
        span,
        ExprNode::If {
            cond: Expr::new(
                span,
                ExprNode::Send {
                    recv: None,
                    method: Symbol::from("accepts_any_format"),
                    args: Vec::new(),
                    block: None,
                    parenthesized: false,
                },
            ),
            then_branch: mark_render_format(&render_symbol_send(action_name, span), fmt),
            else_branch: render_symbol_send(action_name, span),
        },
    )
}

/// The implicit render as a STANDALONE statement, for an action whose
/// default render has to run in the dispatcher instead of at the end of
/// its own body (see `actions_reached_by_super`).
///
/// ALWAYS guarded on `performed?`, where the in-body form guards only
/// when the body already contains some terminal. The whole reason this
/// variant exists is that something else may have responded first — a
/// subclass that called `super` and then `head :created` — so the guard
/// is the point rather than an optimization.
///
/// Returns `None` when the action's own body always responds; there is
/// no default render to run then, and emitting a dead guarded branch
/// into every dispatcher arm would be noise.
/// Append an ALWAYS-guarded default render, for an action whose tail is
/// about to be moved into the dispatcher.
///
/// `synthesize_implicit_render` guards on `performed?` only when the
/// body already contains some terminal — a sound optimization when the
/// tail stays put, and WRONG here. The reason this tail moves is that
/// something else may respond first: a subclass that called `super` and
/// then `head :created`. Without the guard the dispatcher renders over
/// the response the subclass just produced, and a body with no terminal
/// of its own (the common shape) is exactly the case that lost it.
pub fn synthesize_deferred_implicit_render(
    body: &Expr,
    action_name: &str,
    variants: &[&str],
    html_template_exists: bool,
    html_exists: bool,
    negotiate: bool,
) -> Expr {
    match implicit_render_statement(
        body, action_name, variants, html_template_exists, html_exists, negotiate,
    ) {
        Some(tail) => append_statement(body, tail),
        None => body.clone(),
    }
}

pub fn implicit_render_statement(
    body: &Expr,
    action_name: &str,
    variants: &[&str],
    html_template_exists: bool,
    html_exists: bool,
    negotiate: bool,
) -> Option<Expr> {
    if has_toplevel_terminal(body) && !returns_early(body) {
        return None;
    }
    let terminal = implicit_terminal(
        action_name, body.span, variants, html_template_exists, html_exists, negotiate,
    );
    Some(Expr::new(
        body.span,
        ExprNode::If {
            cond: Expr::new(
                body.span,
                ExprNode::Send {
                    recv: None,
                    method: Symbol::from("performed?"),
                    args: Vec::new(),
                    block: None,
                    parenthesized: false,
                },
            ),
            then_branch: Expr::new(body.span, ExprNode::Lit { value: Literal::Nil }),
            else_branch: terminal,
        },
    ))
}

fn performed_guard(span: crate::span::Span, terminal: Expr) -> Expr {
    Expr::new(
        span,
        ExprNode::If {
            cond: Expr::new(
                span,
                ExprNode::Send { recv: None, method: Symbol::from("performed?"), args: Vec::new(), block: None, parenthesized: false },
            ),
            then_branch: Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
            else_branch: terminal,
        },
    )
}

/// `if performed?; return; end` — the halt guard an inlined filter emits.
/// Its bare `return nil` runs only when a filter has already responded, so it
/// must not count as an unrendered early return.
fn is_performed_halt(cond: &Expr, then_branch: &Expr) -> bool {
    let is_performed = matches!(
        &*cond.node,
        ExprNode::Send { recv, method, args, block: None, .. }
            if method.as_str() == "performed?"
                && args.is_empty()
                && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
    );
    let is_bare_return = matches!(
        &*then_branch.node,
        ExprNode::Return { value } if matches!(&*value.node, ExprNode::Lit { value: Literal::Nil })
    );
    is_performed && is_bare_return
}

/// True when `body` contains an early non-terminal `return` inside the
/// protected region of a `begin ... ensure ... end` block.
fn returns_inside_ensure(body: &Expr) -> bool {
    match &*body.node {
        ExprNode::Lambda { body: inner, .. } if body.cold().format_next_wrapper => {
            returns_inside_ensure(inner)
        }
        ExprNode::Lambda { .. } => false,
        ExprNode::If { cond, then_branch, else_branch } if is_performed_halt(cond, then_branch) => {
            returns_inside_ensure(else_branch)
        }
        ExprNode::BeginRescue { body: inner, rescues, else_branch, ensure: Some(_), .. } => {
            returns_early(inner)
                || rescues.iter().any(|r| returns_early(&r.body))
                || else_branch.as_ref().is_some_and(|e| returns_early(e))
        }
        _ => {
            let mut found = false;
            body.node.for_each_child(&mut |c| found = found || returns_inside_ensure(c));
            found
        }
    }
}

/// A `return` the action makes without responding, outside any block: Rails' `default_render` still runs after it.
fn returns_early(body: &Expr) -> bool {
    match &*body.node {
        ExprNode::Return { value } => !contains_terminal(value),
        ExprNode::Lambda { body: inner, .. } if body.cold().format_next_wrapper => {
            returns_early(inner)
        }
        ExprNode::Lambda { .. } => false,
        ExprNode::If { cond, then_branch, else_branch } if is_performed_halt(cond, then_branch) => {
            returns_early(else_branch)
        }
        _ => {
            let mut found = false;
            body.node.for_each_child(&mut |c| found = found || returns_early(c));
            found
        }
    }
}

/// Each early `return` of `body` runs `guarded`, the default render, first: the appended one is never reached past it.
fn render_before_returns(body: &Expr, guarded: &Expr) -> Expr {
    let mut out = body.clone();
    fn walk(e: &mut Expr, guarded: &Expr) {
        if let ExprNode::If { cond, then_branch, else_branch } = &mut *e.node
            && is_performed_halt(cond, then_branch)
        {
            walk(else_branch, guarded);
            return;
        }
        match &*e.node {
            ExprNode::Lambda { .. } if e.cold().format_next_wrapper => {
                e.node.for_each_child_mut(&mut |c| walk(c, guarded));
            }
            ExprNode::Lambda { .. } => {}
            ExprNode::Return { value } if !contains_terminal(value) => {
                let mut stmts = Vec::new();
                if !matches!(&*value.node, ExprNode::Lit { value: Literal::Nil }) {
                    stmts.push(value.clone());
                }
                stmts.push(guarded.clone());
                stmts.push(Expr::new(e.span, ExprNode::Return { value: Expr::new(e.span, ExprNode::Lit { value: Literal::Nil }) }));
                *e = Expr::new(e.span, ExprNode::Seq { exprs: stmts });
            }
            _ => e.node.for_each_child_mut(&mut |c| walk(c, guarded)),
        }
    }
    walk(&mut out, guarded);
    out
}

/// True when a response terminal (`render` / `redirect_to` / `head` /
/// `respond_to`-with-block) appears ANYWHERE in the body — the signal
/// that the synthesized default render needs a `performed?` guard (see
/// `synthesize_implicit_render`). Deliberately broader than
/// `has_toplevel_terminal`: that one proves a response always happens;
/// this one detects that a response MIGHT already have happened.
/// The sends that RESPOND — after one of these the action has produced
/// its body, and a synthesized default render would write over it.
///
/// `send_data` and `send_file` belong here for exactly the same reason
/// `render` does: both set the body and mark the response performed.
/// Leaving them out is not a missing feature, it is a WRONG one —
/// campfire's account logo picks a stock icon through a two-hop private
/// helper (`send_stock_icon` -> `send_png_file` -> `send_file`), and the
/// unguarded tail then ran `head :no_content` over the PNG that helper
/// had just written. The response was a 204 with an empty body, and the
/// test failed decoding it: "buffer is not in a known format", which
/// names the image library and nothing about the terminal.
const RESPONSE_TERMINALS: &[&str] = &[
    "render",
    "redirect_to",
    "redirect_back",
    "redirect_back_or_to",
    "head",
    "send_data",
    "send_file",
    "render_inertia_json",
    // Always responds: 409 + X-Inertia-Location, or a 302. Without this
    // the implicit `head :no_content` runs second and raises.
    "inertia_location",
];

/// Rails' HTTP auth helpers that render the 401 challenge when the
/// credentials are missing or refused. They MIGHT respond, so a filter
/// calling one needs the preamble's halting check and an action calling
/// one a guarded default render; they are not in `RESPONSE_TERMINALS`
/// because on success they leave the response to the action, so
/// `has_toplevel_terminal` must not count them.
pub const HTTP_AUTH_CHALLENGES: &[&str] = &[
    "authenticate_or_request_with_http_basic",
    "http_basic_authenticate_or_request_with",
    "authenticate_or_request_with_http_token",
    "request_http_basic_authentication",
    "request_http_token_authentication",
];

/// One statement that writes this controller's response: a send in
/// `RESPONSE_TERMINALS`, or an assignment to `self.response_body` (Rails
/// counts an assigned body as performed; campfire's MessagesController
/// and CachedResponses serve a prebuilt page that way). Shared by the
/// implicit-render guard here and the filter halting check in
/// `controller_to_library`, so the two cannot disagree about what a
/// response is.
pub fn is_response_terminal(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Send { recv: None, method, .. } => RESPONSE_TERMINALS.contains(&method.as_str()),
        // `self.render …` / `self.redirect_to …` are the same terminals.
        ExprNode::Send { recv: Some(r), method, args, .. } => {
            matches!(&*r.node, ExprNode::SelfRef)
                && (RESPONSE_TERMINALS.contains(&method.as_str())
                    || (method.as_str() == "response_body="
                        && !args.first().is_some_and(is_nil_literal)))
        }
        // `self.response_body = nil` clears the body and performs
        // nothing, so the action's implicit render still runs.
        ExprNode::Assign { target: crate::expr::LValue::Attr { recv, name }, value } => {
            matches!(&*recv.node, ExprNode::SelfRef)
                && name.as_str() == "response_body"
                && !is_nil_literal(value)
        }
        _ => false,
    }
}

fn is_nil_literal(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Lit { value: Literal::Nil })
}

fn contains_terminal(body: &Expr) -> bool {
    fn walk(e: &Expr, found: &mut bool) {
        if *found {
            return;
        }
        if is_response_terminal(e) {
            *found = true;
            return;
        }
        if let ExprNode::Send { recv: None, method, block, .. } = &*e.node {
            if HTTP_AUTH_CHALLENGES.contains(&method.as_str())
                || (method.as_str() == "respond_to" && block.is_some())
            {
                *found = true;
                return;
            }
        }
        e.node.for_each_child(&mut |c| walk(c, found));
    }
    let mut found = false;
    walk(body, &mut found);
    found
}

/// True when `body` is guaranteed to hit a response-terminal
/// (`render` / `redirect_to` / `head` / `respond_to`) at its top
/// level — including every branch of the final if/else, since both
/// branches must terminate for the action to have a response. A
/// `respond_to` block counts as terminal because the emitter's
/// SendKind render table expands it into per-format terminals.
pub fn has_toplevel_terminal(body: &Expr) -> bool {
    match &*body.node {
        // Not the last alone: `ingest::response_values` writes the value read past the response call.
        ExprNode::Seq { exprs } => match exprs.as_slice() {
            [.., call, value] if value.span.is_synthetic() && is_response_terminal(call) => true,
            _ => exprs.last().map_or(false, has_toplevel_terminal),
        },
        ExprNode::Send { recv: None, method, block, .. }
            if method.as_str() == "respond_to" && block.is_some() => true,
        ExprNode::If { then_branch, else_branch, .. } => {
            has_toplevel_terminal(then_branch) && has_toplevel_terminal(else_branch)
        }
        // A `raise` leaves the action: nothing falls off the end after
        // it, so no default render belongs behind it. The lowered
        // `respond_to` ends its arms in `raise UnknownFormat`.
        ExprNode::Raise { .. } => true,
        _ => is_response_terminal(body),
    }
}

/// Build a synthetic `render :<name>` Send with the given span.
/// Used by `synthesize_implicit_render`; span is inherited from the
/// containing body so diagnostics / effect annotations point at a
/// meaningful location rather than a free-floating synthetic span.
fn render_symbol_send(action_name: &str, span: crate::span::Span) -> Expr {
    let sym = Expr::new(
        span,
        ExprNode::Lit {
            value: Literal::Sym { value: Symbol::from(action_name) },
        },
    );
    Expr::new(
        span,
        ExprNode::Send {
            recv: None,
            method: Symbol::from("render"),
            args: vec![sym],
            block: None,
            parenthesized: false,
        },
    )
}

/// Append `tail` as the final statement of `body`. If `body` is
/// already a `Seq`, the result is a `Seq` with one more element;
/// otherwise the result wraps both in a new `Seq`.
fn append_statement(body: &Expr, tail: Expr) -> Expr {
    let mut exprs = match &*body.node {
        ExprNode::Seq { exprs } => exprs.clone(),
        _ => vec![body.clone()],
    };
    exprs.push(tail);
    Expr::new(body.span, ExprNode::Seq { exprs })
}

/// Apply the full pre-emit normalization pipeline to an action
/// body — the canonical three-pass sequence every target emitter
/// runs verbatim before walking. Returns a new `Expr`; the input
/// body is untouched.
///
///   1. `resolve_before_actions` — inline `before_action` callback
///      bodies into each action that uses them.
///   2. `unwrap_respond_to` — flatten `respond_to { format.html {…}
///      format.json {…} }` blocks to just their HTML branch.
///   3. `synthesize_implicit_render` — append `render :<action>`
///      when the body has no explicit response terminal.
///
/// Per-target ivar/params rewrites happen AFTER this pipeline
/// (e.g. TS's `rewrite_for_controller`), since the rewrite shape
/// differs between targets (JS-friendly `context.params.k` vs
/// Rust's axum-extractor locals).
pub fn normalize_action_body(
    controller: &Controller,
    action_name: &str,
    body: &Expr,
) -> Expr {
    let with_callbacks = resolve_before_actions(controller, action_name, body);
    let flattened = unwrap_respond_to(&with_callbacks);
    synthesize_implicit_render(&flattened, action_name, /*variants=*/ &[])
}

/// True when `body` is an empty `Seq` or a `nil` literal — the two
/// shapes every walker needs to recognize so `if cond; A; end` with
/// no else-branch doesn't emit a spurious empty `else { }` block.
pub fn is_empty_body(body: &Expr) -> bool {
    matches!(&*body.node, ExprNode::Seq { exprs } if exprs.is_empty())
        || matches!(&*body.node, ExprNode::Lit { value: Literal::Nil })
}
