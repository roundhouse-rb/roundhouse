//! Whose method a bare call of an Action View helper's name runs, where the app may define one of its own: decided here,
//! once, for each template and each `app/helpers` method. The app's own is marked [`APP_HELPER_CALL`], and every later
//! reader of the name leaves a marked call to the app.
//!
//! A view's class has, ahead of Action View's helpers, its controller's `helper_method`s and every `app/helpers` module
//! (with what each includes and prepends). So the answer is one of the controllers that render the template, or that call
//! the helper method from one: where they don't agree, or it isn't known which they are, the call is refused.

use std::collections::BTreeSet;

use super::helper_method_scope::{EVERY_CONTROLLER, Exposing, OUTSIDE, Templates, chain, demote_unreachable, gem_parent, included_names};
use crate::App;
use crate::det::{HashMap, HashSet};
use crate::diagnostic::Diagnostic;
use crate::dialect::{ControllerBodyItem, LibraryClass, MethodDef, MethodReceiver};
use crate::expr::{APP_HELPER_CALL, Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};

const NAMES: &[&str] = &["current_page?", "stylesheet_link_tag"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Owner {
    ActionView,
    Helper,
    Controller,
    Unread(&'static str),
}

const UNREAD_BODY: &str = "an app/helpers module defines it other than with a `def` (`define_method`, `delegate`), which a template's call doesn't reach here";
const PREPENDED: &str = "an app/helpers module defines it and so does a module it prepends, which is not modeled";
const HELPER_CALL: &str = "a controller's `helper` call gives its templates one, which is not modeled";
const UNKNOWN_CONTROLLERS: &str = "a module declares it a `helper_method`, and which controllers include that module is not known";
const BOTH_DEFINE: &str = "an app/helpers module and a controller's `helper_method` both define it, and these templates take the module's";
const SOME_REQUESTS: &str = "the app's own answers it in some of the requests that run this call, and Action View's (or another of the app's) in the others";
const NO_RENDERER: &str = "some controllers have one of their own, and which controller renders this template is not known";
const BESIDE_CONTROLLERS: &str = "a controller's `helper_method` has the name too, and a helper method's call of Action View's own is not modeled beside it";

/// Marks the calls the app answers, refuses the ones nothing tells the answer of, and lowers what is left of `current_page?`.
pub(super) fn settle(app: &mut App) {
    for name in NAMES {
        settle_name(app, &Symbol::from(*name));
    }
    super::current_page::lower_current_page(app);
}

fn settle_name(app: &mut App, name: &Symbol) {
    let helpers = HelperModules::of(app);
    let called = |m: &MethodDef| bodies(m).any(|e| calls(e, name));
    let views: Vec<bool> = app.views.iter().map(|v| calls(&v.body, name)).collect();
    let methods: Vec<(usize, usize)> = app
        .library_classes
        .iter()
        .enumerate()
        .filter(|(_, lc)| helpers.closure.contains(&lc.name))
        .flat_map(|(at, lc)| lc.methods.iter().enumerate().filter(|(_, m)| called(m)).map(move |(m, _)| (at, m)))
        .collect();
    if methods.is_empty() && !views.contains(&true) {
        return;
    }
    let overrides = Overrides::of(app, name, &helpers);
    let mut found: Vec<Diagnostic> = Vec::new();
    let mut view_marks: Vec<usize> = Vec::new();
    for (at, _) in views.iter().enumerate().filter(|(_, called)| **called) {
        let view = &app.views[at];
        match overrides.as_ref().map_or(Ok(Owner::ActionView), |o| o.in_template(view.name.as_str())) {
            Ok(Owner::ActionView) => {}
            Ok(_) => view_marks.push(at),
            Err(reason) => {
                view_marks.push(at);
                let mut refused = Vec::new();
                refuse(&view.body, name, reason, &mut refused);
                refused.iter_mut().for_each(|d| demote_unreachable(app, &view.name, d));
                found.append(&mut refused);
            }
        }
    }
    let mut method_marks: Vec<(usize, usize)> = Vec::new();
    for (at, m) in methods {
        let (lc, method) = (&app.library_classes[at], &app.library_classes[at].methods[m]);
        let owner = match (on_instances(app, lc, method), &overrides) {
            (false, _) => Ok(if class_side_has(app, &lc.name, name) { Owner::Helper } else { Owner::ActionView }),
            (true, None) => Ok(Owner::ActionView),
            (true, Some(overrides)) => overrides.in_helper(&helpers, method),
        };
        match owner {
            Ok(Owner::ActionView) => {}
            Ok(_) => method_marks.push((at, m)),
            Err(reason) => {
                method_marks.push((at, m));
                bodies(method).for_each(|e| refuse(e, name, reason, &mut found));
            }
        }
    }
    drop(overrides);
    found.into_iter().for_each(super::prism::push);
    for at in view_marks {
        mark(&mut app.views[at].body, name);
    }
    for (at, m) in method_marks {
        let method = &mut app.library_classes[at].methods[m];
        method.params.iter_mut().filter_map(|p| p.default.as_mut()).for_each(|e| mark(e, name));
        mark(&mut method.body, name);
    }
}

fn bodies(m: &MethodDef) -> impl Iterator<Item = &Expr> {
    m.params.iter().filter_map(|p| p.default.as_ref()).chain(std::iter::once(&m.body))
}

fn is_call(e: &Expr, name: &Symbol) -> bool {
    matches!(&*e.node, ExprNode::Send { recv: None, method, .. } if method == name)
}

fn calls(e: &Expr, name: &Symbol) -> bool {
    let mut found = is_call(e, name);
    e.node.for_each_child(&mut |c| found = found || calls(c, name));
    found
}

fn mark(e: &mut Expr, name: &Symbol) {
    if is_call(e, name) {
        e.decisions |= APP_HELPER_CALL;
    }
    e.node.for_each_child_mut(&mut |c| mark(c, name));
}

fn refuse(e: &Expr, name: &Symbol, reason: &str, out: &mut Vec<Diagnostic>) {
    if is_call(e, name) && !e.span.is_synthetic() {
        out.push(Diagnostic::unsupported(e.span, None, name.as_str(), reason));
    }
    e.node.for_each_child(&mut |c| refuse(c, name, reason, out));
}

/// The `app/helpers` modules and the app's modules they include or prepend, each found by the name written.
pub(crate) struct HelperModules {
    closure: BTreeSet<ClassId>,
    prepended: BTreeSet<ClassId>,
}

impl HelperModules {
    fn of(app: &App) -> Self {
        let mut closure: BTreeSet<ClassId> = BTreeSet::new();
        let mut prepended = BTreeSet::new();
        let mut pending: Vec<ClassId> = app.helper_modules.iter().cloned().collect();
        while let Some(id) = pending.pop() {
            if !closure.insert(id.clone()) {
                continue;
            }
            for lc in app.library_classes.iter().filter(|lc| lc.name == id) {
                for (module, before) in mixed_in(&app.library_classes, lc) {
                    if before {
                        prepended.insert(module.clone());
                    }
                    pending.push(module);
                }
            }
        }
        HelperModules { closure, prepended }
    }
}

/// Enters the methods of a helper module and of what it mixes in, each after those Ruby finds it ahead of.
pub(super) fn index_methods(app: &mut App, helper: &LibraryClass) {
    fn supers(e: &Expr) -> bool {
        let mut found = matches!(&*e.node, ExprNode::Super { .. });
        e.node.for_each_child(&mut |c| found = found || supers(c));
        found
    }
    fn walk(classes: &[LibraryClass], lc: &LibraryClass, seen: &mut Vec<ClassId>, out: &mut Vec<(Symbol, ClassId)>) {
        if seen.contains(&lc.name) {
            return;
        }
        seen.push(lc.name.clone());
        let mixed = mixed_in(classes, lc);
        let mut enter = |before: bool, out: &mut Vec<(Symbol, ClassId)>| {
            for (module, _) in mixed.iter().filter(|(_, prepended)| *prepended == before) {
                if let Some(target) = classes.iter().find(|c| c.name == *module) {
                    // Not a prepended method that goes on to the helper's own: a module function has no `super`.
                    let at = out.len();
                    walk(classes, target, seen, out);
                    let entered = out.split_off(at);
                    out.extend(entered.into_iter().filter(|(name, _)| !before || !target.methods.iter().any(|m| m.name == *name && supers(&m.body))));
                }
            }
        };
        enter(false, out);
        out.extend(lc.methods.iter().map(|m| (m.name.clone(), lc.name.clone())));
        enter(true, out);
    }
    let mut found = Vec::new();
    walk(&app.library_classes, helper, &mut Vec::new(), &mut found);
    app.helper_method_index.extend(found);
}

/// The app's modules `lc` includes (`false`) and prepends (`true`), in the order written.
pub(super) fn mixed_in(classes: &[LibraryClass], lc: &LibraryClass) -> Vec<(ClassId, bool)> {
    let resolve = |id: &ClassId| resolve(classes, &lc.name, id);
    // `include A, B` puts A ahead of B, where a later `include` goes ahead of the ones above it.
    let mut written: Vec<&ClassId> = Vec::new();
    let mut at = 0;
    while at < lc.includes.len() {
        let span = lc.include_spans.get(at);
        let same = 1 + (at + 1..lc.includes.len()).take_while(|&i| span.is_some() && lc.include_spans.get(i) == span).count();
        written.extend(lc.includes[at..at + same].iter().rev());
        at += same;
    }
    let included = written.into_iter().filter_map(|id| Some((resolve(id)?, false)));
    let prepended = lc.calls().filter(|e| is_mixin(e, "prepend")).flat_map(included_names);
    included.chain(prepended.filter_map(|id| Some((resolve(&id)?, true)))).collect()
}

pub(crate) fn is_mixin(e: &Expr, word: &str) -> bool {
    matches!(&*e.node, ExprNode::Send { recv, method, .. }
        if method.as_str() == word && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)))
}

