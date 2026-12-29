//! ActiveSupport's `delegate :a, :b, to: :target` → real methods.
//!
//! Rails defines these with `class_eval` at load time, so nothing about
//! them survives into an emitted tree: the declaration lands in
//! `LibraryClass::calls` and every call to a delegated name is a bare send no
//! class defines. The failure is SILENT wherever the caller rescues —
//! campfire's `message_presentation` wraps its whole body in `rescue
//! Exception` and returns `""`, so a missing `fragment` rendered every
//! message with an EMPTY body and no error anywhere. The search page
//! looked like it had no results; it had one, drawn blank.
//!
//! [`super::current_attributes`] already expands the declaration for
//! `ActiveSupport::CurrentAttributes` subclasses, where the target is a
//! declared attribute and the forwarder can read its ivar directly.
//! This is the general case: the target is a METHOD (campfire's
//! `attr_reader :content` beside the declaration), so the forwarder
//! CALLS it, which is also what Rails' generated body does.
//!
//! ## Where it declines
//!
//! A delegated method that takes ARGUMENTS. Rails forwards them with
//! `*args, &block`; argument forwarding is the shape the strict targets
//! do not lower ([[project_kwarg_forwarding_strict_targets_gap]]), and
//! a zero-arg forwarder for a method that takes two is an arity error
//! standing in for a NameError — a different wrong answer, not a fix.
//! The test is the declaring class's own call sites: campfire's
//! `Messages::AttachmentPresentation` delegates `:tag`, `:link_to` and
//! four more `to: :context` and calls every one of them WITH arguments
//! in the same file, so that declaration stays in `LibraryClass::calls`,
//! visible, exactly as it is today.
//!
//! The limitation that leaves: a declaration in a BASE class whose only
//! argument-passing callers are subclasses reads as zero-arg here.
//! campfire has no such case — `ActionText::Content::Filter`'s
//! `fragment` is a reader on both sides — and closing it properly means
//! the arity coming from the TARGET's own signature rather than from
//! call sites.

#[path = "delegate_declarations.rs"]
pub(crate) mod declarations;

use declarations::{
    DelegateEligibility, Delegation, names_called_with_arguments, names_called_with_arguments_for,
    take_delegate_decls_from_calls,
};

use crate::dialect::{LibraryClass, MethodDef, MethodReceiver};
use crate::expr::{Expr, ExprNode};

/// Expand every `delegate … to: …` the app's library classes declare.
///
/// Runs AFTER `lower_current_attributes`, which consumes the
/// declarations on its own classes — so what reaches here is the
/// general shape only.
pub fn lower_delegates(app: &mut crate::App, resolver: &crate::analyze::ConstResolver) {
    let mut model_concerns = crate::det::HashSet::default();
    let mut pending: Vec<_> = app
        .models
        .iter()
        .flat_map(crate::analyze::model_includes)
        .collect();
    while let Some(concern) = pending.pop() {
        if !model_concerns.insert(concern.clone()) {
            continue;
        }
        if let Some(class) = app
            .library_classes
            .iter()
            .find(|class| class.name == concern)
        {
            pending.extend(class.includes().cloned());
        }
    }

    spell_static_splats(app, resolver);
    let concern_class_shapes = super::model_delegate::concern_class_shapes(app, &model_concerns);
    lower_library_class_delegates(app, &model_concerns, &concern_class_shapes, resolver);
}

