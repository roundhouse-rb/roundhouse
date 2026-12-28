// Not a fixed hook list like `CallbackHook`: an app or gem names its own events, so each chain is built as Rails builds it.

use crate::det::{HashMap, HashSet};

use crate::dialect::{Model, ModelBodyItem};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};

const RUNTIME_EVENTS: [&str; 5] = ["save", "create", "update", "destroy", "validation"];

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Before,
    After,
    Around,
}

#[derive(Clone)]
enum Target {
    Method(Symbol),
    Block(String),
}

#[derive(Clone)]
struct Link {
    kind: Kind,
    target: Target,
    condition: Option<String>,
}

#[derive(Clone, Default)]
struct Event {
    model: bool,
    allowed: Vec<&'static str>,
    chain: Vec<Link>,
    // Not built at all when one declaration cannot be read: a chain missing a link answers wrongly.
    refused: bool,
}

fn sym(e: &Expr) -> Option<Symbol> {
    match &*e.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
        _ => None,
    }
}

fn kind_of(s: &str) -> Option<Kind> {
    match s {
        "before" => Some(Kind::Before),
        "after" => Some(Kind::After),
        "around" => Some(Kind::Around),
        _ => None,
    }
}

fn inline(lambda: &Expr) -> Option<String> {
    let ExprNode::Lambda { params, rest_param: None, body, .. } = &*lambda.node else { return None };
    let body = crate::emit::ruby::expr::emit_expr(body);
    match params.as_slice() {
        [] => Some(body),
        [p] => Some(format!("{} = self\n{body}", p.as_str())),
        _ => None,
    }
}

fn condition_of(value: &Expr) -> Option<String> {
    match &*value.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        ExprNode::Lambda { .. } => inline(value).map(|body| format!("(begin\n{body}\nend)")),
        ExprNode::Array { elements, .. } => {
            let parts: Option<Vec<String>> = elements.iter().map(condition_of).collect();
            parts.map(|p| p.join(" && "))
        }
        _ => None,
    }
}

fn options(args: &mut Vec<Expr>) -> Option<(Option<String>, bool)> {
    let Some(ExprNode::Hash { entries, kwargs: true }) = args.last().map(|a| &*a.node) else { return Some((None, false)) };
    let entries = entries.clone();
    args.pop();
    let mut conds: Vec<String> = Vec::new();
    let mut prepend = false;
    for (k, v) in &entries {
        match sym(k)?.as_str() {
            "if" => conds.push(condition_of(v)?),
            "unless" => conds.push(format!("!({})", condition_of(v)?)),
            "prepend" => prepend = matches!(&*v.node, ExprNode::Lit { value: Literal::Bool { value: true } }),
            _ => return None,
        }
    }
    Some(((!conds.is_empty()).then(|| conds.join(" && ")), prepend))
}

fn targets(args: &[Expr], block: Option<&Expr>) -> Option<Vec<Target>> {
    let mut out: Vec<Target> = Vec::new();
    for a in args {
        match &*a.node {
            ExprNode::Lit { value: Literal::Sym { value } } => out.push(Target::Method(value.clone())),
            ExprNode::Lambda { .. } => out.push(Target::Block(inline(a)?)),
            _ => return None,
        }
    }
    if let Some(b) = block {
        out.push(Target::Block(inline(b)?));
    }
    (!out.is_empty()).then_some(out)
}

