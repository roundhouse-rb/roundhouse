//! A broadcast asked of a record by its type (`article.broadcast_append_to "s"` in a service, `chat.broadcast_remove` in a
//! controller), for Spinel, which has no `Turbo::Broadcastable` to answer it: written out as the `Broadcasts` call it makes.
//! A form left alone here is reported by the emitted-method check, so nothing is dropped quietly.

use crate::app::App;
use crate::det::HashMap;
use crate::diagnostic::Diagnostic;
use crate::dialect::{Association, ControllerBodyItem, LibraryClass, MethodDef, MethodReceiver, Model, ModelBodyItem};
use crate::expr::{Expr, ExprNode, InterpPart, LValue, Literal};
use crate::ident::{ClassId, Symbol, VarId};
use crate::lower::broadcasts::{stream_name, Streamable};
use crate::lower::controller_to_library::broadcasts as shared;
use crate::lower::view_to_library::PartialCallContract;
use crate::naming::{demodulize, snake_case};
use crate::span::Span;
use crate::ty::Ty;

type Partials = HashMap<(String, String), PartialCallContract>;

/// A class whose instances answer `Turbo::Broadcastable`'s calls.
struct Kind<'a> {
    name: &'a str,
    methods: Vec<&'a MethodDef>,
    belongs_to: Vec<&'a Symbol>,
    /// No row, so no GlobalID, and no key but its own.
    rowless: bool,
    /// A row's class is known only from its `type`.
    by_type: bool,
    /// Answers `model_name`, which every call but a refresh asks for.
    named: bool,
}

impl<'a> Kind<'a> {
    fn of_model(model: &'a Model) -> Self {
        Kind {
            name: model.name.0.as_str(),
            methods: model.methods().collect(),
            belongs_to: model
                .associations()
                .filter_map(|a| match a {
                    Association::BelongsTo { name, optional: false, .. } => Some(name),
                    _ => None,
                })
                .collect(),
            rowless: model.parent.is_none(),
            by_type: !model.sti_subclass_names.is_empty(),
            named: true,
        }
    }

    fn of_class(class: &'a LibraryClass) -> Self {
        let methods: Vec<&MethodDef> = class.methods().collect();
        let named = methods.iter().any(|m| m.name.as_str() == "dom_prefix") && methods.iter().any(|m| m.name.as_str() == "dom_key_text");
        Kind { name: class.name.0.as_str(), methods, belongs_to: Vec::new(), rowless: true, by_type: false, named }
    }

    fn defines(&self, method: &str) -> bool {
        self.methods.iter().any(|m| m.name.as_str() == method)
    }

    fn plural(&self) -> String {
        crate::naming::pluralize_snake(&crate::naming::underscore(self.name).replace('/', "_"))
    }
}

fn broadcastable(class: &LibraryClass) -> bool {
    !class.is_module && class.includes().any(|i| i.0.as_str().trim_start_matches("::") == "Turbo::Broadcastable")
}

struct Records<'a> {
    models: HashMap<&'a str, Kind<'a>>,
    partials: Partials,
    /// The partials with a Turbo Stream template and no HTML one.
    streams: crate::det::HashSet<(String, String)>,
    /// Every method the app defines: a call of one of these names on a receiver of no known type may be the app's own.
    own: crate::det::HashSet<Symbol>,
}

