//! Native Sidekiq workers under `queue_adapter :sidekiq`: a class that
//! includes `Sidekiq::Job` or `Sidekiq::Worker` pushes its jobs to Redis
//! in Sidekiq's own envelope, the way Sidekiq 8.1's client writes them,
//! instead of running them inline as it does for every other app.
//!
//! Four halves, run where `job_payload`'s are:
//!
//! - [`fold_sites`] rewrites each enqueue of a worker into one call,
//!   `W.perform_async_with(at, queue, retry, shape, argc, args…)`:
//!   `perform_async`, `perform_in` / `perform_at`, and any chain of
//!   literal `set(queue:, wait:, wait_until:, retry:)` before one of
//!   them. `at` is the interval or epoch the call names (0.0 for none),
//!   still to go through Sidekiq's rule for which it is; `queue` and
//!   `retry` are a `set` override or "" for the class's own; `shape` is
//!   how Sidekiq builds the envelope: 0 through its `Setter` (`args`
//!   before `class`), 1 for a bare class-side `perform_in` /
//!   `perform_at` (`class` before `args`), 2 for one job of a bulk push,
//!   held for its batch; `argc` is how many arguments the call passed,
//!   since Sidekiq writes only those.
//!   Run from `job_class_side`, on every target.
//! - [`plan_workers`] works out a [`NativePlan`] per worker from those
//!   call sites: the JSON codec for each of `perform`'s parameters, and
//!   the envelope's head from the class's literal `sidekiq_options`
//!   (its ancestors' first). Recorded on `App::native_plans`.
//! - [`apply_ruby`] rewrites the enqueue arm of each planned worker's
//!   `perform_async` and `perform_async_with` from the Proc to
//!   `JobRegistry.push_native_<worker>(…)`, and files the planning
//!   errors. Ruby emitter only, as `job_payload::apply_ruby`.
//! - [`registry_source`] writes each `push_native_<worker>` into
//!   `JobRegistry`, beside the ActiveJob writers, and
//!   [`perform_native_source`] the `perform_native` arm Roundhouse's
//!   worker runs a popped job through, reading each argument back with
//!   the same codec. A codec it can't read back ([`unreadable`]) is an
//!   error at the enqueue.
//!
//! The bytes are held to a recording of real Sidekiq 8.1.7
//! (`tests/sidekiq_native/sidekiq.json`) by
//! `tests/emit_and_run/sidekiq_native_push.rs`.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::app::App;
use crate::dialect::{LibraryClass, MethodDef, MethodReceiver};
use crate::diagnostic::{Diagnostic, Severity};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::Symbol;
use crate::span::Span;
use crate::ty::Ty;

/// How one of `perform`'s arguments is written as native JSON.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum NativeCodec {
    Bool,
    Int,
    Float,
    Str,
    /// Only ever `nil` at the call sites.
    Null,
    /// A value of the inner codec, or `nil`.
    Nullable(Box<NativeCodec>),
    Array(Box<NativeCodec>),
    /// A Hash with String keys.
    Hash(Box<NativeCodec>),
    /// Any JSON scalar, its kind known only when it is written: a
    /// String, Integer, Float, true, false or nil. Call sites that pass
    /// different scalars here, or a Hash whose values are different
    /// scalars, as Sidekiq accepts.
    Scalar,
    /// No call site passes this (optional) parameter, so it is never
    /// written: the argument list stops before it. Inside an Array or a
    /// Hash while planning, an element type still unknown (an empty
    /// literal), which a join with another site fills.
    Omitted,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NativeParam {
    pub name: Symbol,
    pub codec: NativeCodec,
    /// `perform` gives it a default, so a job may stop before it.
    #[serde(default)]
    pub optional: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NativePlan {
    /// `ActivityPub::DeliveryWorker`.
    pub worker: String,
    /// The envelope's `retry`, as JSON text (`true` by default).
    pub retry: String,
    /// The class's queue (`default` by default).
    pub queue: String,
    /// The class's other literal `sidekiq_options`, in the order Sidekiq
    /// writes them, as `,"key":value` JSON text.
    pub extra: String,
    pub params: Vec<NativeParam>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row: Option<NativeCodec>,
    /// Set when the worker can't be pushed: why. `params` is then empty.
    pub fallback: Option<String>,
    /// The call site the fallback is about, when one is: where its error is filed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_site: Option<Span>,
}

impl NativePlan {
    pub fn is_payload(&self) -> bool {
        self.fallback.is_none()
    }

    pub fn suffix(&self) -> String {
        suffix(&self.worker)
    }
}

/// The `sidekiq_options` keys the worker or the envelope's readers act
/// on. Any other literal key is still carried, as Sidekiq carries it,
/// with a warning that nothing here honors it.
const HONORED_KEYS: &[&str] = &["queue", "retry", "dead", "backtrace", "retry_queue", "retry_for"];

/// A worker's literal `sidekiq_options`, its ancestors' first and a later
/// key replacing an earlier one in place, each value as JSON text. Plus
/// the diagnostics:
///
/// - an error for a `sidekiq_options` that isn't one literal Hash, and
///   for an honored key (`queue:`, `retry:`, …) whose value isn't a
///   literal, the worker's own or inherited: the push would write the
///   default in its place, so the job would go to another queue or retry
///   another way;
/// - a warning for any other key whose value isn't a literal (not
///   carried), the worker's own or inherited, and for a key of its own
///   that is carried but not honored.
pub fn options(app: &App, lc: &LibraryClass) -> (Vec<(String, String)>, Vec<Diagnostic>) {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut diags = Vec::new();
    let worker = lc.name.0.as_str();
    for class in ancestry(app, lc).iter().rev() {
        let own = class.name == lc.name;
        let whose = if own { String::new() } else { format!(" (inherited from `{}`)", class.name.0.as_str()) };
        for call in class.calls() {
            let ExprNode::Send { recv: None, method, args, block: None, .. } = &*call.node else { continue };
            if method.as_str() != "sidekiq_options" {
                continue;
            }
            let entries = match args.as_slice() {
                [] => continue,
                [opts] => match &*opts.node {
                    ExprNode::Hash { entries, .. } => Some(entries),
                    _ => None,
                },
                _ => None,
            };
            let Some(entries) = entries else {
                diags.push(error(
                    call.span,
                    "worker-options",
                    "options not a literal Hash",
                    format!(
                        "sidekiq_native: `{worker}`'s sidekiq_options{whose} is not one literal Hash, so its queue and retry can't be known; under queue_adapter :sidekiq the push writes them into the envelope"
                    ),
                ));
                continue;
            };
            for (k, v) in entries {
                let key = match &*k.node {
                    ExprNode::Lit { value: Literal::Sym { value } } => value.as_str().to_string(),
                    ExprNode::Lit { value: Literal::Str { value } } => value.clone(),
                    _ => {
                        // Not skipped: a computed key may name `queue` or `retry`, and the push would write the default.
                        diags.push(error(
                            k.span,
                            "worker-options",
                            "not a literal option",
                            format!(
                                "sidekiq_native: `{worker}`'s sidekiq_options{whose} has a key that is not a literal Symbol or String, so it may name the queue or retry; under queue_adapter :sidekiq the push writes them into the envelope"
                            ),
                        ));
                        continue;
                    }
                };
                let Some(json) = literal_json(v) else {
                    if HONORED_KEYS.contains(&key.as_str()) {
                        diags.push(error(
                            k.span,
                            "worker-options",
                            "not a literal option",
                            format!(
                                "sidekiq_native: `{worker}`'s sidekiq_options `{key}:`{whose} is not a literal; under queue_adapter :sidekiq the push writes it into the envelope, and would write the default in its place"
                            ),
                        ));
                    } else {
                        diags.push(warning(
                            k.span,
                            "worker-options",
                            "not a literal option",
                            format!(
                                "sidekiq_native: `{worker}`'s sidekiq_options `{key}:`{whose} is not a literal, so it is not carried into the envelope"
                            ),
                        ));
                    }
                    continue;
                };
                if own && !HONORED_KEYS.contains(&key.as_str()) {
                    diags.push(warning(
                        k.span,
                        "worker-options",
                        "option carried, not honored",
                        format!(
                            "sidekiq_native: `{}`'s sidekiq_options `{key}:` is carried into the envelope; no middleware honors it here",
                            lc.name.0.as_str()
                        ),
                    ));
                }
                match out.iter_mut().find(|(have, _)| *have == key) {
                    Some(slot) => slot.1 = json,
                    None => out.push((key, json)),
                }
            }
        }
    }
    (out, diags)
}

/// A literal as the JSON Sidekiq writes for it: Symbols as Strings.
fn literal_json(e: &Expr) -> Option<String> {
    match &*e.node {
        ExprNode::Lit { value } => match value {
            Literal::Nil => Some("null".to_string()),
            Literal::Bool { value } => Some(value.to_string()),
            Literal::Int { value } => Some(value.to_string()),
            Literal::Float { value } if value.is_finite() => Some(ruby_float(*value)),
            Literal::Str { value } => Some(json_str(value)),
            Literal::Sym { value } => Some(json_str(value.as_str())),
            _ => None,
        },
        ExprNode::Array { elements, .. } => {
            let parts: Option<Vec<String>> = elements.iter().map(literal_json).collect();
            Some(format!("[{}]", parts?.join(",")))
        }
        _ => None,
    }
}

fn json_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string())
}

fn ruby_float(v: f64) -> String {
    let s = v.to_string();
    if s.contains('.') || s.contains('e') { s } else { format!("{s}.0") }
}

/// The class, then its parents within the ingested set.
fn ancestry<'a>(app: &'a App, lc: &'a LibraryClass) -> Vec<&'a LibraryClass> {
    let mut out = vec![lc];
    let mut cursor = lc.parent.clone();
    while let Some(p) = cursor {
        if out.iter().any(|c| c.name == p) {
            break;
        }
        let Some(parent) = app.library_classes.iter().find(|c| c.name == p) else { break };
        out.push(parent);
        cursor = parent.parent.clone();
    }
    out
}

/// Where a worker's own `perform_async` comes from: the method, and the
/// module it extends that provides it, if it isn't defined on the class
/// or an ancestor.
pub struct OwnAsync {
    pub span: Span,
    pub module: Option<String>,
    /// `perform_async_with` rather than `perform_async`: the name the native push generates.
    pub reserved: bool,
}

/// The workers in `workers` that have a class-side `perform_async` of
/// their own: defined on the class or an ancestor, or an instance method
/// of an app module one of them `extend`s. Their calls aren't folded, so
/// they keep dispatching to it; enqueueing one under `:sidekiq` is an
/// error ([`own_perform_async_error`]). A module the app doesn't define
/// (a gem's) isn't looked into.
pub fn own_perform_async(app: &App, workers: &BTreeSet<String>) -> std::collections::BTreeMap<String, OwnAsync> {
    let defined = |c: &LibraryClass, receiver: MethodReceiver| {
        c.methods.iter().find(|m| m.receiver == receiver && m.name.as_str() == "perform_async").map(|m| m.name_span)
    };
    let reserved = |c: &LibraryClass| {
        c.methods
            .iter()
            .find(|m| m.receiver == MethodReceiver::Class && m.name.as_str() == "perform_async_with")
            .map(|m| m.name_span)
    };
    // As Ruby resolves a constant in a class body: nested in the class,
    // then in each enclosing namespace, innermost first, then at the top
    // level. A leading `::` names the top level only.
    let module_named = |owner: &str, path: &[Symbol]| -> Option<&LibraryClass> {
        let written = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
        let rooted = path.first().is_some_and(|s| s.as_str().is_empty());
        let mut candidates: Vec<String> = Vec::new();
        if !rooted {
            let mut scope: Vec<&str> = owner.split("::").collect();
            while !scope.is_empty() {
                candidates.push(format!("{}::{written}", scope.join("::")));
                scope.pop();
            }
        }
        candidates.push(written);
        candidates
            .iter()
            .find_map(|name| app.library_classes.iter().find(|c| c.is_module && c.name.0.as_str() == name.as_str()))
    };
    app.library_classes
        .iter()
        .filter(|lc| workers.contains(lc.name.0.as_str()))
        .filter_map(|lc| {
            let found = ancestry(app, lc).into_iter().find_map(|c| {
                if let Some(span) = defined(c, MethodReceiver::Class) {
                    return Some(OwnAsync { span, module: None, reserved: false });
                }
                if let Some(span) = reserved(c) {
                    return Some(OwnAsync { span, module: None, reserved: true });
                }
                c.calls().rev().find_map(|call| {
                    let ExprNode::Send { recv: None, method, args, .. } = &*call.node else { return None };
                    if method.as_str() != "extend" {
                        return None;
                    }
                    args.iter().rev().find_map(|a| {
                        let ExprNode::Const { path } = &*a.node else { return None };
                        let module = module_named(c.name.0.as_str(), path)?;
                        let span = defined(module, MethodReceiver::Instance)?;
                        Some(OwnAsync { span, module: Some(module.name.0.as_str().to_string()), reserved: false })
                    })
                })
            })?;
            Some((lc.name.0.as_str().to_string(), found))
        })
        .collect()
}