fn read(expr: &Expr, events: &mut indexmap::IndexMap<Symbol, Event>) -> bool {
    let ExprNode::Send { recv: None, method, args, block, .. } = &*expr.node else { return false };
    let name = method.as_str();
    let mut args = args.clone();
    match name {
        "define_model_callbacks" | "define_callbacks" => {
            let mut allowed = vec!["before", "after", "around"];
            if let Some(ExprNode::Hash { entries, kwargs: true }) = args.last().map(|a| &*a.node) {
                let mut ok = name == "define_model_callbacks";
                for (k, v) in entries {
                    match (sym(k).as_ref().map(|s| s.as_str()), &*v.node) {
                        (Some("only"), ExprNode::Array { elements, .. }) => {
                            allowed = elements.iter().filter_map(sym).filter_map(|s| ["before", "after", "around"].into_iter().find(|k| *k == s.as_str())).collect();
                        }
                        (Some("only"), ExprNode::Lit { value: Literal::Sym { value } }) => {
                            allowed = ["before", "after", "around"].into_iter().filter(|k| *k == value.as_str()).collect();
                        }
                        _ => ok = false,
                    }
                }
                args.pop();
                if !ok {
                    for a in &args {
                        if let Some(s) = sym(a) {
                            events.entry(s).or_default().refused = true;
                        }
                    }
                    return true;
                }
            }
            for a in &args {
                let Some(s) = sym(a) else { continue };
                let ev = events.entry(s).or_default();
                ev.model = name == "define_model_callbacks";
                ev.allowed = allowed.clone();
            }
            true
        }
        "set_callback" | "skip_callback" => {
            let (Some(event), Some(kind)) = (args.first().and_then(sym), args.get(1).and_then(sym).and_then(|k| kind_of(k.as_str()))) else {
                return false;
            };
            if !events.contains_key(&event) {
                return false;
            }
            let rest: Vec<Expr> = args[2..].to_vec();
            let mut rest = rest;
            let parsed = options(&mut rest).and_then(|(cond, prepend)| targets(&rest, block.as_ref()).map(|t| (cond, prepend, t)));
            let ev = events.get_mut(&event).expect("checked");
            match parsed {
                Some((cond, prepend, ts)) if name == "set_callback" => {
                    let links: Vec<Link> = ts.into_iter().map(|target| Link { kind, target, condition: cond.clone() }).collect();
                    // Not inserted as a block: Rails prepends each filter in turn, so one call's filters land reversed.
                    if prepend {
                        for l in links {
                            ev.chain.insert(0, l);
                        }
                    } else {
                        ev.chain.extend(links);
                    }
                }
                Some((None, _, ts)) => {
                    ev.chain.retain(|l| {
                        !(l.kind == kind && ts.iter().any(|t| matches!((t, &l.target), (Target::Method(a), Target::Method(b)) if a == b)))
                    });
                }
                _ => ev.refused = true,
            }
            true
        }
        _ => {
            let Some((kind_name, event)) = name.split_once('_') else { return false };
            let Some(kind) = kind_of(kind_name) else { return false };
            let event = Symbol::from(event);
            let Some(ev) = events.get_mut(&event) else { return false };
            if !ev.model || !ev.allowed.contains(&kind_name) {
                return false;
            }
            match options(&mut args).and_then(|(cond, prepend)| targets(&args, block.as_ref()).map(|t| (cond, prepend, t))) {
                Some((cond, prepend, ts)) => {
                    let links: Vec<Link> = ts.into_iter().map(|target| Link { kind, target, condition: cond.clone() }).collect();
                    // Not appended: Rails prepends a model after, so the afters run last in the order written.
                    if kind == Kind::After || prepend {
                        for l in links {
                            ev.chain.insert(0, l);
                        }
                    } else {
                        ev.chain.extend(links);
                    }
                }
                None => ev.refused = true,
            }
            true
        }
    }
}

fn is_definition(expr: &Expr) -> bool {
    matches!(&*expr.node, ExprNode::Send { recv: None, method, .. } if matches!(method.as_str(), "define_model_callbacks" | "define_callbacks"))
}

fn call(target: &Target) -> String {
    match target {
        Target::Method(m) => m.as_str().to_string(),
        Target::Block(body) => format!("begin\n{body}\nend"),
    }
}

fn guarded(link: &Link, code: String) -> String {
    match &link.condition {
        Some(c) => format!("if {c}\n{code}\nend"),
        None => code,
    }
}

fn nest(chain: &[Link], body: &str) -> String {
    let Some((first, rest)) = chain.split_first() else { return body.to_string() };
    let inner = nest(rest, body);
    match first.kind {
        Kind::Before => format!("{}\n{inner}", guarded(first, call(&first.target))),
        Kind::After => format!("{inner}\n{}", guarded(first, call(&first.target))),
        Kind::Around => {
            let wrapped = match &first.target {
                Target::Method(m) => format!("{} do\n{inner}\nend", m.as_str()),
                Target::Block(_) => return String::new(),
            };
            match &first.condition {
                Some(c) => format!("if {c}\n{wrapped}\nelse\n{inner}\nend"),
                None => wrapped,
            }
        }
    }
}

