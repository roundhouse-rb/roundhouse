//! delayed_job 4.2's `record.delay(options).message(args)` and `Klass.delay.message`: a row of `delayed_jobs` the gem's own
//! worker runs (`runtime/gems/delayed_job/delayed_job.rb`).
//!
//! The gem's `delay` answers a proxy whose `method_missing` takes the message, which no static target has. The two calls are
//! read as one, and the message stays in a block: it is typed as the call it is, so one the target lacks is reported, and it
//! is what runs where `delay_jobs` is off.
//!
//! # Boundary
//!
//! * The gem is in `Gemfile.lock` and the schema has its `delayed_jobs`, on which `Delayed::Job` is a model.
//! * The receiver is a record or a class, and an argument nil, true, false, a number, a String, a Symbol, a saved record, or an
//!   Array or a Hash of these. Another is reported where its type is known ([`refusals`]), and an ArgumentError where it is not.
//! * A receiver of no known type is taken for a record without the methods of [`PAYLOAD`].
//! * Left as written, so reported: `Mailer.delay` (the gem delivers what its message answers), keyword, splat and block
//!   arguments, an option other than `queue:`, `priority:` and `run_at:`, `handle_asynchronously`, and `Delayed::Job.enqueue`.
//! * A receiver whose class defines what the gem asks a payload for ([`PAYLOAD`]) is reported.
//! * The worker, its plugins and its hooks are the gem's.

use crate::App;
use crate::dialect::MethodReceiver;
use crate::diagnostic::Diagnostic;
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};
use crate::ty::Ty;

const TABLE: &str = "delayed_jobs";
pub(super) const JOB: &str = "Delayed::Job";

/// Whether the app's own code writes `Delayed::Job`, or a `class_name:` or type String that says it.
pub(super) fn names_the_job(app: &App) -> bool {
    fn names(e: &Expr) -> bool {
        let here = match &*e.node {
            ExprNode::Const { path } => path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).eq(JOB.split("::")),
            ExprNode::Lit { value: Literal::Str { value } } => value.as_str() == JOB,
            _ => false,
        };
        let mut found = here;
        e.node.for_each_child(&mut |child| found = found || names(child));
        found
    }
    let mut found = false;
    crate::lower::for_each_owned_hook_body_ref(app, &mut |_, body| found = found || names(body));
    found
}

pub(crate) fn expand(app: &mut App) {
    if !app.gem_lock.as_ref().is_some_and(|lock| lock.has("delayed_job")) || !app.schema.tables.contains_key(&Symbol::from(TABLE)) {
        return;
    }
    if !app.models.iter().any(|m| m.name.0.as_str() == "Delayed::Job") {
        let source = format!("class Delayed::Job < ActiveRecord::Base\n  self.table_name = \"{TABLE}\"\nend\n");
        let Some(job) = super::acts_as_votable::synthesize(&source, "<delayed_job>", "Delayed::Job", app) else { return };
        app.models.push(job);
    }
    let names = class_list(app);
    let own_delay = classes_with_delay(app, &names);
    let mailers = mailers(app, &names);
    let models: crate::det::HashSet<ClassId> = app.models.iter().map(|m| m.name.clone()).collect();
    crate::lower::for_each_sided_hook_body(app, &mut |owner, side, body| {
        let own = side.filter(|_| owner.is_some_and(|o| models.contains(o)));
        // An app's own `delay` is what its calls reach. `self` and a class say whether they have it; another receiver may.
        let theirs = |target: &Expr| match &*target.node {
            _ if own_delay.is_empty() => false,
            ExprNode::SelfRef => owner.is_none_or(|o| own_delay.contains(o.0.as_str())),
            ExprNode::Const { path } => own_delay.contains(&resolve(path, owner, &names)),
            _ => true,
        };
        let mailer = |path: &[Symbol]| mailers.contains(&resolve(path, owner, &names));
        rewrite(body, own, &mailer, &theirs);
    });
}

fn class_list(app: &App) -> crate::det::HashSet<String> {
    app.library_classes.iter().map(|c| c.name.0.to_string()).chain(app.models.iter().map(|m| m.name.0.to_string())).collect()
}

/// The class a constant written in `owner` names, looked for from there outwards.
fn resolve(path: &[Symbol], owner: Option<&ClassId>, names: &crate::det::HashSet<String>) -> String {
    let written = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
    if path.first().is_some_and(|s| s.as_str().is_empty()) {
        return written;
    }
    let mut scope = owner.map(|o| o.0.as_str());
    while let Some(outer) = scope {
        let name = format!("{outer}::{written}");
        if names.contains(&name) {
            return name;
        }
        scope = outer.rsplit_once("::").map(|(outer, _)| outer);
    }
    written
}

