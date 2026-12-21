//! What a send on the receiver of `inherited(child)` runs.
//!
//! The hook runs before `child`'s own body, so `child.label` is answered by the class `child` was made from: the hook's
//! owner or a class under it, then their ancestors. A `label` outside that family never runs there.

use crate::App;
use crate::det::HashSet;
use crate::dialect::{MethodDef, MethodReceiver, MethodVisibility};
use crate::expr::{Expr, ExprNode, SINGLETON_BODY};
use crate::ident::{ClassId, Symbol};

use super::SourceContractIndex;
use super::constructor::{ConstructorMutationContext, changes_lookup, leaves_constructors, literal_method_name};

/// Of the methods `hook` calls on its receiver, the ones the owner's family answers with definitions that all leave
/// constructor lookup alone. Empty where that cannot be told.
pub(super) fn harmless_methods(
    app: &App,
    index: &SourceContractIndex<'_>,
    context: &ConstructorMutationContext<'_>,
    owner: &ClassId,
    hook: &MethodDef,
) -> HashSet<Symbol> {
    let (mut called, mut given_code) = (HashSet::default(), HashSet::default());
    if let Some(receiver) = hook.params.first().map(|param| &param.name) {
        for expr in hook.params.iter().filter_map(|param| param.default.as_ref()).chain([&hook.body]) {
            called_on(expr, receiver, &mut called, &mut given_code);
        }
    }
    called.retain(|name| context.app_methods.contains(name) && !given_code.contains(name));
    if called.is_empty() {
        return called;
    }
    let family = Family::of(index, owner);
    let Some(extended) = family.extended_modules(app, index, context, &called) else { return HashSet::default() };
    called.retain(|name| {
        let mut answered = false;
        let harmless = super::methods(app).filter(|(_, method)| method.name == *name).all(|(class, method)| {
            let runs = match method.receiver {
                MethodReceiver::Class => family.classes.contains(class) || family.modules.contains(class),
                MethodReceiver::Instance => extended.contains(class),
            };
            answered |= runs && method.receiver == MethodReceiver::Class && family.line.contains(class);
            // A private one isn't what an explicit receiver runs: `method_missing` is.
            let mut code = method.params.iter().filter_map(|param| param.default.as_ref()).chain([&method.body]);
            !runs || (method.visibility == MethodVisibility::Public && !code.any(hands_over_self) && !changes_lookup(method, context))
        });
        harmless && answered
    });
    called
}

/// The methods called by name on `receiver` itself, and those of them that some call may hand code to run: a block, or
/// an argument that isn't a literal. What that code does to the receiver isn't in the method's own body.
fn called_on(expr: &Expr, receiver: &Symbol, called: &mut HashSet<Symbol>, given_code: &mut HashSet<Symbol>) {
    if let ExprNode::Send { recv: Some(recv), method, args, block, .. } = &*expr.node
        && matches!(&*recv.node, ExprNode::Var { name, .. } if name == receiver)
    {
        called.insert(method.clone());
        if block.is_some() || !args.iter().all(|arg| matches!(&*arg.node, ExprNode::Lit { .. })) {
            given_code.insert(method.clone());
        }
    }
    expr.node.for_each_child(&mut |child| called_on(child, receiver, called, given_code));
}

/// `self` used as anything but the receiver of a call: passed, stored, yielded or returned, so that code the body doesn't
/// name may act on it (`CALLBACK.call(self)`, `"#{Label.new(self)}"`).
fn hands_over_self(expr: &Expr) -> bool {
    if matches!(&*expr.node, ExprNode::SelfRef) {
        return true;
    }
    if let ExprNode::Send { recv: Some(recv), args, block, .. } = &*expr.node
        && matches!(&*recv.node, ExprNode::SelfRef)
    {
        return args.iter().chain(block).any(hands_over_self);
    }
    let mut found = false;
    expr.node.for_each_child(&mut |child| found = found || hands_over_self(child));
    found
}

struct Family {
    /// The hook's owner and its ancestors: what answers unless something nearer does.
    line: HashSet<ClassId>,
    /// `line` and every class under the owner, each of which may be the one `child` was made from.
    classes: HashSet<ClassId>,
    /// The modules `classes` include: a concern's hook extends its includer, and its `class_methods` are the includer's.
    modules: HashSet<ClassId>,
}

