//! ActiveJob class-side call idiom: `NotifyCommentJob.perform_later(c)`
//! enqueues; under the transpiled runtime the adapter is `:inline` (the
//! solid_queue-era starting point — no queue daemon in-process), so the
//! class-side entry runs the job synchronously:
//!
//!   def self.perform_later(comment)
//!     new.perform(comment)
//!   end
//!
//! `perform_now` gets the identical wrapper (its Rails semantics is
//! already synchronous). `SendWebmentionJob.set(wait: 5.minutes)`
//! returns a scheduling proxy in Rails; inline semantics has nothing
//! to defer, so `Job.set(…).perform_later(args)` folds to
//! `Job.perform_later(args)` at the call site, the dropped options
//! ledgered as residue (see `fold_set_chains`).
//!
//! Job classes are those whose parent chain (within the ingested set)
//! reaches ActiveJob::Base. On a target with native keywords (the Ruby
//! family), a `perform` with keywords gets a wrapper with its own
//! parameter list that forwards each keyword by name
//! (`new.perform(article, count: count)`); elsewhere it stays unwrapped
//! on the residue ledger. A `**rest` keyword, a block,
//! `...` forwarding or a keyword default that isn't a literal stays
//! unwrapped on the residue ledger, and each call to the missing
//! entry point is an error.
//!
//! Structural pass on `app.library_classes` (where `app/jobs/*.rb`
//! ingest); runs on the post-analyze hook so every target's tree
//! carries the wrappers.

use std::collections::{BTreeMap, BTreeSet};

use crate::app::App;
use crate::diagnostic::Diagnostic;
use crate::expr::{Expr, ExprNode};
use crate::ident::Symbol;
use crate::ty::{FnTy, Ty};

/// A value that reads the same wherever and whenever it is evaluated: a literal, or an Array or Hash of them.
fn is_literal_value(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Lit { .. } => true,
        ExprNode::Array { elements, .. } => elements.iter().all(is_literal_value),
        ExprNode::Hash { entries, .. } => entries.iter().all(|(k, v)| is_literal_value(k) && is_literal_value(v)),
        _ => false,
    }
}

pub fn apply_job_class_side(app: &mut App) -> Vec<Diagnostic> {
    apply_job_class_side_for(app, true)
}