pub(super) fn apply(app: &mut App) -> Vec<Diagnostic> {
    if !mentions_broadcast(app) {
        return Vec::new();
    }
    let mut left = Vec::new();
    let given = |app: &App| crate::lower::view_to_library::render_locals_keys(&app.views, &app.controllers, &app.library_classes, &app.models);
    let before = given(app);
    let owners: Vec<Model> = app.models.clone();
    let classes: Vec<LibraryClass> = app.library_classes.iter().filter(|c| broadcastable(c)).cloned().collect();
    let partials = crate::lower::view_to_library::partial_call_contracts(&app.views, &app.controllers, &app.library_classes, &app.models);
    let records = Records { models: classes.iter().map(|c| (c.name.0.as_str(), Kind::of_class(c))).chain(owners.iter().map(|m| (m.name.0.as_str(), Kind::of_model(m)))).collect(), partials, streams: stream_partials(app), own: own_methods(app) };
    for model in &mut app.models {
        let owner = records.models.get(model.name.0.as_str());
        for item in &mut model.body {
            let ModelBodyItem::Method { method, .. } = item else { continue };
            let owner = owner.filter(|_| method.receiver == MethodReceiver::Instance);
            records.rewrite(&mut method.body, owner);
        }
    }
    for class in &mut app.library_classes {
        let owner = match class.is_module {
            true => super::enclosing_model(&class.name, &owners).and_then(|m| records.models.get(m.name.0.as_str())),
            false => records.models.get(class.name.0.as_str()),
        };
        for method in class.methods_mut() {
            let owner = owner.filter(|_| method.receiver == MethodReceiver::Instance);
            records.rewrite(&mut method.body, owner);
        }
    }
    for controller in &mut app.controllers {
        for item in &mut controller.body {
            if let ControllerBodyItem::Action { action, .. } = item {
                records.rewrite(&mut action.body, None);
            }
        }
    }
    // Not in a controller, where `controller_to_library::broadcasts` reads the names it knows and reports the rest.
    for model in &app.models {
        let owner = records.models.get(model.name.0.as_str());
        model.methods().for_each(|m| records.report(&m.body, owner, &mut left));
    }
    for class in &app.library_classes {
        let owner = records.models.get(class.name.0.as_str());
        class.methods().for_each(|m| records.report(&m.body, owner, &mut left));
    }
    for module in &mut app.test_modules {
        for test in &mut module.tests {
            records.rewrite(&mut test.body, None);
        }
    }
    let after = given(app);
    keep_locals(app, &before, &after);
    left
}

fn keep_locals(app: &mut App, before: &HashMap<(String, String), Vec<String>>, after: &HashMap<(String, String), Vec<String>>) {
    let stems = crate::lower::view_to_library::PartialStems::of(&app.views);
    for view in &mut app.views {
        if !view.name.as_str().rsplit('/').next().is_some_and(|base| base.starts_with('_')) {
            continue;
        }
        let key = crate::lower::view_to_library::view_key(view, &stems);
        let Some(names) = before.get(&key) else { continue };
        view.broadcast_locals = names.iter().filter(|n| after.get(&key).is_none_or(|left| !left.contains(n))).cloned().collect();
    }
}

fn own_methods(app: &App) -> crate::det::HashSet<Symbol> {
    let models = app.models.iter().flat_map(|m| m.methods()).map(|m| m.name.clone());
    models.chain(app.library_classes.iter().flat_map(|c| c.methods()).map(|m| m.name.clone())).collect()
}

fn stream_partials(app: &App) -> crate::det::HashSet<(String, String)> {
    let named = |stream: bool| {
        app.views.iter().filter(move |v| (v.format.as_str() == "turbo_stream") == stream).filter_map(|v| {
            let (dir, base) = v.name.as_str().rsplit_once('/')?;
            let base = base.split('.').next()?.strip_prefix('_')?;
            Some((crate::naming::camelize_path(&snake_case(dir)), base.to_string()))
        })
    };
    let others: crate::det::HashSet<_> = named(false).collect();
    named(true).filter(|k| !others.contains(k)).collect()
}

fn mentions_broadcast(app: &App) -> bool {
    fn within(e: &Expr) -> bool {
        if let ExprNode::Send { method, .. } = &*e.node
            && Call::named(method.as_str()).is_some()
        {
            return true;
        }
        let mut found = false;
        e.node.for_each_child(&mut |c| found = found || within(c));
        found
    }
    app.models.iter().flat_map(|m| m.methods()).any(|m| within(&m.body))
        || app.library_classes.iter().flat_map(|c| c.methods()).any(|m| within(&m.body))
        || app.controllers.iter().flat_map(|c| c.actions()).any(|a| within(&a.body))
        || app.test_modules.iter().flat_map(|m| &m.tests).any(|t| within(&t.body))
}

