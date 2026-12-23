//! Prism declaration collection and lexical traversal. Use-context syntax is
//! classified separately; only policy interprets the resulting typed facts.

use super::super::super::util::{constant_id_str, flatten_statements, symbol_or_string_value, symbol_value};
use super::super::super::{expr, library_class, prism};
use super::{
    EnumConstant, EnumConstants, ScopedName, SourceFact, SurfaceUse, ValueContext, context,
};
use crate::expr::Literal;
use ruby_prism::Node;

use crate::ingest::prism_api::PrismLocation;

#[derive(Clone, Copy)]
enum SourceKind {
    Inputs,
    Mutations,
    /// A source that runs at boot, before models load and routes are
    /// drawn (`config/initializers`): it admits no constant input, but a
    /// constant it writes or mutates no longer has the input's value.
    Boot,
}

impl EnumConstants {
    pub(in crate::ingest) fn record(&mut self, source: &[u8], file: &str) {
        self.collect(source, file, SourceKind::Inputs, false);
    }

    /// `record` for a second table over sources the pipeline already
    /// parses and diagnoses (the routes' constants): the same inputs,
    /// without a second set of parse errors.
    pub(in crate::ingest) fn record_again(&mut self, source: &[u8], file: &str) {
        self.collect(source, file, SourceKind::Inputs, true);
    }

    /// Observe nonlibrary sources without admitting new constant inputs.
    pub(in crate::ingest) fn record_mutations(&mut self, source: &[u8], file: &str) {
        self.collect(source, file, SourceKind::Mutations, true);
    }

    /// Observe a source that runs at boot (an initializer) before the
    /// folds: it admits no input, and a constant it reassigns, mutates,
    /// or names in `const_set` / `remove_const` is tainted
    /// ([`super::super::ConstTaint::scan_boot`]). Its own top-level
    /// `NAME = …` defines a top-level name and taints no other owner's.
    pub(in crate::ingest) fn record_boot(&mut self, source: &[u8], file: &str) {
        self.collect(source, file, SourceKind::Boot, true);
    }

