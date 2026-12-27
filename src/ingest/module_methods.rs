//! `include Labelled` in a model, for the targets that have no `include`: the module's instance methods, written on
//! the model as if it had defined them (#1908).
//!
//! The Ruby family keeps the statement, and Ruby finds the method. A strict target's model is a class or a struct
//! with no module behind it, so [`copy_into_models`] walks the modules as Ruby's method lookup does and gives the
//! model the first definition of each name. The model's own comes first, then the module included last, then what that
//! module includes. A `super` that reaches a further definition calls it under a name of its own. What no copy can
//! answer is an error on the statement that asks.
//!
//! [`drop_included`] takes the statement and the module's methods away after analysis, which reads both to type the
//! module's bodies against their includer.

use std::collections::{BTreeMap, BTreeSet};

use super::app::{ModuleOrder, openings_gem_first};
use crate::App;
use crate::det::{HashMap, HashSet};
use crate::diagnostic::Diagnostic;
use crate::dialect::{MethodDef, MethodReceiver, Model, ModelBodyItem};
use crate::expr::{Expr, ExprNode, InterpPart};
use crate::ident::{ClassId, Symbol, VarId};

/// One module of the app, its openings read together.
#[derive(Default)]
pub(super) struct Module {
    methods: Vec<MethodDef>,
    /// The methods only running the program says are defined.
    unsettled: Vec<Symbol>,
    constants: Vec<(Symbol, Expr)>,
}

impl Module {
    pub(super) fn method_names(&self) -> impl Iterator<Item = &Symbol> {
        self.methods.iter().map(|m| &m.name)
    }
}

pub(super) type Modules = HashMap<ClassId, Module>;

pub(crate) fn copy_into_models(app: &mut App, target: &str) -> Vec<Diagnostic> {
    let (modules, order) = modules_of(app);
    if modules.is_empty() {
        return Vec::new();
    }
    let mut diagnostics = Vec::new();
    let mut refuse = |span, construct: &str, detail| diagnostics.push(Diagnostic::unsupported(span, Some(Symbol::from(target)), construct, detail));
    for model in &app.models {
        for (span, id) in prepended(model, &modules).filter(|(_, id)| order.chain(&[vec![id.clone()]], &HashSet::default()).iter().any(|m| defines_methods(m, &modules))) {
            refuse(span, "prepend", format!("`{}`'s methods stand ahead of `{}`'s own, which this target has no form for", id.0, model.name.0));
        }
    }
    for (span, construct, detail) in passed_over_in_classes(app, &modules, &order) {
        refuse(span, construct, detail);
    }
    let taken: HashSet<ClassId> = app.models.iter().flat_map(|m| lookup_chain(&m.name, &m.body, &modules, &order, &HashSet::default())).collect();
    crate::lower::for_each_emit_body_ref(app, &mut |body| {
        module_tests(body, &taken, &mut |span, id| {
            refuse(span, "module type test", format!("whether an object includes `{}` is not kept on this target, which has its methods on the model", id.0));
        });
    });
    for class in app.library_classes.iter().filter(|c| c.is_module && taken.contains(&c.name)) {
        for (at, id) in class.includes.iter().enumerate().filter(|(_, id)| !modules.contains_key(id)) {
            let span = class.include_spans.get(at).copied().unwrap_or_default();
            refuse(span, "module include", format!("`{}` includes `{}`, which is not a module of the app: a model that includes `{0}` takes none of its methods", class.name.0, id.0));
        }
    }
    for model in &mut app.models {
        inline_spliced_to_param(model, &modules, &mut refuse);
    }
    let mut signatures: Vec<(ClassId, Symbol, ClassId, Symbol)> = Vec::new();
    let above: Vec<HashSet<ClassId>> = app.models.iter().map(|m| modules_above(app, m, &modules, &order)).collect();
    for (model, above) in app.models.iter_mut().zip(above) {
        let chain = lookup_chain(&model.name, &model.body, &modules, &order, &above);
        if chain.is_empty() {
            continue;
        }
        let columns = app.schema.tables.get(&model.table.0).into_iter().flat_map(|t| &t.columns).map(|c| c.name.to_string());
        let generated = columns.chain(model.associations().map(|a| a.name().to_string())).collect();
        let mut copy = Copy { model, chain: &chain, modules: &modules, order: &order, above: &above, hidden: BTreeMap::new(), generated, target, diagnostics: &mut diagnostics, signatures: &mut signatures };
        copy.aliases();
        copy.methods();
    }
    for (model, name, module, original) in signatures {
        let Some(ty) = app.rbs_signatures.get(&module).and_then(|s| s.get(&original)).cloned() else { continue };
        app.rbs_signatures.entry(model).or_default().entry(name).or_insert(ty);
    }
    diagnostics
}