/// A method of `Turbo::Broadcastable`, read off its name.
struct Call {
    action: &'static str,
    /// `_to`: the arguments name the stream, which is the record itself otherwise.
    to: bool,
    later: bool,
}

impl Call {
    fn named(method: &str) -> Option<Call> {
        let rest = method.strip_prefix("broadcast_")?;
        let (rest, to) = rest.strip_suffix("_to").map_or((rest, false), |r| (r, true));
        let (rest, later) = rest.strip_suffix("_later").map_or((rest, false), |r| (r, true));
        let action = ["replace", "update", "append", "prepend", "before", "after", "remove", "action", "render", "refresh"]
            .into_iter()
            .find(|a| *a == rest)?;
        // turbo-rails has no such methods.
        if (later && matches!(action, "before" | "after" | "remove")) || (!to && matches!(action, "before" | "after")) {
            return None;
        }
        Some(Call { action, to, later })
    }
}

impl<'a> Records<'a> {
    fn rewrite(&self, e: &mut Expr, owner: Option<&Kind>) {
        if let Some(written) = self.call(e, owner) {
            *e = written;
            return;
        }
        e.node.for_each_child_mut(&mut |c| self.rewrite(c, owner));
    }

    /// A call left as it was that the emitted-method check passes by: on a receiver of no known type, or in a class that is
    /// no record, on itself.
    fn report(&self, e: &Expr, owner: Option<&Kind>, left: &mut Vec<Diagnostic>) {
        let itself = |recv: &Option<Expr>| recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef));
        if let ExprNode::Send { recv, method, .. } = &*e.node
            && itself(recv)
            && Call::named(method.as_str()).is_some()
            && let Some(owner) = owner.filter(|o| o.rowless && !o.defines(method.as_str()))
        {
            let why = if owner.named { "its arguments are not known until it runs" } else { "the class has no `model_name`, which Rails asks it for" };
            left.push(Diagnostic::unsupported(
                e.span,
                Some(Symbol::from("spinel")),
                "broadcast",
                format!("`{method}` of `{}` is not written out: {why}", owner.name),
            ));
        }
        if let ExprNode::Send { recv: Some(recv), method, .. } = &*e.node
            && Call::named(method.as_str()).is_some()
            && !self.own.contains(method)
            && !matches!(&*recv.node, ExprNode::Const { .. } | ExprNode::SelfRef)
            && untyped(recv)
        {
            left.push(Diagnostic::unsupported(
                e.span,
                Some(Symbol::from("spinel")),
                "broadcast",
                format!("`{method}` is asked of a value whose class is not known here, and is written out only for a model's record"),
            ));
        }
        e.node.for_each_child(&mut |c| self.report(c, owner, left));
    }

    /// The model a receiver of no known type is named after, which the call then checks as it runs.
    fn named_after(&self, e: &Expr) -> Option<&Kind<'a>> {
        let name = match &*e.node {
            ExprNode::Var { name, .. } | ExprNode::Ivar { name } if untyped(e) => name,
            _ => return None,
        };
        self.models.values().find(|m| !m.name.contains("::") && snake_case(m.name) == name.as_str())
    }

    fn model_of(&self, e: &Expr) -> Option<&Kind<'a>> {
        match e.ty.as_ref()?.peel_nilable() {
            Ty::Class { id, .. } => self.models.get(id.0.as_str().trim_start_matches("::")),
            _ => None,
        }
    }

    fn call(&self, e: &Expr, owner: Option<&Kind>) -> Option<Expr> {
        let ExprNode::Send { recv, method, args, block: None, .. } = &*e.node else { return None };
        let call = Call::named(method.as_str())?;
        let span = e.span;
        if let Some(recv) = recv
            && !self.own.contains(method)
            && let Some(model) = self.named_after(recv)
        {
            let class = Ty::Class { id: ClassId(Symbol::from(model.name)), args: Vec::new().into() };
            let mut known = recv.clone();
            known.ty = Some(class);
            let mut typed = e.clone();
            // Every read of the name in the call is of the same record.
            retype(&mut typed, &known);
            let then_branch = self.call(&typed, owner)?;
            let mut cond = send(recv.clone(), "is_a?", vec![Expr::new(span, ExprNode::Const { path: vec![Symbol::from(model.name)] })], span);
            cond.ty = Some(Ty::Bool);
            let raised = no_method(&format!("undefined method '{method}' for a value that is no {}", model.name), span);
            let mut checked = Expr::new(span, ExprNode::If { cond, then_branch, else_branch: raised });
            checked.ty = Some(Ty::Nil);
            return Some(checked);
        }
        let (model, record) = match recv {
            Some(recv) if matches!(&*recv.node, ExprNode::SelfRef) => (owner?, recv.clone()),
            Some(recv) => (self.model_of(recv)?, recv.clone()),
            None => (owner?, Expr::new(span, ExprNode::SelfRef)),
        };
        // Not over the app's own method of the name.
        if model.defines(method.as_str()) {
            return None;
        }
        // Not a row whose class only its `type` column tells: the partial and the names follow that class.
        if model.by_type {
            return None;
        }
        // Nor a class with no `model_name`: Rails raises NameError.
        if !model.named && call.action != "refresh" {
            return None;
        }
        // Asked first where it may be nil: the call written out may not read it, and Ruby raises before the call is made.
        let may_be_nil = matches!(&*record.node, ExprNode::Ivar { .. }) || !matches!(&record.ty, Some(Ty::Class { .. }) | None);
        // Read once: a receiver may be a query.
        let (bind, record) = match &*record.node {
            ExprNode::SelfRef | ExprNode::Var { .. } | ExprNode::Ivar { .. } => (None, record),
            _ => {
                let name = Symbol::from(format!("bc_{}_{}", snake_case(demodulize(model.name)), span.end));
                let mut read = Expr::new(span, ExprNode::Var { id: VarId(0), name: name.clone() });
                read.ty = record.ty.clone();
                let mut bind = Expr::new(span, ExprNode::Assign { target: LValue::Var { id: VarId(0), name }, value: record.clone() });
                bind.ty = record.ty.clone();
                (Some(bind), read)
            }
        };
        let (positional, options) = options(args)?;
        let (positional, given_action) = match (call.action, call.to, positional) {
            ("action", false, [name]) => (&[][..], Some(name.clone())),
            (_, _, rest) => (rest, None),
        };
        if call.to == positional.is_empty() {
            return None;
        }
        let stream = if call.to {
            stream_name(&positional.iter().map(|s| self.streamable(s, owner)).collect::<Option<Vec<_>>>()?)
        } else {
            stream_name(&[named(model, &record)?])
        };
        let mut binds: Vec<Expr> = bind.into_iter().collect();
        if may_be_nil && recv.as_ref().is_some_and(|r| !matches!(&*r.node, ExprNode::SelfRef)) {
            let mut cond = read(&record, "nil?");
            cond.ty = Some(Ty::Bool);
            let raised = no_method(&format!("undefined method '{method}' for nil"), span);
            let nothing = Expr::new(span, ExprNode::Lit { value: Literal::Nil });
            binds.push(Expr::new(span, ExprNode::If { cond, then_branch: raised, else_branch: nothing }));
        }
        let mut written = self.written(&call, model, &record, stream, given_action, options, span)?;
        // A refresh asks for its own job.
        if call.later && call.action != "refresh" {
            let job = if call.action == "render" { "Turbo::Streams::BroadcastJob" } else { "Turbo::Streams::ActionBroadcastJob" };
            // Not as the job runs: only the partial is rendered then, and what it is given is the call's.
            hoist(&mut written, &mut binds);
            let work = Expr::new(
                span,
                ExprNode::Lambda {
                    params: Vec::new(),
                    rest_param: None,
                    extra_params: Vec::new(),
                    block_param: None,
                    block_locals: Vec::new(),
                    body: written,
                    block_style: crate::expr::BlockStyle::Brace,
                },
            );
            written = send(streams_channel(span), "_rh_later", vec![lit_str(job, span), work], span);
        }
        if binds.is_empty() {
            return Some(written);
        }
        binds.push(written);
        let mut all = Expr::new(span, ExprNode::Seq { exprs: binds });
        all.ty = Some(Ty::Nil);
        Some(all)
    }

    #[allow(clippy::too_many_arguments)]
    fn written(
        &self, call: &Call, model: &Kind, record: &Expr, stream: Expr, given_action: Option<Expr>, mut options: Vec<(Symbol, Expr)>, span: Span,
    ) -> Option<Expr> {
        let mut take = |name: &str| options.iter().position(|(k, _)| k.as_str() == name).map(|i| options.remove(i).1);
        if call.action == "refresh" {
            return options.is_empty().then(|| {
                let method = if call.later { "broadcast_refresh_later_to" } else { "broadcast_refresh_to" };
                send(streams_channel(span), method, vec![stream], span)
            });
        }
        let (partial, locals, html) = (take("partial"), take("locals"), take("html"));
        // Not dropped: Ruby works the locals out though the markup needs none.
        if html.is_some() && locals.is_some() {
            return None;
        }
        if call.action == "render" {
            let body = match html {
                Some(html) if partial.is_none() => text(html)?,
                Some(_) => return None,
                None => self.partial(model, record, partial, locals, true, span)?,
            };
            return options.is_empty().then(|| broadcasts("broadcast_raw", vec![("stream", stream), ("html", body)], span));
        }
        let action = match given_action.or_else(|| take("action")) {
            Some(name) if call.action == "action" => literal(&name)?,
            None if call.action != "action" => call.action.to_string(),
            _ => return None,
        };
        let mut attributes = take("attributes").map_or(Some(String::new()), |a| shared::element_attributes(&a, span))?;
        let target = match (take("target"), take("targets")) {
            (Some(target), None) => self.target(target, model, record, span)?,
            (None, Some(targets)) => {
                attributes.push_str(&format!(" targets=\"{}\"", crate::lower::view_to_library::html_escape_fold(&literal(&targets)?)));
                lit_str("", span)
            }
            (Some(_), Some(_)) => return None,
            (None, None) => match call.action {
                "replace" | "update" | "remove" => element_id(model, record, None, span)?,
                "append" | "prepend" | "action" => match model.methods.iter().find(|m| m.name.as_str() == "broadcast_target_default") {
                    None => lit_str(&model.plural(), span),
                    // The class's own, which turbo-rails asks for the list.
                    Some(own) if own.receiver == MethodReceiver::Class => {
                        let class = Expr::new(span, ExprNode::Const { path: model.name.split("::").map(Symbol::from).collect() });
                        self.target(Expr { ty: Some(Ty::Str), ..read(&class, "broadcast_target_default") }, model, record, span)?
                    }
                    Some(_) => return None,
                },
                _ => return None,
            },
        };
        let html = match html {
            _ if call.action == "remove" => (partial.is_none() && locals.is_none() && html.is_none()).then(|| lit_str("", span))?,
            Some(html) if partial.is_none() => text(html)?,
            Some(_) => return None,
            None => self.partial(model, record, partial, locals, false, span)?,
        };
        if !options.is_empty() {
            return None;
        }
        let direct = matches!(action.as_str(), "replace" | "update" | "append" | "prepend" | "remove");
        let mut entries = vec![("stream", stream), ("target", target)];
        if !direct {
            entries.insert(0, ("action", Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: Symbol::from(action.as_str()) } })));
        }
        if action != "remove" || !direct {
            entries.push(("html", html));
        }
        if !attributes.is_empty() {
            entries.push(("attributes", lit_str(&attributes, span)));
        }
        Some(broadcasts(if direct { action.as_str() } else { "record" }, entries, span))
    }

    /// The partial the call names, or the record's own, given the record under its model's name as turbo-rails gives it.
    fn partial(&self, model: &Kind, record: &Expr, partial: Option<Expr>, locals: Option<Expr>, stream: bool, span: Span) -> Option<Expr> {
        let name = model.name;
        let element = snake_case(demodulize(name));
        let path = match partial {
            Some(p) => match &*p.node {
                ExprNode::Lit { value: Literal::Str { value } } if value.contains('/') => value.clone(),
                _ => return None,
            },
            None if model.defines("to_partial_path") => written_path(model)?,
            None => {
                let mut dirs: Vec<String> = name.split("::").map(snake_case).collect();
                *dirs.last_mut()? = crate::naming::pluralize_snake(demodulize(name));
                format!("{}/{element}", dirs.join("/"))
            }
        };
        let mut given = match locals {
            None => Vec::new(),
            Some(l) => {
                let ExprNode::Hash { entries, .. } = &*l.node else { return None };
                entries.iter().map(|(k, v)| Some((key(k)?, v.clone()))).collect::<Option<Vec<_>>>()?
            }
        };
        if !given.iter().any(|(k, _)| k.as_str() == element) {
            given.push((Symbol::from(element.as_str()), record.clone()));
        }
        let (dir, stem) = path.rsplit_once('/')?;
        let at = (crate::naming::camelize_path(&snake_case(dir)), stem.trim_start_matches('_').to_string());
        let contract = self.partials.get(&at)?;
        // Not one that reads a controller's `@…`: there is no request here to answer it. Nor a template of the other
        // format: Rails looks for a Turbo Stream one where the call renders the stream itself, and for HTML otherwise.
        if !contract.closure.is_empty() || self.streams.contains(&at) != stream {
            return None;
        }
        let mut view = crate::lower::controller_to_library::rewrites::partial_view_call_with_record(&path, &given, None, None, &self.partials, None, span)?;
        if stream && let ExprNode::Send { method, .. } = &mut *view.node {
            *method = crate::lower::view::view_method_name_for(&at.1, "turbo_stream");
        }
        Some(shared::wrap_broadcast_render(view))
    }

    fn target(&self, value: Expr, model: &Kind, record: &Expr, span: Span) -> Option<Expr> {
        if let Some(text) = literal(&value) {
            return Some(lit_str(&crate::lower::view_to_library::html_escape_fold(&text), span));
        }
        if let ExprNode::Array { elements, .. } = &*value.node {
            let [of, prefix] = elements.as_slice() else { return None };
            let named = self.named_record(of, model, record)?;
            return element_id(named, of, Some(&literal(prefix)?), span);
        }
        if let Some(named) = self.named_record(&value, model, record) {
            return element_id(named, &value, None, span);
        }
        let value = text(value)?;
        let helpers = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("ActionView"), Symbol::from("ViewHelpers")] });
        let mut escaped = send(helpers, "html_escape", vec![value], span);
        escaped.ty = Some(Ty::Str);
        Some(escaped)
    }

    fn named_record<'m>(&'m self, e: &Expr, model: &'m Kind<'a>, record: &Expr) -> Option<&'m Kind<'a>> {
        if matches!((&*e.node, &*record.node), (ExprNode::SelfRef, ExprNode::SelfRef)) {
            return Some(model);
        }
        // Not one that may be nil: turbo-rails writes no target for it.
        self.model_of(e).filter(|_| matches!(e.ty, Some(Ty::Class { .. })))
    }

    fn streamable(&self, e: &Expr, owner: Option<&Kind>) -> Option<Streamable> {
        if let Some(text) = literal(e) {
            // Not a blank one, which turbo-rails leaves out of the name.
            return (!text.trim().is_empty()).then_some(Streamable::Literal(text));
        }
        if matches!(&*e.node, ExprNode::SelfRef) {
            return named(owner?, e);
        }
        if let Some(Ty::Class { .. }) = &e.ty
            && let Some(model) = self.model_of(e)
        {
            return named(model, e);
        }
        if let (ExprNode::Send { recv: None, method, args, block: None, .. }, Some(owner)) = (&*e.node, owner)
            && args.is_empty()
            && owner.belongs_to.contains(&method)
        {
            return Some(Streamable::Record { record: e.clone() });
        }
        match &*e.node {
            // Text of its own, so never blank.
            ExprNode::StringInterp { parts } if parts.iter().any(|p| matches!(p, InterpPart::Text { value } if !value.trim().is_empty())) => {
                Some(Streamable::Text { value: e.clone() })
            }
            _ => None,
        }
    }
}

