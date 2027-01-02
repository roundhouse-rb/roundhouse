//! A model's class body that `extend`s one of the app's own modules and
//! then calls that module's methods (discourse's `SiteSetting`: `extend
//! SiteSettingExtension`, then `load_settings(…)`) runs the app's code as
//! the class loads; the methods it defines exist because it ran. Those
//! statements are marked ([`crate::expr::REPLAYED_CLASS_BODY`]) for the
//! Ruby family to replay where the source has them, among the class's
//! own methods: a framework or column method yields to what the macro
//! defines, and a `def` written after the call overrides it, as in Ruby.
//! The same shape on a plain class is already replayed
//! (`emit::ruby::library::app_extension_calls`).
//! Ordinary calls through an app-owned ancestor or extended module use the
//! same ordered replay only for value-only class state. Dispatching methods
//! and unverified order retain the existing dropped-call warning.
//!
//! A call inside a condition or loop (`if GlobalSetting.load_plugins?`
//! over `Dir[…].each { |file| load_settings(file) }`) is carried with
//! the whole statement, when the statement's every call on the class is
//! to an extended module's method and it reads only locals it binds;
//! otherwise it stays dropped and reported.

use crate::det::HashSet;

use crate::App;
use crate::dialect::{MethodReceiver, ModelBodyItem};
use crate::expr::ExprNode;

/// CarrierWave's `mount_uploader :image, ImageUploader` in a model body: the gem's own class method, which defines the
/// uploader's readers, writers and callbacks as the class loads. Marked so each target says what it does with the
/// call (`project::report_carrierwave`): `lower::mount_uploader` writes it out on Spinel, the source-keeping targets
/// replay it, the others refuse it; `analyze::register_mount_uploader` types what it defines. Only where the lockfile
/// resolves `carrierwave`, so the call is the gem's and not an app method of the same name.
fn mark_mount_uploader(app: &mut App) {
    if !app.gem_lock.as_ref().is_some_and(|lock| lock.has("carrierwave")) {
        return;
    }
    for model in &mut app.models {
        for item in &mut model.body {
            let ModelBodyItem::Unknown { expr, .. } = item else { continue };
            let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { continue };
            if matches!(method.as_str(), "mount_uploader" | "mount_uploaders")
                && !expr.span.is_synthetic()
                && matches!(args.first().map(|a| &*a.node), Some(ExprNode::Lit { value: crate::expr::Literal::Sym { .. } }))
            {
                expr.decisions |= crate::expr::REPLAYED_CLASS_BODY;
            }
        }
    }
}