fn source(events: &indexmap::IndexMap<Symbol, Event>) -> String {
    let mut src = String::from("class CallbacksSynth < ApplicationRecord\n");
    for (name, ev) in events {
        let body = "__rc_value = block_given? ? yield : true";
        // Not only where a target's own body throws: a helper it calls can `throw :abort` too.
        let code = if ev.chain.iter().any(|l| l.kind != Kind::After) {
            format!(
                "__rc_value = nil\n__rc_done = false\n__rc_result = catch(:abort) do\n{}\n__rc_done = true\n__rc_value\nend\n__rc_done ? __rc_result : false",
                nest(&ev.chain, body)
            )
        } else {
            format!("__rc_value = nil\n{}\n__rc_value", nest(&ev.chain, body))
        };
        src.push_str(&format!("def _run_{}_callbacks\n{code}\nend\n", name.as_str()));
    }
    src.push_str("end\n");
    src
}

fn rewrite(e: &mut Expr, others: bool, has_runner: &dyn Fn(&Symbol) -> bool) {
    if let ExprNode::Send { recv, method, args, .. } = &mut *e.node
        && method.as_str() == "run_callbacks"
        && let [only] = args.as_slice()
        && let Some(event) = sym(only)
        // Another receiver is of any class with the chain, all of which Rails gives `_run_save_callbacks`; one without it is reported.
        && if recv.as_ref().is_some_and(|r| !matches!(&*r.node, ExprNode::SelfRef)) { others && RUNTIME_EVENTS.contains(&event.as_str()) } else { has_runner(&event) }
    {
        *method = Symbol::from(format!("_run_{}_callbacks", event.as_str()));
        args.clear();
    }
    e.node.for_each_child_mut(&mut |c| rewrite(c, others, has_runner));
}

fn has_around_block(ev: &Event) -> bool {
    ev.chain.iter().any(|l| l.kind == Kind::Around && matches!(l.target, Target::Block(_)))
}

// The events a runner is built for; each event this cannot build is reported, unless the parent's chain already was.
fn buildable(
    events: &indexmap::IndexMap<Symbol, Event>,
    inherited: Option<&indexmap::IndexMap<Symbol, Event>>,
    name: &ClassId,
    span: crate::span::Span,
) -> indexmap::IndexMap<Symbol, Event> {
    let reported = |e: &Symbol, f: fn(&Event) -> bool| inherited.and_then(|p| p.get(e)).is_some_and(f);
    for (event, ev) in events {
        if ev.refused && !reported(event, |p| p.refused) {
            super::prism::push(crate::diagnostic::Diagnostic::unsupported(
                span,
                None,
                "callback",
                format!("a `{}` callback on `{}` is declared in a form this does not read (an option, or a target that is not a Symbol, a block or a lambda), so its chain is not built", event.as_str(), name.0.as_str()),
            ));
        } else if !ev.refused && has_around_block(ev) && !reported(event, has_around_block) {
            super::prism::push(crate::diagnostic::Diagnostic::unsupported(
                span,
                None,
                "callback",
                format!("an `around_{}` block on `{}` needs its block to take the chain as a proc, which this does not build", event.as_str(), name.0.as_str()),
            ));
        }
    }
    events
        .iter()
        .filter(|(e, ev)| !ev.refused && !has_around_block(ev) && !RUNTIME_EVENTS.contains(&e.as_str()))
        .map(|(e, ev)| (e.clone(), ev.clone()))
        .collect()
}