/// A `delegate(*names, to: …)` whose splat the source spells statically, written as its names: a literal Array, or the
/// `keys` of the literal Hash a library class method answers (view_component's
/// `delegate(*ViewComponent::Config.defaults.keys, to: :config)`, where `defaults` answers
/// `OrderedOptions.new.merge!({ … })`). Any other splat stays a declaration the expansion does not read.
fn spell_static_splats(app: &mut crate::App, resolver: &crate::analyze::ConstResolver) {
    use crate::expr::{ExprNode, Literal};
    // Not a value that writes as it is read (`register!`, `@x = …`): spelling the names would skip the call that runs it.
    fn writes(e: &Expr) -> bool {
        let mut found = matches!(&*e.node, ExprNode::Assign { .. } | ExprNode::OpAssign { .. })
            || matches!(&*e.node, ExprNode::Send { method, .. } if method.as_str().ends_with('!'));
        e.node.for_each_child(&mut |c| found = found || writes(c));
        found
    }
    fn resolve_const_in(
        app: &crate::App,
        resolver: &crate::analyze::ConstResolver,
        owner: &str,
        span: crate::span::Span,
        path: &[crate::ident::Symbol],
    ) -> Option<String> {
        let rooted = path.first().is_some_and(|p| p.as_str().is_empty());
        let written = path
            .iter()
            .map(|p| p.as_str())
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join("::");
        if written.is_empty() {
            return None;
        }
        if !span.is_synthetic() {
            if let Some(resolved) = resolver.namespace(span, path) {
                return Some(resolved.0.as_str().trim_start_matches("::").to_string());
            }
            // Only fall back to stdlib/unindexed top-level constants when Rubydex did not
            // resolve a source namespace (avoid mis-resolving compact `class Outer::Config`).
            return matches!(written.as_str(), "Hash" | "ActiveSupport::OrderedOptions")
                .then_some(written);
        }
        if !rooted {
            let mut scope = owner;
            loop {
                let candidate = format!("{scope}::{written}");
                if app.library_classes.iter().any(|c| c.name.0.as_str() == candidate) {
                    return Some(candidate);
                }
                match scope.rfind("::") {
                    Some(at) => scope = &scope[..at],
                    None => break,
                }
            }
        }
        Some(written)
    }
    fn empty_options_hierarchy(
        app: &crate::App,
        resolver: &crate::analyze::ConstResolver,
        owner: &str,
        class: &Expr,
        args: &[Expr],
    ) -> Option<Vec<String>> {
        let ExprNode::Const { path } = &*class.node else { return None };
        let Some(mut current) = resolve_const_in(app, resolver, owner, class.span, path) else { return None };
        if matches!(current.as_str(), "Hash" | "ActiveSupport::OrderedOptions") {
            return args.is_empty().then_some(Vec::new());
        }
        if args.iter().any(writes) {
            return None;
        }
        let mut depth = 0;
        let mut reaches_ordered_options = false;
        let mut seen = crate::det::HashSet::default();
        let mut chain: Vec<String> = Vec::new();
        while depth < 8 && seen.insert(current.clone()) {
            depth += 1;
            chain.push(current.clone());
            let parts: Vec<&LibraryClass> = app
                .library_classes
                .iter()
                .filter(|c| c.name.0.as_str() == current)
                .collect();
            let Some(parent) = parts.iter().find_map(|c| c.parent.as_ref()) else {
                break;
            };
            let parent_name = parent.0.as_str().trim_start_matches("::");
            if parent_name == "ActiveSupport::OrderedOptions" {
                reaches_ordered_options = true;
                break;
            }
            current = parent_name.to_string();
        }
        if !reaches_ordered_options {
            return None;
        }
        // Reject custom class-side `new` constructors on the accepted class chain (they could
        // populate keys or return another object before/after `super`).
        let overrides_new = chain.iter().any(|cls_name| {
            app.library_classes
                .iter()
                .filter(|c| c.name.0.as_str() == cls_name)
                .flat_map(|c| c.methods())
                .any(|m| m.receiver == MethodReceiver::Class && m.name.as_str() == "new")
        });
        if overrides_new {
            return None;
        }
        // Expand any included modules across the accepted ancestor chain; bail if any
        // included module is unknown (it could define `initialize` or override setters).
        let mut hierarchy: Vec<String> = Vec::new();
        let mut queue: std::collections::VecDeque<String> = chain.into_iter().collect();
        let mut visited = crate::det::HashSet::default();
        while let Some(name) = queue.pop_front() {
            if !visited.insert(name.clone()) {
                continue;
            }
            hierarchy.push(name.clone());
            for c in app.library_classes.iter().filter(|c| c.name.0.as_str() == name) {
                for inc in c.includes() {
                    let inc_name = inc.0.as_str().trim_start_matches("::");
                    if !app.library_classes.iter().any(|m| m.name.0.as_str() == inc_name) {
                        return None;
                    }
                    queue.push_back(inc_name.to_string());
                }
            }
        }
        // Only treat an OrderedOptions subclass as initially empty when every `initialize`
        // along its accepted ancestor chain performs no key writes (just `super(...)` and
        // `@ivar` / local assignments).
        fn init_leaves_keys_empty(e: &Expr) -> bool {
            match &*e.node {
                ExprNode::Seq { exprs } => exprs.iter().all(init_leaves_keys_empty),
                ExprNode::Super { args, block: None } => !args.as_deref().unwrap_or(&[]).iter().any(writes),
                ExprNode::Assign {
                    target: crate::expr::LValue::Ivar { .. } | crate::expr::LValue::Var { .. },
                    value,
                } => !writes(value),
                ExprNode::Lit { .. } => true,
                _ => false,
            }
        }
        let all_inits_empty = hierarchy.iter().all(|cls_name| {
            app.library_classes
                .iter()
                .filter(|c| c.name.0.as_str() == cls_name)
                .flat_map(|c| c.methods())
                .filter(|m| m.receiver == MethodReceiver::Instance && m.name.as_str() == "initialize")
                .all(|m| init_leaves_keys_empty(&m.body))
        });
        all_inits_empty.then_some(hierarchy)
    }
    fn hierarchy_defines_method(app: &crate::App, hierarchy: &[String], method_name: &str) -> bool {
        hierarchy.iter().any(|cls_name| {
            app.library_classes
                .iter()
                .filter(|c| c.name.0.as_str() == cls_name)
                .flat_map(|c| c.methods())
                .any(|m| m.receiver == MethodReceiver::Instance && m.name.as_str() == method_name)
        })
    }
    fn uses_var(e: &Expr, var: &crate::ident::Symbol) -> bool {
        let mut found = matches!(&*e.node, ExprNode::Var { name, .. } if name == var);
        e.node.for_each_child(&mut |c| found = found || uses_var(c, var));
        found
    }
    fn assigned_option_key<'a>(e: &'a Expr, var: &crate::ident::Symbol) -> Option<(crate::ident::Symbol, &'a Expr, bool)> {
        match &*e.node {
            ExprNode::Assign { target: crate::expr::LValue::Attr { recv, name }, value }
                if matches!(&*recv.node, ExprNode::Var { name: v, .. } if v == var) =>
            {
                Some((name.clone(), value, true))
            }
            ExprNode::Send { recv: Some(recv), method, args, block: None, .. }
                if matches!(&*recv.node, ExprNode::Var { name: v, .. } if v == var)
                    && args.len() == 1
                    && method.as_str().ends_with('=')
                    && !matches!(method.as_str(), "==" | "!=" | "<=" | ">=" | "===" | "[]=") =>
            {
                Some((crate::ident::Symbol::from(method.as_str().trim_end_matches('=')), &args[0], true))
            }
            ExprNode::Assign { target: crate::expr::LValue::Index { recv, index }, value }
                if matches!(&*recv.node, ExprNode::Var { name: v, .. } if v == var) =>
            {
                let ExprNode::Lit { value: Literal::Sym { value: key } } = &*index.node else {
                    return None;
                };
                Some((key.clone(), value, false))
            }
            ExprNode::Send { recv: Some(recv), method, args, block: None, .. }
                if matches!(&*recv.node, ExprNode::Var { name: v, .. } if v == var)
                    && method.as_str() == "[]="
                    && args.len() == 2 =>
            {
                let ExprNode::Lit { value: Literal::Sym { value: key } } = &*args[0].node else {
                    return None;
                };
                Some((key.clone(), &args[1], false))
            }
            _ => None,
        }
    }
    fn literal_keys(
        app: &crate::App,
        resolver: &crate::analyze::ConstResolver,
        owner: &str,
        e: &Expr,
    ) -> Option<Vec<crate::ident::Symbol>> {
        match &*e.node {
            // A body constructing an empty Hash/OrderedOptions (or OrderedOptions subclass)
            // in a local, assigning literal keys on it, and returning that local
            // (e.g. view_component 4.25's `ViewComponent::Config.defaults`).
            ExprNode::Seq { exprs } => match exprs.as_slice() {
                [only] => literal_keys(app, resolver, owner, only),
                [first, middle @ .., last] if !middle.is_empty() => {
                    let ExprNode::Assign { target: crate::expr::LValue::Var { name: var, .. }, value: init } = &*first.node else {
                        return None;
                    };
                    let ExprNode::Var { name: returned, .. } = &*last.node else {
                        return None;
                    };
                    if returned != var {
                        return None;
                    }
                    let ExprNode::Send { recv: Some(class), method, args, block: None, .. } = &*init.node else {
                        return None;
                    };
                    if method.as_str() != "new" {
                        return None;
                    }
                    let hierarchy = empty_options_hierarchy(app, resolver, owner, class, args)?;
                    if hierarchy_defines_method(app, &hierarchy, "method_missing")
                        || hierarchy_defines_method(app, &hierarchy, "[]=")
                        || hierarchy_defines_method(app, &hierarchy, "keys")
                    {
                        return None;
                    }
                    let mut keys: Vec<crate::ident::Symbol> = Vec::with_capacity(middle.len());
                    for stmt in middle {
                        let (key, val, via_setter) = assigned_option_key(stmt, var)?;
                        if via_setter && hierarchy_defines_method(app, &hierarchy, &format!("{}=", key.as_str())) {
                            return None;
                        }
                        if writes(val) || uses_var(val, var) {
                            return None;
                        }
                        if !keys.contains(&key) {
                            keys.push(key);
                        }
                    }
                    Some(keys)
                }
                _ => None,
            },
            ExprNode::Hash { entries, .. } => entries
                .iter()
                .map(|(k, v)| match &*k.node {
                    ExprNode::Lit { value: Literal::Sym { value } } if !writes(v) => Some(value.clone()),
                    _ => None,
                })
                .collect(),
            // Not any receiver's `merge!`: a new Hash or OrderedOptions, empty until the Hash it is handed (another
            // class's `new` may answer keys of its own).
            ExprNode::Send { recv: Some(recv), method, args, block: None, .. }
                if matches!(method.as_str(), "merge!" | "update")
                    && matches!(&*recv.node, ExprNode::Send { recv: Some(class), method, args, block: None, .. }
                        if method.as_str() == "new" && args.is_empty()
                            && matches!(&*class.node, ExprNode::Const { path }
                                if matches!(path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("::").as_str(),
                                    "Hash" | "ActiveSupport::OrderedOptions"))) =>
            {
                match args.as_slice() {
                    [hash] => literal_keys(app, resolver, owner, hash),
                    _ => None,
                }
            }
            _ => None,
        }
    }
    let names_of = |app: &crate::App, e: &Expr| -> Option<Vec<crate::ident::Symbol>> {
        match &*e.node {
            ExprNode::Array { elements, .. } => elements
                .iter()
                .map(|el| match &*el.node {
                    ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
                    _ => None,
                })
                .collect(),
            ExprNode::Send { recv: Some(recv), method, args, block: None, .. } if method.as_str() == "keys" && args.is_empty() => {
                let ExprNode::Send { recv: Some(owner), method: reader, args: none, block: None, .. } = &*recv.node else { return None };
                let ExprNode::Const { path } = &*owner.node else { return None };
                if !none.is_empty() {
                    return None;
                }
                let name = path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("::");
                let mut bodies = app.library_classes.iter().filter(|c| c.name.0.as_str() == name).flat_map(|c| {
                    c.methods().filter(|m| m.receiver == crate::dialect::MethodReceiver::Class && &m.name == reader)
                });
                let method = bodies.next()?;
                // Not one of several definitions: which one answers depends on load order.
                if bodies.next().is_some() {
                    return None;
                }
                literal_keys(app, resolver, &name, &method.body)
            }
            _ => None,
        }
    };
    // Not a method's values taken as inert: `{ foo: Audit.record }` runs as the declaration is read, so the call that
    // answered the names still runs there, for whatever else it does.
    fn calls_anything(e: &Expr) -> bool {
        let mut found = matches!(&*e.node, ExprNode::Send { .. } | ExprNode::Super { .. } | ExprNode::Yield { .. });
        e.node.for_each_child(&mut |c| found = found || calls_anything(c));
        found
    }
    let evaluation = |app: &crate::App, e: &Expr| -> Option<Expr> {
        let ExprNode::Send { recv: Some(recv), method, .. } = &*e.node else { return None };
        if method.as_str() != "keys" {
            return None;
        }
        let ExprNode::Send { recv: Some(owner), method: reader, .. } = &*recv.node else { return None };
        let ExprNode::Const { path } = &*owner.node else { return None };
        let name = path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("::");
        let body = app.library_classes.iter().filter(|c| c.name.0.as_str() == name).find_map(|c| {
            c.methods().find(|m| m.receiver == crate::dialect::MethodReceiver::Class && &m.name == reader)
        })?;
        let inert = match &*body.body.node {
            ExprNode::Hash { entries, .. } => entries.iter().all(|(_, v)| !calls_anything(v)),
            _ => false,
        } && body.params.iter().filter_map(|p| p.default.as_ref()).all(|d| !calls_anything(d));
        (!inert).then(|| recv.clone())
    };
    let mut evaluations: Vec<(usize, usize, Expr)> = Vec::new();
    let mut spelled: Vec<(usize, usize, usize, Vec<crate::ident::Symbol>)> = Vec::new();
    for (ci, lc) in app.library_classes.iter().enumerate() {
        for (ui, call) in lc.calls().enumerate() {
            let ExprNode::Send { recv: None, method, args, .. } = &*call.node else { continue };
            if method.as_str() != "delegate" {
                continue;
            }
            for (ai, arg) in args.iter().enumerate() {
                if let ExprNode::Splat { value } = &*arg.node
                    && let Some(names) = names_of(app, value)
                {
                    if let Some(mut run) = evaluation(app, value) {
                        run.decisions |= call.decisions & crate::expr::SINGLETON_BODY;
                        evaluations.push((ci, ui, run));
                    }
                    spelled.push((ci, ui, ai, names));
                }
            }
        }
    }
    for (ci, ui, ai, names) in spelled.into_iter().rev() {
        let Some(call) = app.library_classes[ci].calls_mut().nth(ui) else { continue };
        let ExprNode::Send { args, .. } = &mut *call.node else { continue };
        let span = args[ai].span;
        let literals: Vec<Expr> = names.into_iter().map(|value| Expr::new(span, ExprNode::Lit { value: Literal::Sym { value } })).collect();
        args.splice(ai..=ai, literals);
    }
    for (ci, ui, run) in evaluations.into_iter().rev() {
        let lc = &mut app.library_classes[ci];
        lc.insert_calls(ui, [run]);
    }
}

