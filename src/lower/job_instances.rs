use std::collections::{BTreeMap, BTreeSet};

use super::job_payload::{Codec, JobPlan, Site, ancestry, job_adapter, ruby_str};
use crate::app::App;
use crate::diagnostic::Diagnostic;
use crate::dialect::{LibraryClass, MethodDef, MethodReceiver};
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::Symbol;
use crate::span::Span;
use crate::ty::Ty;

pub const CALLBACK_RUNNER: &str = "_run_enqueue_callbacks";
pub const CALLBACK_BLOCK: &str = "_enqueue_callback_";

pub(super) fn drop_callback_methods(app: &mut App) {
    for lc in app.library_classes.iter_mut() {
        lc.retain_methods(|m| m.name.as_str() != CALLBACK_RUNNER && !m.name.as_str().starts_with(CALLBACK_BLOCK));
    }
}

fn has_callbacks(app: &App, lc: &LibraryClass) -> bool {
    ancestry(app, lc).iter().any(|c| runs_callbacks(c))
}

fn runs_callbacks(lc: &LibraryClass) -> bool {
    lc.methods().any(|m| m.name.as_str() == CALLBACK_RUNNER)
}

fn names_job(ty: &Ty, jobs: &BTreeSet<String>) -> bool {
    match ty {
        Ty::Class { id, .. } => id.0.as_str() == "ActiveJob::Base" || jobs.contains(id.0.as_str()),
        Ty::Union { variants } => variants.iter().any(|v| names_job(v, jobs)),
        _ => false,
    }
}

fn const_name(e: &Expr) -> Option<String> {
    let ExprNode::Const { path } = &*e.node else { return None };
    Some(path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::").trim_start_matches("::").to_string())
}

fn each_body<'a>(app: &'a App, f: &mut impl FnMut(Option<&crate::ident::ClassId>, &Expr)) {
    crate::lower::for_each_owned_hook_body_ref(app, f);
    for tm in &app.test_modules {
        for body in tm.tests.iter().map(|t| &t.body).chain(tm.setup.iter()).chain(tm.helpers.iter().map(|h| &h.body)) {
            f(None, body);
        }
    }
}

fn enqueue_sends(app: &App, jobs: &BTreeSet<String>) -> Vec<Span> {
    fn walk(e: &Expr, in_job: bool, app_defines: bool, jobs: &BTreeSet<String>, out: &mut Vec<Span>) {
        if let ExprNode::Send { recv, method, .. } = &*e.node
            && method.as_str() == "enqueue"
        {
            let hit = match recv {
                Some(r) if !matches!(&*r.node, ExprNode::SelfRef) => match &r.ty {
                    Some(ty) if !matches!(ty, Ty::Untyped | Ty::Var { .. }) => names_job(ty, jobs),
                    // `name.constantize.new(1).enqueue`: only a job answers it when no class of the app defines one.
                    _ => !app_defines && !matches!(&*r.node, ExprNode::Const { .. }),
                },
                _ => in_job,
            };
            if hit {
                out.push(e.span);
            }
        }
        e.node.for_each_child(&mut |c| walk(c, in_job, app_defines, jobs, out));
    }
    let defines = |m: &MethodDef| m.name.as_str() == "enqueue";
    let app_defines = app.library_classes.iter().any(|lc| lc.methods().any(defines))
        || app.models.iter().any(|m| m.methods().any(defines));
    let mut out = Vec::new();
    each_body(app, &mut |owner, body| {
        let in_job = owner.is_some_and(|o| jobs.contains(o.0.as_str()));
        walk(body, in_job, app_defines, jobs, &mut out);
    });
    out
}

pub(super) fn enqueued(app: &App, jobs: &BTreeSet<String>) -> bool {
    !jobs.is_empty()
        && (app.library_classes.iter().any(|lc| jobs.contains(lc.name.0.as_str()) && runs_callbacks(lc))
            || !enqueue_sends(app, jobs).is_empty())
}

pub(super) fn sidekiq_refusals(app: &App, jobs: &BTreeSet<String>) -> Vec<Diagnostic> {
    let mut spans = enqueue_sends(app, jobs);
    spans.sort_by_key(|s| (s.file.0, s.start, s.end));
    spans.dedup();
    spans
        .into_iter()
        .map(|span| {
            Diagnostic::unsupported(
                span,
                None,
                "ActiveJob::Base#enqueue",
                "under queue_adapter :sidekiq only the class's `perform_later` pushes a job to Redis; a job object's `enqueue` does not",
            )
        })
        .collect()
}