fn segments(name: &str) -> Vec<Symbol> {
    name.split("::").map(Symbol::from).collect()
}

/// The modules a model's body includes, which keep their methods.
fn model_mixins(model: &crate::dialect::Model, names: &crate::det::HashSet<String>) -> Vec<String> {
    let mut out = Vec::new();
    for item in &model.body {
        let crate::dialect::ModelBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { continue };
        if matches!(method.as_str(), "include" | "prepend") {
            out.extend(args.iter().filter_map(|arg| match &*arg.node {
                ExprNode::Const { path } => Some(resolve(path, Some(&model.name), names)),
                _ => None,
            }));
        }
    }
    out
}

/// The classes and modules that write a `delay`, and those below or including one.
fn classes_with_delay(app: &App, names: &crate::det::HashSet<String>) -> crate::det::HashSet<String> {
    let mut found: crate::det::HashSet<String> = app
        .library_classes
        .iter()
        .filter(|c| c.methods().any(|m| m.name.as_str() == "delay"))
        .map(|c| c.name.0.to_string())
        .chain(app.models.iter().filter(|m| m.methods().any(|m| m.name.as_str() == "delay")).map(|m| m.name.0.to_string()))
        .collect();
    loop {
        let has = |id: &ClassId, of: &ClassId| found.contains(&resolve(&segments(id.0.as_str()), Some(of), names));
        let more: Vec<String> = app
            .library_classes
            .iter()
            .filter(|c| c.parent.iter().chain(c.includes()).any(|id| has(id, &c.name)))
            .map(|c| c.name.0.to_string())
            .chain(app.models.iter().filter(|m| m.parent.iter().any(|id| has(id, &m.name)) || model_mixins(m, names).iter().any(|id| found.contains(id))).map(|m| m.name.0.to_string()))
            .filter(|name| !found.contains(name))
            .collect();
        if more.is_empty() {
            return found;
        }
        found.extend(more);
    }
}

fn mailers(app: &App, names: &crate::det::HashSet<String>) -> crate::det::HashSet<String> {
    let parents: crate::det::HashMap<&str, String> = app
        .library_classes
        .iter()
        .filter_map(|c| Some((c.name.0.as_str(), resolve(&segments(c.parent.as_ref()?.0.as_str()), Some(&c.name), names))))
        .collect();
    app.library_classes
        .iter()
        .map(|c| c.name.0.as_str())
        .filter(|name| {
            let mut at = Some(*name);
            (0..32).any(|_| {
                at = at.and_then(|name| parents.get(name)).map(String::as_str);
                at == Some("ActionMailer::Base")
            })
        })
        .map(str::to_string)
        .collect()
}

fn expr(node: ExprNode) -> Expr {
    Expr::new(crate::span::Span::synthetic(), node)
}

fn constant(name: &str) -> Expr {
    let mut constant = expr(ExprNode::Const { path: name.split("::").map(Symbol::from).collect() });
    constant.decisions |= crate::expr::GENERATED_CONST_REF;
    constant
}

/// Read again without a second evaluation being seen.
fn repeats(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::SelfRef | ExprNode::Var { .. } | ExprNode::Ivar { .. } | ExprNode::Const { .. } => true,
        ExprNode::Lit { value } => !matches!(value, Literal::Str { .. }),
        _ => false,
    }
}

fn changes_nothing(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Array { .. } | ExprNode::Hash { .. } => {
            let mut all = true;
            e.node.for_each_child(&mut |child| all &= changes_nothing(child));
            all
        }
        ExprNode::Lit { .. } => true,
        _ => repeats(e),
    }
}

fn is_option(key: &Expr) -> bool {
    matches!(&*key.node, ExprNode::Lit { value: Literal::Sym { value } } if ["queue", "priority", "run_at"].contains(&value.as_str()))
}

/// `own`: the side `self` is on, in a model's method.
fn rewrite(e: &mut Expr, own: Option<MethodReceiver>, mailer: &impl Fn(&[Symbol]) -> bool, theirs: &impl Fn(&Expr) -> bool) {
    e.node.for_each_child_mut(&mut |child| rewrite(child, own, mailer, theirs));
    let Some(call) = delayed(e, own, mailer, theirs) else { return };
    let span = e.span;
    let ty = e.ty.take();
    *e = call;
    e.ty = ty;
    fn place(e: &mut Expr, span: crate::span::Span) {
        if e.span.is_synthetic() {
            e.span = span;
        }
        e.node.for_each_child_mut(&mut |child| place(child, span));
    }
    place(e, span);
}

