//! Source-level `Class.new` lookup and the effective `initialize` contract.
//!
//! Constructor lowering must use Ruby's source dispatch, not the analyzer's
//! flattened parameter signature: custom class-side `new`, mixins, mutation
//! hooks and method-lookup edits can all invalidate the default forwarder.

use crate::det::{HashMap, HashSet};

use crate::App;
use crate::dialect::{LibraryClass, MethodDef, MethodReceiver};
use crate::expr::{Expr, ExprNode, LValue};
use crate::ident::{ClassId, Symbol};

use super::SourceContractIndex;

pub(crate) enum ConstructorContract<'a> {
    CustomNew(Option<&'a MethodDef>),
    UnknownLookup,
    Initialize(&'a MethodDef),
}

pub(super) fn constructor_contracts_with_index<'a>(
    app: &'a App,
    contracts: &SourceContractIndex<'a>,
) -> HashMap<ClassId, ConstructorContract<'a>> {
    app.library_classes
        .iter()
        .map(|class| &class.name)
        .chain(app.models.iter().map(|model| &model.name))
        .filter_map(|owner| {
            constructor_contract(contracts, owner).map(|contract| (owner.clone(), contract))
        })
        .collect()
}

/// Mark only owners whose class-side `new` lookup can be changed by source
/// hooks or explicit lookup mutations. Kept out of the general forwarding
/// index build so ordinary keyword-forwarding analysis does not pay for or
/// depend on constructor-specific policy.
pub(super) fn index_unmodeled_lookup_mutations(app: &App, index: &mut SourceContractIndex<'_>) {
    let constructor_owner_aliases = constructor_owner_aliases(
        super::classes(app)
            .map(|class| class.name.clone())
            .chain(app.models.iter().map(|model| model.name.clone()))
            .chain(app.test_modules.iter().map(|module| module.name.clone())),
    );
    let known_modules: HashSet<ClassId> = super::classes(app)
        .filter(|class| class.is_module)
        .map(|class| class.name.clone())
        .collect();
    // Every method name the app defines, on any class, module or model: a
    // send of one on a hook's callback receiver runs app code, which may
    // change the receiver's lookup (`base.install_factory` after
    // `base.extend(Factory)`). A definition that makes no call can't, so
    // an accessor named `methods` on some unrelated class doesn't make
    // `base.methods` suspect.
    let app_methods: HashSet<Symbol> = super::classes(app)
        .flat_map(|class| class.methods.iter())
        .chain(app.models.iter().flat_map(|model| model.methods()))
        .chain(app.test_modules.iter().flat_map(|module| module.helpers.iter()))
        .filter(|method| !makes_no_call(method))
        .map(|method| method.name.clone())
        .collect();
    // Not `app_methods`: an iterator that only stores its block makes no call, yet another method may run it on a singleton class.
    let defined_methods: HashSet<Symbol> = super::classes(app)
        .flat_map(|class| class.methods.iter())
        .chain(app.models.iter().flat_map(|model| model.methods()))
        .chain(app.test_modules.iter().flat_map(|module| module.helpers.iter()))
        .map(|method| method.name.clone())
        .collect();
    let class_side_methods: HashSet<Symbol> = super::classes(app)
        .flat_map(|class| class.methods.iter())
        .chain(app.models.iter().flat_map(|model| model.methods()))
        .filter(|method| method.receiver == MethodReceiver::Class)
        .map(|method| method.name.clone())
        .collect();
    let modules_with_custom_new: HashSet<ClassId> = index
        .virtual_owners
        .iter()
        .filter(|owner| {
            index
                .declaration(
                    owner,
                    &Symbol::from("new"),
                    MethodReceiver::Instance,
                    &mut HashSet::default(),
                )
                .is_some()
        })
        .map(|owner| (*owner).clone())
        .collect();
    let modules_with_custom_initialize: HashSet<ClassId> = index
        .virtual_owners
        .iter()
        .filter(|owner| {
            index
                .declaration(
                    owner,
                    &Symbol::from("initialize"),
                    MethodReceiver::Instance,
                    &mut HashSet::default(),
                )
                .is_some()
        })
        .map(|owner| (*owner).clone())
        .collect();
    let known_module_names = KnownModules::new(&known_modules);
    // Asked twice: whether anything may replace `new` or supply the
    // `initialize` it runs (the owner's whole constructor), and whether
    // anything may replace `new` itself. An own `initialize` shadows what a
    // mixin supplies, never what replaces `new`
    // (`shadows_supplied_initialize`).
    let no_initializers = HashSet::default();
    for question in [Question::NewOrInitialize, Question::New] {
        let modules_with_custom_initialize = match question {
            Question::NewOrInitialize => &modules_with_custom_initialize,
            Question::New => &no_initializers,
        };
        let mut modules_with_mutating_hooks = initial_mutating_hook_modules(index, &known_modules, question);
        resolve_mutating_hook_modules(
            app,
            &constructor_owner_aliases,
            &modules_with_custom_new,
            modules_with_custom_initialize,
            &known_module_names,
            &app_methods,
            question,
            &mut modules_with_mutating_hooks,
        );
        let hook_targets = HookTargets::new(
            &modules_with_custom_new,
            modules_with_custom_initialize,
            &modules_with_mutating_hooks,
        );
        let context = ConstructorMutationContext {
            owner_aliases: &constructor_owner_aliases,
            modules_with_custom_new: &modules_with_custom_new,
            modules_with_custom_initialize,
            known_modules: &known_module_names,
            app_methods: &app_methods,
            defined_methods: &defined_methods,
            modules_with_mutating_hooks: &modules_with_mutating_hooks,
            hook_targets: Some(&hook_targets),
            class_side_methods: Some(&class_side_methods),
            harmless_on_receiver: None,
            question,
        };
        let lookup_changers = lookup_changing_methods(app, &context);
        let context = ConstructorMutationContext { app_methods: &lookup_changers, ..context };
        let findings = collect_app_lookup_mutations(app, index, &context);
        let set = match question {
            Question::NewOrInitialize => &mut index.unmodeled_constructor_lookup,
            Question::New => &mut index.unmodeled_new_lookup,
        };
        set.extend(findings.hook_owners);
        set.extend(findings.mutated_owners);
        set.extend(findings.explicit_mutation_targets);
    }
    index.shadowing_initializers = shadows_supplied_initialize(app);
}