/// The methods of a plain class's modules that Ruby finds ahead of the class's own (`prepend`) or its superclass's
/// (`include`): no copy is made for such a class, so the other definition would answer (#2278).
fn passed_over_in_classes(app: &App, modules: &Modules, order: &ModuleOrder) -> Vec<(crate::span::Span, &'static str, String)> {
    let mut out = Vec::new();
    let defines = |class: &ClassId, name: &Symbol| {
        let of = app.library_classes.iter().filter(|c| !c.is_module && c.name == *class);
        of.flat_map(|c| &c.methods).any(|m| m.receiver == MethodReceiver::Instance && m.name == *name)
    };
    for class in app.library_classes.iter().filter(|c| !c.is_module) {
        let mut above = Vec::new();
        let mut next = class.parent.clone();
        while let Some(parent) = next.filter(|p| *p != class.name && !above.contains(p)) {
            next = app.library_classes.iter().filter(|c| c.name == parent).find_map(|c| c.parent.clone());
            above.push(parent);
        }
        // What the superclasses include already an `include` here adds nothing of, while a `prepend` does.
        let mut inherited: HashSet<ClassId> = HashSet::default();
        for parent in above.iter().rev() {
            let statements: Vec<Vec<ClassId>> =
                app.library_classes.iter().filter(|c| !c.is_module && c.name == *parent).flat_map(super::app::include_statements).collect();
            inherited.extend(order.chain(&statements, &inherited));
        }
        let ahead = |id: &ClassId, of: &[ClassId], inherited: &HashSet<ClassId>| {
            let chain = order.chain(&[vec![id.clone()]], inherited);
            let names = chain.iter().filter_map(|m| modules.get(m)).flat_map(|m| m.method_names());
            names.filter(|name| of.iter().any(|c| defines(c, name))).min().cloned()
        };
        for call in class.calls() {
            let ExprNode::Send { recv: None, method, args, block: None, .. } = &*call.node else { continue };
            if method.as_str() != "prepend" {
                continue;
            }
            let own: Vec<ClassId> = std::iter::once(class.name.clone()).chain(above.iter().cloned()).collect();
            for id in args.iter().filter_map(|a| named(&class.name, a, |id| modules.contains_key(id))) {
                if let Some(name) = ahead(&id, &own, &HashSet::default()) {
                    out.push((call.span, "prepend", format!("`{}`'s `{name}` stands ahead of `{}`'s, which this target has no form for", id.0, class.name.0)));
                }
            }
        }
        if above.is_empty() {
            continue;
        }
        for (at, id) in class.includes.iter().enumerate() {
            if let Some(name) = ahead(id, &above, &inherited).filter(|name| !defines(&class.name, name)) {
                let span = class.include_spans.get(at).copied().unwrap_or_else(crate::span::Span::synthetic);
                out.push((span, "include", format!("`{}`'s `{name}` stands ahead of the one `{}` inherits, which this target has no form for", id.0, class.name.0)));
            }
        }
    }
    out
}

