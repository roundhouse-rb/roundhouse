//! Where Ruby binds a packet no declaration can be named for (#2641): the packet is emitted as written, so only a changed or framework method breaks it.

use crate::App;
use crate::det::HashSet;
use crate::dialect::{MethodDef, MethodReceiver};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};
use crate::ruby_core::{CORE_CONSTANTS, instance_methods};
use crate::ty::Ty;

use super::{SourceContractIndex, association_method, constant_names_class, constant_spelling};

/// `Object`'s methods that call the one their first argument names.
pub(super) fn is_dynamic_send(method: &Symbol) -> bool {
    matches!(method.as_str(), "send" | "public_send" | "__send__")
}

/// The method a dynamic send names in its source, `None` for a name only the run knows.
pub(super) fn sent_name(args: &[Expr]) -> Option<Symbol> {
    match &*args.first()?.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(Symbol::from(value.as_str())),
        _ => None,
    }
}

/// Whether the emitted Ruby binds `call`'s packet as the source does.
pub(super) fn ruby_binds(
    app: &App,
    contracts: &SourceContractIndex<'_>,
    context: Option<(&ClassId, &MethodDef)>,
    call: &Expr,
) -> bool {
    // An association's extension runs on the association, not on the model that writes it.
    let on_self = match &*call.node {
        ExprNode::Send { recv, .. } => recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)),
        _ => true,
    };
    if on_self && context.is_some_and(|(owner, method)| association_method(app, owner, method)) {
        return false;
    }
    let spinel = app.native_library_keywords && !app.native_data_super_keywords;
    match &*call.node {
        // Not on Spinel, whose own `Array.new` or `sub` takes no packet: it refuses the call, or runs it without the block.
        ExprNode::Send { recv: Some(recv), .. } if spinel && is_builtin(contracts, recv) => false,
        ExprNode::Send { recv, method, args, .. } => {
            if !contracts.selector_safe_for_native_keywords(method) || rewritten_by_argument(recv.as_ref(), method) {
                return false;
            }
            let named = if is_dynamic_send(method) { sent_name(args) } else { Some(method.clone()) };
            let Some(selector) = named else { return true };
            if !contracts.selector_safe_for_native_keywords(&selector) || rewritten_by_argument(recv.as_ref(), &selector) {
                return false;
            }
            match recv.as_ref() {
                None => own_send(contracts, context, &selector),
                Some(r) => match &*r.node {
                    ExprNode::SelfRef => own_send(contracts, context, &selector),
                    ExprNode::Const { .. } => sent_to_constant(contracts, context, r, &selector),
                    _ => r.ty.as_ref().is_none_or(|ty| sent_to_type(contracts, context, ty, &selector)),
                },
            }
        }
        ExprNode::Super { .. } => {
            // Not on Spinel: an ancestor outside the program (`StandardError`) refuses `super(**{})` there.
            if spinel {
                return false;
            }
            context.is_some_and(|(owner, enclosing)| {
                contracts.selector_safe_for_native_keywords(&enclosing.name)
                    && classes_running(contracts, owner).is_some_and(|classes| {
                        classes.iter().all(|class| contracts.outside_the_framework(class) && !contracts.data_ancestry(class))
                    })
            })
        }
        _ => false,
    }
}

/// A call a lowering replaces with code written for each argument, though its receiver has no type.
fn rewritten_by_argument(recv: Option<&Expr>, method: &Symbol) -> bool {
    matches!(method.as_str(), "try" | "try!")
        || recv.is_some_and(|r| matches!(&*r.node, ExprNode::Send { method, args, .. } if method.as_str() == "errors" && args.is_empty()))
}

/// The classes whose instances run a method of `owner` that calls `super`: itself, or every class including a module.
fn classes_running(contracts: &SourceContractIndex<'_>, owner: &ClassId) -> Option<Vec<ClassId>> {
    if !contracts.modules.contains(owner) {
        return Some(vec![owner.clone()]);
    }
    let classes: Vec<ClassId> = contracts.family_classes(owner).into_iter().filter(|c| c != owner).collect();
    (!classes.is_empty()).then_some(classes)
}