/// Owners whose own `initialize` comes first in Ruby's lookup and never
/// passes the call on, so an `initialize` a mixin supplies is never run:
/// every `initialize` the owner defines is a plain `def initialize` in a
/// body that declares the owner (the class body or a reopening; not one a
/// concern's `included do` splices in, an alias, or `define_method`, which
/// the lookup scan already refuses), none of them contains `super` in any
/// form, and nothing is prepended to the owner, in its body or by an
/// initializer (`Widget.prepend(Mod)`, `App::module_mixins`): a prepended
/// module comes before it. Anything else is not shadowing.
fn shadows_supplied_initialize(app: &App) -> HashSet<ClassId> {
    let resolver = app.const_resolver.for_sources(&app.sources);
    let initialize = Symbol::from("initialize");
    let declared = |owner: &ClassId, method: &MethodDef| {
        let span = method.name_span;
        !span.is_synthetic()
            // A `def`'s name token; an alias copy spans its statement.
            && (span.end - span.start) as usize == initialize.as_str().len()
            && resolver.namespaces_declared_in(span.file).any(|name| name == owner.0.as_str())
    };
    let plain = |owner: &ClassId, method: &MethodDef| {
        declared(owner, method)
            && !contains_super(&method.body)
            && method.params.iter().all(|param| param.default.as_ref().is_none_or(|d| !contains_super(d)))
    };
    let prepends = |expr: &Expr| matches!(&*expr.node, ExprNode::Send { method, .. } if method.as_str() == "prepend");
    // An initializer names its target as written; a full name or a
    // trailing segment that could be the owner counts, failing closed.
    let prepended_elsewhere = |owner: &ClassId| {
        let full = owner.0.as_str();
        app.module_mixins.iter().any(|mixin| {
            let target = mixin.target.as_str().trim_start_matches("::");
            mixin.kind == crate::app::MixinKind::Prepend
                && (target == full || full.ends_with(&format!("::{target}")) || target.ends_with(&format!("::{full}")))
        })
    };
    let mut parts_of: HashMap<&ClassId, Vec<&LibraryClass>> = HashMap::default();
    for class in super::classes(app) {
        parts_of.entry(&class.name).or_default().push(class);
    }
    let mut out = HashSet::default();
    // Every reopening's together: one's plain `initialize` does not answer for another's `super`.
    for (name, parts) in &parts_of {
        if parts.iter().any(|class| class.is_module) {
            continue;
        }
        let defs: Vec<&MethodDef> = parts
            .iter()
            .flat_map(|class| class.methods.iter())
            .filter(|m| m.receiver == MethodReceiver::Instance && m.name == initialize)
            .collect();
        if !defs.is_empty()
            && defs.iter().all(|m| plain(name, m))
            && !parts.iter().any(|class| class.unknown_calls.iter().any(prepends))
            && !parts.iter().any(|class| may_define_initialize(class.methods.iter()))
            && !prepended_elsewhere(name)
        {
            out.insert((*name).clone());
        }
    }
    // A `super`, or no `initialize` at all, lands on the parent's: when that one never passes the call on and no mixin of
    // the owner's own sits between them with an `initialize`, the call stops there too (maybe's `DS::Button` and
    // `DS::Link` under `DS::Buttonish`).
    let brings_initialize = |module: &ClassId| match parts_of.get(module) {
        None => !catalog_leaves(module.0.as_str(), Question::NewOrInitialize),
        Some(known) => known.iter().any(|c| {
            !c.is_module
                || !c.includes.is_empty()
                || c.unknown_calls.iter().any(prepends)
                || c.methods.iter().any(|m| m.receiver == MethodReceiver::Instance && m.name == initialize)
        }),
    };
    let stops_at_parent = |name: &ClassId, parts: &[&LibraryClass], out: &HashSet<ClassId>| {
        parts.iter().all(|class| !class.is_module)
            && parts
                .iter()
                .flat_map(|class| class.methods.iter())
                .filter(|m| m.receiver == MethodReceiver::Instance && m.name == initialize)
                .all(|m| declared(name, m))
            && parts.iter().all(|class| class.parent.as_ref().is_none_or(|parent| out.contains(parent)))
            && parts.iter().any(|class| class.parent.is_some())
            && !parts.iter().any(|class| class.includes.iter().any(&brings_initialize) || class.unknown_calls.iter().any(prepends))
            && !parts.iter().any(|class| may_define_initialize(class.methods.iter()))
            && !prepended_elsewhere(name)
    };
    loop {
        let found: Vec<ClassId> = parts_of
            .iter()
            .filter(|(name, parts)| !out.contains(**name) && stops_at_parent(name, parts, &out))
            .map(|(name, _)| (*name).clone())
            .collect();
        if found.is_empty() {
            break;
        }
        out.extend(found);
    }
    for model in &app.models {
        let defs: Vec<&MethodDef> =
            model.methods().filter(|m| m.receiver == MethodReceiver::Instance && m.name == initialize).collect();
        let prepended = model.body.iter().any(|item| {
            matches!(item, crate::dialect::ModelBodyItem::Unknown { expr, .. } if prepends(expr))
        });
        if !defs.is_empty()
            && defs.iter().all(|m| plain(&model.name, m))
            && !prepended
            && !may_define_initialize(model.methods())
            && !prepended_elsewhere(&model.name)
        {
            out.insert(model.name.clone());
        }
    }
    out
}

/// Any `super` in `expr`: bare, `super()`, `super(...)`, in a block or a
/// rescue. Reachability is not asked.
fn contains_super(expr: &Expr) -> bool {
    if matches!(&*expr.node, ExprNode::Super { .. }) {
        return true;
    }
    let mut found = false;
    expr.node.for_each_child(&mut |child| found = found || contains_super(child));
    found
}

/// Which part of a constructor a lookup question covers.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Question {
    /// `new` and the `initialize` it runs.
    NewOrInitialize,
    /// `new` alone.
    New,
}

/// Framework mixins verified not to replace `Klass.new` through a hook
/// (Rails 8.1.4, Sidekiq 8.1.7; oracle `framework_includes_new.rb`):
/// included into a class, its `new` is still `Class#new` and no module the
/// include adds to the singleton chain defines `new` or `allocate`. The
/// flag is whether an includer without an `initialize` of its own gets one
/// from it (`url_helpers` brings `ActionDispatch::Routing::UrlFor`'s,
/// `ActiveModel::Model` brings `ActiveModel::API`'s).
///
/// This answers only the constructor-lookup question. These modules are
/// not source modules for anything else (method resolution, keyword
/// owners, …). Re-verify the oracle on a Rails or Sidekiq upgrade.
const MIXINS_WITHOUT_CONSTRUCTOR_HOOK: &[(&str, bool)] = &[
    ("ActionView::Helpers::AssetTagHelper", false),
    ("ActionView::Helpers::NumberHelper", false),
    ("ActionView::Helpers::TextHelper", false),
    ("ActionView::Helpers::TagHelper", false),
    ("ActionView::Helpers::UrlHelper", false),
    ("ActionView::Helpers::SanitizeHelper", false),
    ("ActionView::Helpers::JavaScriptHelper", false),
    ("Rails.application.routes.url_helpers", true),
    // The same module as ingest records its include (`library_class`: the program's generated route helpers).
    ("RouteHelpers", true),
    ("ActiveModel::Model", true),
    ("ActiveModel::Validations", false),
    ("ActiveModel::Attributes", true),
    // Included into a model (campfire's `User`): its `class_methods` add finders, not `new`.
    ("ActionText::Attachable", false),
    ("Sidekiq::Worker", false),
    ("Enumerable", false),
    ("Comparable", false),
    // Included by view_component 4's `ViewComponent::Base`: each defines `html_escape` and its aliases only (Ruby 4.0.9, Rails 8.1).
    ("ERB::Escape", false),
    ("ActiveSupport::CoreExt::ERBUtil", false),
];

/// Not exempt like other instance-method `define_method`s: one named `initialize` replaces the owner's own `def initialize`.
fn may_define_initialize<'m>(mut methods: impl Iterator<Item = &'m MethodDef>) -> bool {
    fn names_initialize(expr: &Expr, method: &MethodDef) -> bool {
        if let ExprNode::Send { recv, method: called, args, .. } = &*expr.node
            && called.as_str() == "define_method"
            && recv.as_ref().is_none_or(|recv| matches!(&*recv.node, ExprNode::SelfRef))
            && args.first().is_none_or(|arg| may_name_initialize(arg, method, 0))
        {
            return true;
        }
        let mut found = false;
        expr.node.for_each_child(&mut |child| found = found || names_initialize(child, method));
        found
    }
    methods.any(|method| method.receiver == MethodReceiver::Class && names_initialize(&method.body, method))
}

// Not followed as values: any binding but a plain assignment (block, pattern, rescue, `&&=`, destructuring, in-place) may hold `initialize`.
fn assigned<'e>(expr: &'e Expr, local: &Symbol, out: &mut Vec<&'e Expr>, bound: &mut bool) {
    match &*expr.node {
        ExprNode::Assign { target: LValue::Var { name, .. }, value } if name == local => out.push(value),
        ExprNode::Send { recv: Some(recv), method: called, .. }
            if matches!(&*recv.node, ExprNode::Var { name, .. } if name == local)
                && (called.as_str().ends_with('!')
                    || matches!(called.as_str(), "replace" | "<<" | "concat" | "insert" | "prepend" | "[]=" | "clear" | "setbyte")) =>
        {
            *bound = true
        }
        ExprNode::Lambda { block_locals, .. } if block_locals.contains(local) => *bound = true,
        _ => {
            let mut names = Vec::new();
            crate::analyze::body::rebound_names(expr, &mut names);
            *bound |= names.contains(local);
        }
    }
    expr.node.for_each_child(&mut |child| assigned(child, local, out, bound));
}

/// Plain assignments of `local` in the method's body and parameter defaults; any other write or rebinding sets `bound`.
fn local_writes<'m>(method: &'m MethodDef, local: &Symbol) -> (Vec<&'m Expr>, bool) {
    let (mut values, mut bound) = (Vec::new(), false);
    for expr in std::iter::once(&method.body).chain(method.params.iter().filter_map(|param| param.default.as_ref())) {
        assigned(expr, local, &mut values, &mut bound);
    }
    (values, bound)
}

/// Not every computed name is unknown: text `initialize` cannot hold (`:"with_#{slot}"`) rules it out.
fn may_name_initialize(name: &Expr, method: &MethodDef, depth: u8) -> bool {
    const INITIALIZE: &str = "initialize";
    if depth > 4 {
        return true;
    }
    if let Some(literal) = literal_method_name(name) {
        return literal == INITIALIZE;
    }
    match &*name.node {
        ExprNode::StringInterp { parts } => parts.iter().all(|part| match part {
            crate::expr::InterpPart::Text { value } => INITIALIZE.contains(value.as_str()),
            crate::expr::InterpPart::Expr { .. } => true,
        }),
        ExprNode::Send { recv: Some(recv), method: conversion, args, block: None, .. }
            if args.is_empty() && matches!(conversion.as_str(), "to_sym" | "intern" | "to_s") =>
        {
            may_name_initialize(recv, method, depth + 1)
        }
        ExprNode::Var { name: local, .. } => {
            // Not a parameter's: the caller hands it in, so it may be anything.
            if method.params.iter().any(|param| &param.name == local) {
                return true;
            }
            let (values, bound) = local_writes(method, local);
            bound || values.is_empty() || values.iter().any(|value| may_name_initialize(value, method, depth + 1))
        }
        _ => true,
    }
}