/// Once analysis is done, the `include` of a module whose methods the models have, and those methods in the module
/// where nothing but a model includes it.
pub(crate) fn drop_included(app: &mut App) {
    let modules: BTreeSet<ClassId> = app.library_classes.iter().filter(|c| c.is_module).map(|c| c.name.clone()).collect();
    if modules.is_empty() {
        return;
    }
    let mut dropped: BTreeSet<ClassId> = BTreeSet::new();
    for model in &mut app.models {
        let owner = model.name.clone();
        model.body.retain_mut(|item| {
            let ModelBodyItem::Unknown { expr, .. } = item else { return true };
            let ExprNode::Send { recv: None, method, args, block: None, .. } = &mut *expr.node else { return true };
            if method.as_str() != "include" {
                return true;
            }
            args.retain(|arg| {
                let found = named(&owner, arg, |id| modules.contains(id));
                let keep = found.is_none();
                dropped.extend(found);
                keep
            });
            !args.is_empty()
        });
    }
    let mut kept: BTreeSet<ClassId> = app
        .library_classes
        .iter()
        .filter(|c| !c.is_module)
        .flat_map(|c| c.includes.iter().cloned())
        .chain(app.controllers.iter().flat_map(crate::analyze::controller_includes))
        .collect();
    let nested = |of: &BTreeSet<ClassId>| -> BTreeSet<ClassId> {
        let below = app.library_classes.iter().filter(|c| c.is_module && of.contains(&c.name)).flat_map(|c| c.includes.iter().cloned());
        of.iter().cloned().chain(below).collect()
    };
    for set in [&mut kept, &mut dropped] {
        loop {
            let more = nested(set);
            if more.len() == set.len() {
                break;
            }
            *set = more;
        }
    }
    for class in app.library_classes.iter_mut().filter(|c| c.is_module && dropped.contains(&c.name) && !kept.contains(&c.name)) {
        class.methods.retain(|m| m.receiver != MethodReceiver::Instance);
        class.includes.clear();
        class.include_spans.clear();
        class.include_statements.clear();
    }
}

pub(super) fn modules_of(app: &App) -> (Modules, ModuleOrder) {
    let mut out: Modules = HashMap::default();
    let mut order = ModuleOrder::default();
    if !app.library_classes.iter().any(|c| c.is_module) {
        return (out, order);
    }
    let resolver = app.const_resolver.for_sources(&app.sources);
    let settler = super::settled_conditionals::Settler::of(app, &resolver);
    for class in openings_gem_first(&app.library_classes, &app.sources).into_iter().filter(|c| c.is_module) {
        let module = out.entry(class.name.clone()).or_default();
        order.open(class);
        module.constants.extend(class.constants.iter().cloned());
        for method in class.methods.iter().filter(|m| m.receiver == MethodReceiver::Instance) {
            let defined = settler.defines(class, method);
            if defined == Some(false) {
                continue;
            }
            module.unsettled.retain(|n| *n != method.name);
            if defined.is_none() {
                module.unsettled.push(method.name.clone());
            }
            module.methods.retain(|m| m.name != method.name);
            module.methods.push(method.clone());
        }
    }
    (out, order)
}

/// The app's module a constant written in `owner` names, as Ruby looks it up: from the innermost namespace out.
pub(super) fn named(owner: &ClassId, arg: &Expr, known: impl Fn(&ClassId) -> bool) -> Option<ClassId> {
    let ExprNode::Const { path } = &*arg.node else { return None };
    let written = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
    let id = |name: String| Some(ClassId(Symbol::from(name))).filter(|id| known(id));
    if path.first().is_some_and(|s| s.as_str().is_empty()) || arg.decisions & crate::expr::RESOLVED_MIXIN != 0 {
        return id(written);
    }
    let mut scope = Some(owner.0.as_str());
    while let Some(prefix) = scope {
        if let Some(found) = id(format!("{prefix}::{written}")) {
            return Some(found);
        }
        scope = prefix.rsplit_once("::").map(|(outer, _)| outer);
    }
    id(written)
}