/// A worker with its own `perform_async`, enqueued under `:sidekiq`: its
/// jobs would run where that method sends them, not in Redis.
pub fn own_perform_async_error(worker: &str, own: &OwnAsync) -> Diagnostic {
    let has = match &own.module {
        None if own.reserved => "defines its own `perform_async_with`, the name the native push generates,".to_string(),
        None => "defines its own `perform_async`".to_string(),
        Some(module) => format!("gets its own `perform_async` from `{module}`"),
    };
    error(
        own.span,
        "job-own-perform-async",
        "own perform_async not lowered",
        format!(
            "sidekiq_native: `{worker}` {has}, which isn't lowered to a push; under queue_adapter :sidekiq its jobs must be pushed to Redis in Sidekiq's envelope"
        ),
    )
}

/// The `perform` a worker runs: its own, or the nearest ancestor's.
pub fn inherited_perform(app: &App, lc: &LibraryClass) -> Option<MethodDef> {
    ancestry(app, lc).into_iter().find_map(|c| {
        c.methods
            .iter()
            .find(|m| m.receiver == MethodReceiver::Instance && m.name.as_str() == "perform")
            .cloned()
    })
}

fn warning(span: Span, key: &str, reason: &str, message: String) -> Diagnostic {
    crate::lower::residue_diagnostic("sidekiq_native", key, span, reason, message)
}

fn error(span: Span, key: &str, reason: &str, message: String) -> Diagnostic {
    let mut d = warning(span, key, reason, message);
    d.severity = Severity::Error;
    d
}

// ---- Folding the call sites ------------------------------------------

/// The number of lead arguments `perform_async_with` takes before the
/// job's own.
pub const LEAD: usize = 5;

/// `perform_async_with`'s `shape`: through Sidekiq's `Setter` (`args`
/// before `class`).
const SHAPE_SETTER: i64 = 0;
/// A bare class-side `perform_in` / `perform_at` (`class` before `args`).
const SHAPE_CLASS_SIDE: i64 = 1;
/// One job of a bulk push: held for its batch, and only such a job is.
const SHAPE_BULK_ITEM: i64 = 2;

/// What [`fold_sites`] did: the workers it folded a call for, and each
/// `set(...)` it couldn't honor.
#[derive(Default)]
pub struct NativeFolds {
    pub workers: BTreeSet<String>,
    /// The workers a bulk push was folded for, which get
    /// `push_bulk_begin` and `push_bulk_end`.
    pub bulk: BTreeSet<String>,
    pub rejected: Vec<Span>,
    pub rejected_bulk: Vec<Span>,
    pub drains: bool,
    /// The workers an enqueue that splats its arguments names: not folded, but still a call of the worker's.
    pub splatted: BTreeSet<String>,
}

fn typed(span: Span, node: ExprNode, ty: Ty) -> Expr {
    let mut e = Expr::new(span, node);
    e.ty = Some(ty);
    e
}

fn float_lit(span: Span, v: f64) -> Expr {
    typed(span, ExprNode::Lit { value: Literal::Float { value: v } }, Ty::Float)
}

fn str_lit(span: Span, v: &str) -> Expr {
    typed(span, ExprNode::Lit { value: Literal::Str { value: v.to_string() } }, Ty::Str)
}

fn int_lit(span: Span, v: i64) -> Expr {
    typed(span, ExprNode::Lit { value: Literal::Int { value: v } }, Ty::Int)
}

fn send(span: Span, recv: Expr, method: &str, args: Vec<Expr>, ty: Ty) -> Expr {
    typed(
        span,
        ExprNode::Send { recv: Some(recv), method: Symbol::from(method), args, block: None, parenthesized: false },
        ty,
    )
}

/// An interval or epoch as a Float: a literal number or Duration folded
/// here (so a target with no Duration still gets a plain Float), anything
/// else through `to_f`, which an Integer, a Float, a Duration and a Time
/// all answer.
fn seconds(v: &Expr) -> Expr {
    let span = v.span;
    match &*v.node {
        ExprNode::Lit { value: Literal::Int { value } } => float_lit(span, *value as f64),
        ExprNode::Lit { value: Literal::Float { value } } => float_lit(span, *value),
        _ => match super::duration::literal_seconds(v) {
            Some(n) => float_lit(span, n as f64),
            None => send(span, v.clone(), "to_f", vec![], Ty::Float),
        },
    }
}

/// `SidekiqPush.later_at(held, at)`: Sidekiq's `Setter#at`, which takes a later delay only when it lands in the future.
fn later_at(held: Expr, at: Expr) -> Expr {
    let span = at.span;
    let recv = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("SidekiqPush")] });
    send(span, recv, "later_at", vec![held, at], Ty::Float)
}

/// The options a chain of `set(...)` calls leaves, later ones winning as
/// Sidekiq's `Setter` merges them.
struct SetOptions {
    at: Option<Expr>,
    queue: Option<Expr>,
    retry: Option<String>,
}

/// `None` when a `set` isn't literal Symbol keys among `queue:`,
/// `wait:`, `wait_until:` and `retry:` (a literal Boolean or Integer).
fn set_options(sets: &[&[Expr]]) -> Option<SetOptions> {
    let mut out = SetOptions { at: None, queue: None, retry: None };
    for args in sets {
        let [opts] = args else { return None };
        let ExprNode::Hash { entries, .. } = &*opts.node else { return None };
        let mut wait = None;
        let mut wait_until = None;
        for (k, v) in entries {
            let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else { return None };
            match key.as_str() {
                "wait" => wait = Some(seconds(v)),
                "wait_until" => wait_until = Some(seconds(v)),
                "queue" => {
                    out.queue = Some(match &*v.node {
                        ExprNode::Lit { value: Literal::Str { value } } => str_lit(v.span, value),
                        ExprNode::Lit { value: Literal::Sym { value } } => str_lit(v.span, value.as_str()),
                        _ => send(v.span, v.clone(), "to_s", vec![], Ty::Str),
                    })
                }
                "retry" => match &*v.node {
                    ExprNode::Lit { value: Literal::Bool { value } } => out.retry = Some(value.to_string()),
                    ExprNode::Lit { value: Literal::Int { value } } => out.retry = Some(value.to_string()),
                    _ => return None,
                },
                _ => return None,
            }
        }
        // `wait_until:` wins over `wait:` in one `set`: the Setter reads
        // `wait_until` first.
        if let Some(at) = wait_until.or(wait) {
            out.at = Some(match out.at.take() {
                None => at,
                Some(held) => later_at(held, at),
            });
        }
    }
    Some(out)
}

/// Fold every enqueue of a worker in `async_workers` (and, for a bare
/// `perform_in` / `perform_at`, in `delay_workers`: those that don't
/// define their own) into `W.perform_async_with(...)`. A call that
/// splats its arguments is left alone, since its count isn't known.
pub fn fold_sites(
    e: &mut Expr,
    async_workers: &BTreeSet<String>,
    delay_workers: &BTreeSet<String>,
    folds: &mut NativeFolds,
    models: &NativeModels,
) {
    let mut env = Vec::new();
    fold_in(e, async_workers, delay_workers, folds, models, &mut env);
}

/// Each model's column types, for typing a bulk push's item.
#[derive(Default)]
pub struct NativeModels {
    columns: BTreeMap<String, BTreeMap<String, Ty>>,
}

pub fn native_models(app: &App) -> NativeModels {
    let mut columns = BTreeMap::new();
    for m in &app.models {
        let mut cols: BTreeMap<String, Ty> =
            m.attributes.fields.iter().map(|(k, v)| (k.as_str().to_string(), v.clone())).collect();
        cols.entry("id".to_string()).or_insert(Ty::Int);
        columns.insert(m.name.0.as_str().to_string(), cols);
    }
    NativeModels { columns }
}

/// The methods that keep a query's or a list's model: the chain from
/// `Status.where(…)` or `account.follow_requests` through to a batch.
const MODEL_CHAIN: &[&str] = &[
    "where", "not", "or", "order", "reorder", "preload", "includes", "eager_load", "joins", "left_joins", "limit",
    "offset", "all", "unscoped", "select", "filter", "reject", "to_a", "distinct", "merge", "sort_by", "uniq", "compact",
];

/// The model whose records `list` holds: from its type (an Array of a
/// model's records, or a relation), a local bound to one, a
/// `find_in_batches` batch, or a query chain on a model class.
fn list_model(list: &Expr, models: &NativeModels, env: &[(Symbol, String)]) -> Option<String> {
    let known = |id: &str| models.columns.contains_key(id).then(|| id.to_string());
    match &list.ty {
        Some(Ty::Array { elem }) => {
            if let Ty::Class { id, .. } = &**elem
                && let Some(m) = known(id.0.as_str())
            {
                return Some(m);
            }
        }
        Some(Ty::Relation { of }) => {
            if let Some(m) = known(of.0.as_str()) {
                return Some(m);
            }
        }
        _ => {}
    }
    match &*list.node {
        ExprNode::Var { name, .. } => env.iter().rev().find(|(n, _)| n == name).map(|(_, m)| m.clone()).filter(|m| !m.is_empty()),
        ExprNode::Const { path } => {
            let name = path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::");
            known(name.trim_start_matches("::"))
        }
        ExprNode::Send { recv: Some(r), method, .. } if MODEL_CHAIN.contains(&method.as_str()) => list_model(r, models, env),
        _ => None,
    }
}

fn assigned_locals(e: &Expr, out: &mut Vec<Symbol>) {
    if let ExprNode::Assign { target: crate::expr::LValue::Var { name, .. }, .. }
    | ExprNode::OpAssign { target: crate::expr::LValue::Var { name, .. }, .. } = &*e.node
    {
        out.push(name.clone());
    }
    e.node.for_each_child(&mut |c| assigned_locals(c, out));
}

