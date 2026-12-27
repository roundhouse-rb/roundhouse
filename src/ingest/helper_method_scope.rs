//! Two answers, may render and surely renders: which controller renders a template isn't always static (#1690).

use std::collections::BTreeSet;

use crate::App;
use crate::det::{HashMap, HashSet};
use crate::diagnostic::Diagnostic;
use crate::dialect::{Controller, ControllerBodyItem};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};

pub(crate) const EVERY_CONTROLLER: &str = "ActionController::Base";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Answer {
    Controller,
    Other,
    Both,
}

#[derive(Default)]
struct Renders {
    names: Vec<String>,
    // Not only a `render`'s: `turbo_stream.replace` and a component's option name a partial too.
    literals: HashSet<String>,
    computed_partial: bool,
    computed_template: bool,
    /// A template's or a helper's: its `render x` takes a partial, never a template.
    in_view: bool,
    settled: bool,
    /// The partials a record or a list of one name may be rendered in, by that name: `render @articles`.
    records: std::rc::Rc<HashMap<String, Vec<String>>>,
}

fn literal(e: &Expr) -> Option<&str> {
    match &*e.node {
        ExprNode::Lit { value: Literal::Str { value } } => Some(value),
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str()),
        _ => None,
    }
}

fn leaf(name: &str) -> &str {
    let last = name.rsplit('/').next().unwrap_or(name);
    last.split('.').next().unwrap_or(last).trim_start_matches('_')
}

fn spelled_name(e: &Expr) -> &str {
    match &*e.node {
        ExprNode::Ivar { name } | ExprNode::Var { name, .. } => name.as_str().trim_start_matches('@'),
        ExprNode::Send { method, args, block: None, .. } if args.is_empty() => method.as_str(),
        _ => "",
    }
}

/// `article` and `articles`, each with the partials of `Article` and of the models under it. Not a model that names its
/// own `to_partial_path`: that partial isn't read.
fn record_partials(app: &App) -> HashMap<String, Vec<String>> {
    let leaf_of = |id: &ClassId| crate::naming::snake_case(id.0.as_str().rsplit("::").next().unwrap_or(""));
    let named = |m: &crate::dialect::Model| {
        m.body.iter().any(|item| matches!(item, crate::dialect::ModelBodyItem::Method { method, .. } if method.name.as_str() == "to_partial_path"))
    };
    if app.library_classes.iter().any(|lc| lc.methods.iter().any(|m| m.name.as_str() == "to_partial_path")) || app.models.iter().any(named) {
        return HashMap::default();
    }
    let mut out: HashMap<String, Vec<String>> = HashMap::default();
    for model in &app.models {
        let mut family: Vec<&ClassId> = vec![&model.name];
        while let Some(more) = app.models.iter().find(|m| !family.contains(&&m.name) && m.parent.as_ref().is_some_and(|p| family.contains(&p))) {
            family.push(&more.name);
        }
        let partials: Vec<String> = family.into_iter().map(leaf_of).collect();
        let name = leaf_of(&model.name);
        for key in [crate::naming::pluralize_snake(&name), name] {
            out.entry(key).or_default().extend(partials.iter().cloned());
        }
    }
    out
}

impl Renders {
    /// `turbo_stream.replace @comment` and `turbo_stream.append "comments", @comment` render the record's partial.
    fn read_stream(&mut self, e: &Expr) {
        let ExprNode::Send { recv: Some(recv), args, .. } = &*e.node else { return };
        if !matches!(&*recv.node, ExprNode::Send { recv: None, method, .. } if method.as_str() == "turbo_stream") {
            return;
        }
        for arg in args {
            if let Some(partials) = self.records.get(spelled_name(arg)) {
                self.literals.extend(partials.iter().cloned());
            } else if !matches!(&*arg.node, ExprNode::Lit { .. } | ExprNode::StringInterp { .. } | ExprNode::Hash { .. })
                && !matches!(&*arg.node, ExprNode::Send { recv: None, method, .. } if method.as_str() == "dom_id")
            {
                self.computed_partial = true;
            }
        }
    }