fn own_initialize(app: &App, job: &str) -> bool {
    app.library_classes.iter().filter(|lc| lc.name.0.as_str() == job).any(|lc| {
        ancestry(app, lc)
            .iter()
            .any(|c| c.methods().any(|m| m.name.as_str() == "initialize" && m.receiver == MethodReceiver::Instance))
    })
}

// Not only the objects seen to be enqueued: one that reaches `enqueue` through a method or an Array has the same payload.
pub(super) fn collect_sites(app: &App, jobs: &BTreeSet<String>, out: &mut BTreeMap<String, Vec<Site>>) {
    fn walk(e: &Expr, jobs: &BTreeSet<String>, out: &mut BTreeMap<String, Vec<Site>>) {
        if let ExprNode::Send { recv: Some(r), method, args, .. } = &*e.node {
            match method.as_str() {
                "new" if !args.is_empty() => {
                    if let Some(job) = const_name(r).filter(|n| jobs.contains(n)) {
                        out.entry(job).or_default().push(Site::of(args));
                    }
                }
                // Never queued, so its arguments are never written.
                "perform_now" | "perform" if matches!(&*r.node, ExprNode::Send { method, .. } if method.as_str() == "new") => {
                    if let ExprNode::Send { args: built, .. } = &*r.node {
                        built.iter().chain(args).for_each(|c| walk(c, jobs, out));
                    }
                    return;
                }
                "create_dynamic_task" => {
                    if let Some((job, args)) = dynamic_task(args).filter(|(job, _)| jobs.contains(job)) {
                        out.entry(job).or_default().push(Site::of(&args));
                    }
                }
                _ => {}
            }
        }
        e.node.for_each_child(&mut |c| walk(c, jobs, out));
    }
    let own: BTreeSet<String> = jobs.iter().filter(|j| !own_initialize(app, j)).cloned().collect();
    crate::lower::for_each_hook_body_ref(app, &mut |body| walk(body, &own, out));
}

fn dynamic_task(args: &[Expr]) -> Option<(String, Vec<Expr>)> {
    let ExprNode::Hash { entries, .. } = &*args.last()?.node else { return None };
    let value = |name: &str| {
        entries.iter().find_map(|(k, v)| match &*k.node {
            ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == name => Some(v),
            _ => None,
        })
    };
    let ExprNode::Lit { value: Literal::Str { value: class } } = &*value("class")?.node else { return None };
    let mut given = match value("args").map(|a| &*a.node) {
        None => Vec::new(),
        Some(ExprNode::Array { elements, .. }) => elements.clone(),
        // solid_queue wraps a single value.
        Some(ExprNode::Lit { .. }) => vec![value("args")?.clone()],
        Some(_) => return None,
    };
    // A trailing Hash is the job's keywords there.
    if let Some(last) = given.last_mut()
        && let ExprNode::Hash { kwargs, .. } = &mut *last.node
    {
        *kwargs = true;
    }
    Some((class.trim_start_matches("::").to_string(), given))
}