fn lower_library_class_delegates(
    app: &mut crate::App,
    model_concerns: &crate::det::HashSet<crate::ident::ClassId>,
    concern_class_shapes: &crate::det::HashMap<crate::ident::ClassId, crate::det::HashMap<String, Option<usize>>>,
    resolver: &crate::analyze::ConstResolver,
) {
    fn raises_no_method_error(expr: &Expr) -> bool {
        let mut found = matches!(&*expr.node, ExprNode::Send { recv: None, method, args, .. }
            if method.as_str() == "raise" && args.first().is_some_and(|arg| matches!(&*arg.node,
                ExprNode::Const { path } if path.last().is_some_and(|part| part.as_str() == "NoMethodError"))));
        expr.node.for_each_child(&mut |child| found |= raises_no_method_error(child));
        found
    }
    let methods: Vec<_> = app.library_classes.iter().flat_map(|class| class.methods().map(move |method| (&class.name, method)))
        .chain(app.models.iter().flat_map(|model| model.methods().map(move |method| (&model.name, method)))).collect();
    let query_delegates: crate::det::HashSet<_> = app.library_classes.iter().filter(|class| class.calls().any(declarations::declares_query_override)).map(|class| &class.name)
        .chain(app.models.iter().filter(|model| model.body.iter().any(|item| matches!(item, crate::dialect::ModelBodyItem::Unknown { expr, .. } if declarations::declares_query_override(expr)))).map(|model| &model.name)).collect();
    let lookup = ClassLookup::new(&app.library_classes);
    let blocked: Vec<_> = app.library_classes.iter().map(|lc| {
        if lc.data_define().is_none() && !matches!(lc.origin, Some(crate::dialect::LibraryClassOrigin::DataFactory { .. })) { return None; }
        lc.calls().filter(|call| is_delegate_declaration(call)).find_map(|call| {
            let ExprNode::Send { args, .. } = &*call.node else { return None };
            let target = args.iter().find_map(|arg| match &*arg.node { ExprNode::Hash { entries, .. } => entries.iter().find_map(|(key, value)|
                matches!(&*key.node, ExprNode::Lit { value: crate::expr::Literal::Sym { value } } if value.as_str() == "to").then_some(value)), _ => None });
            let target = target.and_then(|target| match &*target.node { ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => Some(value.as_str()), ExprNode::Lit { value: crate::expr::Literal::Str { value } } => Some(value.as_str()), _ => None });
            let known = target.and_then(|target| lc.methods().rev().find(|method| method.receiver == MethodReceiver::Instance && method.name.as_str() == target))
                .and_then(|method| delegate_target_class(&method.body, resolver));
            let owners = known.and_then(|name| {
                let mut seen = ["Object", "Kernel", "BasicObject"].into_iter().map(|name| crate::ident::ClassId(crate::ident::Symbol::from(name))).collect::<crate::det::HashSet<_>>();
                let mut pending = vec![name];
                while let Some(name) = pending.pop() { if !seen.insert(name.clone()) { continue; }
                    for class in app.library_classes.iter().filter(|class| class.name == name) {
                        if class.methods().any(|method| method.receiver == MethodReceiver::Class && method.name.as_str() == "new") { return None; }
                        for (parent, span) in class.include_entries().map(|include| (&include.module, &include.span)).chain(class.parent.iter().map(|parent| (parent, &class.parent_span))) {
                            // A pass's include has no source to resolve from; a module the app holds is followed by its name.
                            if span.is_synthetic() && app.library_classes.iter().any(|module| module.name == *parent) {
                                pending.push(parent.clone());
                                continue;
                            }
                            pending.push(resolver.namespace(*span, &parent.0.as_str().split("::").map(crate::ident::Symbol::from).collect::<Vec<_>>())?.clone());
                        }
                    }
                    for model in app.models.iter().filter(|model| model.name == name) { if model.methods().any(|method| method.receiver == MethodReceiver::Class && method.name.as_str() == "new") { return None; } pending.extend(crate::analyze::model_includes(model)); pending.extend(model.parent.iter().cloned()); }
                }
                Some(seen)
            });
            let relevant = |owner: &crate::ident::ClassId| owners.as_ref().is_none_or(|owners| owners.contains(owner));
            let reason = if query_delegates.iter().copied().any(relevant) || methods.iter().any(|(owner, method)| relevant(owner) && method.receiver == MethodReceiver::Instance && matches!(method.name.as_str(), "nil?" | "respond_to?")) { Some("Data delegation with source nil? or respond_to? overrides is not modeled") }
                else if methods.iter().any(|(owner, method)| relevant(owner) && method.receiver == MethodReceiver::Instance && raises_no_method_error(&method.body)
                    && args.iter().any(|arg| matches!(&*arg.node, ExprNode::Lit { value: crate::expr::Literal::Sym { value } } if *value == method.name))) {
                    Some("Data delegation to source methods raising NoMethodError has unverified native exception propagation")
                } else { None };
            reason.map(|reason| (call.span, reason))
        })
    }).collect();
    let enumerable: crate::det::HashSet<crate::ident::ClassId> = app
        .library_classes
        .iter()
        .filter(|lc| includes_enumerable(&lookup, &lc.name, &mut crate::det::HashSet::default()))
        .map(|lc| lc.name.clone())
        .collect();
    let mut generated: Vec<(usize, Vec<MethodDef>)> = Vec::new();
    for (i, lc) in app.library_classes.iter_mut().enumerate() {
        if let Some((span, reason)) = blocked[i] {
            super::prism::push(crate::diagnostic::Diagnostic::unsupported(span, None, "Data delegate", reason));
            continue;
        }
        // Keep module declarations deferred whenever that module contributes
        // to a model. Expanding one shared module method generically would
        // bypass association checks for the model; consumer-specific module
        // expansion is not modeled yet, so retain the declaration visibly.
        if lc.is_module && model_concerns.contains(&lc.name) {
            // Except a target no association can be: `to: "self.class"` (Devise's `Lockable`) or a constant reads the
            // same in every includer, and Rails defines the forwarder on the module itself.
            let fixed = |e: &Expr| is_delegate_declaration(e) && includer_free_target(e);
            if !lc.calls().any(fixed) {
                continue;
            }
            let methods = expand_delegates_with(lc, false, concern_class_shapes.get(&lc.name), fixed);
            if !methods.is_empty() {
                generated.push((i, methods));
            }
            continue;
        }
        let is_enumerable = enumerable.contains(&lc.name);
        let methods = expand_delegates_with(lc, is_enumerable, None, |_| true);
        if !methods.is_empty() {
            generated.push((i, methods));
        }
    }
    for (i, methods) in generated {
        app.library_classes[i].add_methods(methods);
    }
}