    fn read(&mut self, e: &Expr) {
        // Not a Symbol, once settled: `params.expect(comment: …)` names no partial.
        let named = !self.settled || !matches!(&*e.node, ExprNode::Lit { value: Literal::Sym { .. } });
        if let Some(text) = literal(e).filter(|_| named) {
            self.literals.insert(leaf(text).to_string());
        }
        if self.settled {
            self.read_stream(e);
        }
        if let ExprNode::Send { method, args, .. } = &*e.node
            && method.as_str().starts_with("render")
        {
            let options = |arg: &Expr| match &*arg.node {
                ExprNode::Hash { entries, .. } => Some(entries.clone()),
                _ => None,
            };
            for (at, arg) in args.iter().enumerate() {
                match (options(arg), literal(arg)) {
                    (Some(entries), _) => {
                        for (key, value) in &entries {
                            match (literal(key), literal(value)) {
                                (Some(option @ ("partial" | "template" | "action" | "file")), Some(name)) => {
                                    if option == "partial" {
                                        self.literals.insert(leaf(name).to_string());
                                    }
                                    self.names.push(name.to_string());
                                }
                                (Some("partial"), None) => self.computed_partial = true,
                                (Some("layout"), Some(name)) => self.names.push(format!("layouts/{}", name.trim_start_matches('/').trim_start_matches("layouts/"))),
                                (Some("template" | "action" | "file"), None) => self.computed_template = true,
                                (None, _) => (self.computed_partial, self.computed_template) = (true, true),
                                _ => {}
                            }
                        }
                        if entries.iter().any(|(k, _)| literal(k) == Some("collection")) && !entries.iter().any(|(k, _)| literal(k) == Some("partial")) {
                            self.computed_partial = true;
                        }
                    }
                    (None, Some(name)) if at == 0 => self.names.push(name.to_string()),
                    (None, None) if at == 0 && let Some(partials) = self.records.get(spelled_name(arg)) => {
                        self.literals.extend(partials.iter().cloned());
                    }
                    (None, None) if at == 0 => (self.computed_partial, self.computed_template) = (true, self.computed_template || !self.in_view),
                    _ => {}
                }
            }
        }
        e.node.for_each_child(&mut |c| self.read(c));
    }
}

type May = Option<BTreeSet<usize>>;

/// In a [`Templates::settled`] answer, what renders with no controller's helpers: a mailer.
pub(crate) const OUTSIDE: usize = usize::MAX;

/// What renders a template besides a controller's own code, and which controllers wrap their pages in which layout.
struct Settled {
    concerns: HashSet<ClassId>,
    layouts: Vec<(usize, HashSet<String>, bool)>,
    mailers: HashSet<String>,
    renderers: Vec<(usize, Renders)>,
}