pub(super) fn mark(app: &mut App) {
    mark_mount_uploader(app);
    let modules: HashSet<String> =
        app.library_classes.iter().filter(|lc| lc.is_module && lc.origin.is_none()).map(|lc| lc.name.0.as_str().to_string()).collect();
    let mut module_methods: std::collections::BTreeMap<String, HashSet<String>> = Default::default();
    for lc in app.library_classes.iter().filter(|lc| lc.is_module && lc.origin.is_none()) {
        module_methods
            .entry(lc.name.0.as_str().to_string())
            .or_default()
            .extend(lc.methods().filter(|m| m.receiver == MethodReceiver::Instance).map(|m| m.name.as_str().to_string()));
    }
    // Where the source has it, a module's or a class's: the emit otherwise drops a module's, and runs a class's after a `@@x = …` written before it.
    for lc in app.library_classes.iter_mut().filter(|lc| lc.origin.is_none()) {
        let owner = lc.name.0.as_str().to_string();
        let mut extended: Vec<String> = Vec::new();
        for expr in lc.ran.calls_mut() {
            let ExprNode::Send { recv, method, args, block: None, .. } = &*expr.node else { continue };
            if !recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) || expr.span.is_synthetic() {
                continue;
            }
            let known = |a: &crate::expr::Expr| match &*a.node {
                ExprNode::Const { path } => {
                    let rooted = path.first().is_some_and(|s| s.as_str().is_empty());
                    let written = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
                    let nested = format!("{owner}::{written}");
                    if !rooted && modules.contains(&nested) { Some(nested) } else { modules.contains(&written).then_some(written) }
                }
                _ => None,
            };
            if method.as_str() == "extend" {
                // A mixed `extend Registry, Enumerable` is left whole to the dropped-call report: replaying half of it reorders the ancestors.
                let found: Option<Vec<String>> = args.iter().map(known).collect();
                if let Some(found) = found.filter(|f| !f.is_empty()) {
                    extended.extend(found);
                    expr.decisions |= crate::expr::REPLAYED_CLASS_BODY;
                }
                continue;
            }
            // `module GrantFlow; extend Registry; register(:code, …)`: the registry is filled as the body loads.
            // Not one that reads a local: the body's local assignments are not carried, so the replay would raise NameError.
            if lc.is_module
                && args.iter().all(reads_no_local)
                && extended.iter().any(|m| module_methods.get(m).is_some_and(|ms| ms.contains(method.as_str())))
            {
                expr.decisions |= crate::expr::REPLAYED_CLASS_BODY;
            }
        }
    }
    // Each app class or module's class-side methods, every opening's.
    let mut singletons: std::collections::BTreeMap<String, HashSet<String>> = Default::default();
    for lc in app.library_classes.iter().filter(|lc| lc.origin.is_none()) {
        singletons
            .entry(lc.name.0.as_str().to_string())
            .or_default()
            .extend(lc.methods().filter(|m| m.receiver == MethodReceiver::Class).map(|m| m.name.as_str().to_string()));
    }
    let (parents, inherited, redefined, dispatching) = inherited_class_methods(app);
    for lc in app.library_classes.iter_mut().filter(|lc| lc.origin.is_none()) {
        let owner = lc.name.0.as_str().to_string();
        let mut own: HashSet<String> = lc
            .methods()
            .filter(|m| m.receiver == MethodReceiver::Class)
            .map(|m| m.name.as_str().to_string())
            .collect();
        let direct = own.clone();
        let mixed_body = lc.has_includes() || lc.calls().any(mixin_statement);
        if let Some(methods) = parents.get(&owner).and_then(|p| inherited.get(p)) {
            own.extend(methods.iter().cloned());
        }
        // Some existing DSL calls replay after the ordered body. A new
        // inherited call must not cross one and silently reverse its effects.
        let unplaced: Vec<_> = lc.calls().filter(|e| e.decisions & crate::expr::REPLAYED_CLASS_BODY == 0)
            .filter(|e| !matches!(&*e.node, ExprNode::Send { recv, method, .. }
                if recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) && own.contains(method.as_str())))
            .map(|e| e.span).collect();
        for expr in lc.calls_mut() {
            // `self.mode ||= :live` through the class's own accessor runs
            // both its reader and its writer as the body loads, as
            // `self.mode = :live` runs the writer.
            if let ExprNode::OpAssign { target: crate::expr::LValue::Attr { recv, name }, .. } = &*expr.node {
                if matches!(&*recv.node, ExprNode::SelfRef)
                    && direct.contains(name.as_str())
                    && direct.contains(&format!("{}=", name.as_str()))
                    && !expr.span.is_synthetic()
                {
                    expr.decisions |= crate::expr::REPLAYED_CLASS_BODY;

                }
                continue;
            }
            let ExprNode::Send { recv, method, args, block, .. } = &*expr.node else { continue };
            let on_self = recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef));
            // Not a Concern's `included do … end`: the hook's own name, which the concern splice owns.
            let hook = matches!(method.as_str(), "included" | "extended" | "prepended" | "inherited" | "class_methods");
            let own_call = on_self && own.contains(method.as_str());
            // A call on what one of its own readers answers (`self.logger.progname
            // = "Gem"` after `self.logger = ::Logger.new(nil)`) runs there too.
            let through_own_reader = recv.as_ref().is_some_and(|r| reads_through_own(r, &direct));
            // A call on another of the app's classes, to a class method
            // the app defines there (`Format.register_lazy(:json, …)` in
            // `module ActKit`, after its `require "act-kit/format"`):
            // Ruby runs it as the body loads.
            // The receiver is written back as the constant it resolved
            // to: the emitted body loads that constant's file, and the
            // app's top-level `Format` is not the gem's `Kitgem::Format`.
            let on_app_class = app_class_called(&owner, recv.as_ref(), method, &singletons);
            if registers_each(expr, &direct) && !expr.span.is_synthetic() {
                expr.decisions |= crate::expr::REPLAYED_CLASS_BODY;
                continue;
            }
            let replays = own_call || through_own_reader || on_app_class.is_some();
            // A block only to the class's own class method (OmniAuth's `uid do … end`, spliced from the Strategy's
            // ClassMethods), which takes it as Ruby hands it over.
            // Nor a block reading a local of the class body, which the replayed call no longer stands beside.
            let block_ok = block.as_ref().is_none_or(|b| own_call && direct.contains(method.as_str()) && reads_no_local(b) && args.iter().all(reads_no_local));
            if replays && !hook && block_ok && !expr.span.is_synthetic() {
                let local_new = own_call && !direct.contains(method.as_str());
                if local_new && (mixed_body || args.iter().any(|a| !literal_argument(a))
                    || redefined.contains(&owner) || parents.get(&owner).and_then(|p| dispatching.get(p)).is_some_and(|m| m.contains(method.as_str()))
                    || unplaced.iter().any(|s| s.file == expr.span.file && s.start < expr.span.start))
                { continue; }
                expr.decisions |= crate::expr::REPLAYED_CLASS_BODY;
                if local_new { expr.decisions |= crate::expr::INHERITED_CLASS_BODY; }
                if let Some(name) = on_app_class {
                    write_receiver_as(expr, &name);
                }
            }
        }
    }
    let mut openings: std::collections::BTreeMap<String, (usize, HashSet<String>)> = Default::default();
    for lc in app.library_classes.iter().filter(|lc| lc.is_module && lc.origin.is_none()) {
        let entry = openings.entry(lc.name.0.as_str().to_string()).or_default();
        entry.0 += 1;
        entry.1.extend(lc.methods().filter(|m| m.receiver == MethodReceiver::Instance).map(|m| m.name.as_str().to_string()));
    }
    let modules: Vec<(String, HashSet<String>)> = openings.into_iter().map(|(name, (_, methods))| (name, methods)).collect();
    let setters = sole_setters(app, &modules);
    let sources = &app.sources;
    let has_paper_trail_gem = app.gem_lock.as_ref().is_some_and(|lock| {
        lock.has("paper_trail")
            && lock.gemfile_requires.get("paper_trail").is_none_or(|features| !features.is_empty())
    });
    let mut setter_calls = Vec::new();
    // A model also calls other models' class methods. Its own by name stays reported: the replay would skip the
    // definition-order checks a `self` call gets.
    let mut with_models = singletons.clone();
    for model in &app.models {
        with_models
            .entry(model.name.0.as_str().to_string())
            .or_default()
            .extend(model.methods().filter(|m| m.receiver == MethodReceiver::Class).map(|m| m.name.as_str().to_string()));
    }
    for model in &mut app.models {
        let owner = model.name.0.as_str().to_string();
        let mut extended: Vec<usize> = Vec::new();
        // The model's own class methods, a Concern's spliced ones among them.
        let mut own: HashSet<String> =
            model.methods().filter(|m| m.receiver == MethodReceiver::Class).map(|m| m.name.as_str().to_string()).collect();
        let direct = own.clone();
        let mixed_body = model.body.iter().any(|item| matches!(item, ModelBodyItem::Unknown { expr, .. } if mixin_statement(expr)));
        let parent_methods = parents.get(&owner).and_then(|p| inherited.get(p));
        if let Some(methods) = parent_methods {
            own.extend(methods.iter().cloned());
        }
        let unplaced: Vec<_> = model.body.iter().filter_map(|item| match item {
            ModelBodyItem::Unknown { expr, .. } if expr.decisions & crate::expr::REPLAYED_CLASS_BODY == 0
                && !matches!(&*expr.node, ExprNode::Send { recv, method, .. } if recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) && own.contains(method.as_str())) => Some(expr.span),
            _ => None,
        }).collect();
        // A method copied from a concern is installed by its include. Only
        // the model's own source definitions use their local definition order.
        let spliced = app.concern_spliced_class_methods.get(&model.name);
        let mut first_def = crate::det::HashMap::default();
        for m in model.methods().filter(|m| m.receiver == MethodReceiver::Class && !m.name_span.is_synthetic()) {
            if !spliced.is_some_and(|methods| methods.contains_key(&m.name)) {
                let first = first_def.entry((m.name_span.file, m.name.clone())).or_insert(m.name_span.start);
                *first = (*first).min(m.name_span.start);
            }
        }
        for item in &mut model.body {
            let ModelBodyItem::Unknown { expr, .. } = item else { continue };
            // `has_paper_trail(...)` backed by `runtime/gems/paper_trail`.
            // Only replay calls whose arguments read no class-body locals, since
            // local assignments in the model body are not copied alongside the call.
            if has_paper_trail_gem
                && let ExprNode::Send { recv, method, args, block: None, .. } = &*expr.node
                && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
                && method.as_str() == "has_paper_trail"
                && args.iter().all(reads_no_local)
            {
                expr.decisions |= crate::expr::REPLAYED_CLASS_BODY;
                continue;
            }
            // A call of its own class method (`custom_strategy :title, with: …`)
            // runs as the class loads, as a library class's does.
            // A block only to a class method the model itself has (aasm's `aasm do … end`, its ClassMethods spliced in), as a library class's.
            if let ExprNode::Send { recv, method, args, block, .. } = &*expr.node
                && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
                && own.contains(method.as_str())
                && !expr.span.is_synthetic()
                && block.as_ref().is_none_or(|b| direct.contains(method.as_str()) && reads_no_local(b) && args.iter().all(reads_no_local))
            {
                // The later definition is replayed in source order. Keep the
                // earlier call there only if Ruby can already dispatch it.
                if !method.as_str().ends_with('=')
                    && first_def.get(&(expr.span.file, method.clone())).is_some_and(|start| expr.span.start < *start)
                    && !extended.iter().any(|&i| modules[i].1.contains(method.as_str()))
                {
                    if !parent_methods.is_some_and(|methods| methods.contains(method.as_str())) || redefined.contains(&owner) {
                        continue;
                    }
                    // Targets without ordered class-body replay must still refuse an inherited call.
                    expr.decisions |= crate::expr::INHERITED_CLASS_BODY;
                }
                let value_only = parents.get(&owner).and_then(|p| dispatching.get(p)).is_none_or(|m| !m.contains(method.as_str()))
                    && args.iter().all(literal_argument);
                // `token_prefix "pst"` to the one setter macro its base has (`sole_setters`) only stores the literal.
                let stored = match args.as_slice() {
                    [arg] if !value_only && !direct.contains(method.as_str())
                        && parents.get(&owner).and_then(|p| setters.get(p)).is_some_and(|names| names.contains(method.as_str())) =>
                        stored_literal(arg, method.as_str(), sources),
                    _ => None,
                };
                if direct.contains(method.as_str())
                    || (!mixed_body && !redefined.contains(&owner) && (value_only || stored.is_some())
                        && !unplaced.iter().any(|s| s.file == expr.span.file && s.start < expr.span.start))
                {
                    expr.decisions |= crate::expr::REPLAYED_CLASS_BODY;
                    if let Some(frozen) = stored {
                        setter_calls.push((expr.span, frozen));
                    } else if !direct.contains(method.as_str()) {
                        expr.decisions |= crate::expr::INHERITED_CLASS_BODY;
                    }
                }
                continue;
            }
            let reaches = |m: &str| extended.iter().any(|&i| modules[i].1.contains(m));
            if !expr.span.is_synthetic() && whole_statement(expr, &reaches) {
                expr.decisions |= crate::expr::REPLAYED_CLASS_BODY;
                continue;
            }
            let ExprNode::Send { recv, method, args, block, .. } = &*expr.node else { continue };
            if let Some(recv) = recv
                && !(method.as_str() == "extend" && block.is_none() && matches!(&*recv.node, ExprNode::SelfRef))
            {
                // A model calls another of the app's classes, or what its own reader answers, as a library class
                // does. Not with a local of the class body, which a model does not carry.
                let on_app_class = app_class_called(&owner, Some(recv), method, &with_models)
                    .filter(|name| *name != owner);
                // A Concern's block names a constant from the Concern, so one the includer would answer
                // differently (its own `Admin::Registry`) is not what Ruby calls.
                let shadowed = expr.span.file != model.span.file
                    && on_app_class.as_ref().is_some_and(|name| !crate::lower::model_to_library::written_as(recv, name));
                if (on_app_class.is_some() || reads_through_own(recv, &direct))
                    && !shadowed
                    && block.is_none()
                    && reads_no_local(recv)
                    && args.iter().all(reads_no_local)
                    && !expr.span.is_synthetic()
                    // The class-ivar path carries such a statement already: marked here too, it would run twice.
                    && !crate::lower::model_to_library::touches_class_ivar(expr)
                {
                    expr.decisions |= crate::expr::REPLAYED_CLASS_BODY;
                    if let Some(name) = on_app_class {
                        write_receiver_as(expr, &name);
                    }
                }
                continue;
            }
            if method.as_str() == "extend" {
                let found: Option<Vec<usize>> = args
                    .iter()
                    .map(|a| match &*a.node {
                        ExprNode::Const { path } => {
                            let rooted = path.first().is_some_and(|s| s.as_str().is_empty());
                            let written = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
                            let at = |name: &str| modules.iter().position(|(n, _)| n == name);
                            if rooted {
                                at(&written)
                            } else if let Some(nested) = at(&format!("{owner}::{written}")) {
                                Some(nested)
                            } else {
                                // The model's lexical nesting is not recorded, so a module an enclosing namespace could supply makes the top-level one ambiguous.
                                let namespaces = owner.match_indices("::").map(|(i, _)| &owner[..i]);
                                let shadowed = namespaces.into_iter().any(|ns| at(&format!("{ns}::{written}")).is_some());
                                if shadowed { None } else { at(&written) }
                            }
                        }
                        _ => None,
                    })
                    .collect();
                if let Some(found) = found.filter(|f| !f.is_empty()) {
                    extended.extend(found);
                    expr.decisions |= crate::expr::REPLAYED_CLASS_BODY;
                }
                continue;
            }
            if extended.iter().any(|&i| modules[i].1.contains(method.as_str())) {
                expr.decisions |= crate::expr::REPLAYED_CLASS_BODY;
            }
        }
    }
    app.setter_macro_calls.extend(setter_calls);
}