fn included<'a>(owner: &'a ClassId, body: &'a [ModelBodyItem], modules: &'a Modules) -> impl Iterator<Item = Vec<ClassId>> + 'a {
    body.iter().filter_map(|item| {
        let ModelBodyItem::Unknown { expr, .. } = item else { return None };
        let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { return None };
        (method.as_str() == "include").then(|| args.iter().filter_map(|a| named(owner, a, |id| modules.contains_key(id))).collect())
    })
}

fn prepended<'a>(model: &'a Model, modules: &'a Modules) -> impl Iterator<Item = (crate::span::Span, ClassId)> + 'a {
    model.body.iter().flat_map(|item| {
        let ModelBodyItem::Unknown { expr, .. } = item else { return Vec::new() };
        match &*expr.node {
            ExprNode::Send { recv: None, method, args, block: None, .. } if method.as_str() == "prepend" => {
                args.iter().filter_map(|a| Some((expr.span, named(&model.name, a, |id| modules.contains_key(id))?))).collect()
            }
            _ => Vec::new(),
        }
    })
}

fn defines_methods(id: &ClassId, modules: &Modules) -> bool {
    modules.get(id).is_some_and(|m| !m.methods.is_empty())
}

/// `record.is_a?(Labelled)` and `Labelled === record`, of a module the models take the methods of.
fn module_tests(e: &Expr, taken: &HashSet<ClassId>, found: &mut dyn FnMut(crate::span::Span, &ClassId)) {
    if let ExprNode::Send { recv, method, args, .. } = &*e.node {
        let asked = match method.as_str() {
            "is_a?" | "kind_of?" => args.first(),
            "===" => recv.as_ref(),
            _ => None,
        };
        if let Some(ExprNode::Const { path }) = asked.map(|a| &*a.node) {
            let written = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
            if let Some(id) = taken.iter().find(|id| id.0.as_str() == written) {
                found(e.span, id);
            }
        }
    }
    e.node.for_each_child(&mut |c| module_tests(c, taken, found));
}

/// The modules `model`'s superclasses already have, which an `include` in the model does not add again.
pub(super) fn modules_above(app: &App, model: &Model, modules: &Modules, order: &ModuleOrder) -> HashSet<ClassId> {
    let mut out = HashSet::default();
    let mut walked = vec![model.name.clone()];
    let mut parent = model.parent.clone();
    while let Some(above) = parent.take().filter(|p| !walked.contains(p)).and_then(|p| app.models.iter().find(|m| m.name == p)) {
        out.extend(lookup_chain(&above.name, &above.body, modules, order, &HashSet::default()));
        walked.push(above.name.clone());
        parent = above.parent.clone();
    }
    out
}

/// The app's modules `body`'s includes put behind `owner`. Not one the app has no source of (`Enumerable`), whose
/// methods no copy can be made from.
pub(super) fn lookup_chain(owner: &ClassId, body: &[ModelBodyItem], modules: &Modules, order: &ModuleOrder, above: &HashSet<ClassId>) -> Vec<ClassId> {
    let statements: Vec<Vec<ClassId>> = included(owner, body, modules).collect();
    let mut chain = order.chain(&statements, above);
    chain.retain(|id| modules.contains_key(id));
    chain
}

struct Copy<'a> {
    model: &'a mut Model,
    chain: &'a [ClassId],
    modules: &'a Modules,
    order: &'a ModuleOrder,
    above: &'a HashSet<ClassId>,
    /// The name each definition a `super` reaches is copied under.
    hidden: BTreeMap<(ClassId, Symbol), Symbol>,
    /// The model's columns and associations, whose accessors stand behind its modules.
    generated: BTreeSet<String>,
    target: &'a str,
    diagnostics: &'a mut Vec<Diagnostic>,
    /// (model, its method, module, the module's method) whose RBS signature the model's takes.
    signatures: &'a mut Vec<(ClassId, Symbol, ClassId, Symbol)>,
}