impl Settled {
    fn of(app: &App) -> Self {
        let resolver = crate::controller_layout::Layouts::new(&app.controllers, &app.views);
        let layouts = app
            .controllers
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let class = c.name.0.as_str();
                let names = resolver.templates_of_class(class).iter().map(|n| n.as_str().to_string()).collect();
                (i, names, resolver.undecided_in(class))
            })
            .collect();
        let named = |name: &str| app.controllers.iter().position(|c| c.name.0.as_str() == name);
        let default = named("ApplicationController").unwrap_or(OUTSIDE);
        let mut renderers: Vec<(usize, Renders)> = Vec::new();
        let mut named_class: Vec<(usize, Renders)> = Vec::new();
        // `ApplicationController.render(…)` / `.renderer.render(…)`, wherever it is written: that class's helpers.
        let mut by_class = |e: &Expr| renders_by_class(e, &mut |class, call| {
            let mut r = Renders { settled: true, ..Renders::default() };
            r.read(call);
            named_class.extend(named(class).map(|at| (at, r)));
        });
        for controller in &app.controllers {
            controller.actions().for_each(|a| by_class(&a.body));
        }
        app.library_classes.iter().flat_map(|lc| &lc.methods).for_each(|m| by_class(&m.body));
        let concern_broadcasts = app
            .library_classes
            .iter()
            .any(|lc| lc.methods.iter().map(|m| &m.body).chain(lc.calls()).any(broadcasts))
            || app.concern_model_items.values().flatten().any(|item| matches!(item, crate::dialect::ModelBodyItem::Unknown { expr, .. } if broadcasts(expr)));
        for model in &app.models {
            let mut r = Renders { settled: true, ..Renders::default() };
            let mut own = concern_broadcasts;
            for item in &model.body {
                let body = match item {
                    crate::dialect::ModelBodyItem::Method { method, .. } => &method.body,
                    crate::dialect::ModelBodyItem::Unknown { expr, .. } => expr,
                    _ => continue,
                };
                by_class(body);
                if broadcasts(body) {
                    own = true;
                    r.read(body);
                }
            }
            if own {
                // Turbo renders a broadcast's partial, the model's `to_partial_path` by default, in ApplicationController.
                r.literals.insert(crate::naming::snake_case(model.name.0.as_str().rsplit("::").next().unwrap_or("")));
                renderers.push((default, r));
            }
        }
        renderers.append(&mut named_class);
        Settled {
            concerns: app.concern_spliced_actions.values().flat_map(|m| m.values().cloned()).filter(|m| !app.helper_modules.contains(m)).collect(),
            layouts,
            mailers: crate::lower::mailer_class_side::mailer_names(app)
                .iter()
                .map(|m| m.split("::").map(crate::naming::snake_case).collect::<Vec<_>>().join("/"))
                .collect(),
            renderers,
        }
    }

    fn outside(&self, view: &str, layout: bool) -> Vec<usize> {
        let (dir, file) = view.rsplit_once('/').unwrap_or(("", view));
        let bare = view.split('.').next().unwrap_or(view);
        let mut out = Vec::new();
        if layout {
            out.extend(self.layouts.iter().filter(|(_, names, undecided)| *undecided || names.contains(bare)).map(|(i, ..)| *i));
        }
        if self.mailers.contains(dir) {
            out.push(OUTSIDE);
        }
        out.extend(self.renderers.iter().filter(|(_, r)| match file.starts_with('_') {
            true => r.computed_partial || r.literals.contains(leaf(view)),
            false => r.computed_template || r.names.iter().any(|n| names_template(n, view)),
        }).map(|(i, _)| *i));
        out
    }
}

fn broadcasts(e: &Expr) -> bool {
    let mut found = matches!(&*e.node, ExprNode::Send { method, .. } if method.as_str().starts_with("broadcast"));
    e.node.for_each_child(&mut |c| found = found || broadcasts(c));
    found
}

fn renders_by_class(e: &Expr, f: &mut impl FnMut(&str, &Expr)) {
    if let ExprNode::Send { recv: Some(recv), method, .. } = &*e.node
        && method.as_str().starts_with("render")
    {
        let mut root = recv;
        while let ExprNode::Send { recv: Some(inner), .. } = &*root.node {
            root = inner;
        }
        if let ExprNode::Const { path } = &*root.node {
            f(crate::analyze::mixin_path_id(path).0.as_str(), e);
        }
    }
    e.node.for_each_child(&mut |c| renders_by_class(c, f));
}

pub(crate) struct Templates<'a> {
    may: HashMap<&'a str, May>,
    surely: HashMap<&'a str, BTreeSet<usize>>,
}

impl<'a> Templates<'a> {
    pub(crate) fn of(app: &'a App) -> Self {
        Self::read(app, None)
    }

    /// Not [`Templates::of`] before the concerns are in their controllers: one may write the `layout`, the action or the
    /// render this reads. A template of no controller's is a mailer's or a layout's ([`OUTSIDE`]), or not in it.
    pub(crate) fn settled(app: &'a App) -> Self {
        Self::read(app, Some(Settled::of(app)))
    }

    pub(crate) fn rendering(&self, view: &str) -> Option<&BTreeSet<usize>> {
        self.may.get(view)?.as_ref()
    }