/// A `delegate` whose `to:` is `"self.<reads>"` or a constant: what it reads does not depend on the includer's associations.
pub(super) fn includer_free_target(expr: &Expr) -> bool {
    let ExprNode::Send { args, .. } = &*expr.node else { return false };
    args.iter().any(|arg| {
        let ExprNode::Hash { entries, .. } = &*arg.node else { return false };
        entries.iter().any(|(k, v)| {
            matches!(&*k.node, ExprNode::Lit { value: crate::expr::Literal::Sym { value } } if value.as_str() == "to")
                && match &*v.node {
                    // Not any `self.` read: `self.profile` may name the includer's association.
                    ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => value.as_str() == "class",
                    ExprNode::Lit { value: crate::expr::Literal::Str { value } } => {
                        value == "class" || value == "self.class" || value.starts_with("self.class.")
                    }
                    ExprNode::Const { .. } => true,
                    _ => false,
                }
        })
    })
}

pub(crate) fn is_delegate_declaration(expr: &Expr) -> bool {
    matches!(&*expr.node, ExprNode::Send { recv: None, method, .. } if method.as_str() == "delegate")
}

/// `synthesized_source` produced Ruby Prism couldn't parse cleanly —
/// roundhouse's gap, not the app's. Record one survey entry naming
/// every delegated name in this class's declaration, attributed to the
/// real file when a delegated call's own span still resolves one.
fn record_synthesis_failure(delegates: &[Delegation], diags: &[crate::diagnostic::Diagnostic]) {
    let names = delegates
        .iter()
        .map(|d| d.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let file = delegates
        .iter()
        .map(|d| d.file.as_str())
        .find(|f| !f.is_empty())
        .unwrap_or("<delegate>")
        .to_string();
    super::survey::record_synthesis_failure(
        file,
        &format!("delegate forwarder for `{names}`"),
        diags,
    );
}

/// The per-class body of `lower_delegates`, factored out so a caller
/// with a single `LibraryClass` in hand — rather than a whole `App` to
/// loop over — can drive the same expansion. `lower_controller_to_
/// library_class` is exactly that caller: a controller isn't a
/// `LibraryClass` at the point `lower_delegates` runs over
/// `app.library_classes` (ingest time; controllers only become one
/// per-target at emit time — see `lower::controller_to_library`), so a
/// `delegate` call in a controller body never reached this file at
/// all until the controller lowering started collecting it into its
/// own `LibraryClass::calls` and calling this directly.
///
/// Returns the synthesized forwarder methods; does NOT append them to
/// `lc.methods` itself (`lower_delegates` above batches that across the
/// whole app; a single-class caller can just extend its own `methods`
/// with the result).
pub(crate) fn expand_delegates_in_class(lc: &mut LibraryClass) -> Vec<MethodDef> {
    let enumerable = lc.includes().any(|m| m.0.as_str() == "Enumerable");
    expand_delegates_with(lc, enumerable, None, |_| true)
}

fn delegate_target_class(value: &Expr, resolver: &crate::analyze::ConstResolver) -> Option<crate::ident::ClassId> {
    if let ExprNode::Seq { exprs } = &*value.node && exprs.len() == 1 { return delegate_target_class(&exprs[0], resolver); }
    if let ExprNode::Send { recv: Some(recv), method, block: None, .. } = &*value.node
        && method.as_str() == "new" && let ExprNode::Const { path } = &*recv.node {
        return resolver.namespace(recv.span, path).cloned();
    }
    None
}

/// The first library class of each name, and every name a class could be
/// written as from inside a namespace (`A::B::C` as `B::C` and `C`).
struct ClassLookup<'a> {
    first: crate::det::HashMap<&'a str, &'a LibraryClass>,
    known: crate::det::HashSet<&'a str>,
}