fn fold_in(
    e: &mut Expr,
    async_workers: &BTreeSet<String>,
    delay_workers: &BTreeSet<String>,
    folds: &mut NativeFolds,
    models: &NativeModels,
    env: &mut Vec<(Symbol, String)>,
) {
    let mark = env.len();
    // `<list>.find_in_batches do |batch|`: the batch holds the list's records.
    if let ExprNode::Send { recv: Some(r), method, block: Some(b), .. } = &*e.node
        && matches!(method.as_str(), "find_in_batches" | "in_batches")
        && let ExprNode::Lambda { params, .. } = &*b.node
        && let Some(p) = params.first()
        && let Some(m) = list_model(r, models, env)
    {
        env.push((p.clone(), m));
    }
    let worker_of = |r: &Expr, set: &BTreeSet<String>| -> Option<String> {
        let ExprNode::Const { path } = &*r.node else { return None };
        let name = path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::");
        let name = name.trim_start_matches("::").to_string();
        set.contains(&name).then_some(name)
    };
    let mut replacement: Option<Expr> = fold_bulk(e, async_workers, folds, models, env);
    if let ExprNode::Send { recv: Some(recv), method, args, .. } = &*e.node
        && matches!(method.as_str(), "perform_async" | "perform_in" | "perform_at")
        && args.iter().any(|a| matches!(&*a.node, ExprNode::Splat { .. } | ExprNode::KeywordSplat { .. }))
    {
        let mut base = recv;
        while let ExprNode::Send { recv: Some(inner), method: m, .. } = &*base.node
            && m.as_str() == "set"
        {
            base = inner;
        }
        if let Some(worker) = worker_of(base, async_workers).or_else(|| worker_of(base, delay_workers)) {
            folds.splatted.insert(worker);
        }
    }
    if replacement.is_none()
        && let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*e.node
        && matches!(method.as_str(), "perform_async" | "perform_in" | "perform_at")
        && !args.iter().any(|a| matches!(&*a.node, ExprNode::Splat { .. } | ExprNode::KeywordSplat { .. }))
    {
        let delayed = method.as_str() != "perform_async";
        // Unwind `W.set(a).set(b)` to `W` and its sets, innermost first.
        let mut sets: Vec<&[Expr]> = Vec::new();
        let mut base = recv;
        while let ExprNode::Send { recv: Some(inner), method: m, args: set_args, block: None, .. } = &*base.node
            && m.as_str() == "set"
        {
            sets.push(set_args.as_slice());
            base = inner;
        }
        sets.reverse();
        // A `set` chain is the Setter's whichever entry point ends it,
        // so a worker's own class-side `perform_in` doesn't apply.
        let eligible = if delayed && sets.is_empty() { delay_workers } else { async_workers };
        if let Some(worker) = worker_of(base, eligible)
            && (!delayed || !args.is_empty())
        {
            let span = e.span;
            let parsed = if sets.is_empty() {
                Some(SetOptions { at: None, queue: None, retry: None })
            } else {
                set_options(&sets)
            };
            match parsed {
                None => folds.rejected.push(recv.span),
                Some(opts) => {
                    let mut own: Vec<Expr> = args.clone();
                    let at = if delayed {
                        let delay = seconds(&own.remove(0));
                        Some(match opts.at {
                            None => delay,
                            Some(held) => later_at(held, delay),
                        })
                    } else {
                        opts.at
                    };
                    let at = at.unwrap_or_else(|| float_lit(span, 0.0));
                    let queue = opts.queue.unwrap_or_else(|| str_lit(span, ""));
                    let retry = str_lit(span, opts.retry.as_deref().unwrap_or(""));
                    let shape = int_lit(span, if delayed && sets.is_empty() { SHAPE_CLASS_SIDE } else { SHAPE_SETTER });
                    let argc = int_lit(span, own.len() as i64);
                    let mut all = vec![at, queue, retry, shape, argc];
                    all.extend(own);
                    let mut call = Expr::new(
                        span,
                        ExprNode::Send {
                            recv: Some(base.clone()),
                            method: Symbol::from("perform_async_with"),
                            args: all,
                            block: None,
                            parenthesized: true,
                        },
                    );
                    call.ty = Some(jid_ty());
                    folds.workers.insert(worker);
                    replacement = Some(call);
                }
            }
        }
    }
    if let Some(r) = replacement {
        *e = r;
    }
    e.node.for_each_child_mut(&mut |c| fold_in(c, async_workers, delay_workers, folds, models, env));
    env.truncate(mark);
    // A local assigned inside (an `if` branch, a block) may hold another model's records after it, or none: its
    // earlier model no longer stands.
    let mut assigned = Vec::new();
    e.node.for_each_child(&mut |c| assigned_locals(c, &mut assigned));
    for name in assigned {
        if env.iter().any(|(n, _)| *n == name) {
            env.push((name, String::new()));
        }
    }
    // `kept = Status.where(…).reject { … }`: later reads of `kept` hold
    // the same model's records.
    if let ExprNode::Assign { target: crate::expr::LValue::Var { name, .. }, value } = &*e.node
        && let Some(m) = list_model(value, models, env)
    {
        env.push((name.clone(), m));
    }
}

/// What a push answers: the job id, nil for a job a bulk push holds and on a target without the push.
pub(crate) fn jid_ty() -> Ty {
    Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() }
}

/// What a bulk push answers: its jobs' ids.
pub(crate) fn jids_ty() -> Ty {
    Ty::Array { elem: std::sync::Arc::new(Ty::Str) }
}

/// `perform_async_with(0.0, <queue>, <retry>, 2, argc, row…)` on
/// `worker`: one job of a bulk push.
fn async_with_call(span: Span, worker: &Expr, queue: Expr, retry: &str, row: Vec<Expr>) -> Expr {
    let mut all = vec![float_lit(span, 0.0), queue, str_lit(span, retry), int_lit(span, SHAPE_BULK_ITEM), int_lit(span, row.len() as i64)];
    all.extend(row);
    typed(
        span,
        ExprNode::Send {
            recv: Some(worker.clone()),
            method: Symbol::from("perform_async_with"),
            args: all,
            block: None,
            parenthesized: true,
        },
        jid_ty(),
    )
}

/// The trailing `name: <Integer literal>` of a bulk call, if it has one.
/// `Err` when the call ends in some other Hash.
fn bulk_limit(args: &mut Vec<Expr>, name: &str) -> Result<Option<i64>, ()> {
    let Some(last) = args.last() else { return Ok(None) };
    let ExprNode::Hash { entries, .. } = &*last.node else { return Ok(None) };
    let [(k, v)] = entries.as_slice() else { return Err(()) };
    let (ExprNode::Lit { value: Literal::Sym { value: key } }, ExprNode::Lit { value: Literal::Int { value: n } }) =
        (&*k.node, &*v.node)
    else {
        return Err(());
    };
    if key.as_str() != name || *n <= 0 {
        return Err(());
    }
    let n = *n;
    args.pop();
    Ok(Some(n))
}

/// A bulk push, folded to one `perform_async_with` per job (shape
/// `SHAPE_BULK_ITEM`) between the worker's `push_bulk_begin(limit)` and
/// `push_bulk_end`, with `push_bulk_abort` on every exit, which batch
/// them as Sidekiq's `Client#push_bulk` does (`SidekiqPush.bulk_begin`):
///
/// - `W.push_bulk(items, limit: N) { |x| …; [a, b] }` (the sidekiq-bulk
///   gem): the block's last expression, an Array, is each job's
///   arguments; with no block each item is the one argument. `N` is
///   10,000 when not given, as the gem's.
/// - `W.perform_bulk(rows, batch_size: N)`, after any literal
///   `set(queue:, retry:)`: a list of argument lists, 1,000 to a batch
///   when not given, as Sidekiq's. The list is built whole before any of
///   it is pushed, so every job is held until `push_bulk_all(N)`.
///
/// A row that isn't an Array literal takes its arguments' type from the
/// row's elements ([`RowPush`]).
///
/// On a target without the push the jobs run one by one, inline.
/// Anything else is left as written and filed as an error
/// (`rejected_bulk`): Sidekiq would push those jobs.
/// A bare method call, `self` or an ivar: what only a worker instance answers.
fn reads_instance(e: &Expr) -> bool {
    fn walk(e: &Expr, hit: &mut bool) {
        if matches!(&*e.node, ExprNode::Send { recv: None, .. } | ExprNode::SelfRef | ExprNode::Ivar { .. }) {
            *hit = true;
        }
        e.node.for_each_child(&mut |c| walk(c, hit));
    }
    let mut hit = false;
    walk(e, &mut hit);
    hit
}

/// A `next` or `break` in a block body, outside any block nested in it.
fn leaves_block(e: &Expr) -> bool {
    fn walk(e: &Expr, hit: &mut bool) {
        match &*e.node {
            ExprNode::Next { .. } | ExprNode::Break { .. } => *hit = true,
            // Not a loop's own `next` or `break`: it stays in the loop, and the block still reaches its row.
            ExprNode::Lambda { .. } | ExprNode::While { .. } => {}
            _ => e.node.for_each_child(&mut |c| walk(c, hit)),
        }
    }
    let mut hit = false;
    walk(e, &mut hit);
    hit
}

/// A value read without running anything that could raise: a literal, a local, an ivar, a constant, `self`, or an
/// Array or Hash of those.
fn settled(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Lit { .. } | ExprNode::Var { .. } | ExprNode::Ivar { .. } | ExprNode::Const { .. } | ExprNode::SelfRef => true,
        ExprNode::Array { elements, .. } => elements.iter().all(settled),
        ExprNode::Hash { entries, .. } => entries.iter().all(|(k, v)| settled(k) && settled(v)),
        _ => false,
    }
}

fn fold_bulk(
    e: &Expr,
    workers: &BTreeSet<String>,
    folds: &mut NativeFolds,
    models: &NativeModels,
    env: &[(Symbol, String)],
) -> Option<Expr> {
    let ExprNode::Send { recv: Some(recv), method, args, block, .. } = &*e.node else { return None };
    let push_bulk = match method.as_str() {
        "push_bulk" => true,
        "perform_bulk" => false,
        _ => return None,
    };
    let mut sets: Vec<&[Expr]> = Vec::new();
    let mut base = recv;
    while let ExprNode::Send { recv: Some(inner), method: m, args: set_args, block: None, .. } = &*base.node
        && m.as_str() == "set"
    {
        sets.push(set_args.as_slice());
        base = inner;
    }
    sets.reverse();
    let ExprNode::Const { path } = &*base.node else { return None };
    let name = path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::");
    let name = name.trim_start_matches("::").to_string();
    if !workers.contains(&name) {
        return None;
    }
    let span = e.span;
    let reject = |folds: &mut NativeFolds| {
        folds.rejected_bulk.push(span);
        None
    };
    let opts = if sets.is_empty() { Some(SetOptions { at: None, queue: None, retry: None }) } else { set_options(&sets) };
    let Some(opts) = opts.filter(|o| o.at.is_none() && !(push_bulk && !sets.is_empty())) else { return reject(folds) };
    // Not read again for each row: `set` runs its value once, before the list.
    let held_queue = opts.queue.as_ref().filter(|q| !settled(q)).map(|q| {
        let name = Symbol::from(format!("bulk_queue_{}", span.start));
        let target = crate::expr::LValue::Var { id: crate::ident::VarId(0), name: name.clone() };
        (typed(q.span, ExprNode::Assign { target, value: q.clone() }, Ty::Str), var(q.span, &name, Some(Ty::Str)))
    });
    let queue = || match &held_queue {
        Some((_, read)) => read.clone(),
        None => opts.queue.clone().unwrap_or_else(|| str_lit(span, "")),
    };
    let retry = opts.retry.clone().unwrap_or_default();
    let mut args = args.clone();
    // `perform_bulk` builds every row before it pushes any, and reads `batch_size:` after the list.
    let hold_all = !push_bulk && folds.drains;
    let computed_size = if hold_all { computed_batch_size(&mut args) } else { None };
    let Ok(limit) = bulk_limit(&mut args, if push_bulk { "limit" } else { "batch_size" }) else { return reject(folds) };
    let [list] = args.as_slice() else { return reject(folds) };
    let body = if push_bulk {
        // `items.each { |x| …; W.perform_async_with(…, a, b) }`.
        let each_block = match block {
            None => {
                let mut item = Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from("item") });
                item.ty = match &list.ty {
                    Some(Ty::Array { elem }) => Some((**elem).clone()),
                    _ => None,
                };
                Expr::new(
                    span,
                    ExprNode::Lambda {
                        extra_params: Vec::new(),
                        params: vec![Symbol::from("item")],
                        rest_param: None,
                        block_param: None,
                        block_locals: Vec::new(),
                        body: async_with_call(span, base, queue(), &retry, vec![item]),
                        block_style: crate::expr::BlockStyle::Brace,
                    },
                )
            }
            Some(b) => {
                let ExprNode::Lambda { params, rest_param: None, block_param: None, extra_params, block_locals, body, block_style } = &*b.node
                else {
                    return reject(folds);
                };
                if params.len() != 1 || !extra_params.is_empty() {
                    return reject(folds);
                }
                // `push_bulk` is no method the analyzer knows, so the
                // block's parameter is untyped: it is each item of `list`.
                let mut body = body.clone();
                // When `list` holds a model's records, each item is one,
                // and its attribute reads take the model's column types.
                match list_model(list, models, env) {
                    Some(model) => retype_item(&mut body, &params[0], &model, models),
                    None => {
                        if let Some(Ty::Array { elem }) = &list.ty {
                            retype_var(&mut body, &params[0], elem);
                        }
                    }
                }
                // Not lowered: a `next` row skips the push the loop makes at the block's end, where the gem keeps it.
                if leaves_block(&body) {
                    return reject(folds);
                }
                let push = RowPush { worker: base, name: &name, queue: queue(), retry: &retry, drains: folds.drains };
                let Some(new_body) = push.tail(&body, None) else { return reject(folds) };
                Expr::new(
                    b.span,
                    ExprNode::Lambda {
                        extra_params: Vec::new(),
                        params: params.clone(),
                        rest_param: None,
                        block_param: None,
                        block_locals: block_locals.clone(),
                        body: new_body,
                        block_style: block_style.clone(),
                    },
                )
            }
        };
        let mut each = Expr::new(
            span,
            ExprNode::Send {
                recv: Some(list.clone()),
                method: Symbol::from("each"),
                args: vec![],
                block: Some(each_block),
                parenthesized: false,
            },
        );
        each.ty = list.ty.clone();
        each
    } else {
        if block.is_some() {
            return reject(folds);
        }
        let push = RowPush { worker: base, name: &name, queue: queue(), retry: &retry, drains: folds.drains };
        let Some(rows) = push.literal_rows(list).or_else(|| push.each_row(list, models, env)) else { return reject(folds) };
        rows
    };
    let limit = limit.unwrap_or(if push_bulk { 10_000 } else { 1_000 });
    let begin = typed(
        span,
        ExprNode::Send {
            recv: Some(base.clone()),
            method: Symbol::from("push_bulk_begin"),
            args: vec![int_lit(span, if hold_all { 0 } else { limit })],
            block: None,
            parenthesized: true,
        },
        Ty::Nil,
    );
    let (end, end_args) =
        if hold_all { ("push_bulk_all", vec![computed_size.unwrap_or_else(|| int_lit(span, limit))]) } else { ("push_bulk_end", vec![]) };
    let end = typed(
        span,
        ExprNode::Send { recv: Some(base.clone()), method: Symbol::from(end), args: end_args, block: None, parenthesized: hold_all },
        jids_ty(),
    );
    let abort = typed(
        span,
        ExprNode::Send { recv: Some(base.clone()), method: Symbol::from("push_bulk_abort"), args: vec![], block: None, parenthesized: false },
        Ty::Nil,
    );
    // The last batch is pushed only when every item was built, as
    // sidekiq-bulk maps a whole slice before pushing it; whatever ends the
    // block, the batch is then closed, and a slice the block raised in is
    // dropped.
    let guarded = typed(
        span,
        ExprNode::BeginRescue {
            body: typed(span, ExprNode::Seq { exprs: vec![body, end] }, jids_ty()),
            rescues: Vec::new(),
            else_branch: None,
            ensure: Some(Box::new(abort)),
            implicit: false,
        },
        jids_ty(),
    );
    folds.workers.insert(name.clone());
    folds.bulk.insert(name);
    let exprs = held_queue.into_iter().map(|(hold, _)| hold).chain([begin, guarded]).collect();
    Some(typed(span, ExprNode::Seq { exprs }, jids_ty()))
}