fn read(record: &Expr, method: &str) -> Expr {
    Expr::new(
        record.span,
        ExprNode::Send { recv: Some(record.clone()), method: Symbol::from(method), args: Vec::new(), block: None, parenthesized: false },
    )
}

/// `record.to_gid_param || record.to_param`, as turbo-rails names a stream.
fn named(model: &Kind, record: &Expr) -> Option<Streamable> {
    if !model.rowless {
        return Some(Streamable::Record { record: record.clone() });
    }
    // Not `ActiveModel::Conversion`'s own, which has none until `persisted?` is the app's too.
    model.defines("to_param").then(|| Streamable::Text { value: read(record, "to_param") })
}

fn element_id(model: &Kind, record: &Expr, prefix: Option<&str>, span: Span) -> Option<Expr> {
    if !model.rowless {
        let prefix = prefix.map(|p| Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: Symbol::from(p) } }));
        return Some(shared::runtime_dom_id(record.clone(), prefix, span));
    }
    // `ingest::active_model_conversion`'s, or the `id` a class that includes `ActiveModel::Model` is keyed by.
    let (key, none) = match model.defines("dom_key_text") {
        true => ("dom_key_text", "empty?"),
        false if model.defines("to_key") => return None,
        false => ("id", "nil?"),
    };
    let element = crate::naming::underscore(model.name).replace('/', "_");
    let mut keyed = Expr::new(
        span,
        ExprNode::StringInterp {
            parts: vec![
                InterpPart::Text { value: prefix.map_or(format!("{element}_"), |p| format!("{p}_{element}_")) },
                InterpPart::Expr { expr: read(record, key) },
            ],
        },
    );
    keyed.ty = Some(Ty::Str);
    let mut cond = read(&read(record, key), none);
    cond.ty = Some(Ty::Bool);
    let mut id = Expr::new(
        span,
        ExprNode::If { cond, then_branch: lit_str(&format!("{}_{element}", prefix.unwrap_or("new")), span), else_branch: keyed },
    );
    id.ty = Some(Ty::Str);
    Some(id)
}