pub(crate) fn resolve(classes: &[LibraryClass], owner: &ClassId, written: &ClassId) -> Option<ClassId> {
    let name = written.0.as_str();
    let mut scope = (!name.starts_with("::")).then(|| owner.0.as_str());
    let name = name.trim_start_matches("::");
    loop {
        let candidate = scope.map_or_else(|| name.to_string(), |s| format!("{s}::{name}"));
        if let Some(lc) = classes.iter().find(|lc| lc.name.0.as_str() == candidate) {
            return Some(lc.name.clone());
        }
        scope = scope?.rsplit_once("::").map(|(outer, _)| outer);
    }
}

/// Whether an instance of `lc`'s includer has the method: not a `def self.x`, though a module that extends itself
/// (`extend self`, `module_function`) keeps only the class-side one.
fn on_instances(app: &App, lc: &LibraryClass, m: &MethodDef) -> bool {
    if m.receiver == MethodReceiver::Instance {
        return true;
    }
    let file = if m.name_span.is_synthetic() { lc.parent_span.file } else { m.name_span.file };
    let Some(text) = (file.0 as usize).checked_sub(1).and_then(|i| app.sources.get(i)).map(|s| s.text.as_str()) else { return false };
    let singleton = text.get(..m.name_span.start as usize).is_some_and(|before| before.trim_end().ends_with('.'));
    !singleton && (text.contains("extend self") || text.contains("module_function"))
}