fn var(span: Span, name: &Symbol, ty: Option<Ty>) -> Expr {
    let mut e = Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: name.clone() });
    e.ty = ty;
    e
}

fn computed_batch_size(args: &mut Vec<Expr>) -> Option<Expr> {
    let ExprNode::Hash { entries, .. } = &*args.last()?.node else { return None };
    let [(k, v)] = entries.as_slice() else { return None };
    let named = matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "batch_size");
    if !named || !matches!(v.ty, Some(Ty::Int)) {
        return None;
    }
    let size = v.clone();
    args.pop();
    Some(size)
}

const ROW: &str = "bulk_row";

struct RowPush<'a> {
    worker: &'a Expr,
    name: &'a str,
    queue: Expr,
    retry: &'a str,
    drains: bool,
}

impl RowPush<'_> {
    fn args(&self, span: Span, row: Vec<Expr>) -> Expr {
        async_with_call(span, self.worker, self.queue.clone(), self.retry, row)
    }

    fn placed(&self, row: &Expr, tys: Vec<Option<Ty>>) -> Expr {
        let span = row.span;
        let reads = tys
            .into_iter()
            .enumerate()
            .map(|(i, ty)| {
                let mut read = send(span, row.clone(), "[]", vec![int_lit(span, i as i64)], Ty::Untyped);
                read.ty = ty;
                read
            })
            .collect();
        self.args(span, reads)
    }

    fn whole(&self, row: &Expr) -> Option<Expr> {
        if !self.drains {
            return None;
        }
        match row.ty.as_ref()? {
            Ty::Tuple { elems } if matches!(&*row.node, ExprNode::Var { .. }) => {
                Some(self.placed(row, elems.iter().cloned().map(Some).collect()))
            }
            Ty::Array { .. } => {
                let registry = Expr::new(row.span, ExprNode::Const { path: vec![Symbol::from("JobRegistry")] });
                let args = vec![self.queue.clone(), str_lit(row.span, self.retry), row.clone()];
                let mut call = send(row.span, registry, &format!("{ROW_PUSH}{}", suffix(self.name)), args, Ty::Nil);
                if let ExprNode::Send { parenthesized, .. } = &mut *call.node {
                    *parenthesized = true;
                }
                Some(call)
            }
            _ => None,
        }
    }

    fn tail(&self, e: &Expr, before: Option<&Expr>) -> Option<Expr> {
        match &*e.node {
            ExprNode::Array { elements, .. } if !splats(elements) => Some(self.args(e.span, elements.clone())),
            ExprNode::Seq { exprs } => {
                let (last, rest) = exprs.split_last()?;
                let mut exprs = rest.to_vec();
                exprs.push(self.tail(last, rest.last())?);
                Some(if exprs.len() == 1 { exprs.pop()? } else { typed(e.span, ExprNode::Seq { exprs }, Ty::Nil) })
            }
            ExprNode::If { cond, then_branch, else_branch } if self.drains => {
                let node = ExprNode::If {
                    cond: cond.clone(),
                    then_branch: self.tail(then_branch, None)?,
                    else_branch: self.tail(else_branch, None)?,
                };
                Some(typed(e.span, node, Ty::Nil))
            }
            ExprNode::Var { name, .. } if self.drains => {
                // Not the local's own type: that is one for all of `row = [a, b]`'s places.
                if let Some(ExprNode::Assign { target: crate::expr::LValue::Var { name: set, .. }, value }) = before.map(|b| &*b.node)
                    && set == name
                    && let ExprNode::Array { elements, .. } = &*value.node
                    && !splats(elements)
                {
                    return Some(self.placed(e, elements.iter().map(|a| a.ty.clone()).collect()));
                }
                self.whole(e)
            }
            _ => self.whole(e),
        }
    }

    // Not rows that compute: a job run in process would run between two of them.
    fn literal_rows(&self, list: &Expr) -> Option<Expr> {
        let ExprNode::Array { elements: rows, .. } = &*list.node else { return None };
        let calls: Option<Vec<Expr>> = rows
            .iter()
            .map(|row| match &*row.node {
                ExprNode::Array { elements, .. } if elements.iter().all(settled) => Some(self.args(row.span, elements.clone())),
                _ => None,
            })
            .collect();
        Some(typed(list.span, ExprNode::Seq { exprs: calls? }, Ty::Nil))
    }

    // Not a push inside the `map`: Sidekiq is given the whole list, so a row that raises leaves nothing pushed.
    fn each_row(&self, list: &Expr, models: &NativeModels, env: &[(Symbol, String)]) -> Option<Expr> {
        if !self.drains {
            return None;
        }
        let mut list = list.clone();
        if let ExprNode::Send { recv: Some(items), block: Some(b), .. } = &mut *list.node
            && let Some(model) = list_model(items, models, env)
            && let ExprNode::Lambda { params, body, .. } = &mut *b.node
            && let [item] = params.as_slice()
        {
            retype_item(body, item, &model, models);
        }
        let name = Symbol::from(ROW);
        let elem = match &list.ty {
            Some(Ty::Array { elem }) => Some((**elem).clone()),
            _ => None,
        };
        let row = var(list.span, &name, elem);
        let push = match written_rows(&list)? {
            Some(tys) => self.placed(&row, tys),
            None => self.whole(&row)?,
        };
        let block = Expr::new(
            list.span,
            ExprNode::Lambda {
                extra_params: Vec::new(),
                params: vec![name],
                rest_param: None,
                block_param: None,
                block_locals: Vec::new(),
                body: push,
                block_style: crate::expr::BlockStyle::Brace,
            },
        );
        let ty = list.ty.clone();
        let mut each = Expr::new(
            list.span,
            ExprNode::Send { recv: Some(list), method: Symbol::from("each"), args: vec![], block: Some(block), parenthesized: false },
        );
        each.ty = ty;
        Some(each)
    }
}

fn splats(elements: &[Expr]) -> bool {
    elements.iter().any(|a| matches!(&*a.node, ExprNode::Splat { .. }))
}

// `None`, not `Some(None)`, for a block a `next` or `break` leaves: the list's type doesn't say what those give either.
fn written_rows(list: &Expr) -> Option<Option<Vec<Option<Ty>>>> {
    let mut rows: Vec<&[Expr]> = Vec::new();
    let written = match &*list.node {
        ExprNode::Array { elements, .. } => elements.iter().all(|row| row_literals(row, &mut rows)),
        ExprNode::Send { recv: Some(_), method, args, block: Some(b), .. }
            if args.is_empty() && matches!(method.as_str(), "map" | "collect") =>
        {
            match &*b.node {
                ExprNode::Lambda { body, .. } if leaves_block(body) => return None,
                ExprNode::Lambda { body, .. } => row_literals(body, &mut rows),
                _ => false,
            }
        }
        _ => false,
    };
    let Some(first) = rows.first().filter(|_| written) else { return Some(None) };
    if rows.iter().any(|r| r.len() != first.len()) {
        return Some(None);
    }
    Some(Some(
        (0..first.len())
            .map(|i| {
                let mut tys: Vec<Ty> = rows.iter().map(|r| r[i].ty.clone()).collect::<Option<_>>()?;
                Some(if tys.len() == 1 { tys.remove(0) } else { Ty::Union { variants: tys.into() } })
            })
            .collect(),
    ))
}

fn row_literals<'e>(e: &'e Expr, out: &mut Vec<&'e [Expr]>) -> bool {
    match &*e.node {
        ExprNode::Array { elements, .. } if !splats(elements) => {
            out.push(elements);
            true
        }
        ExprNode::Seq { exprs } => exprs.last().is_some_and(|last| row_literals(last, out)),
        ExprNode::If { then_branch, else_branch, .. } => row_literals(then_branch, out) && row_literals(else_branch, out),
        _ => false,
    }
}

const ROW_PUSH: &str = "push_bulk_row_";

fn suffix(worker: &str) -> String {
    crate::naming::underscore(worker).replace('/', "__")
}

/// Give every read of the block parameter `name` the type `ty`, where
/// the analyzer left it with no concrete type.
fn retype_var(e: &mut Expr, name: &Symbol, ty: &Ty) {
    if let ExprNode::Var { name: n, .. } = &*e.node
        && n == name
        && e.ty.as_ref().is_none_or(|t| codec_of(t).is_err())
    {
        e.ty = Some(ty.clone());
    }
    e.node.for_each_child_mut(&mut |c| retype_var(c, name, ty));
}

/// A bulk block's item as a record of `model`: the parameter itself, and
/// each `item.<column>` read the analyzer left untyped, typed from the
/// model's columns (`item.id`, `item.account_id`).
fn retype_item(e: &mut Expr, name: &Symbol, model: &str, models: &NativeModels) {
    let untyped = |ty: &Option<Ty>| ty.as_ref().is_none_or(|t| codec_of(t).is_err());
    match &*e.node {
        ExprNode::Var { name: n, .. } if n == name && untyped(&e.ty) => {
            e.ty = Some(Ty::Class { id: crate::ident::ClassId(Symbol::from(model)), args: vec![].into() });
        }
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if args.is_empty()
                && matches!(&*r.node, ExprNode::Var { name: n, .. } if n == name)
                && untyped(&e.ty) =>
        {
            if let Some(ty) = models.columns.get(model).and_then(|c| c.get(method.as_str())) {
                e.ty = Some(ty.clone());
            }
        }
        _ => {}
    }
    e.node.for_each_child_mut(&mut |c| retype_item(c, name, model, models));
}