/// Core iterators that yield without rebinding `self`, so a bare `define_method` in their block still lands on the class.
const KEEPS_SELF: &[&str] = &[
    "each", "each_with_object", "each_with_index", "each_pair", "each_key", "each_value", "map", "flat_map",
    "filter_map", "select", "reject", "times", "tap",
];

/// Core and standard-library modules verified not to replace `Klass.new`
/// when a class body extends them (Ruby 4.0.7): their instance methods,
/// which `extend` adds to the class's singleton, are the `def_delegator`
/// family, none is `new` or `allocate`, and `extended` is `Module`'s own,
/// so the class's `new` is still `Class#new`. An `extend` adds nothing to
/// the `initialize` the instance runs, so this answers both questions.
///
/// Only the class body's own `extend` (`forwardable_extend`): extended
/// onto the singleton class (`class << self`), Forwardable's delegators
/// define class methods. Not SingleForwardable, whose delegators land on
/// the class itself. And what a delegator declares is checked on its own
/// (`delegator_may_replace_constructor`): any declaration in the class
/// that may define `new`, `allocate` or `initialize` refuses it anyway.
fn core_receiver(recv: &Expr, rest_params: &[&Symbol]) -> bool {
    match &*recv.node {
        ExprNode::Array { .. } | ExprNode::Hash { .. } | ExprNode::Range { .. } => true,
        ExprNode::Lit { value: crate::expr::Literal::Int { .. } } => true,
        ExprNode::Var { name, .. } => rest_params.contains(&name),
        _ => false,
    }
}

const EXTENDS_WITHOUT_CONSTRUCTOR_HOOK: &[&str] = &["Forwardable"];

/// A framework, core or standard-library module verified to leave constructors alone when extended. `ActiveSupport::Concern`
/// brings `included`, `prepended`, `class_methods` and the two `*_features` hooks, for a module's own includers.
pub(super) fn leaves_constructors(spelling: &str) -> bool {
    let name = spelling.trim_start_matches("::");
    name == "ActiveSupport::Concern" || catalog_leaves(name, Question::NewOrInitialize) || EXTENDS_WITHOUT_CONSTRUCTOR_HOOK.contains(&name)
}

/// `extend Forwardable` (a catalog module) written in a class body, not
/// in its `class << self`, and not a module of the app's own by that name.
fn forwardable_extend(expr: &Expr, known_modules: &KnownModules) -> bool {
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { return false };
    method.as_str() == "extend"
        && expr.decisions & crate::expr::SINGLETON_BODY == 0
        && matches!(args.as_slice(), [arg] if mixin_spelling(arg).is_some_and(|name| EXTENDS_WITHOUT_CONSTRUCTOR_HOOK.contains(&name.as_str()))
            && !known_modules.name(arg))
}

/// Whether a delegator declaration (Forwardable's `def_delegator` family
/// and `delegate`/`instance_delegate`, SingleForwardable's
/// `single_delegate` family) may define `new`, `allocate` or `initialize`.
/// ActiveSupport's `delegate :a, to: target` shape is read as its own
/// (below). Otherwise every argument has to be a literal Symbol or
/// String, an Array of them, or a Hash whose keys and values are (a value
/// may also be `true`, `false` or `nil`, as ActiveSupport's `allow_nil:`
/// takes), and none may name one of the three, key or value alike (in
/// `instance_delegate initialize: :@setup, to: :@other`, `to` is a
/// forwarded name). Anything else (a constant, a splat or double splat, a
/// call) may name one, so it counts. In a `class << self` that extends
/// Forwardable, or a class body that extends SingleForwardable, `:new`
/// defines the class's own `new`; in a class body that extends Forwardable,
/// `:initialize` replaces the instance's (Ruby 4.0.7). Either way the
/// constructor is no longer the one the source spells, so the lookup is
/// unmodeled, whichever side the call stands on.
fn delegator_may_replace_constructor(method: &str, args: &[Expr]) -> bool {
    // ActiveSupport's `delegate :a, :b, to: target, prefix: …`: names first, then options whose values are not
    // names (`to: Registry`, `allow_nil: true`). Only a written constructor name counts; a prefixed name is
    // `prefix_name`, which never spells one. A splatted list stays as main reads it: under Forwardable this
    // shape raises ArgumentError (its `delegate` takes one Hash), so it defines nothing there.
    if let [names @ .., ExprNode::Hash { entries, .. }] = args.iter().map(|a| &*a.node).collect::<Vec<_>>().as_slice()
        && method == "delegate"
        && !names.is_empty()
        && !names.iter().any(|n| matches!(n, ExprNode::Hash { .. }))
        && entries.iter().any(|(key, _)| literal_method_name(key) == Some("to"))
    {
        return args[..names.len()]
            .iter()
            .any(|arg| literal_method_name(arg).is_some_and(|name| matches!(name, "new" | "allocate" | "initialize")));
    }
    fn name(expr: &Expr) -> bool {
        literal_method_name(expr).is_some_and(|name| !matches!(name, "new" | "allocate" | "initialize"))
    }
    fn names(expr: &Expr) -> bool {
        match &*expr.node {
            ExprNode::Array { elements, .. } => elements.iter().all(name),
            _ => name(expr),
        }
    }
    let settled = |arg: &Expr| match &*arg.node {
        ExprNode::Hash { entries, .. } => entries.iter().all(|(key, value)| {
            names(key)
                && (names(value)
                    || matches!(&*value.node, ExprNode::Lit { value: crate::expr::Literal::Bool { .. } | crate::expr::Literal::Nil }))
        }),
        _ => names(arg),
    };
    !args.iter().all(settled)
}

/// Whether `name` is a catalog mixin that leaves `question` unaffected.
fn catalog_leaves(name: &str, question: Question) -> bool {
    MIXINS_WITHOUT_CONSTRUCTOR_HOOK.iter().any(|(entry, brings_initialize)| {
        *entry == name && (question == Question::New || !brings_initialize)
    })
}

/// The catalog spelling of an `include` argument: a constant path, or the
/// `Rails.application.routes.url_helpers` call chain.
fn mixin_spelling(arg: &Expr) -> Option<String> {
    match &*arg.node {
        ExprNode::Const { path } => Some(
            path.iter().filter(|part| !part.as_str().is_empty()).map(|part| part.as_str()).collect::<Vec<_>>().join("::"),
        ),
        ExprNode::Send { recv: Some(recv), method, args, block: None, .. } if args.is_empty() => {
            let ExprNode::Send { recv: Some(recv), method: routes, args, block: None, .. } = &*recv.node else { return None };
            let ExprNode::Send { recv: Some(recv), method: application, args: app_args, block: None, .. } = &*recv.node else { return None };
            let ExprNode::Const { path } = &*recv.node else { return None };
            (args.is_empty()
                && app_args.is_empty()
                && method.as_str() == "url_helpers"
                && routes.as_str() == "routes"
                && application.as_str() == "application"
                && path.iter().filter(|p| !p.as_str().is_empty()).map(|p| p.as_str()).eq(["Rails"]))
            .then(|| "Rails.application.routes.url_helpers".to_string())
        }
        _ => None,
    }
}

fn initial_mutating_hook_modules(
    index: &SourceContractIndex<'_>,
    known_modules: &HashSet<ClassId>,
    question: Question,
) -> HashSet<ClassId> {
    fn module_graph_is_complete(
        index: &SourceContractIndex<'_>,
        owner: &ClassId,
        known_modules: &HashSet<ClassId>,
        question: Question,
        seen: &mut HashSet<ClassId>,
    ) -> bool {
        if catalog_leaves(owner.0.as_str(), question) {
            return true;
        }
        if !known_modules.contains(owner) {
            return false;
        }
        if !seen.insert(owner.clone()) {
            return true;
        }
        index
            .includes(owner)
            .iter()
            .all(|included| module_graph_is_complete(index, included, known_modules, question, seen))
    }
    known_modules
        .iter()
        .filter(|module| {
            !module_graph_is_complete(index, module, known_modules, question, &mut HashSet::default())
        })
        .cloned()
        .collect()
}