struct Overrides<'a> {
    app: &'a App,
    name: &'a Symbol,
    module: Owner,
    owners: Vec<Owner>,
    outside: Owner,
    /// The controllers a page may be rendered by: not an API one, which has no helpers.
    pages: BTreeSet<usize>,
    templates: std::cell::OnceCell<Templates<'a>>,
    callers: std::cell::OnceCell<HashMap<Symbol, Option<BTreeSet<usize>>>>,
}

impl<'a> Overrides<'a> {
    /// `None` where the app has no method of the name, so every call is Action View's.
    fn of(app: &'a App, name: &'a Symbol, helpers: &HelperModules) -> Option<Self> {
        let module = helper_owner(app, name, helpers);
        let controllers = &app.controllers;
        let by_name: HashMap<&ClassId, usize> = controllers.iter().enumerate().map(|(i, c)| (&c.name, i)).collect();
        let chains: Vec<Vec<usize>> = (0..controllers.len()).map(|i| chain(controllers, &by_name, i)).collect();
        let declared = app.helper_method_declarers.get(name);
        let given: Vec<bool> = controllers.iter().map(|c| c.body.iter().any(|item| gives_helper(app, item, name, helpers))).collect();
        if module == Owner::ActionView && declared.is_none() && !given.contains(&true) {
            return None;
        }
        let everywhere = declared.is_some_and(|d| d.iter().any(|c| c.0.as_str() == EVERY_CONTROLLER));
        let exposing = Exposing::of(app, name);
        let base = by_name.get(&ClassId(Symbol::from("ApplicationController"))).copied();
        let owners = (0..controllers.len())
            .map(|i| {
                // A gem's controller descends from the app's `ApplicationController` by default.
                let root = base.filter(|_| gem_parent(controllers, &by_name, &chains[i]));
                let has = |set: &BTreeSet<usize>| set.contains(&i) || root.is_some_and(|r| set.contains(&r));
                if everywhere || exposing.controllers().is_some_and(has) {
                    Owner::Controller
                } else if declared.is_some() && exposing.controllers().is_none() {
                    Owner::Unread(UNKNOWN_CONTROLLERS)
                } else if chains[i].iter().copied().chain(root).any(|c| given[c]) {
                    Owner::Unread(HELPER_CALL)
                } else if module == Owner::Helper && declared.is_some() {
                    Owner::Unread(BOTH_DEFINE)
                } else {
                    module
                }
            })
            .collect();
        let is_api = |i: &usize| {
            chains[*i].last().and_then(|&c| controllers[c].parent.as_ref()).is_some_and(|p| {
                matches!(p.0.as_str().trim_start_matches("::"), "ActionController::API" | "ActionController::Metal")
            })
        };
        // Not every app helper: a mailer's templates have only the modules it names.
        let outside = if module == Owner::ActionView { module } else { in_mailers(app, module) };
        Some(Overrides {
            app,
            name,
            module,
            owners,
            outside,
            pages: (0..controllers.len()).filter(|i| !is_api(i)).collect(),
            templates: Default::default(),
            callers: Default::default(),
        })
    }