    fn collect(&mut self, source: &[u8], file: &str, kind: SourceKind, silent: bool) {
        struct Collector<'a, 'pr> {
            constants: &'a mut EnumConstants,
            file: &'a str,
            kind: SourceKind,
            nesting: Vec<String>,
            parents: Vec<Node<'pr>>,
            /// Offsets of the plain `NAME = …` writes at a file's or a
            /// body's top level, the one write a constant may have.
            direct_writes: crate::det::HashSet<usize>,
            /// Namespaces already recorded before this boot file ran, so a
            /// brand-new class/module defined by the initializer itself can be
            /// distinguished from a reopen of an application namespace.
            preexisting_namespaces: crate::det::HashSet<String>,
        }
        impl Collector<'_, '_> {
            /// A `send(kind, …)` a constant list guards, deferred to
            /// [`EnumConstants::finish`] instead of reflecting on the owner now.
            fn defer_guarded_send(&mut self, call: &ruby_prism::CallNode<'_>) -> bool {
                let Some(owner) = self.nesting.last() else { return false };
                let Some((list, dispatch_method)) =
                    super::super::send_guarded_by_constant_list(call, &self.parents)
                else {
                    return false;
                };
                self.constants.guarded_sends.push((owner.clone(), list, dispatch_method));
                true
            }

            fn scoped(&self, path: String) -> ScopedName {
                ScopedName {
                    path,
                    owners: self.nesting.iter().rev().cloned().collect(),
                }
            }

            fn record_reference(&mut self, node: &Node<'_>) {
                if node.as_self_node().is_some() {
                    if let Some(owner) = self.nesting.last() {
                        // Uncertain self does not get a guessed identity. It
                        // makes the enclosing candidate vocabulary unprovable.
                        let role = if context::namespace_body(&self.parents) {
                            context::value(&self.parents, node)
                        } else {
                            ValueContext::Unmodeled
                        };
                        self.constants.facts.push(SourceFact::Use {
                            subject: self.scoped(format!("::{owner}")),
                            context: SurfaceUse::Reference(role),
                        });
                    }
                }
                if let Some(call) = node.as_call_node() {
                    let implicit = call.receiver().is_none();
                    // Canonical annotations return their first argument; its
                    // original references/type arguments are still visited.
                    let assertion = expr::sorbet_assertion_argument(node).is_some();
                    // The only implicit declaration exemptions use the shared
                    // literal projection or admitted Rails mapping recognizer.
                    let declaration = implicit
                        && (self.nesting.last().is_some_and(|owner| {
                            matches!(
                                self.constants.values.get(owner),
                                Some(EnumConstant::Sorbet { .. })
                            )
                        }) || super::super::enum_declaration(&call).is_some_and(|declaration| {
                            super::super::serialized_enum_receiver(&declaration.mapping).is_some()
                        }));
                    let path = call
                        .receiver()
                        .and_then(|r| EnumConstants::path(&r))
                        .or_else(|| {
                            (context::namespace_body(&self.parents)
                                && (implicit
                                    || call.receiver().is_some_and(|r| r.as_self_node().is_some())))
                            .then(|| self.nesting.last().map(|owner| format!("::{owner}")))
                            .flatten()
                        });
                    if let Some(path) = path.filter(|_| !assertion && !declaration) {
                        self.constants.facts.push(SourceFact::Use {
                            subject: self.scoped(path),
                            context: SurfaceUse::Call {
                                method: constant_id_str(&call.name()).to_string(),
                                result: context::value(&self.parents, node),
                            },
                        });
                    }
                }
                if let Some((path, role)) = context::reference(&self.parents, node) {
                    self.constants.facts.push(SourceFact::Use {
                        subject: self.scoped(path),
                        context: SurfaceUse::Reference(role),
                    });
                }
            }
        }
        impl Collector<'_, '_> {
            /// What may define or replace a class method an `enum` defines
            /// ([`super::derived`]). Over-approximate: an owner is named
            /// by its last segment, and an unknown receiver opens every
            /// owner.
            fn record_singleton(&mut self, node: &Node<'_>) {
                let full_owner = self.nesting.last().cloned();
                let owner = full_owner
                    .as_deref()
                    .map(|name| name.rsplit("::").next().unwrap_or(name).to_string());
                let constants = &mut *self.constants;
                let is_core_owner = |name: &str| {
                    matches!(name, "Object" | "Module" | "Class" | "Kernel" | "BasicObject")
                };
                let is_guard_predicate_owner = |name: &str| {
                    matches!(name, "Array" | "Enumerable" | "Symbol")
                };
                let is_guard_predicate_method = |name: &str| {
                    matches!(name, "include?" | "member?" | "exclude?" | "==" | "eql?" | "freeze")
                };
                let is_dispatch_method = |name: &str| {
                    matches!(name, "send" | "__send__" | "public_send")
                };
                // Inside `x.instance_eval do … end` (or `class_eval`, …)
                // `self` is whatever `x` is: a definition there may land
                // on any owner, so it is known by name only.
                let in_eval = self.parents.windows(2).any(|pair| {
                    matches!(&pair[1], Node::BlockNode { .. })
                        && pair[0].as_call_node().is_some_and(|call| {
                            super::derived::EVAL_METHODS.contains(&constant_id_str(&call.name()).as_ref())
                        })
                });
                let nested_in_callable = self
                    .parents
                    .iter()
                    .rev()
                    .take_while(|p| !matches!(p, Node::ClassNode { .. } | Node::ModuleNode { .. }))
                    .any(|p| matches!(p, Node::DefNode { .. } | Node::BlockNode { .. } | Node::LambdaNode { .. }));
                let mark_guarded_target = |receiver: Option<Node<'_>>,
                                           owner: &Option<String>,
                                           in_eval: bool,
                                           constants: &mut EnumConstants| {
                    if (in_eval || nested_in_callable) && receiver.as_ref().is_none_or(|r| r.as_self_node().is_some()) {
                        constants.unknown_guarded_send_methods = true;
                        return;
                    }
                    match receiver {
                        None => match owner {
                            Some(o) if !is_core_owner(o) => {
                                constants.guarded_send_uncertain_owners.insert(o.clone());
                            }
                            _ => constants.unknown_guarded_send_methods = true,
                        },
                        Some(r) if r.as_self_node().is_some() => match owner {
                            Some(o) if !is_core_owner(o) => {
                                constants.guarded_send_uncertain_owners.insert(o.clone());
                            }
                            _ => constants.unknown_guarded_send_methods = true,
                        },
                        Some(r) => match EnumConstants::path(&r) {
                            Some(path) => {
                                let last = path.rsplit("::").next().unwrap_or(&path);
                                if is_core_owner(last) {
                                    constants.unknown_guarded_send_methods = true;
                                } else {
                                    constants.guarded_send_uncertain_owners.insert(last.to_string());
                                }
                            }
                            None => constants.unknown_guarded_send_methods = true,
                        },
                    }
                };
                // The innermost `class << x` around this node, if any,
                // before any nested def/class (a scope boundary).
                let singleton = self.parents.iter().rev().find_map(|parent| match parent {
                    Node::SingletonClassNode { .. } => Some(Some(parent.as_singleton_class_node().unwrap())),
                    Node::DefNode { .. } | Node::ClassNode { .. } | Node::ModuleNode { .. } => Some(None),
                    _ => None,
                }).flatten();
                let on_self = |expression: &Node<'_>| expression.as_self_node().is_some();
                if let Some(def) = node.as_def_node() {
                    let method = constant_id_str(&def.name()).to_string();
                    if (is_guard_predicate_method(&method)
                        && (in_eval
                            || (def.receiver().is_none()
                                && owner
                                    .as_deref()
                                    .is_none_or(|o| is_guard_predicate_owner(o) || is_core_owner(o)))))
                        || (is_dispatch_method(&method)
                            && (in_eval
                                || (def.receiver().is_none()
                                    && owner.as_deref().is_none_or(is_core_owner))))
                    {
                        constants.guard_predicate_overridden = true;
                    }
                    if in_eval {
                        constants.uncertain_singleton_methods.insert(method);
                        return;
                    }
                    let direct_in_owner = matches!(
                        self.parents.as_slice(),
                        [.., Node::ClassNode { .. } | Node::ModuleNode { .. }, Node::StatementsNode { .. }]
                    );
                    let direct_in_own_singleton = matches!(
                        self.parents.as_slice(),
                        [.., Node::ClassNode { .. } | Node::ModuleNode { .. }, Node::StatementsNode { .. }, Node::SingletonClassNode { .. }, Node::StatementsNode { .. }]
                    );
                    match (def.receiver(), &singleton, &owner) {
                        // Inside `class << self`, `def self.m` defines a method on the
                        // singleton-class object (`Owner.singleton_class.m`), not on
                        // `Owner` itself — unless nested inside a callable that could
                        // execute with another receiver.
                        (Some(receiver), Some(_), _) if receiver.as_self_node().is_some() => {
                            if nested_in_callable {
                                constants.uncertain_singleton_methods.insert(method);
                            }
                        }
                        (Some(receiver), None, Some(owner)) if receiver.as_self_node().is_some() => {
                            if matches!(self.kind, SourceKind::Inputs) {
                                if direct_in_owner
                                    && let Some(full) = &full_owner
                                {
                                    if super::super::guarded_target_body_is_safe(&def) {
                                        constants.full_singleton_methods.insert((full.clone(), method.clone()));
                                    } else {
                                        constants.unsafe_singleton_methods.insert((full.clone(), method.clone()));
                                        constants.singleton_aliased_methods.insert((owner.clone(), method.clone()));
                                    }
                                } else {
                                    // A non-direct `def self.…` (inside `if`, a block, or a
                                    // `def`) can replace an earlier safe direct definition on
                                    // this owner, or (inside a callable) install on another
                                    // receiver altogether.
                                    if let Some(full) = &full_owner {
                                        constants.unsafe_singleton_methods.insert((full.clone(), method.clone()));
                                    }
                                    constants.singleton_aliased_methods.insert((owner.clone(), method.clone()));
                                    if nested_in_callable {
                                        constants.uncertain_singleton_methods.insert(method.clone());
                                    }
                                }
                            } else {
                                constants.guarded_send_uncertain_owners.insert(owner.clone());
                                if nested_in_callable {
                                    constants.uncertain_singleton_methods.insert(method.clone());
                                }
                            }
                            constants.singleton_methods.insert((owner.clone(), method));
                        }
                        (Some(receiver), None, None) if receiver.as_self_node().is_some() => {
                            if nested_in_callable {
                                constants.uncertain_singleton_methods.insert(method);
                            }
                        }
                        (Some(_), _, _) => {
                            constants.uncertain_singleton_methods.insert(method);
                        }
                        (None, Some(class), Some(owner)) if on_self(&class.expression()) => {
                            if matches!(self.kind, SourceKind::Inputs) {
                                if direct_in_own_singleton
                                    && let Some(full) = &full_owner
                                {
                                    if super::super::guarded_target_body_is_safe(&def) {
                                        constants.full_singleton_methods.insert((full.clone(), method.clone()));
                                    } else {
                                        constants.unsafe_singleton_methods.insert((full.clone(), method.clone()));
                                        constants.singleton_aliased_methods.insert((owner.clone(), method.clone()));
                                    }
                                } else {
                                    if let Some(full) = &full_owner {
                                        constants.unsafe_singleton_methods.insert((full.clone(), method.clone()));
                                    }
                                    constants.singleton_aliased_methods.insert((owner.clone(), method.clone()));
                                    if nested_in_callable {
                                        constants.uncertain_singleton_methods.insert(method.clone());
                                    }
                                }
                            } else {
                                constants.guarded_send_uncertain_owners.insert(owner.clone());
                                if nested_in_callable {
                                    constants.uncertain_singleton_methods.insert(method.clone());
                                }
                            }
                            constants.singleton_methods.insert((owner.clone(), method));
                        }
                        (None, Some(_), _) => {
                            constants.uncertain_singleton_methods.insert(method);
                        }
                        (None, None, _) => {}
                    }
                    return;
                }
                // Whether `node` sits inside any `class << …` without an
                // intervening class/module boundary (so even an `alias_method`
                // inside a `def` in `class << self` targets the singleton table).
                let in_singleton_class = self.parents.iter().rev().find_map(|parent| match parent {
                    Node::SingletonClassNode { .. } => Some(Some(parent.as_singleton_class_node().unwrap())),
                    Node::ClassNode { .. } | Node::ModuleNode { .. } => Some(None),
                    _ => None,
                }).flatten();
                let record_alias_or_define = |method_kind: &str,
                                              target_name: String,
                                              receiver: Option<Node<'_>>,
                                              owner: &Option<String>,
                                              in_eval: bool,
                                              in_singleton: Option<&ruby_prism::SingletonClassNode<'_>>,
                                              constants: &mut EnumConstants| {
                    let is_singleton_op = method_kind == "define_singleton_method";
                    if (in_eval || nested_in_callable) && receiver.as_ref().is_none_or(|r| r.as_self_node().is_some()) {
                        constants.global_aliased_methods.insert(target_name);
                        return;
                    }
                    if receiver.as_ref().is_none_or(|r| r.as_self_node().is_some()) {
                        if is_singleton_op {
                            match owner {
                                Some(o) if !is_core_owner(o) => {
                                    constants.singleton_aliased_methods.insert((o.clone(), target_name));
                                }
                                _ => {
                                    constants.global_aliased_methods.insert(target_name);
                                }
                            }
                        } else if let Some(sc) = in_singleton {
                            if on_self(&sc.expression()) {
                                match owner {
                                    Some(o) if !is_core_owner(o) => {
                                        constants.singleton_aliased_methods.insert((o.clone(), target_name));
                                    }
                                    _ => {
                                        constants.global_aliased_methods.insert(target_name);
                                    }
                                }
                            } else if let Some(path) = EnumConstants::path(&sc.expression()) {
                                let last = path.rsplit("::").next().unwrap_or(&path);
                                if is_core_owner(last) {
                                    constants.global_aliased_methods.insert(target_name);
                                } else {
                                    constants.singleton_aliased_methods.insert((last.to_string(), target_name));
                                }
                            } else {
                                constants.global_aliased_methods.insert(target_name);
                            }
                        } else {
                            // Instance-method table of the enclosing class/module:
                            // only core classes sit on a module/class singleton's
                            // ancestor chain; unrelated non-core instance tables do not.
                            if owner.as_deref().is_none_or(is_core_owner) {
                                constants.global_aliased_methods.insert(target_name);
                            }
                        }
                    } else if let Some(r) = receiver {
                        match EnumConstants::path(&r) {
                            Some(path) => {
                                let last = path.rsplit("::").next().unwrap_or(&path);
                                if is_core_owner(last) {
                                    constants.global_aliased_methods.insert(target_name);
                                } else if is_singleton_op {
                                    constants.singleton_aliased_methods.insert((last.to_string(), target_name));
                                }
                            }
                            None => {
                                // Unknown receiver (e.g. `Operation.singleton_class.alias_method`
                                // or `x.alias_method`): conservatively record globally.
                                constants.global_aliased_methods.insert(target_name);
                            }
                        }
                    }
                };
                if let Some(undef) = node.as_undef_node() {
                    if let [.., Node::SingletonClassNode { .. }, Node::StatementsNode { .. }] = self.parents.as_slice()
                        && let Some(owner) = &owner
                    {
                        constants.open_singletons.insert(owner.clone());
                    }
                    let affects_guard_pred = in_eval
                        || nested_in_callable
                        || owner.as_deref().is_none_or(|o| is_guard_predicate_owner(o) || is_core_owner(o));
                    for name_node in undef.names().iter() {
                        let name = symbol_value(&name_node);
                        if affects_guard_pred
                            && name
                                .as_deref()
                                .is_none_or(|n| is_guard_predicate_method(n) || is_dispatch_method(n))
                        {
                            constants.guard_predicate_overridden = true;
                        }
                        if let Some(name) = name {
                            record_alias_or_define("undef", name, None, &owner, in_eval, in_singleton_class.as_ref(), constants);
                        } else {
                            mark_guarded_target(None, &owner, in_eval, constants);
                        }
                    }
                    return;
                }
                if let Some(alias) = node.as_alias_method_node() {
                    if let [.., Node::SingletonClassNode { .. }, Node::StatementsNode { .. }] = self.parents.as_slice()
                        && let Some(owner) = &owner
                    {
                        constants.open_singletons.insert(owner.clone());
                    }
                    if in_eval
                        || nested_in_callable
                        || owner.as_deref().is_none_or(|o| is_guard_predicate_owner(o) || is_core_owner(o))
                    {
                        if symbol_value(&alias.new_name())
                            .as_deref()
                            .is_none_or(|n| is_guard_predicate_method(n) || is_dispatch_method(n))
                        {
                            constants.guard_predicate_overridden = true;
                        }
                    }
                    if let Some(name) = symbol_value(&alias.new_name()) {
                        record_alias_or_define("alias", name, None, &owner, in_eval, in_singleton_class.as_ref(), constants);
                    } else {
                        mark_guarded_target(None, &owner, in_eval, constants);
                    }
                    return;
                }
                if let Some(class) = node.as_singleton_class_node() {
                    let expression = class.expression();
                    if !on_self(&expression) {
                        match EnumConstants::path(&expression) {
                            Some(path) => {
                                constants.open_singletons.insert(path.rsplit("::").next().unwrap_or(&path).to_string());
                            }
                            None => constants.singletons_unknown = true,
                        }
                    }
                    return;
                }
                // Anything but a `def` directly inside `class << self`
                // (`attr_reader`, `alias`, `define_method`, `prepend`).
                if let [.., Node::SingletonClassNode { .. }, Node::StatementsNode { .. }] = self.parents.as_slice()
                    && let Some(owner) = &owner
                {
                    constants.open_singletons.insert(owner.clone());
                }
                let Some(call) = node.as_call_node() else { return };
                let mut method = constant_id_str(&call.name()).to_string();
                let mut args: Vec<Node<'_>> =
                    call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
                // `x.send(:define_singleton_method, :name)` is the call it names.
                if matches!(method.as_str(), "send" | "__send__" | "public_send")
                    && let Some(sent) = args.first().and_then(symbol_or_string_value)
                {
                    method = sent;
                    args.remove(0);
                }
                let touches_predicate_owner = match call.receiver() {
                    None => in_eval || owner.as_deref().is_some_and(is_guard_predicate_owner),
                    Some(r) if r.as_self_node().is_some() => in_eval || owner.as_deref().is_some_and(is_guard_predicate_owner),
                    Some(r) => EnumConstants::path(&r)
                        .and_then(|p| p.rsplit("::").next().map(is_guard_predicate_owner))
                        .unwrap_or(true),
                };
                let touches_predicate_or_core = touches_predicate_owner
                    || match call.receiver() {
                        None => owner.as_deref().is_none_or(is_core_owner),
                        Some(r) if r.as_self_node().is_some() => owner.as_deref().is_none_or(is_core_owner),
                        Some(r) => EnumConstants::path(&r)
                            .and_then(|p| p.rsplit("::").next().map(is_core_owner))
                            .unwrap_or(true),
                    };
                let touches_predicate_or_core_or_rebindable = touches_predicate_or_core
                    || (nested_in_callable && call.receiver().is_none_or(|r| r.as_self_node().is_some()));
                if matches!(method.as_str(), "alias_method" | "define_method")
                    && touches_predicate_or_core_or_rebindable
                    && args
                        .first()
                        .and_then(symbol_or_string_value)
                        .as_deref()
                        .is_none_or(|n| is_guard_predicate_method(n) || is_dispatch_method(n))
                {
                    constants.guard_predicate_overridden = true;
                } else if matches!(
                    method.as_str(),
                    "send"
                        | "__send__"
                        | "public_send"
                        | "include"
                        | "prepend"
                        | "class_eval"
                        | "module_eval"
                        | "class_exec"
                        | "module_exec"
                        | "instance_eval"
                        | "instance_exec"
                ) && touches_predicate_owner
                {
                    constants.guard_predicate_overridden = true;
                } else if method == "refine" {
                    let refines_predicate_or_core = args
                        .first()
                        .and_then(EnumConstants::path)
                        .is_none_or(|p| {
                            let last = p.rsplit("::").next().unwrap_or(&p);
                            is_guard_predicate_owner(last) || is_core_owner(last)
                        });
                    if refines_predicate_or_core {
                        constants.guard_predicate_overridden = true;
                    }
                }
                // Untracked reflection inside an owner's own body (e.g.
                // `def self.helper; eval('const_set(...)'); end` called by a
                // guarded target) disqualifies that owner from guarded-send
                // exemption; inside a core ancestor (`Module`, `Object`, …),
                // `*_eval`, or a top-level `def`, it can be inherited by any
                // guarded owner.
                if matches!(
                    method.as_str(),
                    "eval"
                        | "binding"
                        | "autoload"
                        | "require"
                        | "require_relative"
                        | "load"
                        | "method"
                        | "public_method"
                        | "singleton_method"
                        | "instance_method"
                        | "public_instance_method"
                ) {
                    let top_level_def = owner.is_none()
                        && self.parents.iter().any(|p| p.as_def_node().is_some());
                    let top_level_non_require = owner.is_none()
                        && !matches!(method.as_str(), "require" | "require_relative" | "load" | "autoload");
                    if in_eval
                        || top_level_def
                        || top_level_non_require
                        || owner.as_deref().is_some_and(is_core_owner)
                    {
                        constants.unknown_guarded_send_methods = true;
                    } else if let Some(o) = &owner {
                        constants.guarded_send_uncertain_owners.insert(o.clone());
                    }
                }
                if matches!(method.as_str(), "alias_method" | "define_method" | "define_singleton_method") {
                    if let Some(name) = args.first().and_then(symbol_or_string_value) {
                        record_alias_or_define(&method, name, call.receiver(), &owner, in_eval, in_singleton_class.as_ref(), constants);
                    } else {
                        mark_guarded_target(call.receiver(), &owner, in_eval, constants);
                    }
                } else if matches!(method.as_str(), "remove_method" | "undef_method") {
                    if touches_predicate_or_core_or_rebindable
                        && (args.is_empty()
                            || args.iter().any(|a| {
                                symbol_or_string_value(a)
                                    .as_deref()
                                    .is_none_or(|n| is_guard_predicate_method(n) || is_dispatch_method(n))
                            }))
                    {
                        constants.guard_predicate_overridden = true;
                    }
                    if !args.is_empty() && args.iter().all(|a| symbol_or_string_value(a).is_some()) {
                        for arg in &args {
                            if let Some(name) = symbol_or_string_value(arg) {
                                record_alias_or_define(&method, name, call.receiver(), &owner, in_eval, in_singleton_class.as_ref(), constants);
                            }
                        }
                    } else {
                        mark_guarded_target(call.receiver(), &owner, in_eval, constants);
                    }
                } else if method == "extend" {
                    mark_guarded_target(call.receiver(), &owner, in_eval, constants);
                } else if matches!(method.as_str(), "private_class_method" | "private" | "protected") {
                    let is_singleton_vis = method == "private_class_method";
                    // A receiverless, argument-free `private` / `protected` outside
                    // `class << …` and `*_eval` sets only the lexical default for
                    // subsequent instance `def`s in that table, never existing
                    // singleton methods on another owner.
                    let lexical_section_default = !is_singleton_vis
                        && args.is_empty()
                        && !in_eval
                        && in_singleton_class.is_none()
                        && call.receiver().is_none();
                    let affects_singleton = !lexical_section_default
                        && (is_singleton_vis
                            || in_singleton_class.is_some()
                            || in_eval
                            || (nested_in_callable && call.receiver().is_none_or(|r| r.as_self_node().is_some()))
                            || call.receiver().is_some()
                            || owner.as_deref().is_none_or(is_core_owner));
                    if affects_singleton {
                        let mark_non_public_owner = |receiver: Option<Node<'_>>, constants: &mut EnumConstants| {
                            if (in_eval || nested_in_callable)
                                && receiver.as_ref().is_none_or(|r| r.as_self_node().is_some())
                            {
                                constants.unknown_non_public_methods = true;
                                return;
                            }
                            match receiver {
                                None => match &owner {
                                    Some(o) if !is_core_owner(o) => {
                                        constants.non_public_owners.insert(o.clone());
                                    }
                                    _ => constants.unknown_non_public_methods = true,
                                },
                                Some(r) if r.as_self_node().is_some() => match &owner {
                                    Some(o) if !is_core_owner(o) => {
                                        constants.non_public_owners.insert(o.clone());
                                    }
                                    _ => constants.unknown_non_public_methods = true,
                                },
                                Some(r) => match EnumConstants::path(&r) {
                                    Some(path) => {
                                        let last = path.rsplit("::").next().unwrap_or(&path);
                                        if is_core_owner(last) {
                                            constants.unknown_non_public_methods = true;
                                        } else {
                                            constants.non_public_owners.insert(last.to_string());
                                        }
                                    }
                                    None => constants.unknown_non_public_methods = true,
                                },
                            }
                        };
                        if args.is_empty() {
                            mark_non_public_owner(call.receiver(), constants);
                        } else {
                            let mut any_dynamic = false;
                            for arg in &args {
                                let Some(name) = symbol_or_string_value(arg) else {
                                    any_dynamic = true;
                                    continue;
                                };
                                if (in_eval || nested_in_callable)
                                    && call.receiver().as_ref().is_none_or(|r| r.as_self_node().is_some())
                                {
                                    constants.global_non_public_methods.insert(name);
                                } else if call.receiver().as_ref().is_none_or(|r| r.as_self_node().is_some()) {
                                    if is_singleton_vis {
                                        match &owner {
                                            Some(o) if !is_core_owner(o) => {
                                                constants.non_public_singleton_methods.insert((o.clone(), name));
                                            }
                                            _ => {
                                                constants.global_non_public_methods.insert(name);
                                            }
                                        }
                                    } else if let Some(sc) = &in_singleton_class {
                                        if on_self(&sc.expression()) {
                                            match &owner {
                                                Some(o) if !is_core_owner(o) => {
                                                    constants.non_public_singleton_methods.insert((o.clone(), name));
                                                }
                                                _ => {
                                                    constants.global_non_public_methods.insert(name);
                                                }
                                            }
                                        } else if let Some(path) = EnumConstants::path(&sc.expression()) {
                                            let last = path.rsplit("::").next().unwrap_or(&path);
                                            if is_core_owner(last) {
                                                constants.global_non_public_methods.insert(name);
                                            } else {
                                                constants.non_public_singleton_methods.insert((last.to_string(), name));
                                            }
                                        } else {
                                            constants.global_non_public_methods.insert(name);
                                        }
                                    } else if owner.as_deref().is_none_or(is_core_owner) {
                                        constants.global_non_public_methods.insert(name);
                                    }
                                } else if let Some(r) = call.receiver() {
                                    match EnumConstants::path(&r) {
                                        Some(path) => {
                                            let last = path.rsplit("::").next().unwrap_or(&path);
                                            if is_core_owner(last) {
                                                constants.global_non_public_methods.insert(name);
                                            } else if is_singleton_vis {
                                                constants.non_public_singleton_methods.insert((last.to_string(), name));
                                            }
                                        }
                                        None => {
                                            constants.global_non_public_methods.insert(name);
                                        }
                                    }
                                }
                            }
                            if any_dynamic {
                                mark_non_public_owner(call.receiver(), constants);
                            }
                        }
                    }
                } else if matches!(method.as_str(), "include" | "prepend") {
                    let touches_core = match call.receiver() {
                        None => in_eval || owner.as_deref().is_none_or(is_core_owner),
                        Some(r) if r.as_self_node().is_some() => in_eval || owner.as_deref().is_none_or(is_core_owner),
                        Some(r) => EnumConstants::path(&r)
                            .and_then(|p| p.rsplit("::").next().map(is_core_owner))
                            .unwrap_or(false),
                    };
                    if touches_core {
                        constants.unknown_guarded_send_methods = true;
                    }
                }
                if super::derived::SINGLETON_METHODS.contains(&method.as_str()) {
                    // `define_singleton_method(:name)` on any receiver.
                    let named = args.first().and_then(symbol_or_string_value);
                    let named = named.is_some_and(|name| {
                        constants.uncertain_singleton_methods.insert(name);
                        true
                    });
                    if in_eval && call.receiver().is_none_or(|receiver| receiver.as_self_node().is_some()) {
                        if !named {
                            constants.singletons_unknown = true;
                        }
                        return;
                    }
                    match call.receiver() {
                        None => {
                            if let Some(owner) = &owner {
                                constants.open_singletons.insert(owner.clone());
                            }
                        }
                        Some(receiver) if receiver.as_self_node().is_some() => {
                            if let Some(owner) = &owner {
                                constants.open_singletons.insert(owner.clone());
                            }
                        }
                        Some(receiver) => match EnumConstants::path(&receiver) {
                            Some(path) => {
                                constants.open_singletons.insert(path.rsplit("::").next().unwrap_or(&path).to_string());
                            }
                            None => constants.singletons_unknown = true,
                        },
                    }
                }
                // An `enum` anywhere but directly in a class body (a
                // block, a conditional, a concern's `included do`) may
                // define its class method on some owner this pass does
                // not follow.
                // A consumed (non-input) source is read after the models:
                // its declarations are never recorded, only marked.
                if let Some(declaration) = super::super::enum_declaration(&call)
                    && (!matches!(self.kind, SourceKind::Inputs)
                        || !matches!(self.parents.as_slice(), [.., Node::ClassNode { .. }, Node::StatementsNode { .. }]))
                {
                    constants
                        .uncertain_enum_methods
                        .insert(crate::naming::pluralize_snake(&declaration.column));
                }
            }
        }
        impl<'pr> ruby_prism::Visit<'pr> for Collector<'_, 'pr> {
            fn visit_branch_node_enter(&mut self, node: Node<'pr>) {
                // Classifier receives ancestors only, identically for branches
                // and leaves. Push/pop below is solely the traversal contract.
                self.record_reference(&node);
                self.record_singleton(&node);
                self.constants.record_ancestor_target(&node, &self.parents, &self.nesting);
                let direct = matches!(self.kind, SourceKind::Inputs)
                    && self.parents.iter().all(|parent| {
                        matches!(
                            parent,
                            Node::ProgramNode { .. }
                                | Node::StatementsNode { .. }
                                | Node::ClassNode { .. }
                                | Node::ModuleNode { .. }
                        )
                    });
                self.constants.record_write(&node, &self.nesting, direct);
                // A boot source's program-level `NAME = …` (or a constant inside a
                // fresh class/module declared only by the initializer itself, not
                // reopening an application namespace) defines its own constant:
                // not a write to another owner's.
                let boot_top_level = matches!(self.kind, SourceKind::Boot)
                    && self.nesting.is_empty()
                    && self.parents.iter().all(|parent| {
                        matches!(parent, Node::ProgramNode { .. } | Node::StatementsNode { .. })
                    });
                let boot_own_class = matches!(self.kind, SourceKind::Boot)
                    && !self.nesting.is_empty()
                    && self.parents.iter().all(|parent| {
                        matches!(
                            parent,
                            Node::ProgramNode { .. }
                                | Node::StatementsNode { .. }
                                | Node::ClassNode { .. }
                                | Node::ModuleNode { .. }
                        )
                    })
                    && self
                        .nesting
                        .iter()
                        .all(|ns| !self.preexisting_namespaces.contains(ns));
                if (direct || boot_top_level || boot_own_class || matches!(self.kind, SourceKind::Mutations)) && node.as_constant_write_node().is_some() {
                    self.direct_writes.insert(node.location().start_offset());
                }
                // `const_set(:X, …)` / `self.send(:remove_const, :X)` in a
                // body replaces that owner's constants.
                if matches!(self.kind, SourceKind::Inputs)
                    && let Some(call) = node.as_call_node()
                    && call.receiver().is_none_or(|r| r.as_self_node().is_some())
                    && super::super::REFLECTION_METHODS.contains(&constant_id_str(&call.name()).as_ref())
                    && !super::super::send_cannot_reflect(
                        &call,
                        in_class_instance_method(&self.parents)
                            && !call_result_may_be_mutated(&call, &self.parents),
                    )
                    && !self.defer_guarded_send(&call)
                    && !super::super::eval_block_is_def_only(&call)
                {
                    // Outside any body the receiver is `main`, whose
                    // `const_get` reaches every owner, as `Object`'s does;
                    // its `const_set(:Name, …)` only the one `Name`.
                    let named = super::super::named_constant_write(&call);
                    let owner = match (self.nesting.last(), &named) {
                        (Some(owner), _) => owner.as_str(),
                        (None, Some(name)) => name.as_str(),
                        (None, None) => "Object",
                    };
                    let last = owner.rsplit("::").next().unwrap_or(owner).to_string();
                    self.constants.reflected.insert(last);
                }
                let path = node
                    .as_class_node()
                    .map(|c| c.constant_path())
                    .or_else(|| node.as_module_node().map(|m| m.constant_path()));
                if let Some(path) = path.and_then(|p| EnumConstants::path(&p)) {
                    let owner = self.nesting.last().map(String::as_str).unwrap_or("");
                    let name = EnumConstants::qualify(owner, &path);
                    let qualified = path.contains("::");
                    if qualified {
                        self.constants.facts.push(SourceFact::Reopen {
                            subject: self.scoped(path),
                            collected: name.clone(),
                        });
                    }
                    let value = node
                        .as_class_node()
                        .filter(|_| direct)
                        .and_then(|class| {
                            let scope = self
                                .nesting
                                .last()
                                .map(|name| {
                                    name.split("::").map(str::to_string).collect::<Vec<_>>()
                                })
                                .unwrap_or_default();
                            Some(EnumConstant::Sorbet {
                                members: library_class::literal_sorbet_members(
                                    &class, &scope, self.file,
                                )?,
                                base: EnumConstants::path(&class.superclass()?)?,
                                owners: self.nesting.iter().rev().cloned().collect(),
                            })
                        })
                        .unwrap_or(EnumConstant::Namespace);
                    if let Some(base) = node
                        .as_class_node()
                        .and_then(|class| class.superclass())
                        .and_then(|base| EnumConstants::path(&base))
                    {
                        let parent = self.scoped(base.clone());
                        self.constants.parents.entry(name.clone()).or_default().push(parent);
                        self.constants.facts.push(SourceFact::Use {
                            subject: self.scoped(base),
                            context: if matches!(value, EnumConstant::Sorbet { .. }) {
                                SurfaceUse::EnumBase
                            } else {
                                SurfaceUse::Inheritance
                            },
                        });
                    }
                    self.constants
                        .values
                        .entry(name.clone())
                        .and_modify(|existing| {
                            // Reopening a declared enum can change its surface.
                            if matches!(existing, EnumConstant::Sorbet { .. }) {
                                *existing = EnumConstant::Unsupported;
                            }
                        })
                        .or_insert(value);
                    // A top-level `class ActivityPub::CollectionsController`
                    // runs only where `ActivityPub` already exists, which
                    // Zeitwerk defines from the directory when no file
                    // declares it: its enclosing names are namespaces.
                    // Inside another body the path resolves lexically
                    // (`module Wrapper; class T::Enum` reopens `::T`), so
                    // nothing is assumed there.
                    if qualified && owner.is_empty() {
                        let mut enclosing = name.as_str();
                        while let Some((parent, _)) = enclosing.rsplit_once("::") {
                            self.constants.values.entry(parent.to_string()).or_insert(EnumConstant::Namespace);
                            enclosing = parent;
                        }
                    }
                    // Classes and modules both own lexical constant
                    // lookup — concern `TYPES` inside `included do`
                    // resolves through the module entry the same way a
                    // model class resolves `STATUS` for `enum`.
                    if matches!(self.kind, SourceKind::Inputs) {
                        // `module Wrapper; class Catalog::Rating` may reopen
                        // ::Catalog::Rating: the collected name is not
                        // certain, so its table never folds.
                        let certain = direct && (!qualified || self.nesting.is_empty());
                        let owners: Vec<String> = std::iter::once(name.clone())
                            .chain(self.nesting.iter().rev().cloned())
                            .collect();
                        let table = certain.then(|| {
                            let body = node
                                .as_class_node()
                                .and_then(|class| class.body())
                                .or_else(|| node.as_module_node().and_then(|module| module.body()));
                            let body_stmts = body.map(flatten_statements).unwrap_or_default();
                            let (local_tainted, local_keys_tainted) =
                                super::super::ConstTaint::scan_keys(&body_stmts, Default::default());
                            let defined_heads: Vec<Option<String>> = body_stmts
                                .iter()
                                .map(top_level_defined_const_head)
                                .collect();
                            let mut table = super::super::ClassConsts::default();
                            for (idx, stmt) in body_stmts.iter().enumerate() {
                                let candidate = stmt.as_constant_write_node().and_then(|cw| {
                                    let member = constant_id_str(&cw.name()).to_string();
                                    if local_tainted.contains(&member) {
                                        return None;
                                    }
                                    // Capture recipe against the constants already defined
                                    // BEFORE this assignment (Ruby evaluates RHS first).
                                    let recipe = extract_owner_const_recipe(&cw.value(), &table)?;
                                    Some((member, recipe))
                                });
                                table.collect_stmt(stmt, &local_tainted, &local_keys_tainted, self.file);
                                let Some((member, recipe)) = candidate else { continue };
                                if table.scalars.contains_key(&member)
                                    || table.atoms.contains_key(&member)
                                    || table.lists.contains_key(&member)
                                    || table.ranges.contains_key(&member)
                                    || table.hash_keys.contains_key(&member)
                                    || table.regexes.contains_key(&member)
                                    || table.integers.contains_key(&member)
                                {
                                    continue;
                                }
                                // Leave forward local dependencies unresolved: if this owner
                                // defines the same leaf at or after this assignment, resolving
                                // the path later against the completed owner table would pick
                                // the later local instead of an enclosing-scope constant.
                                if recipe_reads_later_local(&recipe, &defined_heads[idx..]) {
                                    continue;
                                }
                                self.constants.pending_owner_consts.push(
                                    super::PendingOwnerConst {
                                        owner: name.clone(),
                                        member,
                                        owners: owners.clone(),
                                        recipe,
                                    },
                                );
                            }
                            table
                        });
                        if let Some(class) = node.as_class_node() {
                            self.constants.record_enum_declarations(&class, &name, certain, &owners, self.file);
                        }
                        match (self.constants.owner_consts.get_mut(&name), table) {
                            (Some(Some(existing)), Some(table)) => existing.merge(table),
                            (Some(existing), None) => *existing = None,
                            (Some(None), Some(_)) => {}
                            (None, table) => {
                                self.constants.owner_consts.insert(name.clone(), table);
                            }
                        }
                    }
                    if node.as_class_node().is_some() || node.as_module_node().is_some() {
                        self.constants.nesting.insert(
                            (self.file.to_string(), node.location().start_offset()),
                            std::iter::once(name.clone())
                                .chain(self.nesting.iter().rev().cloned())
                                .collect(),
                        );
                    }
                    self.nesting.push(name);
                }
                self.parents.push(node);
            }