fn resolve_mutating_hook_modules(
    app: &App,
    owner_aliases: &ConstructorOwnerAliases,
    modules_with_custom_new: &HashSet<ClassId>,
    modules_with_custom_initialize: &HashSet<ClassId>,
    known_modules: &KnownModules,
    app_methods: &HashSet<Symbol>,
    question: Question,
    modules_with_mutating_hooks: &mut HashSet<ClassId>,
) {
    loop {
        let previous_len = modules_with_mutating_hooks.len();
        for class in super::classes(app).filter(|class| class.is_module) {
            for method in &class.methods {
                if method.receiver == MethodReceiver::Class
                    && is_method_lookup_hook(method.name.as_str())
                {
                    modules_with_mutating_hooks.insert(class.name.clone());
                    continue;
                }
                if !matches!(method.name.as_str(), "included" | "extended" | "prepended") {
                    continue;
                }
                let Some(callback_receiver) = method.params.first().map(|param| &param.name) else {
                    continue;
                };
                let context = ConstructorMutationContext {
                    owner_aliases,
                    modules_with_custom_new,
                    modules_with_custom_initialize,
                    known_modules,
                    app_methods,
                    defined_methods: app_methods,
                    modules_with_mutating_hooks,
                    hook_targets: None,
                    class_side_methods: None,
                    harmless_on_receiver: None,
                    question,
                };
                let scan = scan_constructor_mutations(
                    &method.body,
                    &context,
                    method.receiver == MethodReceiver::Class,
                    Some(callback_receiver),
                    None,
                );
                if scan.owner_mutated {
                    modules_with_mutating_hooks.insert(class.name.clone());
                }
            }
        }
        if modules_with_mutating_hooks.len() == previous_len {
            break;
        }
    }
}

#[derive(Default)]
struct AppLookupMutationFindings {
    hook_owners: HashSet<ClassId>,
    mutated_owners: HashSet<ClassId>,
    explicit_mutation_targets: HashSet<ClassId>,
}

fn collect_app_lookup_mutations(
    app: &App,
    index: &SourceContractIndex<'_>,
    context: &ConstructorMutationContext<'_>,
) -> AppLookupMutationFindings {
    let mut findings = AppLookupMutationFindings::default();
    let mut scan_in = |context: &ConstructorMutationContext<'_>,
                       expr: &Expr,
                       owner: Option<&ClassId>,
                       class_receiver: bool,
                       callback_receiver: Option<&Symbol>,
                       class_method: Option<&MethodDef>| {
        let scan = scan_constructor_mutations(expr, context, class_receiver, callback_receiver, class_method);
        findings
            .explicit_mutation_targets
            .extend(scan.explicit_targets);
        if scan.owner_mutated {
            if let Some(owner) = owner {
                findings.mutated_owners.insert(owner.clone());
            }
        }
    };
    for class in super::classes(app) {
        if class.methods.iter().any(|method| {
            method.receiver == MethodReceiver::Class && is_method_lookup_hook(method.name.as_str())
        }) {
            findings.hook_owners.insert(class.name.clone());
        }
        for expr in &class.unknown_calls {
            // A delegator that may define a constructor method still marks the class (`delegator_may_replace_constructor`).
            if forwardable_extend(expr, context.known_modules) {
                continue;
            }
            scan_in(context, expr, Some(&class.name), true, None, None);
        }
        for method in &class.methods {
            let callback_receiver = matches!(
                method.name.as_str(),
                "included" | "inherited" | "extended" | "prepended"
            )
            .then(|| method.params.first().map(|param| &param.name))
            .flatten();
            // Not a module's: its instance methods become a class's singleton ones when it is extended.
            let self_is_class = method.receiver == MethodReceiver::Class && !class.is_module;
            let harmless = (method.name.as_str() == "inherited" && method.receiver == MethodReceiver::Class && !class.is_module)
                .then(|| super::inherited_receiver::harmless_methods(app, index, context, &class.name, method));
            let context = &ConstructorMutationContext { harmless_on_receiver: harmless.as_ref(), ..*context };
            scan_in(
                context,
                &method.body,
                Some(&class.name),
                method.receiver == MethodReceiver::Class,
                callback_receiver,
                self_is_class.then_some(method),
            );
            for default in method
                .params
                .iter()
                .filter_map(|param| param.default.as_ref())
            {
                scan_in(
                    context,
                    default,
                    Some(&class.name),
                    method.receiver == MethodReceiver::Class,
                    callback_receiver,
                    None,
                );
            }
        }
    }
    let mut scan_mutations = |expr: &Expr,
                              owner: Option<&ClassId>,
                              class_receiver: bool,
                              callback_receiver: Option<&Symbol>,
                              class_method: Option<&MethodDef>| {
        scan_in(context, expr, owner, class_receiver, callback_receiver, class_method)
    };
    for model in &app.models {
        for item in &model.body {
            if let crate::dialect::ModelBodyItem::Unknown { expr, .. } = item {
                scan_mutations(expr, Some(&model.name), true, None, None);
            }
        }
        for method in model.methods() {
            scan_mutations(
                &method.body,
                Some(&model.name),
                method.receiver == MethodReceiver::Class,
                None,
                (method.receiver == MethodReceiver::Class).then_some(method),
            );
            scan_method_defaults(method, &mut scan_mutations, Some(&model.name));
        }
    }
    for test_module in &app.test_modules {
        if let Some(setup) = &test_module.setup {
            scan_mutations(setup, None, false, None, None);
        }
        for test in &test_module.tests {
            scan_mutations(&test.body, None, false, None, None);
        }
        for method in &test_module.helpers {
            scan_mutations(
                &method.body,
                None,
                method.receiver == MethodReceiver::Class,
                None,
                None,
            );
            scan_method_defaults(method, &mut scan_mutations, None);
        }
    }
    findings
}

fn is_method_lookup_hook(name: &str) -> bool {
    matches!(
        name,
        "method_added"
            | "method_removed"
            | "method_undefined"
            | "singleton_method_added"
            | "singleton_method_removed"
            | "singleton_method_undefined"
    )
}

/// Names that can replace `Class#new` without themselves being `new` or
/// `initialize`: the lookup hooks, and the callbacks that receive another
/// class and can install those hooks. `define_method(:summary)` stays safe.
fn defines_constructor_lookup_callback(name: &str) -> bool {
    is_method_lookup_hook(name)
        || matches!(name, "included" | "inherited" | "extended" | "prepended")
}

fn scan_method_defaults(
    method: &MethodDef,
    scan_mutations: &mut impl FnMut(&Expr, Option<&ClassId>, bool, Option<&Symbol>, Option<&MethodDef>),
    owner: Option<&ClassId>,
) {
    for default in method
        .params
        .iter()
        .filter_map(|param| param.default.as_ref())
    {
        scan_mutations(
            default,
            owner,
            method.receiver == MethodReceiver::Class,
            None,
            None,
        );
    }
}

fn constructor_contract<'a>(
    contracts: &SourceContractIndex<'a>,
    owner: &ClassId,
) -> Option<ConstructorContract<'a>> {
    if !contracts.verified(owner) {
        return Some(ConstructorContract::UnknownLookup);
    }
    // `new` itself may be replaced: no own `initialize` changes that.
    // Otherwise only a mixin's `initialize` is unmodeled, and the owner's
    // own plain one, which never passes the call on, shadows it.
    let unmodeled = inherits_unmodeled_constructor_lookup(contracts, owner, Question::New, &mut HashSet::default())
        || (inherits_unmodeled_constructor_lookup(contracts, owner, Question::NewOrInitialize, &mut HashSet::default())
            && !contracts.shadowing_initializers.contains(owner));
    if unmodeled {
        // An unmodeled mixin with no source constructor anywhere in the
        // modeled lookup chain: nothing was flattened that a verbatim
        // keyword call could mis-bind to, so keep the call as written.
        if !declares_source_constructor(contracts, owner, &mut HashSet::default()) {
            return None;
        }
        return Some(ConstructorContract::UnknownLookup);
    }
    if let Some((method, _)) = contracts.declaration(
        owner,
        &Symbol::from("new"),
        MethodReceiver::Class,
        &mut HashSet::default(),
    ) {
        return Some(ConstructorContract::CustomNew(Some(method)));
    }
    let (method, _) =
        contracts.effective_call(owner, &Symbol::from("new"), MethodReceiver::Class)?;
    if method.name.as_str() == "new" {
        Some(ConstructorContract::CustomNew(None))
    } else {
        Some(ConstructorContract::Initialize(method))
    }
}

fn declares_source_constructor(
    contracts: &SourceContractIndex<'_>,
    owner: &ClassId,
    seen: &mut HashSet<ClassId>,
) -> bool {
    if !seen.insert(owner.clone()) {
        return false;
    }
    contracts.unmodeled_constructor_lookup.contains(owner)
        || contracts
            .instance
            .contains_key(&(owner.clone(), Symbol::from("initialize")))
        || contracts
            .class
            .contains_key(&(owner.clone(), Symbol::from("new")))
        || contracts
            .includes(owner)
            .iter()
            .filter(|included| contracts.modules.contains(*included))
            .any(|included| declares_source_constructor(contracts, included, seen))
        || contracts
            .parent(owner)
            .is_some_and(|parent| declares_source_constructor(contracts, parent, seen))
}

