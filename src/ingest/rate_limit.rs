//! `rate_limit to: N, within: D, …` → a `before_action` and the private
//! method it runs.
//!
//! actionpack's `ActionController::RateLimiting` (7.2+; the Rails 8
//! authentication generator writes one on `SessionsController#create`
//! and one on `PasswordsController#create`, so the Rails Guides store
//! carries two) is one filter:
//!
//! ```ruby
//! rate_limit to: 10, within: 3.minutes, only: :create,
//!            with: -> { redirect_to new_session_path, alert: "Try again later." }
//! ```
//!
//! ```ruby
//! before_action -> { rate_limiting(to:, within:, by:, with:, store:, name:) }, **options
//!
//! def rate_limiting(to:, within:, by:, with:, store:, name:)
//!   cache_key = ["rate-limit", controller_path, name, instance_exec(&by)].compact.join(":")
//!   count = store.increment(cache_key, 1, expires_in: within)
//!   instance_exec(&with) if count && count > to
//! end
//! ```
//!
//! Filters are installed only after private-method synth succeeds, so a
//! failed re-ingest never leaves orphan `before_action`s (same collect →
//! synth → install shape as `invisible_captcha`).
//!
//! Generated here as a real method and a real filter, the way
//! `allow_browser` is, because every consumer downstream reads methods
//! and filters and none reads a class-body macro:
//!
//! ```ruby
//! def rate_limit_create
//!   if ActionController::RateLimiter.exceeded?(self.class.cache_store, "rate-limit:sessions:" + (request.remote_ip).to_s, 180, 10)
//!     redirect_to new_session_path, alert: "Try again later."
//!   end
//! end
//! ```
//!
//! plus `before_action :rate_limit_create` with the macro's `only:` /
//! `except:`. The counter and its window live in the shared runtime
//! (`ActionController::RateLimiter`, calling `increment` on the
//! controller's class-level `cache_store`, Rails' default `store:`).
//!
//! WHAT IS FOLDED AT INGEST. `within:` written as `<int>.<unit>` becomes
//! the seconds literal, so the generated method carries no Duration;
//! any other expression is forwarded through `.to_i`. `by:` and `with:`
//! accept `->` lambdas — their bodies are re-rendered to source and
//! ingested inside the method — and `with:` also accepts a method symbol.
//! Both also follow a uniquely declared, static constant holding such a
//! value (`with: RATE_LIMITED`), provided the lambda neither captures
//! outer locals nor depends on another owner's lexical constants.
//! They default to `request.remote_ip` and
//! `head :too_many_requests`, actionpack's own defaults. `controller_path`
//! is the class name underscored, which is what Rails derives too, and
//! `scope: controller_path` / `scope: self.controller_path` expands the
//! same way when `self.controller_path` is not overridden.
//!
//! An explicit `store:` is captured in a controller constant at class
//! load, not evaluated on each request. The filter reads the declaring
//! controller's constant even when inherited by a child controller.
//!
//! WHAT IS LEFT. A `by:` that is not a lambda (or constant holding one),
//! a `with:` that is neither a parameterless lambda nor a directly
//! callable method symbol (or constant holding one), a store
//! expression depending on class-body locals or instance variables, a
//! computed scope other than unoverridden `controller_path`, or a `name:`
//! that is not a literal — the macro stays
//! where it was and the survey names it, which is the contract for a
//! class-body macro roundhouse cannot expand (`report_unrecognized_controller_macros`).
//! The method reaches the ruby-family lanes fully; a strict target
//! carries the `RateLimiter` call as a runtime seam, the posture
//! `allow_browser`'s concern form already has.

use crate::dialect::{Controller, ControllerBodyItem, LibraryClass};
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::Symbol;

use super::controller_macro_synth::{
    append_private_actions, install_before_filter,
};

#[derive(Clone)]
struct Limit {
    method: String,
    to_src: String,
    within_src: String,
    key_prelude: Option<String>,
    key_src: String,
    with_src: String,
    store: Option<Expr>,
    store_src: String,
    store_constant: Option<Symbol>,
    only: Vec<Symbol>,
    except: Vec<Symbol>,
    only_present: bool,
    if_cond: Option<Symbol>,
    unless_cond: Option<Symbol>,
    if_cond_expr: Option<Expr>,
    unless_cond_expr: Option<Expr>,
}

/// A boot constant is admitted only from a file consisting of its one
/// declaration. Other writes are remembered so a conditional/duplicate
/// declaration cannot accidentally look like a unique static store.
pub(super) struct InitializerStore {
    name: Symbol,
    value: Option<Expr>,
}

pub(super) fn initializer_stores(source: &[u8], file: &str) -> Vec<InitializerStore> {
    use super::util::{constant_id_str, flatten_statements};
    use ruby_prism::Visit;
    let parsed = ruby_prism::parse(source);
    let root = parsed.node();
    let Some(program) = root.as_program_node() else { return Vec::new() };
    let statements = flatten_statements(program.statements().as_node());
    struct Writes<'a> {
        file: &'a str,
        direct: Option<(u32, u32)>,
        stores: Vec<InitializerStore>,
    }
    impl Writes<'_> {
        fn blocked(&mut self, name: Option<ruby_prism::ConstantId<'_>>) {
            if let Some(name) = name {
                self.stores.push(InitializerStore {
                    name: Symbol::from(constant_id_str(&name)), value: None,
                });
            }
        }
    }
    // Walk nested scopes too: an explicitly global target can be written
    // from a class/module body or a setup method. Ambiguous lexical writes
    // conservatively block that name rather than proving a false sole writer.
    impl<'pr> Visit<'pr> for Writes<'_> {
        fn visit_constant_write_node(&mut self, write: &ruby_prism::ConstantWriteNode<'pr>) {
            let loc = write.location();
            let value = if self.direct == Some(super::prism_api::span_offsets(&loc)) {
                let (value, _) = super::prism::scope(|| super::survey::without_recording(|| super::ingest_expr(&write.value(), self.file)));
                value.ok().filter(boot_store_expression)
            } else { None };
            self.stores.push(InitializerStore { name: Symbol::from(constant_id_str(&write.name())), value });
            ruby_prism::visit_constant_write_node(self, write);
        }
        fn visit_constant_and_write_node(&mut self, node: &ruby_prism::ConstantAndWriteNode<'pr>) {
            self.blocked(Some(node.name()));
            ruby_prism::visit_constant_and_write_node(self, node);
        }
        fn visit_constant_or_write_node(&mut self, node: &ruby_prism::ConstantOrWriteNode<'pr>) {
            self.blocked(Some(node.name()));
            ruby_prism::visit_constant_or_write_node(self, node);
        }
        fn visit_constant_operator_write_node(&mut self, node: &ruby_prism::ConstantOperatorWriteNode<'pr>) {
            self.blocked(Some(node.name()));
            ruby_prism::visit_constant_operator_write_node(self, node);
        }
        fn visit_constant_path_write_node(&mut self, node: &ruby_prism::ConstantPathWriteNode<'pr>) {
            self.blocked(node.target().name());
            ruby_prism::visit_constant_path_write_node(self, node);
        }
        fn visit_constant_path_and_write_node(&mut self, node: &ruby_prism::ConstantPathAndWriteNode<'pr>) {
            self.blocked(node.target().name());
            ruby_prism::visit_constant_path_and_write_node(self, node);
        }
        fn visit_constant_path_or_write_node(&mut self, node: &ruby_prism::ConstantPathOrWriteNode<'pr>) {
            self.blocked(node.target().name());
            ruby_prism::visit_constant_path_or_write_node(self, node);
        }
        fn visit_constant_path_operator_write_node(&mut self, node: &ruby_prism::ConstantPathOperatorWriteNode<'pr>) {
            self.blocked(node.target().name());
            ruby_prism::visit_constant_path_operator_write_node(self, node);
        }
        fn visit_constant_target_node(&mut self, node: &ruby_prism::ConstantTargetNode<'pr>) {
            self.blocked(Some(node.name()));
        }
        fn visit_constant_path_target_node(&mut self, node: &ruby_prism::ConstantPathTargetNode<'pr>) {
            self.blocked(node.name());
            ruby_prism::visit_constant_path_target_node(self, node);
        }
    }
    let direct = if let [statement] = statements.as_slice() {
        let loc = statement.location();
        Some(super::prism_api::span_offsets(&loc))
    } else { None };
    let mut writes = Writes { file, direct, stores: Vec::new() };
    writes.visit(&root);
    writes.stores
}

pub(super) fn lower_rate_limit(
    app: &mut crate::App,
    blocked: std::collections::BTreeSet<Symbol>,
    resolver: &crate::analyze::ConstResolver,
    sources: &[crate::span::SourceFile],
) {
    let boot_constants: std::collections::BTreeSet<Symbol> = app.library_classes.iter()
        .filter(|class| class.name.0.as_str() == "Object")
        .flat_map(|class| class.constants().map(|(name, _)| name.clone())).collect();
    let contexts = store_contexts(app);
    let bindings = store_bindings(app);
    let handler_env = HandlerEnv::build(app, &blocked, resolver, sources);
    let boot_values: std::collections::BTreeMap<_, _> = app.library_classes.iter()
        .filter(|class| class.name.0.as_str() == "Object")
        .flat_map(|class| class.constants().cloned()).collect();
    for (ctrl_idx, controller) in app.controllers.iter_mut().enumerate() {
        let context = &contexts[&controller.name];
        let local = &context.constants;
        let limits: Vec<_> = collect_limits(
            controller,
            Some(ctrl_idx),
            context.overrides_controller_path,
            Some(&handler_env),
        ).into_iter().filter_map(|(idx, mut limit)| {
            if let Some(value) = limit.store.as_mut() {
                if !resolve_store_receiver(value, resolver, &bindings) { return None; }
                if depends_on_discarded_configuration(value, &controller.name, &contexts, &boot_values,
                    &mut std::collections::BTreeSet::new(), resolver, &bindings) { return None; }
                if let Some(StoreReference { name, global }) = store_reference(value) {
                    if global || !local.contains_key(&name) {
                        if blocked.contains(&name) || (global && !boot_constants.contains(&name)) { return None; }
                        if boot_constants.contains(&name) {
                            // Name the captured boot binding explicitly. Spinel's
                            // class-body lookup does not search Object implicitly.
                            value.node = Box::new(ExprNode::Const {
                                path: vec![Symbol::from("::Object"), name],
                            });
                        }
                    }
                }
            }
            Some((idx, limit))
        }).collect();
        if limits.is_empty() {
            continue;
        }
        let mut methods = String::new();
        for (_, l) in &limits {
            methods.push_str(&method_source(l));
        }
        if !append_private_actions(controller, "<rate_limit>", &methods) {
            continue;
        }
        // Indices are still valid: append only pushed at the end.
        for (idx, l) in limits.iter().rev() {
            if let Some(item) = controller.body.get_mut(*idx) {
                install_before_filter(
                    item,
                    &l.method,
                    l.only.clone(),
                    l.except.clone(),
                    false,
                    l.if_cond.clone(),
                    l.unless_cond.clone(),
                    l.if_cond_expr.clone(),
                    l.unless_cond_expr.clone(),
                );
                if let ControllerBodyItem::Filter { filter, .. } = item {
                    filter.only_present = l.only_present;
                }
            }
            if let (Some(value), Some(name)) = (&l.store, &l.store_constant) {
                controller.body.insert(*idx, ControllerBodyItem::Unknown {
                    expr: Expr::new(value.span, ExprNode::Assign {
                        target: LValue::Const { path: vec![name.clone()] },
                        value: value.clone(),
                    }),
                    leading_comments: Vec::new(),
                    leading_blank_line: false,
                });
            }
        }
    }
}

/// A lexical NAME can be shadowed by the controller or its ancestors.
/// Only rooted ::NAME and ::Object::NAME unconditionally select the boot
/// binding. Resolve an unrooted Object receiver before classifying it.
struct StoreReference {
    name: Symbol,
    global: bool,
}

fn format_const_path(path: &[Symbol]) -> String {
    let (rooted, parts) = constant_segments(path);
    if rooted {
        format!("::{}", parts.join("::"))
    } else {
        parts.join("::")
    }
}

fn constant_segments(path: &[Symbol]) -> (bool, Vec<&str>) {
    let mut parts: Vec<_> = path.iter().map(Symbol::as_str).collect();
    let mut rooted = false;
    if parts.first().is_some_and(|head| head.is_empty()) {
        rooted = true;
        parts.remove(0);
    } else if let Some(head) = parts.first_mut() {
        if let Some(bare) = head.strip_prefix("::") { rooted = true; *head = bare; }
    }
    (rooted, parts)
}

fn store_reference(expr: &Expr) -> Option<StoreReference> {
    let ExprNode::Const { path } = &*expr.node else { return None };
    let (rooted, parts) = constant_segments(path);
    match parts.as_slice() {
        [name] => Some(StoreReference { name: Symbol::from(*name), global: rooted }),
        ["Object", name] if rooted => Some(StoreReference { name: Symbol::from(*name), global: true }),
        _ => None,
    }
}