impl<'a> ClassLookup<'a> {
    fn new(classes: &'a [LibraryClass]) -> Self {
        let mut first = crate::det::HashMap::default();
        let mut known = crate::det::HashSet::default();
        for c in classes {
            let name = c.name.0.as_str();
            first.entry(name).or_insert(c);
            known.insert(name);
            let mut rest = name;
            while let Some(i) = rest.find("::") {
                rest = &rest[i + 2..];
                known.insert(rest);
            }
        }
        Self { first, known }
    }
}

/// Whether `name`'s ancestry, through its includes and superclasses, may have Enumerable:
/// a module this app carries no body of (one that only includes others) counts, as Rails forwards the block anyway.
fn includes_enumerable(
    classes: &ClassLookup<'_>,
    name: &crate::ident::ClassId,
    seen: &mut crate::det::HashSet<crate::ident::ClassId>,
) -> bool {
    if !seen.insert(name.clone()) {
        return false;
    }
    let Some(lc) = classes.first.get(name.0.as_str()) else { return false };
    let unseen = |m: &crate::ident::ClassId| !classes.known.contains(m.0.as_str());
    lc.includes().any(|m| m.0.as_str() == "Enumerable" || unseen(m) || includes_enumerable(classes, m, seen))
        || lc.parent.as_ref().is_some_and(|p| includes_enumerable(classes, p, seen))
}

const ENUMERABLE_BLOCK_METHODS: &[&str] = &[
    "each", "any?", "all?", "none?", "one?", "count", "find", "detect", "select", "filter", "reject", "map", "collect",
    "flat_map", "sum", "min_by", "max_by", "sort_by", "group_by", "partition", "each_with_index", "each_with_object",
    "find_index", "inject", "reduce", "filter_map", "index_by",
];

fn expand_delegates_with(
    lc: &mut LibraryClass,
    enumerable: bool,
    class_shapes: Option<&crate::det::HashMap<String, Option<usize>>>,
    only: impl Fn(&Expr) -> bool,
) -> Vec<MethodDef> {
    // Enumerable calls `each` with a block, a call no source site of the class shows; a delegate replacing one of
    // Enumerable's own block-taking methods is called with one from outside the class (lobsters' `CommentVoteHydrator`
    // delegates `any?`, which the controller calls with a block).
    // `each` and `map` whatever the class: jbuilder, for one, maps a collection that is no Enumerable.
    let implicit_block: &[&str] = if enumerable { ENUMERABLE_BLOCK_METHODS } else { &["each", "map"] };
    let nil_errors = lc.data_define().is_some() || matches!(lc.origin, Some(crate::dialect::LibraryClassOrigin::DataFactory { .. }));
    let mut left: Vec<&Expr> = lc.calls().filter(|call| only(call)).collect();
    let methods = expand_delegates(
        &lc.name,
        lc.methods(),
        &mut left,
        &[],
        &crate::det::HashSet::default(),
        None,
        &crate::det::HashSet::default(),
        class_shapes,
        &[],
        implicit_block,
        nil_errors,
    );
    // By identity: two calls may be written at one place.
    let consumed: Vec<usize> = lc.calls().enumerate()
        .filter(|(_, call)| only(call) && !left.iter().any(|kept| std::ptr::eq(*kept, *call)))
        .map(|(index, _)| index)
        .collect();
    lc.remove_calls(&consumed);
    methods
}

pub(super) fn expand_delegates<'a, C: std::borrow::Borrow<Expr>>(
    name: &crate::ident::ClassId,
    methods: impl Iterator<Item = &'a MethodDef> + Clone,
    unknown_calls: &mut Vec<C>,
    additional_method_bodies: &[Expr],
    blocked_names: &crate::det::HashSet<String>,
    supported_target_methods: Option<&crate::det::HashSet<(String, String, usize)>>,
    method_targets: &crate::det::HashSet<String>,
    class_shapes: Option<&crate::det::HashMap<String, Option<usize>>>,
    sources: &[crate::span::SourceFile],
    implicit_block: &[&str],
    nil_errors: bool,
) -> Vec<MethodDef> {
    let own: Vec<&MethodDef> = methods.clone().collect();
    let mut called_with_args = names_called_with_arguments(methods.clone(), additional_method_bodies);
    let class_called_with_args =
        names_called_with_arguments_for(methods.clone(), MethodReceiver::Class, &[]);
    // Not over the class's own calls: one with arguments (`count(2)`) keeps the forwarder its arity gives.
    for name in implicit_block {
        if called_with_args.get(*name).is_some_and(|calls| calls.positional_arities.iter().any(|n| *n > 0)) {
            continue;
        }
        let calls = called_with_args.entry(name.to_string()).or_default();
        calls.positional_arities.insert(0);
        calls.has_block = true;
    }
    let mut eligibility = DelegateEligibility::new(
        &own,
        &called_with_args,
        blocked_names,
        supported_target_methods,
        method_targets,
        sources,
    )
    .with_class_called_with_args(&class_called_with_args)
    .with_class_shapes(class_shapes);
    let delegates = take_delegate_decls_from_calls(unknown_calls, &mut eligibility);
    if delegates.is_empty() {
        return Vec::new();
    }
    let src = synthesized_source(name, methods, &delegates, nil_errors);

    // Isolated in its OWN scope — never the outer one that spans
    // the whole app's ingest — so a bug in `synthesized_source`
    // can't render its parse errors against an unrelated real
    // file (see `ingest::sources`'s module doc for how that
    // happened before this existed).
    let (parsed, diags) = crate::ingest::prism::scope(|| {
        crate::ingest::ingest_library_classes(src.as_bytes(), "<delegate>")
    });
    match parsed {
        Ok(classes) if diags.is_empty() => classes
            .into_iter()
            .flat_map(|class| class.into_methods())
            .map(|mut method| {
                if let Some(delegate) = delegates.iter().find(|delegate| {
                    delegate.name == method.name.as_str()
                        && delegate.class_side == (method.receiver == MethodReceiver::Class)
                }) {
                    method.visibility = delegate.visibility;
                    method.name_span = crate::span::Span {
                        file: delegate.declaration_span.file,
                        start: delegate.declaration_span.start,
                        end: delegate.declaration_span.start,
                    };
                }
                // Not resolved from the source at its span: the forwarder's text is synthesized, and a `to:` constant names itself.
                fn generated_consts(e: &mut Expr) {
                    if matches!(&*e.node, ExprNode::Const { .. }) {
                        e.decisions |= crate::expr::GENERATED_CONST_REF;
                    }
                    e.node.for_each_child_mut(&mut generated_consts);
                }
                generated_consts(&mut method.body);
                method
            })
            .collect(),
        Ok(_) => {
            record_synthesis_failure(&delegates, &diags);
            Vec::new()
        }
        Err(err) => {
            super::survey::record(&err);
            Vec::new()
        }
    }
}