/// Methods the source class side supplies after the class has loaded. Keep
/// instance-side mixins separate: only an `extend` puts those methods on the
/// class object. A fixed point handles forward file order and module includes;
/// unresolved parents and computed extensions contribute no evidence.
fn inherited_class_methods(
    app: &App,
) -> (
    std::collections::BTreeMap<String, String>,
    std::collections::BTreeMap<String, HashSet<String>>,
    HashSet<String>,
    std::collections::BTreeMap<String, HashSet<String>>,
) {
    use std::collections::BTreeMap;
    let mut parents = BTreeMap::new();
    let mut modules: BTreeMap<String, HashSet<String>> = BTreeMap::new();
    let mut methods: BTreeMap<String, HashSet<String>> = BTreeMap::new();
    let app_method = |m: &&crate::dialect::MethodDef| app.source_path(m.name_span.file).is_some_and(|path|
        !path.contains(".roundhouse/source_gems/") && !path.contains("/vendor/gems/"));
    let mut openings = HashSet::default();
    let mut redefined = HashSet::default();
    let mut dispatching: BTreeMap<String, HashSet<String>> = BTreeMap::new();
    for lc in app.library_classes.iter().filter(|lc| lc.origin.is_none()) {
        let name = lc.name.0.as_str().to_string();
        if !openings.insert(name.clone()) { redefined.insert(name.clone()); }
        dispatching.entry(name.clone()).or_default().extend(lc.methods().filter(app_method)
            .filter(|m| lc.is_module || m.receiver == MethodReceiver::Class)
            .filter(|m| !plain_value(&m.body) || m.params.iter().any(|p| p.default.as_ref().is_some_and(|e| !plain_value(e))))
            .map(|m| m.name.as_str().to_string()));
        if lc.is_module {
            modules.entry(name.clone()).or_default().extend(
                lc.methods().filter(app_method).filter(|m| m.receiver == MethodReceiver::Instance).map(|m| m.name.as_str().to_string()),
            );
        }
        methods.entry(name.clone()).or_default().extend(lc.methods().filter(app_method)
            .filter(|m| m.receiver == MethodReceiver::Class).map(|m| m.name.as_str().to_string()));
        if let Some(parent) = &lc.parent {
            parents.insert(name, parent.0.as_str().trim_start_matches("::").to_string());
        }
    }
    for model in &app.models {
        let name = model.name.0.as_str().to_string();
        if !openings.insert(name.clone()) { redefined.insert(name.clone()); }
        dispatching.entry(name.clone()).or_default().extend(model.methods().filter(app_method)
            .filter(|m| m.receiver == MethodReceiver::Class)
            .filter(|m| !plain_value(&m.body) || m.params.iter().any(|p| p.default.as_ref().is_some_and(|e| !plain_value(e))))
            .map(|m| m.name.as_str().to_string()));
        methods.entry(name.clone()).or_default().extend(
            model.methods().filter(app_method).filter(|m| m.receiver == MethodReceiver::Class).map(|m| m.name.as_str().to_string()),
        );
        if let Some(parent) = &model.parent {
            parents.insert(name, parent.0.as_str().trim_start_matches("::").to_string());
        }
    }
    // Parent paths have already gone through the ingest's constant resolver.
    loop {
        let before: usize = modules.values().map(HashSet::len).sum::<usize>() + methods.values().map(HashSet::len).sum::<usize>() + redefined.len() + dispatching.values().map(HashSet::len).sum::<usize>();
        for lc in app.library_classes.iter().filter(|lc| lc.origin.is_none()) {
            let owner = lc.name.0.as_str();
            if lc.is_module {
                for include in lc.includes() {
                    if let Some(found) = modules.get(include.0.as_str().trim_start_matches("::")).cloned() {
                        modules.entry(owner.to_string()).or_default().extend(found);
                        if redefined.contains(include.0.as_str().trim_start_matches("::")) { redefined.insert(owner.to_string()); }
                        if let Some(found) = dispatching.get(include.0.as_str().trim_start_matches("::")).cloned() { dispatching.entry(owner.to_string()).or_default().extend(found); }
                    }
                }
            }
            for expr in lc.calls() {
                let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { continue };
                if method.as_str() != "extend" { continue; }
                for arg in args {
                    if let ExprNode::Const { path } = &*arg.node
                        && let Some(module) = resolve_from(owner, path, &|n| modules.contains_key(n))
                    {
                        methods.entry(owner.to_string()).or_default().extend(modules[&module].iter().cloned());
                        if redefined.contains(&module) { redefined.insert(owner.to_string()); }
                        if let Some(found) = dispatching.get(&module).cloned() { dispatching.entry(owner.to_string()).or_default().extend(found); }
                    }
                }
            }
        }
        for (child, parent) in &parents {
            if redefined.contains(parent) { redefined.insert(child.clone()); }
            if let Some(found) = dispatching.get(parent).cloned() { dispatching.entry(child.clone()).or_default().extend(found); }
            if let Some(found) = methods.get(parent).cloned() {
                methods.entry(child.clone()).or_default().extend(found);
            }
        }
        let after = modules.values().map(HashSet::len).sum::<usize>() + methods.values().map(HashSet::len).sum::<usize>() + redefined.len() + dispatching.values().map(HashSet::len).sum::<usize>();
        if before == after { break; }
    }
    (parents, methods, redefined, dispatching)
}