/// The path a model's own `to_partial_path` writes out.
fn written_path(model: &Kind) -> Option<String> {
    let mut body = &model.methods.iter().find(|m| m.name.as_str() == "to_partial_path")?.body;
    while let ExprNode::Seq { exprs } = &*body.node {
        let [only] = exprs.as_slice() else { return None };
        body = only;
    }
    match &*body.node {
        ExprNode::Lit { value: Literal::Str { value } } if value.contains('/') => Some(value.clone()),
        _ => None,
    }
}

pub(crate) fn untyped(e: &Expr) -> bool {
    matches!(e.ty, None | Some(Ty::Untyped | Ty::Var { .. }))
}

fn retype(e: &mut Expr, known: &Expr) {
    let same = match (&*e.node, &*known.node) {
        (ExprNode::Var { name: a, .. }, ExprNode::Var { name: b, .. }) | (ExprNode::Ivar { name: a }, ExprNode::Ivar { name: b }) => a == b,
        _ => false,
    };
    if same {
        e.ty = known.ty.clone();
        return;
    }
    e.node.for_each_child_mut(&mut |c| retype(c, known));
}

/// The arguments before the options, and the options; `None` where a splat or a key that is no Symbol hides one.
fn options(args: &[Expr]) -> Option<(&[Expr], Vec<(Symbol, Expr)>)> {
    if args.iter().any(|a| matches!(&*a.node, ExprNode::Splat { .. })) {
        return None;
    }
    let Some((last, rest)) = args.split_last() else { return Some((args, Vec::new())) };
    let ExprNode::Hash { entries, kwargs: true } = &*last.node else { return Some((args, Vec::new())) };
    let options = entries.iter().map(|(k, v)| Some((key(k)?, v.clone()))).collect::<Option<Vec<_>>>()?;
    Some((rest, options))
}

