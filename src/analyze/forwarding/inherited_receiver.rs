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
use super::constructor::{ConstructorMutationContext, changes_lookup, leaves_constructors, literal_method_name, local_writes, lookup_primitive};

/// What every class answers with `Module`'s own method, which reads.
const CLASS_READS: &[&str] = &["name", "to_s", "superclass", "ancestors", "instance_methods"];

/// What a class is an instance of.
const CLASS_ANCESTORS: &[&str] = &["Class", "Module", "Object", "Kernel", "BasicObject"];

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
        // `child = Other`: what it is called on is no longer the new class.
        let (written, bound) = local_writes(hook, receiver);
        if !written.is_empty() || bound {
            return called;
        }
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
        // Ruby's own answers where the family defines none: another class's `name` is not what `child.name` runs.
        harmless && (answered || (CLASS_READS.contains(&name.as_str()) && given_the_class(app, hook) && core_answers(app, index, context, name)))
    });
    called
}

/// Whether `Module`'s own `name` is what a class answers with. Not once the app touches a class every class is an instance of,
/// whatever it does there: an alias, a visibility or a `method_missing` changes the answer too. Nor where a module has a
/// `name` that does more than read, as the app may mix it into `Class` where no class body says so.
fn core_answers(app: &App, index: &SourceContractIndex<'_>, context: &ConstructorMutationContext<'_>, name: &Symbol) -> bool {
    let core = |name: &str| CLASS_ANCESTORS.contains(&name.trim_start_matches("::"));
    let mut touched = app.module_mixins.iter().any(|mixin| core(mixin.target.as_str()))
        || super::classes(app).any(|class| {
            class.constants().any(|(_, value)| acts_on_core(value) || spelling(value).is_some_and(|name| core(&name)))
                || core(class.name.0.as_str()) && (class.has_methods() || class.includes().next().is_some() || class.has_calls() || !class.conditional_definitions.is_empty())
        });
    crate::lower::for_each_owned_hook_body_ref(app, &mut |_, body| touched = touched || acts_on_core(body));
    fn in_program(items: &[crate::app::ProgramItem]) -> bool {
        items.iter().any(|item| match item {
            crate::app::ProgramItem::Statement(expr) => acts_on_core(expr),
            crate::app::ProgramItem::Branch { condition, then_items, else_items, .. } => acts_on_core(condition) || in_program(then_items) || in_program(else_items),
            _ => false,
        })
    }
    touched = touched || app.boot_program.iter().any(acts_on_core) || app.file_programs.iter().any(|program| in_program(&program.items));
    !touched
        && !super::methods(app).any(|(class, method)| {
            method.name == *name
                && method.receiver == MethodReceiver::Instance
                && index.modules.contains(class)
                // A private one is not what `child.name` runs: `method_missing` is.
                && (method.visibility != MethodVisibility::Public
                    || method.params.iter().filter_map(|param| param.default.as_ref()).chain([&method.body]).any(hands_over_self)
                    || changes_lookup(method, context))
        })
}

/// `Class.include(Names)`, `Object.class_eval { … }`, `Module.send(:alias_method, …)`, `&Class.method(:include)`, or another
/// name for such a class. Not any call: `Kernel.warn` and `Object.const_get` change nothing of the class.
fn acts_on_core(expr: &Expr) -> bool {
    let core = |expr: &Expr| spelling(expr).is_some_and(|name| CLASS_ANCESTORS.contains(&name.trim_start_matches("::")));
    let changes = |method: &str| {
        lookup_primitive(method)
            || method.starts_with("attr")
            || matches!(
                method,
                "private" | "public" | "protected" | "module_function" | "refine" | "using" | "singleton_class" | "private_class_method"
                    | "public_class_method" | "method" | "public_method" | "tap" | "then" | "yield_self" | "instance_variable_set" | "eval"
            )
    };
    let here = match &*expr.node {
        ExprNode::Send { recv: Some(recv), method, .. } => core(recv) && changes(method.as_str()),
        ExprNode::MethodRef { recv: Some(recv), name } => core(recv) && changes(name.as_str()),
        ExprNode::Assign { value, .. } => core(value),
        _ => false,
    };
    let mut found = here;
    expr.node.for_each_child(&mut |child| found = found || acts_on_core(child));
    found
}

/// Whether `hook`'s one parameter is surely the new class: no `inherited`, a module's included, hands its ancestors' anything else.
fn given_the_class(app: &App, hook: &MethodDef) -> bool {
    fn other(expr: &Expr, given: Option<&Symbol>) -> bool {
        if let ExprNode::Super { args: Some(args), .. } = &*expr.node
            && !matches!(args.as_slice(), [only] if matches!(&*only.node, ExprNode::Var { name, .. } if Some(name) == given))
        {
            return true;
        }
        let mut found = false;
        expr.node.for_each_child(&mut |child| found = found || other(child, given));
        found
    }
    let [param] = hook.params.as_slice() else { return false };
    !param.rest
        && !param.keyword
        && !param.forwarding
        && !super::methods(app).filter(|(_, method)| method.name.as_str() == "inherited").any(|(_, method)| {
            let given = method.params.first().map(|param| &param.name);
            let rewritten = given.is_some_and(|given| {
                let (written, bound) = local_writes(method, given);
                !written.is_empty() || bound
            });
            rewritten || other(&method.body, given)
        })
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
                let named = |leaf: &Symbol| super::classes(self.app).any(|class| class.constants().any(|(name, _)| name == leaf));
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