/// A walk of a collection that calls the class's own class methods for each element (jwt's
/// `NAMED_CURVES.each_value { |v| register_algorithm(new(v[:algorithm], v[:digest])) }`).
// Not any call with a block: `ActiveSupport.on_load(:active_record) { … }` runs its block later, or with another self.
fn registers_each(expr: &crate::expr::Expr, direct: &HashSet<String>) -> bool {
    let ExprNode::Send { recv: Some(recv), method, block: Some(block), .. } = &*expr.node else { return false };
    if matches!(&*recv.node, ExprNode::SelfRef)
        || !matches!(method.as_str(), "each" | "each_value" | "each_key" | "each_pair" | "each_with_index" | "each_slice" | "times")
        || !whole_statement(expr, &|name| direct.contains(name) || name == "new")
    {
        return false;
    }
    let mut calls_own = false;
    walk(block, &mut |e| {
        if let ExprNode::Send { recv, method, .. } = &*e.node {
            calls_own |= recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) && direct.contains(method.as_str());
        }
    });
    calls_own
}

/// A condition or loop whose every call on the class is to an extended
/// module's method, at least one of them, and which reads only locals
/// it has assigned before the read, in scope.
fn whole_statement(expr: &crate::expr::Expr, reaches: &dyn Fn(&str) -> bool) -> bool {
    let compound = match &*expr.node {
        ExprNode::If { .. } | ExprNode::Case { .. } | ExprNode::While { .. } => true,
        ExprNode::Send { block: Some(_), .. } => true,
        _ => false,
    };
    if !compound {
        return false;
    }
    let mut calls = 0usize;
    let mut clean = true;
    walk(expr, &mut |e| match &*e.node {
        ExprNode::Send { recv, method, .. } if recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) => {
            if reaches(method.as_str()) { calls += 1 } else { clean = false }
        }
        // A `yield`, `return` or `super` in a class body means another frame than the replayed one.
        ExprNode::Yield { .. } | ExprNode::Return { .. } | ExprNode::Super { .. } | ExprNode::ForwardArgs | ExprNode::Retry | ExprNode::Redo
        | ExprNode::MultiAssign { .. } => clean = false,
        _ => {}
    });
    clean && calls > 0 && initialized_reads(expr, &mut Vec::new())
}