    fn templates(&self) -> &Templates<'a> {
        self.templates.get_or_init(|| Templates::settled(self.app))
    }

    fn agreed(&self, controllers: &BTreeSet<usize>) -> Result<Owner, &'static str> {
        let mut owners = controllers.iter().map(|&i| if i == OUTSIDE { self.outside } else { self.owners[i] });
        let first = owners.next().unwrap_or(self.module);
        match first {
            _ if owners.any(|o| o != first) => Err(SOME_REQUESTS),
            Owner::Unread(reason) => Err(reason),
            owner => Ok(owner),
        }
    }

    fn in_template(&self, view: &str) -> Result<Owner, &'static str> {
        match self.templates().rendering(view) {
            Some(controllers) if controllers.is_empty() => self.agreed(&self.pages).map_err(|_| NO_RENDERER),
            Some(controllers) => self.agreed(controllers),
            None => self.agreed(&self.pages),
        }
    }

    fn in_helper(&self, helpers: &HelperModules, method: &MethodDef) -> Result<Owner, &'static str> {
        let callers = self.callers.get_or_init(|| callers(self.app, helpers, self.templates()));
        let owner = match callers.get(&method.name).and_then(|c| c.as_ref()) {
            Some(controllers) => self.agreed(controllers),
            None => self.agreed(&self.pages),
        }?;
        let declared = self.app.helper_method_declarers.contains_key(self.name);
        if owner == Owner::ActionView && declared && self.name.as_str() == "current_page?" { Err(BESIDE_CONTROLLERS) } else { Ok(owner) }
    }
}