impl Copy<'_> {
    fn refuse(&mut self, span: crate::span::Span, construct: &str, detail: String) {
        self.diagnostics.push(Diagnostic::unsupported(span, Some(Symbol::from(self.target)), construct, detail));
    }

    /// The position of the first module at or after `from` that defines `name`.
    fn next(&self, name: &Symbol, from: usize) -> Option<usize> {
        (from..self.chain.len()).find(|&at| self.modules.get(&self.chain[at]).is_some_and(|m| m.methods.iter().any(|m| m.name == *name)))
    }

    fn own(&self, name: &Symbol) -> Option<usize> {
        self.model.body.iter().rposition(|item| {
            matches!(item, ModelBodyItem::Method { method, .. } if method.name == *name && method.receiver == MethodReceiver::Instance)
        })
    }

    /// `alias plain label` of a module's `label`: the definition the model has where the alias stands, which its own
    /// later `def label` does not change.
    fn aliases(&mut self) {
        for at in 0..self.model.body.len() {
            let ModelBodyItem::Alias { new, old, .. } = &self.model.body[at] else { continue };
            let (new, old) = (new.clone(), old.clone());
            let own = self.model.body[..at].iter().any(|item| {
                matches!(item, ModelBodyItem::Method { method, .. } if method.name == old && method.receiver == MethodReceiver::Instance)
                    || matches!(item, ModelBodyItem::Alias { new, .. } if *new == old)
            });
            // Not the whole chain: a module included after the alias does not change what it took.
            let ahead = lookup_chain(&self.model.name, &self.model.body[..at], self.modules, self.order, self.above);
            let named = ahead.iter().find(|id| self.modules[*id].methods.iter().any(|m| m.name == old)).filter(|_| !own);
            let Some(found) = named.and_then(|id| self.chain.iter().position(|c| c == id)) else { continue };
            let method = self.copied(found, &old, &new);
            self.model.body[at] = ModelBodyItem::Method { method, leading_comments: Vec::new(), leading_blank_line: true };
        }
    }

    fn methods(&mut self) {
        let mut names: BTreeMap<Symbol, usize> = BTreeMap::new();
        for (at, id) in self.chain.iter().enumerate() {
            for method in self.modules.get(id).into_iter().flat_map(|m| &m.methods) {
                names.entry(method.name.clone()).or_insert(at);
            }
        }
        for (name, at) in names {
            match self.own(&name) {
                Some(own) => {
                    let ModelBodyItem::Method { method, .. } = &self.model.body[own] else { unreachable!("`own` finds a method") };
                    if !calls_super(&method.body) {
                        continue;
                    }
                    let mut method = method.clone();
                    self.resolve_super(&mut method, &name, at);
                    let ModelBodyItem::Method { method: slot, .. } = &mut self.model.body[own] else { unreachable!("`own` finds a method") };
                    *slot = method;
                }
                None => {
                    let aliased = self.model.body.iter().any(|item| matches!(item, ModelBodyItem::Alias { new, .. } if *new == name));
                    if !aliased {
                        let method = self.copied(at, &name, &name);
                        self.push(method);
                    }
                }
            }
        }
    }

    fn push(&mut self, method: MethodDef) {
        self.model.body.push(ModelBodyItem::Method { method, leading_comments: Vec::new(), leading_blank_line: true });
    }

    /// `name` of the module at `at`, as the model's own method `called`.
    fn copied(&mut self, at: usize, name: &Symbol, called: &Symbol) -> MethodDef {
        let modules = self.modules;
        let id = self.chain[at].clone();
        let module = &modules[&id];
        let mut method = module.methods.iter().find(|m| m.name == *name).expect("`next` found it").clone();
        if module.unsettled.contains(name) {
            self.refuse(
                method.name_span,
                "conditional module method",
                format!("`{}#{name}` is defined under a condition only running the program answers", id.0),
            );
        }
        method.enclosing_class = Some(self.model.name.0.clone());
        method.name = called.clone();
        self.constants(&id, module, &mut method);
        if calls_super(&method.body) {
            self.resolve_super(&mut method, name, at + 1);
        }
        self.signatures.push((self.model.name.clone(), called.clone(), id, name.clone()));
        method
    }

    /// The module's own constants its body reads, each as the literal it holds: not every target has a model's constant.
    fn constants(&mut self, id: &ClassId, module: &Module, method: &mut MethodDef) {
        let mut refused = Vec::new();
        let defaults = method.params.iter_mut().filter_map(|p| p.default.as_mut());
        for body in std::iter::once(&mut method.body).chain(defaults) {
            inline_constants(body, &module.constants, &mut refused);
        }
        for (span, name) in refused {
            self.refuse(
                span,
                "module constant",
                format!("`{}#{}` reads `{}::{name}`, which holds no literal a copy of the method can carry", id.0, method.name, id.0),
            );
        }
    }

    /// Each `super` in `method`, a definition of `name`, as a call to the next definition from `from` on.
    fn resolve_super(&mut self, method: &mut MethodDef, name: &Symbol, from: usize) {
        let owner = method.enclosing_class.clone().unwrap_or_else(|| self.model.name.0.clone());
        let Some(next) = self.next(name, from) else {
            let stem = name.as_str().trim_end_matches(['=', '?']);
            let accessor = self.generated.contains(stem);
            // Not on every target: Kotlin and C# write a `super` outside a constructor as a comment.
            let inherits = matches!(self.target, "typescript" | "typescript-worker" | "crystal");
            if inherits && method.name == *name && !accessor {
                return;
            }
            self.refuse(
                method.name_span,
                "super in a module method",
                format!("`super` in `{name}`, which `{owner}` takes from a module, reaches no method another module of the app defines"),
            );
            return;
        };
        let module = self.chain[next].clone();
        let callee = self.modules[&module].methods.iter().find(|m| m.name == *name).expect("`next` found it").clone();
        let written = self.hidden.get(&(module.clone(), name.clone())).cloned();
        let fresh = written.is_none();
        let hidden = written.or_else(|| hidden_name(name, &module, |taken| {
            self.own(taken).is_some() || self.hidden.values().any(|h| h == taken) || self.next(taken, 0).is_some()
        }));
        let Some(hidden) = hidden.filter(|_| forwards(method, &callee)) else {
            self.refuse(
                method.name_span,
                "super in a module method",
                format!("`super` in `{name}` of `{owner}` passes `{}#{name}` a block, or arguments no plain call spells", module.0),
            );
            return;
        };
        let params: Vec<Symbol> = method.params.iter().map(|p| p.name.clone()).collect();
        super_as_send(&mut method.body, &hidden, &params);
        if fresh {
            self.hidden.insert((module, name.clone()), hidden.clone());
            let copy = self.copied(next, name, &hidden);
            self.push(copy);
        }
    }
}