pub(super) fn expand_model_callbacks(app: &mut crate::App) {
    let parents: HashMap<ClassId, ClassId> = app.models.iter().filter_map(|m| Some((m.name.clone(), m.parent.clone()?))).collect();
    let mut declared: HashMap<ClassId, indexmap::IndexMap<Symbol, Event>> = HashMap::default();
    let mut runners: HashMap<ClassId, HashSet<Symbol>> = HashMap::default();
    let mut order: Vec<usize> = (0..app.models.len()).collect();
    let depth = |m: &Model| {
        let mut d = 0;
        let mut cur = m.parent.clone();
        while let Some(p) = cur {
            d += 1;
            cur = parents.get(&p).cloned();
            if d > 32 {
                break;
            }
        }
        d
    };
    order.sort_by_key(|&i| depth(&app.models[i]));
    for i in order {
        let model = &app.models[i];
        let mut events = model.parent.as_ref().and_then(|p| declared.get(p)).cloned().unwrap_or_default();
        let before = events.len();
        let mut consumed: Vec<usize> = Vec::new();
        // Not in source order: a mixin's `define_model_callbacks` can land after the model's own `after_x`.
        for defining in [true, false] {
            for (at, item) in model.body.iter().enumerate() {
                if let ModelBodyItem::Unknown { expr, .. } = item
                    && is_definition(expr) == defining
                    && read(expr, &mut events)
                {
                    consumed.push(at);
                }
            }
        }
        consumed.sort_unstable();
        if events.is_empty() || (consumed.is_empty() && events.len() == before) {
            if !events.is_empty() {
                declared.insert(model.name.clone(), events);
            }
            continue;
        }
        let name = model.name.clone();
        let span = model.body.get(*consumed.first().unwrap_or(&0)).map(|i| i.span()).unwrap_or_default();
        let built = buildable(&events, model.parent.as_ref().and_then(|p| declared.get(p)), &name, span);
        let src = source(&built);
        let (parsed, diags) = super::prism::scope(|| super::model::ingest_model(src.as_bytes(), "<callbacks>", &app.schema, &Default::default()));
        let synth = match parsed {
            Ok(Some(m)) if diags.is_empty() => m,
            _ => {
                super::survey::record_synthesis_failure("<callbacks>", &format!("callback chains for `{}`", name.0.as_str()), &diags);
                declared.insert(name, events);
                continue;
            }
        };
        let model = &mut app.models[i];
        for at in consumed.into_iter().rev() {
            model.body.remove(at);
        }
        model.body.extend(synth.body.into_iter().filter(|it| matches!(it, ModelBodyItem::Method { .. })));
        runners.insert(name.clone(), built.keys().cloned().collect());
        declared.insert(name, events);
    }
    // Not only models: an STI subclass is a library class whose parent is one, and its body may skip or add a link.
    let mut pending: Vec<usize> = (0..app.library_classes.len()).filter(|&i| !app.library_classes[i].is_module).collect();
    loop {
        let before = pending.len();
        pending.retain(|&i| {
            let lc = &app.library_classes[i];
            let Some(events) = lc.parent.as_ref().and_then(|p| declared.get(p)).cloned() else { return true };
            let mut events = events;
            let mut consumed: Vec<usize> = Vec::new();
            for (at, call) in lc.calls().enumerate() {
                if read(call, &mut events) {
                    consumed.push(at);
                }
            }
            let name = lc.name.clone();
            if !consumed.is_empty() {
                let span = lc.calls().nth(consumed[0]).map(|c| c.span).unwrap_or_default();
                let built = buildable(&events, lc.parent.as_ref().and_then(|p| declared.get(p)), &name, span);
                let src = source(&built);
                let (parsed, diags) = super::prism::scope(|| super::model::ingest_model(src.as_bytes(), "<callbacks>", &app.schema, &Default::default()));
                match parsed {
                    Ok(Some(m)) if diags.is_empty() => {
                        let lc = &mut app.library_classes[i];
                        lc.remove_calls(&consumed);
                        lc.add_methods(m.methods().cloned().map(|mut m| {
                            m.enclosing_class = Some(name.0.clone());
                            m
                        }));
                        runners.insert(name.clone(), built.keys().cloned().collect());
                    }
                    _ => super::survey::record_synthesis_failure("<callbacks>", &format!("callback chains for `{}`", name.0.as_str()), &diags),
                }
            }
            declared.insert(name, events);
            false
        });
        if pending.len() == before {
            break;
        }
    }
    rewrite_run_callbacks(app, &runners);
}