/// The forwarders, as Ruby source — parsed back through ingest so the
/// generated bodies are ordinary IR, indistinguishable from a method
/// the app wrote. Same construction `current_attributes` uses.
/// The receiver Rails writes for `to:`: `self.<to>` when the name is a
/// Ruby keyword (`to: :class`, a model's `return` association) or one of
/// the names its generated method uses itself, the name otherwise
/// (`DELEGATION_RESERVED_METHOD_NAMES` in active_support/delegation.rb).
fn receiver(target: &str) -> std::borrow::Cow<'_, str> {
    // What its generated method names itself: Active Support's four, then
    // the locals of the bodies built here.
    const OWN_NAMES: &[&str] = &[
        "_",
        "arg",
        "args",
        "block",
        "value",
        // The allow_nil forwarder's own local (`synthesized_source`).
        "__allow_nil_target__",
        "__delegate_error__",
        "__delegate_private__",
        "key",
        "other",
        "__delegate_target",
    ];
    if crate::ruby_core::is_keyword(target) || OWN_NAMES.contains(&target) {
        format!("self.{target}").into()
    } else {
        target.into()
    }
}

/// The forwarder for a fixed-arity operator, or `None` for an ordinary
/// name: a binary operator takes one operand, `[]` one key and `[]=` a key
/// and a value. Every call site must pass that many
/// (`delegate_declarations`), since `[]` may take other arities.
fn operator_forwarder(t: &str, m: &str) -> Option<(&'static str, String)> {
    const BINARY: &[&str] = &[
        "==", "!=", "<", ">", "<=", ">=", "<=>", "===", "=~", "!~", "+", "-", "*", "/", "%", "**",
        "<<", ">>", "&", "|", "^",
    ];
    match m {
        op if BINARY.contains(&op) => Some(("other", format!("{t} {op} other"))),
        "[]" => Some(("key", format!("{t}[key]"))),
        "[]=" => Some(("key, value", format!("{t}[key] = value"))),
        _ => None,
    }
}