/// Every local `expr` reads is one assigned earlier on its path, or a parameter of an enclosing block.
// Not one assigned anywhere in the statement: the replay drops the body's own assignment before it, so
// `names = names.map { … }` or a read after a branch that may not have run would read another value.
fn initialized_reads(expr: &crate::expr::Expr, bound: &mut Vec<crate::ident::Symbol>) -> bool {
    match &*expr.node {
        ExprNode::Var { name, .. } => bound.contains(name),
        ExprNode::OpAssign { target: crate::expr::LValue::Var { name, .. }, value, .. } => bound.contains(name) && initialized_reads(value, bound),
        ExprNode::Assign { target: crate::expr::LValue::Var { name, .. }, value } => {
            let ok = initialized_reads(value, bound);
            bound.push(name.clone());
            ok
        }
        ExprNode::Seq { exprs } => exprs.iter().all(|e| initialized_reads(e, bound)),
        ExprNode::Defined { operand } => scoped(bound, |b| initialized_reads(operand, b)),
        ExprNode::Lambda { params, rest_param, extra_params, block_param, body, .. } => scoped(bound, |b| {
            b.extend(params.iter().cloned());
            b.extend(rest_param.iter().cloned());
            b.extend(block_param.iter().cloned());
            extra_params.iter().all(|p| {
                // Not binding what a default assigns: a caller passing the argument skips it.
                let ok = p.default.as_ref().is_none_or(|d| scoped(b, |b| initialized_reads(d, b)));
                b.push(p.name.clone());
                ok
            }) && initialized_reads(body, b)
        }),
        ExprNode::If { cond, then_branch, else_branch } => {
            initialized_reads(cond, bound)
                && scoped(bound, |b| initialized_reads(then_branch, b))
                && scoped(bound, |b| initialized_reads(else_branch, b))
        }
        _ => {
            let mut ok = true;
            expr.node.for_each_child(&mut |c| ok &= scoped(bound, |b| initialized_reads(c, b)));
            ok
        }
    }
}