fn inherits_unmodeled_constructor_lookup(
    contracts: &SourceContractIndex<'_>,
    owner: &ClassId,
    question: Question,
    seen: &mut HashSet<ClassId>,
) -> bool {
    if !seen.insert(owner.clone()) {
        return false;
    }
    let unmodeled = match question {
        Question::NewOrInitialize => &contracts.unmodeled_constructor_lookup,
        Question::New => &contracts.unmodeled_new_lookup,
    };
    unmodeled.contains(owner)
        || contracts.includes(owner).iter().any(|included| {
            (!contracts.modules.contains(included) && !catalog_leaves(included.0.as_str(), question))
                || inherits_unmodeled_constructor_lookup(contracts, included, question, seen)
        })
        || contracts
            .parent(owner)
            .is_some_and(|parent| inherits_unmodeled_constructor_lookup(contracts, parent, question, seen))
}

#[derive(Default)]
pub(super) struct ConstructorMutationScan {
    pub(super) owner_mutated: bool,
    pub(super) explicit_targets: HashSet<ClassId>,
}

pub(super) fn scan_constructor_mutations(
    expr: &Expr,
    context: &ConstructorMutationContext<'_>,
    owner_is_class_receiver: bool,
    callback_receiver: Option<&Symbol>,
    class_method: Option<&MethodDef>,
) -> ConstructorMutationScan {
    fn receiver_uses_callback(receiver: &Expr, callback_receiver: &Symbol) -> bool {
        match &*receiver.node {
            ExprNode::Var { name, .. } => name == callback_receiver,
            ExprNode::Send {
                recv: Some(recv), ..
            } => receiver_uses_callback(recv, callback_receiver),
            _ => false,
        }
    }
    // Not every app method handed a value of the receiver: a class-side one no body of which changes lookup only stores it (`child.virtual_path = child.identifier.gsub(…)`).
    fn runs_own_harmless_method(
        recv: Option<&Expr>,
        method: &Symbol,
        callback_receiver: &Symbol,
        context: &ConstructorMutationContext<'_>,
    ) -> bool {
        recv.is_some_and(|recv| matches!(&*recv.node, ExprNode::Var { name, .. } if name == callback_receiver))
            && context.class_side_methods.is_some_and(|names| names.contains(method))
            && (!context.app_methods.contains(method) || harmless_on_receiver(recv, method, callback_receiver, context))
    }
    /// A method that what `inherited`'s receiver answers with leaves lookup alone, whatever the app defines by its name.
    fn harmless_on_receiver(
        recv: Option<&Expr>,
        method: &Symbol,
        callback_receiver: &Symbol,
        context: &ConstructorMutationContext<'_>,
    ) -> bool {
        recv.is_some_and(|recv| matches!(&*recv.node, ExprNode::Var { name, .. } if name == callback_receiver))
            && context.harmless_on_receiver.is_some_and(|names| names.contains(method))
    }
    fn contains_callback(expr: &Expr, callback_receiver: &Symbol) -> bool {
        if matches!(&*expr.node, ExprNode::Var { name, .. } if name == callback_receiver) {
            return true;
        }
        let mut found = false;
        expr.node
            .for_each_child(&mut |child| found |= contains_callback(child, callback_receiver));
        found
    }

    #[allow(clippy::too_many_arguments)]
    fn visit(
        expr: &Expr,
        context: &ConstructorMutationContext<'_>,
        owner_is_class_receiver: bool,
        callback_receiver: Option<&Symbol>,
        self_is_class: bool,
        kept_block: bool,
        rest_params: &[&Symbol],
        result: &mut ConstructorMutationScan,
    ) {
        // Not any block: one its receiver may `instance_exec` (or a lambda run later) can make `self` a singleton class.
        let self_is_class = self_is_class && (kept_block || !matches!(&*expr.node, ExprNode::Lambda { .. }));
        if let ExprNode::Send {
            recv, method, args, block, ..
        } = &*expr.node
        {
            let defines_instance_method = context.question == Question::New
                && self_is_class
                && method.as_str() == "define_method"
                && recv.as_ref().is_none_or(|recv| matches!(&*recv.node, ExprNode::SelfRef));
            let mutates_lookup = !defines_instance_method && !callback_receiver.is_some_and(|callback_receiver| {
                eval_only_registers_filters(
                    recv.as_ref(),
                    method,
                    args,
                    block.as_ref(),
                    callback_receiver,
                    context.app_methods,
                )
            }) && mutates_constructor_lookup_method(
                method.as_str(),
                args,
                context.modules_with_custom_new,
                context.modules_with_custom_initialize,
                context.known_modules,
                context.modules_with_mutating_hooks,
                context.hook_targets,
                context.question,
            );
            // A send on the callback receiver mutates its lookup only when
            // the method is one that can (`mutates_lookup`) or one the app
            // defines, whose body may (`base.install_factory` after
            // `base.extend(Factory)`, or `base.send(:install_factory)`;
            // see `sends_app_method`): reading it (`base.methods`,
            // `base.respond_to?`) or calling a framework macro on it
            // (`base.before_action`) does not, the same rule as for a named
            // receiver. A send that passes the receiver on as an argument
            // keeps today's handling.
            let mutates_callback_receiver = callback_receiver.is_some_and(|callback_receiver| {
                ((mutates_lookup
                    || (sends_app_method(method, args, context.app_methods)
                        && !harmless_on_receiver(recv.as_ref(), method, callback_receiver, context)))
                    && recv
                        .as_ref()
                        .is_some_and(|recv| receiver_uses_callback(recv, callback_receiver)))
                    || (!runs_own_harmless_method(recv.as_ref(), method, callback_receiver, context)
                        && args
                            .iter()
                            .any(|arg| contains_callback(arg, callback_receiver)))
            });
            if mutates_lookup || mutates_callback_receiver {
                match recv.as_ref().map(|recv| &*recv.node) {
                    None | Some(ExprNode::SelfRef) if owner_is_class_receiver => {
                        result.owner_mutated = true;
                    }
                    Some(ExprNode::Var { name, .. })
                        if owner_is_class_receiver
                            && callback_receiver.is_some_and(|target| target == name) =>
                    {
                        result.owner_mutated = true;
                    }
                    // `singleton_class.define_method` / `.class_exec` change the owner's own singleton, where `new` lives.
                    Some(ExprNode::Send { recv: inner, method: singleton, args: singleton_args, .. })
                        if owner_is_class_receiver
                            && singleton.as_str() == "singleton_class"
                            && singleton_args.is_empty()
                            && inner.as_ref().is_none_or(|inner| matches!(&*inner.node, ExprNode::SelfRef)) =>
                    {
                        result.owner_mutated = true;
                    }
                    Some(ExprNode::Send { .. })
                        if owner_is_class_receiver && mutates_callback_receiver =>
                    {
                        result.owner_mutated = true;
                    }
                    Some(ExprNode::Const { path }) => {
                        let rooted = path.first().is_some_and(|part| part.as_str().is_empty());
                        let spelling = path
                            .iter()
                            .filter(|part| !part.as_str().is_empty())
                            .map(|part| part.as_str())
                            .collect::<Vec<_>>()
                            .join("::");
                        result
                            .explicit_targets
                            .extend(context.owner_aliases.resolve(&spelling, rooted).cloned());
                    }
                    _ => {}
                }
            }
        }
        // Not any receiver's once the app defines that iterator: its own may `instance_exec` the block on a singleton class.
        let kept = match &*expr.node {
            ExprNode::Send { recv: Some(recv), method, block: Some(block), .. }
                if KEEPS_SELF.contains(&method.as_str())
                    && (!context.defined_methods.contains(method) || core_receiver(recv, rest_params)) =>
            {
                Some(block)
            }
            _ => None,
        };
        expr.node.for_each_child(&mut |child| {
            visit(
                child,
                context,
                owner_is_class_receiver,
                callback_receiver,
                self_is_class,
                kept.is_some_and(|block| std::ptr::eq(block, child)),
                rest_params,
                result,
            )
        });
    }
    // Not a rest parameter written again or shadowed by a block's: it may no longer hold the Array.
    let rest_params: Vec<&Symbol> = class_method
        .map(|method| {
            method
                .params
                .iter()
                .filter(|param| {
                    let (values, bound) = local_writes(method, &param.name);
                    param.rest && values.is_empty() && !bound
                })
                .map(|param| &param.name)
                .collect()
        })
        .unwrap_or_default();
    let mut result = ConstructorMutationScan::default();
    visit(
        expr,
        context,
        owner_is_class_receiver,
        callback_receiver,
        class_method.is_some(),
        false,
        &rest_params,
        &mut result,
    );
    result
}