fn synthesized_source<'a>(
    name: &crate::ident::ClassId,
    methods: impl Iterator<Item = &'a MethodDef> + Clone,
    delegates: &[Delegation],
    nil_errors: bool,
) -> String {
    let defined_after = |name: &str, class_side: bool, declaration: crate::span::Span| {
        let expected_receiver = if class_side {
            MethodReceiver::Class
        } else {
            MethodReceiver::Instance
        };
        methods.clone().any(|method| {
            method.receiver == expected_receiver
                && method.name.as_str() == name
                && method.name_span.file == declaration.file
                && method.name_span.start > declaration.start
        })
    };
    let mut body = String::new();
    let mut generated_names = crate::det::HashSet::default();
    for d in delegates.iter().rev() {
        // A later explicit definition wins, while a delegate declaration
        // that follows an earlier definition replaces it just as Rails does.
        if defined_after(&d.name, d.class_side, d.declaration_span) {
            continue;
        }
        if !generated_names.insert((d.class_side, d.name.as_str())) {
            continue;
        }
        let (target, m) = (receiver(d.target.as_str()), d.method.as_str());
        let t = target.as_ref();
        // A setter takes the one argument Ruby's own assignment syntax
        // supplies (with `prefix: true`, `d.name` is already
        // `<prefix>_name=`); an operator takes its fixed operands.
        // Where a Data's own block writes the target, nothing here says what
        // it answers, so the forwarder hands on all it is given, as Rails' does.
        let expected_receiver = if d.class_side {
            MethodReceiver::Class
        } else {
            MethodReceiver::Instance
        };
        let written = d.all || nil_errors
            && methods.clone().any(|method| {
                method.receiver == expected_receiver
                    && method.kind == crate::dialect::AccessorKind::Method
                    && method.name.as_str() == d.target.as_str()
            });
        const ALL: &str = "*__args, **__opts, &__blk";
        let listed: String = (0..d.arity).map(|i| format!("__delegate_arg{i}")).collect::<Vec<_>>().join(", ");
        let (params, call) = if let Some(forwarder) = operator_forwarder(t, m) {
            forwarder
        } else if let Some(attr) = m.strip_suffix('=') {
            ("value", format!("{t}.{attr} = value"))
        } else if written && d.allow_nil {
            (ALL, format!("__allow_nil_target__ = {t}\n    __allow_nil_target__.nil? ? nil : __allow_nil_target__.{m}({ALL})"))
        } else if written {
            (ALL, format!("{t}.{m}({ALL})"))
        } else if d.block && d.allow_nil {
            ("&block", format!("__allow_nil_target__ = {t}\n    __allow_nil_target__.nil? ? nil : __allow_nil_target__.{m}(&block)"))
        } else if d.arity > 0 && d.allow_nil {
            (listed.as_str(), format!("__allow_nil_target__ = {t}\n    __allow_nil_target__.nil? ? nil : __allow_nil_target__.{m}({listed})"))
        } else if d.arity > 0 {
            (listed.as_str(), format!("{t}.{m}({listed})"))
        } else if d.block {
            ("&block", format!("{t}.{m}(&block)"))
        } else if d.allow_nil {
            // Rails' `_ = target; _.m if !_.nil?`: a nil target answers nil
            // (the local is named so that no `to:` target can be shadowed by it)
            // and any other (`false` too) is called through. Not `&.`, which
            // the lowering spells as `&&` and would answer `false` for it.
            ("", format!("__allow_nil_target__ = {t}\n    __allow_nil_target__.nil? ? nil : __allow_nil_target__.{m}"))
        } else {
            ("", format!("{t}.{m}"))
        };
        let signature = if params.is_empty() {
            d.name.clone()
        } else {
            format!("{}({params})", d.name)
        };
        let call = if nil_errors && !d.allow_nil {
            let message = format!("{} delegated to {t}, but {t} is nil", d.name);
            let invoke = call.replacen(t, "__allow_nil_target__", 1);
            let missing = format!("undefined method '{m}' for nil");
            let private = format!("private method '{m}' called for nil");
            let missing_args = params.split(", ").filter(|arg| !arg.starts_with('&') && !arg.starts_with("**")).collect::<Vec<_>>().join(", ");
            // Spinel's mixed nil/object send can miss the missing-method raise.
            // Raise that exception explicitly, retaining its name, args and receiver.
            format!("__allow_nil_target__ = {t}\n    begin\n      if __allow_nil_target__.nil? && !nil.respond_to?(:{m})\n        __delegate_private__ = nil.respond_to?(:{m}, true)\n        raise ::NoMethodError.new(__delegate_private__ ? {private:?} : {missing:?}, :{m}, [{missing_args}], __delegate_private__, receiver: nil)\n      end\n      {invoke}\n    rescue ::NoMethodError => __delegate_error__\n      if __allow_nil_target__.nil? && __delegate_error__.name == :{m}\n        raise ::ActiveSupport::DelegationError, {message:?}\n      end\n      raise\n    end")
        } else { call };
        let def_prefix = if d.class_side { "def self." } else { "def " };
        body.push_str(&format!("  {def_prefix}{signature}\n    {call}\n  end\n\n"));
    }
    // The class name is irrelevant — only the METHODS are lifted out of
    // the parse — but a wrapper is needed for the bodies to be methods.
    format!("class {}\n{body}end\n", name.0.as_str().replace("::", "__"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialect::AccessorKind;
    use crate::effect::EffectSet;
    use crate::expr::{ExprNode, Literal};
    use crate::ident::Symbol;
    use crate::span::Span;

    fn library_class(src: &str) -> LibraryClass {
        crate::ingest::ingest_library_class(src.as_bytes(), "app/lib/deprecation.rb")
            .unwrap()
            .unwrap()
    }

    /// `synthesized_source`'s output, re-parsed the same way
    /// `lower_delegates` re-parses it — the same round trip that
    /// catches Bug A (a setter `def` with no parameter and a bare
    /// `x.y=` call is two syntax errors, not zero).
    fn synthesized_methods(lc: &LibraryClass, delegates: &[Delegation]) -> Vec<MethodDef> {
        let src = synthesized_source(&lc.name, lc.methods(), delegates, false);
        crate::ingest::ingest_library_classes(src.as_bytes(), "<test>")
            .unwrap_or_else(|e| panic!("synthesized source failed to parse: {e}\n{src}"))
            .into_iter()
            .flat_map(|c| c.into_methods())
            .collect()
    }

    fn take_delegate_decls(lc: &mut LibraryClass) -> Vec<Delegation> {
        let own: Vec<_> = lc.methods().collect();
        let called_with_args = names_called_with_arguments(lc.methods(), &[]);
        let blocked_names = crate::det::HashSet::default();
        let no_targets = crate::det::HashSet::default();
        let mut eligibility =
            DelegateEligibility::new(&own, &called_with_args, &blocked_names, None, &no_targets, &[]);
        let mut calls: Vec<Expr> = lc.calls().cloned().collect();
        let delegates = take_delegate_decls_from_calls(&mut calls, &mut eligibility);
        lc.retain_calls(|call| calls.contains(call));
        delegates
    }

    #[test]
    fn standalone_module_delegates_are_still_expanded() {
        let mut app = crate::App::default();
        let mut concern =
            library_class("class ProfileAccess\n  delegate :email, to: :profile\nend\n");
        concern.is_module = true;
        app.library_classes.push(concern);

        lower_delegates(&mut app, &crate::App::default().const_resolver.for_sources(&[]));

        let concern = &app.library_classes[0];
        assert!(
            concern
                .methods()
                .any(|method| method.name.as_str() == "email"),
            "a module not used as a model concern retains ordinary delegate lowering"
        );
        assert!(!concern.has_calls());
    }

    #[test]
    fn a_module_shared_with_models_stays_deferred_for_all_consumers() {
        let mut app = crate::App::default();
        let mut concern =
            library_class("class SharedProfileAccess\n  delegate :email, to: :profile\nend\n");
        concern.is_module = true;
        let service = library_class(
            "class ProfileService\n  include SharedProfileAccess\n  attr_reader :profile\nend\n",
        );
        app.library_classes.extend([concern, service]);
        let model_concerns = [crate::ident::ClassId(Symbol::from("SharedProfileAccess"))]
            .into_iter()
            .collect();

        lower_library_class_delegates(&mut app, &model_concerns, &Default::default(), &crate::App::default().const_resolver.for_sources(&[]));

        let concern = &app.library_classes[0];
        assert!(
            concern
                .methods()
                .all(|method| method.name.as_str() != "email")
        );
        assert_eq!(concern.calls().count(), 1);
        assert!(concern.calls().all(is_delegate_declaration));
    }

    #[test]
    fn a_delegated_getter_and_setter_pair_both_synthesize() {
        let mut lc = library_class(
            "class Deprecation\n  attr_accessor :deprecator\n\n  delegate :behavior, :behavior=, to: :deprecator\nend\n",
        );
        let delegates = take_delegate_decls(&mut lc);
        assert_eq!(delegates.len(), 2);
        assert!(
            !lc.has_calls(),
            "the declaration should be consumed"
        );

        let methods = synthesized_methods(&lc, &delegates);
        let getter = methods
            .iter()
            .find(|m| m.name.as_str() == "behavior")
            .expect("getter should be synthesized");
        assert!(
            getter.params.is_empty(),
            "a getter forwarder takes no arguments"
        );

        let setter = methods
            .iter()
            .find(|m| m.name.as_str() == "behavior=")
            .expect("setter should be synthesized");
        assert_eq!(
            setter.params.len(),
            1,
            "a setter forwarder takes exactly the one argument Ruby's own assignment syntax supplies"
        );
    }

    #[test]
    fn prefix_true_composes_with_the_setter_name_too() {
        let mut lc = library_class(
            "class Deprecation\n  attr_accessor :deprecator\n\n  delegate :behavior=, to: :deprecator, prefix: true\nend\n",
        );
        let delegates = take_delegate_decls(&mut lc);
        assert_eq!(delegates.len(), 1);
        assert_eq!(
            delegates[0].name, "deprecator_behavior=",
            "prefix composes ahead of the delegated name, trailing `=` intact"
        );

        let methods = synthesized_methods(&lc, &delegates);
        let setter = methods
            .iter()
            .find(|m| m.name.as_str() == "deprecator_behavior=")
            .expect("prefixed setter should be synthesized under its prefixed name");
        assert_eq!(setter.params.len(), 1);
    }

    #[test]
    fn the_last_delegate_for_a_name_wins() {
        let mut lc = library_class(
            "class Deprecation\n  delegate :title, to: :first\n  delegate :title, to: :second\nend\n",
        );
        let delegates = take_delegate_decls(&mut lc);
        assert_eq!(delegates.len(), 1);
        let source = synthesized_source(&lc.name, lc.methods(), &delegates, false);
        assert!(
            source.contains("second.title"),
            "later declaration should win:\n{source}"
        );
        assert!(
            !source.contains("first.title"),
            "earlier duplicate should be discarded:\n{source}"
        );
    }

    #[test]
    fn an_invalid_explicit_prefix_is_left_unexpanded() {
        let mut lc = library_class(
            "class Deprecation\n  delegate :title, to: :article, prefix: \"bad;raise\"\nend\n",
        );
        assert!(take_delegate_decls(&mut lc).is_empty());
        assert_eq!(
            lc.calls().count(),
            1,
            "the declaration must remain visible to later diagnostics"
        );
    }

    #[test]
    fn a_prefixed_delegate_is_checked_against_its_generated_name() {
        let mut lc = library_class(
            "class Filter\n  delegate :title, to: :article, prefix: :parent\n  def render\n    title(\"caption\")\n  end\nend\n",
        );
        let delegates = take_delegate_decls(&mut lc);
        assert_eq!(
            delegates.len(),
            1,
            "the unrelated unprefixed call must not suppress `parent_title`"
        );
        assert_eq!(delegates[0].name, "parent_title");
    }

    #[test]
    fn a_self_call_with_arguments_takes_a_forwarder_of_that_arity() {
        let mut lc = library_class(
            "class Filter\n  delegate :title, to: :article\n  def render\n    self.title(\"caption\")\n  end\nend\n",
        );
        let delegates = take_delegate_decls(&mut lc);
        assert_eq!(delegates.len(), 1, "Rails forwards the argument");
        assert_eq!(delegates[0].arity, 1);
    }

    #[test]
    fn a_concern_method_call_with_arguments_takes_a_forwarder_of_that_arity() {
        let mut model = library_class("class Post\n  delegate :title, to: :leaf\nend\n");
        let concern = library_class(
            "class Rendering\n  def render_title\n    title(\"caption\")\n  end\nend\n",
        );
        let concern_bodies: Vec<_> = concern
            .methods()
            .map(|method| method.body.clone())
            .collect();
        let own: Vec<_> = model.methods().collect();
        let called_with_args = names_called_with_arguments(model.methods(), &concern_bodies);
        let blocked_names = crate::det::HashSet::default();
        let no_targets = crate::det::HashSet::default();
        let mut eligibility =
            DelegateEligibility::new(&own, &called_with_args, &blocked_names, None, &no_targets, &[]);
        let mut calls: Vec<Expr> = model.calls().cloned().collect();
        let delegates = take_delegate_decls_from_calls(&mut calls, &mut eligibility);
        assert_eq!(delegates.len(), 1, "the concern's call forwards its argument");
        assert_eq!(delegates[0].arity, 1);
    }

    #[test]
    fn a_model_accessor_collision_is_left_unexpanded() {
        let mut model = library_class("class Post\n  delegate :title, to: :leaf\nend\n");
        let own: Vec<_> = model.methods().collect();
        let called_with_args = names_called_with_arguments(model.methods(), &[]);
        let blocked_names = ["title".to_string()].into_iter().collect();
        let no_targets = crate::det::HashSet::default();
        let mut eligibility =
            DelegateEligibility::new(&own, &called_with_args, &blocked_names, None, &no_targets, &[]);
        let mut calls: Vec<Expr> = model.calls().cloned().collect();
        let delegates = take_delegate_decls_from_calls(&mut calls, &mut eligibility);
        assert!(
            delegates.is_empty(),
            "a conflicting generated accessor must not be silently replaced"
        );
        assert_eq!(
            calls.len(),
            1,
            "the declaration remains unexpanded"
        );
    }

    #[test]
    fn allow_nil_true_is_left_unexpanded() {
        let mut lc = library_class(
            "class Deprecation\n  attr_accessor :deprecator\n\n  delegate :behavior=, to: :deprecator, allow_nil: true\nend\n",
        );
        let delegates = take_delegate_decls(&mut lc);
        assert!(delegates.is_empty());
        assert_eq!(
            lc.calls().count(),
            1,
            "the declaration must remain visible"
        );
    }

    #[test]
    fn ruby_source_fragments_in_delegate_symbols_are_left_unexpanded() {
        for source in [
            "class Probe\n  delegate :\"bad; end; def injected\", to: :target\nend\n",
            "class Probe\n  delegate :title, to: :\"target; raise\"\nend\n",
        ] {
            let mut lc = library_class(source);
            assert!(take_delegate_decls(&mut lc).is_empty(), "{source}");
            assert_eq!(
                lc.calls().count(),
                1,
                "unsafe declaration was consumed: {source}"
            );
        }
    }

    #[test]
    fn variable_arity_bracket_assign_is_left_unexpanded() {
        // `[]=` takes a key and value, but Ruby also allows multiple keys;
        // this pass cannot reproduce its variadic forwarding semantics.
        let mut lc = library_class(
            "class Store\n  attr_accessor :backing\n\n  delegate :[]=, to: :backing\nend\n",
        );
        let delegates = take_delegate_decls(&mut lc);
        assert!(delegates.is_empty());
        assert_eq!(lc.calls().count(), 1);
    }

    /// Ordinary Ruby can't actually produce a `Send { recv: None,
    /// method: "behavior=", .. }` node — `self.behavior = v` always
    /// carries an explicit receiver; a bare `behavior = v` is *always*
    /// local-variable assignment in Ruby, never a method send,
    /// delegated or not. So `names_called_with_arguments` (which only
    /// collects receiverless sends) can never actually hold a
    /// `"name="` key from real source today, and this guard's setter
    /// exemption is not reachable through the parser as things stand.
    /// It is still the right rule to state — the arity a `def name=`
    /// forwarder needs is fixed by Ruby's own assignment grammar, not
    /// by anything a call site can be observed doing — and cheap
    /// insurance against a future IR change (or a metaprogrammed call
    /// site this ingest doesn't model yet) making such a node
    /// possible. Pinned directly against hand-built IR since the
    /// parser has no way to hand us this shape.
    #[test]
    fn a_setter_name_is_exempt_from_the_called_with_arguments_guard() {
        let mut lc = library_class(
            "class Deprecation\n  attr_accessor :deprecator\n\n  delegate :behavior=, to: :deprecator\nend\n",
        );
        lc.add_method(MethodDef {
            visibility: crate::dialect::MethodVisibility::Public,
            unsupported_formals: None,
            has_anonymous_block: false,
            name: Symbol::from("reset!"),
            receiver: MethodReceiver::Instance,
            params: Vec::new(),
            block_param: None,
            name_span: Span::synthetic(),
            body: Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: None,
                    method: Symbol::from("behavior="),
                    args: vec![Expr::new(
                        Span::synthetic(),
                        ExprNode::Lit {
                            value: Literal::Sym {
                                value: Symbol::from("warn"),
                            },
                        },
                    )],
                    block: None,
                    parenthesized: false,
                },
            ),
            signature: None,
            effects: EffectSet::default(),
            enclosing_class: None,
            kind: AccessorKind::Method,
            is_async: false,
            mutates_self: false,
        });

        let delegates = take_delegate_decls(&mut lc);
        assert_eq!(
            delegates.len(),
            1,
            "a setter's fixed arity exempts it from the call-site-arguments heuristic"
        );
    }

    #[test]
    fn an_include_written_relative_to_its_namespace_is_a_known_module() {
        let src = "module Outer\n  module Walk\n    def walk\n      self\n    end\n  end\nend\nclass List\n  include Walk\nend\nclass Bag\n  include Missing\nend\nclass Deck\n  include Enumerable\nend\nclass Hand < Deck\nend\n";
        let classes = crate::ingest::ingest_library_classes(src.as_bytes(), "app/lib/lists.rb").unwrap();
        let lookup = ClassLookup::new(&classes);
        let enumerable = |name: &str| {
            includes_enumerable(&lookup, &crate::ident::ClassId(Symbol::from(name)), &mut crate::det::HashSet::default())
        };
        assert!(!enumerable("List"));
        assert!(enumerable("Bag"));
        assert!(enumerable("Deck"));
        assert!(enumerable("Hand"));
    }
}