// Not every `ReportJob.new(...)`: one only performed needs no payload, and any other is refused as it is enqueued (`JobRegistry.accepts?`).
pub(super) fn unplanned_enqueues(app: &App) -> Vec<(Span, String)> {
    fn built(e: &Expr) -> Option<(String, Span)> {
        let ExprNode::Send { recv: Some(r), method, .. } = &*e.node else { return None };
        match method.as_str() {
            "new" => Some((const_name(r)?, e.span)),
            "set" | "tap" => built(r),
            _ => None,
        }
    }
    fn local(e: &Expr) -> Option<&str> {
        match &*e.node {
            ExprNode::Var { name, .. } | ExprNode::Ivar { name } => Some(name.as_str()),
            _ => None,
        }
    }
    fn enqueued_names(e: &Expr, out: &mut BTreeSet<String>) {
        if let ExprNode::Send { recv: Some(r), method, .. } = &*e.node
            && method.as_str() == "enqueue"
            && let Some(name) = local(r)
        {
            out.insert(name.to_string());
        }
        e.node.for_each_child(&mut |c| enqueued_names(c, out));
    }
    fn walk(e: &Expr, names: &BTreeSet<String>, out: &mut Vec<(String, Span)>) {
        match &*e.node {
            ExprNode::Send { recv: Some(r), method, .. } if method.as_str() == "enqueue" => out.extend(built(r)),
            ExprNode::Assign { target: LValue::Var { name, .. } | LValue::Ivar { name }, value } if names.contains(name.as_str()) => {
                out.extend(built(value));
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| walk(c, names, out));
    }
    let mut found = Vec::new();
    crate::lower::for_each_hook_body_ref(app, &mut |body| {
        let mut names = BTreeSet::new();
        enqueued_names(body, &mut names);
        walk(body, &names, &mut found);
    });
    found.sort_by_key(|(_, s)| (s.file.0, s.start, s.end));
    found.dedup();
    found
        .into_iter()
        .filter_map(|(job, span)| {
            let plan = app.job_plans.iter().find(|p| p.job == job);
            let why = match plan {
                None if app.library_classes.iter().any(|lc| lc.name.0.as_str() == job && ancestry(app, lc).last().and_then(|c| c.parent.as_ref()).is_some_and(|p| p.0.as_str().trim_start_matches("::") == "ActiveJob::Base")) => {
                    "its `perform` takes parameters no payload carries".to_string()
                }
                None => return None,
                Some(plan) => match &plan.fallback {
                    None => return None,
                    Some(f) => match &f.param {
                        Some(p) => format!("parameter `{}`: {}", p.as_str(), f.reason),
                        None => f.reason.clone(),
                    },
                },
            };
            Some((span, format!("`{job}` can't be written as an ActiveJob payload ({why}), so the queue can't run this job object")))
        })
        .collect()
}

pub(super) fn routed(lc: &LibraryClass) -> bool {
    fn builds(e: &Expr) -> bool {
        let mut hit = matches!(&*e.node, ExprNode::Send { recv: Some(_), method, .. } if method.as_str() == "enqueue_with");
        e.node.for_each_child(&mut |c| hit = hit || builds(c));
        hit
    }
    lc.methods().any(|m| m.receiver == MethodReceiver::Class && m.name.as_str() == "perform_later" && builds(&m.body))
}

// Not the class-side enqueue `job_class_side` wrote: the callbacks run on a job object.
pub(super) fn route_through_callbacks(lcs: &mut [LibraryClass], app: &App) {
    for lc in lcs.iter_mut() {
        if !runs_enqueue_callbacks(app, lc) {
            continue;
        }
        for m in lc.methods_mut().filter(|m| m.receiver == MethodReceiver::Class) {
            let lead = match m.name.as_str() {
                "perform_later" => 0,
                "perform_later_with" => 2,
                _ => continue,
            };
            m.body = enqueue_object(m, lead);
        }
    }
}

// Not every job with callbacks: one no payload carries keeps its Proc, which runs none.
pub(crate) fn runs_enqueue_callbacks(app: &App, lc: &LibraryClass) -> bool {
    has_callbacks(app, lc)
        && app.job_plans.iter().any(|p| p.job == lc.name.0.as_str() && p.is_payload())
}

fn enqueue_object(wrapper: &MethodDef, lead: usize) -> Expr {
    let span = wrapper.body.span;
    let typed = |node: ExprNode, ty: Ty| {
        let mut e = Expr::new(span, node);
        e.ty = Some(ty);
        e
    };
    let mut led = Vec::new();
    let mut args = Vec::new();
    let mut keywords = Vec::new();
    for (i, p) in wrapper.params.iter().enumerate() {
        let mut v = Expr::new(span, ExprNode::Var { id: crate::ident::VarId(i as u32), name: p.name.clone() });
        if let Some(Ty::Fn(f)) = &wrapper.signature {
            v.ty = f.params.get(i).map(|t| (*t.ty).clone());
        }
        if i < lead {
            led.push(v);
        } else if p.keyword {
            keywords.push((typed(ExprNode::Lit { value: Literal::Sym { value: p.name.clone() } }, Ty::Sym), v));
        } else if p.rest {
            args.push(Expr::new(span, ExprNode::Splat { value: v }));
        } else {
            args.push(v);
        }
    }
    if !keywords.is_empty() {
        args.push(Expr::new(span, ExprNode::Hash { entries: keywords, kwargs: true }));
    }
    if led.is_empty() {
        led.push(typed(ExprNode::Lit { value: Literal::Float { value: 0.0 } }, Ty::Float));
        led.push(typed(ExprNode::Lit { value: Literal::Str { value: String::new() } }, Ty::Str));
    }
    let send = |recv, method: &str, args: Vec<Expr>| {
        let parenthesized = !args.is_empty();
        Expr::new(span, ExprNode::Send { recv, method: Symbol::from(method), args, block: None, parenthesized })
    };
    let job = send(None, "new", args);
    let enqueue = send(Some(job), "enqueue_with", led);
    typed(ExprNode::Seq { exprs: vec![enqueue, typed(ExprNode::Lit { value: Literal::Nil }, Ty::Nil)] }, Ty::Nil)
}

pub fn registry_source(app: &App) -> String {
    let jobs: Vec<(&JobPlan, Option<&LibraryClass>)> = app
        .job_plans
        .iter()
        .map(|p| (p, app.library_classes.iter().find(|lc| lc.name.0.as_str() == p.job)))
        .collect();
    let table = |name: &str, arms: Vec<(String, String)>, otherwise: &str| {
        let params = if name == "accepts?" { "job_class, args" } else { "job_class" };
        let mut s = format!("  def self.{name}({params})\n");
        if arms.is_empty() {
            s.push_str(&format!("    {otherwise}\n"));
        } else {
            s.push_str("    case job_class\n");
            for (job, value) in arms {
                s.push_str(&format!("    when {} then {value}\n", ruby_str(&job)));
            }
            s.push_str(&format!("    else {otherwise}\n    end\n"));
        }
        s.push_str("  end\n");
        s
    };
    let queues = jobs.iter().filter(|(p, _)| p.queue != "default").map(|(p, _)| (p.job.clone(), ruby_str(&p.queue))).collect();
    let mut adapters = Vec::new();
    let mut keywords = Vec::new();
    for (p, lc) in &jobs {
        if let Some(own) = job_adapter(app, &p.job) {
            adapters.push((p.job.clone(), ruby_str(&own)));
        }
        if lc.is_some_and(|lc| lc.methods().any(|m| {
            m.receiver == MethodReceiver::Instance && m.name.as_str() == "perform" && m.params.iter().any(|q| q.keyword)
        })) {
            keywords.push((p.job.clone(), "true".to_string()));
        }
    }
    let after_commit = jobs.iter().filter(|(p, _)| p.enqueue_after_commit).map(|(p, _)| (p.job.clone(), "true".to_string())).collect();
    let accepted = jobs.iter().filter(|(p, _)| p.is_payload()).map(|(p, _)| (p.job.clone(), accepts(p))).collect();
    [
        table("queue_name_of", queues, "\"default\""),
        table("adapter_of", adapters, "\"\""),
        table("keywords?", keywords, "false"),
        table("enqueues_after_commit?", after_commit, "false"),
        table("accepts?", accepted, "false"),
    ]
    .join("\n")
}

fn accepts(plan: &JobPlan) -> String {
    let fixed = plan.params.iter().filter(|p| !p.keyword && !p.rest).count();
    let keywords: Vec<_> = plan.params.iter().filter(|p| p.keyword).collect();
    let mut tests = Vec::new();
    if plan.params.iter().any(|p| p.rest) {
        tests.push(format!("args.length >= {fixed}"));
    } else if keywords.is_empty() {
        tests.push(format!("args.length == {fixed}"));
    } else {
        let hash = format!("(args.length == {} && args[{fixed}].is_a?(Hash))", fixed + 1);
        // Rails writes no Hash for a call that leaves every keyword at its default.
        tests.push(if keywords.iter().all(|k| k.default.is_some()) { format!("(args.length == {fixed} || {hash})") } else { hash });
    }
    if !keywords.is_empty() {
        let names: Vec<String> = keywords.iter().map(|k| format!(":{}", k.name.as_str())).collect();
        tests.push(format!("(args.length == {fixed} || args[{fixed}].keys.all? {{ |k| [{}].include?(k) }})", names.join(", ")));
    }
    for (i, p) in plan.params.iter().enumerate() {
        if p.rest {
            tests.push(format!("args[{fixed}..].all? {{ |a| {} }}", fits(&p.codec, "a")));
        } else if p.keyword {
            let value = format!("args[{fixed}][:{}]", p.name.as_str());
            let given = format!("args[{fixed}].key?(:{})", p.name.as_str());
            tests.push(match &p.default {
                Some(d) if d == "nil" => format!("(args.length == {fixed} || {value}.nil? || {})", fits(&p.codec, &value)),
                Some(_) => format!("(args.length == {fixed} || !{given} || {})", fits(&p.codec, &value)),
                None => format!("({given} && {})", fits(&p.codec, &value)),
            });
        } else {
            tests.push(fits(&p.codec, &format!("args[{i}]")));
        }
    }
    tests.join(" && ")
}

fn fits(codec: &Codec, v: &str) -> String {
    match codec {
        Codec::Bool => format!("({v} == true || {v} == false)"),
        Codec::Int => format!("{v}.is_a?(Integer)"),
        Codec::Float => format!("{v}.is_a?(Float)"),
        Codec::Str => format!("{v}.is_a?(String)"),
        Codec::Sym => format!("{v}.is_a?(Symbol)"),
        Codec::Time => format!("{v}.is_a?(Time)"),
        Codec::Record { model, .. } => format!("{v}.is_a?({model})"),
        Codec::NullableRecord { model, .. } => format!("({v}.nil? || {v}.is_a?({model}))"),
        Codec::Array(inner) => format!("({v}.is_a?(Array) && {v}.all? {{ |e| {} }})", fits(inner, "e")),
    }
}