fn scoped(bound: &mut Vec<crate::ident::Symbol>, f: impl FnOnce(&mut Vec<crate::ident::Symbol>) -> bool) -> bool {
    let depth = bound.len();
    let ok = f(bound);
    bound.truncate(depth);
    ok
}

fn walk(e: &crate::expr::Expr, f: &mut dyn FnMut(&crate::expr::Expr)) {
    f(e);
    // Not left to `for_each_child` alone, which does not enter a `defined?` operand.
    if let ExprNode::Defined { operand } = &*e.node {
        walk(operand, f);
    }
    e.node.for_each_child(&mut |c| walk(c, f));
}

fn mixin_statement(expr: &crate::expr::Expr) -> bool {
    matches!(&*expr.node, ExprNode::Send { recv, method, .. }
        if recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
            && matches!(method.as_str(), "extend" | "include" | "prepend"))
}

/// No further dispatch: neither Ruby core methods nor later class/instance
/// overrides can change the meaning of this value-only body or argument.
fn plain_value(expr: &crate::expr::Expr) -> bool {
    let allowed = matches!(&*expr.node,
        ExprNode::Lit { .. } | ExprNode::Var { .. } | ExprNode::Ivar { .. }
        | ExprNode::Seq { .. } | ExprNode::If { .. } | ExprNode::BoolOp { .. }
        | ExprNode::Array { .. } | ExprNode::Return { .. }
        | ExprNode::Assign { target: crate::expr::LValue::Ivar { .. } | crate::expr::LValue::Var { .. }, .. });
    let mut children = true;
    expr.node.for_each_child(&mut |child| children &= plain_value(child));
    allowed && children
}

/// Per app model at the top of the app's classes, opened once, the class methods its subclasses reach through
/// exactly one definition, a setter macro (`setter_macro`): its own, or one in a module it includes. Not when its
/// body holds a statement besides those includes and `primary_abstract_class`, a scope, or an included module that
/// is not plain (a hook, a mixin of its own, a `ClassMethods`, a statement besides `extend ActiveSupport::Concern`
/// and `included do`): each could add or wrap a class method Ruby dispatches to first.
fn sole_setters(app: &App, modules: &[(String, HashSet<String>)]) -> std::collections::BTreeMap<String, HashSet<String>> {
    let concern_call = |e: &crate::expr::Expr| matches!(&*e.node, ExprNode::Send { recv: None, method, args, block, .. }
        if (method.as_str() == "included" && args.is_empty() && block.is_some())
            || (method.as_str() == "extend" && block.is_none() && matches!(args.as_slice(), [a] if matches!(&*a.node, ExprNode::Const { path }
                if path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).eq(["ActiveSupport", "Concern"])))));
    let text = |file: crate::span::FileId| app.sources.get((file.0 as usize).checked_sub(1)?).map(|s| s.text.as_str());
    // Nor a module with singleton methods of its own (`def self.x`, `class << self`), which never reach the includer.
    let plain_module = |name: &str| {
        let openings: Vec<_> = app.library_classes.iter().filter(|lc| lc.name.0.as_str() == name).collect();
        let plain = !openings.is_empty() && !app.library_classes.iter().any(|lc| lc.name.0.as_str() == format!("{name}::ClassMethods"))
            && !openings.iter().flat_map(|lc| lc.methods()).any(|m| text(m.name_span.file).is_some_and(|t| t.contains("def self.") || t.contains("class << self")))
            && openings.iter().all(|lc| lc.is_module && lc.origin.is_none() && !lc.has_includes() && lc.calls().all(concern_call)
                && !lc.methods().any(|m| m.receiver == MethodReceiver::Class
                    && matches!(m.name.as_str(), "included" | "extended" | "prepended" | "append_features" | "prepend_features" | "extend_object")));
        plain.then(|| openings.into_iter().flat_map(|lc| lc.methods().filter(|m| m.receiver == MethodReceiver::Class)).collect::<Vec<_>>())
    };
    let app_class = |name: &str| app.models.iter().filter(|m| m.name.0.as_str() == name).count() + app.library_classes.iter().filter(|lc| lc.name.0.as_str() == name).count();
    let mut out = std::collections::BTreeMap::new();
    for base in &app.models {
        let name = base.name.0.as_str();
        if name.contains("::") || app_class(name) != 1 || base.parent.as_ref().is_none_or(|p| app_class(p.0.as_str().trim_start_matches("::")) != 0) {
            continue;
        }
        // Nor a base whose singleton class another statement can reach: from any app file, its own, or a hook.
        let touched = app.sources.iter().any(|s| s.text.contains(&format!("class << {name}"))
                || ["singleton_class", "prepend", "include", "extend"].iter().any(|m| s.text.contains(&format!("{name}.{m}"))))
            || base.body.iter().any(|item| text(item.span().file).is_some_and(|t| t.contains("singleton_class") || t.contains("class <<")))
            || base.methods().any(|m| m.receiver == MethodReceiver::Class && m.name.as_str() == "inherited");
        if touched {
            continue;
        }
        let spliced = app.concern_spliced_class_methods.get(&base.name);
        let mut defs: Vec<&crate::dialect::MethodDef> =
            base.methods().filter(|m| m.receiver == MethodReceiver::Class && !spliced.is_some_and(|s| s.contains_key(&m.name))).collect();
        let mut plain = true;
        for item in &base.body {
            match item {
                ModelBodyItem::Unknown { expr, .. } => match &*expr.node {
                    ExprNode::Send { recv: None, method, args, block: None, .. } if method.as_str() == "primary_abstract_class" && args.is_empty() => {}
                    ExprNode::Send { recv: None, method, args, block: None, .. } if method.as_str() == "include" && !args.is_empty() => {
                        for arg in args {
                            let found = match &*arg.node {
                                ExprNode::Const { path } => resolve_from(name, path, &|n| modules.iter().any(|(m, _)| m == n)).and_then(|m| plain_module(&m)),
                                _ => None,
                            };
                            match found { Some(found) => defs.extend(found), None => plain = false }
                        }
                    }
                    _ => plain = false,
                },
                ModelBodyItem::Scope { .. } => plain = false,
                _ => {}
            }
        }
        let sole = defs.iter().filter(|d| plain && defs.iter().filter(|e| e.name == d.name).count() == 1 && setter_macro(d));
        out.insert(name.to_string(), sole.map(|d| d.name.as_str().to_string()).collect::<HashSet<String>>());
    }
    out
}