            fn visit_branch_node_leave(&mut self) {
                let node = self.parents.pop().unwrap();
                let path = node
                    .as_class_node()
                    .map(|c| c.constant_path())
                    .or_else(|| node.as_module_node().map(|m| m.constant_path()));
                if path.and_then(|p| EnumConstants::path(&p)).is_some() {
                    self.nesting.pop();
                }
            }

            fn visit_leaf_node_enter(&mut self, node: Node<'pr>) {
                self.record_reference(&node);
                self.record_singleton(&node);
                self.constants.record_write(&node, &self.nesting, false);
            }
        }
        // A source the real pipeline already consumes and diagnoses is
        // observed without adding a second set of parse errors.
        let result = if silent {
            crate::ingest::prism::parse_silent(source)
        } else {
            prism::parse(source, file)
        };
        if result.errors().next().is_none() {
            let preexisting_namespaces = if matches!(kind, SourceKind::Boot) {
                self.values.keys().cloned().collect()
            } else {
                Default::default()
            };
            let mut collector = Collector {
                constants: self,
                file,
                kind,
                nesting: Vec::new(),
                parents: Vec::new(),
                direct_writes: Default::default(),
                preexisting_namespaces,
            };
            ruby_prism::Visit::visit(&mut collector, &result.node());
            let direct_writes = collector.direct_writes;
            match kind {
                SourceKind::Inputs => {
                    let scan = super::super::ConstTaint::scan_tree(&result.node(), direct_writes);
                    self.foreign_taint.extend(scan.tainted);
                    self.foreign_key_taint.extend(scan.keys);
                    self.foreign_rebinding_taint.extend(scan.rebinding_tainted.iter().cloned());
                    self.snapshot_binding_taint.extend(scan.rebinding_tainted);
                    self.foreign_aliases.extend(scan.aliases.iter().cloned());
                    self.foreign_derived.extend(scan.derived.iter().cloned());
                    self.taint_aliases.extend(scan.aliases);
                    self.taint_derived.extend(scan.derived);
                    self.reflected.extend(scan.reflected);
                    self.snapshot_taint.extend(scan.snapshot_taint);
                    self.snapshot_aliases.extend(scan.snapshot_aliases);
                    self.snapshot_derived.extend(scan.snapshot_derived);
                }
                // A boot source calls the app's classes freely (`Gadget.count`):
                // the scan skips a receiver rooted at a class or module
                // (`ConstTaint::names_boot_namespace`).
                SourceKind::Boot => {
                    let scan = super::super::ConstTaint::scan_tree(&result.node(), direct_writes.clone());
                    self.snapshot_reflected.extend(scan.reflected);
                    self.snapshot_binding_taint.extend(scan.rebinding_tainted);
                    let namespaces: crate::det::HashSet<String> = self
                        .values
                        .iter()
                        .filter(|(_, value)| matches!(value, EnumConstant::Namespace))
                        .map(|(name, _)| name.clone())
                        .collect();
                    let (tainted, rebinding_tainted, aliases, derived) =
                        super::super::ConstTaint::scan_boot(&result.node(), direct_writes, namespaces);
                    self.snapshot_taint.extend(tainted.iter().cloned());
                    self.snapshot_aliases.extend(aliases.iter().cloned());
                    self.snapshot_derived.extend(derived.iter().cloned());
                    self.foreign_key_taint.extend(tainted.iter().cloned());
                    self.foreign_taint.extend(tainted);
                    self.foreign_rebinding_taint.extend(rebinding_tainted);
                    self.foreign_aliases.extend(aliases.iter().cloned());
                    self.foreign_derived.extend(derived.iter().cloned());
                    self.taint_aliases.extend(aliases);
                    self.taint_derived.extend(derived);
                }
                SourceKind::Mutations => {
                    let scan = super::super::ConstTaint::scan_tree(&result.node(), direct_writes);
                    self.snapshot_taint.extend(scan.snapshot_taint);
                    self.snapshot_binding_taint.extend(scan.rebinding_tainted);
                    self.snapshot_aliases.extend(scan.snapshot_aliases);
                    self.snapshot_derived.extend(scan.snapshot_derived);
                    self.snapshot_reflected.extend(scan.reflected);
                    self.foreign_key_taint.extend(scan.keys);
                    self.taint_aliases.extend(scan.aliases);
                    self.taint_derived.extend(scan.derived);
                }
            }
        }
    }

    fn record_ancestor_target(&mut self, node: &Node<'_>, parents: &[Node<'_>], nesting: &[String]) {
        // Each lexical scope's spelling of `path`, innermost first: the one an owner of that name answers is Ruby's.
        let candidates = |path: &str| -> Vec<String> {
            if path.starts_with("::") {
                return vec![path.to_string()];
            }
            nesting.iter().rev().map(|n| format!("{n}::{path}")).chain(std::iter::once(path.to_string())).collect()
        };
        let owner_here = || vec![format!("::{}", nesting.last().map(String::as_str).unwrap_or("Object"))];
        if let Some(class) = node.as_class_node() {
            // `class C < Struct.new(:a)` inherits an anonymous class, whose constants no name can define.
            if let (Some(own), Some(base)) =
                (Self::path(&class.constant_path()), class.superclass().and_then(|base| Self::path(&base)))
            {
                let own = Self::qualify(nesting.last().map(String::as_str).unwrap_or(""), &own);
                self.ancestor_edges.push((vec![format!("::{own}")], candidates(&base)));
            }
            return;
        }
        let Some(call) = node.as_call_node() else { return };
        let method = constant_id_str(&call.name());
        // A local receiver is `self.included(base)`'s includer, or a module the owner goes on to include (`m.include X;
        // include m`): either way the owner's ancestry reaches what it gains.
        if call.receiver().is_some_and(|r| {
            r.as_self_node().is_none() && r.as_local_variable_read_node().is_none() && Self::path(&r).is_none()
        }) {
            return;
        }
        let args: Vec<Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
        // (not `extend`: it puts the module on the singleton class's ancestry, which Ruby's constant lookup, the use of
        // these edges, does not read: `extend Tools` leaves a bare `JSON` in the class body the top-level one even
        // where `Tools::JSON` exists, while `include` and `prepend` make it `Tools::JSON`)
        let targets = match method.as_ref() {
            "include" | "prepend" => &args[..],
            "send" | "public_send" | "__send__"
                if args.first().and_then(|a| a.as_symbol_node()).is_some_and(|s| {
                    matches!(&*String::from_utf8_lossy(s.unescaped()), "include" | "prepend")
                }) =>
            {
                &args[1..]
            }
            _ => return,
        };
        let receiver = call.receiver().filter(|r| r.as_local_variable_read_node().is_none()).and_then(|r| Self::path(&r));
        let named_receiver = receiver.is_some();
        let owner = match receiver {
            Some(receiver) => candidates(&receiver),
            None => owner_here(),
        };
        for target in targets.iter().filter(|t| !anonymous_module(t, parents)) {
            let spellings = match Self::path(target) {
                Some(path) => candidates(&path),
                // `Base.include self` gives the module being declared to another owner; `extend self` gives it to itself.
                None if target.as_self_node().is_some() => {
                    if !named_receiver {
                        continue;
                    }
                    owner_here()
                }
                None => {
                    self.unknown_ancestors.push(owner.clone());
                    continue;
                }
            };
            self.ancestor_edges.push((owner.clone(), spellings));
        }
    }

    fn record_write(&mut self, node: &Node<'_>, nesting: &[String], direct: bool) {
        let owner = nesting.last().map(String::as_str).unwrap_or("");
        let override_receiver = node
            .as_def_node()
            .and_then(|def| def.receiver())
            .or_else(|| {
                node.as_singleton_class_node()
                    .map(|class| class.expression())
            });
        if let Some(path) = override_receiver.and_then(|receiver| Self::path(&receiver)) {
            self.facts.push(SourceFact::Use {
                subject: ScopedName {
                    path,
                    owners: nesting.iter().rev().cloned().collect(),
                },
                context: SurfaceUse::Override,
            });
        }
        if let Some(write) = node.as_constant_write_node() {
            let name = Self::qualify(owner, constant_id_str(&write.name()));
            *self.write_counts.entry(name.clone()).or_default() += 1;
            let value = write.value();
            let literal = match value.as_call_node() {
                Some(call)
                    if constant_id_str(&call.name()) == "freeze"
                        && call.arguments().is_none()
                        && call.block().is_none() =>
                {
                    call.receiver()
                }
                _ => Some(value),
            };
            // `%w[…]` strings and `%i[…]` / `[:A, :B]` symbols — same
            // label list `enum_label_values` admits for class-local consts.
            let labels = literal.filter(|_| direct).and_then(|node| {
                node.as_array_node()?
                    .elements()
                    .iter()
                    .enumerate()
                    .map(|(i, el)| {
                        symbol_or_string_value(&el)
                            .map(|label| (label, Literal::Int { value: i as i64 }))
                    })
                    .collect()
            });
            // Reassignments have load-order-dependent semantics, never choose
            // whichever file happened to be visited last.
            self.values
                .entry(name)
                .and_modify(|value| *value = EnumConstant::Unsupported)
                .or_insert(labels.map_or(EnumConstant::Unsupported, EnumConstant::Mapping));
        } else {
            let bare = node
                .as_constant_and_write_node()
                .map(|w| w.name())
                .or_else(|| node.as_constant_or_write_node().map(|w| w.name()))
                .or_else(|| node.as_constant_operator_write_node().map(|w| w.name()))
                .or_else(|| node.as_constant_target_node().map(|w| w.name()));
            if let Some(name) = bare {
                self.values.insert(
                    Self::qualify(owner, constant_id_str(&name)),
                    EnumConstant::Unsupported,
                );
            }
            // Qualified destinations resolve only after namespaces are complete.
            let target = node
                .as_constant_path_write_node()
                .map(|w| w.target().as_node())
                .or_else(|| {
                    node.as_constant_path_and_write_node()
                        .map(|w| w.target().as_node())
                })
                .or_else(|| {
                    node.as_constant_path_or_write_node()
                        .map(|w| w.target().as_node())
                })
                .or_else(|| {
                    node.as_constant_path_operator_write_node()
                        .map(|w| w.target().as_node())
                })
                .or_else(|| node.as_constant_path_target_node().map(|w| w.as_node()));
            if let Some(path) = target.and_then(|target| Self::path(&target)) {
                self.facts.push(SourceFact::Write(ScopedName {
                    path,
                    owners: nesting.iter().rev().cloned().collect(),
                }));
            }
        }
    }

    /// An owner's own `enum` declarations, as [`super::derived`] recipes.
    /// A body whose owner is not certain records only that some owner
    /// may answer each enum's class method.
    fn record_enum_declarations(
        &mut self,
        class: &ruby_prism::ClassNode<'_>,
        name: &str,
        certain: bool,
        owners: &[String],
        file: &str,
    ) {
        let Some(body) = class.body() else { return };
        let statements = flatten_statements(body);
        let table = super::super::ClassConsts::collect(&statements, file);
        for statement in &statements {
            let Some(declaration) = statement.as_call_node().and_then(|call| super::super::enum_declaration(&call))
            else {
                continue;
            };
            if !certain {
                self.uncertain_enum_methods.insert(crate::naming::pluralize_snake(&declaration.column));
                continue;
            }
            // The forms the owner's own ingest folds, then the derived ones.
            let recipe = super::derived::mapping_values_fold(&declaration.mapping, &table)
                .then(|| super::super::enum_label_values(&declaration.mapping, file, &table, &|_| None).ok().flatten())
                .flatten()
                .and_then(super::derived::literal_pairs)
                .map(|pairs| super::derived::Recipe::Fixed(super::derived::Value::Map { pairs, indifferent: false }))
                .or_else(|| super::derived::Recipe::of(&declaration.mapping, owners, Some(&table), file));
            self.enum_declarations
                .entry(name.to_string())
                .or_default()
                .push(super::derived::Declaration { column: declaration.column, recipe });
        }
    }

    /// A static path retaining root qualification, rejecting runtime receivers.
    pub(in crate::ingest) fn path(node: &Node<'_>) -> Option<String> {
        if let Some(parentheses) = node.as_parentheses_node() {
            let statements = flatten_statements(parentheses.body()?);
            return match statements.as_slice() {
                [expression] => Self::path(expression),
                _ => None,
            };
        }
        if let Some(read) = node.as_constant_read_node() {
            return Some(constant_id_str(&read.name()).to_string());
        }
        let (parent, name) = if let Some(path) = node.as_constant_path_node() {
            (path.parent(), path.name()?)
        } else {
            let target = node.as_constant_path_target_node()?;
            (target.parent(), target.name()?)
        };
        let mut path = match parent {
            Some(parent) => format!("{}::", Self::path(&parent)?),
            None if node.location().as_slice().starts_with(b"::") => "::".to_string(),
            None => String::new(),
        };
        path.push_str(constant_id_str(&name));
        Some(path)
    }
}