/// `push_bulk_begin(limit)`, `push_bulk_end`, `push_bulk_all(limit)` and `push_bulk_abort`:
/// nothing on a target without the push, where the jobs between them run
/// inline; on the Ruby family [`apply_ruby`] makes them
/// `SidekiqPush.bulk_begin` / `bulk_end` / `bulk_all` / `bulk_abort`.
pub fn bulk_wrappers(async_: &MethodDef, drains: bool) -> Vec<MethodDef> {
    let span = async_.body.span;
    let nil = typed(span, ExprNode::Lit { value: Literal::Nil }, Ty::Nil);
    let mut begin = async_.clone();
    begin.name = Symbol::from("push_bulk_begin");
    begin.params = vec![crate::dialect::Param::positional(Symbol::from("limit"))];
    begin.body = nil.clone();
    begin.signature = Some(Ty::Fn(Box::new(crate::ty::FnTy {
        params: vec![crate::ty::Param { name: Symbol::from("limit"), ty: Ty::Int.into(), kind: crate::ty::ParamKind::Required }]
            .into(),
        block: None,
        ret: std::sync::Arc::new(Ty::Nil),
        effects: crate::effect::EffectSet::pure(),
    })));
    let no_args = |name: &str| {
        let mut m = async_.clone();
        m.name = Symbol::from(name);
        m.params = Vec::new();
        m.body = nil.clone();
        m.signature = Some(Ty::Fn(Box::new(crate::ty::FnTy {
            params: Vec::new().into(),
            block: None,
            ret: std::sync::Arc::new(Ty::Nil),
            effects: crate::effect::EffectSet::pure(),
        })));
        m
    };
    let mut end = no_args("push_bulk_end");
    end.body = typed(span, ExprNode::Array { elements: Vec::new(), style: crate::expr::ArrayStyle::Brackets }, jids_ty());
    end.signature = Some(Ty::Fn(Box::new(crate::ty::FnTy {
        params: Vec::new().into(),
        block: None,
        ret: std::sync::Arc::new(jids_ty()),
        effects: crate::effect::EffectSet::pure(),
    })));
    let mut all = begin.clone();
    all.name = Symbol::from("push_bulk_all");
    all.body = end.body.clone();
    if let Some(Ty::Fn(f)) = &mut all.signature {
        f.ret = std::sync::Arc::new(jids_ty());
    }
    let mut out = vec![begin, end, no_args("push_bulk_abort")];
    if drains {
        out.push(all);
    }
    out
}

/// The folds' errors: a `set(...)` before a worker's enqueue that isn't
/// literal options, which can't be honored, and a bulk push of a shape
/// [`fold_bulk`] doesn't lower.
pub fn rejected_diagnostics(folds: &NativeFolds) -> Vec<Diagnostic> {
    let mut out: Vec<Diagnostic> = folds
        .rejected
        .iter()
        .map(|span| {
            error(
                *span,
                "job-set-options",
                "not a literal option",
                "under queue_adapter :sidekiq a `set(...)` before a Sidekiq worker's `perform_async`, \
                 `perform_in` or `perform_at` must be literal `queue:`, `wait:`, `wait_until:` or \
                 `retry:` options; this one can't be honored, and the job would run early or on the \
                 wrong queue"
                    .to_string(),
            )
        })
        .collect();
    out.extend(folds.rejected_bulk.iter().map(|span| {
        error(
            *span,
            "job-bulk-push",
            "bulk push not lowered",
            "under queue_adapter :sidekiq a bulk push must be `W.push_bulk(items, limit: N) { |item| …; row }` \
             (or with no block; no `next` or `break` in the block), or `W.perform_bulk(rows, batch_size: N)`, \
             each row an Array whose elements have known types, and literal `set(queue:, retry:)` options; \
             this one isn't lowered, so its jobs would not be pushed"
                .to_string(),
        )
    }));
    out
}

/// `perform_async_with(at, queue, retry_json, shape, argc, *params)`:
/// `async_`'s body with its parameters moved `LEAD` places along. The
/// lead names are made fresh past the job's own.
pub fn perform_async_with(async_: &MethodDef) -> MethodDef {
    fn shift(e: &mut Expr) {
        if let ExprNode::Var { id, .. } = &mut *e.node {
            id.0 += LEAD as u32;
        }
        e.node.for_each_child_mut(&mut |c| shift(c));
    }
    let mut w = async_.clone();
    w.name = Symbol::from("perform_async_with");
    shift(&mut w.body);
    let names = lead_names(&async_.params);
    let tys = [Ty::Float, Ty::Str, Ty::Str, Ty::Int, Ty::Int];
    let mut params: Vec<crate::dialect::Param> =
        names.iter().map(|n| crate::dialect::Param::positional(Symbol::from(n.as_str()))).collect();
    params.extend(async_.params.iter().cloned());
    w.params = params;
    if let Some(Ty::Fn(f)) = &async_.signature {
        let crate::ty::FnTy { params: own, block, ret, effects } = &**f;
        let mut all: Vec<crate::ty::Param> = names
            .iter()
            .zip(tys)
            .map(|(n, ty)| crate::ty::Param {
                name: Symbol::from(n.as_str()),
                ty: ty.into(),
                kind: crate::ty::ParamKind::Required,
            })
            .collect();
        all.extend(own.iter().cloned());
        w.signature = Some(Ty::Fn(Box::new(crate::ty::FnTy { params: all.into(), block: block.clone(), ret: ret.clone(), effects: effects.clone() })));
    }
    w
}

/// `at`, `queue`, `retry_json`, `shape`, `argc`, each made fresh
/// past the job's own parameter names.
fn lead_names(own: &[crate::dialect::Param]) -> Vec<String> {
    let own: Vec<&str> = own.iter().map(|p| p.name.as_str()).collect();
    ["at", "queue", "retry_json", "shape", "argc"]
        .iter()
        .map(|b| super::job_payload::fresh_name(b, &own))
        .collect()
}

// ---- Planning ---------------------------------------------------------

/// One call site: where it is, and its argument types after the lead
/// (`None` for unknown).
struct Site {
    span: Span,
    args: Vec<Option<Ty>>,
    row: Option<Ty>,
}

fn collect_sites(
    e: &Expr,
    workers: &BTreeSet<String>,
    out: &mut BTreeMap<String, Vec<Site>>,
    unfolded: &mut BTreeSet<String>,
) {
    if let ExprNode::Send { recv: Some(r), method, args, .. } = &*e.node
        && let ExprNode::Const { path } = &*r.node
    {
        let name = path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::");
        let name = name.trim_start_matches("::").to_string();
        if workers.contains(&name) {
            match method.as_str() {
                "perform_async_with" => {
                    let site = Site { span: e.span, args: args.iter().skip(LEAD).map(|a| a.ty.clone()).collect(), row: None };
                    out.entry(name).or_default().push(site);
                }
                // Left standing by the fold: a splat, whose types aren't known.
                "perform_async" | "perform_in" | "perform_at" => {
                    unfolded.insert(name);
                }
                _ => {}
            }
        }
    }
    if let ExprNode::Send { recv: Some(r), method, args, .. } = &*e.node
        && matches!(&*r.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "JobRegistry")
        && let Some(pushed) = method.as_str().strip_prefix(ROW_PUSH)
        && let Some(worker) = workers.iter().find(|w| suffix(w) == pushed)
        && let Some(Some(Ty::Array { elem })) = args.last().map(|row| &row.ty)
    {
        out.entry(worker.clone()).or_default().push(Site { span: e.span, args: Vec::new(), row: Some((**elem).clone()) });
    }
    e.node.for_each_child(&mut |c| collect_sites(c, workers, out, unfolded));
}

/// An enqueue that doesn't name its worker (a bare `perform_async`, or
/// one on `self`) in a class's own methods: it can pass anything.
fn self_enqueues(e: &Expr) -> bool {
    fn walk(e: &Expr, hit: &mut bool) {
        if let ExprNode::Send { recv, method, .. } = &*e.node
            && matches!(method.as_str(), "perform_async" | "perform_in" | "perform_at" | "perform_async_with")
            && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
        {
            *hit = true;
        }
        e.node.for_each_child(&mut |c| walk(c, hit));
    }
    let mut hit = false;
    walk(e, &mut hit);
    hit
}

/// A plan for every worker in `workers`, from the folded call sites and
/// the options read before `job_class_side` stripped them (`options`).
pub fn plan_workers(
    app: &App,
    workers: &BTreeSet<String>,
    options: &BTreeMap<String, Vec<(String, String)>>,
) -> Vec<NativePlan> {
    let mut sites: BTreeMap<String, Vec<Site>> = BTreeMap::new();
    let mut unfolded: BTreeSet<String> = BTreeSet::new();
    crate::lower::for_each_hook_body_ref(app, &mut |body| collect_sites(body, workers, &mut sites, &mut unfolded));
    let mut plans = Vec::new();
    for name in workers {
        let Some(lc) = app.library_classes.iter().find(|lc| lc.name.0.as_str() == name) else { continue };
        let Some(perform) = inherited_perform(app, lc) else { continue };
        let opts = options.get(name).cloned().unwrap_or_default();
        let retry = opts.iter().find(|(k, _)| k == "retry").map_or_else(|| "true".to_string(), |(_, v)| v.clone());
        let queue = opts
            .iter()
            .find(|(k, _)| k == "queue")
            .and_then(|(_, v)| serde_json::from_str::<String>(v).ok())
            .unwrap_or_else(|| "default".to_string());
        let extra: String = opts
            .iter()
            .filter(|(k, _)| k != "retry" && k != "queue")
            .map(|(k, v)| format!(",{}:{v}", json_str(k)))
            .collect();
        let self_called = ancestry(app, lc).iter().any(|c| {
            c.methods.iter().filter(|m| m.name.as_str() != "perform_async_with").any(|m| self_enqueues(&m.body))
        });
        let planned = if self_called {
            Err(("an enqueue in the worker's own methods doesn't name its class, so its argument types are unknown".to_string(), None))
        } else if unfolded.contains(name) {
            Err(("an enqueue splats its arguments, so their types are unknown".to_string(), None))
        } else {
            plan_params(&perform.params, sites.get(name).map(Vec::as_slice).unwrap_or(&[]))
        };
        let planned = planned.and_then(|p| Ok((p, plan_row(sites.get(name).map(Vec::as_slice).unwrap_or(&[]))?)));
        let ((params, row), fallback, fallback_site) = match planned {
            Ok(p) => (p, None, None),
            Err((reason, site)) => ((Vec::new(), None), Some(reason), site),
        };
        plans.push(NativePlan { worker: name.clone(), retry, queue, extra, params, row, fallback, fallback_site });
    }
    plans
}

/// The fallback of a worker no call site enqueues. Nothing pushes it, so
/// keeping its Proc is a ledger line, not an error.
const NO_SITES: &str = "no call site enqueues it, so its argument types are unknown";

fn plan_row(sites: &[Site]) -> Result<Option<NativeCodec>, (String, Option<Span>)> {
    let mut codec: Option<NativeCodec> = None;
    for site in sites {
        let Some(ty) = &site.row else { continue };
        let at = Some(site.span);
        let c = codec_of(ty).map_err(|what| (format!("a bulk row's element is {what}; {NATIVE_JSON}"), at))?;
        if contains_unknown(&c) {
            return Err(("a bulk row's element is an Array or Hash whose elements' type is unknown".to_string(), at));
        }
        codec = Some(match codec {
            None => c,
            Some(prev) => join(prev, c).ok_or_else(|| ("bulk pushes disagree on their rows' type".to_string(), at))?,
        });
    }
    Ok(codec)
}

const NATIVE_JSON: &str = "Sidekiq arguments must be native JSON (a String, Integer, Float, true, false, nil, Array, or Hash with String keys)";