fn no_method(message: &str, span: Span) -> Expr {
    let class = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("NoMethodError")] });
    Expr::new(
        span,
        ExprNode::Send { recv: None, method: Symbol::from("raise"), args: vec![class, lit_str(message, span)], block: None, parenthesized: false },
    )
}

fn key(e: &Expr) -> Option<Symbol> {
    match &*e.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
        _ => None,
    }
}

fn literal(e: &Expr) -> Option<String> {
    match &*e.node {
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        _ => None,
    }
}

/// `e` where it is known to be a String.
fn text(e: Expr) -> Option<Expr> {
    let known = matches!(&*e.node, ExprNode::Lit { value: Literal::Str { .. } } | ExprNode::StringInterp { .. }) || matches!(e.ty, Some(Ty::Str));
    known.then_some(e)
}

fn lit_str(value: &str, span: Span) -> Expr {
    let mut e = Expr::new(span, ExprNode::Lit { value: Literal::Str { value: value.to_string() } });
    e.ty = Some(Ty::Str);
    e
}

/// Moves what `call` is given out of it, each to a local bound before it, down to the arguments of the partial it renders.
fn hoist(call: &mut Expr, binds: &mut Vec<Expr>) {
    let rendering = |e: &Expr| matches!(&*e.node, ExprNode::Send { recv: Some(r), .. }
        if matches!(&*r.node, ExprNode::Const { path } if matches!(path.first().map(|s| s.as_str()), Some("Views")) || path.last().is_some_and(|s| s.as_str() == "ViewHelpers")))
        && !matches!(&*e.node, ExprNode::Send { method, .. } if matches!(method.as_str(), "dom_id" | "html_escape"));
    let ExprNode::Send { args, .. } = &mut *call.node else { return };
    for arg in args {
        if let ExprNode::Hash { entries, kwargs: true } = &mut *arg.node {
            for (_, value) in entries {
                hoist_value(value, &rendering, binds);
            }
        } else {
            hoist_value(arg, &rendering, binds);
        }
    }
}