/// An `include` argument that is a module no constant names: Rails' route helper modules
/// (`Rails.application.routes.url_helpers`, built with `Module.new`), or a local the enclosing
/// statements assign only `Module.new` (ViewComponent's `generated_slot_methods`).
fn anonymous_module(target: &Node<'_>, parents: &[Node<'_>]) -> bool {
    fn module_new(node: &Node<'_>) -> bool {
        node.as_call_node().is_some_and(|call| {
            constant_id_str(&call.name()) == "new"
                && call.receiver().and_then(|r| EnumConstants::path(&r)).is_some_and(|r| r == "Module" || r == "::Module")
        })
    }
    if let Some(call) = target.as_call_node() {
        let method = constant_id_str(&call.name());
        return matches!(method.as_ref(), "url_helpers" | "mounted_helpers")
            && call.arguments().is_none()
            && call.receiver().and_then(|r| r.as_call_node()).is_some_and(|r| constant_id_str(&r.name()) == "routes");
    }
    let Some(local) = target.as_local_variable_read_node() else { return false };
    struct Writes<'n> {
        name: &'n [u8],
        found: Vec<bool>,
    }
    impl<'pr> ruby_prism::Visit<'pr> for Writes<'_> {
        fn visit_local_variable_write_node(&mut self, node: &ruby_prism::LocalVariableWriteNode<'pr>) {
            if node.name().as_slice() == self.name {
                self.found.push(module_new(&node.value()));
            }
            ruby_prism::visit_local_variable_write_node(self, node);
        }
        // Not only `m = …`: a destructuring or compound write may give it any module.
        fn visit_local_variable_target_node(&mut self, node: &ruby_prism::LocalVariableTargetNode<'pr>) {
            if node.name().as_slice() == self.name {
                self.found.push(false);
            }
        }
        fn visit_local_variable_or_write_node(&mut self, node: &ruby_prism::LocalVariableOrWriteNode<'pr>) {
            if node.name().as_slice() == self.name {
                self.found.push(false);
            }
            ruby_prism::visit_local_variable_or_write_node(self, node);
        }
        fn visit_local_variable_and_write_node(&mut self, node: &ruby_prism::LocalVariableAndWriteNode<'pr>) {
            if node.name().as_slice() == self.name {
                self.found.push(false);
            }
            ruby_prism::visit_local_variable_and_write_node(self, node);
        }
        fn visit_local_variable_operator_write_node(&mut self, node: &ruby_prism::LocalVariableOperatorWriteNode<'pr>) {
            if node.name().as_slice() == self.name {
                self.found.push(false);
            }
            ruby_prism::visit_local_variable_operator_write_node(self, node);
        }
    }
    // The whole enclosing method, not the nearest statements: the write may sit in a branch (`unless …; m = Module.new`).
    let Some(scope) = parents.iter().rev().find(|p| p.as_def_node().is_some() || p.as_program_node().is_some()) else { return false };
    let mut writes = Writes { name: local.name().as_slice(), found: Vec::new() };
    ruby_prism::Visit::visit(&mut writes, scope);
    let writes = writes.found;
    !writes.is_empty() && writes.iter().all(|&m| m)
}