/// A call on `self`, which runs the method of whichever class of the owner's family the object is of.
fn own_send(contracts: &SourceContractIndex<'_>, context: Option<(&ClassId, &MethodDef)>, selector: &Symbol) -> bool {
    let Some((owner, enclosing)) = context else { return false };
    let side = enclosing.receiver;
    let mut declared = contracts.written_for(owner, selector, side).is_some();
    for class in contracts.family_classes(owner) {
        if contracts.written_for(&class, selector, side).is_some() {
            declared = true;
        } else if !contracts.outside_the_framework(&class) {
            return false;
        }
    }
    (declared || answered_without_declaration(contracts, owner, selector, side))
        && !contracts.anonymous_block_in_family(owner, selector, side)
}

/// What a class answers without declaring it: `Object`'s methods, `Class#new`, whatever its `method_missing` takes.
fn answered_without_declaration(contracts: &SourceContractIndex<'_>, owner: &ClassId, selector: &Symbol, side: MethodReceiver) -> bool {
    if !contracts.outside_the_framework(owner) {
        return false;
    }
    instance_methods::object_reaches(selector.as_str())
        || (side == MethodReceiver::Class && selector.as_str() == "new" && !contracts.modules.contains(owner) && !contracts.data_ancestry(owner))
        || contracts.written_for(owner, &Symbol::from("method_missing"), side).is_some()
}

fn sent_to_constant(contracts: &SourceContractIndex<'_>, context: Option<(&ClassId, &MethodDef)>, recv: &Expr, selector: &Symbol) -> bool {
    let Some(spelled) = constant_spelling(recv) else { return false };
    if let Some(Ty::Class { id, .. }) = recv.ty.as_ref()
        && contracts.is_declared(id)
        && constant_names_class(recv, id)
    {
        return sent_to_class(contracts, id, selector, &[MethodReceiver::Class]);
    }
    if is_ruby_constant(&spelled) {
        // sorbet-runtime's `Array` beside its own `T::Array`: which of the two is meant is not asked, so either must do.
        return (selector.as_str() == "new" || instance_methods::object_answers(selector.as_str()))
            && contracts.declared_as(&spelled).all(|class| {
                contracts.outside_the_framework(class)
                    && !contracts.data_ancestry(class)
                    && !contracts.anonymous_block_in_family(class, selector, MethodReceiver::Class)
            });
    }
    match recv.ty.as_ref() {
        // A constant holding a value, not a class (`HANDLER = ->(a) { a }`).
        Some(ty @ (Ty::Fn(_) | Ty::Str | Ty::Sym | Ty::Int | Ty::Float | Ty::Array { .. } | Ty::Hash { .. })) => {
            sent_to_type(contracts, context, ty, selector)
        }
        _ => false,
    }
}

/// `sides`: both for a value, since a `Ty::Class` is a class or an instance of it.
fn sent_to_class(contracts: &SourceContractIndex<'_>, class: &ClassId, selector: &Symbol, sides: &[MethodReceiver]) -> bool {
    sides.iter().any(|&side| {
        (contracts.written_for(class, selector, side).is_some() || answered_without_declaration(contracts, class, selector, side))
            && !contracts.anonymous_block_in_family(class, selector, side)
    })
}

fn sent_to_type(contracts: &SourceContractIndex<'_>, context: Option<(&ClassId, &MethodDef)>, ty: &Ty, selector: &Symbol) -> bool {
    let core = |class: &str| {
        instance_methods::object_answers(selector.as_str()) || instance_methods::core_value_definers(selector.as_str()).contains(&class)
    };
    match ty {
        Ty::Untyped | Ty::Var { .. } => true,
        Ty::Union { variants } => variants.iter().all(|variant| sent_to_type(contracts, context, variant, selector)),
        // Calling `nil` raises whatever is passed.
        Ty::Nil => true,
        Ty::SelfInstance => own_send(contracts, context, selector),
        Ty::Class { id, .. } if contracts.is_declared(id) => {
            sent_to_class(contracts, id, selector, &[MethodReceiver::Instance, MethodReceiver::Class])
        }
        Ty::Str => core("String"),
        Ty::Sym => core("Symbol"),
        Ty::Int => core("Integer"),
        Ty::Float => core("Float"),
        Ty::Array { .. } | Ty::Tuple { .. } => core("Array"),
        Ty::Hash { .. } => core("Hash"),
        Ty::Fn(_) => matches!(selector.as_str(), "call" | "()" | "yield" | "===" | "[]") || instance_methods::object_answers(selector.as_str()),
        _ => false,
    }
}