/// The codecs for `perform`'s parameters, or why there are none and the
/// call site that shows it, when one does.
fn plan_params(params: &[crate::dialect::Param], sites: &[Site]) -> Result<Vec<NativeParam>, (String, Option<Span>)> {
    if params.iter().any(|p| p.rest || p.keyword || p.forwarding) {
        return Err(("perform takes a rest, keyword or forwarding parameter".to_string(), None));
    }
    // Not only a perform with parameters: a zero-argument one no site enqueues would still turn Redis on for nothing.
    if sites.is_empty() {
        return Err((NO_SITES.to_string(), None));
    }
    // Not matched by position: Ruby fills a required parameter after an optional one first, so the arguments shift.
    if params.iter().skip_while(|p| p.default.is_none()).skip_while(|p| p.default.is_some()).next().is_some() {
        return Err(("perform takes a required parameter after an optional one".to_string(), Some(sites[0].span)));
    }
    // Not evaluated where Sidekiq evaluates it: for a call that leaves it out, the enqueue wrapper copies the default
    // onto the class, where a read of the worker instance fails before anything is pushed.
    for (i, p) in params.iter().enumerate() {
        if p.default.as_ref().is_some_and(reads_instance)
            && let Some(site) = sites.iter().find(|s| s.args.len() <= i)
        {
            return Err((
                format!("`{}`'s default reads the worker instance, which the enqueue would evaluate on the class", p.name.as_str()),
                Some(site.span),
            ));
        }
    }
    let required = params.iter().filter(|p| p.default.is_none()).count();
    for site in sites.iter().filter(|s| s.row.is_none()) {
        let n = site.args.len();
        if n < required {
            return Err((format!("a call site passes {n} arguments; perform needs {required}"), Some(site.span)));
        }
        if n > params.len() {
            return Err((format!("a call site passes {n} arguments; perform takes {}", params.len()), Some(site.span)));
        }
    }
    let mut out = Vec::new();
    for (i, p) in params.iter().enumerate() {
        let mut codec: Option<NativeCodec> = None;
        for site in sites {
            let at = Some(site.span);
            let slot = match &site.row {
                Some(elem) => Some(elem.clone()),
                None => match site.args.get(i) {
                    Some(slot) => slot.clone(),
                    None => continue,
                },
            };
            let Some(ty) = slot else {
                return Err((format!("`{}`: an argument's type is unknown", p.name.as_str()), at));
            };
            let c = codec_of(&ty).map_err(|what| {
                (
                    format!(
                        "`{}` is {what}; {NATIVE_JSON}",
                        p.name.as_str()
                    ),
                    at,
                )
            })?;
            codec = Some(match codec {
                None => c,
                Some(prev) => join(prev, c).ok_or_else(|| (format!("`{}`: call sites disagree on its type", p.name.as_str()), at))?,
            });
        }
        // A position some site passes, with a default: the default's type
        // joins in, so the writer types `perform`'s parameter as it is
        // (`flag = nil` beside sites passing Integers is an Integer or nil).
        // A position no site passes is never written, whatever its default.
        if let (Some(c), Some(default)) = (codec.clone(), p.default.as_ref())
            && let Ok(d) = default_codec(default)
        {
            codec = Some(join(c, d).ok_or_else(|| {
                (format!("`{}`: its default and its call sites disagree on its type", p.name.as_str()), None)
            })?);
        }
        let codec = codec.unwrap_or(NativeCodec::Omitted);
        if contains_unknown(&codec) {
            return Err((format!("`{}`: the type of an empty Array's or Hash's elements is unknown", p.name.as_str()), None));
        }
        out.push(NativeParam { name: p.name.clone(), codec, optional: p.default.is_some() });
    }
    Ok(out)
}

/// The codec for one call site's type, or what the type is when Sidekiq
/// would refuse it.
fn codec_of(ty: &Ty) -> Result<NativeCodec, String> {
    Ok(match ty {
        Ty::Int => NativeCodec::Int,
        Ty::Float => NativeCodec::Float,
        Ty::Str => NativeCodec::Str,
        Ty::Bool => NativeCodec::Bool,
        Ty::Nil => NativeCodec::Null,
        Ty::Sym => return Err("a Symbol".to_string()),
        Ty::Time | Ty::Date => return Err("a Time".to_string()),
        Ty::Array { elem } => NativeCodec::Array(Box::new(element(elem)?)),
        Ty::Hash { key, value } => {
            match &**key {
                Ty::Str | Ty::Untyped => {}
                Ty::Sym => return Err("a Hash with Symbol keys".to_string()),
                _ => return Err("a Hash whose keys aren't Strings".to_string()),
            }
            NativeCodec::Hash(Box::new(element(value)?))
        }
        Ty::Union { variants } => {
            let mut acc: Option<NativeCodec> = None;
            for v in variants.iter() {
                let c = codec_of(v)?;
                acc = Some(match acc {
                    None => c,
                    Some(prev) => join(prev, c).ok_or_else(|| {
                        let names: Vec<String> = variants.iter().map(type_name).collect();
                        format!("a value of several types ({})", names.join(" or "))
                    })?,
                });
            }
            acc.ok_or_else(|| "of no type".to_string())?
        }
        Ty::Untyped => return Err("of unknown type".to_string()),
        Ty::Class { id, .. } => return Err(format!("a {}", id.0.as_str())),
        other => return Err(type_name(other)),
    })
}

/// A type as the diagnostics name it.
fn type_name(ty: &Ty) -> String {
    match ty {
        Ty::Int => "an Integer".to_string(),
        Ty::Float => "a Float".to_string(),
        Ty::Str => "a String".to_string(),
        Ty::Bool => "a Boolean".to_string(),
        Ty::Nil => "nil".to_string(),
        Ty::Sym => "a Symbol".to_string(),
        Ty::Time | Ty::Date => "a Time".to_string(),
        Ty::Array { .. } => "an Array".to_string(),
        Ty::Hash { .. } => "a Hash".to_string(),
        Ty::Relation { of } => format!("a relation of {}", of.0.as_str()),
        Ty::Record { .. } => "a record row".to_string(),
        Ty::Tuple { .. } => "a tuple".to_string(),
        Ty::Class { id, .. } => format!("a {}", id.0.as_str()),
        Ty::Var { .. } => "of a type not inferred".to_string(),
        Ty::Untyped => "of unknown type".to_string(),
        Ty::Fn { .. } => "a block".to_string(),
        Ty::Union { .. } => "a union".to_string(),
        _ => "not a JSON type".to_string(),
    }
}

/// A default's codec: from its type when the analyzer gave one, else from
/// the literal itself (`{}` and `[]` have elements of unknown type).
fn default_codec(e: &Expr) -> Result<NativeCodec, String> {
    if let Some(ty) = &e.ty
        && !matches!(ty, Ty::Untyped)
    {
        return codec_of(ty);
    }
    match &*e.node {
        ExprNode::Lit { value: Literal::Nil } => Ok(NativeCodec::Null),
        ExprNode::Lit { value: Literal::Bool { .. } } => Ok(NativeCodec::Bool),
        ExprNode::Lit { value: Literal::Int { .. } } => Ok(NativeCodec::Int),
        ExprNode::Lit { value: Literal::Float { .. } } => Ok(NativeCodec::Float),
        ExprNode::Lit { value: Literal::Str { .. } } => Ok(NativeCodec::Str),
        ExprNode::Array { elements, .. } if elements.is_empty() => Ok(NativeCodec::Array(Box::new(NativeCodec::Omitted))),
        ExprNode::Hash { entries, .. } if entries.is_empty() => Ok(NativeCodec::Hash(Box::new(NativeCodec::Omitted))),
        _ => Err("not a literal".to_string()),
    }
}

fn element(ty: &Ty) -> Result<NativeCodec, String> {
    if matches!(ty, Ty::Untyped) {
        return Ok(NativeCodec::Omitted);
    }
    codec_of(ty)
}

/// A codec every value of which is a JSON scalar.
fn is_scalar(c: &NativeCodec) -> bool {
    use NativeCodec::*;
    match c {
        Bool | Int | Float | Str | Null | Scalar => true,
        Nullable(inner) => is_scalar(inner),
        _ => false,
    }
}

fn join(a: NativeCodec, b: NativeCodec) -> Option<NativeCodec> {
    use NativeCodec::*;
    Some(match (a, b) {
        (x, y) if x == y => x,
        (Omitted, x) | (x, Omitted) => x,
        // `Scalar` already holds nil.
        (Null, Scalar) | (Scalar, Null) => Scalar,
        // Different scalars: written by kind when the job is pushed.
        (x, y) if is_scalar(&x) && is_scalar(&y) && !matches!((&x, &y), (Null, _) | (_, Null)) => {
            match (x, y) {
                (Nullable(x), y) | (y, Nullable(x)) => match join(*x, y)? {
                    Scalar => Scalar,
                    j => Nullable(Box::new(j)),
                },
                _ => Scalar,
            }
        }
        (Null, Nullable(x)) | (Nullable(x), Null) => Nullable(x),
        (Null, x) | (x, Null) => Nullable(Box::new(x)),
        (Nullable(x), Nullable(y)) => Nullable(Box::new(join(*x, *y)?)),
        (Nullable(x), y) | (y, Nullable(x)) => Nullable(Box::new(join(*x, y)?)),
        (Array(x), Array(y)) => Array(Box::new(join(*x, *y)?)),
        (Hash(x), Hash(y)) => Hash(Box::new(join(*x, *y)?)),
        _ => return None,
    })
}

fn contains_unknown(c: &NativeCodec) -> bool {
    match c {
        NativeCodec::Array(inner) | NativeCodec::Hash(inner) => {
            matches!(**inner, NativeCodec::Omitted) || contains_unknown(inner)
        }
        NativeCodec::Nullable(inner) => contains_unknown(inner),
        _ => false,
    }
}

// ---- The Ruby-family rewrite ------------------------------------------

/// Rewrite each planned worker's enqueue arm to its push, and file each
/// worker that can't be pushed as an error: it would run in process
/// instead of where the app sends it.
pub fn apply_ruby(lcs: &mut [LibraryClass], app: &App) {
    if app.queue_adapter.as_deref() != Some("sidekiq") {
        return;
    }
    for lc in lcs.iter_mut() {
        let Some(plan) = app.native_plans.iter().find(|p| p.worker == lc.name.0.as_str()) else { continue };
        if plan.is_payload() && unreadable(plan).is_none() {
            add_jid_accessor(lc, app);
        }
        for m in lc.methods.iter_mut() {
            if m.receiver == MethodReceiver::Class
                && plan.is_payload()
                && matches!(m.name.as_str(), "push_bulk_begin" | "push_bulk_end" | "push_bulk_all" | "push_bulk_abort")
            {
                let span = m.body.span;
                let args = if matches!(m.name.as_str(), "push_bulk_begin" | "push_bulk_all") {
                    let mut limit = Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from("limit") });
                    limit.ty = Some(Ty::Int);
                    vec![limit]
                } else {
                    Vec::new()
                };
                let method = match m.name.as_str() {
                    "push_bulk_begin" => "bulk_begin",
                    "push_bulk_end" => "bulk_end",
                    "push_bulk_all" => "bulk_all",
                    _ => "bulk_abort",
                };
                m.body = typed(
                    span,
                    ExprNode::Send {
                        recv: Some(Expr::new(span, ExprNode::Const { path: vec![Symbol::from("SidekiqPush")] })),
                        method: Symbol::from(method),
                        args,
                        block: None,
                        parenthesized: true,
                    },
                    if matches!(method, "bulk_end" | "bulk_all") { jids_ty() } else { Ty::Nil },
                );
                continue;
            }
            if m.receiver != MethodReceiver::Class || !matches!(m.name.as_str(), "perform_async" | "perform_async_with") {
                continue;
            }
            if let Some(reason) = &plan.fallback {
                if m.name.as_str() == "perform_async" {
                    let message = format!(
                        "sidekiq_native: `{}`: {reason}; under queue_adapter :sidekiq the job must be pushed to Redis in Sidekiq's envelope",
                        plan.worker
                    );
                    // At the call site that shows it, when one does.
                    let span = plan.fallback_site.unwrap_or(m.name_span);
                    let d = if reason == NO_SITES {
                        warning(span, "job-closure-fallback", "argument not serializable", message)
                    } else {
                        error(span, "job-closure-fallback", "argument not serializable", message)
                    };
                    crate::emit::diagnostics::push(d);
                }
                continue;
            }
            if m.name.as_str() == "perform_async"
                && let Some(reason) = unreadable(plan)
            {
                crate::emit::diagnostics::push(error(
                    m.name_span,
                    "native-job-unreadable",
                    "argument not readable",
                    format!("sidekiq_native: `{}`: {reason}; its pushed jobs would fail in the worker", plan.worker),
                ));
            }
            let span = m.body.span;
            let vars: Vec<Expr> = m
                .params
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let mut v = Expr::new(span, ExprNode::Var { id: crate::ident::VarId(i as u32), name: p.name.clone() });
                    v.ty = match &m.signature {
                        Some(Ty::Fn(f)) => f.params.get(i).map(|tp| (*tp.ty).clone()),
                        _ => None,
                    };
                    v
                })
                .collect();
            // `push_native_<w>(queue, at, retry_json, shape, argc, args…)`.
            let args: Vec<Expr> = if m.name.as_str() == "perform_async_with" {
                let mut all: Vec<Expr> = vars[..LEAD].to_vec();
                all.swap(0, 1);
                all.extend(vars[LEAD..].iter().cloned());
                all
            } else {
                let mut all = vec![
                    str_lit(span, ""),
                    float_lit(span, 0.0),
                    str_lit(span, ""),
                    int_lit(span, SHAPE_SETTER),
                    int_lit(span, vars.len() as i64),
                ];
                all.extend(vars);
                all
            };
            let shape = (m.name.as_str() == "perform_async_with").then(|| args[3].clone());
            if !rewrite_enqueue(&mut m.body, plan, args, shape) {
                crate::emit::diagnostics::push(error(
                    m.name_span,
                    "job-closure-fallback",
                    "argument not serializable",
                    format!(
                        "sidekiq_native: `{}`: the generated {} is not the shape this pass rewrites",
                        plan.worker,
                        m.name.as_str()
                    ),
                ));
            }
        }
    }
}