fn call_result_may_be_mutated(call: &ruby_prism::CallNode<'_>, parents: &[Node<'_>]) -> bool {
    let mut child_start = call.location().start_offset();
    let mut child_end = call.location().end_offset();
    for parent in parents.iter().rev() {
        if let Some(p) = parent.as_parentheses_node() {
            child_start = p.location().start_offset();
            child_end = p.location().end_offset();
            continue;
        }
        if let Some(s) = parent.as_statements_node()
            && s.body().len() == 1
        {
            child_start = s.location().start_offset();
            child_end = s.location().end_offset();
            continue;
        }
        if let Some(outer) = parent.as_call_node()
            && outer.receiver().is_some_and(|r| {
                r.location().start_offset() == child_start && r.location().end_offset() == child_end
            })
        {
            let name = constant_id_str(&outer.name());
            return !super::super::VALUE_COPY_METHODS.contains(&name.as_ref());
        }
        break;
    }
    false
}

/// True when `parents` places the call directly inside an instance `def` of a
/// `class` (not a `def self.m`, not inside `class << self`, not inside a
/// `module`, and not inside a `class_eval`/`module_eval`/`instance_eval` block).
/// In that position `self` is an instance of the class, never a `Class`/`Module`.
fn in_class_instance_method(parents: &[Node<'_>]) -> bool {
    let mut i = parents.len();
    let mut found_def = false;
    while i > 0 {
        i -= 1;
        let node = &parents[i];
        if matches!(node, Node::BlockNode { .. })
            && i > 0
            && parents[i - 1].as_call_node().is_some_and(|call| {
                super::derived::EVAL_METHODS.contains(&constant_id_str(&call.name()).as_ref())
            })
        {
            return false;
        }
        if !found_def {
            if let Some(def) = node.as_def_node() {
                if def.receiver().is_some() {
                    return false;
                }
                found_def = true;
            } else if matches!(
                node,
                Node::ClassNode { .. } | Node::ModuleNode { .. } | Node::SingletonClassNode { .. }
            ) {
                return false;
            }
        } else {
            if matches!(node, Node::ClassNode { .. }) {
                return true;
            }
            if matches!(
                node,
                Node::ModuleNode { .. } | Node::SingletonClassNode { .. } | Node::DefNode { .. }
            ) {
                return false;
            }
        }
    }
    false
}

fn top_level_defined_const_head(stmt: &Node<'_>) -> Option<String> {
    if let Some(cw) = stmt.as_constant_write_node() {
        return Some(constant_id_str(&cw.name()).to_string());
    }
    let path = stmt
        .as_module_node()
        .map(|m| m.constant_path())
        .or_else(|| stmt.as_class_node().map(|c| c.constant_path()))?;
    crate::ingest::util::constant_path_of(&path).and_then(|p| p.into_iter().next())
}

fn path_reads_later_local(path: &str, later_heads: &[Option<String>]) -> bool {
    if path.starts_with("::") {
        return false;
    }
    let head = path.split("::").next().unwrap_or("");
    !head.is_empty()
        && later_heads
            .iter()
            .any(|name| name.as_deref() == Some(head))
}

fn recipe_reads_later_local(
    recipe: &super::OwnerConstRecipe,
    later_heads: &[Option<String>],
) -> bool {
    match recipe {
        super::OwnerConstRecipe::Alias(path) => path_reads_later_local(path, later_heads),
        super::OwnerConstRecipe::List(parts) => parts.iter().any(|part| match part {
            super::ListRecipePart::Literals(_) => false,
            super::ListRecipePart::ListPath(path)
            | super::ListRecipePart::HashKeysPath(path)
            | super::ListRecipePart::AtomPath(path) => path_reads_later_local(path, later_heads),
        }),
        super::OwnerConstRecipe::InterpRegex { parts, .. } => parts.iter().any(|part| match part {
            super::RegexRecipePart::Literal(_) => false,
            super::RegexRecipePart::Const(path) => path_reads_later_local(path, later_heads),
        }),
    }
}

fn unwrap_const_wrapper<'pr>(node: &Node<'pr>) -> Option<Node<'pr>> {
    if let Some(inner) = super::super::single_parenthesized(node) {
        return unwrap_const_wrapper(&inner).or(Some(inner));
    }
    if let Some(call) = node.as_call_node()
        && constant_id_str(&call.name()) == "freeze"
        && call.arguments().is_none()
        && call.block().is_none()
    {
        let recv = call.receiver()?;
        return unwrap_const_wrapper(&recv).or(Some(recv));
    }
    None
}