/// `drains`: the target's server drains the in-process queue (the Ruby
/// family registers a drain at boot), so a job scheduled for later waits
/// for its time. Elsewhere a job runs inline, at once.
pub fn apply_job_class_side_for(app: &mut App, drains: bool) -> Vec<Diagnostic> {
    // From config/recurring.yml alone, so an app with no job class gets them too.
    let mut diags = super::recurring_tasks::diagnostics(app, drains);

    // Transitive parent-chain closure (ApplicationJob names
    // ActiveJob::Base; concrete jobs name ApplicationJob).
    let mut jobs: BTreeSet<String> = BTreeSet::new();
    loop {
        let mut changed = false;
        for lc in app.library_classes.iter() {
            let name = lc.name.0.as_str();
            if jobs.contains(name) {
                continue;
            }
            if let Some(p) = &lc.parent {
                let ps = p.0.as_str();
                if ps == "ActiveJob::Base" || jobs.contains(ps) {
                    jobs.insert(name.to_string());
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    resolve_own_class(app, &jobs);
    let workers = sidekiq_workers(app);
    let wrapped = workers_with_positional_perform(app, &workers);
    let has_perform = workers_with_any_perform(app, &workers);
    let delay_folds = without_delayed_enqueue_overrides(app, &wrapped);
    if jobs.is_empty() && workers.is_empty() {
        return diags;
    }

    // `Job.set(wait:/queue:/priority:).perform_later(args)` folds to
    // `Job.perform_later(args)` at the call site. Inline semantics has
    // nothing to schedule, so the options were always dropped; folding
    // drops them HERE (ledgered per site) instead of routing through a
    // class-side `set` answering the class object — which no target's
    // types can name (the RBS said `-> Job`, an instance, and spinel's
    // C returned an `sp_Class` through it: 13 cc errors on lobsters).
    //
    // Under `queue_adapter :sidekiq` the options mean something: a
    // `perform_later` with literal `wait:`, `wait_until:` or `queue:`
    // folds to `Job.perform_later_with(<at>, <queue>, args)` instead,
    // and the Ruby-family push schedules the job or picks its queue
    // (`lower::job_payload`). `at` is the epoch in seconds as a Float,
    // 0.0 for none; `queue` a String, "" for the job's own.
    let sidekiq = app.queue_adapter.as_deref() == Some("sidekiq");
    // A literal `set(wait:/wait_until:/queue:)` is kept, as
    // `perform_later_with`, under every adapter that queues: the
    // in-process queue holds a job until its time (`ActiveJob.enqueue_at_on`).
    // Rails' `:inline` adapter has no later (it raises), so it keeps the
    // fold. Its `:test` adapter holds the job with its time
    // (`ActiveJob.hold_at`) for `assert_enqueued_with(at:)` to read.
    // Per job: a job's own `self.queue_adapter = :test` keeps its wait
    // under an `:inline` app, and its own `:inline` drops it.
    let inline_jobs: BTreeSet<String> = if sidekiq {
        BTreeSet::new()
    } else {
        jobs.iter()
            .filter(|j| {
                super::job_payload::job_adapter(app, j).or_else(|| app.queue_adapter.clone()).as_deref() == Some("inline")
            })
            .cloned()
            .collect()
    };
    let own_queues: crate::det::HashMap<String, String> = app
        .library_classes
        .iter()
        .filter(|lc| jobs.contains(lc.name.0.as_str()))
        .map(|lc| (lc.name.0.as_str().to_string(), super::job_payload::queue_name(app, lc)))
        .collect();
    // Under `:sidekiq` a native worker's literal `sidekiq_options` go
    // into its envelope (`lower::sidekiq_native`). Read before the loop
    // below strips them from the classes.
    // A worker with a class-side `perform_async` of its own isn't folded,
    // so its calls keep dispatching to it; enqueueing one under `:sidekiq`
    // is an error (found by folding a copy of each body, below).
    let own_async =
        if sidekiq { super::sidekiq_native::own_perform_async(app, &wrapped) } else { std::collections::BTreeMap::new() };
    let refused: BTreeSet<String> = own_async.keys().cloned().collect();
    let refused_delay: BTreeSet<String> = delay_folds.intersection(&refused).cloned().collect();
    let native_wrapped: BTreeSet<String> = wrapped.difference(&refused).cloned().collect();
    let native_delay: BTreeSet<String> = delay_folds.difference(&refused).cloned().collect();
    let mut native_options: std::collections::BTreeMap<String, Vec<(String, String)>> = std::collections::BTreeMap::new();
    if sidekiq {
        for lc in app.library_classes.iter().filter(|lc| native_wrapped.contains(lc.name.0.as_str())) {
            let (opts, warnings) = super::sidekiq_native::options(app, lc);
            native_options.insert(lc.name.0.as_str().to_string(), opts);
            diags.extend(warnings);
        }
    }
    let mut unfolded: BTreeSet<String> = BTreeSet::new();
    let mut folded: Vec<crate::span::Span> = Vec::new();
    let mut delayed: Vec<crate::span::Span> = Vec::new();
    let mut scheduled = SetFolds { in_process: !sidekiq, inline: inline_jobs, ..SetFolds::default() };
    let mut native = super::sidekiq_native::NativeFolds::default();
    let mut refused_folds = super::sidekiq_native::NativeFolds::default();
    let native_models = super::sidekiq_native::native_models(app);
    super::for_each_hook_body(app, &mut |body| {
        fold_set_chains(body, &jobs, &mut unfolded, &mut folded, Some(&mut scheduled));
        // Under `:sidekiq` a worker's enqueues keep their delay, queue
        // and retry, folded to `perform_async_with`; what's left (a
        // splat) drops its delay below, as before.
        if sidekiq {
            if !refused.is_empty() {
                let mut probe = body.clone();
                super::sidekiq_native::fold_sites(&mut probe, &refused, &refused_delay, &mut refused_folds, &native_models);
            }
            super::sidekiq_native::fold_sites(body, &native_wrapped, &native_delay, &mut native, &native_models);
        }
        fold_delayed_enqueues(body, &delay_folds, &mut delayed);
    });
    // A test's own `Job.set(wait_until: t).perform_later(x)` too: the test
    // adapter holds it with its time, and nothing defines a class-side `set`.
    for tm in app.test_modules.iter_mut() {
        let bodies = tm.tests.iter_mut().map(|t| &mut t.body).chain(tm.setup.iter_mut()).chain(tm.helpers.iter_mut().map(|h| &mut h.body));
        for body in bodies {
            fold_set_chains(body, &jobs, &mut unfolded, &mut folded, Some(&mut scheduled));
        }
    }
    // With no drain, the wrapper runs the job inline: its time is not kept.
    for span in scheduled.waits.iter().filter(|_| !sidekiq && !drains) {
        diags.push(crate::lower::residue_diagnostic(
            "job_class_side",
            "job-set-options",
            *span,
            "in-process queue",
            "`set(wait:/wait_until:)` is dropped on this target: no server drains its job queue, \
             so the job runs inline, at once (the Ruby-family lanes hold it until its time)"
                .to_string(),
        ));
    }
    diags.extend(super::sidekiq_native::rejected_diagnostics(&native));
    for worker in refused_folds.workers.union(&refused_folds.splatted) {
        if let Some(own) = own_async.get(worker) {
            diags.push(super::sidekiq_native::own_perform_async_error(worker, own));
        }
    }
    for span in &scheduled.priority {
        diags.push(crate::lower::residue_diagnostic(
            "job_class_side",
            "job-set-options",
            *span,
            "priority not modeled",
            "`set(priority:)` is dropped: Sidekiq doesn't order jobs by it, but Rails still \
             writes it into the payload's `priority`, which here stays null"
                .to_string(),
        ));
    }
    for span in scheduled.rejected.iter().filter(|_| !sidekiq) {
        folded.push(*span);
    }
    for span in scheduled.rejected.iter().filter(|_| sidekiq) {
        let mut d = crate::lower::residue_diagnostic(
            "job_class_side",
            "job-set-options",
            *span,
            "not a literal option",
            "under queue_adapter :sidekiq a `set(...)` before `perform_later` must be literal \
             `wait:`, `wait_until:` or `queue:` options; this one can't be honored, and the job \
             would run early or on the wrong queue"
                .to_string(),
        );
        d.severity = crate::diagnostic::Severity::Error;
        diags.push(d);
    }
    for span in delayed {
        diags.push(crate::lower::residue_diagnostic(
            "job_class_side",
            "worker-delay",
            span,
            "inline job semantics",
            "`perform_in`/`perform_at` delays are dropped under inline job semantics".to_string(),
        ));
    }
    for span in folded {
        diags.push(crate::lower::residue_diagnostic(
            "job_class_side",
            "job-set-options",
            span,
            "inline job semantics",
            "`set(wait:/queue:/priority:)` options are dropped under inline job semantics"
                .to_string(),
        ));
    }

    // The jobs given a synthesized `perform_later`: the ones
    // `lower::job_payload` can plan a payload for.
    let mut own_entries: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for lc in &app.library_classes {
        own_entries.entry(lc.name.0.as_str().into()).or_default().extend(lc.methods.iter()
            .filter(|m| m.receiver == crate::dialect::MethodReceiver::Class).map(|m| m.name.as_str().to_string()));
    }
    let adapters: BTreeMap<_, _> = jobs.iter().map(|name| (name.clone(), super::job_payload::job_adapter(app, name))).collect();
    let mut payload_jobs: BTreeSet<String> = BTreeSet::new();
    let native_keywords = app.native_library_keywords;
    // Jobs refused a wrapper: their `perform_later` / `perform_now`
    // call sites call nothing, so each is an error below.
    let mut refused: std::collections::BTreeMap<String, BTreeSet<String>> = std::collections::BTreeMap::new();
    // The workers given a `perform_async` under `:sidekiq`, which
    // `sidekiq_native` plans a push for.
    let mut native_workers: BTreeSet<String> = BTreeSet::new();
    let inherited_performs: crate::det::HashMap<String, crate::dialect::MethodDef> = if sidekiq {
        app.library_classes
            .iter()
            .filter(|lc| wrapped.contains(lc.name.0.as_str()))
            .filter_map(|lc| super::sidekiq_native::inherited_perform(app, lc).map(|m| (lc.name.0.as_str().to_string(), m)))
            .collect()
    } else {
        Default::default()
    };
    for lc in app.library_classes.iter_mut() {
        let is_worker = workers.contains(lc.name.0.as_str());
        if !is_worker && !jobs.contains(lc.name.0.as_str()) {
            continue;
        }
        if is_worker {
            // A worker with no `perform` anywhere in its own chain is an
            // abstract base, not an entry point: strip its Sidekiq wiring
            // quietly, as a wrapped worker's is stripped below, and
            // generate no wrapper. A concrete subclass that defines its
            // own positional `perform` is still wrapped (`wrapped`
            // walks the same chain), so this only drops the base's own
            // dead include and options.
            if !has_perform.contains(lc.name.0.as_str()) {
                lc.includes.retain(|inc| !SIDEKIQ_MODULES.contains(&inc.0.as_str()));
                // A base's retry blocks are its subclasses' too, as Sidekiq inherits them.
                if sidekiq {
                    for call in super::sidekiq_native::take_retry_blocks(lc) {
                        diags.push(retry_block_error(lc.name.0.as_str(), call.span));
                    }
                }
                lc.unknown_calls.retain(|call| {
                    !matches!(&*call.node, ExprNode::Send { recv: None, method, .. }
                        if SIDEKIQ_CLASS_MACROS.contains(&method.as_str()))
                });
                continue;
            }
            // The include and options stay on a worker no wrapper is generated for, so it reads as the unsupported class it is.
            if !wrapped.contains(lc.name.0.as_str()) {
                let span = lc
                    .methods
                    .iter()
                    .find(|m| m.receiver == crate::dialect::MethodReceiver::Instance && m.name.as_str() == "perform")
                    .map_or(lc.parent_span, |m| m.name_span);
                diags.push(Diagnostic::unsupported(span, None, "Sidekiq worker without a positional perform",
                    "the inline perform_async wrapper forwards positional arguments only"));
                continue;
            }
            lc.includes.retain(|inc| !SIDEKIQ_MODULES.contains(&inc.0.as_str()));
            if sidekiq {
                for call in super::sidekiq_native::take_retry_blocks(lc) {
                    diags.push(retry_block_error(lc.name.0.as_str(), call.span));
                }
            }
            let before = lc.unknown_calls.len();
            lc.unknown_calls.retain(|call| {
                !matches!(&*call.node, ExprNode::Send { recv: None, method, .. }
                    if SIDEKIQ_CLASS_MACROS.contains(&method.as_str()))
            });
            // Under `:sidekiq` the literal options are carried into the
            // envelope (`sidekiq_native::options` warns for the rest), and
            // the retry blocks are class methods the worker calls.
            if !sidekiq && lc.unknown_calls.len() != before {
                diags.push(crate::lower::residue_diagnostic(
                    "job_class_side",
                    "worker-options",
                    crate::span::Span::synthetic(),
                    "inline job semantics",
                    format!(
                        "job_class_side: `{}` — sidekiq_options / retry hooks are dropped under inline job semantics",
                        lc.name.0.as_str()
                    ),
                ));
            }
        }
        // Sidekiq reads an ActiveJob job's blocks through its wrapper (`delay_for`'s `msg["wrapped"]`), which the worker doesn't yet.
        if sidekiq && !is_worker && adapters.get(lc.name.0.as_str()).and_then(|a| a.as_deref()).is_none_or(|a| a == "sidekiq") {
            for call in &lc.unknown_calls {
                if let ExprNode::Send { recv: None, method, .. } = &*call.node
                    && matches!(method.as_str(), "sidekiq_retry_in" | "sidekiq_retries_exhausted")
                {
                    let mut d = crate::lower::residue_diagnostic(
                        "job_class_side",
                        "job-retry-block",
                        call.span,
                        "retry block not lowered",
                        format!(
                            "job_class_side: `{}` — an ActiveJob job's {} isn't called by Roundhouse's Sidekiq worker; its failed jobs would take Sidekiq's default handling",
                            lc.name.0.as_str(),
                            method.as_str()
                        ),
                    );
                    d.severity = crate::diagnostic::Severity::Error;
                    diags.push(d);
                }
            }
        }
        let entries: &[&str] = if is_worker { &["perform_async"] } else { &["perform_later", "perform_now"] };
        let class_side = &own_entries[lc.name.0.as_str()];
        let adapter = adapters.get(lc.name.0.as_str()).and_then(|a| a.as_deref());
        let own_perform = lc
            .methods
            .iter()
            .find(|m| {
                m.receiver == crate::dialect::MethodReceiver::Instance
                    && m.name.as_str() == "perform"
            })
            .cloned();
        // Under `:sidekiq` a worker that inherits `perform` gets its own
        // wrappers too: its pushes name its own class, with its own
        // options (`ChildWorker < OptionsWorker`).
        let own_perform = match own_perform {
            None if sidekiq && is_worker => inherited_performs.get(lc.name.0.as_str()).cloned(),
            found => found,
        };
        let Some(perform) = own_perform else {
            continue;
        };
        // The entries a refused job is left without (one it defines
        // itself stays callable).
        let missing: BTreeSet<String> = entries
            .iter()
            .chain(if is_worker { [].iter() } else { ["perform_later_with"].iter() })
            .filter(|e| !class_side.contains(**e))
            .map(|e| e.to_string())
            .collect();
        let own_name = lc.name.0.as_str().to_string();
        if perform.params.iter().any(|p| p.forwarding) {
            diags.push(Diagnostic::unsupported(perform.name_span, None, "full forwarding job wrapper",
                "the generated job wrapper cannot preserve a full forwarding packet"));
            refused.insert(own_name, missing);
            continue;
        }
        // Not on a target whose keywords are trailing positionals: there a required keyword has no slot a caller can name.
        // A job's named keywords forward by name (`count: count`), as
        // ActiveJob's do; a `**rest` keyword bundle and a worker's
        // keywords don't. Sidekiq passes a worker its JSON args
        // positionally, so a worker has no keywords to forward.
        if perform.params.iter().any(|p| p.keyword && (!native_keywords || p.rest || is_worker)) {
            diags.push(residue(&perform, "keyword parameters do not forward positionally"));
            // Only where a job's keywords forward at all: elsewhere a
            // keyword job is unwrapped on the ledger as before.
            if native_keywords && !is_worker {
                refused.insert(own_name, missing);
            }
            continue;
        }
        // The wrapper repeats `perform`'s parameter list, defaults
        // included, so a default is evaluated when the job is enqueued
        // and on the class: right only for a literal (or an Array or Hash
        // of literals, a fresh one per call either way), which reads the
        // same wherever and whenever it is evaluated. `label: Time.now`
        // or `label: default_label` would be evaluated at the wrong time
        // or not resolve at all.
        if perform.params.iter().any(|p| p.keyword && p.default.as_ref().is_some_and(|d| !is_literal_value(d))) {
            diags.push(residue(&perform, "a keyword default that isn't a literal is evaluated by perform, not the wrapper"));
            refused.insert(own_name, missing);
            continue;
        }
        if perform.block_param.is_some() {
            diags.push(residue(&perform, "the wrapper cannot forward a block"));
            if !is_worker {
                refused.insert(own_name, missing);
            }
            continue;
        }

        let (param_tys, ret_ty): (Vec<Option<Ty>>, Option<Ty>) = match &perform.signature {
            Some(Ty::Fn(fn_ty)) if fn_ty.params.len() == perform.params.len() => {
                let FnTy { params, ret, .. } = &**fn_ty;
                (
                    params.iter().map(|p| Some((*p.ty).clone())).collect(),
                    Some((**ret).clone()),
                )
            },
            _ => (vec![None; perform.params.len()], None),
        };

        let span = perform.body.span;
        let mut wrappers: Vec<crate::dialect::MethodDef> = Vec::new();
        for &entry in entries {
            if class_side.contains(entry) {
                continue;
            }
            let mut keywords: Vec<(Expr, Expr)> = Vec::new();
            let mut args: Vec<Expr> = perform
                .params
                .iter()
                .zip(param_tys.iter())
                .enumerate()
                .filter_map(|(i, (p, ty))| {
                    let mut v = Expr::new(
                        span,
                        ExprNode::Var {
                            id: crate::ident::VarId(i as u32),
                            name: p.name.clone(),
                        },
                    );
                    v.ty = ty.clone();
                    if p.keyword {
                        let mut key = Expr::new(span, ExprNode::Lit { value: crate::expr::Literal::Sym { value: p.name.clone() } });
                        key.ty = Some(Ty::Sym);
                        keywords.push((key, v));
                        return None;
                    }
                    if p.rest {
                        v.ty = Some(Ty::Array { elem: std::sync::Arc::new(ty.clone().unwrap_or(Ty::Untyped)) });
                        return Some(Expr::new(span, ExprNode::Splat { value: v }));
                    }
                    Some(v)
                })
                .collect();
            // `new.perform(article, count: count, label: label)`.
            if !keywords.is_empty() {
                args.push(Expr::new(span, ExprNode::Hash { entries: keywords, kwargs: true }));
            }
            let mut new_call = Expr::new(
                span,
                ExprNode::Send {
                    recv: None,
                    method: Symbol::from("new"),
                    args: vec![],
                    block: None,
                    parenthesized: false,
                },
            );
            new_call.ty = Some(Ty::Class { id: lc.name.clone(), args: vec![].into() });
            let mut body = Expr::new(
                span,
                ExprNode::Send {
                    recv: Some(new_call),
                    method: Symbol::from("perform"),
                    args,
                    block: None,
                    parenthesized: true,
                },
            );
            body.ty = ret_ty.clone();
            // `perform_later` LOGS before dispatching. Rails' test
            // helpers count enqueues, and the inline adapter has no
            // queue to count — so the log is the seam that answers
            // them, and `perform_later` is the only entry that
            // enqueues (`perform_now` runs without one, in Rails as
            // here).
            let body = if matches!(entry, "perform_later" | "perform_async") {
                let mut record = Expr::new(
                    span,
                    ExprNode::Send {
                        recv: Some(Expr::new(
                            span,
                            ExprNode::Const { path: vec![Symbol::from("ActiveJob")] },
                        )),
                        method: Symbol::from("record_performed"),
                        args: vec![{
                            let mut lit = Expr::new(
                                span,
                                ExprNode::Lit {
                                    value: crate::expr::Literal::Str {
                                        value: lc.name.0.as_str().to_string(),
                                    },
                                },
                            );
                            lit.ty = Some(Ty::Str);
                            lit
                        }],
                        block: None,
                        parenthesized: true,
                    },
                );
                record.ty = Some(Ty::Nil);
                // …and THEN ONE OF THREE THINGS, in this order.
                //
                // `ActiveJob.enqueue_only` — the `:test` adapter: record
                // and return. Rails' test environment runs `:test`, not
                // `:inline`, and the difference is load-bearing rather
                // than cosmetic: campfire's `Message` has
                // `after_create_commit -> { room.receive(self) }` whose
                // tail is a `perform_later`, so dispatching would run
                // `Room::MessagePusher` for every message a FIXTURE
                // loads and take the whole suite down in its
                // unresolvable nested join.
                //
                // `ActiveJob.drain_registered` — a real queue: hand the
                // work over and return, which is what Rails' production
                // adapters do and what `perform_later` has always
                // promised. A ZERO-ARGUMENT PROC closing over the
                // arguments is what makes this expressible on a strict
                // target: a job queue is heterogeneous by nature, and
                // `() -> nil` is the one type every entry shares
                // whatever it closed over.
                //
                // Otherwise INLINE, unchanged. A job put on a queue
                // nobody drains is a job silently dropped, so the
                // enqueue arm is taken only when a drain has said it
                // exists — `main.rb` registers one, the emitted test
                // harness does not.
                let active_job = |sp| {
                    Expr::new(sp, ExprNode::Const { path: vec![Symbol::from("ActiveJob")] })
                };
                let mut nil_arm = Expr::new(
                    span,
                    ExprNode::Lit { value: crate::expr::Literal::Nil },
                );
                nil_arm.ty = Some(Ty::Nil);

                // The Proc: `{ new.perform(...); nil }`. The trailing
                // nil is what makes every entry's type the same one —
                // `perform` answers whatever the app wrote.
                let mut block_body = Expr::new(
                    span,
                    ExprNode::Seq { exprs: vec![body.clone(), nil_arm.clone()] },
                );
                block_body.ty = Some(Ty::Nil);
                let block = Expr::new(
                    span,
                    ExprNode::Lambda { extra_params: Vec::new(),
                        params: Vec::new(),
                        rest_param: None,
                        block_param: None,
                        block_locals: Vec::new(),
                        body: block_body,
                        block_style: crate::expr::BlockStyle::Do,
                    },
                );
                // AN ARGUMENT, NOT A BLOCK: `ActiveJob.enqueue` names its
                // parameter `^() -> nil` so the runtime file types
                // fully, and RBS has no syntax for naming a block.
                let held_block = block.clone();
                let mut own_queue = Expr::new(
                    span,
                    ExprNode::Lit {
                        value: crate::expr::Literal::Str {
                            value: own_queues.get(lc.name.0.as_str()).cloned().unwrap_or_else(|| "default".to_string()),
                        },
                    },
                );
                own_queue.ty = Some(Ty::Str);
                let mut enqueue = Expr::new(
                    span,
                    ExprNode::Send {
                        recv: Some(active_job(span)),
                        method: Symbol::from("enqueue_on"),
                        args: vec![own_queue, block],
                        block: None,
                        parenthesized: true,
                    },
                );
                enqueue.ty = Some(Ty::Nil);

                let mut drained = Expr::new(
                    span,
                    ExprNode::Send {
                        recv: Some(active_job(span)),
                        method: Symbol::from("drain_registered"),
                        args: vec![],
                        block: None,
                        parenthesized: true,
                    },
                );
                drained.ty = Some(Ty::Bool);
                if adapter == Some("inline") { drained.node = Box::new(ExprNode::Lit { value: crate::expr::Literal::Bool { value: false } }); }
                let mut queued_or_inline = Expr::new(
                    span,
                    ExprNode::If {
                        cond: drained,
                        then_branch: enqueue,
                        else_branch: body,
                    },
                );
                queued_or_inline.ty = Some(Ty::Nil);

                let mut gate = Expr::new(
                    span,
                    ExprNode::Send {
                        recv: Some(active_job(span)),
                        method: Symbol::from("enqueue_only"),
                        args: vec![],
                        block: None,
                        parenthesized: true,
                    },
                );
                gate.ty = Some(Ty::Bool);
                let mut cond = Expr::new(
                    span,
                    ExprNode::Send {
                        recv: Some(gate),
                        method: Symbol::from("!"),
                        args: Vec::new(),
                        block: None,
                        parenthesized: false,
                    },
                );
                cond.ty = Some(Ty::Bool);
                if let Some("inline" | "test") = adapter { cond.node = Box::new(ExprNode::Lit { value: crate::expr::Literal::Bool { value: adapter == Some("inline") } }); }
                // Under `enqueue_only` the work is HELD rather than
                // dropped, so a blockless `perform_enqueued_jobs` can run
                // it later, as Rails' `:test` adapter can
                // (basecamp/once-campfire#296's tests post first and
                // perform after). Same Proc the drain takes.
                let mut hold = Expr::new(
                    span,
                    ExprNode::Send {
                        recv: Some(active_job(span)),
                        method: Symbol::from("hold"),
                        args: vec![
                            {
                                let mut lit = Expr::new(
                                    span,
                                    ExprNode::Lit {
                                        value: crate::expr::Literal::Str {
                                            value: lc.name.0.as_str().to_string(),
                                        },
                                    },
                                );
                                lit.ty = Some(Ty::Str);
                                lit
                            },
                            held_block,
                        ],
                        block: None,
                        parenthesized: true,
                    },
                );
                hold.ty = Some(Ty::Nil);
                let mut guarded = Expr::new(
                    span,
                    ExprNode::If {
                        cond,
                        then_branch: queued_or_inline,
                        else_branch: hold,
                    },
                );
                guarded.ty = Some(Ty::Nil);
                // The wrapper answers NIL, not the perform's value.
                // Rails' `perform_later` answers the job (or `false`),
                // never the result — nothing in any corpus reads it —
                // and a Nil return is what lets the guarded call sit in
                // statement position on the strict targets instead of
                // forcing a `<perform-return> | nil` union.
                let mut seq =
                    Expr::new(span, ExprNode::Seq { exprs: vec![record, guarded, nil_arm] });
                seq.ty = Some(Ty::Nil);
                seq
            } else {
                body
            };
            let mut w = perform.clone();
            w.name = Symbol::from(entry);
            w.receiver = crate::dialect::MethodReceiver::Class;
            w.body = body;
            // Not `perform`'s signature whole: the enqueueing wrapper answers nil, whatever `perform` returns, or the job id
            // the push made (`sidekiq_native::apply_ruby`).
            let answer = if is_worker && sidekiq { super::sidekiq_native::jid_ty() } else { Ty::Nil };
            if matches!(entry, "perform_later" | "perform_async")
                && let Some(Ty::Fn(fn_ty)) = &perform.signature
            {
                let FnTy { params, block, effects, .. } = &**fn_ty;
                w.signature = Some(Ty::Fn(Box::new(FnTy { params: params.clone(), block: block.clone(), ret: std::sync::Arc::new(answer), effects: effects.clone() })));
            }
            wrappers.push(w);
        }

        // `set(options) → self`, only for a job something still calls
        // `set` on OTHER than in the chain folded above (a scheduling
        // proxy kept in a variable, say). Its value is the class object,
        // which `Ty` cannot name, so the signature says `untyped` rather
        // than claim an instance it does not return.
        if !is_worker && !class_side.contains("set") && unfolded.contains(lc.name.0.as_str()) {
            let mut body = Expr::new(span, ExprNode::SelfRef);
            body.ty = Some(Ty::Untyped);
            let mut w = perform.clone();
            w.name = Symbol::from("set");
            w.receiver = crate::dialect::MethodReceiver::Class;
            w.params = vec![crate::dialect::Param::positional(Symbol::from("options"))];
            w.signature = Some(Ty::Fn(Box::new(FnTy {
                params: vec![crate::ty::Param {
                    name: Symbol::from("options"),
                    ty: Ty::Untyped.into(),
                    kind: crate::ty::ParamKind::Required,
                }].into(),
                block: None,
                ret: std::sync::Arc::new(Ty::Untyped),
                effects: crate::effect::EffectSet::pure(),
            })));
            w.body = body;
            wrappers.push(w);
            diags.push(residue(
                &perform,
                "set(wait:/queue:/priority:) options are dropped under inline job semantics",
            ));
        }

        if wrappers.iter().any(|w| w.name.as_str() == "perform_later") {
            payload_jobs.insert(lc.name.0.as_str().to_string());
        }
        // `perform_later_with(at, queue, args)`, for a job a `set(...)`
        // was folded into: `perform_later`'s body, enqueued on `queue`
        // and held until `at` (`ActiveJob.enqueue_at_on`, `hold_at`).
        if scheduled.jobs.contains(lc.name.0.as_str()) && !class_side.contains("perform_later_with") {
            if let Some(later) = wrappers.iter().find(|w| w.name.as_str() == "perform_later") {
                wrappers.push(perform_later_with(later));
            }
        }
        // `perform_async_with(at, queue, retry, shape, argc, args)`,
        // for a worker an enqueue was folded into under `:sidekiq`.
        if is_worker && sidekiq {
            if let Some(async_) = wrappers.iter().find(|w| w.name.as_str() == "perform_async") {
                native_workers.insert(lc.name.0.as_str().to_string());
                let mut extra = Vec::new();
                if native.workers.contains(lc.name.0.as_str()) && !class_side.contains("perform_async_with") {
                    extra.push(super::sidekiq_native::perform_async_with(async_));
                }
                if native.bulk.contains(lc.name.0.as_str()) && !class_side.contains("push_bulk_begin") {
                    extra.extend(super::sidekiq_native::bulk_wrappers(async_));
                }
                wrappers.extend(extra);
            }
        }
        lc.methods.extend(wrappers);
    }
    app.job_plans = super::job_payload::plan_jobs(app, &jobs, &payload_jobs);
    app.native_plans = if sidekiq {
        super::sidekiq_native::plan_workers(app, &native_workers, &native_options)
    } else {
        Vec::new()
    };
    if !refused.is_empty() {
        crate::lower::for_each_hook_body_ref(app, &mut |body| refused_call_sites(body, &refused, &mut diags));
    }
    diags
}

/// An error at each `Job.perform_later` / `perform_now` (or folded
/// `perform_later_with`) of a job refused a wrapper: the declaration's
/// warning says why, and this says the call has nothing to call.
fn refused_call_sites(
    e: &Expr,
    refused: &std::collections::BTreeMap<String, BTreeSet<String>>,
    diags: &mut Vec<Diagnostic>,
) {
    if let ExprNode::Send { recv: Some(r), method, .. } = &*e.node
        && matches!(method.as_str(), "perform_later" | "perform_now" | "perform_later_with")
        && let ExprNode::Const { path } = &*r.node
    {
        let name = path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::");
        let name = name.trim_start_matches("::");
        if refused.get(name).is_some_and(|missing| missing.contains(method.as_str())) {
            diags.push(Diagnostic::unsupported(
                e.span,
                None,
                "call to a job without a generated wrapper",
                format!(
                    "`{name}.{}`: `{name}#perform` takes a `**` keyword rest, a block, `...`, or a keyword default that isn't a literal, so `{name}` gets no `{}`",
                    method.as_str(),
                    method.as_str()
                ),
            ));
        }
    }
    e.node.for_each_child(&mut |c| refused_call_sites(c, refused, diags));
}

/// What the `:sidekiq` fold did: the jobs a `set(...)` was folded into
/// `perform_later_with` for, the `priority:` options it dropped, and the
/// `set(...)` it couldn't honor.
#[derive(Default)]
struct SetFolds {
    /// `wait:` counts from `ActiveJob.clock` (the clock the test harness
    /// travels) rather than `Time.now`: on every adapter but `:sidekiq`,
    /// whose push reads the wall clock with no ActiveJob runtime behind it.
    in_process: bool,
    /// Jobs on `:inline` (their own adapter, else the app's): it has no
    /// later, so their `set(...)` folds away as before.
    inline: BTreeSet<String>,
    jobs: BTreeSet<String>,
    priority: Vec<crate::span::Span>,
    waits: Vec<crate::span::Span>,
    rejected: Vec<crate::span::Span>,
}

/// `<at>` and `<queue>` for a `set(...)`'s literal options, or `None`
/// when they aren't literal `wait:`, `wait_until:`, `queue:` and
/// `priority:` keys. `wait:` is relative to now and `wait_until:`
/// absolute, as Rails reads them, and `wait_until:` wins when both are
/// given; both go through `to_f`, which an
/// Integer, a Float, a Duration and a Time all answer. A literal
/// `wait:` (`90`, `2.seconds`) is folded to its seconds instead.
fn set_options(args: &[Expr], span: crate::span::Span, folds: &mut SetFolds) -> Option<(Expr, Expr)> {
    let [opts] = args else { return None };
    let ExprNode::Hash { entries, .. } = &*opts.node else { return None };
    let typed = |node: ExprNode, ty: Ty| {
        let mut e = Expr::new(span, node);
        e.ty = Some(ty);
        e
    };
    let send = |recv: Expr, method: &str, args: Vec<Expr>, ty: Ty| {
        typed(
            ExprNode::Send { recv: Some(recv), method: Symbol::from(method), args, block: None, parenthesized: false },
            ty,
        )
    };
    let mut at = typed(ExprNode::Lit { value: crate::expr::Literal::Float { value: 0.0 } }, Ty::Float);
    let mut queue = typed(ExprNode::Lit { value: crate::expr::Literal::Str { value: String::new() } }, Ty::Str);
    for (k, v) in entries {
        let ExprNode::Lit { value: crate::expr::Literal::Sym { value: key } } = &*k.node else { return None };
        if matches!(key.as_str(), "wait" | "wait_until") {
            folds.waits.push(k.span);
        }
        match key.as_str() {
            // `wait_until:` wins over `wait:` whichever comes first,
            // as Rails' `set` reads them.
            "wait" if !entries.iter().any(|(k, _)| is_sym(k, "wait_until")) => {
                let now_f = if folds.in_process {
                    let job = typed(ExprNode::Const { path: vec![Symbol::from("ActiveJob")] }, Ty::Untyped);
                    send(job, "clock", vec![], Ty::Float)
                } else {
                    let time = typed(ExprNode::Const { path: vec![Symbol::from("Time")] }, Ty::Untyped);
                    let now = send(
                        time,
                        "now",
                        vec![],
                        Ty::Class { id: crate::ident::ClassId(Symbol::from("Time")), args: vec![].into() },
                    );
                    send(now, "to_f", vec![], Ty::Float)
                };
                // A literal Duration (`2.seconds`, `5.minutes`) folds to
                // its seconds here, so a target with no Duration (go)
                // still gets a plain Float.
                let wait_f = match super::duration::literal_seconds(v) {
                    Some(n) => typed(ExprNode::Lit { value: crate::expr::Literal::Float { value: n as f64 } }, Ty::Float),
                    None => send(v.clone(), "to_f", vec![], Ty::Float),
                };
                at = send(now_f, "+", vec![wait_f], Ty::Float);
            }
            "wait_until" => at = send(v.clone(), "to_f", vec![], Ty::Float),
            "wait" => {}
            "queue" => queue = send(v.clone(), "to_s", vec![], Ty::Str),
            "priority" => folds.priority.push(k.span),
            _ => return None,
        }
    }
    Some((at, queue))
}

fn is_sym(e: &Expr, name: &str) -> bool {
    matches!(&*e.node, ExprNode::Lit { value: crate::expr::Literal::Sym { value } } if value.as_str() == name)
}

/// `perform_later_with(at, queue, *params)`: `later`'s body with its
/// parameters moved two places along, so the two lead. The two are
/// renamed past any of the job's own parameter names.
fn perform_later_with(later: &crate::dialect::MethodDef) -> crate::dialect::MethodDef {
    fn shift(e: &mut Expr) {
        if let ExprNode::Var { id, .. } = &mut *e.node {
            id.0 += 2;
        }
        e.node.for_each_child_mut(&mut |c| shift(c));
    }
    let mut w = later.clone();
    w.name = Symbol::from("perform_later_with");
    shift(&mut w.body);
    let own: Vec<&str> = later.params.iter().map(|p| p.name.as_str()).collect();
    let at = Symbol::from(super::job_payload::fresh_name("at", &own).as_str());
    let queue = Symbol::from(super::job_payload::fresh_name("queue", &own).as_str());
    let mut params = vec![
        crate::dialect::Param::positional(at.clone()),
        crate::dialect::Param::positional(queue.clone()),
    ];
    params.extend(later.params.iter().cloned());
    w.params = params;
    if let Some(Ty::Fn(fn_ty)) = &later.signature {
        let FnTy { params: tys, block, ret, effects } = &**fn_ty;
        let mut all = vec![
            crate::ty::Param { name: at.clone(), ty: Ty::Float.into(), kind: crate::ty::ParamKind::Required },
            crate::ty::Param { name: queue.clone(), ty: Ty::Str.into(), kind: crate::ty::ParamKind::Required },
        ];
        all.extend(tys.iter().cloned());
        w.signature = Some(Ty::Fn(Box::new(FnTy { params: all.into(), block: block.clone(), ret: ret.clone(), effects: effects.clone() })));
    }
    queue_from_param(&mut w.body, &queue);
    at_from_param(&mut w.body, &at);
    w
}

/// The wrapper's enqueue and test-adapter hold, given the job's time:
/// `ActiveJob.enqueue_on(q, work)` becomes `enqueue_at_on(at, q, work)`
/// and `ActiveJob.hold(name, work)` becomes `hold_at(name, at, work)`.
fn at_from_param(e: &mut Expr, at: &Symbol) {
    if let ExprNode::Send { recv: Some(r), method, args, .. } = &mut *e.node
        && matches!(&*r.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "ActiveJob")
        && matches!(method.as_str(), "enqueue_on" | "hold")
        && args.len() == 2
    {
        let span = e.span;
        let mut var = Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: at.clone() });
        var.ty = Some(Ty::Float);
        let (name, position) = if method.as_str() == "enqueue_on" { ("enqueue_at_on", 0) } else { ("hold_at", 1) };
        *method = Symbol::from(name);
        args.insert(position, var);
        return;
    }
    e.node.for_each_child_mut(&mut |c| at_from_param(c, at));
}

/// `self.class` in a job's own instance method, when nothing subclasses
/// the job, is the job: `self.class.set(wait_until: t).perform_later(x)`
/// (a job rescheduling itself) names its class, so it folds and its
/// payload plan sees the call, as `CloseAuctionJob.set(...)` would. A job
/// with a subclass keeps `self.class`, which could be either.
fn resolve_own_class(app: &mut App, jobs: &BTreeSet<String>) {
    fn rewrite(e: &mut Expr, class: &str) {
        if let ExprNode::Send { recv: Some(r), method, .. } = &mut *e.node
            && matches!(method.as_str(), "set" | "perform_later" | "perform_now")
            && let ExprNode::Send { recv: Some(me), method: class_method, args, block: None, .. } = &*r.node
            && class_method.as_str() == "class"
            && args.is_empty()
            && matches!(&*me.node, ExprNode::SelfRef)
        {
            let span = r.span;
            let ty = r.ty.clone();
            *r = Expr::new(span, ExprNode::Const { path: class.split("::").map(Symbol::from).collect() });
            r.ty = ty;
        }
        e.node.for_each_child_mut(&mut |c| rewrite(c, class));
    }
    let subclassed: BTreeSet<String> = app
        .library_classes
        .iter()
        .filter_map(|lc| lc.parent.as_ref().map(|p| p.0.as_str().trim_start_matches("::").to_string()))
        .collect();
    // A test file's own subclass counts too: it may override what the
    // job's `self.class` would reach. Its parent is the name as written
    // (`class ChildJob < NotifyJob` inside `module Admin` means
    // `Admin::NotifyJob`), so it is matched by its last segment: a job
    // any test class may subclass keeps `self.class`.
    let test_parent_tails: BTreeSet<String> = app
        .test_modules
        .iter()
        .flat_map(|tm| tm.inner_classes.iter())
        .filter_map(|lc| lc.parent.as_ref().map(|p| p.0.as_str().rsplit("::").next().unwrap_or_default().to_string()))
        .collect();
    for lc in app.library_classes.iter_mut() {
        let name = lc.name.0.as_str().to_string();
        let tail = name.rsplit("::").next().unwrap_or_default();
        if !jobs.contains(&name) || subclassed.contains(&name) || test_parent_tails.contains(tail) {
            continue;
        }
        for m in lc.methods.iter_mut().filter(|m| m.receiver == crate::dialect::MethodReceiver::Instance) {
            rewrite(&mut m.body, &name);
        }
    }
}

fn queue_from_param(e: &mut Expr, queue: &Symbol) {
    if let ExprNode::Send { recv: Some(r), method, args, .. } = &mut *e.node
        && method.as_str() == "enqueue_on"
        && matches!(&*r.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "ActiveJob")
        && let Some(own) = args.first_mut()
        && matches!(&*own.node, ExprNode::Lit { value: crate::expr::Literal::Str { .. } })
    {
        let span = own.span;
        let mut named = Expr::new(span, ExprNode::Var { id: crate::ident::VarId(1), name: queue.clone() });
        named.ty = Some(Ty::Str);
        let mut pick = Expr::new(
            span,
            ExprNode::Send {
                recv: Some(Expr::new(span, ExprNode::Const { path: vec![Symbol::from("ActiveJob")] })),
                method: Symbol::from("queue_or"),
                args: vec![named, own.clone()],
                block: None,
                parenthesized: true,
            },
        );
        pick.ty = Some(Ty::Str);
        *own = pick;
        return;
    }
    e.node.for_each_child_mut(&mut |c| queue_from_param(c, queue));
}

/// Fold `Job.set(…).perform_later(args)` / `.perform_now(args)` to the
/// class-side call; record every `Job.set` left standing. With `sidekiq`
/// (the `:sidekiq` folds), a `perform_later`'s options are kept instead,
/// as `Job.perform_later_with(<at>, <queue>, args)`.
fn fold_set_chains(
    e: &mut Expr,
    jobs: &BTreeSet<String>,
    unfolded: &mut BTreeSet<String>,
    folded: &mut Vec<crate::span::Span>,
    mut sidekiq: Option<&mut SetFolds>,
) {
    let job_of = |r: &Expr| -> Option<String> {
        let ExprNode::Const { path } = &*r.node else { return None };
        let name = path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::");
        jobs.contains(&name).then_some(name)
    };
    if let ExprNode::Send { recv: Some(inner), method, args, .. } = &mut *e.node {
        if matches!(method.as_str(), "perform_later" | "perform_now") {
            let job_recv = match &*inner.node {
                ExprNode::Send { recv: Some(j), method: set, args: set_args, block: None, .. }
                    if set.as_str() == "set" && job_of(j).is_some() =>
                {
                    Some((j.clone(), set_args.clone()))
                }
                _ => None,
            };
            if let Some((j, set_args)) = job_recv {
                match sidekiq.as_deref_mut() {
                    Some(folds) if method.as_str() == "perform_later" && !folds.inline.contains(&job_of(&j).unwrap()) => {
                        match set_options(&set_args, inner.span, folds) {
                            Some((at, queue)) => {
                                folds.jobs.insert(job_of(&j).unwrap());
                                *method = Symbol::from("perform_later_with");
                                let mut all = vec![at, queue];
                                all.append(args);
                                *args = all;
                            }
                            None => folds.rejected.push(inner.span),
                        }
                    }
                    _ => folded.push(inner.span),
                }
                *inner = j;
            }
        }
    }
    if let ExprNode::Send { recv: Some(r), method, .. } = &*e.node {
        if method.as_str() == "set" {
            if let Some(name) = job_of(r) {
                unfolded.insert(name);
            }
        }
    }
    e.node.for_each_child_mut(&mut |c| fold_set_chains(c, jobs, unfolded, folded, sidekiq.as_deref_mut()));
}

/// A retry block `take_retry_blocks` couldn't take: dropped, the worker's
/// failed jobs would take Sidekiq's default schedule, which is not the app's.
fn retry_block_error(worker: &str, span: crate::span::Span) -> Diagnostic {
    let mut d = crate::lower::residue_diagnostic(
        "job_class_side",
        "worker-retry-block",
        span,
        "retry block not lowered",
        format!(
            "job_class_side: `{worker}` — this sidekiq_retry_in / sidekiq_retries_exhausted takes no block Roundhouse can call (a rest, keyword or block parameter, or no block); its failed jobs would take Sidekiq's default handling"
        ),
    );
    d.severity = crate::diagnostic::Severity::Error;
    d
}

/// The modules whose `include` makes a class a Sidekiq worker.
const SIDEKIQ_MODULES: &[&str] = &["Sidekiq::Worker", "Sidekiq::Job"];

/// Class-body calls a worker makes to configure the queue, which
/// inline semantics has none of.
const SIDEKIQ_CLASS_MACROS: &[&str] = &["sidekiq_options", "sidekiq_retry_in", "sidekiq_retries_exhausted"];

/// Library classes that include a Sidekiq worker module, or descend from
/// one that does (mastodon's `UpdateDistributionWorker < RawDistributionWorker`).
fn sidekiq_workers(app: &App) -> BTreeSet<String> {
    let by_name: crate::det::HashMap<&str, &crate::dialect::LibraryClass> =
        app.library_classes.iter().map(|lc| (lc.name.0.as_str(), lc)).collect();
    let mut out = BTreeSet::new();
    for lc in &app.library_classes {
        let mut cur = Some(lc);
        for _ in 0..32 {
            let Some(c) = cur else { break };
            if c.includes.iter().any(|inc| SIDEKIQ_MODULES.contains(&inc.0.as_str())) {
                out.insert(lc.name.0.as_str().to_string());
                break;
            }
            cur = c.parent.as_ref().and_then(|p| by_name.get(p.0.as_str()).copied());
        }
    }
    out
}

fn workers_with_positional_perform(app: &App, workers: &BTreeSet<String>) -> BTreeSet<String> {
    let by_name: crate::det::HashMap<&str, &crate::dialect::LibraryClass> =
        app.library_classes.iter().map(|lc| (lc.name.0.as_str(), lc)).collect();
    let mut out = BTreeSet::new();
    for name in workers {
        let mut cur = by_name.get(name.as_str()).copied();
        for _ in 0..32 {
            let Some(c) = cur else { break };
            let perform = c.methods.iter().find(|m| {
                m.receiver == crate::dialect::MethodReceiver::Instance && m.name.as_str() == "perform"
            });
            if let Some(m) = perform {
                // A rest parameter is excluded because the wrapper forwards it as one Array argument, not splatted.
                if m.block_param.is_none() && !m.params.iter().any(|p| p.forwarding || p.keyword || p.rest) {
                    out.insert(name.clone());
                }
                break;
            }
            cur = c.parent.as_ref().and_then(|p| by_name.get(p.0.as_str()).copied());
        }
    }
    out
}

/// Whether `name`'s own class chain (itself, then ancestors) defines an
/// instance `perform` at all, regardless of its parameter shape —
/// including one provided by an included module rather than the class
/// body itself. Library classes never get concern methods spliced into
/// `methods` the way models and controllers do (`ingest::app`'s
/// `splice_concerns_into_models`/`_controllers` has no library-class
/// twin), so a worker's own `perform` from a mixin is invisible unless
/// this walks `includes` too.
///
/// Tells an abstract base worker (no `perform` anywhere — never an
/// entry point) apart from one whose `perform` exists somewhere (on
/// itself, an ancestor, or a mixin) but isn't positional — that case
/// still goes through `workers_with_positional_perform` and the
/// existing "without a positional perform" refusal, exactly as before;
/// this function does not widen wrapping to mixin-provided `perform`s,
/// only widens what counts as "a perform exists".
///
/// An explicit superclass that isn't in `app.library_classes` is
/// treated the same as an unresolved include: it may provide
/// `perform`, so the worker is not stripped as abstract.
fn workers_with_any_perform(app: &App, workers: &BTreeSet<String>) -> BTreeSet<String> {
    let by_name: crate::det::HashMap<&str, &crate::dialect::LibraryClass> =
        app.library_classes.iter().map(|lc| (lc.name.0.as_str(), lc)).collect();

    fn defines_instance_perform(c: &crate::dialect::LibraryClass) -> bool {
        c.methods.iter().any(|m| {
            m.receiver == crate::dialect::MethodReceiver::Instance && m.name.as_str() == "perform"
        })
    }

    // Whether an include target provides `perform`: the Sidekiq marker
    // modules that make the class a worker in the first place never
    // do, so they're excluded up front — otherwise every worker would
    // read as "maybe performs" through its own `include Sidekiq::
    // Worker`. Any OTHER include that resolves to an ingested library
    // class answers via its own methods or (transitively) its own
    // includes. An include this app never ingested — a gem module, or
    // any other name ingest didn't resolve to a library class — is
    // unknown, so this is conservative: it may as well provide
    // `perform`, so the class takes the existing refusal path rather
    // than being silently stripped.
    fn include_provides_perform(
        id: &crate::ident::ClassId,
        by_name: &crate::det::HashMap<&str, &crate::dialect::LibraryClass>,
        seen: &mut crate::det::HashSet<crate::ident::ClassId>,
    ) -> bool {
        if SIDEKIQ_MODULES.contains(&id.0.as_str()) {
            return false;
        }
        if !seen.insert(id.clone()) {
            return false;
        }
        let Some(c) = by_name.get(id.0.as_str()).copied() else {
            return true;
        };
        defines_instance_perform(c)
            || c.includes.iter().any(|inc| include_provides_perform(inc, by_name, seen))
    }

    let mut out = BTreeSet::new();
    for name in workers {
        let mut cur = by_name.get(name.as_str()).copied();
        let mut seen = crate::det::HashSet::default();
        for _ in 0..32 {
            let Some(c) = cur else { break };
            let found = defines_instance_perform(c)
                || c.includes.iter().any(|inc| include_provides_perform(inc, &by_name, &mut seen));
            if found {
                out.insert(name.clone());
                break;
            }
            // No parent declared → end of chain (true abstract base if
            // nothing above provided perform). An explicit parent that
            // isn't ingested is unknown — same conservatism as an
            // unresolved include: count as a possible perform provider.
            let Some(parent) = c.parent.as_ref() else {
                break;
            };
            if !by_name.contains_key(parent.0.as_str()) {
                out.insert(name.clone());
                break;
            }
            cur = by_name.get(parent.0.as_str()).copied();
        }
    }
    out
}

fn without_delayed_enqueue_overrides(app: &App, wrapped: &BTreeSet<String>) -> BTreeSet<String> {
    let by_name: crate::det::HashMap<&str, &crate::dialect::LibraryClass> =
        app.library_classes.iter().map(|lc| (lc.name.0.as_str(), lc)).collect();
    wrapped
        .iter()
        .filter(|name| {
            let mut cur = by_name.get(name.as_str()).copied();
            for _ in 0..32 {
                let Some(c) = cur else { break };
                if c.methods.iter().any(|m| {
                    m.receiver == crate::dialect::MethodReceiver::Class
                        && matches!(m.name.as_str(), "perform_in" | "perform_at")
                }) {
                    return false;
                }
                cur = c.parent.as_ref().and_then(|p| by_name.get(p.0.as_str()).copied());
            }
            true
        })
        .cloned()
        .collect()
}

/// Fold `Worker.perform_in(delay, args)` / `perform_at(time, args)` to
/// `Worker.perform_async(args)`; the delay is what inline semantics drops.
fn fold_delayed_enqueues(e: &mut Expr, workers: &BTreeSet<String>, delayed: &mut Vec<crate::span::Span>) {
    if let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &mut *e.node {
        let is_worker = matches!(&*r.node, ExprNode::Const { path }
            if workers.contains(&path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::")));
        if is_worker && matches!(method.as_str(), "perform_in" | "perform_at") && !args.is_empty() {
            args.remove(0);
            *method = Symbol::from("perform_async");
            delayed.push(e.span);
        }
    }
    e.node.for_each_child_mut(&mut |c| fold_delayed_enqueues(c, workers, delayed));
}

fn residue(m: &crate::dialect::MethodDef, reason: &str) -> Diagnostic {
    crate::lower::residue_diagnostic(
        "job_class_side",
        "job-class-entry",
        m.body.span,
        reason,
        format!("job_class_side: `{}` — {}", m.name.as_str(), reason),
    )
}