/// Whether the module itself answers the name: a `def self.x`'s bare call runs on the module, not on a view.
fn class_side_has(app: &App, module: &ClassId, name: &Symbol) -> bool {
    app.library_classes.iter().filter(|lc| lc.name == *module).any(|lc| {
        let extended = lc.calls().filter(|e| is_mixin(e, "extend")).flat_map(included_names);
        lc.methods.iter().any(|m| m.name == *name && m.receiver == MethodReceiver::Class)
            || {
                let mut pending: Vec<ClassId> = extended.filter_map(|id| resolve(&app.library_classes, &lc.name, &id)).collect();
                let mut seen = BTreeSet::new();
                let mut found = false;
                while let Some(id) = pending.pop().filter(|_| !found) {
                    if !seen.insert(id.0.as_str().to_string()) {
                        continue;
                    }
                    for m in app.library_classes.iter().filter(|m| m.name == id) {
                        found |= defines(app, m, name);
                        pending.extend(mixed_in(&app.library_classes, m).into_iter().map(|(module, _)| module));
                    }
                }
                found
            }
    })
}

fn defines(app: &App, lc: &LibraryClass, name: &Symbol) -> bool {
    lc.methods.iter().any(|m| m.name == *name && on_instances(app, lc, m))
}

/// What the `app/helpers` modules answer the name with.
fn helper_owner(app: &App, name: &Symbol, helpers: &HelperModules) -> Owner {
    let definers: Vec<&LibraryClass> =
        app.library_classes.iter().filter(|lc| helpers.closure.contains(&lc.name) && defines(app, lc, name)).collect();
    let named = named_in_bodies(app, name);
    let unread = named.iter().any(|(module, helper)| (*helper || helpers.closure.contains(module)) && !definers.iter().any(|lc| lc.name == *module));
    if unread {
        return Owner::Unread(UNREAD_BODY);
    }
    if definers.is_empty() {
        return Owner::ActionView;
    }
    if definers.len() > 1 && definers.iter().any(|lc| helpers.prepended.contains(&lc.name)) {
        return Owner::Unread(PREPENDED);
    }
    match app.helper_method_index.get(name) {
        Some(owner) if definers.iter().any(|lc| lc.name == *owner) || app.controllers.iter().any(|c| c.name == *owner) => Owner::Helper,
        _ => Owner::Unread(UNREAD_BODY),
    }
}

/// The modules whose body names the method in a statement that is no `def`, and whether each is an `app/helpers` one.
/// Read from the source: a module that has only such a statement is no library class.
fn named_in_bodies(app: &App, name: &Symbol) -> Vec<(ClassId, bool)> {
    let word = name.as_str();
    let mut out = Vec::new();
    for file in app.sources.iter().filter(|f| f.path.ends_with(".rb") && f.text.contains(word)) {
        let helper = file.path.contains("/helpers/") && file.path.ends_with("_helper.rb");
        let result = super::prism::parse_silent(file.text.as_bytes());
        for (scope, module) in super::util::find_all_module_declarations_with_scope(&result.node()) {
            let (Some(path), Some(body)) = (super::util::module_name_path(&module), module.body()) else { continue };
            let names_it = super::util::flatten_statements(body).iter().any(|stmt| {
                let Some(call) = stmt.as_call_node() else { return false };
                let read = matches!(
                    call.name().as_slice(),
                    b"private" | b"protected" | b"public" | b"module_function" | b"private_class_method" | b"public_class_method" | b"helper_method" | b"alias_method" | b"included" | b"class_methods"
                );
                !read && mentions_word(std::str::from_utf8(stmt.location().as_slice()).unwrap_or(""), word)
            });
            if names_it {
                out.push((ClassId(Symbol::from(scope.iter().chain(&path).cloned().collect::<Vec<_>>().join("::"))), helper));
            }
        }
    }
    out
}

fn mentions_word(text: &str, word: &str) -> bool {
    let part = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(word).any(|(at, _)| {
        !text[..at].ends_with(part) && !text[at + word.len()..].starts_with(|c: char| part(c) || c == '?' || c == '!')
    })
}