// Resolve bare constants in their written lexical nesting, before deciding
// whether they select a boot binding. The class's qualified name alone
// cannot distinguish `module A; class B` from `class A::B`.
// Object is itself lexical too: resolve its receiver before using it as
// the global Object. An unresolved binding keeps the macro's gap.
fn resolve_store_receiver(expr: &mut Expr, resolver: &crate::analyze::ConstResolver, bindings: &StoreBindings) -> bool {
    if let ExprNode::Const { path } = &*expr.node {
        let (rooted, parts) = constant_segments(path);
        if !rooted && parts.len() == 1 {
            let Some(name) = resolver.declaration_name(expr.span, path) else { return false };
            let mut resolved = vec![Symbol::from("")];
            resolved.extend(name.trim_start_matches("::").split("::").map(Symbol::from));
            expr.node = Box::new(ExprNode::Const { path: resolved });
        } else if !rooted && parts.len() > 1 && parts[0] == "Object" {
            let receiver_span = crate::span::Span {
                end: expr.span.start + "Object".len() as u32, ..expr.span
            };
            let receiver = Expr::new(receiver_span, ExprNode::Const { path: vec![Symbol::from("Object")] });
            let Some(class) = store_namespace(&receiver, resolver, bindings, &mut std::collections::BTreeSet::new()) else {
                return false;
            };
            let mut resolved = vec![Symbol::from("")];
            resolved.extend(class.0.as_str().split("::").map(Symbol::from));
            resolved.extend(parts[1..].iter().map(|part| Symbol::from(*part)));
            expr.node = Box::new(ExprNode::Const { path: resolved });
        }
    }
    let mut resolved = true;
    expr.node.for_each_child_mut(&mut |child| resolved &= resolve_store_receiver(child, resolver, bindings));
    resolved
}

type StoreBindings = std::collections::BTreeMap<String, Vec<Expr>>;

// Namespace aliases are value declarations in the resolver. Follow only
// a unique constant-to-constant binding whose source resolves to a class
// or module; computed receivers and cycles retain the macro's gap.
fn store_namespace(
    expr: &Expr,
    resolver: &crate::analyze::ConstResolver,
    bindings: &StoreBindings,
    seen: &mut std::collections::BTreeSet<String>,
) -> Option<crate::ident::ClassId> {
    let ExprNode::Const { path } = &*expr.node else { return None };
    if let Some(class) = resolver.namespace(expr.span, path) { return Some(class.clone()); }
    let name = resolver.declaration_name(expr.span, path)?;
    if !seen.insert(name.to_string()) { return None; }
    let [value] = bindings.get(name)?.as_slice() else { return None };
    store_namespace(value, resolver, bindings, seen)
}

fn store_bindings(app: &crate::App) -> StoreBindings {
    let mut bindings = StoreBindings::new();
    for class in &app.library_classes {
        for (name, value) in class.constants_by_full_name() {
            bindings.entry(name).or_default().push(value.clone());
        }
    }
    for controller in &app.controllers {
        for item in &controller.body {
            if let ControllerBodyItem::Unknown { expr, .. } = item {
                if let ExprNode::Assign { target: LValue::Const { path }, value } = &*expr.node {
                    if let [name] = path.as_slice() {
                        bindings.entry(format!("{}::{}", controller.name.0.as_str(), name.as_str())).or_default().push(value.clone());
                    }
                }
            }
        }
    }
    bindings
}

#[derive(Default)]
struct StoreContext {
    constants: std::collections::BTreeMap<Symbol, Vec<Expr>>,
    discarded_cache_store: bool,
    overrides_controller_path: bool,
}