#[derive(Clone, Copy)]
pub(super) struct ConstructorMutationContext<'a> {
    pub(super) owner_aliases: &'a ConstructorOwnerAliases,
    pub(super) modules_with_custom_new: &'a HashSet<ClassId>,
    pub(super) modules_with_custom_initialize: &'a HashSet<ClassId>,
    pub(super) known_modules: &'a KnownModules,
    /// Every method name the app defines (`index_unmodeled_lookup_mutations`).
    pub(super) app_methods: &'a HashSet<Symbol>,
    /// Every method name the app defines, whether or not it changes lookup.
    pub(super) defined_methods: &'a HashSet<Symbol>,
    pub(super) modules_with_mutating_hooks: &'a HashSet<ClassId>,
    /// The module sets above, probed by spelling: once they are final.
    pub(super) hook_targets: Option<&'a HookTargets>,
    /// Every class-side method name the app defines, once `app_methods` is final.
    pub(super) class_side_methods: Option<&'a HashSet<Symbol>>,
    /// The app's methods that leave lookup alone when sent to the callback receiver (`inherited_receiver`).
    pub(super) harmless_on_receiver: Option<&'a HashSet<Symbol>>,
    pub(super) question: Question,
}

/// The modules a mixin call names that can change constructor lookup, per
/// call: `extend` (custom `new`, lookup hooks), `include` (custom
/// `initialize`, lookup hooks), `prepend` (either, lookup hooks). One probe
/// per constant instead of a scan of every module per argument.
pub(super) struct HookTargets {
    extend: KnownModules,
    include: KnownModules,
    prepend: KnownModules,
}

impl HookTargets {
    fn new(
        custom_new: &HashSet<ClassId>,
        custom_initialize: &HashSet<ClassId>,
        hooks: &HashSet<ClassId>,
    ) -> Self {
        let union = |sets: &[&HashSet<ClassId>]| {
            KnownModules::new(&sets.iter().flat_map(|set| set.iter().cloned()).collect())
        };
        Self {
            extend: union(&[custom_new, hooks]),
            include: union(&[custom_initialize, hooks]),
            prepend: union(&[custom_new, custom_initialize, hooks]),
        }
    }
}

/// "Does a constant name some known module" (`constant_names_class` against
/// each module) answered by one hash probe: a constant names a module when
/// its spelling is the module's whole name or a `::`-suffix of it, so every
/// such suffix of every module is stored.
pub(super) struct KnownModules {
    spellings: HashSet<String>,
    modules: Vec<ClassId>,
}

impl KnownModules {
    fn new(modules: &HashSet<ClassId>) -> Self {
        let mut spellings = HashSet::default();
        for module in modules {
            let parts: Vec<_> = module.0.as_str().split("::").collect();
            for start in 0..parts.len() {
                spellings.insert(parts[start..].join("::"));
            }
        }
        Self { spellings, modules: modules.iter().cloned().collect() }
    }

    fn name(&self, constant: &Expr) -> bool {
        match super::constant_spelling(constant) {
            None => false,
            // The empty spelling matches by the scan's own rule.
            Some(spelling) if spelling.is_empty() => self
                .modules
                .iter()
                .any(|module| super::constant_names_class(constant, module)),
            Some(spelling) => self.spellings.contains(&spelling),
        }
    }
}

pub(super) struct ConstructorOwnerAliases {
    exact: HashMap<String, HashSet<ClassId>>,
    suffixes: HashMap<String, HashSet<ClassId>>,
}

impl ConstructorOwnerAliases {
    pub(super) fn resolve(&self, spelling: &str, rooted: bool) -> impl Iterator<Item = &ClassId> {
        let exact = self
            .exact
            .get(spelling)
            .into_iter()
            .flat_map(|owners| owners.iter());
        let suffixes = (!rooted)
            .then(|| {
                self.suffixes
                    .get(spelling)
                    .into_iter()
                    .flat_map(|owners| owners.iter())
            })
            .into_iter()
            .flatten();
        exact.chain(suffixes)
    }
}

pub(super) fn constructor_owner_aliases(
    owners: impl Iterator<Item = ClassId>,
) -> ConstructorOwnerAliases {
    let mut exact: HashMap<String, HashSet<ClassId>> = HashMap::default();
    let mut suffixes: HashMap<String, HashSet<ClassId>> = HashMap::default();
    for owner in owners {
        exact
            .entry(owner.0.as_str().to_string())
            .or_default()
            .insert(owner.clone());
        let parts: Vec<_> = owner.0.as_str().split("::").collect();
        for start in 1..parts.len() {
            suffixes
                .entry(parts[start..].join("::"))
                .or_default()
                .insert(owner.clone());
        }
    }
    ConstructorOwnerAliases { exact, suffixes }
}

pub(super) fn literal_method_name(expr: &Expr) -> Option<&str> {
    match &*expr.node {
        ExprNode::Lit {
            value: crate::expr::Literal::Sym { value },
        } => Some(value.as_str()),
        ExprNode::Lit {
            value: crate::expr::Literal::Str { value },
        } => Some(value.as_str()),
        _ => None,
    }
}

/// A body of reads and local or instance variable writes: it runs nothing
/// else, whichever receiver it lands on. Anything not named here counts as
/// a call, including a setter write and a nested `def`'s stamped nil.
fn makes_no_call(method: &MethodDef) -> bool {
    fn runs_nothing(expr: &Expr) -> bool {
        if expr.diagnostic().is_some() || expr.nested_def().is_some() {
            return false;
        }
        match &*expr.node {
            ExprNode::Lit { .. }
            | ExprNode::Ivar { .. }
            | ExprNode::Var { .. }
            | ExprNode::SelfRef
            | ExprNode::Const { .. } => true,
            ExprNode::Seq { exprs } => exprs.iter().all(runs_nothing),
            ExprNode::Assign { target: LValue::Ivar { .. } | LValue::Var { .. }, value } => {
                runs_nothing(value)
            }
            _ => false,
        }
    }
    runs_nothing(&method.body)
        && method.params.iter().all(|param| param.default.as_ref().is_none_or(runs_nothing))
}

/// Action callback registrations. On a controller they add to its callback
/// chain and leave `new` and `initialize` alone (Rails 8.1.4,
/// `tests/included_hook_constructor/oracle.rb`).
const ACTION_CALLBACK_MACROS: &[&str] = &[
    "before_action",
    "after_action",
    "around_action",
    "append_before_action",
    "append_after_action",
    "append_around_action",
    "prepend_before_action",
    "prepend_after_action",
    "prepend_around_action",
    "skip_before_action",
    "skip_after_action",
    "skip_around_action",
];

/// What a guard around such a registration may ask of the receiver.
const LOOKUP_READS: &[&str] = &[
    "include?",
    "instance_methods",
    "method_defined?",
    "methods",
    "public_instance_methods",
    "public_method_defined?",
    "public_methods",
    "respond_to?",
    "singleton_methods",
];

/// Whether `recv.method(args) { block }` is an eval, on the hook's own
/// receiver, of a literal block that can't change constructor lookup:
/// `base.instance_eval { before_action(:load) if base.methods.include?(:before_action) }`.
/// That block is the `base.before_action` the scan already accepts, written
/// through `self`.
///
/// Inside an eval block `self` is the includer, so any call may reach `new`
/// by a route the name-based scan doesn't follow: `def new`, `eval`,
/// `private_class_method :new`, a `Method` object, `singleton_class`, `self`
/// through a local. Hence an allow-list over the whole block rather than a
/// search for bad calls: anything it doesn't name keeps the eval's refusal.
/// Names the app defines stay out because their bodies are app code.
fn eval_only_registers_filters(
    recv: Option<&Expr>,
    method: &Symbol,
    args: &[Expr],
    block: Option<&Expr>,
    callback_receiver: &Symbol,
    app_methods: &HashSet<Symbol>,
) -> bool {
    fn framework_name(names: &[&str], method: &Symbol, app_methods: &HashSet<Symbol>) -> bool {
        names.contains(&method.as_str()) && !app_methods.contains(method)
    }
    fn is_implicit_self(recv: Option<&Expr>) -> bool {
        recv.is_none_or(|recv| matches!(&*recv.node, ExprNode::SelfRef))
    }
    /// Ingest writes a nested `def` as a stamped nil, so a nil isn't
    /// always nothing: `def new` in the block, or `before_action(def new; end)`.
    fn is_unstamped(expr: &Expr) -> bool {
        expr.diagnostic().is_none() && expr.nested_def().is_none()
    }
    /// A value with no calls in it: a filter name or an `only:` list.
    fn is_literal(expr: &Expr) -> bool {
        if !is_unstamped(expr) {
            return false;
        }
        match &*expr.node {
            ExprNode::Lit { .. } => true,
            ExprNode::Array { elements, .. } => elements.iter().all(is_literal),
            ExprNode::Hash { entries, .. } => {
                entries.iter().all(|(key, value)| is_literal(key) && is_literal(value))
            }
            _ => false,
        }
    }
    fn is_read(expr: &Expr, callback_receiver: &Symbol, app_methods: &HashSet<Symbol>) -> bool {
        let ExprNode::Send { recv, method, args, block: None, .. } = &*expr.node else {
            return false;
        };
        is_unstamped(expr)
            && framework_name(LOOKUP_READS, method, app_methods)
            && args.iter().all(is_literal)
            && (is_implicit_self(recv.as_ref())
                || recv.as_ref().is_some_and(|recv| {
                    matches!(&*recv.node, ExprNode::Var { name, .. } if name == callback_receiver)
                        || is_read(recv, callback_receiver, app_methods)
                }))
    }
    fn is_registration(expr: &Expr, callback_receiver: &Symbol, app_methods: &HashSet<Symbol>) -> bool {
        if !is_unstamped(expr) {
            return false;
        }
        match &*expr.node {
            ExprNode::Lit { value: crate::expr::Literal::Nil } => true,
            ExprNode::Seq { exprs } => {
                exprs.iter().all(|expr| is_registration(expr, callback_receiver, app_methods))
            }
            ExprNode::If { cond, then_branch, else_branch } => {
                is_read(cond, callback_receiver, app_methods)
                    && is_registration(then_branch, callback_receiver, app_methods)
                    && is_registration(else_branch, callback_receiver, app_methods)
            }
            ExprNode::Send { recv, method, args, block: None, .. } => {
                is_implicit_self(recv.as_ref())
                    && framework_name(ACTION_CALLBACK_MACROS, method, app_methods)
                    && args.iter().all(is_literal)
            }
            _ => false,
        }
    }

    if !matches!(
        method.as_str(),
        "class_eval" | "module_eval" | "instance_eval" | "class_exec" | "instance_exec"
    ) || !args.is_empty()
        || !recv.is_some_and(|recv| {
            matches!(&*recv.node, ExprNode::Var { name, .. } if name == callback_receiver)
        })
    {
        return false;
    }
    matches!(
        block.map(|block| &*block.node),
        Some(ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, body, .. })
            if params.is_empty()
                && extra_params.is_empty()
                && is_registration(body, callback_receiver, app_methods)
    )
}