/// Active Record 8.1.4's class state on a model class (its class ivars after ordinary use, and its configuration
/// readers) that Roundhouse also handles: a macro storing one of these changes what Rails reads back.
const ACTIVE_RECORD_CLASS_STATE: &str = "abstract_class aggregate_reflections arel_table attribute_aliases \
    attribute_method_patterns attribute_names attribute_types automatic_scope_inversing \
    automatically_invert_plural_associations base_class cache_timestamp_format cache_versioning \
    collection_cache_versioning column_names columns columns_hash configurations connection_handler \
    connection_specification_name counter_cached_association_names current_scope default_connection_handler \
    default_role default_scope_override default_scopes default_shard defined_enums destroy_association_async_batch_size \
    destroy_association_async_job encrypted_attributes ignored_columns implicit_order_column include_root_in_json \
    inheritance_column lock_optimistically locking_column logger model_name name nested_attributes_options \
    normalized_attributes param_delimiter partial_inserts partial_updates pluralize_table_names primary_key \
    primary_key_prefix_type record_timestamps sequence_name signed_id_verifier_secret \
    skip_time_zone_conversion_for_attributes store_full_class_name store_full_sti_class strict_loading_by_default \
    strict_loading_mode table_name table_name_prefix table_name_suffix time_zone_aware_attributes time_zone_aware_types";

/// The names main's lowering reads as a declaration in a model's body (`unclaimed::calls`): main's handling stands.
const DECLARATIONS: &str = "attr_accessor attr_reader attr_writer attribute broadcasts_to connects_to default_scope encrypts \
    establish_connection extend friendly_id generates_token_for has_json has_many_attached has_markdown has_one_attached \
    has_rich_text has_secure_password has_secure_token include normalizes primary_abstract_class private private_constant \
    protected public serialize store typed_store";

/// `def token_prefix(value = nil); @token_prefix = value if value; @token_prefix || model_name.singular; end`:
/// given a truthy value, it stores it in the ivar of its own name and answers it, never reaching the fallback.
/// One positional parameter, so a call with one argument binds it as Ruby does.
fn setter_macro(m: &crate::dialect::MethodDef) -> bool {
    let [param] = m.params.as_slice() else { return false };
    let name = m.name.as_str();
    let nil = |e: &crate::expr::Expr| matches!(&*e.node, ExprNode::Lit { value: crate::expr::Literal::Nil });
    let is_param = |e: &crate::expr::Expr| matches!(&*e.node, ExprNode::Var { name, .. } if *name == param.name);
    if param.keyword || param.rest || param.forwarding || param.from_keyword || param.from_kwrest || m.block_param.is_some()
        || m.has_anonymous_block || m.unsupported_formals.is_some() || !param.default.as_ref().is_some_and(nil)
        || name.starts_with('_') || ACTIVE_RECORD_CLASS_STATE.split_whitespace().chain(DECLARATIONS.split_whitespace()).any(|state| state == name)
    {
        return false;
    }
    let ExprNode::Seq { exprs } = &*m.body.node else { return false };
    let [store, answer] = exprs.as_slice() else { return false };
    let ExprNode::If { cond, then_branch, else_branch } = &*store.node else { return false };
    let ExprNode::Assign { target: crate::expr::LValue::Ivar { name: ivar }, value } = &*then_branch.node else { return false };
    ivar.as_str() == name && is_param(cond) && is_param(value) && nil(else_branch)
        && matches!(&*answer.node, ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, left, .. }
            if matches!(&*left.node, ExprNode::Ivar { name } if name == ivar))
}