/// `label` of `Admin::Labelled` as `label_in_admin_labelled`; none for an operator.
fn hidden_name(name: &Symbol, module: &ClassId, taken: impl Fn(&Symbol) -> bool) -> Option<Symbol> {
    let written = name.as_str();
    let stem = written.trim_end_matches(['?', '!', '=']);
    let word = !stem.is_empty() && stem.chars().all(|c| c.is_alphanumeric() || c == '_');
    let module = crate::naming::underscore(module.0.as_str()).replace(['/', ':'], "_");
    let numbered = |n: usize| if n == 0 { String::new() } else { format!("_{n}") };
    let spelled = |n: usize| Symbol::from(format!("{stem}_in_{module}{}{}", numbered(n), &written[stem.len()..]));
    word.then(|| (0..).map(spelled).find(|s| !taken(s))).flatten()
}

/// Whether every `super` in `method` is a plain call of `callee`: no block on either side, and arguments that fit.
fn forwards(method: &MethodDef, callee: &MethodDef) -> bool {
    fn plain(m: &MethodDef) -> bool {
        m.unsupported_formals.is_none()
            && !m.has_anonymous_block
            && m.block_param.is_none()
            && !yields(&m.body)
            && m.params.iter().all(|p| !p.name.as_str().is_empty() && !p.keyword && !p.rest && !p.forwarding && !p.from_keyword && !p.from_kwrest)
    }
    fn fits(e: &Expr, own: &[Symbol], shadowed: bool, takes: &std::ops::RangeInclusive<usize>) -> bool {
        let mut shadowed = shadowed;
        match &*e.node {
            ExprNode::Super { block: Some(_), .. } => return false,
            ExprNode::Super { args: Some(args), .. } => {
                let positional = |a: &Expr| !matches!(&*a.node, ExprNode::Splat { .. } | ExprNode::Hash { kwargs: true, .. });
                if !takes.contains(&args.len()) || !args.iter().all(positional) {
                    return false;
                }
            }
            ExprNode::Super { args: None, .. } if shadowed || !takes.contains(&own.len()) => return false,
            ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, .. } => {
                let names = params.iter().chain(rest_param).chain(block_param).chain(block_locals).chain(extra_params.iter().map(|p| &p.name));
                shadowed |= names.into_iter().any(|n| own.contains(n));
            }
            _ => {}
        }
        let mut ok = true;
        e.node.for_each_child(&mut |c| ok = ok && fits(c, own, shadowed, takes));
        ok
    }
    let own: Vec<Symbol> = method.params.iter().map(|p| p.name.clone()).collect();
    let required = callee.params.iter().filter(|p| p.default.is_none()).count();
    plain(method)
        && plain(callee)
        && !method.params.iter().filter_map(|p| p.default.as_ref()).any(calls_super)
        && fits(&method.body, &own, false, &(required..=callee.params.len()))
}