// Only where a runner exists for the owner or an ancestor: elsewhere the call would name a method nothing defines.
fn rewrite_run_callbacks(app: &mut crate::App, runners: &HashMap<ClassId, HashSet<Symbol>>) {
    let models: HashSet<ClassId> = app.models.iter().map(|m| m.name.clone()).collect();
    let parents: HashMap<ClassId, ClassId> = app
        .models
        .iter()
        .filter_map(|m| Some((m.name.clone(), m.parent.clone()?)))
        .chain(app.library_classes.iter().filter_map(|c| Some((c.name.clone(), c.parent.clone()?))))
        .collect();
    // A concern's own method runs on each includer — and on each
    // PREPENDER, whose `prepended do` block is the same `class_eval`
    // there: its `define_model_callbacks` declares the chain the method
    // then runs. Ruby's `include`/`prepend` brings the method across, so
    // the runner a concern's body may call is its includers' and
    // prependers'.
    let mut module_runners: HashMap<ClassId, HashSet<Symbol>> = HashMap::default();
    for model in &app.models {
        let Some(events) = runners.get(&model.name) else { continue };
        let mut pending = crate::analyze::model_mixins(model);
        let mut seen: HashSet<ClassId> = HashSet::default();
        while let Some(id) = pending.pop() {
            if !seen.insert(id.clone()) {
                continue;
            }
            module_runners.entry(id.clone()).or_default().extend(events.iter().cloned());
            // A concern's own Concern includes run on the includer too —
            // and a prepended one's, which were carried from
            // `prepended do`.
            let carried = app
                .concern_model_items
                .get(&id)
                .or_else(|| app.concern_prepended_items.get(&id));
            if let Some(items) = carried {
                pending.extend(crate::analyze::body_includes(items));
            }
        }
    }
    let named = |m: &crate::dialect::MethodDef| m.name.as_str() == "run_callbacks";
    let mut own_runner: HashSet<ClassId> = app.library_classes.iter().filter(|c| c.methods().any(named)).map(|c| c.name.clone()).collect();
    own_runner.extend(app.models.iter().filter(|m| m.methods().any(named)).map(|m| m.name.clone()));
    let mixing: Vec<ClassId> = app
        .models
        .iter()
        .filter(|m| crate::analyze::model_mixins(m).iter().any(|id| own_runner.contains(id)))
        .map(|m| m.name.clone())
        .collect();
    own_runner.extend(mixing);
    // An app's own `def run_callbacks` may be what another receiver answers.
    let own = app
        .library_classes
        .iter()
        .flat_map(|c| c.methods())
        .chain(app.models.iter().flat_map(|m| m.methods()))
        .any(|m| m.name.as_str() == "run_callbacks");
    crate::lower::for_each_owned_hook_body(app, &mut |owner, e| {
        // Its own `run_callbacks`, or an ancestor's, is what `self` answers.
        let mut cur = owner.cloned();
        for _ in 0..32 {
            let Some(c) = cur else { break };
            if own_runner.contains(&c) {
                return;
            }
            cur = parents.get(&c).cloned();
        }
        let has_runner = |event: &Symbol| {
            let mut cur = owner.cloned();
            for _ in 0..32 {
                let Some(c) = cur else { return false };
                if runners.get(&c).is_some_and(|r| r.contains(event))
                    || module_runners.get(&c).is_some_and(|r| r.contains(event))
                    || (models.contains(&c) && RUNTIME_EVENTS.contains(&event.as_str()))
                {
                    return true;
                }
                cur = parents.get(&c).cloned();
            }
            false
        };
        rewrite(e, !own, &has_runner);
    });
}

pub(crate) fn is_enqueue_callback(call: &Expr) -> bool {
    enqueue_callback_kind(call).is_some()
}

fn enqueue_callback_kind(call: &Expr) -> Option<Kind> {
    let ExprNode::Send { recv: None, method, .. } = &*call.node else { return None };
    kind_of(method.as_str().strip_suffix("_enqueue")?)
}