/// A method that may change lookup by what it is handed (`extend(Factory)`), or by running code (`class_eval`).
fn lookup_primitive(name: &str) -> bool {
    matches!(
        name,
        "include" | "extend" | "prepend" | "define_method" | "define_singleton_method" | "remove_method" | "undef_method"
            | "alias_method" | "class_eval" | "module_eval" | "instance_eval" | "class_exec" | "module_exec" | "instance_exec"
            | "send" | "public_send" | "__send__"
    )
}

/// Whether running `method` may change constructor lookup, given the app's methods that may (`context.app_methods`).
pub(super) fn changes_lookup(method: &MethodDef, context: &ConstructorMutationContext<'_>) -> bool {
    fn visit(expr: &Expr, name: &Symbol, changes: &mut dyn FnMut(&Symbol, &[Expr]) -> bool, found: &mut bool) {
        if *found {
            return;
        }
        if expr.diagnostic().is_some() || expr.nested_def().is_some() {
            *found = true;
            return;
        }
        // Not the explicit sends alone: a bound method (`recv.method(:install)`) runs its name when called, and an
        // attribute's compound or multiple assignment calls its writer.
        let writer = |attr: &Symbol| Symbol::from(format!("{}=", attr.as_str()).as_str());
        let implicit = match &*expr.node {
            // Not the reference's own arguments: the bound method runs with the later call's, so a primitive whose
            // effect its arguments decide (`method(:extend).call(Factory)`) counts whatever it is handed.
            ExprNode::MethodRef { name: referenced, .. } => lookup_primitive(referenced.as_str()) || changes(referenced, &[]),
            ExprNode::Send { method, args, .. } if matches!(method.as_str(), "method" | "public_method" | "instance_method") => {
                args.first().map(literal_method_name).is_none_or(|name| {
                    name.is_none_or(|name| lookup_primitive(name) || changes(&Symbol::from(name), &[]))
                })
            }
            ExprNode::OpAssign { target: crate::expr::LValue::Attr { name: attr, .. }, value, .. } => {
                changes(attr, &[]) || changes(&writer(attr), std::slice::from_ref(value))
            }
            ExprNode::MultiAssign { targets, .. } => targets
                .iter()
                .any(|target| matches!(target, crate::expr::LValue::Attr { name: attr, .. } if changes(&writer(attr), &[]))),
            _ => false,
        };
        if implicit {
            *found = true;
            return;
        }
        match &*expr.node {
            ExprNode::Send { method, args, .. } if changes(method, args) => {
                *found = true;
                return;
            }
            // Not the `super` call's own arguments alone: a zsuper passes the method's, so a primitive's override (`def self.include(*m) = super`) changes lookup whatever it is handed.
            ExprNode::Super { .. }
                if changes(name, &[])
                    || lookup_primitive(name.as_str())
                    || is_method_lookup_hook(name.as_str())
                    || defines_constructor_lookup_callback(name.as_str()) =>
            {
                *found = true;
                return;
            }
            _ => {}
        }
        expr.node.for_each_child(&mut |child| visit(child, name, changes, found));
    }
    let mut changes = |called: &Symbol, args: &[Expr]| {
        mutates_constructor_lookup_method(
            called.as_str(),
            args,
            context.modules_with_custom_new,
            context.modules_with_custom_initialize,
            context.known_modules,
            context.modules_with_mutating_hooks,
            context.hook_targets,
            context.question,
        ) || sends_app_method(called, args, context.app_methods)
            || (matches!(called.as_str(), "send" | "public_send" | "__send__")
                && args.first().and_then(literal_method_name).is_none())
    };
    let mut found = false;
    visit(&method.body, &method.name, &mut changes, &mut found);
    for default in method.params.iter().filter_map(|param| param.default.as_ref()) {
        visit(default, &method.name, &mut changes, &mut found);
    }
    found
}

// Not every app method's name: one no definition of which changes lookup, sends by a built name, or calls such a method runs code that cannot reach it.
fn lookup_changing_methods(app: &App, context: &ConstructorMutationContext<'_>) -> HashSet<Symbol> {
    let methods: Vec<&MethodDef> = super::classes(app)
        .flat_map(|class| class.methods.iter())
        .chain(app.models.iter().flat_map(|model| model.methods()))
        .chain(app.test_modules.iter().flat_map(|module| module.helpers.iter()))
        .filter(|method| context.app_methods.contains(&method.name))
        .collect();
    let mut changers: HashSet<Symbol> = HashSet::default();
    loop {
        let before = changers.len();
        for method in &methods {
            if !changers.contains(&method.name)
                && changes_lookup(method, &ConstructorMutationContext { app_methods: &changers, ..*context })
            {
                changers.insert(method.name.clone());
            }
        }
        if changers.len() == before {
            return changers;
        }
    }
}

/// Whether `method(args)` runs a method the app defines: by name, or
/// through `send` / `public_send` / `__send__` with a literal name. A
/// dynamic send with any other name may run one, so it counts.
fn sends_app_method(method: &Symbol, args: &[Expr], app_methods: &HashSet<Symbol>) -> bool {
    if matches!(method.as_str(), "send" | "public_send" | "__send__") {
        // Not the literal name alone: `public_send(:send, :install, …)` runs what the inner send names.
        return match args.split_first().map(|(first, rest)| (literal_method_name(first), rest)) {
            Some((Some(name), rest)) => sends_app_method(&Symbol::from(name), rest, app_methods),
            _ => true,
        };
    }
    app_methods.contains(method)
}