/// A class of Ruby's own the program does not reopen, or a value of one.
fn is_builtin(contracts: &SourceContractIndex<'_>, recv: &Expr) -> bool {
    if matches!(&*recv.node, ExprNode::Const { .. }) {
        return constant_spelling(recv).is_some_and(|spelled| is_ruby_constant(&spelled) && contracts.declared_as(&spelled).next().is_none());
    }
    recv.ty.as_ref().is_some_and(|ty| {
        matches!(ty.peel_nilable(), Ty::Str | Ty::Sym | Ty::Int | Ty::Float | Ty::Array { .. } | Ty::Tuple { .. } | Ty::Hash { .. })
    })
}

fn is_ruby_constant(name: &str) -> bool {
    CORE_CONSTANTS.binary_search(&name).is_ok()
}

impl<'a> SourceContractIndex<'a> {
    fn is_declared(&self, class: &ClassId) -> bool {
        self.known_classes.contains(class) || self.modules.contains(class)
    }

    /// The program's classes and modules `name` may spell.
    fn declared_as(&self, name: &str) -> impl Iterator<Item = &ClassId> {
        self.known_classes.iter().chain(&self.modules).filter(move |class| {
            class.0.as_str().strip_suffix(name).is_some_and(|before| before.is_empty() || before.ends_with("::"))
        })
    }

    /// The method a call on `owner` finds, reopened or not: whichever fragment ran last, its parameters are the source's.
    fn written_for(&self, owner: &ClassId, name: &Symbol, side: MethodReceiver) -> Option<&'a MethodDef> {
        self.lookup_line(owner).iter().find_map(|class| {
            let declarations = if side == MethodReceiver::Instance { &self.instance } else { &self.class };
            // An included module's own class-side methods are not the includer's.
            if side == MethodReceiver::Class && class != owner && self.modules.contains(class) {
                return None;
            }
            declarations.get(&(class.clone(), name.clone())).map(|(method, _)| *method)
        })
    }

    /// `owner`, its mixins and its superclasses, nearest first.
    fn lookup_line(&self, owner: &ClassId) -> Vec<ClassId> {
        let mut line = Vec::new();
        let mut pending = vec![owner.clone()];
        while let Some(class) = pending.pop() {
            if line.contains(&class) {
                continue;
            }
            pending.extend(self.parent(&class).cloned());
            pending.extend(self.includes(&class).iter().cloned());
            line.push(class);
        }
        line
    }

    /// The classes, not modules, an object running `owner`'s method may be of.
    fn family_classes(&self, owner: &ClassId) -> Vec<ClassId> {
        let below = self.descendant_positions(owner).iter().map(|&at| self.virtual_owners[at].clone()).collect::<Vec<_>>();
        let mut seen = HashSet::default();
        std::iter::once(owner.clone()).chain(below).filter(|c| !self.modules.contains(c) && seen.insert(c.clone())).collect()
    }

    fn anonymous_block_in_family(&self, owner: &ClassId, name: &Symbol, side: MethodReceiver) -> bool {
        let anonymous = |class: &ClassId, name: &Symbol, side| self.written_for(class, name, side).is_some_and(|m| m.has_anonymous_block);
        std::iter::once(owner.clone()).chain(self.family_classes(owner)).any(|class| {
            anonymous(&class, name, side)
                || (name.as_str() == "new" && side == MethodReceiver::Class && anonymous(&class, &Symbol::from("initialize"), MethodReceiver::Instance))
        })
    }

    /// Whether everything `class` inherits and includes is the program's own plain Ruby or Ruby's.
    pub(super) fn outside_the_framework(&self, class: &ClassId) -> bool {
        self.lookup_line(class).iter().all(|c| {
            if self.is_declared(c) { !self.framework_owners.contains(c) } else { is_ruby_constant(c.0.as_str()) }
        })
    }

    /// A `Data` class takes its arguments through a constructor of its own.
    fn data_ancestry(&self, class: &ClassId) -> bool {
        self.lookup_line(class).iter().any(|c| self.data_factories.contains(c) || self.data_classes.contains(c))
    }
}