fn delayed(e: &Expr, own: Option<MethodReceiver>, mailer: &impl Fn(&[Symbol]) -> bool, theirs: &impl Fn(&Expr) -> bool) -> Option<Expr> {
    let ExprNode::Send { recv: Some(proxy), method: message, args, block: None, .. } = &*e.node else { return None };
    let ExprNode::Send { recv: target, method, args: options, block: None, .. } = &*proxy.node else { return None };
    if method.as_str() != "delay" {
        return None;
    }
    let target = target.clone().unwrap_or_else(|| expr(ExprNode::SelfRef));
    let on_self = matches!(&*target.node, ExprNode::SelfRef);
    if (on_self && own.is_none()) || theirs(&target) {
        return None;
    }
    let class = match &*target.node {
        ExprNode::Const { path } => Some(path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::")),
        _ => None,
    };
    if matches!(&*target.node, ExprNode::Const { path } if mailer(path)) {
        return None;
    }
    let options = match options.as_slice() {
        [] => Vec::new(),
        [given] => match &*given.node {
            ExprNode::Hash { entries, .. } if entries.iter().all(|(key, _)| is_option(key)) => entries.clone(),
            _ => return None,
        },
        _ => return None,
    };
    if args.iter().any(|arg| matches!(&*arg.node, ExprNode::Hash { kwargs: true, .. } | ExprNode::Splat { .. })) {
        return None;
    }
    let mut stmts = Vec::new();
    // Where nothing after a variable is read can change it, it is read where it is used.
    let settled = options.iter().map(|(_, value)| value).chain(args.iter()).all(changes_nothing);
    let mut once = |value: &Expr, what: String| {
        // Not an instance variable in any case: `delay_jobs`' Proc runs before the call reads it.
        let reread = match &*value.node {
            ExprNode::Var { .. } => settled,
            ExprNode::Ivar { .. } => false,
            _ => true,
        };
        if repeats(value) && reread {
            return value.clone();
        }
        let name = Symbol::from(format!("__delayed_{what}_{}", e.span.start));
        let var = |name: &Symbol| crate::expr::LValue::Var { id: crate::ident::VarId(0), name: name.clone() };
        stmts.push(expr(ExprNode::Assign { target: var(&name), value: value.clone() }));
        expr(ExprNode::Var { id: crate::ident::VarId(0), name })
    };
    let target = once(&target, "target".to_string());
    // Before the arguments: `delay(…)` is the call made first.
    let options = options.iter().enumerate().map(|(n, (key, value))| (key.clone(), once(value, format!("option{n}")))).collect();
    let options = expr(ExprNode::Hash { entries: options, kwargs: false });
    let args: Vec<Expr> = args.iter().enumerate().map(|(n, arg)| once(arg, format!("arg{n}"))).collect();
    let send = |recv: Expr, method: &str, args: Vec<Expr>, block: Option<Expr>| {
        expr(ExprNode::Send { recv: Some(recv), method: Symbol::from(method), args, block, parenthesized: true })
    };
    let name = expr(ExprNode::Lit { value: Literal::Sym { value: message.clone() } });
    let list = expr(ExprNode::Array { elements: args.clone(), style: Default::default() });
    let handler = match &class {
        // The name `self` has: a subclass's call is the subclass's.
        None if on_self && own == Some(MethodReceiver::Class) => {
            send(constant("Delayed::Handler"), "of_class", vec![send(expr(ExprNode::SelfRef), "name", Vec::new(), None), name, list], None)
        }
        // Not the name as written: inside `module Admin`, `Document` may be `Admin::Document`.
        Some(_) => send(constant("Delayed::Handler"), "of_class", vec![send(target.clone(), "name", Vec::new(), None), name, list], None),
        None => send(constant("Delayed::Handler"), "of_record", vec![target.clone(), name, list], None),
    };
    let block = expr(ExprNode::Lambda {
        params: Vec::new(),
        rest_param: None,
        extra_params: Vec::new(),
        block_locals: Vec::new(),
        block_param: None,
        body: Expr::new(e.span, ExprNode::Send { recv: Some(target), method: message.clone(), args, block: None, parenthesized: true }),
        block_style: crate::expr::BlockStyle::Brace,
    });
    let call = send(constant("Delayed"), "enqueue_call", vec![handler, options], Some(block));
    if stmts.is_empty() {
        return Some(call);
    }
    stmts.push(call);
    Some(expr(ExprNode::Seq { exprs: stmts }))
}

/// The values a row is not written for, read off the types, and a `delay` left as written that no other report covers.
pub(crate) fn refusals(app: &App) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    if !app.models.iter().any(|m| m.name.0.as_str() == "Delayed::Job") {
        return out;
    }
    for setting in app.gem_package_settings.iter().filter(|s| s.gem == "delayed_job" && s.computed) {
        out.push(Diagnostic::unsupported(setting.span, None, "delayed_job", format!("`{}` set to a value that is not written out is not modeled", setting.setter)));
    }
    let models: crate::det::HashSet<&str> = app.models.iter().map(|m| m.name.0.as_str()).collect();
    crate::lower::for_each_owned_hook_body_ref(app, &mut |owner, body| find(body, owner, app, &models, &mut out));
    let names = class_list(app);
    let mailers = mailers(app, &names);
    let own_delay = !classes_with_delay(app, &names).is_empty();
    crate::lower::for_each_owned_hook_body_ref(app, &mut |owner, body| {
        left(body, &|path| mailers.contains(&resolve(path, owner, &names)), own_delay, &mut out)
    });
    out
}