/// A literal the emitted call stores as the source's does: an Integer, `true`, or a Symbol or String of plain text in
/// a file that names no coding; a String only where its frozen state is certain (`Some(true)`: the file's first line
/// is its one directive). Not where the model's file names the macro again (`scope :name`, an enum value `name:`, a `def`).
fn stored_literal(arg: &crate::expr::Expr, name: &str, sources: &[crate::span::SourceFile]) -> Option<bool> {
    // Only a bare literal token: not `+"pst"`, which the parser keeps as a hinted literal (a mutable String).
    if arg.hint().is_some() {
        return None;
    }
    let text = &sources.get((arg.span.file.0 as usize).checked_sub(1)?)?.text;
    if [format!(":{name}"), format!("{name}:"), format!("def {name}"), format!("def self.{name}")].iter().any(|again| text.contains(again.as_str())) {
        return None;
    }
    let plain = |s: &str| !text.lines().take(2).any(|line| line.contains("coding")) && s.chars().all(|c| c.is_ascii_alphanumeric() || "_-./: ".contains(c));
    match &*arg.node {
        ExprNode::Lit { value: crate::expr::Literal::Int { .. } | crate::expr::Literal::Bool { value: true } } => Some(false),
        ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => plain(value.as_str()).then_some(false),
        // Ruby takes the last of several directives: the first line answers only when it is the one.
        ExprNode::Lit { value: crate::expr::Literal::Str { value } } if plain(value) => match text.matches("frozen_string_literal").count() {
            0 => Some(false),
            1 if text.lines().next() == Some("# frozen_string_literal: true") => Some(true),
            _ => None,
        },
        _ => None,
    }
}

fn reads_no_local(expr: &crate::expr::Expr) -> bool {
    reads_only(expr, &mut Vec::new())
}

// A lambda's own parameters are its, not the body's locals: `register(:code, ->(value) { value })` replays whole.
fn reads_only(expr: &crate::expr::Expr, bound: &mut Vec<crate::ident::Symbol>) -> bool {
    match &*expr.node {
        ExprNode::Var { name, .. } => return bound.contains(name),
        // `x += 1` reads `x` too, which the target alone does not show.
        ExprNode::OpAssign { target: crate::expr::LValue::Var { name, .. }, .. } if !bound.contains(name) => return false,
        // Not left to `for_each_child`, which does not enter a `defined?` operand.
        ExprNode::Defined { operand } => return reads_only(operand, bound),
        ExprNode::Lambda { params, rest_param, extra_params, block_param, body, .. } => {
            let depth = bound.len();
            bound.extend(params.iter().cloned());
            bound.extend(rest_param.iter().cloned());
            bound.extend(extra_params.iter().map(|p| p.name.clone()));
            bound.extend(block_param.iter().cloned());
            let clean = extra_params.iter().all(|p| p.default.as_ref().is_none_or(|d| reads_only(d, bound))) && reads_only(body, bound);
            bound.truncate(depth);
            return clean;
        }
        _ => {}
    }
    let mut clean = true;
    expr.node.for_each_child(&mut |child| clean &= reads_only(child, bound));
    clean
}

fn literal_argument(expr: &crate::expr::Expr) -> bool {
    let mut allowed = matches!(&*expr.node, ExprNode::Lit { .. } | ExprNode::Array { .. });
    expr.node.for_each_child(&mut |child| allowed &= literal_argument(child));
    allowed
}

/// The app class whose class method `recv.method` calls, as `owner`'s body names it.
fn app_class_called(
    owner: &str,
    recv: Option<&crate::expr::Expr>,
    method: &crate::ident::Symbol,
    singletons: &std::collections::BTreeMap<String, HashSet<String>>,
) -> Option<String> {
    let ExprNode::Const { path } = &*recv?.node else { return None };
    resolve_from(owner, path, &|name| singletons.contains_key(name)).filter(|name| singletons[name].contains(method.as_str()))
}

/// Writes the call's receiver as the constant it resolved to: the emitted body loads that constant's file.
fn write_receiver_as(expr: &mut crate::expr::Expr, name: &str) {
    if let ExprNode::Send { recv: Some(r), .. } = &mut *expr.node
        && let ExprNode::Const { path } = &mut *r.node
    {
        *path = name.split("::").map(crate::ident::Symbol::from).collect();
    }
}

/// The constant a path written in `owner`'s body names, as Ruby's
/// lexical lookup finds it: under `owner`, then under each namespace
/// enclosing it, then at the top level (`::A` only there). `None` when
/// no candidate is one `exists` knows.
fn resolve_from(owner: &str, path: &[crate::ident::Symbol], exists: &dyn Fn(&str) -> bool) -> Option<String> {
    let rooted = path.first().is_some_and(|s| s.as_str().is_empty());
    let written = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
    if !rooted {
        let mut scope = owner;
        loop {
            let candidate = format!("{scope}::{written}");
            if exists(&candidate) {
                return Some(candidate);
            }
            match scope.rfind("::") {
                Some(at) => scope = &scope[..at],
                None => break,
            }
        }
    }
    exists(&written).then_some(written)
}

/// Whether `recv` is a call chain whose innermost call is one of the
/// class's own class-side methods on `self` (`self.logger`, `logger`,
/// `self.config.settings` with `config` its own).
fn reads_through_own(recv: &crate::expr::Expr, own: &HashSet<String>) -> bool {
    let mut at = recv;
    loop {
        let ExprNode::Send { recv: inner, method, block: None, .. } = &*at.node else { return false };
        match inner {
            None => return own.contains(method.as_str()),
            Some(r) if matches!(&*r.node, ExprNode::SelfRef) => return own.contains(method.as_str()),
            Some(r) => at = r,
        }
    }
}