fn super_as_send(e: &mut Expr, target: &Symbol, params: &[Symbol]) {
    e.node.for_each_child_mut(&mut |c| super_as_send(c, target, params));
    let ExprNode::Super { args, .. } = &*e.node else { return };
    let span = e.span;
    let var = |n: &Symbol| Expr::new(span, ExprNode::Var { id: VarId(0), name: n.clone() });
    let args = args.clone().unwrap_or_else(|| params.iter().map(var).collect());
    *e = Expr::new(span, ExprNode::Send { recv: None, method: target.clone(), args, block: None, parenthesized: true });
}

fn any(e: &Expr, found: &dyn Fn(&ExprNode) -> bool) -> bool {
    if found(&e.node) {
        return true;
    }
    let mut hit = false;
    e.node.for_each_child(&mut |c| hit = hit || any(c, found));
    hit
}

fn calls_super(e: &Expr) -> bool {
    any(e, &|n| matches!(n, ExprNode::Super { .. }))
}

fn yields(e: &Expr) -> bool {
    any(e, &|n| matches!(n, ExprNode::Yield { .. }))
}

/// A concern's `to_param` is on the model since ingest (`splice_concern_to_param_into_includers`), its constants
/// qualified from the root (`::Sluggable::MARK`), so [`Copy::constants`] never sees it.
fn inline_spliced_to_param(model: &mut Model, modules: &Modules, refuse: &mut dyn FnMut(crate::span::Span, &str, String)) {
    let owner = model.name.0.clone();
    for item in &mut model.body {
        let ModelBodyItem::Method { method, .. } = item else { continue };
        if method.name.as_str() == "to_param" {
            inline_rooted(&mut method.body, modules, &mut |span, path| {
                refuse(span, "module constant", format!("`{owner}#to_param` reads `{path}`, which holds no literal a copy of the method can carry"));
            });
        }
    }
}