fn extract_list_recipe(
    node: &Node<'_>,
    table: &super::super::ClassConsts,
    parts: &mut Vec<super::ListRecipePart>,
) -> bool {
    if let Some(inner) = unwrap_const_wrapper(node) {
        return extract_list_recipe(&inner, table, parts);
    }
    if let Some(lits) = table.list(node) {
        parts.push(super::ListRecipePart::Literals(lits));
        return true;
    }
    if let Some(path) = EnumConstants::path(node) {
        parts.push(super::ListRecipePart::ListPath(path));
        return true;
    }
    if let Some(call) = node.as_call_node() && call.block().is_none() {
        let method = constant_id_str(&call.name());
        if method == "keys" && call.arguments().is_none() {
            if let Some(recv) = call.receiver()
                && let Some(path) = EnumConstants::path(&recv)
            {
                parts.push(super::ListRecipePart::HashKeysPath(path));
                return true;
            }
            return false;
        }
        if method == "+" {
            let Some(recv) = call.receiver() else { return false };
            let args: Vec<Node<'_>> = call
                .arguments()
                .map(|a| a.arguments().iter().collect())
                .unwrap_or_default();
            let [rhs] = args.as_slice() else { return false };
            return extract_list_recipe(&recv, table, parts)
                && extract_list_recipe(rhs, table, parts);
        }
        return false;
    }
    if let Some(array) = node.as_array_node() {
        for el in array.elements().iter() {
            if let Some(splat) = el.as_splat_node() {
                let Some(expr) = splat.expression() else { return false };
                if !extract_list_recipe(&expr, table, parts) {
                    return false;
                }
            } else if let Some(lit) = table.atom(&el) {
                parts.push(super::ListRecipePart::Literals(vec![lit]));
            } else if let Some(path) = EnumConstants::path(&el) {
                parts.push(super::ListRecipePart::AtomPath(path));
            } else {
                return false;
            }
        }
        return true;
    }
    false
}