fn hoist_value(value: &mut Expr, rendering: &dyn Fn(&Expr) -> bool, binds: &mut Vec<Expr>) {
    if let ExprNode::Cast { value: inner, .. } = &mut *value.node {
        return hoist_value(inner, rendering, binds);
    }
    if rendering(value) {
        return hoist(value, binds);
    }
    if matches!(&*value.node, ExprNode::Lit { .. } | ExprNode::SelfRef) {
        return;
    }
    let name = Symbol::from(format!("bc_given_{}_{}", value.span.end, binds.len()));
    let mut read = Expr::new(value.span, ExprNode::Var { id: VarId(0), name: name.clone() });
    read.ty = value.ty.clone();
    let given = std::mem::replace(value, read);
    let ty = given.ty.clone();
    let mut bind = Expr::new(given.span, ExprNode::Assign { target: LValue::Var { id: VarId(0), name }, value: given });
    bind.ty = ty;
    binds.push(bind);
}

fn streams_channel(span: Span) -> Expr {
    Expr::new(span, ExprNode::Const { path: vec![Symbol::from("Turbo"), Symbol::from("StreamsChannel")] })
}

fn send(recv: Expr, method: &str, args: Vec<Expr>, span: Span) -> Expr {
    let mut e = Expr::new(span, ExprNode::Send { recv: Some(recv), method: Symbol::from(method), args, block: None, parenthesized: true });
    e.ty = Some(Ty::Nil);
    e
}

fn broadcasts(method: &str, entries: Vec<(&str, Expr)>, span: Span) -> Expr {
    let entries = entries
        .into_iter()
        .map(|(k, v)| (Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: Symbol::from(k) } }), v))
        .collect();
    let options = Expr::new(span, ExprNode::Hash { entries, kwargs: true });
    send(Expr::new(span, ExprNode::Const { path: vec![Symbol::from("Broadcasts")] }), method, vec![options], span)
}