fn inline_rooted(e: &mut Expr, modules: &Modules, refuse: &mut dyn FnMut(crate::span::Span, String)) {
    if let ExprNode::Const { path } = &*e.node
        && let [root, module @ .., name] = path.as_slice()
        && root.as_str().is_empty()
        && !module.is_empty()
    {
        let joined = module.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::");
        let Some(module) = modules.get(&ClassId(Symbol::from(joined.as_str()))).filter(|m| m.constants.iter().any(|(n, _)| n == name)) else { return };
        let mut bare = Expr::new(e.span, ExprNode::Const { path: vec![name.clone()] });
        let mut refused = Vec::new();
        inline_constants(&mut bare, &module.constants, &mut refused);
        if refused.is_empty() {
            *e = bare;
        } else {
            refuse(e.span, format!("{joined}::{name}"));
        }
        return;
    }
    e.node.for_each_child_mut(&mut |c| inline_rooted(c, modules, refuse));
}

fn inline_constants(e: &mut Expr, constants: &[(Symbol, Expr)], refused: &mut Vec<(crate::span::Span, Symbol)>) {
    if let ExprNode::Const { path } = &*e.node
        && let [name] = path.as_slice()
        && constants.iter().any(|(n, _)| n == name)
    {
        match literal(e, constants, 0) {
            Some(value) => *e = value,
            None => refused.push((e.span, name.clone())),
        }
        return;
    }
    if let ExprNode::Send { recv: Some(recv), method, .. } = &*e.node
        && let ExprNode::Const { path } = &*recv.node
        && let [name] = path.as_slice()
        && constants.iter().any(|(n, _)| n == name)
        && writes(method.as_str())
    {
        refused.push((recv.span, name.clone()));
        return;
    }
    e.node.for_each_child_mut(&mut |c| inline_constants(c, constants, refused));
}

/// Whether a call by this name may change its receiver, which a literal in the constant's place would forget.
fn writes(method: &str) -> bool {
    let compares = matches!(method, "==" | "!=" | "===" | "<=" | ">=");
    (method.ends_with(['!', '=']) && !compares)
        || matches!(method, "<<" | "push" | "append" | "concat" | "insert" | "unshift" | "prepend" | "delete" | "delete_if" | "delete_at" | "pop" | "shift")
        || matches!(method, "clear" | "replace" | "store" | "update" | "keep_if" | "fill" | "compare_by_identity")
}

/// `e` with every constant in it written out, where nothing in it runs.
fn literal(e: &Expr, constants: &[(Symbol, Expr)], depth: usize) -> Option<Expr> {
    let all = |items: &[Expr]| items.iter().map(|i| literal(i, constants, depth)).collect::<Option<Vec<_>>>();
    let node = match &*e.node {
        ExprNode::Lit { .. } => return Some(e.clone()),
        ExprNode::Array { elements, style } => ExprNode::Array { elements: all(elements)?, style: *style },
        ExprNode::Hash { entries, kwargs } => {
            let entries = entries.iter().map(|(k, v)| Some((literal(k, constants, depth)?, literal(v, constants, depth)?)));
            ExprNode::Hash { entries: entries.collect::<Option<Vec<_>>>()?, kwargs: *kwargs }
        }
        ExprNode::StringInterp { parts } => {
            let parts = parts.iter().map(|part| match part {
                InterpPart::Expr { expr } => Some(InterpPart::Expr { expr: literal(expr, constants, depth)? }),
                text => Some(text.clone()),
            });
            ExprNode::StringInterp { parts: parts.collect::<Option<Vec<_>>>()? }
        }
        ExprNode::Send { recv: Some(recv), method, args, block: None, .. } if method.as_str() == "freeze" && args.is_empty() => {
            return literal(recv, constants, depth);
        }
        ExprNode::Const { path } if depth < 16 => {
            let [name] = path.as_slice() else { return None };
            let mut defined = constants.iter().filter(|(n, _)| n == name);
            let (_, value) = defined.next()?;
            return defined.next().is_none().then(|| literal(value, constants, depth + 1)).flatten();
        }
        _ => return None,
    };
    Some(Expr::new(e.span, node))
}