impl Family {
    fn of(index: &SourceContractIndex<'_>, owner: &ClassId) -> Self {
        let mut line = HashSet::default();
        let mut next = Some(owner);
        while let Some(class) = next.filter(|class| line.insert((*class).clone())) {
            next = index.parent(class);
        }
        let mut classes = line.clone();
        let mut pending: Vec<&ClassId> = index.children.get(owner).into_iter().flatten().collect();
        while let Some(class) = pending.pop() {
            if classes.insert(class.clone()) {
                pending.extend(index.children.get(class).into_iter().flatten());
            }
        }
        let modules = with_included(index, classes.iter().flat_map(|class| index.includes(class)).cloned().collect());
        Self { line, classes, modules }
    }

    /// The app's modules some class of the family may be extended with, or `None` where one is not named, or where the
    /// family or such a module may get a method of a `called` name that the index doesn't record.
    fn extended_modules(
        &self,
        app: &App,
        index: &SourceContractIndex<'_>,
        context: &ConstructorMutationContext<'_>,
        called: &HashSet<Symbol>,
    ) -> Option<HashSet<ClassId>> {
        let mut added = Added {
            family: self,
            app,
            index,
            context,
            called,
            modules: HashSet::default(),
            to_instances_of: HashSet::default(),
            to_unknown_instances: false,
            unknown: false,
        };
        crate::lower::for_each_owned_hook_body_ref(app, &mut |owner, body| {
            added.visit(owner.map_or(Object::Other, |owner| Object::Classes(vec![owner.clone()])), false, body)
        });
        // An initializer's `Labels.prepend(Factory)`.
        for mixin in &app.module_mixins {
            added.to_instances_of.extend(added.resolve(mixin.target.as_str()));
        }
        let modules = with_included(index, added.modules);
        (!added.unknown
            && modules.is_disjoint(&added.to_instances_of)
            && (modules.is_empty() || !added.to_unknown_instances))
            .then_some(modules)
    }
}

/// `modules` and the modules they include.
fn with_included(index: &SourceContractIndex<'_>, modules: HashSet<ClassId>) -> HashSet<ClassId> {
    let mut all = HashSet::default();
    let mut pending: Vec<ClassId> = modules.into_iter().collect();
    while let Some(module) = pending.pop() {
        if all.insert(module.clone()) {
            pending.extend(index.includes(&module).iter().cloned());
        }
    }
    all
}

/// The object a call acts on.
#[derive(Clone)]
enum Object {
    Classes(Vec<ClassId>),
    /// None of the app's classes.
    Other,
    /// It may be any of them.
    Unknown,
}

/// The methods the app's calls add to classes, remove or hide, asked of the object each call acts on and not of where it is written.
struct Added<'a> {
    family: &'a Family,
    app: &'a App,
    index: &'a SourceContractIndex<'a>,
    context: &'a ConstructorMutationContext<'a>,
    called: &'a HashSet<Symbol>,
    /// The modules a class of the family may be extended with.
    modules: HashSet<ClassId>,
    /// The owners whose instances get methods the index doesn't record.
    to_instances_of: HashSet<ClassId>,
    to_unknown_instances: bool,
    /// The family may get a method nothing here can name, or lose one.
    unknown: bool,
}