/// Replace `ActiveJob.enqueue_on(<queue>, <lambda>)` inside the
/// `drain_registered` arm `job_class_side` writes.
fn rewrite_enqueue(body: &mut Expr, plan: &NativePlan, args: Vec<Expr>, shape: Option<Expr>) -> bool {
    let ExprNode::Seq { exprs } = &mut *body.node else { return false };
    let mut rewritten = false;
    for e in exprs.iter_mut() {
        let ExprNode::If { then_branch, .. } = &mut *e.node else { continue };
        let ExprNode::If { cond, then_branch: enqueue, .. } = &mut *then_branch.node else { continue };
        if !is_active_job_call(cond, "drain_registered") || !is_active_job_call(enqueue, "enqueue_on") {
            continue;
        }
        let span = enqueue.span;
        let mut call = Expr::new(
            span,
            ExprNode::Send {
                recv: Some(Expr::new(span, ExprNode::Const { path: vec![Symbol::from("JobRegistry")] })),
                method: Symbol::from(format!("push_native_{}", plan.suffix()).as_str()),
                args,
                block: None,
                parenthesized: true,
            },
        );
        call.ty = Some(jid_ty());
        *enqueue = typed(span, ExprNode::Return { value: call }, Ty::Bottom);
        rewritten = true;
        break;
    }
    // A job run in process has an id too, as under `Sidekiq::Testing.inline!`.
    if rewritten && let Some(last) = exprs.last_mut() {
        let span = last.span;
        let (from, method, arg) = match shape {
            Some(shape) => ("SidekiqPush", "in_process_jid", shape),
            None => ("SecureRandom", "hex", int_lit(span, 12)),
        };
        *last = typed(
            span,
            ExprNode::Send {
                recv: Some(Expr::new(span, ExprNode::Const { path: vec![Symbol::from(from)] })),
                method: Symbol::from(method),
                args: vec![arg],
                block: None,
                parenthesized: true,
            },
            Ty::Str,
        );
    }
    rewritten
}

fn is_active_job_call(e: &Expr, name: &str) -> bool {
    matches!(&*e.node, ExprNode::Send { recv: Some(r), method, .. }
        if method.as_str() == name
            && matches!(&*r.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "ActiveJob"))
}

// ---- The registry ------------------------------------------------------

/// Each pushable worker's `push_native_<worker>`:
///
/// ```ruby
/// def self.push_native_ok_worker(queue, at, retry_json, shape, argc, id, opts)
///   SidekiqPush.enqueue_native("OkWorker", retry_json == "" ? "5" : retry_json,
///     queue == "" ? "pull" : queue, "", at, shape,
///     ActiveJob::Arguments.list([ActiveJob::Arguments.int(id), …].first(argc)))
/// end
/// ```
pub fn registry_source(plans: &[NativePlan]) -> String {
    let mut s = String::new();
    for plan in plans.iter().filter(|p| p.is_payload()) {
        let own: Vec<&str> = plan.params.iter().map(|p| p.name.as_str()).collect();
        let lead: Vec<String> = ["queue", "at", "retry_json", "shape", "argc"]
            .iter()
            .map(|b| super::job_payload::fresh_name(b, &own))
            .collect();
        let (queue, at, retry, shape, argc) = (&lead[0], &lead[1], &lead[2], &lead[3], &lead[4]);
        let mut params = lead.clone();
        params.extend(own.iter().map(|n| n.to_string()));
        let list = if plan.params.is_empty() {
            "\"[]\"".to_string()
        } else {
            let parts: Vec<String> = plan.params.iter().map(|p| write_expr(&p.codec, p.name.as_str(), 0)).collect();
            format!("ActiveJob::Arguments.list([{}].first({argc}))", parts.join(", "))
        };
        s.push_str(&format!("  def self.push_native_{}({})\n", plan.suffix(), params.join(", ")));
        s.push_str(&format!(
            "    SidekiqPush.enqueue_native({}, {retry} == \"\" ? {} : {retry}, {queue} == \"\" ? {} : {queue}, {}, {at}, {shape},\n      {list})\n",
            ruby_str(&plan.worker),
            ruby_str(&plan.retry),
            ruby_str(&plan.queue),
            ruby_str(&plan.extra),
        ));
        s.push_str("  end\n\n");
        if let Some(row) = &plan.row {
            s.push_str(&row_push_source(plan, row));
        }
    }
    s
}

// Not `perform_async_with` when it pushes: Sidekiq pushes a row of any length, and fails it in the worker.
fn row_push_source(plan: &NativePlan, row: &NativeCodec) -> String {
    let required = plan.params.iter().filter(|p| !p.optional).count();
    let total = plan.params.len();
    let expected = if required == total { required.to_string() } else { format!("{required}..{total}") };
    let mut s = format!(
        "  def self.{ROW_PUSH}{}(queue, retry_json, row)\n    if !ActiveJob.enqueue_only && ActiveJob.drain_registered\n      SidekiqPush.enqueue_native({}, retry_json == \"\" ? {} : retry_json, queue == \"\" ? {} : queue, {}, 0.0, {SHAPE_BULK_ITEM},\n        ActiveJob::Arguments.list(row.map {{ |e| {} }}))\n      return nil\n    end\n    n = row.length\n",
        plan.suffix(),
        ruby_str(&plan.worker),
        ruby_str(&plan.retry),
        ruby_str(&plan.queue),
        ruby_str(&plan.extra),
        write_expr(row, "e", 0),
    );
    for k in required..=total {
        let kw = if k == required { "if" } else { "elsif" };
        let reads: String = (0..k).map(|i| format!(", row[{i}]")).collect();
        s.push_str(&format!("    {kw} n == {k}\n      {}.perform_async_with(0.0, queue, retry_json, {SHAPE_BULK_ITEM}, n{reads})\n", plan.worker));
    }
    s.push_str(&format!(
        "    else\n      raise ArgumentError, \"wrong number of arguments (given \" + n.to_s + \", expected {expected})\"\n    end\n    nil\n  end\n\n"
    ));
    s
}

/// The class methods a worker's `sidekiq_retry_in` and
/// `sidekiq_retries_exhausted` blocks become, which the registry's
/// `native_retry_in` / `native_retries_exhausted` call as Sidekiq's
/// `JobRetry` calls the blocks.
pub const RETRY_IN: &str = "__sidekiq_retry_in";
pub const RETRIES_EXHAUSTED: &str = "__sidekiq_retries_exhausted";

/// Takes `sidekiq_retry_in do |count, exception, msg| … end` and
/// `sidekiq_retries_exhausted do |msg, exception| … end` out of the class
/// body as `self.__sidekiq_retry_in(count, exception, msg)` and
/// `self.__sidekiq_retries_exhausted(msg, exception)`. Sidekiq calls each
/// block with every argument and a block ignores the ones it doesn't name,
/// so a missing name is filled; `next` leaves the block, so it returns
/// from the method. Answers the calls it can't take (no block, or one with
/// a rest, keyword or block parameter), which stay unsupported.
pub fn take_retry_blocks(lc: &mut LibraryClass) -> Vec<Expr> {
    let mut refused = Vec::new();
    let mut methods = Vec::new();
    lc.ran.retain_calls(|call| {
        let ExprNode::Send { recv: None, method, args, block, .. } = &*call.node else { return true };
        let (name, fill): (&str, &[&str]) = match method.as_str() {
            "sidekiq_retry_in" => (RETRY_IN, &["count", "exception", "msg"]),
            "sidekiq_retries_exhausted" => (RETRIES_EXHAUSTED, &["msg", "exception"]),
            _ => return true,
        };
        let taken = match block.as_ref().map(|b| &*b.node) {
            Some(ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, body, .. })
                if args.is_empty() && extra_params.is_empty() && params.len() <= fill.len() =>
            {
                let own: Vec<String> = params.iter().map(|p| p.as_str().to_string()).collect();
                let names: Vec<Symbol> = (0..fill.len())
                    .map(|i| match params.get(i) {
                        Some(p) => p.clone(),
                        None => Symbol::from(super::job_payload::fresh_name(&format!("_{}", fill[i]), &own.iter().map(String::as_str).collect::<Vec<_>>()).as_str()),
                    })
                    .collect();
                let mut body = body.clone();
                next_to_return(&mut body);
                Some(MethodDef {
                    visibility: crate::dialect::MethodVisibility::Public,
                    unsupported_formals: None,
                    has_anonymous_block: false,
                    name_span: call.span,
                    name: Symbol::from(name),
                    receiver: MethodReceiver::Class,
                    params: names.into_iter().map(crate::dialect::Param::positional).collect(),
                    body,
                    signature: None,
                    effects: crate::effect::EffectSet::default(),
                    enclosing_class: Some(lc.name.0.clone()),
                    kind: crate::dialect::AccessorKind::Method,
                    is_async: false,
                    mutates_self: false,
                    block_param: None,
                })
            }
            _ => None,
        };
        match taken {
            Some(m) => methods.push(m),
            None => refused.push(call.clone()),
        }
        false
    });
    lc.methods.retain(|m| !(m.receiver == MethodReceiver::Class && methods.iter().any(|n| n.name == m.name)));
    lc.methods.extend(methods);
    refused
}

/// `Sidekiq::Job`'s `jid` / `jid=`, which `perform_native` sets before
/// `perform` as Sidekiq's processor does. One the worker writes stays.
fn add_jid_accessor(lc: &mut LibraryClass, app: &App) {
    let has = |lc: &LibraryClass, n: &str| {
        lc.methods.iter().any(|m| m.receiver == MethodReceiver::Instance && m.name.as_str() == n)
            || ancestry(app, lc).iter().any(|c| c.methods.iter().any(|m| m.receiver == MethodReceiver::Instance && m.name.as_str() == n))
    };
    let span = Span::synthetic();
    let method = |name: &str, params: Vec<crate::dialect::Param>, body: Expr, kind: crate::dialect::AccessorKind, ret: Ty| MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: span,
        name: Symbol::from(name),
        receiver: MethodReceiver::Instance,
        params,
        body,
        signature: Some(Ty::Fn(Box::new(crate::ty::FnTy {
            params: if name.ends_with('=') {
                vec![crate::ty::Param { name: Symbol::from("value"), ty: Ty::Str.into(), kind: crate::ty::ParamKind::Required }].into()
            } else {
                Vec::new().into()
            },
            block: None,
            ret: std::sync::Arc::new(ret),
            effects: crate::effect::EffectSet::pure(),
        }))),
        effects: crate::effect::EffectSet::default(),
        enclosing_class: Some(lc.name.0.clone()),
        kind,
        is_async: false,
        mutates_self: name.ends_with('='),
        block_param: None,
    };
    if !has(lc, "jid") {
        let read = typed(span, ExprNode::Ivar { name: Symbol::from("jid") }, Ty::Str);
        let m = method("jid", Vec::new(), read, crate::dialect::AccessorKind::AttributeReader, Ty::Str);
        lc.methods.push(m);
    }
    if !has(lc, "jid=") {
        let mut value = Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from("value") });
        value.ty = Some(Ty::Str);
        let assign = typed(span, ExprNode::Assign { target: crate::expr::LValue::Ivar { name: Symbol::from("jid") }, value }, Ty::Str);
        let m = method("jid=", vec![crate::dialect::Param::positional(Symbol::from("value"))], assign, crate::dialect::AccessorKind::AttributeWriter, Ty::Str);
        lc.methods.push(m);
    }
}