/// What the gem adds to its job, of either side; the model has the table's columns and Active Record's methods alone.
const JOB_METHODS: &[&str] = &[
    "enqueue", "enqueue_job", "reserve", "work_off", "clear_locks!", "ready_to_run", "by_priority", "min_priority", "max_priority", "for_queues",
    "db_time_now", "before_fork", "after_fork", "recover_from", "payload_object", "payload_object=", "invoke_job", "hook", "name", "error", "error=",
    "failed?", "failed", "fail!", "unlock", "lock_exclusively!", "reschedule_at", "max_attempts", "max_run_time", "destroy_failed_jobs?",
];

fn left(e: &Expr, mailer: &impl Fn(&[Symbol]) -> bool, own_delay: bool, out: &mut Vec<Diagnostic>) {
    e.node.for_each_child(&mut |child| left(child, mailer, own_delay, out));
    let ExprNode::Send { recv: Some(recv), method, .. } = &*e.node else { return };
    let job = |ty: &Option<Ty>| ty.as_ref().is_some_and(|ty| class_names(ty).iter().any(|name| name == "Delayed::Job"));
    if JOB_METHODS.contains(&method.as_str()) && job(&recv.ty) {
        out.push(Diagnostic::unsupported(e.span, None, "delayed_job", format!("`Delayed::Job`'s `{}` is not modeled; the row is, and the worker is the gem's", method.as_str())));
    }
    if method.as_str() != "delay" {
        return;
    }
    let mailer = matches!(&*recv.node, ExprNode::Const { path } if mailer(path));
    // Not a receiver of a known class: that `delay` is reported as a method it lacks.
    if mailer {
        out.push(Diagnostic::unsupported(e.span, None, "delayed_job", "a mailer's `delay`, whose message the gem's worker delivers, is not modeled"));
    } else if matches!(&recv.ty, None | Some(Ty::Untyped | Ty::Var { .. })) {
        let why = if own_delay { "`delay` on a value of unknown type is not modeled where a class of the app has its own `delay`" } else { "this form of `delay` is not modeled" };
        out.push(Diagnostic::unsupported(e.span, None, "delayed_job", why));
    }
}

/// The gem's payload hands these to the object: `queue_name` names the job's queue, `enqueue` runs as it is made, and the
/// rest around the call where `delay_jobs` is off.
const PAYLOAD: &[&str] = &["queue_name", "enqueue", "before", "success", "after", "error"];