    fn read(app: &'a App, settled: Option<Settled>) -> Self {
        let controllers = &app.controllers;
        let by_name: HashMap<&ClassId, usize> = controllers.iter().enumerate().map(|(i, c)| (&c.name, i)).collect();
        let ancestors: Vec<Vec<usize>> = (0..controllers.len()).map(|i| chain(controllers, &by_name, i)).collect();
        let dirs: Vec<HashSet<String>> = ancestors
            .iter()
            .map(|chain| {
                chain
                    .iter()
                    .flat_map(|&i| std::iter::once(&controllers[i].name).chain(controllers[i].parent.as_ref()))
                    .map(crate::analyze::controller_view_prefix)
                    .collect()
            })
            .collect();
        let with_descendants = |i: usize| (0..controllers.len()).filter(|&d| ancestors[d].contains(&i)).collect::<BTreeSet<usize>>();
        let records = std::rc::Rc::new(if settled.is_some() { record_partials(app) } else { HashMap::default() });
        let start = |in_view: bool| Renders { in_view, settled: settled.is_some(), records: records.clone(), ..Renders::default() };
        let renders: Vec<Renders> = controllers.iter().map(|c| controller_renders(c, start(false))).collect();
        // Not a controller's own: a concern's or a helper's `render` runs in whichever controller has it.
        let mut anywhere = start(false);
        let mut own_lookup = false;
        for lc in &app.library_classes {
            // Not read twice: a concern's methods are each includer's own by then.
            let spliced = settled.as_ref().is_some_and(|s| s.concerns.contains(&lc.name));
            for method in &lc.methods {
                own_lookup |= matches!(method.name.as_str(), "_prefixes" | "local_prefixes" | "controller_path");
                if !spliced {
                    anywhere.in_view = settled.is_some() && app.helper_modules.contains(&lc.name);
                    anywhere.read(&method.body);
                }
            }
        }
        for controller in controllers {
            own_lookup |= controller.actions().map(|a| &a.name).chain(controller.class_methods().map(|m| &m.name)).any(|name| {
                matches!(name.as_str(), "_prefixes" | "local_prefixes" | "controller_path")
            });
        }
        let routed: HashSet<(ClassId, Symbol)> =
            crate::lower::routes::flatten_routes_reachable(app).into_iter().map(|r| (r.controller, r.action)).collect();

        let pages: HashSet<(&str, &str)> = app.views.iter().map(|v| (v.name.as_str(), v.format.as_str())).collect();
        // Rails looks under a controller's own directory first: a parent's template isn't reached past one there.
        let shadowed = |i: usize, dir: &str, view: &crate::dialect::View| {
            let file = view.name.as_str().rsplit('/').next().unwrap_or("");
            ancestors[i]
                .iter()
                .map(|&a| crate::analyze::controller_view_prefix(&controllers[a].name))
                .take_while(|nearer| nearer != dir)
                .any(|nearer| pages.contains(&(format!("{nearer}/{file}").as_str(), view.format.as_str())))
        };

        let mut may: HashMap<&str, May> = HashMap::default();
        let mut surely: HashMap<&str, BTreeSet<usize>> = HashMap::default();
        for view in &app.views {
            let name = view.name.as_str();
            let (dir, file) = name.rsplit_once('/').unwrap_or(("", name));
            let partial = file.starts_with('_');
            let mut found: BTreeSet<usize> = BTreeSet::new();
            if !partial {
                found.extend((0..controllers.len()).filter(|&i| {
                    dirs[i].contains(dir)
                        && (settled.is_none() || !shadowed(i, dir, view) && (gem_parent(controllers, &by_name, &ancestors[i]) || ancestors[i].iter().any(|&c| {
                            let (r, action) = (&renders[c], leaf(name));
                            r.computed_template
                                || r.names.iter().any(|n| !n.contains('/') && leaf(n) == action)
                                || controllers[c].actions().any(|a| a.name.as_str() == action)
                                || routed.contains(&(controllers[c].name.clone(), Symbol::from(action)))
                        })))
                }));
                let action = Symbol::from(file.split('.').next().unwrap_or(file));
                surely.entry(name).or_default().extend((0..controllers.len()).filter(|&i| {
                    let c = &controllers[i];
                    crate::analyze::controller_view_prefix(&c.name) == dir
                        && (c.actions().any(|a| a.name == action) || routed.contains(&(c.name.clone(), action.clone())))
                }));
            }
            for (i, r) in renders.iter().enumerate() {
                let named = if partial { r.literals.contains(leaf(name)) } else { r.names.iter().any(|n| names_template(n, name)) };
                if named || (if partial { r.computed_partial } else { r.computed_template }) {
                    found.extend(with_descendants(i));
                }
            }
            let layout = !partial && dir.split('/').next() == Some("layouts");
            if let Some(settled) = &settled {
                found.extend(settled.outside(name, layout));
                if layout && found.is_empty() {
                    found.insert(OUTSIDE);
                }
            }
            let any = own_lookup
                || (layout && settled.is_none())
                || (if partial {
                    anywhere.computed_partial || anywhere.literals.contains(leaf(name))
                } else {
                    anywhere.computed_template || anywhere.names.iter().any(|n| names_template(n, name))
                });
            may.insert(name, (!any).then_some(found));
        }

        let views: Vec<(&str, Renders)> = app
            .views
            .iter()
            .map(|view| {
                let mut r = start(settled.is_some());
                r.read(&view.body);
                (view.name.as_str(), r)
            })
            .collect();
        let mut wide: Vec<(&str, &str)> = Vec::new();
        let mut named: Vec<(&str, &str)> = Vec::new();
        for (from, r) in &views {
            for view in &app.views {
                let to = view.name.as_str();
                let (dir, file) = to.rsplit_once('/').unwrap_or(("", to));
                let reached = if file.starts_with('_') {
                    r.computed_partial || r.literals.contains(leaf(to))
                } else {
                    r.computed_template || r.names.iter().any(|n| names_template(n, to))
                };
                if reached && *from != to {
                    wide.push((from, to));
                    let from_dir = from.rsplit_once('/').map_or("", |(d, _)| d);
                    if file.starts_with('_')
                        && r.names.iter().any(|n| leaf(n) == leaf(to) && n.rsplit_once('/').map_or(from_dir, |(d, _)| d) == dir)
                    {
                        named.push((from, to));
                    }
                }
            }
        }
        loop {
            let mut changed = false;
            for (from, to) in &wide {
                let source = may[from].clone();
                let target = may.get_mut(to).expect("every template has an entry");
                match (source, target) {
                    (_, None) => {}
                    (None, target) => {
                        *target = None;
                        changed = true;
                    }
                    (Some(source), Some(target)) => {
                        let before = target.len();
                        target.extend(source);
                        changed |= target.len() != before;
                    }
                }
            }
            for (from, to) in &named {
                let source = surely.get(from).cloned().unwrap_or_default();
                let target = surely.entry(to).or_default();
                let before = target.len();
                target.extend(source);
                changed |= target.len() != before;
            }
            if !changed {
                break;
            }
        }
        Templates { may, surely }
    }