fn controller_defines_controller_path(
    controller: &Controller,
    library_classes: &[LibraryClass],
) -> bool {
    for item in &controller.body {
        match item {
            ControllerBodyItem::ClassMethod { method, .. }
                if method.name.as_str() == "controller_path" =>
            {
                return true;
            }
            ControllerBodyItem::Unknown { expr, .. } => {
                if let ExprNode::Send { recv, method, args, .. } = &*expr.node {
                    if recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) || prepends_singleton(expr) {
                        match method.as_str() {
                            "define_singleton_method" => {
                                if let Some(first) = args.first() {
                                    match &*first.node {
                                        ExprNode::Lit { value: Literal::Sym { value } }
                                            if value.as_str() == "controller_path" => return true,
                                        ExprNode::Lit { value: Literal::Str { value } }
                                            if value == "controller_path" => return true,
                                        ExprNode::Lit { .. } => {}
                                        // Dynamic singleton method name: conservatively treat as override.
                                        _ => return true,
                                    }
                                }
                            }
                            "prepend" => {
                                let singleton = expr.decisions & crate::expr::SINGLETON_BODY != 0 || prepends_singleton(expr);
                                for arg in args {
                                    let ExprNode::Const { path } = &*arg.node else {
                                        return true;
                                    };
                                    let joined = format_const_path(path);
                                    if joined.trim_start_matches("::") == "ActiveSupport::Concern" {
                                        continue;
                                    }
                                    let mut visited = std::collections::BTreeSet::new();
                                    let overrides = if singleton {
                                        module_defines_instance_controller_path(
                                            &joined,
                                            Some(controller.name.0.as_str()),
                                            library_classes,
                                            &mut visited,
                                        )
                                    } else {
                                        included_concern_overrides_controller_path(
                                            &joined,
                                            Some(controller.name.0.as_str()),
                                            library_classes,
                                            &mut visited,
                                        )
                                    };
                                    if overrides {
                                        return true;
                                    }
                                }
                            }
                            "extend" => {
                                for arg in args {
                                    let ExprNode::Const { path } = &*arg.node else {
                                        return true;
                                    };
                                    let joined = format_const_path(path);
                                    if joined.trim_start_matches("::") == "ActiveSupport::Concern" {
                                        continue;
                                    }
                                    let mut visited = std::collections::BTreeSet::new();
                                    if module_defines_instance_controller_path(
                                        &joined,
                                        Some(controller.name.0.as_str()),
                                        library_classes,
                                        &mut visited,
                                    ) {
                                        return true;
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }
    false
}

fn resolve_library_module_name(
    raw: &str,
    enclosing: Option<&str>,
    library_classes: &[LibraryClass],
) -> Option<String> {
    let clean = raw.trim_start_matches("::");
    if raw.starts_with("::") {
        return library_classes
            .iter()
            .any(|lc| lc.name.0.as_str() == clean)
            .then(|| clean.to_string());
    }
    if let Some(mut scope) = enclosing {
        while !scope.is_empty() {
            let candidate = format!("{scope}::{clean}");
            if library_classes.iter().any(|lc| lc.name.0.as_str() == candidate) {
                return Some(candidate);
            }
            scope = scope.rsplit_once("::").map_or("", |(outer, _)| outer);
        }
    }
    library_classes
        .iter()
        .any(|lc| lc.name.0.as_str() == clean)
        .then(|| clean.to_string())
}

/// Walk `name` and every module it transitively `include`s to check whether any
/// ancestor defines an instance-side `controller_path` method. Unknown/external
/// modules are treated conservatively as potential overrides.
fn module_defines_instance_controller_path(
    name: &str,
    enclosing: Option<&str>,
    library_classes: &[LibraryClass],
    visited: &mut std::collections::BTreeSet<String>,
) -> bool {
    let Some(resolved) = resolve_library_module_name(name, enclosing, library_classes) else {
        return true;
    };
    if !visited.insert(resolved.clone()) {
        return false;
    }
    let found: Vec<_> = library_classes
        .iter()
        .filter(|lc| lc.name.0.as_str() == resolved)
        .collect();
    for lc in &found {
        if lc.methods().any(|m| {
            m.name.as_str() == "controller_path"
                && m.receiver == crate::dialect::MethodReceiver::Instance
        }) {
            return true;
        }
        for inc in lc.includes() {
            let inc_name = inc.0.as_str();
            if inc_name.trim_start_matches("::") == "ActiveSupport::Concern" {
                continue;
            }
            if module_defines_instance_controller_path(
                inc_name,
                Some(resolved.as_str()),
                library_classes,
                visited,
            ) {
                return true;
            }
        }
        for expr in lc.calls() {
            if let ExprNode::Send { recv, method, args, .. } = &*expr.node
                && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
            {
                match method.as_str() {
                    "prepend" | "include" => {
                        for arg in args {
                            let ExprNode::Const { path } = &*arg.node else {
                                return true;
                            };
                            let joined = format_const_path(path);
                            if joined.trim_start_matches("::") == "ActiveSupport::Concern" {
                                continue;
                            }
                            if module_defines_instance_controller_path(
                                &joined,
                                Some(resolved.as_str()),
                                library_classes,
                                visited,
                            ) {
                                return true;
                            }
                        }
                    }
                    "define_method" => {
                        if let Some(first) = args.first() {
                            match &*first.node {
                                ExprNode::Lit { value: Literal::Sym { value } }
                                    if value.as_str() == "controller_path" => return true,
                                ExprNode::Lit { value: Literal::Str { value } }
                                    if value == "controller_path" => return true,
                                ExprNode::Lit { .. } => {}
                                _ => return true,
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    false
}

/// Check whether including a concern/module (or its transitive includes) can
/// supply a class-side `controller_path` override (via `def self.controller_path`
/// or `ClassMethods#controller_path`).
fn included_concern_overrides_controller_path(
    inc: &str,
    enclosing: Option<&str>,
    library_classes: &[LibraryClass],
    visited: &mut std::collections::BTreeSet<String>,
) -> bool {
    let clean = inc.trim_start_matches("::");
    if clean == "ActiveSupport::Concern" {
        return false;
    }
    let resolved = resolve_library_module_name(inc, enclosing, library_classes)
        .unwrap_or_else(|| clean.to_string());
    if !visited.insert(resolved.clone()) {
        return false;
    }
    let class_methods_name = format!("{resolved}::ClassMethods");
    if library_classes
        .iter()
        .any(|lc| lc.name.0.as_str() == class_methods_name)
    {
        let mut cm_visited = std::collections::BTreeSet::new();
        if module_defines_instance_controller_path(
            &class_methods_name,
            Some(resolved.as_str()),
            library_classes,
            &mut cm_visited,
        ) {
            return true;
        }
    }
    let found: Vec<_> = library_classes
        .iter()
        .filter(|lc| lc.name.0.as_str() == resolved)
        .collect();
    for lc in found {
        if lc.methods().any(|m| {
            m.name.as_str() == "controller_path"
                && m.receiver == crate::dialect::MethodReceiver::Class
        }) {
            return true;
        }
        for sub_inc in lc.includes() {
            if included_concern_overrides_controller_path(
                sub_inc.0.as_str(),
                Some(resolved.as_str()),
                library_classes,
                visited,
            ) {
                return true;
            }
        }
    }
    false
}

fn library_class_overrides_controller_path(
    class: &LibraryClass,
    library_classes: &[LibraryClass],
) -> bool {
    if class.methods().any(|m| {
        m.name.as_str() == "controller_path"
            && m.receiver == crate::dialect::MethodReceiver::Class
    }) {
        return true;
    }
    let mut concern_visited = std::collections::BTreeSet::new();
    for inc in class.includes() {
        if included_concern_overrides_controller_path(
            inc.0.as_str(),
            Some(class.name.0.as_str()),
            library_classes,
            &mut concern_visited,
        ) {
            return true;
        }
    }
    for expr in class.calls() {
        if let ExprNode::Send { recv, method, args, .. } = &*expr.node
            && (recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) || prepends_singleton(expr))
        {
            match method.as_str() {
                "define_singleton_method" => {
                    if let Some(first) = args.first() {
                        match &*first.node {
                            ExprNode::Lit { value: Literal::Sym { value } }
                                if value.as_str() == "controller_path" => return true,
                            ExprNode::Lit { value: Literal::Str { value } }
                                if value == "controller_path" => return true,
                            ExprNode::Lit { .. } => {}
                            _ => return true,
                        }
                    }
                }
                "prepend" => {
                    let singleton = expr.decisions & crate::expr::SINGLETON_BODY != 0 || prepends_singleton(expr);
                    for arg in args {
                        let ExprNode::Const { path } = &*arg.node else {
                            return true;
                        };
                        let joined = format_const_path(path);
                        if joined.trim_start_matches("::") == "ActiveSupport::Concern" {
                            continue;
                        }
                        let mut visited = std::collections::BTreeSet::new();
                        let overrides = if singleton {
                            module_defines_instance_controller_path(
                                &joined,
                                Some(class.name.0.as_str()),
                                library_classes,
                                &mut visited,
                            )
                        } else {
                            included_concern_overrides_controller_path(
                                &joined,
                                Some(class.name.0.as_str()),
                                library_classes,
                                &mut visited,
                            )
                        };
                        if overrides {
                            return true;
                        }
                    }
                }
                "extend" => {
                    for arg in args {
                        let ExprNode::Const { path } = &*arg.node else {
                            return true;
                        };
                        let joined = format_const_path(path);
                        if joined.trim_start_matches("::") == "ActiveSupport::Concern" {
                            continue;
                        }
                        let mut visited = std::collections::BTreeSet::new();
                        if module_defines_instance_controller_path(
                            &joined,
                            Some(class.name.0.as_str()),
                            library_classes,
                            &mut visited,
                        ) {
                            return true;
                        }
                    }
                }
                _ => {}
            }
        }
    }
    false
}

fn writes_cache_store(expr: &Expr) -> bool {
    let here = match &*expr.node {
        ExprNode::Assign { target: LValue::Attr { recv, name }, .. }
        | ExprNode::OpAssign { target: LValue::Attr { recv, name }, .. } =>
            name.as_str() == "cache_store" && matches!(&*recv.node, ExprNode::SelfRef),
        ExprNode::Send { recv: Some(recv), method, .. } =>
            method.as_str() == "cache_store=" && matches!(&*recv.node, ExprNode::SelfRef),
        _ => false,
    };
    let mut found = here;
    expr.node.for_each_child(&mut |child| found |= writes_cache_store(child));
    found
}

fn store_contexts(app: &crate::App) -> std::collections::BTreeMap<crate::ident::ClassId, StoreContext> {
    let surfaces = super::app::controller_concern_surfaces(app);
    app.controllers.iter().map(|controller| {
        let mut context = StoreContext::default();
        if let Some(surface) = surfaces.controllers.get(&controller.name) {
            let mut visited = std::collections::BTreeSet::new();
            for inc in &surface.includes {
                if included_concern_overrides_controller_path(
                    inc.0.as_str(),
                    Some(controller.name.0.as_str()),
                    &app.library_classes,
                    &mut visited,
                ) {
                    context.overrides_controller_path = true;
                }
            }
        }
        let mut seen = std::collections::BTreeSet::new();
        let mut owner = Some(controller.name.clone());
        while let Some(name) = owner.take() {
            if !seen.insert(name.clone()) { break; }
            let matching_controllers: Vec<_> =
                app.controllers.iter().filter(|class| class.name == name).collect();
            if !matching_controllers.is_empty() {
                let mut local: std::collections::BTreeMap<Symbol, Vec<Expr>> = std::collections::BTreeMap::new();
                let mut next_parent = None;
                for class in matching_controllers {
                    context.overrides_controller_path |=
                        controller_defines_controller_path(class, &app.library_classes);
                    for item in &class.body {
                        if let ControllerBodyItem::Unknown { expr, .. } = item {
                            context.discarded_cache_store |= writes_cache_store(expr);
                            if let ExprNode::Assign { target: LValue::Const { path }, value } = &*expr.node {
                                if let [name] = path.as_slice() {
                                    local.entry(name.clone()).or_default().push(value.clone());
                                }
                            }
                        }
                    }
                    if next_parent.is_none() {
                        next_parent = class.parent.clone();
                    }
                }
                for (name, values) in local { context.constants.entry(name).or_insert(values); }
                owner = next_parent;
            } else {
                let matching_libs: Vec<_> =
                    app.library_classes.iter().filter(|class| class.name == name).collect();
                if !matching_libs.is_empty() {
                    if name.0.as_str() == "Object" { break; }
                    let mut local: std::collections::BTreeMap<Symbol, Vec<Expr>> = std::collections::BTreeMap::new();
                    let mut next_parent = None;
                    for class in matching_libs {
                        context.overrides_controller_path |=
                            library_class_overrides_controller_path(class, &app.library_classes);
                        for (name, value) in class.constants() {
                            local.entry(name.clone()).or_default().push(value.clone());
                        }
                        context.discarded_cache_store |= class.calls().any(writes_cache_store);
                        if next_parent.is_none() {
                            next_parent = class.parent.clone();
                        }
                    }
                    for (name, values) in local { context.constants.entry(name).or_insert(values); }
                    owner = next_parent;
                }
            }
        }
        (controller.name.clone(), context)
    }).collect()
}

// Controller lowering does not carry self.cache_store= statements. A
// self/bare factory call (or a constant derived from it) cannot safely
// capture that configuration until those statements survive in order.
fn depends_on_discarded_configuration(
    expr: &Expr,
    owner: &crate::ident::ClassId,
    contexts: &std::collections::BTreeMap<crate::ident::ClassId, StoreContext>,
    boot: &std::collections::BTreeMap<Symbol, Expr>,
    seen: &mut std::collections::BTreeSet<String>,
    resolver: &crate::analyze::ConstResolver,
    bindings: &StoreBindings,
) -> bool {
    let mut resolved = expr.clone();
    if !resolve_store_receiver(&mut resolved, resolver, bindings) { return true; }
    let expr = &resolved;
    let context = contexts.get(owner);
    if let Some(reference) = store_reference(expr) {
        let local = (!reference.global).then(|| context.and_then(|c| c.constants.get(&reference.name).map(Vec::as_slice))).flatten();
        let (key, value) = if let Some(value) = local {
            (format!("{}::{}", owner.0.as_str(), reference.name.as_str()), Some(value))
        } else {
            (format!("Object::{}", reference.name.as_str()), boot.get(&reference.name).map(std::slice::from_ref))
        };
        if let Some(values) = value {
            if !seen.insert(key.clone()) { return true; }
            let depends = values.iter().any(|value| depends_on_discarded_configuration(value, owner, contexts, boot, seen, resolver, bindings));
            seen.remove(&key);
            return depends;
        }
    }
    let self_configured = context.is_some_and(|c| c.discarded_cache_store);
    match &*expr.node {
        ExprNode::SelfRef if self_configured => return true,
        ExprNode::Send { recv: None, .. } if self_configured => return true,
        ExprNode::Send { recv: Some(recv), .. } => {
            if let ExprNode::Const { path } = &*recv.node {
                let (_, parts) = constant_segments(path);
                let class = crate::ident::ClassId(Symbol::from(parts.join("::")));
                if contexts.get(&class).is_some_and(|c| c.discarded_cache_store) { return true; }
            }
        }
        ExprNode::Const { path } => {
            let (_, parts) = constant_segments(path);
            if let Some((name, prefix)) = parts.split_last() {
                let class = crate::ident::ClassId(Symbol::from(prefix.join("::")));
                let key = parts.join("::");
                if let Some(values) = contexts.get(&class).and_then(|c| c.constants.get(&Symbol::from(*name)))
                    .or_else(|| bindings.get(&key)) {
                    if !seen.insert(key.clone()) { return true; }
                    let depends = values.iter().any(|value| depends_on_discarded_configuration(value, &class, contexts, boot, seen, resolver, bindings));
                    seen.remove(&key);
                    return depends;
                }
            }
        }
        _ => {}
    }
    let mut depends = false;
    expr.node.for_each_child(&mut |child| {
        depends |= depends_on_discarded_configuration(child, owner, contexts, boot, seen, resolver, bindings);
    });
    depends
}

/// Ruby puts a file-level constant on Object. Carry only boot stores that
/// rate_limit actually references, keeping one object shared by controllers.
/// A conditional, duplicate or compound boot file retains the macro's gap.
pub(super) fn install_boot_stores(
    app: &mut crate::App,
    stores: Vec<InitializerStore>,
    resolver: &crate::analyze::ConstResolver,
    sources: &[crate::span::SourceFile],
) -> (std::collections::BTreeSet<Symbol>, Vec<crate::span::Span>) {
    let mut blocked = std::collections::BTreeSet::new();
    let mut constants = Vec::new();
    let contexts = store_contexts(app);
    let bindings = store_bindings(app);
    let bindings = &bindings;
    let empty_blocked = std::collections::BTreeSet::new();
    let handler_env = HandlerEnv::build(app, &empty_blocked, resolver, sources);
    let used: std::collections::BTreeSet<Symbol> = app.controllers.iter().enumerate().flat_map(|(ctrl_idx, controller)| {
        let context = &contexts[&controller.name];
        collect_limits(
            controller,
            Some(ctrl_idx),
            context.overrides_controller_path,
            Some(&handler_env),
        ).into_iter().filter_map(move |(_, limit)| {
            let mut store = limit.store?;
            if !resolve_store_receiver(&mut store, resolver, bindings) { return None; }
            store_reference(&store)
                .filter(|reference| reference.global || !context.constants.contains_key(&reference.name))
                .map(|reference| reference.name)
        })
    }).collect();
    let mut counts = std::collections::BTreeMap::new();
    for store in &stores { *counts.entry(store.name.clone()).or_insert(0) += 1; }
    for store in &stores {
        blocked.insert(store.name.clone());
        if !used.contains(&store.name) { continue; }
        if counts[&store.name] != 1 { continue; }
        if let Some(value) = &store.value {
            constants.push((store.name.clone(), value.clone()));
            blocked.remove(&store.name);
        }
    }
    let mut carried = Vec::new();
    if !constants.is_empty() {
        if let Some(object) = app.library_classes.iter_mut().find(|c| c.name.0.as_str() == "Object") {
            for (name, value) in constants {
                if object.constants().any(|(existing, _)| existing == &name) {
                    blocked.insert(name);
                } else {
                    carried.push(value.span);
                    object.ran.push_constant(name, value);
                }
            }
        } else {
            carried.extend(constants.iter().map(|(_, value)| value.span));
            app.library_classes.push(LibraryClass {
                ran: crate::class_body::ClassBody::of_constants(constants),
                ..LibraryClass::new(crate::ident::ClassId(Symbol::from("Object")))
            });
        }
    }
    (blocked, carried)
}

// The initializer's self is Ruby's main object, not the controller or
// Object's class object. Only explicit receivers survive that move.
fn boot_store_expression(value: &Expr) -> bool {
    fn literal(expr: &Expr) -> bool {
        match &*expr.node {
            ExprNode::Lit { .. } => true,
            ExprNode::Array { elements, .. } => elements.iter().all(literal),
            ExprNode::Hash { entries, .. } => entries.iter().all(|(k, v)| literal(k) && literal(v)),
            _ => false,
        }
    }
    match &*value.node {
        ExprNode::Send { recv: Some(recv), args, block: None, .. } => {
            matches!(&*recv.node, ExprNode::Const { .. }) && args.iter().all(literal)
        }
        ExprNode::Const { path } => {
            let parts: Vec<_> = path.iter().filter(|p| !p.as_str().is_empty()).collect();
            // An alias to another boot constant would need its own dependency
            // closure. A class/module's constant is carried with that owner.
            parts.len() > 1 && parts[0].as_str() != "Object"
        }
        _ => false,
    }
}

/// ```ruby
///   def rate_limit_create
///     if ActionController::RateLimiter.exceeded?(self.class.cache_store, <key>, <within>, <to>)
///       <with>
///     end
///   end
/// ```
fn method_source(l: &Limit) -> String {
    match &l.key_prelude {
        Some(prelude) => format!(
            "  def {}\n{}\n    if ActionController::RateLimiter.exceeded?({}, {}, {}, {})\n      {}\n    end\n  end\n",
            l.method, prelude, l.store_src, l.key_src, l.within_src, l.to_src, l.with_src
        ),
        None => format!(
            "  def {}\n    if ActionController::RateLimiter.exceeded?({}, {}, {}, {})\n      {}\n    end\n  end\n",
            l.method, l.store_src, l.key_src, l.within_src, l.to_src, l.with_src
        ),
    }
}

struct HandlerBinding {
    owner: crate::ident::ClassId,
    /// `(controller_index, body_index)` when declared in a controller body.
    controller_pos: Option<(usize, usize)>,
    value: Expr,
    enclosing_locals: std::collections::BTreeSet<Symbol>,
}

struct UnsafeConstTracker {
    qualified: std::collections::BTreeSet<String>,
    leaves: std::collections::BTreeSet<String>,
    owners: std::collections::BTreeSet<String>,
}

impl UnsafeConstTracker {
    fn new() -> Self {
        Self {
            qualified: std::collections::BTreeSet::new(),
            leaves: std::collections::BTreeSet::new(),
            owners: std::collections::BTreeSet::new(),
        }
    }
}

struct HandlerEnv<'a> {
    resolver: &'a crate::analyze::ConstResolver,
    bindings: std::collections::BTreeMap<String, Vec<HandlerBinding>>,
    parents: std::collections::BTreeMap<crate::ident::ClassId, crate::ident::ClassId>,
    methods: std::collections::BTreeMap<crate::ident::ClassId, Vec<String>>,
    /// The controllers that declare a `rate_limit`.
    limited: std::collections::BTreeSet<crate::ident::ClassId>,
    unsafe_qualified_consts: std::collections::BTreeSet<String>,
    unsafe_leaf_consts: std::collections::BTreeSet<String>,
    unsafe_owners: std::collections::BTreeSet<String>,
    blocked_boot: &'a std::collections::BTreeSet<Symbol>,
}

impl<'a> HandlerEnv<'a> {
    fn build(
        app: &crate::App,
        blocked_boot: &'a std::collections::BTreeSet<Symbol>,
        resolver: &'a crate::analyze::ConstResolver,
        sources: &[crate::span::SourceFile],
    ) -> Self {
        let mut bindings: std::collections::BTreeMap<String, Vec<HandlerBinding>> =
            std::collections::BTreeMap::new();
        let mut parents: std::collections::BTreeMap<crate::ident::ClassId, crate::ident::ClassId> =
            std::collections::BTreeMap::new();
        let mut tracker = UnsafeConstTracker::new();

        scan_sources_for_conditional_and_duplicate_const_writes(sources, &mut tracker);

        for class in &app.library_classes {
            if let Some(parent) = &class.parent {
                parents.entry(class.name.clone()).or_insert_with(|| parent.clone());
            }
            let mut locals = std::collections::BTreeSet::new();
            for expr in class.calls() {
                collect_scope_locals(expr, &mut locals);
            }
            for expr in class.ran.variables() {
                collect_scope_locals(expr, &mut locals);
            }
            for (_, value) in class.constants() {
                collect_scope_locals(value, &mut locals);
            }
            for (name, value) in class.constants_by_full_name() {
                bindings
                    .entry(name)
                    .or_default()
                    .push(HandlerBinding {
                        owner: class.name.clone(),
                        controller_pos: None,
                        value: value.clone(),
                        enclosing_locals: locals.clone(),
                    });
                scan_unsafe_const_writes(value, class.name.0.as_str(), Some(resolver), &mut tracker);
            }
            for method in class.methods() {
                scan_unsafe_const_writes(&method.body, class.name.0.as_str(), Some(resolver), &mut tracker);
            }
            for expr in class.calls() {
                scan_unsafe_const_writes(expr, class.name.0.as_str(), Some(resolver), &mut tracker);
            }
            for expr in class.ran.variables() {
                scan_unsafe_const_writes(expr, class.name.0.as_str(), Some(resolver), &mut tracker);
            }
            for cond in &class.conditional_definitions {
                scan_conditional_definitions(cond, class.name.0.as_str(), Some(resolver), &mut tracker);
            }
        }

        for (ctrl_idx, controller) in app.controllers.iter().enumerate() {
            if let Some(parent) = &controller.parent {
                parents.entry(controller.name.clone()).or_insert_with(|| parent.clone());
            }
            let locals = controller_body_locals(controller);
            for (body_idx, item) in controller.body.iter().enumerate() {
                match item {
                    ControllerBodyItem::Unknown { expr, .. } => {
                        if let ExprNode::Assign { target: LValue::Const { path }, value } = &*expr.node {
                            if let [name] = path.as_slice() {
                                bindings
                                    .entry(format!("{}::{}", controller.name.0.as_str(), name.as_str()))
                                    .or_default()
                                    .push(HandlerBinding {
                                        owner: controller.name.clone(),
                                        controller_pos: Some((ctrl_idx, body_idx)),
                                        value: value.clone(),
                                        enclosing_locals: locals.clone(),
                                    });
                                scan_unsafe_const_writes(
                                    value,
                                    controller.name.0.as_str(),
                                    Some(resolver),
                                    &mut tracker,
                                );
                                continue;
                            }
                        }
                        scan_unsafe_const_writes(
                            expr,
                            controller.name.0.as_str(),
                            Some(resolver),
                            &mut tracker,
                        );
                    }
                    ControllerBodyItem::Action { action, .. } => {
                        scan_unsafe_const_writes(
                            &action.body,
                            controller.name.0.as_str(),
                            Some(resolver),
                            &mut tracker,
                        );
                    }
                    ControllerBodyItem::ClassMethod { method, .. } => {
                        scan_unsafe_const_writes(
                            &method.body,
                            controller.name.0.as_str(),
                            Some(resolver),
                            &mut tracker,
                        );
                    }
                    ControllerBodyItem::ClassIvarInit { expr, .. } => {
                        scan_unsafe_const_writes(
                            expr,
                            controller.name.0.as_str(),
                            Some(resolver),
                            &mut tracker,
                        );
                    }
                    ControllerBodyItem::Filter { .. } | ControllerBodyItem::PrivateMarker { .. } => {}
                }
            }
        }

        for model in &app.models {
            for item in &model.body {
                match item {
                    crate::dialect::ModelBodyItem::Method { method, .. } => {
                        scan_unsafe_const_writes(&method.body, model.name.0.as_str(), Some(resolver), &mut tracker);
                    }
                    crate::dialect::ModelBodyItem::Unknown { expr, .. } => {
                        if let ExprNode::Assign { target: LValue::Const { path }, value } = &*expr.node {
                            if path.len() == 1 {
                                scan_unsafe_const_writes(value, model.name.0.as_str(), Some(resolver), &mut tracker);
                                continue;
                            }
                        }
                        scan_unsafe_const_writes(expr, model.name.0.as_str(), Some(resolver), &mut tracker);
                    }
                    _ => {}
                }
            }
        }

        Self {
            resolver,
            bindings,
            parents,
            methods: app.library_classes.iter()
                .map(|c| (c.name.clone(), c.methods().map(|m| m.name.as_str().to_string()).collect()))
                .chain(app.controllers.iter().map(|c| (c.name.clone(), c.actions().map(|a| a.name.as_str().to_string()).collect())))
                .collect(),
            limited: app.controllers.iter()
                .filter(|c| c.body.iter().any(|item| matches!(item, ControllerBodyItem::Unknown { expr, .. }
                    if matches!(&*expr.node, ExprNode::Send { recv: None, method, .. } if method.as_str() == "rate_limit"))))
                .map(|c| c.name.clone())
                .collect(),
            unsafe_qualified_consts: tracker.qualified,
            unsafe_leaf_consts: tracker.leaves,
            unsafe_owners: tracker.owners,
            blocked_boot,
        }
    }
}

/// Scan raw Ruby sources so conditional constant writes (e.g.
/// `H = -> { head :forbidden } if ENV["STRICT"]`) or duplicate writes that
/// `library_class` drops before `lower_rate_limit` still mark the binding unsafe.
fn scan_sources_for_conditional_and_duplicate_const_writes(
    sources: &[crate::span::SourceFile],
    tracker: &mut UnsafeConstTracker,
) {
    use super::util::{constant_id_str, constant_path_of};
    use ruby_prism::Visit;

    struct SourceConstScanner<'a> {
        nesting: Vec<String>,
        conditional_depth: usize,
        top_write_counts: std::collections::BTreeMap<String, usize>,
        tracker: &'a mut UnsafeConstTracker,
    }

    impl SourceConstScanner<'_> {
        fn current_owner(&self) -> String {
            if self.nesting.is_empty() {
                "Object".to_string()
            } else {
                self.nesting.join("::")
            }
        }

        fn mark_unqualified_write(&mut self, name: &str, unconditional_plain: bool) {
            let qualified = format!("{}::{name}", self.current_owner());
            if self.conditional_depth > 0 || !unconditional_plain {
                self.tracker.qualified.insert(qualified);
            } else {
                let count = self.top_write_counts.entry(qualified.clone()).or_insert(0);
                *count += 1;
                if *count > 1 {
                    self.tracker.qualified.insert(qualified);
                }
            }
        }

        fn mark_path_write(&mut self, target: &ruby_prism::ConstantPathNode<'_>) {
            let Some(leaf) = target.name().map(|n| constant_id_str(&n).to_string()) else {
                return;
            };
            let rooted = super::util::constant_path_is_rooted(target);
            if let Some(parts) = constant_path_of(&target.as_node()) {
                let clean: Vec<&str> = parts.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect();
                if clean.len() == 1 && rooted {
                    self.tracker.qualified.insert(format!("Object::{}", clean[0]));
                    return;
                } else if clean.len() >= 2 && (rooted || self.nesting.is_empty()) {
                    self.tracker.qualified.insert(clean.join("::"));
                    return;
                }
            }
            self.tracker.leaves.insert(leaf);
        }
    }

    impl<'pr> Visit<'pr> for SourceConstScanner<'_> {
        fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
            if let Some(superclass) = node.superclass() {
                self.visit(&superclass);
            }
            let prev = self.nesting.clone();
            if let Some(parts) = constant_path_of(&node.constant_path()) {
                let rooted = node
                    .constant_path()
                    .as_constant_path_node()
                    .is_some_and(|p| super::util::constant_path_is_rooted(&p));
                if rooted {
                    self.nesting.clear();
                }
                self.nesting.extend(parts.into_iter().filter(|s| !s.is_empty()));
            }
            if let Some(body) = node.body() {
                self.visit(&body);
            }
            self.nesting = prev;
        }
        fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
            let prev = self.nesting.clone();
            if let Some(parts) = constant_path_of(&node.constant_path()) {
                let rooted = node
                    .constant_path()
                    .as_constant_path_node()
                    .is_some_and(|p| super::util::constant_path_is_rooted(&p));
                if rooted {
                    self.nesting.clear();
                }
                self.nesting.extend(parts.into_iter().filter(|s| !s.is_empty()));
            }
            if let Some(body) = node.body() {
                self.visit(&body);
            }
            self.nesting = prev;
        }
        fn visit_singleton_class_node(&mut self, node: &ruby_prism::SingletonClassNode<'pr>) {
            self.conditional_depth += 1;
            ruby_prism::visit_singleton_class_node(self, node);
            self.conditional_depth -= 1;
        }
        fn visit_and_node(&mut self, node: &ruby_prism::AndNode<'pr>) {
            self.conditional_depth += 1;
            ruby_prism::visit_and_node(self, node);
            self.conditional_depth -= 1;
        }
        fn visit_or_node(&mut self, node: &ruby_prism::OrNode<'pr>) {
            self.conditional_depth += 1;
            ruby_prism::visit_or_node(self, node);
            self.conditional_depth -= 1;
        }
        fn visit_for_node(&mut self, node: &ruby_prism::ForNode<'pr>) {
            self.conditional_depth += 1;
            ruby_prism::visit_for_node(self, node);
            self.conditional_depth -= 1;
        }
        fn visit_if_node(&mut self, node: &ruby_prism::IfNode<'pr>) {
            self.conditional_depth += 1;
            ruby_prism::visit_if_node(self, node);
            self.conditional_depth -= 1;
        }
        fn visit_unless_node(&mut self, node: &ruby_prism::UnlessNode<'pr>) {
            self.conditional_depth += 1;
            ruby_prism::visit_unless_node(self, node);
            self.conditional_depth -= 1;
        }
        fn visit_case_node(&mut self, node: &ruby_prism::CaseNode<'pr>) {
            self.conditional_depth += 1;
            ruby_prism::visit_case_node(self, node);
            self.conditional_depth -= 1;
        }
        fn visit_case_match_node(&mut self, node: &ruby_prism::CaseMatchNode<'pr>) {
            self.conditional_depth += 1;
            ruby_prism::visit_case_match_node(self, node);
            self.conditional_depth -= 1;
        }
        fn visit_while_node(&mut self, node: &ruby_prism::WhileNode<'pr>) {
            self.conditional_depth += 1;
            ruby_prism::visit_while_node(self, node);
            self.conditional_depth -= 1;
        }
        fn visit_until_node(&mut self, node: &ruby_prism::UntilNode<'pr>) {
            self.conditional_depth += 1;
            ruby_prism::visit_until_node(self, node);
            self.conditional_depth -= 1;
        }
        fn visit_def_node(&mut self, node: &ruby_prism::DefNode<'pr>) {
            self.conditional_depth += 1;
            ruby_prism::visit_def_node(self, node);
            self.conditional_depth -= 1;
        }
        fn visit_block_node(&mut self, node: &ruby_prism::BlockNode<'pr>) {
            self.conditional_depth += 1;
            ruby_prism::visit_block_node(self, node);
            self.conditional_depth -= 1;
        }
        fn visit_lambda_node(&mut self, node: &ruby_prism::LambdaNode<'pr>) {
            self.conditional_depth += 1;
            ruby_prism::visit_lambda_node(self, node);
            self.conditional_depth -= 1;
        }
        fn visit_rescue_node(&mut self, node: &ruby_prism::RescueNode<'pr>) {
            self.conditional_depth += 1;
            ruby_prism::visit_rescue_node(self, node);
            self.conditional_depth -= 1;
        }
        fn visit_constant_write_node(&mut self, node: &ruby_prism::ConstantWriteNode<'pr>) {
            let name = constant_id_str(&node.name()).to_string();
            self.mark_unqualified_write(&name, true);
            ruby_prism::visit_constant_write_node(self, node);
        }
        fn visit_constant_or_write_node(&mut self, node: &ruby_prism::ConstantOrWriteNode<'pr>) {
            let name = constant_id_str(&node.name()).to_string();
            self.mark_unqualified_write(&name, false);
            ruby_prism::visit_constant_or_write_node(self, node);
        }
        fn visit_constant_and_write_node(&mut self, node: &ruby_prism::ConstantAndWriteNode<'pr>) {
            let name = constant_id_str(&node.name()).to_string();
            self.mark_unqualified_write(&name, false);
            ruby_prism::visit_constant_and_write_node(self, node);
        }
        fn visit_constant_operator_write_node(&mut self, node: &ruby_prism::ConstantOperatorWriteNode<'pr>) {
            let name = constant_id_str(&node.name()).to_string();
            self.mark_unqualified_write(&name, false);
            ruby_prism::visit_constant_operator_write_node(self, node);
        }
        fn visit_constant_target_node(&mut self, node: &ruby_prism::ConstantTargetNode<'pr>) {
            let name = constant_id_str(&node.name()).to_string();
            self.mark_unqualified_write(&name, false);
        }
        fn visit_constant_path_write_node(&mut self, node: &ruby_prism::ConstantPathWriteNode<'pr>) {
            self.mark_path_write(&node.target());
            ruby_prism::visit_constant_path_write_node(self, node);
        }
        fn visit_constant_path_or_write_node(&mut self, node: &ruby_prism::ConstantPathOrWriteNode<'pr>) {
            self.mark_path_write(&node.target());
            ruby_prism::visit_constant_path_or_write_node(self, node);
        }
        fn visit_constant_path_and_write_node(&mut self, node: &ruby_prism::ConstantPathAndWriteNode<'pr>) {
            self.mark_path_write(&node.target());
            ruby_prism::visit_constant_path_and_write_node(self, node);
        }
        fn visit_constant_path_operator_write_node(&mut self, node: &ruby_prism::ConstantPathOperatorWriteNode<'pr>) {
            self.mark_path_write(&node.target());
            ruby_prism::visit_constant_path_operator_write_node(self, node);
        }
        fn visit_constant_path_target_node(&mut self, node: &ruby_prism::ConstantPathTargetNode<'pr>) {
            let name = node.name().map(|n| constant_id_str(&n).to_string());
            if let Some(leaf) = name {
                self.tracker.leaves.insert(leaf);
            }
            ruby_prism::visit_constant_path_target_node(self, node);
        }
    }

    let mut scanner = SourceConstScanner {
        nesting: Vec::new(),
        conditional_depth: 0,
        top_write_counts: std::collections::BTreeMap::new(),
        tracker,
    };
    for sf in sources {
        let parsed = ruby_prism::parse(sf.text.as_bytes());
        scanner.nesting.clear();
        scanner.conditional_depth = 0;
        scanner.visit(&parsed.node());
    }
}

fn is_plain_local(name: &Symbol) -> bool {
    let s = name.as_str();
    !s.starts_with("@@") && !s.starts_with('$')
}

/// Collect local variable names declared in a scope (class/module body or
/// lambda body) without descending into nested `Lambda` bodies.
fn collect_scope_locals(expr: &Expr, locals: &mut std::collections::BTreeSet<Symbol>) {
    match &*expr.node {
        ExprNode::Lambda { .. } => return,
        ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => {
            if let LValue::Var { name, .. } = target {
                if is_plain_local(name) {
                    locals.insert(name.clone());
                }
            }
        }
        ExprNode::MultiAssign { targets, .. } => {
            for t in targets {
                if let LValue::Var { name, .. } = t {
                    if is_plain_local(name) {
                        locals.insert(name.clone());
                    }
                }
            }
        }
        ExprNode::Let { name, .. } => {
            if is_plain_local(name) {
                locals.insert(name.clone());
            }
        }
        ExprNode::BeginRescue { rescues, .. } => {
            for r in rescues {
                if let Some(binding) = &r.binding {
                    if is_plain_local(binding) {
                        locals.insert(binding.clone());
                    }
                }
            }
        }
        ExprNode::CaseMatch { arms, .. } => {
            let mut bound = Vec::new();
            for arm in arms {
                arm.pattern.bound_names(&mut bound);
            }
            locals.extend(bound.into_iter().filter(is_plain_local));
        }
        ExprNode::MatchPredicate { pattern, .. } | ExprNode::MatchRequired { pattern, .. } => {
            let mut bound = Vec::new();
            pattern.bound_names(&mut bound);
            locals.extend(bound.into_iter().filter(is_plain_local));
        }
        _ => {}
    }
    expr.node.for_each_child(&mut |child| collect_scope_locals(child, locals));
}

fn controller_body_locals(controller: &Controller) -> std::collections::BTreeSet<Symbol> {
    let mut locals = std::collections::BTreeSet::new();
    for item in &controller.body {
        match item {
            ControllerBodyItem::Unknown { expr, .. }
            | ControllerBodyItem::ClassIvarInit { expr, .. } => {
                collect_scope_locals(expr, &mut locals);
            }
            _ => {}
        }
    }
    locals
}

fn resolve_const_write_owner(
    recv: Option<&Expr>,
    current_owner: &str,
    resolver: Option<&crate::analyze::ConstResolver>,
) -> Option<String> {
    match recv {
        None => Some(current_owner.to_string()),
        Some(recv) => match &*recv.node {
            ExprNode::SelfRef => Some(current_owner.to_string()),
            ExprNode::Const { path } => {
                if let Some(resolver) = resolver {
                    resolver
                        .namespace(recv.span, path)
                        .map(|cid| cid.0.as_str().to_string())
                } else {
                    let (_, parts) = constant_segments(path);
                    let joined = parts.join("::");
                    (joined == current_owner).then_some(joined)
                }
            }
            _ => None,
        },
    }
}

fn record_const_lvalue(
    target: &LValue,
    expr_span: crate::span::Span,
    current_owner: &str,
    resolver: Option<&crate::analyze::ConstResolver>,
    tracker: &mut UnsafeConstTracker,
) {
    if let LValue::Const { path } = target {
        let (rooted, parts) = constant_segments(path);
        match parts.as_slice() {
            [leaf] if !rooted => {
                tracker.qualified.insert(format!("{current_owner}::{leaf}"));
            }
            [leaf] if rooted => {
                tracker.qualified.insert(format!("Object::{leaf}"));
            }
            [prefix @ .., leaf] if !prefix.is_empty() => {
                let mut parent_path = Vec::with_capacity(prefix.len() + usize::from(rooted));
                if rooted {
                    parent_path.push(Symbol::from(""));
                }
                parent_path.extend(prefix.iter().map(|s| Symbol::from(*s)));
                if let Some(owner) = resolver.and_then(|r| r.namespace(expr_span, &parent_path)) {
                    tracker.qualified.insert(format!("{}::{leaf}", owner.0.as_str()));
                } else {
                    tracker.leaves.insert((*leaf).to_string());
                }
            }
            _ => {}
        }
    }
}

fn scan_conditional_definitions(
    cond: &crate::dialect::ConditionalDefinitions,
    owner: &str,
    resolver: Option<&crate::analyze::ConstResolver>,
    tracker: &mut UnsafeConstTracker,
) {
    for arm in &cond.arms {
        if let Some(expr) = &arm.condition {
            scan_unsafe_const_writes(expr, owner, resolver, tracker);
        }
        for expr in &arm.statements {
            scan_unsafe_const_writes(expr, owner, resolver, tracker);
        }
        for nested in &arm.nested {
            scan_conditional_definitions(nested, owner, resolver, tracker);
        }
    }
}

fn scan_unsafe_const_writes(
    expr: &Expr,
    current_owner: &str,
    resolver: Option<&crate::analyze::ConstResolver>,
    tracker: &mut UnsafeConstTracker,
) {
    match &*expr.node {
        ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => {
            record_const_lvalue(target, expr.span, current_owner, resolver, tracker);
        }
        ExprNode::MultiAssign { targets, .. } => {
            for target in targets {
                record_const_lvalue(target, expr.span, current_owner, resolver, tracker);
            }
        }
        ExprNode::Send { recv, method, args, .. } => {
            let mut reflected_name: Option<Option<String>> = None;
            match method.as_str() {
                "const_set" | "remove_const" => {
                    let named = args.first().and_then(|arg| match &*arg.node {
                        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
                        ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
                        _ => None,
                    });
                    reflected_name = Some(named);
                }
                "send" | "__send__" | "public_send" => {
                    let dispatches_const_write = args.first().is_some_and(|arg| match &*arg.node {
                        ExprNode::Lit { value: Literal::Sym { value } } => {
                            matches!(value.as_str(), "const_set" | "remove_const")
                        }
                        ExprNode::Lit { value: Literal::Str { value } } => {
                            matches!(value.as_str(), "const_set" | "remove_const")
                        }
                        _ => false,
                    });
                    if dispatches_const_write {
                        let named = args.get(1).and_then(|arg| match &*arg.node {
                            ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
                            ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
                            _ => None,
                        });
                        reflected_name = Some(named);
                    }
                }
                _ => {}
            }
            if let Some(named) = reflected_name {
                let resolved_owner = resolve_const_write_owner(recv.as_ref(), current_owner, resolver);
                if let Some(leaf) = named {
                    if let Some(owner) = resolved_owner {
                        tracker.qualified.insert(format!("{owner}::{leaf}"));
                    } else {
                        tracker.leaves.insert(leaf);
                    }
                } else if let Some(owner) = resolved_owner {
                    tracker.owners.insert(owner);
                } else {
                    tracker.owners.insert("Object".to_string());
                }
            }
        }
        _ => {}
    }
    expr.node.for_each_child(&mut |child| {
        scan_unsafe_const_writes(child, current_owner, resolver, tracker);
    });
}

fn lambda_control_flow_is_portable(expr: &Expr, forbid_return: bool, in_inner_block_or_loop: bool) -> bool {
    match &*expr.node {
        ExprNode::Return { .. } if forbid_return => return false,
        ExprNode::Next { .. } | ExprNode::Break { .. } | ExprNode::Redo
            if !in_inner_block_or_loop =>
        {
            return false;
        }
        ExprNode::While { cond, body, .. } => {
            return lambda_control_flow_is_portable(cond, forbid_return, in_inner_block_or_loop)
                && lambda_control_flow_is_portable(body, forbid_return, true);
        }
        ExprNode::Send { recv, method, args, block, .. } => {
            if let Some(r) = recv
                && !lambda_control_flow_is_portable(r, forbid_return, in_inner_block_or_loop)
            {
                return false;
            }
            for a in args {
                if !lambda_control_flow_is_portable(a, forbid_return, in_inner_block_or_loop) {
                    return false;
                }
            }
            if let Some(b) = block {
                let preserved_lambda = matches!(b.hint(), Some(crate::expr::IrHint::StrictLambdaBlock))
                    || (method.as_str() == "lambda"
                        && args.is_empty()
                        && recv.as_ref().is_none_or(|r| {
                            matches!(&*r.node, ExprNode::Const { path } if path.last().is_some_and(|s| s.as_str() == "Kernel"))
                        }));
                if preserved_lambda {
                    return lambda_control_flow_is_portable(b, forbid_return, in_inner_block_or_loop);
                }
                if let ExprNode::Lambda { extra_params, body, .. } = &*b.node {
                    for p in extra_params {
                        if let Some(default) = &p.default
                            && !lambda_control_flow_is_portable(default, forbid_return, in_inner_block_or_loop)
                        {
                            return false;
                        }
                    }
                    return lambda_control_flow_is_portable(body, forbid_return, true);
                }
                return lambda_control_flow_is_portable(b, forbid_return, true);
            }
            return true;
        }
        ExprNode::Apply { fun, args, block } => {
            if !lambda_control_flow_is_portable(fun, forbid_return, in_inner_block_or_loop) {
                return false;
            }
            for a in args {
                if !lambda_control_flow_is_portable(a, forbid_return, in_inner_block_or_loop) {
                    return false;
                }
            }
            if let Some(b) = block {
                if matches!(b.hint(), Some(crate::expr::IrHint::StrictLambdaBlock)) {
                    return lambda_control_flow_is_portable(b, forbid_return, in_inner_block_or_loop);
                }
                if let ExprNode::Lambda { extra_params, body, .. } = &*b.node {
                    for p in extra_params {
                        if let Some(default) = &p.default
                            && !lambda_control_flow_is_portable(default, forbid_return, in_inner_block_or_loop)
                        {
                            return false;
                        }
                    }
                    return lambda_control_flow_is_portable(body, forbid_return, true);
                }
                return lambda_control_flow_is_portable(b, forbid_return, true);
            }
            return true;
        }
        ExprNode::Lambda { extra_params, body, .. } => {
            for p in extra_params {
                if let Some(default) = &p.default
                    && !lambda_control_flow_is_portable(default, forbid_return, in_inner_block_or_loop)
                {
                    return false;
                }
            }
            // A standalone stabby lambda (`-> { return ... }`) keeps its own
            // return target even after the outer handler wrapper is removed.
            return lambda_control_flow_is_portable(body, false, true);
        }
        _ => {}
    }
    let mut ok = true;
    expr.node.for_each_child(&mut |child| {
        ok &= lambda_control_flow_is_portable(child, forbid_return, in_inner_block_or_loop);
    });
    ok
}

fn lambda_is_portable(
    body: &Expr,
    enclosing_locals: &std::collections::BTreeSet<Symbol>,
    same_owner: bool,
    forbid_return: bool,
) -> bool {
    let mut own_locals = std::collections::BTreeSet::new();
    collect_scope_locals(body, &mut own_locals);

    fn check(
        expr: &Expr,
        bound: &std::collections::BTreeSet<Symbol>,
        captured_outer: &std::collections::BTreeSet<Symbol>,
        same_owner: bool,
        forbid_return: bool,
        in_inner_block_or_loop: bool,
    ) -> bool {
        match &*expr.node {
            ExprNode::Super { .. } | ExprNode::Yield { .. } => return false,
            ExprNode::Return { .. } if forbid_return => return false,
            ExprNode::Next { .. } | ExprNode::Break { .. } | ExprNode::Redo
                if !in_inner_block_or_loop =>
            {
                return false;
            }
            ExprNode::While { cond, body, .. } => {
                return check(cond, bound, captured_outer, same_owner, forbid_return, in_inner_block_or_loop)
                    && check(body, bound, captured_outer, same_owner, forbid_return, true);
            }
            ExprNode::Const { path } if !same_owner => {
                let (rooted, _) = constant_segments(path);
                if !rooted {
                    return false;
                }
            }
            ExprNode::Var { name, .. } => {
                if name.as_str().starts_with("@@") {
                    if !same_owner {
                        return false;
                    }
                } else if is_plain_local(name) {
                    if captured_outer.contains(name) || !bound.contains(name) {
                        return false;
                    }
                }
            }
            ExprNode::Assign { target, value } | ExprNode::OpAssign { target, value, .. } => {
                if let LValue::Var { name, .. } = target {
                    if name.as_str().starts_with("@@") {
                        if !same_owner {
                            return false;
                        }
                    } else if is_plain_local(name) && captured_outer.contains(name) {
                        return false;
                    }
                }
                if !check(value, bound, captured_outer, same_owner, forbid_return, in_inner_block_or_loop) {
                    return false;
                }
                match target {
                    LValue::Attr { recv, .. } => {
                        return check(recv, bound, captured_outer, same_owner, forbid_return, in_inner_block_or_loop);
                    }
                    LValue::Index { recv, index } => {
                        return check(recv, bound, captured_outer, same_owner, forbid_return, in_inner_block_or_loop)
                            && check(index, bound, captured_outer, same_owner, forbid_return, in_inner_block_or_loop);
                    }
                    _ => return true,
                }
            }
            ExprNode::MultiAssign { targets, value } => {
                for target in targets {
                    if let LValue::Var { name, .. } = target {
                        if name.as_str().starts_with("@@") {
                            if !same_owner {
                                return false;
                            }
                        } else if is_plain_local(name) && captured_outer.contains(name) {
                            return false;
                        }
                    }
                    match target {
                        LValue::Attr { recv, .. } => {
                            if !check(recv, bound, captured_outer, same_owner, forbid_return, in_inner_block_or_loop) {
                                return false;
                            }
                        }
                        LValue::Index { recv, index } => {
                            if !check(recv, bound, captured_outer, same_owner, forbid_return, in_inner_block_or_loop)
                                || !check(index, bound, captured_outer, same_owner, forbid_return, in_inner_block_or_loop)
                            {
                                return false;
                            }
                        }
                        _ => {}
                    }
                }
                return check(value, bound, captured_outer, same_owner, forbid_return, in_inner_block_or_loop);
            }
            ExprNode::Defined { operand } => {
                return check(operand, bound, captured_outer, same_owner, forbid_return, in_inner_block_or_loop);
            }
            ExprNode::Send { recv, method, args, block, .. } => {
                if let Some(r) = recv
                    && !check(r, bound, captured_outer, same_owner, forbid_return, in_inner_block_or_loop)
                {
                    return false;
                }
                for a in args {
                    if !check(a, bound, captured_outer, same_owner, forbid_return, in_inner_block_or_loop) {
                        return false;
                    }
                }
                if let Some(b) = block {
                    let preserved_lambda = matches!(b.hint(), Some(crate::expr::IrHint::StrictLambdaBlock))
                        || (method.as_str() == "lambda"
                            && args.is_empty()
                            && recv.as_ref().is_none_or(|r| {
                                matches!(&*r.node, ExprNode::Const { path } if path.last().is_some_and(|s| s.as_str() == "Kernel"))
                            }));
                    return check_lambda_or_block(
                        b,
                        bound,
                        captured_outer,
                        same_owner,
                        forbid_return,
                        in_inner_block_or_loop,
                        preserved_lambda,
                    );
                }
                return true;
            }
            ExprNode::Apply { fun, args, block } => {
                if !check(fun, bound, captured_outer, same_owner, forbid_return, in_inner_block_or_loop) {
                    return false;
                }
                for a in args {
                    if !check(a, bound, captured_outer, same_owner, forbid_return, in_inner_block_or_loop) {
                        return false;
                    }
                }
                if let Some(b) = block {
                    let preserved_lambda = matches!(b.hint(), Some(crate::expr::IrHint::StrictLambdaBlock));
                    return check_lambda_or_block(
                        b,
                        bound,
                        captured_outer,
                        same_owner,
                        forbid_return,
                        in_inner_block_or_loop,
                        preserved_lambda,
                    );
                }
                return true;
            }
            ExprNode::Lambda { .. } => {
                // A standalone stabby lambda (`-> { return ... }`) keeps its own
                // return target even after the outer handler wrapper is removed.
                return check_lambda_or_block(
                    expr,
                    bound,
                    captured_outer,
                    same_owner,
                    forbid_return,
                    in_inner_block_or_loop,
                    true,
                );
            }
            _ => {}
        }
        let mut ok = true;
        expr.node.for_each_child(&mut |child| {
            ok &= check(child, bound, captured_outer, same_owner, forbid_return, in_inner_block_or_loop);
        });
        ok
    }

    fn check_lambda_or_block(
        expr: &Expr,
        bound: &std::collections::BTreeSet<Symbol>,
        captured_outer: &std::collections::BTreeSet<Symbol>,
        same_owner: bool,
        forbid_return: bool,
        in_inner_block_or_loop: bool,
        preserved_lambda: bool,
    ) -> bool {
        let ExprNode::Lambda {
            params,
            rest_param,
            extra_params,
            block_param,
            block_locals,
            body,
            ..
        } = &*expr.node
        else {
            return check(expr, bound, captured_outer, same_owner, forbid_return, true);
        };
        for p in extra_params {
            if let Some(default) = &p.default {
                if !check(default, bound, captured_outer, same_owner, forbid_return, in_inner_block_or_loop) {
                    return false;
                }
            }
        }
        let mut inner_bound = bound.clone();
        let mut inner_captured_outer = captured_outer.clone();
        let mut shadowed = std::collections::BTreeSet::new();
        shadowed.extend(params.iter().cloned());
        shadowed.extend(rest_param.iter().cloned());
        shadowed.extend(extra_params.iter().map(|p| p.name.clone()));
        shadowed.extend(block_param.iter().cloned());
        shadowed.extend(block_locals.iter().cloned());
        for name in &shadowed {
            inner_captured_outer.remove(name);
            inner_bound.insert(name.clone());
        }
        let mut nested_locals = std::collections::BTreeSet::new();
        collect_scope_locals(body, &mut nested_locals);
        for name in nested_locals {
            if !inner_captured_outer.contains(&name) {
                inner_bound.insert(name);
            }
        }
        // A preserved lambda (`-> { ... }` / `lambda { ... }`) retains its own
        // `return` boundary, whereas an ordinary block propagates `forbid_return`.
        let body_forbid_return = if preserved_lambda { false } else { forbid_return };
        check(body, &inner_bound, &inner_captured_outer, same_owner, body_forbid_return, true)
    }

    // Any local declared in the enclosing class/module body is captured if
    // read or written inside the lambda body.
    check(body, &own_locals, enclosing_locals, same_owner, forbid_return, false)
}

/// Resolve a constant reference passed to `with:` or `by:` to its value and
/// portability metadata. Returns `None` if the constant is missing, ambiguous,
/// reassigned, defined after the macro call on the same controller, cyclic, or
/// blocked by reflection / boot-file ambiguity.
fn resolve_handler_const<'a>(
    expr: &'a Expr,
    controller: &'a Controller,
    ctrl_idx: Option<usize>,
    call_idx: usize,
    env: Option<&'a HandlerEnv<'a>>,
) -> Option<(&'a Expr, bool, std::collections::BTreeSet<Symbol>)> {
    let Some(env) = env else {
        // Standalone controller fallback (used by unit tests without an App):
        // resolve a single-segment constant declared once earlier in this body.
        let mut tracker = UnsafeConstTracker::new();
        let mut local_bindings: std::collections::BTreeMap<Symbol, Vec<(usize, &Expr)>> =
            std::collections::BTreeMap::new();
        for (idx, item) in controller.body.iter().enumerate() {
            match item {
                ControllerBodyItem::Unknown { expr, .. } => {
                    if let ExprNode::Assign { target: LValue::Const { path }, value } = &*expr.node {
                        if let [name] = path.as_slice() {
                            local_bindings.entry(name.clone()).or_default().push((idx, value));
                            scan_unsafe_const_writes(
                                value,
                                controller.name.0.as_str(),
                                None,
                                &mut tracker,
                            );
                            continue;
                        }
                    }
                    scan_unsafe_const_writes(
                        expr,
                        controller.name.0.as_str(),
                        None,
                        &mut tracker,
                    );
                }
                ControllerBodyItem::Action { action, .. } => {
                    scan_unsafe_const_writes(
                        &action.body,
                        controller.name.0.as_str(),
                        None,
                        &mut tracker,
                    );
                }
                ControllerBodyItem::ClassMethod { method, .. } => {
                    scan_unsafe_const_writes(
                        &method.body,
                        controller.name.0.as_str(),
                        None,
                        &mut tracker,
                    );
                }
                ControllerBodyItem::ClassIvarInit { expr, .. } => {
                    scan_unsafe_const_writes(
                        expr,
                        controller.name.0.as_str(),
                        None,
                        &mut tracker,
                    );
                }
                ControllerBodyItem::Filter { .. } | ControllerBodyItem::PrivateMarker { .. } => {}
            }
        }
        if tracker.owners.contains("Object") || tracker.owners.contains(controller.name.0.as_str()) {
            return None;
        }
        let enclosing_locals = controller_body_locals(controller);
        let mut current = expr;
        let mut current_idx = call_idx;
        let mut seen = std::collections::BTreeSet::new();
        while let ExprNode::Const { path } = &*current.node {
            let [name] = path.as_slice() else { return None };
            let qualified = format!("{}::{}", controller.name.0.as_str(), name.as_str());
            if !seen.insert(name.clone())
                || tracker.leaves.contains(name.as_str())
                || tracker.qualified.contains(&qualified)
            {
                return None;
            }
            let [(decl_idx, value)] = local_bindings.get(name)?.as_slice() else {
                return None;
            };
            if *decl_idx >= current_idx {
                return None;
            }
            current = value;
            current_idx = *decl_idx;
        }
        return Some((current, true, enclosing_locals));
    };

    if env.unsafe_owners.contains("Object") {
        return None;
    }
    let mut current_expr = expr;
    let mut current_owner = controller.name.clone();
    let mut current_pos = ctrl_idx.map(|ci| (ci, call_idx));
    let mut current_locals = std::collections::BTreeSet::new();
    let mut seen = std::collections::BTreeSet::new();

    while let ExprNode::Const { path } = &*current_expr.node {
        let name = env.resolver.declaration_name(current_expr.span, path)?;
        if !seen.insert(name.to_string()) {
            return None;
        }
        let (owner_str, leaf) = name.rsplit_once("::").unwrap_or(("Object", name));
        if owner_str == "Object" && env.blocked_boot.contains(&Symbol::from(leaf)) {
            return None;
        }
        if env.unsafe_qualified_consts.contains(name)
            || env.unsafe_leaf_consts.contains(leaf)
            || env.unsafe_owners.contains(owner_str)
        {
            return None;
        }
        // For an unqualified constant reference, a dynamic write on `current_owner`,
        // an enclosing lexical namespace, or an intermediate superclass could shadow
        // the resolved binding without showing up in the static ConstResolver.
        let (rooted, parts) = constant_segments(path);
        if !rooted && parts.len() == 1 {
            let mut scope = current_owner.0.as_str();
            while !scope.is_empty() {
                if env.unsafe_owners.contains(scope)
                    || env.unsafe_qualified_consts.contains(&format!("{scope}::{leaf}"))
                {
                    return None;
                }
                scope = scope.rsplit_once("::").map_or("", |(outer, _)| outer);
            }
            let mut anc = env.parents.get(&current_owner);
            let mut visited_anc = std::collections::BTreeSet::new();
            while let Some(parent_id) = anc {
                if !visited_anc.insert(parent_id.clone()) {
                    break;
                }
                let p = parent_id.0.as_str();
                if env.unsafe_owners.contains(p)
                    || env.unsafe_qualified_consts.contains(&format!("{p}::{leaf}"))
                {
                    return None;
                }
                anc = env.parents.get(parent_id);
            }
        }
        let [binding] = env.bindings.get(name)?.as_slice() else {
            return None;
        };
        if binding.owner == current_owner {
            match (binding.controller_pos, current_pos) {
                (Some((decl_ci, decl_bi)), Some((cur_ci, cur_bi)))
                    if decl_ci == cur_ci && decl_bi < cur_bi => {}
                (Some(_), Some(_)) => return None,
                _ => {}
            }
        }
        current_expr = &binding.value;
        current_owner = binding.owner.clone();
        current_pos = binding.controller_pos;
        current_locals = binding.enclosing_locals.clone();
    }

    let same_owner = current_owner == controller.name;
    Some((current_expr, same_owner, current_locals))
}

/// Parse expandable `rate_limit` calls without mutating the body.
fn collect_limits(
    controller: &Controller,
    ctrl_idx: Option<usize>,
    overrides_controller_path: bool,
    env: Option<&HandlerEnv>,
) -> Vec<(usize, Limit)> {
    let path = crate::naming::rails_underscore(
        controller.name.0.as_str().strip_suffix("Controller").unwrap_or(controller.name.0.as_str()),
    );
    let mut found: Vec<(usize, Limit)> = Vec::new();
    let mut methods: std::collections::BTreeSet<String> = controller.actions()
        .map(|a| a.name.as_str().to_string()).collect();
    // Nor an ancestor's: this class's filter would run in place of the parent's guard, or call itself as its own `with:`.
    let mut inherits_a_limit = false;
    if let Some(env) = env {
        let mut ancestor = env.parents.get(&controller.name);
        let mut seen = std::collections::BTreeSet::new();
        while let Some(id) = ancestor.filter(|id| seen.insert((*id).clone())) {
            methods.extend(env.methods.get(id).into_iter().flatten().cloned());
            inherits_a_limit |= env.limited.contains(id);
            ancestor = env.parents.get(id);
        }
    }
    // Nor one `by:` or `with:` names that no class here defines, a gem's or a concern's.
    for item in &controller.body {
        if let ControllerBodyItem::Unknown { expr, .. } = item
            && let ExprNode::Send { recv: None, method, args, .. } = &*expr.node
            && method.as_str() == "rate_limit"
            && let Some(ExprNode::Hash { entries, .. }) = args.first().map(|a| &*a.node)
        {
            methods.extend(entries.iter().filter_map(|(k, v)| match (&*k.node, &*v.node) {
                (ExprNode::Lit { value: Literal::Sym { value: key } }, ExprNode::Lit { value: Literal::Sym { value } })
                    if matches!(key.as_str(), "by" | "with") => Some(value.as_str().to_string()),
                _ => None,
            }));
        }
    }
    let mut constants: std::collections::BTreeSet<Symbol> = controller.body.iter()
        .filter_map(|item| match item {
            ControllerBodyItem::Unknown { expr, .. } => match &*expr.node {
                ExprNode::Assign { target: LValue::Const { path }, .. } => path.last().cloned(),
                _ => None,
            },
            _ => None,
        }).collect();
    let mut scope_consts = super::controller::ScopeConsts::for_controller(controller);
    for (i, item) in controller.body.iter().enumerate() {
        let ControllerBodyItem::Unknown { expr, .. } = item else {
            continue;
        };
        super::controller::record_expr_scope_const(expr, Some(&controller.name), &mut scope_consts);
        let Some(mut limit) = limit_from_call(
            expr,
            &path,
            controller,
            ctrl_idx,
            i,
            overrides_controller_path,
            env,
            &scope_consts,
        ) else {
            continue;
        };
        // Two macros on one controller (or one without a `name:`) must
        // not collide on the method name; the ordinal keeps them apart.
        // Not the ordinal alone beside other classes' methods: an ancestor's limiter or a concern's guard may be `rate_limit_2`.
        let own = limit.method.clone();
        let stem = format!("{own}_of_{}", path.replace('/', "_"));
        if inherits_a_limit {
            limit.method = stem.clone();
        }
        let twice = found.iter().any(|(_, earlier): &(usize, Limit)| earlier.method == own);
        let stem = if twice && !inherits_a_limit { own } else { stem };
        let mut ordinal = 2;
        let handlers = format!("{} {}", limit.with_src, limit.key_prelude.as_deref().unwrap_or_default());
        while handlers.contains(&format!("self.{}()", limit.method)) || !methods.insert(limit.method.clone()) {
            limit.method = format!("{stem}_{ordinal}");
            ordinal += 1;
        }
        if limit.store.is_some() {
            let mut ordinal = found.len() + 1;
            let mut constant = Symbol::from(format!("RH_RATE_LIMIT_STORE_{ordinal}"));
            while !constants.insert(constant.clone()) {
                ordinal += 1;
                constant = Symbol::from(format!("RH_RATE_LIMIT_STORE_{ordinal}"));
            }
            // Qualify the owner: self.class would select a child's own
            // capture when an inherited filter runs on that child.
            limit.store_src = format!("{}::{}", controller.name.0.as_str(), constant.as_str());
            limit.store_constant = Some(constant);
        }
        found.push((i, limit));
    }
    found
}

/// `rate_limit to: N, within: D, by: -> {…}, with: -> {…}, name: "…",
/// scope: …, only: […], except: […]` → its parts, or None for any call this is
/// not, or an option it cannot expand.
fn limit_from_call(
    call: &Expr,
    controller_path: &str,
    controller: &Controller,
    ctrl_idx: Option<usize>,
    call_idx: usize,
    overrides_controller_path: bool,
    env: Option<&HandlerEnv>,
    scope_consts: &super::controller::ScopeConsts,
) -> Option<Limit> {
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*call.node else {
        return None;
    };
    if method.as_str() != "rate_limit" {
        return None;
    }
    let [opts] = args.as_slice() else { return None };
    let ExprNode::Hash { entries, kwargs: true } = &*opts.node else { return None };
    let mut to_src: Option<String> = None;
    let mut within_src: Option<String> = None;
    let mut by_src: Option<String> = None;
    let mut with_src: Option<String> = None;
    let mut name: Option<String> = None;
    let mut scope_src: Option<String> = None;
    let mut store = None;
    let mut only: Vec<Symbol> = Vec::new();
    let mut except: Vec<Symbol> = Vec::new();
    let mut only_present = false;
    let mut if_cond = None;
    let mut unless_cond = None;
    let mut if_cond_expr = None;
    let mut unless_cond_expr = None;
    for (k, v) in entries {
        let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else { return None };
        match key.as_str() {
            "to" => to_src = Some(crate::emit::ruby::expr::emit_expr(v)),
            "within" => within_src = Some(seconds_source(v)),
            "by" => {
                by_src = Some(if matches!(&*v.node, ExprNode::Const { .. }) {
                    let (resolved, same_owner, enclosing_locals) =
                        resolve_handler_const(v, controller, ctrl_idx, call_idx, env)?;
                    lambda_body_source_checked(resolved, &enclosing_locals, same_owner, true)?
                } else if let ExprNode::Lit { value: Literal::Sym { value } } = &*v.node {
                    symbol_handler_source(value)?
                } else {
                    lambda_body_source(v, true)?
                });
            }
            "with" => {
                with_src = Some(if matches!(&*v.node, ExprNode::Const { .. }) {
                    let (resolved, same_owner, enclosing_locals) =
                        resolve_handler_const(v, controller, ctrl_idx, call_idx, env)?;
                    handler_source_checked(resolved, &enclosing_locals, same_owner)?
                } else {
                    handler_source(v)?
                });
            }
            "name" => {
                let ExprNode::Lit { value: Literal::Str { value } } = &*v.node else { return None };
                name = Some(value.clone());
            }
            // Rails defaults the cache-key scope to this controller's
            // path. `scope:` replaces that, so two controllers can share
            // one budget: a symbol, a string, or `controller_path` (which
            // is Rails' own default when unoverridden).
            "scope" => match scope_source(v, overrides_controller_path)? {
                ScopeValue::DefaultControllerPath => scope_src = None,
                ScopeValue::Literal(lit) => scope_src = Some(lit),
            },
            "only" => {
                only = super::controller::resolve_expr_symbol_list(v, Some(&controller.name), scope_consts)?;
                only_present = true;
            }
            "except" => except = super::controller::resolve_expr_symbol_list(v, Some(&controller.name), scope_consts)?,
            "if" => match &*v.node {
                ExprNode::Lit { value: Literal::Sym { value } } => if_cond = Some(value.clone()),
                // The guard evaluates the predicate. Storing the lambda
                // would test the lambda object, which is always truthy.
                // A parameter has no binding once the body is inlined.
                ExprNode::Lambda { params, rest_param, extra_params, block_param, body, .. }
                    if params.is_empty() && rest_param.is_none() && extra_params.is_empty() && block_param.is_none() =>
                {
                    if_cond_expr = Some((*body).clone())
                }
                _ => return None,
            },
            "unless" => match &*v.node {
                ExprNode::Lit { value: Literal::Sym { value } } => unless_cond = Some(value.clone()),
                ExprNode::Lambda { params, rest_param, extra_params, block_param, body, .. }
                    if params.is_empty() && rest_param.is_none() && extra_params.is_empty() && block_param.is_none() =>
                {
                    unless_cond_expr = Some((*body).clone())
                }
                _ => return None,
            },
            "store" => {
                if !store_expression(v) {
                    return None;
                }
                store = Some(v.clone());
            }
            _ => return None,
        }
    }
    let method = match (&name, only.as_slice()) {
        (Some(n), _) => format!("rate_limit_{}", method_suffix(&crate::naming::snake_case(n))),
        (None, [one]) => format!("rate_limit_{}", method_suffix(one.as_str())),
        (None, _) => "rate_limit".to_string(),
    };
    // Rails: ["rate-limit", scope || controller_path, name, by].compact.join(":")
    // When `by:` is provided, evaluate it once and omit the trailing component
    // only on `nil` so `nil` and `""` stay in distinct buckets.
    let (key_prelude, key_src) = match by_src {
        Some(by) => {
            let (prefix_no_colon, prefix_with_colon) = match scope_src {
                Some(scope) => {
                    let head = format!("{} + ({}).to_s", ruby_string_literal("rate-limit:"), scope);
                    if let Some(n) = &name {
                        (
                            format!("{head} + {}", ruby_string_literal(&format!(":{n}"))),
                            format!("{head} + {}", ruby_string_literal(&format!(":{n}:"))),
                        )
                    } else {
                        (head.clone(), format!("{head} + {}", ruby_string_literal(":")))
                    }
                }
                None => {
                    let mut base = format!("rate-limit:{controller_path}");
                    if let Some(n) = &name {
                        base.push(':');
                        base.push_str(n);
                    }
                    (
                        ruby_string_literal(&base),
                        ruby_string_literal(&format!("{base}:")),
                    )
                }
            };
            let prelude = format!(
                "    __rh_rl_by = ({by})\n    __rh_rl_key = __rh_rl_by.nil? ? {prefix_no_colon} : {prefix_with_colon} + (__rh_rl_by.is_a?(Array) ? __rh_rl_by.join(\":\") : __rh_rl_by.to_s)"
            );
            (Some(prelude), "__rh_rl_key".to_string())
        }
        None => {
            let key_src = match scope_src {
                Some(scope) => {
                    let mut parts = vec![format!(
                        "{} + ({}).to_s",
                        ruby_string_literal("rate-limit:"),
                        scope
                    )];
                    if let Some(n) = &name {
                        parts.push(ruby_string_literal(&format!(":{n}:")));
                    } else {
                        parts.push(ruby_string_literal(":"));
                    }
                    parts.push("(request.remote_ip).to_s".to_string());
                    parts.join(" + ")
                }
                None => {
                    let mut prefix = format!("rate-limit:{controller_path}");
                    if let Some(n) = &name {
                        prefix.push(':');
                        prefix.push_str(n);
                    }
                    prefix.push(':');
                    format!(
                        "{} + (request.remote_ip).to_s",
                        ruby_string_literal(&prefix),
                    )
                }
            };
            (None, key_src)
        }
    };
    Some(Limit {
        method,
        to_src: to_src?,
        within_src: within_src?,
        key_prelude,
        key_src,
        with_src: with_src.unwrap_or_else(|| "head(:too_many_requests)".to_string()),
        store,
        store_src: "self.class.cache_store".to_string(),
        store_constant: None,
        only,
        except,
        only_present,
        if_cond,
        unless_cond,
        if_cond_expr,
        unless_cond_expr,
    })
}

/// Names are cache-key data, not Ruby syntax. Keep ordinary generated
/// names stable, and allocate collisions after replacing punctuation.
fn method_suffix(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect()
}

fn handler_source_checked(
    v: &Expr,
    enclosing_locals: &std::collections::BTreeSet<Symbol>,
    same_owner: bool,
) -> Option<String> {
    if let ExprNode::Lit { value: Literal::Sym { value } } = &*v.node {
        return symbol_handler_source(value);
    }
    lambda_body_source_checked(v, enclosing_locals, same_owner, false)
}

fn handler_source(v: &Expr) -> Option<String> {
    if let ExprNode::Lit { value: Literal::Sym { value } } = &*v.node {
        return symbol_handler_source(value);
    }
    lambda_body_source(v, false)
}

fn symbol_handler_source(value: &Symbol) -> Option<String> {
    let name = value.as_str();
    let stem = name.strip_suffix(['?', '!']).unwrap_or(name);
    let mut chars = stem.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    // Explicit self also permits keyword spellings, and Ruby allows
    // private methods with the literal self receiver.
    Some(format!("self.{name}()"))
}

/// These expressions survive as class-load constant initializers. A local
/// or class-instance-variable read would depend on a class-body statement
/// that controller lowering does not carry, so retain the macro's gap.
fn store_expression(v: &Expr) -> bool {
    match &*v.node {
        ExprNode::Const { .. } | ExprNode::SelfRef | ExprNode::Lit { .. } => true,
        ExprNode::Send { recv, args, block: None, .. } => {
            recv.as_ref().is_none_or(store_expression) && args.iter().all(store_expression)
        }
        ExprNode::Array { elements, .. } => elements.iter().all(store_expression),
        ExprNode::Hash { entries, .. } => entries.iter().all(|(k, v)| store_expression(k) && store_expression(v)),
        _ => false,
    }
}

enum ScopeValue {
    DefaultControllerPath,
    Literal(String),
}

/// `scope:` as the cache-key segment Rails joins. A symbol or string is
/// that segment; bare `controller_path` / `self.controller_path` matches
/// Rails' own default when `self.controller_path` is not overridden.
/// Other calls (`SessionsController.controller_path`) stay unexpanded.
fn scope_source(v: &Expr, overrides_controller_path: bool) -> Option<ScopeValue> {
    // A symbol or string is captured when the macro expands, which is
    // when Rails evaluates `scope:`. A call is not: Rails would run it
    // once at declaration, and a nil or false result would fall back to
    // this controller's path. Emitting the call inside the request would
    // re-run it, and a nil result would collapse unrelated budgets.
    // Bare `controller_path` / `self.controller_path` is Rails' own
    // default when not overridden on this controller or its ancestors.
    match &*v.node {
        ExprNode::Lit { value: Literal::Sym { value } } => {
            Some(ScopeValue::Literal(ruby_string_literal(value.as_str())))
        }
        ExprNode::Lit { value: Literal::Str { value } } => {
            Some(ScopeValue::Literal(ruby_string_literal(value)))
        }
        ExprNode::Send { recv, method, args, block: None, .. }
            if method.as_str() == "controller_path"
                && args.is_empty()
                && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
                && !overrides_controller_path =>
        {
            Some(ScopeValue::DefaultControllerPath)
        }
        _ => None,
    }
}

/// The body of a parameterless `-> { … }` as source; None for anything
/// else. Rails calls `by:` / `with:` without arguments, so a parameter
/// (a default such as `->(key = request.remote_ip) { key }` included)
/// has nothing to bind once only the body is inlined.
fn lambda_body_source(v: &Expr, forbid_return: bool) -> Option<String> {
    let ExprNode::Lambda { params, rest_param, extra_params, block_param, body, .. } = &*v.node else {
        return None;
    };
    if !params.is_empty() || rest_param.is_some() || !extra_params.is_empty() || block_param.is_some() {
        return None;
    }
    if !lambda_control_flow_is_portable(body, forbid_return, false) {
        return None;
    }
    Some(crate::emit::ruby::expr::emit_expr(body))
}

fn lambda_body_source_checked(
    v: &Expr,
    enclosing_locals: &std::collections::BTreeSet<Symbol>,
    same_owner: bool,
    forbid_return: bool,
) -> Option<String> {
    let ExprNode::Lambda { params, rest_param, extra_params, block_param, body, .. } = &*v.node else {
        return None;
    };
    if !params.is_empty() || rest_param.is_some() || !extra_params.is_empty() || block_param.is_some() {
        return None;
    }
    if !lambda_is_portable(body, enclosing_locals, same_owner, forbid_return) {
        return None;
    }
    Some(crate::emit::ruby::expr::emit_expr(body))
}

/// `within:` as seconds: `3.minutes` folds to `180`; anything else is
/// forwarded through `.to_i`, which reads seconds off an Integer and
/// off an `ActiveSupport::Duration` alike.
fn seconds_source(v: &Expr) -> String {
    if let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*v.node {
        if args.is_empty() {
            if let ExprNode::Lit { value: Literal::Int { value: n } } = &*r.node {
                let per = match method.as_str() {
                    "second" | "seconds" => Some(1),
                    "minute" | "minutes" => Some(60),
                    "hour" | "hours" => Some(3600),
                    "day" | "days" => Some(86400),
                    "week" | "weeks" => Some(7 * 86400),
                    _ => None,
                };
                if let Some(per) = per {
                    return (n * per).to_string();
                }
            }
        }
    }
    format!("({}).to_i", crate::emit::ruby::expr::emit_expr(v))
}

pub(super) fn ruby_string_literal(s: &str) -> String {
    // A double-quoted literal interpolates `#{…}`, `#@ivar`, and
    // `#$global`. The scope was a literal, so each marker stays text.
    let escaped = s.replace('\\', "\\\\").replace('"', "\\\"");
    let mut out = String::with_capacity(escaped.len());
    let chars: Vec<char> = escaped.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '#' && matches!(chars.get(i + 1), Some('{' | '@' | '$')) {
            out.push('\\');
        }
        out.push(chars[i]);
        i += 1;
    }
    format!("\"{out}\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect_limits(c: &Controller) -> Vec<(usize, Limit)> {
        super::collect_limits(c, None, controller_defines_controller_path(c, &[]), None)
    }

    fn controller(src: &str) -> Controller {
        super::super::controller::ingest_controller(src.as_bytes(), "app/controllers/sessions_controller.rb")
            .unwrap()
            .unwrap()
    }

    /// Collect then install filters (mirrors `lower_rate_limit` after synth).
    fn collect_and_install(c: &mut Controller) -> Vec<Limit> {
        let collected = collect_limits(c);
        for (idx, l) in &collected {
            if let Some(item) = c.body.get_mut(*idx) {
                install_before_filter(
                    item,
                    &l.method,
                    l.only.clone(),
                    l.except.clone(),
                    false,
                    l.if_cond.clone(),
                    l.unless_cond.clone(),
                    l.if_cond_expr.clone(),
                    l.unless_cond_expr.clone(),
                );
                if let ControllerBodyItem::Filter { filter, .. } = item {
                    filter.only_present = l.only_present;
                }
            }
        }
        collected.into_iter().map(|(_, l)| l).collect()
    }

    #[test]
    fn the_store_form_expands_to_a_filter_and_a_method() {
        let mut c = controller(
            "class SessionsController < ApplicationController\n  \
             rate_limit to: 10, within: 3.minutes, only: :create, with: -> { redirect_to new_session_path, alert: \"Try again later.\" }\n  \
             def create\n  end\nend\n",
        );
        let limits = collect_and_install(&mut c);
        assert_eq!(limits.len(), 1);
        let l = &limits[0];
        assert_eq!(l.method, "rate_limit_create");
        assert_eq!(l.to_src, "10");
        assert_eq!(l.within_src, "180");
        assert_eq!(l.key_src, "\"rate-limit:sessions:\" + (request.remote_ip).to_s");
        assert!(l.with_src.starts_with("redirect_to"), "{}", l.with_src);
        assert_eq!(l.only, vec![Symbol::from("create")]);
        let filter = c.body.iter().find_map(|i| match i {
            ControllerBodyItem::Filter { filter, .. } => Some(filter),
            _ => None,
        });
        assert_eq!(filter.unwrap().target.as_str(), "rate_limit_create");
        let src = method_source(l);
        assert!(src.contains("ActionController::RateLimiter.exceeded?(self.class.cache_store, \"rate-limit:sessions:\" + (request.remote_ip).to_s, 180, 10)"), "{src}");
    }

    #[test]
    fn defaults_and_the_key_name_follow_rails() {
        let c = controller(
            "class Api::TokensController < ApplicationController\n  \
             rate_limit to: 5, within: 1.hour, by: -> { params[:email] }, name: \"signup\"\nend\n",
        );
        let limits = collect_limits(&c);
        let l = &limits[0].1;
        assert_eq!(l.method, "rate_limit_signup");
        assert_eq!(l.within_src, "3600");
        assert_eq!(l.key_src, "__rh_rl_key");
        let prelude = l.key_prelude.as_deref().expect("by prelude");
        assert!(prelude.contains("__rh_rl_by = (params[:email])"), "{prelude}");
        assert!(prelude.contains("\"rate-limit:api/tokens:signup\""), "{prelude}");
        assert!(prelude.contains("\"rate-limit:api/tokens:signup:\" + (__rh_rl_by.is_a?(Array) ? __rh_rl_by.join(\":\") : __rh_rl_by.to_s)"), "{prelude}");
        assert_eq!(l.with_src, "head(:too_many_requests)");
        assert!(l.only.is_empty());
    }

    #[test]
    fn a_shared_scope_replaces_the_controller_path_in_the_cache_key() {
        // Two controllers count against one budget when the second names
        // the first's path, a symbol, or a string. Rails joins
        // `scope || controller_path` between `rate-limit` and `name`.
        // A call is evaluated by Rails when the filter is declared.
        // Expanding it into the request method would re-run it, and a
        // nil result would collapse this controller's budget into
        // another. The macro stays in place.
        let shared = controller(
            "class Users::Sessions::OtpsController < ApplicationController\n  \
             rate_limit to: 10, within: 3.minutes, only: :create, scope: Users::SessionsController.controller_path\nend\n",
        );
        assert!(collect_limits(&shared).is_empty());

        let symbol = controller(
            "class Api::TokensController < ApplicationController\n  \
             rate_limit to: 100, within: 5.minutes, scope: :api_global\nend\n",
        );
        let symbol = &collect_limits(&symbol)[0].1;
        assert_eq!(
            symbol.key_src,
            "\"rate-limit:\" + (\"api_global\").to_s + \":\" + (request.remote_ip).to_s"
        );

        let named = controller(
            "class Api::TokensController < ApplicationController\n  \
             rate_limit to: 100, within: 5.minutes, name: \"burst\", scope: \"api\"\nend\n",
        );
        let named = &collect_limits(&named)[0].1;
        assert!(named.key_src.contains("\"api\""), "{}", named.key_src);
        assert!(named.key_src.contains(":burst:"), "{}", named.key_src);

        let marked = controller(
            "class Api::TokensController < ApplicationController\n  \
             rate_limit to: 100, within: 5.minutes, scope: \"budget-\\#{id}\"\nend\n",
        );
        let marked = &collect_limits(&marked)[0].1;
        assert!(
            marked.key_src.contains("\\#{"),
            "a literal interpolation marker stays literal; {}",
            marked.key_src
        );

        // Single quotes keep `#@` and `#$` as text. Emitting them inside
        // a double-quoted key would interpolate the ivar or the global.
        let shorthand = controller(
            "class Api::TokensController < ApplicationController\n  \
             rate_limit to: 100, within: 5.minutes, scope: '#@token #$budget'\nend\n",
        );
        let shorthand = &collect_limits(&shorthand)[0].1;
        assert!(
            shorthand.key_src.contains("\\#@token") && shorthand.key_src.contains("\\#$budget"),
            "shorthand interpolation markers stay literal; {}",
            shorthand.key_src
        );
    }

    #[test]
    fn an_unknown_option_leaves_the_macro_in_place() {
        let c = controller(
            "class SessionsController < ApplicationController\n  \
             rate_limit to: 10, within: 3.minutes, bogus: true\nend\n",
        );
        assert!(collect_limits(&c).is_empty());
        assert!(c.body.iter().any(|i| matches!(i, ControllerBodyItem::Unknown { .. })));
    }

    #[test]
    fn if_unless_and_by_lambda_are_kept() {
        let mut c = controller(
            "class TokensController < ApplicationController\n  \
             rate_limit to: 5, within: 1.minute, only: :create, if: -> { @credential }, unless: :quiet?, by: -> { @token }\nend\n",
        );
        let limits = collect_and_install(&mut c);
        assert_eq!(limits.len(), 1);
        let limit = &limits[0];
        assert_eq!(limit.only, vec![Symbol::from("create")]);
        assert!(limit.if_cond_expr.is_some());
        assert_eq!(limit.unless_cond.as_ref().map(|s| s.as_str()), Some("quiet?"));
        let src = method_source(limit);
        assert!(src.contains("@token"), "{src}");
        let filter = c.body.iter().find_map(|item| match item {
            ControllerBodyItem::Filter { filter, .. } => Some(filter),
            _ => None,
        }).expect("filter");
        assert!(filter.if_cond_expr.is_some());
        assert_eq!(filter.unless_cond.as_ref().map(|s| s.as_str()), Some("quiet?"));
    }

    #[test]
    fn a_custom_store_is_captured_on_its_declaring_controller() {
        let c = controller(
            "class SessionsController < ApplicationController\n  \
             rate_limit to: 10, within: 3.minutes, store: custom_store\nend\n",
        );
        let limits = collect_limits(&c);
        let l = &limits[0].1;
        assert!(l.store.is_some());
        assert_eq!(l.store_src, "SessionsController::RH_RATE_LIMIT_STORE_1");
        let src = method_source(l);
        assert!(src.contains("exceeded?(SessionsController::RH_RATE_LIMIT_STORE_1,"), "{src}");
        assert!(!src.contains("custom_store"), "the factory must not run per request: {src}");
    }

    #[test]
    fn a_symbol_handler_is_a_direct_instance_call() {
        let c = controller("class SessionsController < ApplicationController\nrate_limit to: 2, within: 60, with: :limited\nend");
        assert_eq!(collect_limits(&c)[0].1.with_src, "self.limited()");
        let c = controller("class SessionsController < ApplicationController\nrate_limit to: 2, within: 60, with: :'not-a-method'\nend");
        assert!(collect_limits(&c).is_empty());
    }

    #[test]
    fn unsupported_store_contexts_keep_the_declaration() {
        for store in ["@store", "-> { custom_store }", "stores.map { |s| s }"] {
            let c = controller(&format!("class SessionsController < ApplicationController\nrate_limit to: 2, within: 60, store: {store}\nend"));
            assert!(collect_limits(&c).is_empty(), "{store}");
            assert!(c.body.iter().any(|i| matches!(i, ControllerBodyItem::Unknown { .. })));
        }
    }

    #[test]
    fn literal_names_remain_data_and_generated_identifiers_do_not_collide() {
        let mut c = controller(r#"class SessionsController < ApplicationController
  rate_limit to: 2, within: 60, name: "short-term"
  rate_limit to: 5, within: 60, name: "short_term"
  rate_limit to: 8, within: 60, name: "short_term_2"
  rate_limit to: 10, within: 60, name: 'a / b!? 東京 #@literal'
  def rate_limit_short_term
  end
end"#);
        let limits = collect_and_install(&mut c);
        assert_eq!(limits.len(), 4);
        let mut names = std::collections::BTreeSet::new();
        for l in &limits {
            assert!(names.insert(&l.method));
            assert!(l.method.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
        }
        assert_ne!(limits[0].method, "rate_limit_short_term");
        assert!(limits[0].key_src.contains(":short-term:"));
        assert!(limits[3].key_src.contains("東京 \\#@literal"));
        let methods = limits.iter().map(method_source).collect::<String>();
        assert!(append_private_actions(&mut c, "<rate_limit>", &methods));
    }
}

fn prepends_singleton(expr: &Expr) -> bool {
    super::singleton_mixins::mixed_in(expr).is_some_and(|(prepends, _)| prepends)
}