fn extract_owner_const_recipe(
    node: &Node<'_>,
    table: &super::super::ClassConsts,
) -> Option<super::OwnerConstRecipe> {
    if let Some(inner) = unwrap_const_wrapper(node) {
        return extract_owner_const_recipe(&inner, table);
    }
    if let Some(path) = EnumConstants::path(node) {
        return Some(super::OwnerConstRecipe::Alias(path));
    }
    if let Some(ir) = node.as_interpolated_regular_expression_node() {
        if ir.is_euc_jp() || ir.is_windows_31j() || ir.is_utf_8() || ir.is_ascii_8bit() {
            return None;
        }
        let mut flags = String::new();
        if ir.is_ignore_case() {
            flags.push('i');
        }
        if ir.is_multi_line() {
            flags.push('m');
        }
        if ir.is_extended() {
            flags.push('x');
        }
        let mut parts = Vec::new();
        for part in ir.parts().iter() {
            if let Some(sn) = part.as_string_node() {
                parts.push(super::RegexRecipePart::Literal(
                    String::from_utf8_lossy(sn.unescaped()).into_owned(),
                ));
                continue;
            }
            let es = part.as_embedded_statements_node()?;
            let stmts = es.statements()?;
            let body: Vec<Node<'_>> = stmts.body().iter().collect();
            let [only] = body.as_slice() else { return None };
            if let Some(text) = table.text(only) {
                parts.push(super::RegexRecipePart::Literal(text));
            } else if let Some((inner_pattern, inner_flags)) = table.regex(only) {
                if inner_flags != flags {
                    return None;
                }
                parts.push(super::RegexRecipePart::Literal(format!("(?:{inner_pattern})")));
            } else if let Some(path) = EnumConstants::path(only) {
                parts.push(super::RegexRecipePart::Const(path));
            } else {
                return None;
            }
        }
        return Some(super::OwnerConstRecipe::InterpRegex { parts, flags });
    }
    let mut list_parts = Vec::new();
    if extract_list_recipe(node, table, &mut list_parts) && !list_parts.is_empty() {
        return Some(super::OwnerConstRecipe::List(list_parts));
    }
    None
}