    pub(crate) fn answer(&self, view: &str, exposing: &Exposing) -> Answer {
        let Some(have) = &exposing.0 else { return Answer::Controller };
        let Some(Some(may)) = self.may.get(view) else { return Answer::Controller };
        // Not `Other`: a mailer's template, or one looked up another way, has no known controller.
        if may.is_empty() {
            return Answer::Controller;
        }
        if may.is_disjoint(have) {
            return Answer::Other;
        }
        let without = |i: &usize| !have.contains(i);
        if self.surely.get(view).is_some_and(|c| c.iter().any(without)) { Answer::Both } else { Answer::Controller }
    }

}

pub(crate) struct Exposing(Option<BTreeSet<usize>>);

impl Exposing {
    /// `None` where it isn't known which controllers have the declaring module.
    pub(crate) fn controllers(&self) -> Option<&BTreeSet<usize>> {
        self.0.as_ref()
    }

    pub(crate) fn is_partial(&self, app: &App) -> bool {
        self.0.as_ref().is_some_and(|have| have.len() < app.controllers.len())
    }

    pub(crate) fn of(app: &App, name: &Symbol) -> Self {
        let Some(owners) = app.helper_method_declarers.get(name) else { return Exposing(None) };
        let controllers = &app.controllers;
        let by_name: HashMap<&ClassId, usize> = controllers.iter().enumerate().map(|(i, c)| (&c.name, i)).collect();
        let modules: HashSet<&str> = app.library_classes.iter().filter(|lc| lc.is_module).map(|lc| lc.name.0.as_str()).collect();
        // Not the whole path: an `include` may still be spelled as the source wrote it.
        let last = |id: &ClassId| Symbol::from(id.0.as_str().rsplit("::").next().unwrap_or(""));
        let mut includes: HashMap<Symbol, HashSet<Symbol>> = HashMap::default();
        for lc in &app.library_classes {
            includes.entry(last(&lc.name)).or_default().extend(lc.includes.iter().map(last));
        }
        for (module, items) in &app.concern_model_items {
            for item in items {
                if let crate::dialect::ModelBodyItem::Unknown { expr, .. } = item {
                    includes.entry(last(module)).or_default().extend(included_names(expr).iter().map(last));
                }
            }
        }
        let mut reached: HashSet<Symbol> = HashSet::default();
        let mut have = BTreeSet::new();
        for i in 0..controllers.len() {
            let mut mixed: HashSet<Symbol> = HashSet::default();
            let mut pending: Vec<Symbol> = Vec::new();
            for &c in &chain(controllers, &by_name, i) {
                let controller = &controllers[c];
                if owners.contains(&controller.name) {
                    have.insert(i);
                }
                pending.extend(controller.parent.as_ref().map(last));
                for item in &controller.body {
                    if let ControllerBodyItem::Unknown { expr, .. } = item {
                        pending.extend(included_names(expr).iter().map(last));
                    }
                }
            }
            while let Some(module) = pending.pop() {
                if mixed.insert(module.clone()) {
                    pending.extend(includes.get(&module).into_iter().flatten().cloned());
                }
            }
            if owners.iter().any(|owner| !by_name.contains_key(owner) && mixed.contains(&last(owner))) {
                have.insert(i);
            }
            reached.extend(mixed);
        }
        // Not `have`: an initializer or a load hook may mix a module no controller includes into any.
        let known = owners.iter().all(|owner| {
            owner.0.as_str() != EVERY_CONTROLLER
                && (by_name.contains_key(owner) || (modules.contains(owner.0.as_str()) && reached.contains(&last(owner))))
                && !app.module_mixins.iter().any(|mixin| last(&ClassId(mixin.module.clone())) == last(owner))
        });
        Exposing(known.then_some(have))
    }
}