fn mutates_constructor_lookup_method(
    method: &str,
    args: &[Expr],
    modules_with_custom_new: &HashSet<ClassId>,
    modules_with_custom_initialize: &HashSet<ClassId>,
    known_modules: &KnownModules,
    modules_with_mutating_hooks: &HashSet<ClassId>,
    hook_targets: Option<&HookTargets>,
    question: Question,
) -> bool {
    if matches!(method, "send" | "public_send" | "__send__") {
        let Some((dynamic_method, rest)) = args.split_first() else {
            return false;
        };
        let Some(dynamic_method) = literal_method_name(dynamic_method) else {
            return false;
        };
        if matches!(dynamic_method, "new" | "initialize") {
            return true;
        }
        return mutates_constructor_lookup_method(
            dynamic_method,
            rest,
            modules_with_custom_new,
            modules_with_custom_initialize,
            known_modules,
            modules_with_mutating_hooks,
            hook_targets,
            question,
        );
    }
    match method {
        "extend" => args
            .iter()
            .filter(|arg| {
                !super::constant_names_class(arg, &ClassId(Symbol::from("ActiveSupport::Concern")))
            })
            .any(|arg| {
                if inline_module_leaves_constructor(arg) {
                    return false;
                }
                (match hook_targets {
                    Some(targets) => targets.extend.name(arg),
                    None => modules_with_custom_new
                        .iter()
                        .chain(modules_with_mutating_hooks)
                        .any(|module| super::constant_names_class(arg, module)),
                }) || !known_modules.name(arg)
            }),
        "include" => args.iter().any(|arg| {
            if mixin_spelling(arg).is_some_and(|name| catalog_leaves(&name, question))
                || inline_module_leaves_constructor(arg)
            {
                return false;
            }
            (match hook_targets {
                Some(targets) => targets.include.name(arg),
                None => modules_with_custom_initialize
                    .iter()
                    .chain(modules_with_mutating_hooks)
                    .any(|module| super::constant_names_class(arg, module)),
            }) || !known_modules.name(arg)
        }),
        // `prepend` can be written on either an instance class or its
        // singleton class. The normalized call no longer carries that
        // syntactic context, so fail closed for either constructor slot.
        "prepend" => args.iter().any(|arg| {
            if inline_module_leaves_constructor(arg) {
                return false;
            }
            (match hook_targets {
                Some(targets) => targets.prepend.name(arg),
                None => modules_with_custom_new
                    .iter()
                    .chain(modules_with_custom_initialize)
                    .chain(modules_with_mutating_hooks)
                    .any(|module| super::constant_names_class(arg, module)),
            }) || !known_modules.name(arg)
        }),
        "def_delegator" | "def_delegators" | "def_instance_delegator" | "def_instance_delegators"
        | "def_single_delegator" | "def_single_delegators" | "delegate" | "instance_delegate" | "single_delegate" => {
            delegator_may_replace_constructor(method, args)
        }
        "define_method" | "define_singleton_method" => args.first().is_none_or(|arg| {
            literal_method_name(arg).is_none_or(|name| {
                matches!(name, "new" | "initialize") || defines_constructor_lookup_callback(name)
            })
        }),
        "remove_method" | "undef_method" => args.iter().any(|arg| {
            literal_method_name(arg).is_none_or(|name| {
                matches!(name, "new" | "initialize") || defines_constructor_lookup_callback(name)
            })
        }),
        "class_eval"
        | "module_eval"
        | "instance_eval"
        | "class_exec"
        | "instance_exec" => true,
        "alias_method" => args.iter().any(|arg| {
            literal_method_name(arg).is_some_and(|name| matches!(name, "new" | "initialize"))
        }),
        _ => false,
    }
}

/// An inline `Module.new do ... end` passed directly to `prepend`/`include`/`extend`
/// whose body exclusively defines non-constructor, non-hook methods via
/// `define_method(:lit) { ... }` cannot alter `new` or `initialize` lookup.
fn inline_module_leaves_constructor(arg: &Expr) -> bool {
    let ExprNode::Send {
        recv: Some(recv),
        method,
        args,
        block: Some(block),
        ..
    } = &*arg.node
    else {
        return false;
    };
    if method.as_str() != "new" || !args.is_empty() {
        return false;
    }
    let is_module_const = match &*recv.node {
        ExprNode::Const { path } => {
            matches!(path.as_slice(), [m] if m.as_str() == "Module")
                || matches!(path.as_slice(), [root, m] if root.as_str().is_empty() && m.as_str() == "Module")
        }
        _ => false,
    };
    if !is_module_const {
        return false;
    }
    let ExprNode::Lambda {
        params,
        rest_param: None,
        extra_params,
        block_param: None,
        body,
        ..
    } = &*block.node
    else {
        return false;
    };
    if !params.is_empty() || !extra_params.is_empty() {
        return false;
    }
    fn safe_stmt(stmt: &Expr) -> bool {
        match &*stmt.node {
            ExprNode::Seq { exprs } => exprs.iter().all(safe_stmt),
            ExprNode::Send {
                recv: None,
                method,
                args,
                block: Some(blk),
                ..
            } if method.as_str() == "define_method"
                && args.len() == 1
                && matches!(&*blk.node, ExprNode::Lambda { .. }) =>
            {
                literal_method_name(&args[0]).is_some_and(|name| {
                    !matches!(name, "new" | "initialize")
                        && !defines_constructor_lookup_callback(name)
                })
            }
            _ => false,
        }
    }
    safe_stmt(body)
}

#[cfg(test)]
mod tests {
    use crate::det::HashSet;

    use super::super::constant_spelling;
    use super::{KnownModules, constructor_owner_aliases};
    use crate::ident::{ClassId, Symbol};

    #[test]
    fn relative_constructor_receiver_keeps_lexical_suffix_candidates() {
        let owners = [
            ClassId(Symbol::from("A::Item")),
            ClassId(Symbol::from("Outer::A::Item")),
        ];
        let aliases = constructor_owner_aliases(owners.iter().cloned());
        let relative: HashSet<_> = aliases
            .resolve("A::Item", false)
            .map(|owner| owner.0.as_str())
            .collect();
        assert_eq!(relative, HashSet::from_iter(["A::Item", "Outer::A::Item"]));
        let short: HashSet<_> = aliases
            .resolve("Item", false)
            .map(|owner| owner.0.as_str())
            .collect();
        assert_eq!(short, HashSet::from_iter(["A::Item", "Outer::A::Item"]));
        let rooted: Vec<_> = aliases
            .resolve("A::Item", true)
            .map(|owner| owner.0.as_str())
            .collect();
        assert_eq!(rooted, ["A::Item"]);
    }

    #[test]
    fn known_modules_answer_what_the_per_module_scan_answers() {
        use crate::expr::{Expr, ExprNode};
        let modules: HashSet<ClassId> = ["A::B::C", "X", "Outer::Concern", "Y::Z"]
            .iter()
            .map(|name| ClassId(Symbol::from(*name)))
            .collect();
        let known = KnownModules::new(&modules);
        for spelling in [
            vec!["A", "B", "C"],
            vec!["B", "C"],
            vec!["C"],
            vec!["A", "B"],
            vec!["B"],
            vec!["X"],
            vec!["", "X"],
            vec!["", "C"],
            vec!["Concern"],
            vec!["Outer", "Concern"],
            vec!["Z"],
            vec!["Y", "Z"],
            vec!["Y"],
            vec!["W"],
            vec!["Outer"],
            vec![],
            vec![""],
            vec!["", ""],
        ] {
            let path: Vec<_> = spelling.iter().map(|s| Symbol::from(*s)).collect();
            let constant = Expr::new(crate::span::Span::synthetic(), ExprNode::Const { path });
            let scan = modules
                .iter()
                .any(|module| super::super::constant_names_class(&constant, module));
            assert_eq!(known.name(&constant), scan, "{spelling:?}");
            // `constant_names_class` is the allocating formulation, matched from the end.
            let written = constant_spelling(&constant).unwrap();
            let reference = modules
                .iter()
                .any(|m| m.0.as_str() == written || m.0.as_str().ends_with(&format!("::{written}")));
            assert_eq!(scan, reference, "{spelling:?}");
        }
        let not_const = Expr::new(crate::span::Span::synthetic(), ExprNode::SelfRef);
        assert!(!known.name(&not_const));
    }

    #[test]
    fn inline_module_new_only_defining_ordinary_methods_leaves_constructor() {
        use crate::expr::{BlockStyle, Expr, ExprNode, Literal};
        use crate::span::Span;
        let mk_module = |body: Expr| {
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(Expr::new(
                        Span::synthetic(),
                        ExprNode::Const { path: vec![Symbol::from("Module")] },
                    )),
                    method: Symbol::from("new"),
                    args: vec![],
                    block: Some(Expr::new(
                        Span::synthetic(),
                        ExprNode::Lambda {
                            params: vec![],
                            rest_param: None,
                            extra_params: vec![],
                            block_param: None,
                            block_locals: vec![],
                            body,
                            block_style: BlockStyle::Do,
                        },
                    )),
                    parenthesized: false,
                },
            )
        };
        let mk_define = |name: &str| {
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: None,
                    method: Symbol::from("define_method"),
                    args: vec![Expr::new(
                        Span::synthetic(),
                        ExprNode::Lit { value: Literal::Sym { value: Symbol::from(name) } },
                    )],
                    block: Some(Expr::new(
                        Span::synthetic(),
                        ExprNode::Lambda {
                            params: vec![],
                            rest_param: None,
                            extra_params: vec![],
                            block_param: None,
                            block_locals: vec![],
                            body: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }),
                            block_style: BlockStyle::Do,
                        },
                    )),
                    parenthesized: true,
                },
            )
        };
        assert!(super::inline_module_leaves_constructor(&mk_module(mk_define("mine_count"))));
        assert!(!super::inline_module_leaves_constructor(&mk_module(mk_define("initialize"))));
        assert!(!super::inline_module_leaves_constructor(&mk_module(mk_define("new"))));
        assert!(!super::inline_module_leaves_constructor(&mk_module(mk_define("included"))));
        assert!(!super::inline_module_leaves_constructor(&mk_module(Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: None,
                method: Symbol::from("attr_accessor"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        ))));
    }
}