/// The first of [`PAYLOAD`] the class or a parent model writes on that side, or has as a column.
fn payload_method(app: &App, class: &str, side: MethodReceiver) -> Option<&'static str> {
    let names = class_list(app);
    let near = |id: &ClassId, of: &ClassId| resolve(&segments(id.0.as_str()), Some(of), &names);
    let mut left = vec![(class.trim_start_matches("::").to_string(), side)];
    let mut seen = crate::det::HashSet::default();
    while let Some((name, side)) = left.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        if let Some(model) = app.models.iter().find(|m| m.name.0.as_str() == name) {
            let written = |what: &str| model.methods().any(|m| m.receiver == side && m.name.as_str() == what);
            let column = side == MethodReceiver::Instance && model.attributes.fields.keys().any(|c| c.as_str() == "queue_name");
            if let Some(found) = PAYLOAD.iter().find(|what| written(what) || (column && **what == "queue_name")) {
                return Some(found);
            }
            left.extend(model.parent.iter().map(|p| (near(p, &model.name), side)));
            if side == MethodReceiver::Instance {
                left.extend(model_mixins(model, &names).into_iter().map(|m| (m, side)));
            }
        }
        for held in app.library_classes.iter().filter(|c| c.name.0.as_str() == name) {
            if let Some(found) = PAYLOAD.iter().find(|what| held.methods().any(|m| m.receiver == side && m.name.as_str() == **what)) {
                return Some(found);
            }
            left.extend(held.parent.iter().map(|p| (near(p, &held.name), side)));
            if side == MethodReceiver::Instance {
                left.extend(held.includes().map(|m| (near(m, &held.name), side)));
            }
        }
    }
    None
}

fn find(e: &Expr, owner: Option<&ClassId>, app: &App, models: &crate::det::HashSet<&str>, out: &mut Vec<Diagnostic>) {
    e.node.for_each_child(&mut |child| find(child, owner, app, models, out));
    let ExprNode::Send { recv: Some(recv), method, args, .. } = &*e.node else { return };
    let ExprNode::Const { path } = &*recv.node else { return };
    if path.iter().map(|s| s.as_str()).ne(["Delayed", "Handler"]) {
        return;
    }
    let [target, _, list] = args.as_slice() else { return };
    let record = |ty: &Ty| matches!(ty, Ty::Class { id, .. } if models.contains(id.0.as_str()));
    let refuse = |out: &mut Vec<Diagnostic>, what: &str, ty: &Ty| {
        out.push(Diagnostic::unsupported(e.span, None, "delayed_job", format!("`delay` {what} {} is not modeled", crate::ide::render_ty(ty))));
    };
    if method.as_str() == "of_record" {
        if let Some(ty) = target.ty.as_ref().filter(|ty| !holds(ty, &record)) {
            refuse(out, "on", ty);
        }
    }
    let class_side = method.as_str() == "of_class";
    let classes: Vec<String> = match (&*target.node, &target.ty) {
        (ExprNode::Send { recv: Some(class), .. }, _) if class_side && !matches!(&*class.node, ExprNode::SelfRef) => class.ty.as_ref().map(class_names).unwrap_or_default(),
        _ if class_side => owner.map(|o| o.0.to_string()).into_iter().collect(),
        // `self`, whose type may not name the class.
        (ExprNode::SelfRef, _) => owner.map(|o| o.0.to_string()).into_iter().collect(),
        (_, Some(ty)) => class_names(ty),
        _ => Vec::new(),
    };
    let side = if class_side { MethodReceiver::Class } else { MethodReceiver::Instance };
    if let Some(own) = classes.iter().find_map(|name| payload_method(app, name, side)) {
        out.push(Diagnostic::unsupported(e.span, None, "delayed_job", format!("`delay` on an object with its own `{own}`, which the gem calls, is not modeled")));
    }
    let ExprNode::Array { elements, .. } = &*list.node else { return };
    let value = |ty: &Ty| record(ty) || matches!(ty, Ty::Int | Ty::Float | Ty::Bool | Ty::Str | Ty::Sym | Ty::Nil);
    for ty in elements.iter().filter_map(|arg| arg.ty.as_ref()).filter(|ty| !holds(ty, &value)) {
        refuse(out, "given", ty);
    }
}

fn class_names(ty: &Ty) -> Vec<String> {
    match ty {
        Ty::Class { id, .. } => vec![id.0.to_string()],
        Ty::Union { variants } => variants.iter().flat_map(class_names).collect(),
        _ => Vec::new(),
    }
}

/// Whether every type `ty` is made of is known to pass, or not known.
fn holds(ty: &Ty, leaf: &impl Fn(&Ty) -> bool) -> bool {
    let nested = leaf(&Ty::Int);
    match ty {
        Ty::Union { variants } => variants.iter().filter(|v| **v != Ty::Nil).all(|v| holds(v, leaf)),
        Ty::Array { elem } if nested => holds(elem, leaf),
        Ty::Hash { key, value } if nested => holds(key, leaf) && holds(value, leaf),
        Ty::Tuple { elems } if nested => elems.iter().all(|v| holds(v, leaf)),
        Ty::Record { row } if nested => row.fields.values().all(|v| holds(v, leaf)),
        Ty::Untyped | Ty::Var { .. } | Ty::SelfInstance => true,
        _ => leaf(ty),
    }
}