pub(crate) fn included_names(expr: &Expr) -> Vec<ClassId> {
    match &*expr.node {
        ExprNode::Send { method, args, .. } if matches!(method.as_str(), "include" | "prepend" | "extend") => args
            .iter()
            .filter_map(|arg| match &*arg.node {
                ExprNode::Const { path } => Some(crate::analyze::mixin_path_id(path)),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

pub(super) fn chain(controllers: &[Controller], by_name: &HashMap<&ClassId, usize>, from: usize) -> Vec<usize> {
    let mut out = vec![from];
    while let Some(&next) = controllers[out[out.len() - 1]].parent.as_ref().and_then(|p| by_name.get(p)) {
        if out.contains(&next) {
            break;
        }
        out.push(next);
    }
    out
}

/// Whether the chain ends at a class the app doesn't have, a gem's controller, whose actions and parent aren't read.
pub(super) fn gem_parent(controllers: &[Controller], by_name: &HashMap<&ClassId, usize>, chain: &[usize]) -> bool {
    controllers[chain[chain.len() - 1]].parent.as_ref().is_some_and(|p| {
        !by_name.contains_key(p) && !crate::controller_layout::RAILS_BASES.contains(&p.0.as_str().trim_start_matches("::"))
    })
}

fn controller_renders(controller: &Controller, mut out: Renders) -> Renders {
    for item in &controller.body {
        match item {
            ControllerBodyItem::Action { action, .. } => out.read(&action.body),
            ControllerBodyItem::ClassMethod { method, .. } => out.read(&method.body),
            ControllerBodyItem::Unknown { expr, .. } => out.read(expr),
            _ => {}
        }
    }
    out
}

fn names_template(name: &str, view: &str) -> bool {
    let name = name.trim_start_matches('/');
    fn bare(s: &str) -> (&str, &str) {
        let (dir, file) = s.rsplit_once('/').unwrap_or(("", s));
        (dir, file.split('.').next().unwrap_or(file))
    }
    name.contains('/') && bare(name) == bare(view)
}

// Not in `analyze::diagnostics`: a lowering's own calls and symbols hide it there.
pub(super) fn report(app: &App) {
    for d in out_of_reach(app).into_iter().chain(time_tags(app)) {
        super::prism::push(d);
    }
}

pub(super) fn demote_unreachable(app: &App, view: &Symbol, d: &mut Diagnostic) {
    if app.unreachable_views.contains(view) {
        d.severity = crate::diagnostic::Severity::Warning;
    }
}

fn time_tags(app: &App) -> Vec<Diagnostic> {
    fn visit(e: &Expr, answer: Answer, out: &mut Vec<Diagnostic>) {
        if !e.span.is_synthetic()
            && let Some(lowered) = super::time_tag::lowering(e)
        {
            let reason = match (answer, lowered) {
                (Answer::Both, _) => "a controller's `helper_method :time_tag` answers it in some of the requests that render this template, and ActionView's in the others",
                (_, Err(reason)) => reason,
                (_, Ok(_)) => return,
            };
            out.push(Diagnostic::unsupported(e.span, None, "time_tag", reason));
        }
        e.node.for_each_child(&mut |c| visit(c, answer, out));
    }
    let mut out = Vec::new();
    for (view, answer) in app.views.iter().zip(super::time_tag::answers(app).unwrap_or_default()) {
        if answer != Answer::Controller {
            let mut found = Vec::new();
            visit(&view.body, answer, &mut found);
            found.iter_mut().for_each(|d| demote_unreachable(app, &view.name, d));
            out.append(&mut found);
        }
    }
    out
}

fn out_of_reach(app: &App) -> Vec<Diagnostic> {
    const ELSEWHERE: &[&str] =
        &["time_tag", "current_page?", "pluralize", "content_tag", "simple_format", "turbo_refresh_method_tag", "turbo_refresh_scroll_tag"];
    let names: HashSet<&Symbol> = app
        .helper_method_declarers
        .keys()
        // Not Action View's own names: a template the controller's does not reach has those still.
        .filter(|name| !ELSEWHERE.contains(&name.as_str()) && !crate::analyze::VIEW_HELPERS.contains(&name.as_str()))
        .filter(|name| app.helper_method_index.get(*name).is_none_or(|owner| app.controllers.iter().any(|c| c.name == *owner)))
        .filter(|name| !app.library_classes.iter().any(|lc| app.helper_modules.contains(&lc.name) && lc.methods.iter().any(|m| m.name == **name)))
        .collect();
    if names.is_empty() {
        return Vec::new();
    }
    fn calls<'a>(e: &'a Expr, names: &HashSet<&Symbol>, out: &mut Vec<&'a Expr>) {
        if let ExprNode::Send { recv: None, method, .. } = &*e.node
            && names.contains(method)
            && !e.span.is_synthetic()
        {
            out.push(e);
        }
        e.node.for_each_child(&mut |c| calls(c, names, out));
    }
    // Not refused where the name is spelled: a `render`'s local, or a `respond_to?(:name)`, may answer it.
    fn spelled(e: &Expr, out: &mut HashSet<Symbol>) {
        if let ExprNode::Lit { value: Literal::Sym { value } } = &*e.node {
            out.insert(value.clone());
        }
        e.node.for_each_child(&mut |c| spelled(c, out));
    }
    let mut templates: Option<Templates> = None;
    let mut exposing: HashMap<&Symbol, Exposing> = HashMap::default();
    let mut handed: Option<HashSet<Symbol>> = None;
    let mut out = Vec::new();
    for view in &app.views {
        let mut found = Vec::new();
        calls(&view.body, &names, &mut found);
        for call in found {
            let ExprNode::Send { method, .. } = &*call.node else { continue };
            let exposing = exposing.entry(method).or_insert_with(|| Exposing::of(app, method));
            if !exposing.is_partial(app) {
                continue;
            }
            let templates = &*templates.get_or_insert_with(|| Templates::of(app));
            if templates.answer(view.name.as_str(), exposing) != Answer::Other
                || view.locals.fields.contains_key(method)
                || view.strict_locals.iter().flatten().any(|p| p.name == *method)
            {
                continue;
            }
            let handed = handed.get_or_insert_with(|| {
                let mut out = HashSet::default();
                for view in &app.views {
                    spelled(&view.body, &mut out);
                }
                for controller in &app.controllers {
                    for action in controller.actions() {
                        spelled(&action.body, &mut out);
                    }
                }
                for lc in &app.library_classes {
                    for method in &lc.methods {
                        spelled(&method.body, &mut out);
                    }
                }
                out
            });
            if handed.contains(method) {
                continue;
            }
            let owners: Vec<String> = app.helper_method_declarers.get(method).into_iter().flatten().map(|c| format!("`{}`", c.0.as_str())).collect();
            let mut d = Diagnostic::unsupported(
                call.span,
                None,
                method.as_str(),
                format!("it is a `helper_method` of {}, and no controller that renders this template has it: Rails doesn't call it here", owners.join(", ")),
            );
            demote_unreachable(app, &view.name, &mut d);
            out.push(d);
        }
    }
    out
}