/// `helper SomeModule` / `helper do … end` in a controller, giving its templates a method of the name.
fn gives_helper(app: &App, item: &ControllerBodyItem, name: &Symbol, helpers: &HelperModules) -> bool {
    let ControllerBodyItem::Unknown { expr, .. } = item else { return false };
    let ExprNode::Send { recv: None, method, args, block, .. } = &*expr.node else { return false };
    if method.as_str() != "helper" {
        return false;
    }
    fn holds(e: &Expr, name: &Symbol) -> bool {
        let mut found = e.nested_def().is_some_and(|m| m.name == *name);
        e.node.for_each_child(&mut |c| found = found || holds(c, name));
        found
    }
    let mut pending: Vec<ClassId> = args
        .iter()
        .filter_map(|arg| match &*arg.node {
            ExprNode::Const { path } => Some(crate::analyze::mixin_path_id(path)),
            _ => None,
        })
        .collect();
    let mut seen = HashSet::default();
    while let Some(id) = pending.pop() {
        if helpers.closure.contains(&id) || !seen.insert(id.clone()) {
            continue;
        }
        for lc in app.library_classes.iter().filter(|lc| lc.name == id) {
            if defines(app, lc, name) {
                return true;
            }
            pending.extend(mixed_in(&app.library_classes, lc).into_iter().map(|(module, _)| module));
        }
    }
    block.as_ref().is_some_and(|b| holds(b, name))
}

fn in_mailers(app: &App, module: Owner) -> Owner {
    let names = crate::lower::mailer_class_side::mailer_names(app);
    let mailers: Vec<&LibraryClass> = app.library_classes.iter().filter(|lc| names.contains(lc.name.0.as_str())).collect();
    let parent = |lc: &LibraryClass| mailers.iter().find(|m| lc.parent.as_ref() == Some(&m.name)).copied();
    // Not a base class: its mailers' templates are the ones rendered.
    let mut have = mailers.iter().filter(|lc| !mailers.iter().any(|m| m.parent.as_ref() == Some(&lc.name))).map(|lc| {
        let mut at = Some(*lc);
        for _ in 0..32 {
            let Some(lc) = at else { return false };
            if lc.calls().any(|e| is_mixin(e, "helper")) {
                return true;
            }
            at = parent(lc);
        }
        false
    });
    match have.next() {
        None => Owner::ActionView,
        Some(first) if have.any(|h| h != first) => Owner::Unread(SOME_REQUESTS),
        Some(true) => module,
        Some(false) => Owner::ActionView,
    }
}