/// A `next` in the block's own body, outside any block nested in it.
fn next_to_return(e: &mut Expr) {
    if let ExprNode::Next { value } = &mut *e.node {
        let value = value.take().unwrap_or_else(|| Expr::new(e.span, ExprNode::Lit { value: Literal::Nil }));
        *e.node = ExprNode::Return { value };
        return;
    }
    if matches!(&*e.node, ExprNode::Lambda { .. }) {
        return;
    }
    e.node.for_each_child_mut(&mut next_to_return);
}

/// The worker's or job's own or nearest ancestor's `name` hook, as Sidekiq's
/// `sidekiq_retry_in_block` is inherited.
fn retry_hook(app: &App, worker: &str, name: &str) -> Option<String> {
    let by_name = |n: &str| app.library_classes.iter().find(|lc| lc.name.0.as_str() == n);
    let mut cur = by_name(worker);
    for _ in 0..32 {
        let lc = cur?;
        if lc.methods.iter().any(|m| m.receiver == MethodReceiver::Class && m.name.as_str() == name) {
            return Some(lc.name.0.as_str().to_string());
        }
        cur = lc.parent.as_ref().and_then(|p| by_name(p.0.as_str()));
    }
    None
}

/// `JobRegistry.native_retry_in(worker, count, exception, msg)` and
/// `native_retries_exhausted(worker, msg, exception)`: the hook of the
/// worker, or of the ActiveJob job the envelope names as `wrapped`,
/// or Sidekiq's default (0, the default delay; false, to the morgue). A
/// hook that raises falls back to the default, as `JobRetry` rescues it.
pub fn retry_hooks_source(app: &App, plans: &[NativePlan]) -> String {
    let mut retry_in = String::new();
    let mut exhausted = String::new();
    let workers = plans.iter().filter(|p| p.is_payload() && unreadable(p).is_none()).map(|p| p.worker.as_str());
    let jobs = app.job_plans.iter().filter(|p| p.is_payload()).map(|p| p.job.as_str());
    for class in workers.chain(jobs) {
        if let Some(owner) = retry_hook(app, class, RETRY_IN) {
            retry_in.push_str(&format!(
                "    when {}\n      SidekiqEnvelope.retry_in_choice({owner}.{RETRY_IN}(count, exception, msg))\n",
                ruby_str(class)
            ));
        }
        if let Some(owner) = retry_hook(app, class, RETRIES_EXHAUSTED) {
            exhausted.push_str(&format!(
                "    when {}\n      {owner}.{RETRIES_EXHAUSTED}(msg, exception) == :discard\n",
                ruby_str(class)
            ));
        }
    }
    let wrap = |arms: &str, default: &str, rescued: &str| {
        if arms.is_empty() {
            format!("    {default}\n")
        } else {
            format!("    case worker\n{arms}    else\n      {default}\n    end\n  rescue {rescued}\n    {default}\n")
        }
    };
    // Not Sidekiq's StandardError: its manager replaces a processor that dies of any other, this worker has none to. A shutdown still ends it.
    let exhausted_rescue = "Exception => e\n    raise e if e.is_a?(SignalException) || e.is_a?(SystemExit)";
    format!(
        "  def self.native_retry_in(worker, count, exception, msg)\n{}  end\n\n  def self.native_retries_exhausted(worker, msg, exception)\n{}  end\n\n",
        wrap(&retry_in, "0", "Exception"),
        wrap(&exhausted, "false", exhausted_rescue),
    )
}

/// `JobRegistry.perform_native(worker, args, jid)`, which the worker runs
/// for a popped job that isn't ActiveJob's: one `when` per planned worker,
/// spelled as a literal class (a name from the wire is never turned into
/// one), that reads each argument back with its codec and calls
/// `W.new.perform(…)` with as many as the job carries, as Sidekiq's
/// processor does. False for a class this app doesn't have, which the
/// worker fails as Sidekiq's NameError. Written for every tree on
/// `:sidekiq`, with no arms when there are no workers.
pub fn perform_native_source(plans: &[NativePlan]) -> String {
    let mut helpers = String::new();
    let mut arms = String::new();
    for plan in plans.iter().filter(|p| p.is_payload() && unreadable(p).is_none()) {
        let readable: Vec<&NativeParam> = plan.params.iter().take_while(|p| p.codec != NativeCodec::Omitted).collect();
        let required = plan.params.iter().filter(|p| !p.optional).count();
        let total = plan.params.len();
        let reads: Vec<String> = readable
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let at = format!("{}#perform argument {i} (`{}`)", plan.worker, p.name.as_str());
                read_native(&p.codec, &format!("args[{i}]"), &ruby_str(&at), &format!("{}_{i}", plan.suffix()), 0, &mut helpers)
            })
            .collect();
        arms.push_str(&format!("    when {}\n", ruby_str(&plan.worker)));
        arms.push_str("      n = SidekiqEnvelope.native_args(args)\n");
        let expected = if required == total { required.to_string() } else { format!("{required}..{total}") };
        for k in required..=readable.len() {
            let kw = if k == required { "if" } else { "elsif" };
            arms.push_str(&format!("      {kw} n == {k}\n        w = {}.new\n        w.jid = jid\n        w.perform({})\n", plan.worker, reads[..k].join(", ")));
        }
        if readable.len() < total {
            let why = format!("{}#perform argument {}: no call site in this app passes it, so its type is unknown", plan.worker, readable.len());
            arms.push_str(&format!("      elsif n <= {total}\n        raise TypeError, {}\n", ruby_str(&why)));
        }
        arms.push_str(&format!(
            "      else\n        raise ArgumentError, \"wrong number of arguments (given \" + n.to_s + \", expected {expected})\"\n      end\n      true\n"
        ));
    }
    let mut s = helpers;
    s.push_str("  def self.perform_native(worker, args, jid)\n");
    if arms.is_empty() {
        s.push_str("    false\n");
    } else {
        s.push_str(&format!("    case worker\n{arms}    else\n      false\n    end\n"));
    }
    s.push_str("  end\n\n");
    s
}

/// Why the worker can't read a planned worker's arguments back, if it can't:
/// a nil or a mixed scalar inside an Array or a Hash has no typed slot.
pub fn unreadable(plan: &NativePlan) -> Option<String> {
    fn inner_ok(c: &NativeCodec) -> bool {
        match c {
            NativeCodec::Bool | NativeCodec::Int | NativeCodec::Float | NativeCodec::Str => true,
            NativeCodec::Array(x) | NativeCodec::Hash(x) => **x == NativeCodec::Scalar || inner_ok(x),
            _ => false,
        }
    }
    fn top_ok(c: &NativeCodec) -> bool {
        match c {
            NativeCodec::Null | NativeCodec::Omitted | NativeCodec::Scalar => true,
            NativeCodec::Nullable(x) => inner_ok(x),
            other => inner_ok(other),
        }
    }
    plan.params.iter().find(|p| !top_ok(&p.codec)).map(|p| {
        format!(
            "`{}`'s Array or Hash holds nil or values of different types, which Roundhouse's Sidekiq worker can't read back into a typed `perform`",
            p.name.as_str()
        )
    })
}

/// The value at `v` read back as `codec`, as Ruby text; an Array or a Hash
/// gets a helper in `helpers`, which builds its result from a typed seed.
fn read_native(codec: &NativeCodec, v: &str, at: &str, id: &str, depth: usize, helpers: &mut String) -> String {
    let e = "SidekiqEnvelope";
    match codec {
        NativeCodec::Bool => format!("{e}.native_bool({v}, {at})"),
        NativeCodec::Int => format!("{e}.native_int({v}, {at})"),
        NativeCodec::Float => format!("{e}.native_float({v}, {at})"),
        NativeCodec::Str => format!("{e}.native_str({v}, {at})"),
        NativeCodec::Null => format!("{e}.native_null({v}, {at})"),
        NativeCodec::Scalar => format!("{e}.native_scalar({v}, {at})"),
        NativeCodec::Omitted => "nil".to_string(),
        NativeCodec::Nullable(inner) => {
            format!("({v}.nil? ? nil : {})", read_native(inner, v, at, id, depth, helpers))
        }
        NativeCodec::Array(inner) if **inner == NativeCodec::Scalar => format!("{e}.native_scalar_array({v}, {at})"),
        NativeCodec::Hash(inner) if **inner == NativeCodec::Scalar => format!("{e}.native_scalar_hash({v}, {at})"),
        NativeCodec::Array(inner) | NativeCodec::Hash(inner) => {
            let name = format!("native_read_{id}_{depth}");
            let each = read_native(inner, "x", "where", id, depth + 1, helpers);
            let seed = seed(codec);
            let body = if matches!(codec, NativeCodec::Array(_)) {
                format!("    {e}.native_array(v, where)\n    out = {seed}\n    out.clear\n    v.each {{ |x| out << {each} }}\n    out\n")
            } else {
                format!("    {e}.native_hash(v, where)\n    out = {seed}\n    out.clear\n    v.each {{ |k, x| out[k.to_s] = {each} }}\n    out\n")
            };
            helpers.push_str(&format!("  def self.{name}(v, where)\n{body}  end\n\n"));
            format!("{name}({v}, {at})")
        }
    }
}

/// A literal of `codec`'s type, the form Spinel infers an element type from.
fn seed(codec: &NativeCodec) -> String {
    match codec {
        NativeCodec::Bool => "true".to_string(),
        NativeCodec::Int => "0".to_string(),
        NativeCodec::Float => "0.0".to_string(),
        NativeCodec::Str => "\"\"".to_string(),
        NativeCodec::Array(x) => format!("[{}]", seed(x)),
        NativeCodec::Hash(x) => format!("{{ \"\" => {} }}", seed(x)),
        _ => "nil".to_string(),
    }
}

/// The JSON for `v` under `codec`, as Ruby text. `depth` keeps the block
/// variables of nested Arrays and Hashes apart.
fn write_expr(codec: &NativeCodec, v: &str, depth: usize) -> String {
    let a = "ActiveJob::Arguments";
    match codec {
        NativeCodec::Bool => format!("{a}.bool({v})"),
        NativeCodec::Int => format!("{a}.int({v})"),
        NativeCodec::Float => format!("{a}.float({v})"),
        NativeCodec::Str => format!("{a}.str({v})"),
        NativeCodec::Null => format!("{a}.null"),
        NativeCodec::Scalar => format!("SidekiqPush.native_value({v})"),
        NativeCodec::Omitted => "\"\"".to_string(),
        NativeCodec::Nullable(inner) => format!("({v}.nil? ? {a}.null : {})", write_expr(inner, v, depth)),
        NativeCodec::Array(inner) => {
            let e = format!("e{depth}");
            format!("{a}.list({v}.map {{ |{e}| {} }})", write_expr(inner, &e, depth + 1))
        }
        NativeCodec::Hash(inner) => {
            let (k, e) = (format!("k{depth}"), format!("e{depth}"));
            format!(
                "(\"{{\" + {v}.map {{ |{k}, {e}| {a}.str({k}) + \":\" + {} }}.join(\",\") + \"}}\")",
                write_expr(inner, &e, depth + 1)
            )
        }
    }
}

fn ruby_str(s: &str) -> String {
    crate::emit::ruby::expr::ruby_str_literal(s)
}