// Not taking the declarations out: CRuby and JRuby replay them, and `lower::job_instances` drops these methods there.
pub(super) fn expand_job_callbacks(app: &mut crate::App) {
    let mut chains: HashMap<ClassId, Vec<Link>> = HashMap::default();
    chains.insert(ClassId(Symbol::from("ActiveJob::Base")), Vec::new());
    let mut pending: Vec<usize> = (0..app.library_classes.len()).filter(|&i| !app.library_classes[i].is_module).collect();
    loop {
        let before = pending.len();
        pending.retain(|&i| {
            let lc = &app.library_classes[i];
            let Some(parent) = lc.parent.as_ref().map(|p| ClassId(Symbol::from(p.0.as_str().trim_start_matches("::")))) else { return true };
            let name = lc.name.clone();
            // An earlier opening of the class first: this one adds to its chain.
            let Some(mut chain) = chains.get(&name).or_else(|| chains.get(&parent)).cloned() else { return true };
            let mut declares = false;
            let mut unread = false;
            for call in lc.calls() {
                let Some(kind) = enqueue_callback_kind(call) else { continue };
                let ExprNode::Send { args, block, .. } = &*call.node else { continue };
                declares = true;
                let mut args = args.clone();
                let read = options(&mut args).and_then(|(cond, prepend)| Some((cond, prepend, job_targets(&args, block.as_ref(), kind)?)));
                let Some((condition, prepend, targets)) = read else {
                    unread = true;
                    continue;
                };
                for target in targets {
                    // Not twice: ActiveSupport drops the earlier of two that name one method.
                    if let Target::Method(name) = &target {
                        chain.retain(|l| l.kind != kind || !matches!(&l.target, Target::Method(earlier) if earlier == name));
                    }
                    let link = Link { kind, target, condition: condition.clone() };
                    if prepend { chain.insert(0, link) } else { chain.push(link) }
                }
            }
            // Not half a chain, here or in a job under it: the declarations stay ledgered as dropped.
            if unread {
                return false;
            }
            if declares {
                let source = job_source(&chain);
                let (parsed, diags) = super::prism::scope(|| super::library_class::ingest_library_classes(source.as_bytes(), "<callbacks>"));
                match parsed {
                    Ok(classes) if diags.is_empty() => {
                        let methods = classes.into_iter().flat_map(|c| c.into_methods()).map(|mut m| {
                            m.enclosing_class = Some(name.0.clone());
                            m
                        });
                        app.library_classes[i].add_methods(methods);
                    }
                    _ => super::survey::record_synthesis_failure("<callbacks>", &format!("enqueue callbacks for `{}`", name.0.as_str()), &diags),
                }
            }
            chains.insert(name, chain);
            false
        });
        if pending.len() == before {
            break;
        }
    }
}

// Not inlined as `targets` does: an `around_enqueue` block takes the chain as its second parameter, which only a method of its own can.
fn job_targets(args: &[Expr], block: Option<&Expr>, kind: Kind) -> Option<Vec<Target>> {
    let block_of = |e: &Expr| {
        let ExprNode::Lambda { params, rest_param: None, block_param: None, body, .. } = &*e.node else { return None };
        let body = crate::emit::ruby::expr::emit_expr(body);
        let head = match (kind, params.as_slice()) {
            (Kind::Around, [job, chain]) => format!("({}, &{})", job.as_str(), chain.as_str()),
            (Kind::Around, _) => return None,
            (_, []) => "(_job)".to_string(),
            (_, [job]) => format!("({})", job.as_str()),
            _ => return None,
        };
        Some(Target::Block(format!("{head}\n{body}\n")))
    };
    let mut out = Vec::new();
    for a in args {
        match &*a.node {
            ExprNode::Lit { value: Literal::Sym { value } } => out.push(Target::Method(value.clone())),
            _ => out.push(block_of(a)?),
        }
    }
    if let Some(b) = block {
        out.push(block_of(b)?);
    }
    (!out.is_empty()).then_some(out)
}

fn job_source(chain: &[Link]) -> String {
    use crate::lower::job_instances::{CALLBACK_BLOCK, CALLBACK_RUNNER};
    fn run(chain: &[Link], at: usize) -> String {
        let Some((link, rest)) = chain.split_first() else { return "yield".to_string() };
        let inner = run(rest, at + 1);
        let call = match &link.target {
            Target::Method(m) => m.as_str().to_string(),
            Target::Block(_) => format!("{CALLBACK_BLOCK}{at}(self)"),
        };
        match link.kind {
            // Not one catch around the chain, as `source` writes: an abort leaves the `around` it is inside to finish.
            Kind::Before => format!(
                "__rc_done = false\ncatch(:abort) do\n{}\n__rc_done = true\nend\nif __rc_done\n{inner}\nelse\n__rc_halted = true\nend",
                guarded(link, call)
            ),
            Kind::After => format!("{inner}\nunless __rc_halted\n{}\nend", guarded(link, call)),
            Kind::Around => {
                let wrapped = format!("{call} do\n{inner}\nend");
                match &link.condition {
                    Some(c) => format!("if {c}\n{wrapped}\nelse\n{inner}\nend"),
                    None => wrapped,
                }
            }
        }
    }
    let mut src = format!("class JobCallbacksSynth\ndef {CALLBACK_RUNNER}\n__rc_halted = false\n{}\nnil\nend\n", run(chain, 0));
    for (at, link) in chain.iter().enumerate() {
        if let Target::Block(text) = &link.target {
            src.push_str(&format!("def {CALLBACK_BLOCK}{at}{text}end\n"));
        }
    }
    src.push_str("end\n");
    src
}