/// For each helper method, the controllers whose views may run it; `None` where that isn't known.
fn callers(app: &App, helpers: &HelperModules, templates: &Templates) -> HashMap<Symbol, Option<BTreeSet<usize>>> {
    let modules = || app.library_classes.iter().filter(|lc| helpers.closure.contains(&lc.name));
    let mut out: HashMap<Symbol, Option<BTreeSet<usize>>> =
        modules().flat_map(|lc| &lc.methods).map(|m| (m.name.clone(), Some(BTreeSet::new()))).collect();
    let mut add = |name: &Symbol, controllers: Option<&BTreeSet<usize>>| -> bool {
        let Some(entry) = out.get_mut(name) else { return false };
        match (entry.as_mut(), controllers) {
            (None, _) => false,
            (Some(_), None) => {
                *entry = None;
                true
            }
            (Some(have), Some(more)) => {
                let before = have.len();
                have.extend(more);
                have.len() != before
            }
        }
    };
    let by_name: HashMap<&ClassId, usize> = app.controllers.iter().enumerate().map(|(i, c)| (&c.name, i)).collect();
    let of_class = |class: &ClassId| BTreeSet::from([by_name.get(class).copied().unwrap_or(OUTSIDE)]);
    for view in &app.views {
        let rendering = templates.rendering(view.name.as_str());
        helper_calls(&view.body, &mut |name, on| {
            let of = on.class().map(of_class);
            add(name, of.as_ref().or(rendering));
        });
    }
    for (i, controller) in app.controllers.iter().enumerate() {
        let own: BTreeSet<usize> = (0..app.controllers.len()).filter(|&d| chain(&app.controllers, &by_name, d).contains(&i)).collect();
        for action in controller.actions() {
            helper_calls(&action.body, &mut |name, on| match on {
                // Not a bare call: that runs a controller's own method, not a view's.
                On::Bare => {}
                On::View => drop(add(name, Some(&own))),
                On::Class(class) => drop(add(name, Some(&of_class(&class)))),
            });
        }
    }
    let mut within: Vec<(Symbol, Symbol)> = Vec::new();
    for lc in &app.library_classes {
        let helper = helpers.closure.contains(&lc.name);
        for method in &lc.methods {
            bodies(method).for_each(|e| helper_calls(e, &mut |name, on| match on {
                On::Bare if helper => within.push((method.name.clone(), name.clone())),
                On::Bare if lc.includes.iter().any(|i| helpers.closure.contains(i)) => drop(add(name, Some(&BTreeSet::from([OUTSIDE])))),
                On::Bare => {}
                On::View if helper => within.push((method.name.clone(), name.clone())),
                On::View => drop(add(name, None)),
                On::Class(class) => drop(add(name, Some(&of_class(&class)))),
            }));
        }
    }
    for model in &app.models {
        for item in &model.body {
            if let crate::dialect::ModelBodyItem::Method { method, .. } = item {
                bodies(method).for_each(|e| helper_calls(e, &mut |name, on| if let On::Class(class) = on { add(name, Some(&of_class(&class))); }));
            }
        }
    }
    loop {
        let mut changed = false;
        for (from, to) in &within {
            let source = out.get(from).cloned().flatten();
            let known = out.get(from).is_some_and(|c| c.is_some());
            let Some(entry) = out.get_mut(to) else { continue };
            match (entry.as_mut(), known) {
                (None, _) => {}
                (Some(_), false) => {
                    *entry = None;
                    changed = true;
                }
                (Some(have), true) => {
                    let before = have.len();
                    have.extend(source.into_iter().flatten());
                    changed |= have.len() != before;
                }
            }
        }
        if !changed {
            return out;
        }
    }
}

enum On {
    Bare,
    View,
    Class(ClassId),
}

impl On {
    fn class(&self) -> Option<&ClassId> {
        match self {
            On::Class(class) => Some(class),
            _ => None,
        }
    }
}

/// Each call a helper method may answer: a bare one, one on `helpers` / `view_context`, one on a class's `.helpers`, and
/// the name `send` and `method` are given.
fn helper_calls(e: &Expr, f: &mut dyn FnMut(&Symbol, On)) {
    // `items.map(&method(:selected))`
    if let ExprNode::MethodRef { recv: None, name } = &*e.node {
        f(name, On::Bare);
    }
    if let ExprNode::Send { recv, method, args, .. } = &*e.node {
        let on = match recv.as_ref().map(|r| &*r.node) {
            None | Some(ExprNode::SelfRef) => Some(On::Bare),
            Some(ExprNode::Send { recv: None | Some(_), method: via, .. }) if matches!(via.as_str(), "helpers" | "view_context") => {
                let ExprNode::Send { recv: root, .. } = &*recv.as_ref().expect("matched above").node else { unreachable!() };
                match root.as_ref().map(|r| &*r.node) {
                    Some(ExprNode::Const { path }) => Some(On::Class(crate::analyze::mixin_path_id(path))),
                    _ => Some(On::View),
                }
            }
            _ => None,
        };
        if let Some(on) = on {
            if matches!(method.as_str(), "send" | "public_send" | "__send__" | "method")
                && let Some(ExprNode::Lit { value: Literal::Sym { value } }) = args.first().map(|a| &*a.node)
            {
                f(value, on);
            } else {
                f(method, on);
            }
        }
    }
    e.node.for_each_child(&mut |c| helper_calls(c, f));
}