impl Added<'_> {
    fn resolve(&self, spelling: &str) -> Vec<ClassId> {
        let name = spelling.trim_start_matches("::");
        self.context.owner_aliases.resolve(name, name.len() != spelling.len()).cloned().collect()
    }

    /// What `recv` is, and whether the call acts on its singleton class.
    fn object(&self, this: &Object, recv: Option<&Expr>) -> (Object, bool) {
        let Some(recv) = recv else { return (this.clone(), false) };
        match &*recv.node {
            ExprNode::SelfRef => (this.clone(), false),
            ExprNode::Send { recv, method, .. } if method.as_str() == "singleton_class" => (self.object(this, recv.as_ref()).0, true),
            ExprNode::Const { path } => {
                let classes = spelling(recv).map(|name| self.resolve(&name)).unwrap_or_default();
                // `Alias = Plugin; Alias.extend(Labels)`
                let named = |leaf: &Symbol| super::classes(self.app).any(|class| class.constants.iter().any(|(name, _)| name == leaf));
                match classes.is_empty() {
                    false => (Object::Classes(classes), false),
                    true if path.last().is_some_and(named) => (Object::Unknown, false),
                    true => (Object::Other, false),
                }
            }
            _ => (Object::Unknown, false),
        }
    }

    fn visit(&mut self, this: Object, in_singleton: bool, expr: &Expr) {
        if let ExprNode::Send { recv, method, args, block, .. } = &*expr.node {
            self.call(&this, in_singleton || expr.decisions & SINGLETON_BODY != 0, recv.as_ref(), method.as_str(), args);
            if let Some(block) = block
                && matches!(method.as_str(), "class_eval" | "module_eval" | "instance_eval" | "class_exec" | "module_exec" | "instance_exec")
            {
                let (object, singleton) = self.object(&this, recv.as_ref());
                recv.iter().chain(args).for_each(|part| self.visit(this.clone(), in_singleton, part));
                return self.visit(object, singleton, block);
            }
        }
        expr.node.for_each_child(&mut |child| self.visit(this.clone(), in_singleton, child));
    }

    fn call(&mut self, this: &Object, in_singleton: bool, recv: Option<&Expr>, method: &str, args: &[Expr]) {
        if matches!(method, "send" | "public_send" | "__send__") {
            if let Some((name, rest)) = args.split_first().and_then(|(first, rest)| Some((literal_method_name(first)?, rest))) {
                self.call(this, in_singleton, recv, name, rest);
            }
            return;
        }
        let mixes_in = matches!(method, "extend" | "include" | "prepend");
        let defines = match method {
            "define_singleton_method" | "define_method" | "alias_method" => &args[..args.len().min(1)],
            "remove_method" | "undef_method" | "private" | "protected" | "private_class_method" => args,
            "attr" | "attr_reader" | "attr_writer" | "attr_accessor" => args,
            _ if mixes_in => &[],
            _ => return,
        };
        let called = |name: &str| self.called.iter().any(|called| called.as_str().trim_end_matches('=') == name.trim_end_matches('='));
        if !mixes_in && defines.iter().all(|name| literal_method_name(name).is_some_and(|name| !called(name))) {
            return;
        }
        let (object, singleton) = self.object(this, recv);
        let to_itself = matches!(method, "extend" | "define_singleton_method" | "private_class_method") || singleton || (recv.is_none() && in_singleton);
        match &object {
            Object::Other => return,
            Object::Unknown if !to_itself => {
                self.to_unknown_instances = true;
                return;
            }
            Object::Classes(classes) if !to_itself => {
                self.to_instances_of.extend(classes.iter().cloned());
                return;
            }
            Object::Classes(classes) if !classes.iter().any(|class| self.family.classes.contains(class) || self.family.modules.contains(class)) => {
                // In a method of a module, `self` is what the module is mixed into.
                self.to_instances_of.extend(classes.iter().filter(|class| self.index.modules.contains(*class)).cloned());
                return;
            }
            Object::Unknown | Object::Classes(_) => {}
        }
        self.unknown |= !mixes_in;
        for arg in args.iter().filter(|_| mixes_in) {
            match (&*arg.node, spelling(arg), this) {
                (_, Some(name), _) => {
                    let modules = self.resolve(&name);
                    // Another name for a module, or one with no method of its own (`module Labels; prepend Factory; end`),
                    // which isn't in the app.
                    self.unknown |= modules.is_empty() && !leaves_constructors(&name);
                    self.modules.extend(modules.into_iter().filter(|module| self.index.modules.contains(module)));
                }
                (ExprNode::SelfRef, _, Object::Classes(classes)) => self.modules.extend(classes.iter().cloned()),
                _ => self.unknown = true,
            }
        }
    }
}

/// A constant as written, with its leading `::`.
fn spelling(expr: &Expr) -> Option<String> {
    let ExprNode::Const { path } = &*expr.node else { return None };
    Some(path.iter().map(|part| part.as_str()).collect::<Vec<_>>().join("::"))
}
