//! A class method an app writes to define methods, expanded at each
//! class-body call into the methods it defines.
//!
//! forem's `Settings::Base.setting` (adapted from rails-settings-cached)
//! is the shape: a subclass writes `setting :community_name, type:
//! :string, default: …`, the inherited class method hands its arguments
//! to a private `define_setting`, and that one calls
//! `define_singleton_method(key) { … }` for a reader and writers whose
//! bodies read the captured arguments. Nothing in the source declares
//! `Settings::Community.community_name`; Ruby makes it when the class
//! body runs.
//!
//! The macro's body runs here, partially: its arguments are bound, the
//! statements that only compute from them (`key = key.to_s`, `type ||
//! :string`, a guard that does not fire) are evaluated, a call to
//! another of the class's methods is followed into, and each
//! `define_method` / `define_singleton_method` with a name that comes
//! out literal becomes an ordinary `def` in the calling class. The
//! defined bodies read the captured values as Ruby's closures do: a
//! Symbol, number, `true`, `false` or `nil` as that literal, anything
//! else (a String, `Time.zone.today.year`) through a constant the
//! expansion assigns where the call is, so it is evaluated once, then,
//! and shared by every method that captures it. A statement on the
//! class's own state (`@defined_settings << {…}`) runs in the calling
//! class's body, as it does when the macro runs there.
//!
//! What cannot be evaluated this way — a guard on a value known only at
//! run time, a name computed from one, a captured local the defined body
//! reassigns, a call the expansion cannot follow — leaves the call as it
//! was and reports it, rather than dropping the methods it would have
//! defined.

use crate::det::{HashMap, HashSet};

use crate::App;
use crate::class_body::BodyItem;
use crate::dialect::{LibraryClass, MethodDef, MethodReceiver, MethodVisibility, ModelBodyItem, Param};
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::{ClassId, Symbol};
use crate::span::{SourceFile, Span};

use crate::ingest::prism_api::PrismLocation;
const MAX_DEPTH: usize = 8;

pub(crate) fn expand_class_macros(app: &mut App, sources: &[SourceFile], mention_counts: &Mentions<'_>) {
    let parents: HashMap<ClassId, ClassId> = app
        .models
        .iter()
        .filter_map(|m| Some((m.name.clone(), m.parent.clone()?)))
        .chain(app.library_classes.iter().filter(|lc| !lc.is_module).filter_map(|lc| Some((lc.name.clone(), lc.parent.clone()?))))
        .collect();
    let named = Named::of(app);
    let hooks = hook_macro_table(app);
    let cvar_readers: HashMap<(String, String), Symbol> = app
        .library_classes
        .iter()
        .flat_map(|c| {
            c.methods().filter(|m| m.receiver == MethodReceiver::Class && m.params.is_empty()).filter_map(move |m| {
                let body = match &*m.body.node {
                    ExprNode::Seq { exprs } if exprs.len() == 1 => &exprs[0],
                    _ => &m.body,
                };
                match &*body.node {
                    ExprNode::Var { name, .. } if name.as_str().starts_with("@@") => {
                        Some(((c.name.0.as_str().to_string(), name.as_str().to_string()), m.name.clone()))
                    }
                    _ => None,
                }
            })
        })
        .collect();
    let mut module_methods: HashMap<String, Vec<MethodDef>> = HashMap::default();
    for lc in app.library_classes.iter().filter(|lc| lc.is_module) {
        module_methods.entry(lc.name.0.as_str().to_string()).or_default().extend(lc.methods().filter(|m| m.receiver == MethodReceiver::Instance).cloned());
    }
    let extended_from: HashMap<Symbol, ClassId> = app
        .load_hook_extended_macros
        .iter()
        .flat_map(|id| {
            app.library_classes.iter().filter(move |c| &c.name == id).flat_map(move |c| {
                c.methods().filter(|m| m.receiver == MethodReceiver::Instance).map(move |m| (m.name.clone(), id.clone()))
            })
        })
        .collect();
    let frozen = frozen_readers(app, sources, mention_counts);
    let mut class_instance_methods: HashMap<String, HashSet<Symbol>> = HashMap::default();
    for lc in &app.library_classes {
        class_instance_methods.entry(lc.name.0.as_str().to_string()).or_default().extend(
            lc.methods().filter(|m| m.receiver == MethodReceiver::Instance && m.visibility != MethodVisibility::Private).map(|m| m.name.clone()),
        );
    }
    let known: HashSet<String> = app
        .library_classes
        .iter()
        .map(|c| c.name.0.as_str().to_string())
        .chain(app.models.iter().map(|m| m.name.0.as_str().to_string()))
        .collect();
    let mut model_expanded: HashSet<Symbol> = HashSet::default();
    for model_index in 0..app.models.len() {
        let model_name = app.models[model_index].name.clone();
        let ancestors = ancestors(&named, &parents, &model_name);
        let ancestor_table = class_method_table(app, &named, &ancestors);
        let spliced_origins = app
            .concern_spliced_class_methods
            .get(&model_name)
            .cloned()
            .unwrap_or_default();
        let mut spliced_by_origin: HashMap<ClassId, Vec<MethodDef>> = HashMap::default();
        let mut model_own_class_defs: Vec<(usize, MethodDef)> = Vec::new();
        for (idx, item) in app.models[model_index].body.iter().enumerate() {
            if let ModelBodyItem::Method { method, .. } = item
                && method.receiver == MethodReceiver::Class
            {
                if let Some(origin) = spliced_origins.get(&method.name) {
                    spliced_by_origin.entry(origin.clone()).or_default().push(method.clone());
                } else {
                    model_own_class_defs.push((idx, method.clone()));
                }
            }
        }
        if ancestor_table.is_empty() && hooks.is_empty() && spliced_by_origin.is_empty() {
            continue;
        }
        // Not the model's own: the `on_load` reopen of ActiveRecord::Base carries the hook's very definitions (audited's Concern).
        let ancestor_own_names: HashSet<Symbol> = ancestor_table
            .iter()
            .filter(|(name, def)| hooks.get(*name).is_none_or(|hook| hook.name_span != def.name_span))
            .map(|(name, _)| name.clone())
            .collect();
        // Superset table used only to check whether this model can possibly have
        // any macro calls and to detect nested (conditional/block) invocations.
        let mut all_table = ancestor_table.clone();
        let mut all_eligible: HashSet<Symbol> = ancestor_table.keys().cloned().collect();
        for methods in spliced_by_origin.values() {
            for m in methods {
                all_table.insert(m.name.clone(), m.clone());
                // Leave concern macros that directly define methods/class_eval/mixins
                // to `model_macros` so its refusal rules remain authoritative.
                if !super::model_macros::has_definition(&m.body) {
                    all_eligible.insert(m.name.clone());
                }
            }
        }
        for (_, m) in &model_own_class_defs {
            all_table.insert(m.name.clone(), m.clone());
        }
        for (name, def) in &hooks {
            all_table.entry(name.clone()).or_insert_with(|| def.clone());
        }
        let all_macros: HashSet<Symbol> = all_table
            .keys()
            .filter(|name| {
                (hooks.contains_key(*name) && !ancestor_own_names.contains(*name))
                    || (all_eligible.contains(*name)
                        && (reaches_definition(name, &all_table, 0) || reaches_class_body_effect(name, &all_table, 0)))
            })
            .cloned()
            .collect();
        if all_macros.is_empty() {
            continue;
        }
        let constants = literal_constants(app, &ancestors);
        let constant_owners = literal_constant_owners(app, &ancestors);
        let model = &app.models[model_index];
        // Class methods defined inside conditional/nested expressions in the model
        // body cannot have their availability established statically at call sites.
        let mut conditional_own_methods: HashSet<Symbol> = HashSet::default();
        let mut nested: HashSet<Symbol> = HashSet::default();
        for item in &model.body {
            let ModelBodyItem::Unknown { expr, .. } = item else { continue };
            let root = match &*expr.node {
                ExprNode::Send { method, .. } => Some(method),
                _ => None,
            };
            let mut first = true;
            visit(expr, &mut |e| {
                if let Some(def) = e.nested_def()
                    && def.receiver == MethodReceiver::Class
                {
                    conditional_own_methods.insert(def.name.clone());
                }
                if let ExprNode::Send { recv, method, .. } = &*e.node
                    && all_macros.contains(method)
                    && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
                    && !(first && root == Some(method))
                {
                    nested.insert(method.clone());
                }
                first = false;
            });
        }
        let own: HashSet<(Symbol, MethodReceiver)> = model.methods().map(|m| (m.name.clone(), m.receiver)).collect();
        let prefix = slot_prefix(model.name.0.as_str());
        let mut counter = 0usize;
        let mut defined: HashSet<(Symbol, MethodReceiver)> = HashSet::default();
        let mut reserved: Option<HashSet<Symbol>> = None;
        let mut expansions: HashMap<usize, Vec<ModelBodyItem>> = HashMap::default();
        let mut defaults: indexmap::IndexMap<Symbol, Expr> = indexmap::IndexMap::new();
        let mut refused: Vec<usize> = Vec::new();
        let mut extended: HashSet<ClassId> = HashSet::default();
        let mut included: Vec<String> = app.load_hook_class_macros.iter().map(|id| id.0.as_str().to_string()).collect();
        for id in ancestors.iter().chain(std::iter::once(&model.name)) {
            for item in app.models.iter().filter(|m| &m.name == id).flat_map(|m| m.body.iter()) {
                if let ModelBodyItem::Unknown { expr, .. } = item
                    && let ExprNode::Send { recv: None, method, args, .. } = &*expr.node
                    && method.as_str() == "include"
                {
                    included.extend(args.iter().filter_map(|a| match &*a.node {
                        ExprNode::Const { path } => Some(path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::")),
                        _ => None,
                    }));
                }
            }
            for lc in app.library_classes.iter().filter(|lc| &lc.name == id) {
                included.extend(lc.includes().map(|i| i.0.as_str().trim_start_matches("::").to_string()));
            }
        }
        // Track included/prepended concern origins per source file as we walk
        // `model.body` in source order so concern macros and model-owned helper
        // overrides apply only after their declarations in the same file.
        let mut included_concerns_by_file: HashMap<crate::span::FileId, HashSet<ClassId>> = HashMap::default();
        let resolve_concern_id = |path: &[Symbol]| -> ClassId {
            let raw = path
                .iter()
                .map(|s| s.as_str())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("::");
            if !path.first().is_some_and(|s| s.as_str().is_empty()) {
                let mut ns = model_name.0.as_str();
                while let Some((head, _)) = ns.rsplit_once("::") {
                    let candidate = ClassId(Symbol::from(format!("{head}::{raw}")));
                    if app.library_classes.iter().any(|c| c.name == candidate) {
                        return candidate;
                    }
                    ns = head;
                }
            }
            ClassId(Symbol::from(raw))
        };
        for (index, item) in model.body.iter().enumerate() {
            let ModelBodyItem::Unknown { expr, .. } = item else { continue };
            let ExprNode::Send { recv, method, args, block, .. } = &*expr.node else { continue };
            if recv.is_none() && matches!(method.as_str(), "include" | "prepend") && block.is_none() {
                let file_concerns = included_concerns_by_file.entry(expr.span.file).or_default();
                for arg in args {
                    if let ExprNode::Const { path } = &*arg.node {
                        let cid = resolve_concern_id(path);
                        super::model_macros::include_closure(app, cid, file_concerns);
                    }
                }
            }
            if !all_macros.contains(method) || recv.as_ref().is_some_and(|r| !matches!(&*r.node, ExprNode::SelfRef)) {
                continue;
            }
            // Build position-specific dispatch table for this call site.
            let call_file = expr.span.file;
            let mut call_table = ancestor_table.clone();
            let mut call_eligible: HashSet<Symbol> = ancestor_table.keys().cloned().collect();
            let mut call_own_names = ancestor_own_names.clone();
            let mut live_own: HashSet<Symbol> = HashSet::default();
            let mut call_ambiguous: HashSet<Symbol> = conditional_own_methods.clone();
            let file_concerns = included_concerns_by_file.get(&call_file);
            if let Some(concerns) = file_concerns {
                for origin in concerns {
                    if let Some(methods) = spliced_by_origin.get(origin) {
                        for m in methods {
                            call_table.insert(m.name.clone(), m.clone());
                            if !super::model_macros::has_definition(&m.body) {
                                call_eligible.insert(m.name.clone());
                            }
                        }
                    }
                }
            }
            for (def_idx, m) in &model_own_class_defs {
                if m.name_span.file == call_file {
                    if *def_idx < index {
                        call_table.insert(m.name.clone(), m.clone());
                        call_own_names.insert(m.name.clone());
                        live_own.insert(m.name.clone());
                        call_eligible.remove(&m.name);
                    }
                } else {
                    // Defined in another reopening file whose load order relative
                    // to `call_file` is unknown.
                    call_ambiguous.insert(m.name.clone());
                }
            }
            // If an included concern defines a class method that was not spliced onto
            // the model because a later `def self.foo` on the model took the name,
            // calling `foo` before the model's `def self.foo` cannot safely reuse the
            // ancestor/model version — diagnose it if the macro dispatches to `foo`.
            if let Some(concerns) = file_concerns {
                for origin in concerns {
                    if let Some(lc) = app.library_classes.iter().find(|c| &c.name == origin) {
                        for cm in lc.methods().filter(|m| m.receiver == MethodReceiver::Class) {
                            if !spliced_origins.contains_key(&cm.name) && !live_own.contains(&cm.name) {
                                call_ambiguous.insert(cm.name.clone());
                            }
                        }
                    }
                }
            }
            for (name, def) in &hooks {
                call_table.entry(name.clone()).or_insert_with(|| def.clone());
            }
            let is_live_macro = (hooks.contains_key(method) && !call_own_names.contains(method))
                || (call_eligible.contains(method)
                    && (reaches_definition(method, &call_table, 0)
                        || reaches_class_body_effect(method, &call_table, 0)
                        || call_ambiguous.contains(method)));
            if !is_live_macro {
                continue;
            }
            let redefined = call_table.contains_key(&Symbol::from("define_method"))
                || call_table.contains_key(&Symbol::from("define_singleton_method"));
            let mut run = Run { table: &call_table, ambiguous_methods: &call_ambiguous, constants: &constants, constant_owners: &constant_owners, frozen: &frozen, cvar_readers: &cvar_readers, included: included.clone(), module_methods: &module_methods, extended: HashMap::default(), evaluated: Vec::new(), known: &known, scope: None, prefix: &prefix, counter, out: Vec::new(), replayed: HashSet::default(), class_attrs: HashMap::default(), unset_cattrs: HashMap::default(), methods: Vec::new(), defined_after: HashMap::default(), replaced: Vec::new(), aliases: Vec::new(), strings: HashMap::default(), lambdas: HashMap::default(), owner: model.name.0.clone(), sources, instance_methods: None, on_model: true, cvars: HashMap::default(), class_instance_methods: &class_instance_methods, target: None, foreign: Vec::new(), class_defined: HashSet::default(), instance_defined: HashSet::default(), class_side_known: false, framework_side: None, block_given: false, on_singleton: false, pending_classes: HashMap::default(), made_classes: Vec::new(), deferred_captures: Vec::new() };
            let result = if block.as_ref().is_some_and(|b| !matches!(&*b.node, ExprNode::Lambda { .. })) {
                Err("it is passed a block other than a literal one".to_string())
            } else if redefined {
                Err("the class redefines `define_method`".to_string())
            } else if nested.contains(method) {
                Err("it is also called where the class body may not run it".to_string())
            } else if !call_syntax_kept(expr, sources) {
                Err("its arguments use a splat or a block argument".to_string())
            } else {
                run.call(method, args, block.as_ref(), &HashMap::default(), 0)
            }
            .and_then(|()| {
                // Not carried on a model: what the expansion defines on another class has no place in the model's body.
                if !run.foreign.is_empty() {
                    return Err("it defines methods on another class".to_string());
                }
                if !run.made_classes.is_empty() || !run.pending_classes.is_empty() {
                    return Err("it makes a class".to_string());
                }
                // Nor is a definition a later one replaced, or one of a String, which goes in after the rest.
                if let Some((_, m)) = run.replaced.first() {
                    return Err(format!("`{}` is defined twice", m.name.as_str()));
                }
                let mut named: HashSet<(Symbol, MethodReceiver)> = run.methods.iter().map(|m| (m.name.clone(), m.receiver)).collect();
                for code in &run.evaluated {
                    for item in replay_text(code, &model.name, &mut indexmap::IndexMap::new()).unwrap_or_default() {
                        if let ModelBodyItem::Method { method: m, .. } = item && !named.insert((m.name.clone(), m.receiver)) {
                            return Err(format!("`{}` is defined twice", m.name.as_str()));
                        }
                    }
                }
                for m in &run.methods {
                    let key = (m.name.clone(), m.receiver);
                    if own.contains(&key) || !defined.insert(key) {
                        return Err(format!("`{}` is defined twice", m.name.as_str()));
                    }
                    if m.receiver == MethodReceiver::Instance && reserved.get_or_insert_with(|| synthesized_names(app, model_index)).contains(&m.name) {
                        return Err(format!("`{}` is also a method the model's associations or declarations define", m.name.as_str()));
                    }
                }
                Ok(())
            });
            match result {
                Ok(()) => {
                    counter = run.counter;
                    let mut items: Vec<ModelBodyItem> = Vec::new();
                    // Not left to the hook: Rails extends every model with the module, so the macro's class-side readers answer here too.
                    if !call_own_names.contains(method)
                        && let Some(module) = extended_from.get(method)
                        && extended.insert(module.clone())
                    {
                        let path = std::iter::once(Symbol::from("")).chain(module.0.as_str().split("::").map(Symbol::from)).collect();
                        let extend = Expr::new(expr.span, ExprNode::Send {
                            recv: None,
                            method: Symbol::from("extend"),
                            args: vec![Expr::new(expr.span, ExprNode::Const { path })],
                            block: None,
                            parenthesized: false,
                        });
                        items.extend(replay(&extend, &model.name, &mut defaults));
                    }
                    let method_item = |method| ModelBodyItem::Method { method, leading_comments: Vec::new(), leading_blank_line: false };
                    // Each where the run defined it, among the statements.
                    let mut methods: Vec<(usize, MethodDef)> = std::mem::take(&mut run.methods).into_iter().map(|m| (run.ran_before(&m), m)).collect();
                    methods.sort_by_key(|(before, _)| *before);
                    let mut methods = methods.into_iter().peekable();
                    // The call's own arguments, which Ruby evaluates ahead of all it runs.
                    let mut arguments = items.len();
                    for (index, mut statement) in run.out.into_iter().enumerate() {
                        while let Some((_, method)) = methods.next_if(|(before, _)| *before <= index) {
                            items.push(method_item(method));
                        }
                        if run.replayed.contains(&index) {
                            items.extend(replay(&statement, &model.name, &mut defaults));
                        } else {
                            // At the call, not the gem's line: the model's body orders its statements by offset.
                            if let ExprNode::Assign { target: LValue::Const { .. }, value } = &mut *statement.node {
                                if !place_captured(value, expr.span, index) {
                                    items.insert(arguments, ModelBodyItem::Unknown { expr: statement, leading_comments: Vec::new(), leading_blank_line: false });
                                    arguments += 1;
                                    continue;
                                }
                            } else {
                                place(&mut statement, expr.span, index);
                            }
                            items.push(ModelBodyItem::Unknown { expr: statement, leading_comments: Vec::new(), leading_blank_line: false });
                        }
                    }
                    items.extend(methods.map(|(_, method)| method_item(method)));
                    for code in &run.evaluated {
                        items.extend(replay_source(code, &model.name, &mut defaults));
                    }
                    items.extend(run.aliases.into_iter().map(|(new, old, span)| ModelBodyItem::Alias { new, old, leading_comments: Vec::new(), leading_blank_line: false, span }));
                    expansions.insert(index, items);
                    model_expanded.insert(method.clone());
                }
                Err(why) => {
                    refused.push(index);
                    super::prism::push(crate::diagnostic::Diagnostic::unsupported(
                        expr.span,
                        None,
                        "class macro",
                        if reaches_definition(method, &call_table, 0) {
                            format!("`{}` defines methods this call does not expand ({why}), so they are missing", method.as_str())
                        } else {
                            format!("`{}` declares on the class what this call does not expand ({why}), so its effect is missing", method.as_str())
                        },
                    ));
                }
            }
        }
        for index in refused {
            if let ModelBodyItem::Unknown { expr, .. } = &app.models[model_index].body[index] {
                let span = expr.span;
                app.models[model_index].refused_class_macros.push(span);
            }
        }
        if expansions.is_empty() {
            continue;
        }
        let model = &mut app.models[model_index];
        model.class_attr_defaults.extend(defaults);
        let mut body = Vec::with_capacity(model.body.len());
        for (index, item) in std::mem::take(&mut model.body).into_iter().enumerate() {
            match expansions.remove(&index) {
                Some(items) => body.extend(items),
                None => body.push(item),
            }
        }
        model.body = body;
    }
    // A plain class's body call to its own (or an ancestor's) `def self.` macro
    // runs as the class loads, as a model's does (#1281). Replayed instead, a
    // `define_method` with a computed name is one the Spinel target refuses.
    // Only a run that just defines methods expands; a call that can't is
    // reported once, here, and not replayed.
    let mut expanded_total: HashMap<Symbol, usize> = HashMap::default();
    let mut failed_total: HashSet<Symbol> = HashSet::default();
    let mut module_macros: HashSet<(String, Symbol)> = HashSet::default();
    let mut foreign_added: Vec<(String, MethodDef)> = Vec::new();
    let mut made_added: Vec<LibraryClass> = Vec::new();
    let mut foreign_defined: HashSet<(String, Symbol)> = HashSet::default();
    for lc_index in 0..app.library_classes.len() {
        let lc = &app.library_classes[lc_index];
        if lc.is_module || lc.origin.is_some() || !lc.has_calls() {
            continue;
        }
        let mut lineage = vec![lc.name.clone()];
        lineage.extend(ancestors(&named, &parents, &lc.name));
        let mut table = class_method_table(app, &named, &lineage);
        let mut from_module: HashSet<Symbol> = HashSet::default();
        // `extend Option` in the class body: the module's methods answer on the class side (doorkeeper's `option`).
        for id in &lineage {
            for owner in app.library_classes.iter().filter(|c| &c.name == id) {
                for module in extended_modules(owner, &module_methods) {
                    for m in &module_methods[&module] {
                        if !table.contains_key(&m.name) {
                            table.insert(m.name.clone(), m.clone());
                            from_module.insert(m.name.clone());
                            module_macros.insert((module.clone(), m.name.clone()));
                        }
                    }
                }
            }
        }
        let macros: HashSet<Symbol> = table.keys().filter(|name| reaches_definition(name, &table, 0)).cloned().collect();
        if macros.is_empty() {
            continue;
        }
        let constants = literal_constants(app, &lineage);
        let constant_owners = literal_constant_owners(app, &lineage);
        // The subclass's last: Ruby's class variables are shared down the hierarchy, and its body runs after its ancestors'.
        let cvars: HashMap<Symbol, Expr> = lineage
            .iter()
            .rev()
            .flat_map(|id| app.library_classes.iter().filter(move |c| &c.name == id))
            .flat_map(|c| c.ran.variables())
            .filter_map(|init| match &*init.node {
                ExprNode::Assign { target: LValue::Var { name, .. }, value }
                    if name.as_str().starts_with("@@") && matches!(&*value.node, ExprNode::Const { .. }) =>
                {
                    Some((name.clone(), value.clone()))
                }
                _ => None,
            })
            .collect();
        let redefined = table.contains_key(&Symbol::from("define_method")) || table.contains_key(&Symbol::from("define_singleton_method"));
        let own: HashSet<(Symbol, MethodReceiver)> = lc.methods().map(|m| (m.name.clone(), m.receiver)).collect();
        // The class's own class methods that define nothing (OmniAuth's `KeyStore.override_logging`): a call of one runs
        // as the class loads, where one that defines methods and cannot expand is reported.
        let own_plain: HashSet<Symbol> = lc
            .methods()
            .filter(|m| m.receiver == MethodReceiver::Class && !defines_methods(&m.body))
            .map(|m| m.name.clone())
            .collect();
        let prefix = slot_prefix(lc.name.0.as_str());
        let included: Vec<String> = lineage
            .iter()
            .flat_map(|id| app.library_classes.iter().filter(move |c| &c.name == id))
            .flat_map(|c| c.includes().map(|i| i.0.as_str().trim_start_matches("::").to_string()))
            .collect();
        // Not answered past a parent this program does not define: its methods are not known here.
        let known_root = lineage.last().is_none_or(|top| {
            app.library_classes.iter().filter(|c| &c.name == top).all(|c| {
                c.parent.as_ref().is_none_or(|p| app.library_classes.iter().any(|o| &o.name == p) || app.models.iter().any(|m| &m.name == p))
            })
        });
        // Every opening of it, not any: a namespace-only `module Hooky; end` says nothing of the opening with the hook.
        let plain_program_module = |full: &str| {
            let mut openings = app.library_classes.iter().filter(|m| m.is_module && m.name.0.as_str() == full).peekable();
            openings.peek().is_some() && openings.all(|m| {
                !m.methods().any(|d| d.receiver == MethodReceiver::Class && d.name.as_str() == "included")
                    && !m.calls().any(|call| matches!(&*call.node, ExprNode::Send { method, .. } if matches!(method.as_str(), "class_methods" | "included" | "extend")))
                    && !app.library_classes.iter().any(|o| o.name.0.as_str() == format!("{full}::ClassMethods"))
            })
        };
        // The class side is known only where every `extend` names a module of the program's, and no included module may
        // add class methods (a hook, a `ClassMethods`, a Concern's `class_methods`): `respond_to?` of another name is false.
        // Nor past a model, whose class side is Rails' as well as the program's.
        let class_side_known = known_root
            && !lineage.iter().any(|id| app.models.iter().any(|m| &m.name == id))
            && lineage.iter().flat_map(|id| app.library_classes.iter().filter(move |c| &c.name == id)).all(|c| {
                extended_modules(c, &module_methods).len() == extend_candidates(c).len()
                    && c.includes().all(|inc| plain_program_module(inc.0.as_str().trim_start_matches("::")))
            });
        // The class side known as well where an `extend` or `include` names a Rails module of `FRAMEWORK_CLASS_SIDE`
        // instead of one of the program's: what such a module adds is listed there.
        let framework_side: Option<HashSet<Symbol>> = (known_root && !lineage.iter().any(|id| app.models.iter().any(|m| &m.name == id)))
            .then(|| {
                let mut names: HashSet<Symbol> = HashSet::default();
                for c in lineage.iter().flat_map(|id| app.library_classes.iter().filter(move |c| &c.name == id)) {
                    for (candidates, top) in extend_candidates(c) {
                        if candidates.iter().any(|candidate| module_methods.contains_key(candidate)) {
                            continue;
                        }
                        names.extend(framework_class_side(&candidates[top], false)?.iter().map(|n| Symbol::from(*n)));
                    }
                    for inc in c.includes() {
                        let full = inc.0.as_str().trim_start_matches("::");
                        if let Some(methods) = framework_class_side(full, true) {
                            names.extend(methods.iter().map(|n| Symbol::from(*n)));
                        } else if !plain_program_module(full) {
                            names.extend(hook_extensions(app, &module_methods, full)?);
                        }
                    }
                }
                Some(names)
            })
            .flatten();
        // Not a private one: `method_defined?` answers public and protected methods only.
        let instance_methods: Option<HashSet<Symbol>> = known_root.then(|| {
            lineage
                .iter()
                .flat_map(|id| app.library_classes.iter().filter(move |c| &c.name == id))
                .flat_map(|c| c.methods())
                .chain(included.iter().flat_map(|full| module_methods.get(full).into_iter().flatten()))
                .filter(|m| m.receiver == MethodReceiver::Instance && m.visibility != MethodVisibility::Private)
                .map(|m| m.name.clone())
                .collect()
        });
        let mut counter = 0usize;
        let mut defined: HashSet<(Symbol, MethodReceiver)> = HashSet::default();
        let mut consumed: HashSet<usize> = HashSet::default();
        let mut expanded: HashMap<Symbol, usize> = HashMap::default();
        let mut failed: HashSet<Symbol> = HashSet::default();
        // By the call's index: what it ran on the class, in order.
        let mut ran_at: HashMap<usize, Vec<BodyItem>> = HashMap::default();
        for (index, expr) in lc.calls().enumerate() {
            let mut made: Vec<LibraryClass> = Vec::new();
            let ExprNode::Send { recv, method, args, block, .. } = &*expr.node else { continue };
            if !macros.contains(method) || recv.as_ref().is_some_and(|r| !matches!(&*r.node, ExprNode::SelfRef)) {
                continue;
            }
            let empty_ambiguous = HashSet::default();
            let mut run = Run { table: &table, ambiguous_methods: &empty_ambiguous, constants: &constants, constant_owners: &constant_owners, frozen: &frozen, cvar_readers: &cvar_readers, included: included.clone(), module_methods: &module_methods, extended: HashMap::default(), evaluated: Vec::new(), known: &known, scope: None, prefix: &prefix, counter, out: Vec::new(), replayed: HashSet::default(), class_attrs: HashMap::default(), unset_cattrs: HashMap::default(), methods: Vec::new(), defined_after: HashMap::default(), replaced: Vec::new(), aliases: Vec::new(), strings: HashMap::default(), lambdas: HashMap::default(), owner: lc.name.0.clone(), sources, instance_methods: instance_methods.as_ref(), on_model: false, cvars: cvars.clone(), class_instance_methods: &class_instance_methods, target: None, foreign: Vec::new(), class_defined: defined.iter().filter(|(_, r)| *r == MethodReceiver::Class).map(|(n, _)| n.clone()).collect(), instance_defined: ran_at.values().flatten().filter_map(BodyItem::method).filter(|m| m.receiver == MethodReceiver::Instance && m.visibility != MethodVisibility::Private).map(|m| m.name.clone()).collect(), class_side_known, framework_side: framework_side.as_ref(), block_given: false, on_singleton: false, pending_classes: HashMap::default(), made_classes: Vec::new(), deferred_captures: Vec::new() };
            let result = if block.as_ref().is_some_and(|b| !matches!(&*b.node, ExprNode::Lambda { .. })) {
                Err("it is passed a block other than a literal one".to_string())
            } else if redefined {
                Err("the class redefines `define_method`".to_string())
            } else if !call_syntax_kept(expr, sources) {
                Err("its arguments use a splat or a block argument".to_string())
            } else {
                run.call(method, args, block.as_ref(), &HashMap::default(), 0)
            }
            .and_then(|()| {
                // `attr_accessor name` with the name the call gave: the reader and writer it defines, the class's own.
                let mut accessors: Vec<(usize, MethodDef)> = Vec::new();
                let mut declares: HashSet<usize> = HashSet::default();
                for (index, st) in run.out.iter().enumerate() {
                    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*st.node else { continue };
                    let (reader, writer) = match method.as_str() {
                        "attr_reader" => (true, false),
                        "attr_writer" => (false, true),
                        "attr_accessor" => (true, true),
                        _ => continue,
                    };
                    // Not a name Ruby refuses (`attr_reader :ok?` raises NameError): that one stays, reported.
                    let names: Option<Vec<Symbol>> = args
                        .iter()
                        .map(|a| match &*a.node {
                            ExprNode::Lit { value: Literal::Sym { value } } if ivar_ident(value.as_str()) => Some(value.clone()),
                            _ => None,
                        })
                        .collect();
                    let Some(names) = names else { continue };
                    for name in &names {
                        if reader {
                            accessors.push((index, MethodDef { name_span: st.span, ..super::library_class::synth_attr_reader(&lc.name, name, MethodReceiver::Instance) }));
                        }
                        if writer {
                            accessors.push((index, MethodDef { name_span: st.span, ..super::library_class::synth_attr_writer(&lc.name, name, MethodReceiver::Instance) }));
                        }
                    }
                    declares.insert(index);
                }
                // A value the defined bodies capture is the class's constant (`precedence BASE` -> `ROUNDHOUSE_MACRO_…_1 = BASE`).
                let slots: Vec<(Symbol, Expr)> = run
                    .out
                    .iter()
                    .enumerate()
                    .filter_map(|(index, st)| match &*st.node {
                        ExprNode::Assign { target: LValue::Const { path }, value } if path.len() == 1 && path[0].as_str().starts_with(prefix.as_str()) => {
                            let mut value = value.clone();
                            place_captured(&mut value, expr.span, index);
                            Some((path[0].clone(), value))
                        }
                        _ => None,
                    })
                    .collect();
                // A write to the class's own state runs in its body where the call stood; anything else a model's expansion
                // places in its body is not a plain class's to carry.
                // So is a write through the class's own attribute writer (`self.dirty = true` of active_hash's
                // `mark_dirty`) or to its own instance variable (`@records = nil`): the macro runs it on the class,
                // where the call stood.
                let own_attribute_write = |st: &Expr| {
                    matches!(&*st.node, ExprNode::Assign { target: LValue::Attr { recv, .. }, .. } if matches!(&*recv.node, ExprNode::SelfRef))
                        || matches!(&*st.node, ExprNode::Assign { target: LValue::Ivar { .. }, .. })
                        || matches!(&*st.node, ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                            if matches!(&*r.node, ExprNode::SelfRef) && method.as_str().ends_with('=') && args.len() == 1)
                };
                // An `@x = v` write is the class's initializer, which the body writes ahead of the calls at the same
                // place: only where nothing but attribute writes ran before it, so it keeps the order the macro ran it in
                // (`@records = nil` ahead of the `insert`s that fill it).
                let is_ivar_write = |st: &Expr| matches!(&*st.node, ExprNode::Assign { target: LValue::Ivar { .. }, .. });
                let mut ivar_writes: Vec<Expr> = Vec::new();
                let mut replays: Vec<Expr> = Vec::new();
                for (index, st) in run.out.iter().enumerate().filter(|(index, _)| !declares.contains(index)).filter(|(_, st)| st.decisions & crate::expr::REPLAYED_CLASS_BODY != 0 || own_attribute_write(st)) {
                    if is_ivar_write(st) {
                        // Nor after a setter the program writes itself: its body may read the variable.
                        let user_setter = |st: &Expr| match &*st.node {
                            ExprNode::Assign { target: LValue::Attr { name, .. }, .. } => run.method_def(&Symbol::from(format!("{}=", name.as_str()))).is_some(),
                            ExprNode::Send { method, .. } => run.method_def(method).is_some(),
                            _ => false,
                        };
                        if replays.iter().any(|before| !own_attribute_write(before) || is_ivar_write(before) || user_setter(before)) {
                            return Err("it writes the class's instance variable after a call that may read it".to_string());
                        }
                    }
                    let mut st = st.clone();
                    place(&mut st, expr.span, index);
                    if is_ivar_write(&st) { ivar_writes.push(st) } else { replays.push(st) }
                }
                let attribute_writes = run.out.iter().filter(|st| own_attribute_write(st)).count();
                if slots.len() + replays.len() + ivar_writes.len() + declares.len() != run.out.len()
                    || !run.aliases.is_empty()
                    || !run.extended.is_empty()
                    || (!run.class_attrs.is_empty() && attribute_writes == 0)
                {
                    return Err("it does more than define methods".to_string());
                }
                if !run.pending_classes.is_empty() {
                    return Err("it makes a class it does not name".to_string());
                }
                for (name, base, body) in std::mem::take(&mut run.made_classes) {
                    // Not another block the macro wrote: only the call's own is read back from the call's source.
                    if body.is_some() && body.as_ref() != block.as_ref() {
                        return Err("it makes a class from a block other than the call's".to_string());
                    }
                    made.push(made_class(&lc.name, &name, &base, body.is_some(), expr.span, sources)?);
                }
                // Not ordered against the run's `define_method`s: one of the same name is refused below as defined twice.
                // Against the class's own `def` of the name, the later in its body wins, as Ruby has it.
                let mut replacing: HashSet<(Symbol, MethodReceiver)> = HashSet::default();
                for (index, m) in accessors {
                    let own_at = lc.methods().find(|d| d.name == m.name && d.receiver == m.receiver).map(|d| d.name_span).filter(|at| at.file == expr.span.file);
                    if let Some(at) = own_at {
                        if at.start >= expr.span.end {
                            continue;
                        }
                        replacing.insert((m.name.clone(), m.receiver));
                    }
                    run.defined_after.insert((m.name.clone(), m.receiver), index);
                    run.methods.push(m);
                }
                for m in &run.methods {
                    let key = (m.name.clone(), m.receiver);
                    if (own.contains(&key) && !replacing.contains(&key)) || !defined.insert(key) {
                        return Err(format!("`{}` is defined twice", m.name.as_str()));
                    }
                }
                for (target, m) in &run.foreign {
                    let theirs = class_instance_methods.get(target).is_some_and(|ms| ms.contains(&m.name));
                    if theirs || !foreign_defined.insert((target.clone(), m.name.clone())) {
                        return Err(format!("`{target}#{}` is defined twice", m.name.as_str()));
                    }
                }
                // Statements and methods in the order the run came to them, after the call's own arguments.
                let ran_as = |e: &Expr| e.cold().macro_step.map_or(0, |step| step.index as usize);
                let constants = slots.into_iter().map(|slot| (ran_as(&slot.1), BodyItem::Constant(slot)));
                let held = constants.chain(replays.into_iter().map(|call| (ran_as(&call), BodyItem::Call(call))));
                let writes = ivar_writes.into_iter().map(|e| (ran_as(&e), BodyItem::Variable(e)));
                let statements = held.chain(writes);
                let step = |before: usize| crate::expr::MacroStep { at: call_end(expr.span), index: before as u32 };
                let replaced = std::mem::take(&mut run.replaced).into_iter().enumerate().map(|(number, (i, mut m))| {
                    m.hide_replaced(number);
                    (i, m)
                });
                let methods = replaced.chain(std::mem::take(&mut run.methods).into_iter().map(|m| (run.ran_before(&m), m)));
                let methods = methods.map(|(i, m)| (i, BodyItem::Method(Box::new(m), Some(step(i)))));
                let mut ran: Vec<(usize, BodyItem)> = statements.chain(methods).collect();
                ran.sort_by_key(|(index, _)| *index);
                let ran = ran.into_iter().map(|(_, item)| item).collect();
                ran_at.insert(index, ran);
                Ok(())
            });
            consumed.insert(index);
            match result {
                Ok(()) => {
                    counter = run.counter;
                    foreign_added.extend(run.foreign);
                    made_added.extend(made);
                    *expanded.entry(method.clone()).or_default() += 1;
                }
                // An extended module's method the call reaches is left to the replay it had before: `extend` and the calls after it run as the class loads.
                // So is the class's own that defines nothing (OmniAuth's `KeyStore.override_logging`, which `require`s), which Ruby runs as the class loads.
                // And the class's own that runs a load-time call the expansion cannot (`require`): Ruby runs it, as the replay does.
                Err(why) if from_module.contains(method)
                    || own_plain.contains(method)
                    || (own.contains(&(method.clone(), MethodReceiver::Class)) && why.as_str() == "it calls `require`")
                    || super::gem_hooks::macro_written_by_hook(&lineage, method.as_str()) =>
                {
                    consumed.remove(&index);
                    failed.insert(method.clone());
                }
                Err(why) => {
                    failed.insert(method.clone());
                    super::prism::push(crate::diagnostic::Diagnostic::unsupported(
                        expr.span,
                        None,
                        "class macro",
                        format!("`{}` defines methods this call does not expand ({why}), so they are missing", method.as_str()),
                    ));
                }
            }
        }
        for (name, calls) in &expanded {
            *expanded_total.entry(name.clone()).or_default() += calls;
        }
        failed_total.extend(failed.iter().cloned());
        if consumed.is_empty() {
            continue;
        }
        // The class's own macro goes too once every mention of it is a call that expanded: its body
        // (`define_method(meth, …)` over a name known only when it runs) is what a target refuses.
        let spent: HashSet<Symbol> = expanded
            .iter()
            .filter(|(name, calls)| !failed.contains(*name) && mention_counts.count(name.as_str()) == **calls)
            .map(|(name, _)| name.clone())
            .collect();
        let lc = &mut app.library_classes[lc_index];
        // A method the expansion added over the class's own `def` (an accessor written after it) replaces it.
        let made: HashSet<(Symbol, MethodReceiver)> = ran_at.values().flatten().filter_map(BodyItem::method).map(|m| (m.name.clone(), m.receiver)).collect();
        lc.retain_methods(|m| !(m.receiver == MethodReceiver::Class && spent.contains(&m.name)) && !made.contains(&(m.name.clone(), m.receiver)));
        // A call taken in is replaced by what it ran, or goes.
        for index in consumed {
            ran_at.entry(index).or_default();
        }
        lc.ran.replace_calls(ran_at);
    }
    app.library_classes.extend(made_added);
    // On the class itself: the first declaration of it, where its own methods are.
    for (target, method) in foreign_added {
        if let Some(lc) = app.library_classes.iter_mut().find(|lc| lc.name.0.as_str() == target) {
            lc.add_method(method);
        }
    }
    // So does an ancestor's (`class Phrases < RuleBase; rule(:word) { … }`), once every call anywhere expanded.
    // Counted on the IR, not the text: a comment that says "precedence" is no call, and neither is an
    // instance method's own receiverless `precedence`. What is left is a call by name the expansion did
    // not consume — `Base.precedence(…)`, a class method's `precedence(…)`, or `:precedence` handed to `send`.
    // A receiver counts when it is a class that has the macro (it or an ancestor defines it), not `Rails.root`.
    // Not a class whose class method of the name defines nothing: another method that shares it (OmniAuth's
    // `Strategy::ClassMethods#default_options`, a reader, beside rack-protection's `Base.default_options` macro).
    let defines = defines_methods;
    let owners = |name: &Symbol| -> HashSet<String> {
        let defining: Vec<&ClassId> = app
            .library_classes
            .iter()
            .filter(|lc| lc.methods().any(|m| m.receiver == MethodReceiver::Class && &m.name == name && defines(&m.body)))
            .map(|lc| &lc.name)
            .collect();
        app.library_classes
            .iter()
            .filter(|lc| ancestors(&named, &parents, &lc.name).iter().chain(std::iter::once(&lc.name)).any(|a| defining.contains(&a)))
            .map(|lc| lc.name.0.as_str().to_string())
            .collect()
    };
    // The mentions of every candidate name, in one walk: `names` maps each name to the classes that
    // own it as a macro, and `counts` takes one per mention (a name's own arm only, as its own walk did).
    fn class_side_mentions(e: &Expr, names: &HashMap<&Symbol, HashSet<String>>, class_body: bool, counts: &mut HashMap<Symbol, usize>) {
        let on_owner = |recv: Option<&Expr>, owners: &HashSet<String>| match recv.map(|r| &*r.node) {
            Some(ExprNode::Const { path }) => {
                let full = path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("::");
                owners.iter().any(|o| o == &full || o.ends_with(&format!("::{full}"))) as usize
            }
            Some(ExprNode::SelfRef) | None => class_body as usize,
            _ => 0,
        };
        let mut mention = |name: &Symbol, recv: Option<&Expr>| {
            if let Some(owners) = names.get(name) {
                let n = on_owner(recv, owners);
                if n > 0 {
                    *counts.entry(name.clone()).or_default() += n;
                }
            }
        };
        match &*e.node {
            // `send(:root)`, `method(:root)`: a call by a name held as a Symbol, on the macro's owner.
            ExprNode::Send { recv, method, args, .. } => {
                mention(method, recv.as_ref());
                if matches!(method.as_str(), "send" | "public_send" | "__send__" | "method" | "public_method" | "respond_to?")
                    && let Some(ExprNode::Lit { value: Literal::Sym { value } }) = args.first().map(|a| &*a.node)
                    && value != method
                {
                    mention(value, recv.as_ref());
                }
            }
            // `&method(:level)`: ingest's bound-method reference.
            ExprNode::MethodRef { recv, name: referenced } => mention(referenced, recv.as_ref()),
            _ => {}
        }
        e.node.for_each_child(&mut |c| class_side_mentions(c, names, class_body, counts));
    }
    let candidates: Vec<&Symbol> = expanded_total.keys().filter(|name| !failed_total.contains(*name)).collect();
    let spent: HashSet<Symbol> = if candidates.is_empty() {
        HashSet::default()
    } else {
        let names: HashMap<&Symbol, HashSet<String>> = candidates.iter().map(|&name| (name, owners(name))).collect();
        let mut everywhere: HashMap<Symbol, usize> = HashMap::default();
        crate::lower::for_each_emit_body_ref(app, &mut |e| class_side_mentions(e, &names, false, &mut everywhere));
        // Not every call in a same-named class method: a subclass's `def self.level(v) = RuleBase.level(v)` still reaches the macro.
        let mut own: HashMap<Symbol, usize> = HashMap::default();
        let mut class_side: HashMap<Symbol, usize> = HashMap::default();
        for lc in &app.library_classes {
            let only: HashSet<String> = std::iter::once(lc.name.0.to_string()).collect();
            for m in lc.methods().filter(|m| m.receiver == MethodReceiver::Class) {
                if let Some((&name, _)) = names.get_key_value(&m.name) {
                    let mut counted = HashMap::default();
                    class_side_mentions(&m.body, &HashMap::from_iter([(name, only.clone())]), false, &mut counted);
                    *own.entry(name.clone()).or_default() += counted.get(name).copied().unwrap_or(0);
                }
                // Not a bare call in another class's class method: there `self` is that class, which owns no such macro.
                let here: HashMap<&Symbol, HashSet<String>> =
                    names.iter().filter(|(_, owners)| owners.contains(lc.name.0.as_str())).map(|(n, o)| (*n, o.clone())).collect();
                let (mut inside, mut outside) = (HashMap::default(), HashMap::default());
                class_side_mentions(&m.body, &here, true, &mut inside);
                class_side_mentions(&m.body, &here, false, &mut outside);
                for (name, n) in inside {
                    if name != m.name {
                        *class_side.entry(name.clone()).or_default() += n - outside.get(&name).copied().unwrap_or(0);
                    }
                }
            }
        }
        let count = |counts: &HashMap<Symbol, usize>, name: &Symbol| counts.get(name).copied().unwrap_or(0);
        candidates
            .into_iter()
            .filter(|name| count(&everywhere, name).saturating_sub(count(&own, name)) + count(&class_side, name) == 0)
            .cloned()
            .collect()
    };
    if !spent.is_empty() {
        // Not another class's method of the name, which defines nothing (OmniAuth's `default_options` reader).
        for lc in app.library_classes.iter_mut().filter(|lc| !lc.is_module) {
            lc.retain_methods(|m| !(m.receiver == MethodReceiver::Class && spent.contains(&m.name) && defines(&m.body)));
        }
    }
    // An extended module's macro (doorkeeper's `Option#option`), by the same IR count over the classes that extend it.
    let module_spent: Vec<(String, Symbol)> = module_macros
        .into_iter()
        .filter(|(_, name)| expanded_total.contains_key(name) && !failed_total.contains(name))
        .filter(|(module, _)| !app.library_classes.iter().any(|lc| unresolved_extends(lc, &module_methods).contains(module)))
        .filter(|(module, name)| {
            let extenders: Vec<ClassId> =
                app.library_classes.iter().filter(|lc| extended_modules(lc, &module_methods).contains(module)).map(|lc| lc.name.clone()).collect();
            let owners: HashSet<String> = app
                .library_classes
                .iter()
                .filter(|lc| ancestors(&named, &parents, &lc.name).iter().chain(std::iter::once(&lc.name)).any(|a| extenders.contains(a)))
                .map(|lc| lc.name.0.as_str().to_string())
                .collect();
            let mut left: HashMap<Symbol, usize> = HashMap::default();
            let on_owners: HashMap<&Symbol, HashSet<String>> = std::iter::once((name, owners.clone())).collect();
            crate::lower::for_each_emit_body_ref(app, &mut |e| class_side_mentions(e, &on_owners, false, &mut left));
            for lc in app.library_classes.iter().filter(|lc| owners.contains(lc.name.0.as_str())) {
                lc.calls().for_each(|e| class_side_mentions(e, &on_owners, true, &mut left));
            }
            let on_itself: HashMap<&Symbol, HashSet<String>> = std::iter::once((name, std::iter::once(module.clone()).collect())).collect();
            for lc in app.library_classes.iter().filter(|lc| lc.name.0.as_str() == module) {
                lc.methods().filter(|m| &m.name != name).for_each(|m| class_side_mentions(&m.body, &on_itself, true, &mut left));
            }
            left.is_empty()
        })
        .collect();
    for (module, name) in &module_spent {
        for lc in app.library_classes.iter_mut().filter(|lc| lc.is_module && lc.name.0.as_str() == module) {
            lc.retain_methods(|m| !(m.receiver == MethodReceiver::Instance && &m.name == name));
        }
    }
    // Not before the plain classes': one of theirs may write a method that calls the macro.
    note_spent_model_macros(app, model_expanded);
}

/// A model's macro is spent once every call of it expanded, with the class methods it alone calls to define things
/// (forem's `setting` and `define_setting`): a computed name in one is what a compiled target refuses. Any other mention
/// of the name keeps it, whatever the receiver.
fn note_spent_model_macros(app: &mut App, expanded: HashSet<Symbol>) {
    if expanded.is_empty() {
        return;
    }
    let mut table: HashMap<Symbol, MethodDef> = HashMap::default();
    for m in app.models.iter().flat_map(|model| model.methods()).filter(|m| m.receiver == MethodReceiver::Class) {
        table.insert(m.name.clone(), m.clone());
    }
    let mut spent: HashSet<Symbol> = expanded.into_iter().filter(|name| reaches_definition(name, &table, 0)).collect();
    let mut called: Vec<Symbol> = spent.iter().cloned().collect();
    while let Some(name) = called.pop() {
        visit(&table[&name].body, &mut |e| {
            if let ExprNode::Send { method, .. } = &*e.node
                && !spent.contains(method)
                && reaches_definition(method, &table, 0)
            {
                spent.insert(method.clone());
                called.push(method.clone());
            }
        });
    }
    if spent.is_empty() {
        return;
    }
    fn names(e: &Expr, of: &HashSet<Symbol>, out: &mut Vec<Symbol>) {
        visit(e, &mut |e| match &*e.node {
            ExprNode::Send { method: name, .. } | ExprNode::MethodRef { name, .. } | ExprNode::Lit { value: Literal::Sym { value: name } }
                if of.contains(name) =>
            {
                out.push(name.clone())
            }
            // Not reached by the walk: `defined?(SiteConfig.setting)` asks whether the macro is there.
            ExprNode::Defined { operand } => names(operand, of, out),
            ExprNode::Lit { value: Literal::Str { value } } => out.extend(of.iter().filter(|name| name.as_str() == value.as_str()).cloned()),
            _ => {}
        });
    }
    let of = spent.clone();
    let mut left: HashMap<Symbol, usize> = HashMap::default();
    let count = |out: Vec<Symbol>, left: &mut HashMap<Symbol, usize>| out.into_iter().for_each(|name| *left.entry(name).or_default() += 1);
    let mut mentions = Vec::new();
    crate::lower::for_each_emit_body_ref(app, &mut |e| names(e, &of, &mut mentions));
    for item in app.models.iter().flat_map(|model| &model.body) {
        if let ModelBodyItem::Unknown { expr, .. } = item {
            names(expr, &of, &mut mentions);
        }
    }
    count(mentions, &mut left);
    // Each macro's own body may name the others, and stops counting once it goes itself.
    let within: Vec<(Symbol, Vec<Symbol>)> = app
        .models
        .iter()
        .flat_map(|model| model.methods())
        .filter(|m| m.receiver == MethodReceiver::Class && of.contains(&m.name))
        .map(|m| {
            let mut out = Vec::new();
            names(&m.body, &of, &mut out);
            (m.name.clone(), out)
        })
        .collect();
    loop {
        let mut outside = left.clone();
        for name in within.iter().filter(|(owner, _)| spent.contains(owner)).flat_map(|(_, named)| named) {
            if let Some(n) = outside.get_mut(name) {
                *n = n.saturating_sub(1);
            }
        }
        let before = spent.len();
        spent.retain(|name| outside.get(name).copied().unwrap_or(0) == 0);
        if spent.len() == before {
            break;
        }
    }
    for model in &app.models {
        let own = model.methods().filter(|m| m.receiver == MethodReceiver::Class && spent.contains(&m.name) && reaches_definition(&m.name, &table, 0));
        app.spent_model_macros.extend(own.map(|m| (model.name.clone(), m.name.clone())));
    }
}

pub(crate) fn hook_macro_calls(app: &App) -> HashSet<Symbol> {
    let hooks = hook_macro_table(app);
    let mut called = HashSet::default();
    for model in &app.models {
        for item in &model.body {
            let ModelBodyItem::Unknown { expr, .. } = item else { continue };
            if let ExprNode::Send { recv, method, .. } = &*expr.node
                && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
                && hooks.contains_key(method)
            {
                called.insert(method.clone());
            }
        }
    }
    called
}

/// Not kept once expanded: analyzed on the gem's module, the macro's `has_many` and `include` are reported.
pub(crate) fn drop_expanded_hook_macros(app: &mut App, expanded: &HashSet<Symbol>, mention_counts: &Mentions<'_>) {
    if expanded.is_empty() {
        return;
    }
    // The `on_load` reopen of ActiveRecord::Base carries an included hook module's class methods too
    let origins: Vec<(ClassId, MethodReceiver)> = app
        .load_hook_class_macros
        .iter()
        .map(|id| (id.clone(), MethodReceiver::Class))
        .chain(app.load_hook_extended_macros.iter().map(|id| (id.clone(), MethodReceiver::Instance)))
        .chain(std::iter::once((ClassId(Symbol::from("ActiveRecord::Base")), MethodReceiver::Class)))
        .collect();
    let hooked = |class: &ClassId, m: &MethodDef| origins.iter().any(|(id, receiver)| id == class && *receiver == m.receiver);
    // Not kept for a caller nothing calls: ancestry's `acts_as_tree` only forwards to the expanded `has_ancestry`.
    let dead: HashSet<Symbol> = app
        .library_classes
        .iter()
        .flat_map(|c| c.methods().filter(|m| hooked(&c.name, m)))
        .filter(|m| !expanded.contains(&m.name) && !implicitly_called(m.name.as_str()) && !mention_counts.mentioned(m.name.as_str()))
        .map(|m| m.name.clone())
        .collect();
    let mut called: HashSet<Symbol> = HashSet::default();
    let mut note = |e: &Expr| {
        visit(e, &mut |x| {
            if let ExprNode::Send { method, .. } = &*x.node
                && expanded.contains(method)
            {
                called.insert(method.clone());
            }
        })
    };
    for model in &app.models {
        for item in &model.body {
            if let ModelBodyItem::Unknown { expr, .. } = item {
                note(expr);
            }
        }
        for m in model.methods() {
            note(&m.body);
        }
    }
    for class in &app.library_classes {
        for call in class.calls() {
            note(call);
        }
        for m in class.methods() {
            if !expanded.contains(&m.name) && !(hooked(&class.name, m) && dead.contains(&m.name)) {
                note(&m.body);
            }
        }
    }
    for class in app.library_classes.iter_mut() {
        let name = class.name.clone();
        class.retain_methods(|m| {
            !origins.iter().any(|(id, receiver)| id == &name && *receiver == m.receiver)
                || (!dead.contains(&m.name) && (!expanded.contains(&m.name) || called.contains(&m.name)))
        });
    }
}

/// The macros a gem's `ActiveSupport.on_load(:active_record)` gives
/// every model: an included module's class methods, an extended
/// module's instance methods, each as a class method of the model.
fn hook_macro_table(app: &App) -> HashMap<Symbol, MethodDef> {
    let mut table = HashMap::default();
    let sources = app
        .load_hook_class_macros
        .iter()
        .map(|id| (id, MethodReceiver::Class))
        .chain(app.load_hook_extended_macros.iter().map(|id| (id, MethodReceiver::Instance)));
    for (id, receiver) in sources {
        for class in app.library_classes.iter().filter(|c| &c.name == id) {
            for m in class.methods().filter(|m| m.receiver == receiver) {
                let mut def = m.clone();
                def.receiver = MethodReceiver::Class;
                table.entry(def.name.clone()).or_insert(def);
            }
        }
    }
    table
}

/// `Owner.reader` whose body reads a class variable the class body
/// initializes to a literal, and which nothing in the program writes
/// again: ancestry's `Ancestry.default_ancestry_format`. Its setter
/// exists, so a call to it anywhere (or a `class_variable_set` naming
/// the variable) keeps the reader a value known only when it runs.
fn frozen_readers(app: &App, sources: &[SourceFile], mention_counts: &Mentions<'_>) -> HashMap<(String, Symbol), Expr> {
    let mut out = HashMap::default();
    // Not computed up front: it indexes every source, and most apps have no frozen reader to ask about.
    let dead: std::cell::OnceCell<Vec<(usize, usize, usize)>> = std::cell::OnceCell::new();
    for class in &app.library_classes {
        let initial: HashMap<&str, &Expr> = class
            .ran.variables()
            .filter_map(|e| match &*e.node {
                ExprNode::Assign { target: LValue::Var { name, .. }, value }
                    if name.as_str().starts_with("@@") && matches!(&*value.node, ExprNode::Lit { .. }) =>
                {
                    Some((name.as_str(), value))
                }
                _ => None,
            })
            .collect();
        if initial.is_empty() {
            continue;
        }
        // Not only `def self.` readers: a module's reader answers on whoever `extend`s it (rolify's `Rolify.orm`).
        let owners: Vec<(&str, MethodReceiver)> = std::iter::once((class.name.0.as_str(), MethodReceiver::Class))
            .chain(extenders(app, class).into_iter().map(|owner| (owner, MethodReceiver::Instance)))
            .collect();
        for (owner, receiver) in owners {
            for reader in class.methods().filter(|m| m.receiver == receiver && m.params.is_empty()) {
                let body = match &*reader.body.node {
                    ExprNode::Seq { exprs } if exprs.len() == 1 => &exprs[0],
                    _ => &reader.body,
                };
                let ExprNode::Var { name: cvar, .. } = &*body.node else { continue };
                let Some(value) = initial.get(cvar.as_str()) else { continue };
                let writers: Vec<&MethodDef> = class.methods().filter(|m| assigns(&m.body, cvar)).collect();
                if writers.iter().any(|w| !w.name.as_str().ends_with('=')) {
                    continue;
                }
                let setters: Vec<&str> = writers.iter().map(|w| w.name.as_str().trim_end_matches('=')).collect();
                let dead = dead.get_or_init(|| uncalled_bodies(app, mention_counts));
                if sources.iter().enumerate().any(|(i, source)| writes_through(&source.text, &setters, cvar.as_str(), &|at| dead.iter().any(|&(f, a, b)| f == i && a <= at && at < b))) {
                    continue;
                }
                out.insert((owner.to_string(), reader.name.clone()), (*value).clone());
            }
        }
    }
    out
}

fn extenders<'a>(app: &'a App, module: &LibraryClass) -> Vec<&'a str> {
    if !module.is_module {
        return Vec::new();
    }
    let name = module.name.0.as_str();
    app.library_classes
        .iter()
        .filter(|owner| {
            owner.calls().any(|call| match &*call.node {
                ExprNode::Send { recv: None, method, args, .. } if method.as_str() == "extend" => args.iter().any(|a| match &*a.node {
                    ExprNode::Const { path } => {
                        let written = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
                        written == name || format!("{}::{written}", owner.name.0.as_str()) == name
                    }
                    _ => false,
                }),
                _ => false,
            })
        })
        .map(|owner| owner.name.0.as_str())
        .collect()
}

// Not every write counts: one in a method nothing calls never runs (rolify's `use_dynamic_shortcuts`).
fn uncalled_bodies(app: &App, mention_counts: &Mentions<'_>) -> Vec<(usize, usize, usize)> {
    // The word index is asked here, on this thread; the bodies are read in parallel.
    let uncalled: Vec<&MethodDef> =
        app.library_classes.iter().flat_map(|class| class.methods()).filter(|m| !mention_counts.mentioned(m.name.as_str())).collect();
    crate::par::map(&uncalled, |m| {
        // Not the body's own span: a multi-statement body is a synthetic Seq.
        let mut range: Option<(crate::span::FileId, u32, u32)> = None;
        visit(&m.body, &mut |e| {
            if e.span.is_synthetic() {
                return;
            }
            range = Some(match range {
                Some((file, a, b)) if file == e.span.file => (file, a.min(e.span.start), b.max(e.span.end)),
                Some(other) => other,
                None => (e.span.file, e.span.start, e.span.end),
            });
        });
        let (file, a, b) = range?;
        Some((file.0.checked_sub(1)? as usize, a as usize, b as usize))
    })
    .into_iter()
    .flatten()
    .collect()
}

// Not "unmentioned, so dead": Ruby and Rails call these by protocol, with no call in any source.
fn implicitly_called(name: &str) -> bool {
    matches!(
        name,
        "inherited" | "included" | "extended" | "prepended" | "method_added" | "method_missing" | "respond_to_missing?"
            | "initialize" | "table_name_prefix" | "table_name_suffix" | "to_s" | "inspect" | "==" | "hash" | "eql?" | "<=>"
            | "to_param" | "to_partial_path" | "model_name"
    )
}

/// The sources' word counts, for the many "does anything call this method"
/// questions: [`Mentions::count`] is [`mentions_scan`] answered from one
/// pass over the text, built on the first ask. Each question scanned every
/// source, once per method of every class (`uncalled_bodies`).
pub(crate) struct Mentions<'a> {
    sources: &'a [SourceFile],
    words: std::cell::OnceCell<HashMap<&'a str, usize>>,
    /// The names the index does not answer (operators), scanned once each.
    scans: std::cell::RefCell<HashMap<String, usize>>,
}

impl<'a> Mentions<'a> {
    pub(crate) fn new(sources: &'a [SourceFile]) -> Self {
        Self { sources, words: std::cell::OnceCell::new(), scans: Default::default() }
    }

    fn mentioned(&self, name: &str) -> bool {
        self.count(name) > 0
    }

    /// How many times the sources name `name` as a word, outside its `def`.
    fn count(&self, name: &str) -> usize {
        if !is_word_name(name) {
            if let Some(&known) = self.scans.borrow().get(name) {
                return known;
            }
            let count = mentions_scan(name, self.sources);
            self.scans.borrow_mut().insert(name.to_string(), count);
            return count;
        }
        let words = self.words.get_or_init(|| {
            // Each chunk of sources counts on its own thread, and the totals are
            // sums merged in chunk order, so the schedule cannot change them.
            // `count_words` reads only its text: no thread-local compiler state,
            // which a worker would not have. Only this build runs in parallel;
            // `Mentions` itself (the `scans` memo) stays on the calling thread.
            // When `par::map` would not spawn workers (wasm / one core / one
            // chunk), stay on one accumulator — buffering every chunk map is
            // pure peak-memory cost with no schedule gain.
            let chunk = self.sources.len().div_ceil(64).max(1);
            let n_parts = self.sources.len().div_ceil(chunk);
            if crate::par::workers_for(n_parts) <= 1 {
                let mut words: HashMap<&'a str, usize> = HashMap::default();
                for source in self.sources {
                    count_words(&source.text, &mut words);
                }
                return words;
            }
            let parts: Vec<&'a [SourceFile]> = self.sources.chunks(chunk).collect();
            let mut words: HashMap<&'a str, usize> = HashMap::default();
            for part in crate::par::map(&parts, |part| {
                let mut words = HashMap::default();
                for source in *part {
                    count_words(&source.text, &mut words);
                }
                words
            }) {
                for (word, n) in part {
                    *words.entry(word).or_default() += n;
                }
            }
            words
        });
        words.get(name).copied().unwrap_or(0)
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// A name `Mentions` answers from the index: word characters, then at most
/// one of `?`, `!`, `=`. Any other (an operator, `[]`, ``) is scanned.
fn is_word_name(name: &str) -> bool {
    let word = name.strip_suffix(['?', '!', '=']).unwrap_or(name);
    !word.is_empty() && word.chars().all(is_word_char)
}

/// Add to `words` what [`mentions_scan`] counts in `text` for each word
/// name: a maximal run of word characters not written after `def ` or
/// `def self.`, counted under the run itself when no `?`, `!` or `=`
/// follows it, and under the run plus that one character when what follows
/// that is not a word character or one of the three.
fn count_words<'a>(text: &'a str, words: &mut HashMap<&'a str, usize>) {
    let bytes = text.as_bytes();
    let mut chars = text.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        if !is_word_char(c) {
            continue;
        }
        let mut end = start + c.len_utf8();
        while let Some(&(at, next)) = chars.peek() {
            if !is_word_char(next) {
                break;
            }
            end = at + next.len_utf8();
            chars.next();
        }
        let before = &text[..start];
        if before.ends_with("def ") || before.ends_with("def self.") {
            continue;
        }
        let suffix = bytes.get(end).copied().filter(|b| matches!(b, b'?' | b'!' | b'='));
        if suffix.is_none() {
            *words.entry(&text[start..end]).or_default() += 1;
            continue;
        }
        let after = &text[end + 1..];
        if !after.starts_with(|c: char| is_word_char(c) || matches!(c, '?' | '!' | '=')) {
            *words.entry(&text[start..end + 1]).or_default() += 1;
        }
    }
}

/// How many times the sources name `name` as a word, outside its `def`.
fn mentions_scan(name: &str, sources: &[SourceFile]) -> usize {
    sources
        .iter()
        .map(|source| {
            source
                .text
                .match_indices(name)
                .filter(|(at, _)| {
                    let before = &source.text[..*at];
                    let after = &source.text[at + name.len()..];
                    let word = !before.ends_with(|c: char| c.is_alphanumeric() || c == '_')
                        && !after.starts_with(|c: char| c.is_alphanumeric() || c == '_' || c == '?' || c == '!' || c == '=');
                    word && !before.ends_with("def ") && !before.ends_with("def self.")
                })
                .count()
        })
        .sum()
}

/// Whether `text` calls one of `setters` (`Owner.name = v`, `send(:name=, v)`)
/// or sets the variable reflectively. Over-matching only keeps a value unfolded.
fn writes_through(text: &str, setters: &[&str], cvar: &str, dead: &dyn Fn(usize) -> bool) -> bool {
    for setter in setters {
        for (at, _) in text.match_indices(setter) {
            if dead(at) {
                continue;
            }
            let before = &text[..at];
            let after = &text[at + setter.len()..];
            let assigns = after.trim_start().starts_with('=') && !after.trim_start().starts_with("==");
            // `send(:name=, v)` and `send("name=", v)` name the setter as a Symbol or a String
            let named = before.ends_with(':') || before.ends_with('"') || before.ends_with('\'');
            if (assigns && before.ends_with('.') && !before.ends_with("def self.")) || (named && after.starts_with('=')) {
                return true;
            }
        }
    }
    text.contains("class_variable_set") && text.contains(&cvar[2..])
}

/// A class-body declaration the macro ran, as the model's own: written
/// back as Ruby and read the way the model's body is.
fn replay(statement: &Expr, owner: &ClassId, defaults: &mut indexmap::IndexMap<Symbol, Expr>) -> Vec<ModelBodyItem> {
    let unknown = || vec![ModelBodyItem::Unknown { expr: statement.clone(), leading_comments: Vec::new(), leading_blank_line: false }];
    let source = crate::emit::ruby::expr::emit_expr(statement);
    replay_text(&source, owner, defaults).unwrap_or_else(unknown)
}

fn replay_source(code: &str, owner: &ClassId, defaults: &mut indexmap::IndexMap<Symbol, Expr>) -> Vec<ModelBodyItem> {
    replay_text(code, owner, defaults).expect("read when the run evaluated it")
}

fn replay_text(source: &str, owner: &ClassId, defaults: &mut indexmap::IndexMap<Symbol, Expr>) -> Option<Vec<ModelBodyItem>> {
    let unknown = || None;
    let parsed = super::prism::parse_silent(source.as_bytes());
    if parsed.errors().next().is_some() {
        return unknown();
    }
    let Some(program) = parsed.node().as_program_node() else { return unknown() };
    let mut items = Vec::new();
    for stmt in program.statements().body().iter() {
        match super::model::ingest_model_body_items(&stmt, owner, "<class macro>", Vec::new(), Some(&mut *defaults), &super::model::ClassConsts::default()) {
            Ok(mut ingested) => {
                for item in &mut ingested {
                    mark_constants(item);
                }
                items.extend(ingested);
            }
            Err(_) => return unknown(),
        }
    }
    Some(items)
}

/// How many times the code asks `owner` for its `object_id`.
fn own_object_ids(items: &[ModelBodyItem], owner: &str) -> usize {
    let mut found = 0;
    for item in items {
        let ModelBodyItem::Method { method, .. } = item else { continue };
        visit(&method.body, &mut |e| {
            if let ExprNode::Send { recv: Some(r), method, .. } = &*e.node
                && method.as_str() == "object_id"
                && let ExprNode::Const { path } = &*r.node
                && path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::") == owner
            {
                found += 1;
            }
        });
    }
    found
}

// A replayed statement's span points into a fragment the constant resolver never indexed, so its constants are read as written
pub(super) fn mark_constants(item: &mut ModelBodyItem) {
    fn mark(e: &mut Expr) {
        if matches!(&*e.node, ExprNode::Const { .. }) {
            e.decisions |= crate::expr::GENERATED_CONST_REF;
        }
        e.node.for_each_child_mut(&mut mark);
    }
    if let ModelBodyItem::Unknown { expr, .. } = item {
        mark(expr);
    }
}

/// The instance methods the model lowering synthesizes for this model
/// (associations, declarations), which a generated `def` of the same
/// name would collide with.
fn synthesized_names(app: &App, model_index: usize) -> HashSet<Symbol> {
    let model = &app.models[model_index];
    let mut specs = crate::lower::controller_to_library::params::collect_specs(&app.controllers);
    specs.mark_file_fields(&app.models);
    let synthesized = crate::lower::model_to_library::build_methods(model, &app.models, &app.schema, &specs);
    let mut out: HashSet<Symbol> = crate::lower::model_to_library::build_class_info(model, &synthesized, app.schema.tables.get(&model.table.0))
        .instance_methods
        .into_keys()
        .collect();
    out.extend(synthesized.iter().filter(|m| m.receiver == MethodReceiver::Instance).map(|m| m.name.clone()));
    // Not a column's accessor: a model's own one wins over it (`push_user_methods`), as a generated one does in Ruby.
    if let Some(table) = app.schema.tables.get(&model.table.0) {
        for c in &table.columns {
            out.remove(&c.name);
            out.remove(&Symbol::from(format!("{}=", c.name.as_str())));
        }
    }
    out
}

/// Where each class name sits: the first model of the name, and every
/// library class of it, in order. Names are not written while the macros
/// expand, so the positions stay good (the methods they hold are read fresh,
/// as the expansion rewrites models as it goes).
struct Named {
    model: HashMap<ClassId, usize>,
    library: HashMap<ClassId, Vec<usize>>,
}

impl Named {
    fn of(app: &App) -> Self {
        let mut model: HashMap<ClassId, usize> = HashMap::default();
        for (i, m) in app.models.iter().enumerate() {
            model.entry(m.name.clone()).or_insert(i);
        }
        let mut library: HashMap<ClassId, Vec<usize>> = HashMap::default();
        for (i, lc) in app.library_classes.iter().enumerate() {
            library.entry(lc.name.clone()).or_default().push(i);
        }
        Named { model, library }
    }
}

fn ancestors(named: &Named, parents: &HashMap<ClassId, ClassId>, model: &ClassId) -> Vec<ClassId> {
    let mut out = Vec::new();
    let mut cur = parents.get(model);
    while let Some(p) = cur {
        if out.contains(p) || !(named.model.contains_key(p) || named.library.contains_key(p)) {
            break;
        }
        out.push(p.clone());
        cur = parents.get(p);
    }
    out
}

/// The class methods the ancestors define, the nearest one's winning.
fn extended_modules(lc: &LibraryClass, module_methods: &HashMap<String, Vec<MethodDef>>) -> Vec<String> {
    extend_candidates(lc)
        .into_iter()
        .filter_map(|(mut candidates, top)| {
            let at = candidates.iter().position(|c| module_methods.contains_key(c))?;
            // Not an enclosing namespace's: `class Outer::Config` does not nest in `Outer`, and the walk does not know which way the class was written.
            (at == 0 || at == top).then(|| candidates.swap_remove(at))
        })
        .collect()
}

/// The modules an `extend` the walk leaves unexpanded may name: their macros stay for it.
/// The class-side methods a Rails framework module adds when a class extends it (`false`) or includes it (`true`), as
/// activemodel 8.1 makes them: for `singleton_methods.include?` past such a module, which this program does not define.
const FRAMEWORK_CLASS_SIDE: &[(&str, bool, &[&str])] = &[
    ("ActiveModel::Naming", false, &["model_name"]),
    ("ActiveModel::Naming", true, &[]),
    ("ActiveModel::Translation", false, &["human_attribute_name", "i18n_scope", "lookup_ancestors", "model_name"]),
    ("ActiveModel::Translation", true, &[]),
    ("ActiveModel::Conversion", true, &["_to_partial_path", "param_delimiter", "param_delimiter=", "param_delimiter?"]),
];

/// The class methods a program module's `included(base)` hook adds when it does nothing but `base.extend(Mod)` of
/// modules this program defines (active_hash's `Associations`, `Enum`); none known for any other hook.
fn hook_extensions(app: &App, module_methods: &HashMap<String, Vec<MethodDef>>, full: &str) -> Option<Vec<Symbol>> {
    let openings: Vec<&LibraryClass> = app.library_classes.iter().filter(|m| m.is_module && m.name.0.as_str() == full).collect();
    if openings.iter().flat_map(|m| m.calls()).any(|call| matches!(&*call.node, ExprNode::Send { method, .. } if matches!(method.as_str(), "class_methods" | "included" | "extend"))) {
        return None;
    }
    let mut hooks = openings.iter().flat_map(|m| m.methods()).filter(|d| d.receiver == MethodReceiver::Class && d.name.as_str() == "included");
    let hook = hooks.next_back()?;
    let [base] = hook.params.as_slice() else { return None };
    let statements = match &*hook.body.node {
        ExprNode::Seq { exprs } => exprs.clone(),
        _ => vec![hook.body.clone()],
    };
    let mut names = Vec::new();
    let mut extended = HashSet::default();
    for st in &statements {
        let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*st.node else { return None };
        let (ExprNode::Var { name, .. }, "extend", [arg]) = (&*r.node, method.as_str(), args.as_slice()) else { return None };
        let ExprNode::Const { path } = &*arg.node else { return None };
        if name != &base.name {
            return None;
        }
        let written = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
        let target = [format!("{full}::{written}"), written].into_iter().find(|c| module_methods.contains_key(c))?;
        // Not past a module of its own hook: what `extended` adds is not read here.
        if app.library_classes.iter().any(|m| m.name.0.as_str() == target && m.methods().any(|d| d.receiver == MethodReceiver::Class && d.name.as_str() == "extended")) {
            return None;
        }
        names.extend(module_methods[&target].iter().filter(|m| m.visibility != MethodVisibility::Private).map(|m| m.name.clone()));
        extended.insert(target);
    }
    // Not a `ClassMethods` the hook leaves alone: Rails' Concern would extend it.
    if app.library_classes.iter().any(|o| o.name.0.as_str() == format!("{full}::ClassMethods")) && !extended.contains(&format!("{full}::ClassMethods")) {
        return None;
    }
    Some(names)
}

fn framework_class_side(name: &str, included: bool) -> Option<&'static [&'static str]> {
    FRAMEWORK_CLASS_SIDE.iter().find(|(module, via, _)| *module == name.trim_start_matches("::") && *via == included).map(|(_, _, methods)| *methods)
}

fn unresolved_extends(lc: &LibraryClass, module_methods: &HashMap<String, Vec<MethodDef>>) -> Vec<String> {
    extend_candidates(lc)
        .into_iter()
        .filter(|(candidates, top)| candidates.iter().position(|c| module_methods.contains_key(c)).is_some_and(|at| at != 0 && at != *top))
        .flat_map(|(candidates, _)| candidates.into_iter().filter(|c| module_methods.contains_key(c)))
        .collect()
}

/// Each `extend` argument's lexical candidates, nearest first, the last `extend` first as Ruby searches it (one `extend A, B` keeps A first), with the index of the top-level one.
// Resolved as Ruby's lexical lookup from the class: nested under it, then each enclosing namespace, then the top level.
fn extend_candidates(lc: &LibraryClass) -> Vec<(Vec<String>, usize)> {
    let owner = lc.name.0.as_str();
    // Ruby ignores an `extend` of a module already extended, which keeps its first place.
    let mut seen: HashSet<&[Symbol]> = HashSet::default();
    let extends: Vec<Vec<&Expr>> = lc
        .calls()
        .filter_map(|e| match &*e.node {
            ExprNode::Send { recv: None, method, args, .. } if method.as_str() == "extend" => Some(args),
            _ => None,
        })
        .map(|args| args.iter().filter(|a| !matches!(&*a.node, ExprNode::Const { path } if !seen.insert(path))).collect())
        .collect();
    extends
        .into_iter()
        .rev()
        .flatten()
        .filter_map(|a| match &*a.node {
            ExprNode::Const { path } => {
                let rooted = path.first().is_some_and(|s| s.as_str().is_empty());
                let written = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
                let mut scope = (!rooted).then_some(owner);
                let mut candidates = Vec::new();
                while let Some(prefix) = scope {
                    candidates.push(format!("{prefix}::{written}"));
                    scope = prefix.rsplit_once("::").map(|(p, _)| p);
                }
                let top = candidates.len();
                candidates.push(written);
                Some((candidates, top))
            }
            _ => None,
        })
        .collect()
}

fn class_method_table(app: &App, named: &Named, ancestors: &[ClassId]) -> HashMap<Symbol, MethodDef> {
    let mut table = HashMap::default();
    for id in ancestors.iter().rev() {
        let methods: Vec<&MethodDef> = match named.model.get(id) {
            Some(&i) => app.models[i].methods().collect(),
            None => named.library.get(id).into_iter().flatten().flat_map(|&i| app.library_classes[i].methods()).collect(),
        };
        for m in methods.into_iter().filter(|m| m.receiver == MethodReceiver::Class) {
            table.insert(m.name.clone(), m.clone());
        }
    }
    table
}

fn reaches_definition(name: &Symbol, table: &HashMap<Symbol, MethodDef>, depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return false;
    }
    let Some(def) = table.get(name) else { return false };
    let mut found = makes_named_class(&def.body);
    visit(&def.body, &mut |e| {
        if let ExprNode::Send { recv, method, .. } = &*e.node
            && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
        {
            found |= matches!(method.as_str(), "define_method" | "define_singleton_method")
                // Warden's `hash_accessor`: a String `class_eval`ed on the class defines its `def`s.
                || (matches!(method.as_str(), "class_eval" | "module_eval") && class_evals_a_string(e))
                || (method != name && table.contains_key(method) && reaches_definition(method, table, depth + 1));
        }
    });
    found
}

/// A class method that declares on its caller (solid_queue's `assumes_attributes_from_job`: a `before_create`
/// and a class attribute write), which Rails runs where the model's body calls it.
fn reaches_class_body_effect(name: &Symbol, table: &HashMap<Symbol, MethodDef>, depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return false;
    }
    let Some(def) = table.get(name) else { return false };
    let mut found = false;
    visit(&def.body, &mut |e| match &*e.node {
        ExprNode::Send { recv, method, .. } if recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) => {
            found |= (recv.is_none() && CLASS_BODY_DECLARATIONS.contains(&method.as_str()))
                || (method != name && table.contains_key(method) && reaches_class_body_effect(method, table, depth + 1));
        }
        ExprNode::OpAssign { target: LValue::Attr { recv, .. }, .. } => found |= matches!(&*recv.node, ExprNode::SelfRef),
        _ => {}
    });
    found
}

fn class_evals_a_string(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Send { args, block: None, .. } if args.first().is_some_and(|a| matches!(&*a.node, ExprNode::Lit { value: Literal::Str { .. } } | ExprNode::StringInterp { .. })))
}

fn visit(e: &Expr, f: &mut dyn FnMut(&Expr)) {
    f(e);
    e.node.for_each_child(&mut |c| visit(c, f));
}

/// Constants the ancestors assign a list of Strings or Symbols
/// (`PROTECTED_KEYS = %w[var value].freeze`), for a guard that reads one.
/// Each class of the line, nearest first, with the literal lists it assigns: a method reads the nearest one up from
/// the class it is written in, as Ruby's lexical-then-ancestor lookup does.
struct ConstantOwners {
    line: Vec<String>,
    /// `None` for a name the class assigns a value that does not fold: it hides the ancestors' as Ruby's lookup does.
    assigned: HashMap<String, HashMap<Symbol, Option<Expr>>>,
}

impl ConstantOwners {
    fn lookup(&self, scope: Option<&Symbol>, name: &Symbol) -> Option<&Expr> {
        match scope {
            Some(scope) => {
                let from = self.line.iter().position(|c| c == scope.as_str())?;
                self.line[from..].iter().find_map(|c| self.assigned.get(c)?.get(name))?.as_ref()
            }
            // Not known where the method is written: only a name one class of the line assigns.
            None => {
                let mut found = self.assigned.values().filter_map(|a| a.get(name));
                let one = found.next()?;
                found.next().is_none().then_some(one.as_ref()).flatten()
            }
        }
    }
}

fn literal_constant_owners(app: &App, line: &[ClassId]) -> ConstantOwners {
    ConstantOwners {
        line: line.iter().map(|id| id.0.as_str().to_string()).collect(),
        assigned: line.iter().map(|id| (id.0.as_str().to_string(), assigned_constants(app, std::slice::from_ref(id)))).collect(),
    }
}

fn literal_constants(app: &App, ancestors: &[ClassId]) -> HashMap<Symbol, Expr> {
    assigned_constants(app, ancestors).into_iter().filter_map(|(name, value)| Some((name, value?))).collect()
}

fn assigned_constants(app: &App, ancestors: &[ClassId]) -> HashMap<Symbol, Option<Expr>> {
    let mut out = HashMap::default();
    for id in ancestors.iter().rev() {
        let assigned: Vec<(Symbol, Expr)> = match app.models.iter().find(|m| &m.name == id) {
            Some(model) => model
                .body
                .iter()
                .filter_map(|item| match item {
                    ModelBodyItem::Unknown { expr, .. } => match &*expr.node {
                        ExprNode::Assign { target: LValue::Const { path }, value } if path.len() == 1 => Some((path[0].clone(), value.clone())),
                        _ => None,
                    },
                    _ => None,
                })
                .collect(),
            None => app.library_classes.iter().filter(|lc| &lc.name == id).flat_map(|lc| lc.constants().cloned()).collect(),
        };
        for (name, value) in &assigned {
            let value = match &*value.node {
                ExprNode::Send { recv: Some(r), method, args, .. } if method.as_str() == "freeze" && args.is_empty() => r,
                _ => crate::expr::ractor_make_shareable_value(value).unwrap_or(value),
            };
            let folds = matches!(&*value.node, ExprNode::Array { elements, .. }
                if elements.iter().all(|e| matches!(&*e.node, ExprNode::Lit { value: Literal::Str { .. } | Literal::Sym { .. } })));
            out.insert(name.clone(), folds.then(|| value.clone()));
        }
    }
    out
}

/// Where what a macro call computes stands in the class's body: after the call's own arguments, which it may read.
fn call_end(call: Span) -> Span {
    Span { start: call.end, ..call }
}

/// Records that `call` ran `statement`, as the `index`th thing it ran: what the class body orders it by.
fn ran_by(statement: &mut Expr, call: Span, index: usize) {
    let step = crate::expr::MacroStep { at: call_end(call), index: index as u32 + 1 };
    crate::expr::ExprCold::update(&mut statement.cold, |cold| cold.macro_step = Some(step));
}

/// The same for a statement the class body holds as its own, whose span is the call's.
fn place(statement: &mut Expr, call: Span, index: usize) {
    statement.span = call_end(call);
    ran_by(statement, call, index);
}

/// The same for a captured value, but one that is an argument of the call: that stands where it is written,
/// evaluated ahead of all the call runs, and the answer is false.
fn place_captured(value: &mut Expr, call: Span, index: usize) -> bool {
    let run = !call.contains(value.span);
    if run {
        ran_by(value, call, index);
    }
    run
}

fn slot_prefix(class: &str) -> String {
    let base: String = class.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' }).collect();
    format!("ROUNDHOUSE_MACRO_{base}")
}

/// A value the macro computes from its arguments: a literal, or a
/// constant the expansion assigned (`truthy` when its shape says so).
#[derive(Clone, Debug)]
enum Val {
    Lit(Expr),
    Slot { name: Symbol, truthy: Option<bool> },
}

struct Run<'a> {
    table: &'a HashMap<Symbol, MethodDef>,
    /// Class-method overrides whose availability at this call site cannot be
    /// statically established (conditional definitions, cross-file reopenings,
    /// or unspliced concern helpers shadowed by a later model definition).
    ambiguous_methods: &'a HashSet<Symbol>,
    constants: &'a HashMap<Symbol, Expr>,
    constant_owners: &'a ConstantOwners,
    frozen: &'a HashMap<(String, Symbol), Expr>,
    cvar_readers: &'a HashMap<(String, String), Symbol>,
    /// The modules the class has included so far, by full name.
    included: Vec<String>,
    module_methods: &'a HashMap<String, Vec<MethodDef>>,
    /// What the class's own `extend` in this run added to its class side.
    extended: HashMap<Symbol, MethodDef>,
    /// Ruby source the run `class_eval`ed on the class, in order.
    evaluated: Vec<String>,
    /// Whether the class is a model, whose body takes in all a `class_eval`ed String says.
    on_model: bool,
    /// Every class and module this program declares, by full name.
    known: &'a HashSet<String>,
    /// The module the running macro is defined in.
    scope: Option<Symbol>,
    prefix: &'a str,
    counter: usize,
    /// Class-body statements, in the order the macro runs them.
    out: Vec<Expr>,
    /// Indexes into `out` of the declarations to read as the model's
    /// body (`validate`, `cattr_accessor`, a mixin) rather than keep as
    /// a statement.
    replayed: HashSet<usize>,
    /// What `self.x = …` set, for a later read of `x`.
    class_attrs: HashMap<Symbol, Val>,
    /// A `cattr_*`/`mattr_*` declared in this run and not yet written,
    /// by name: the index of its declaration in `out`.
    unset_cattrs: HashMap<Symbol, usize>,
    methods: Vec<MethodDef>,
    /// How many statements of `out` ran before each of `methods` was defined.
    defined_after: HashMap<(Symbol, MethodReceiver), usize>,
    /// Each definition a later one of the run replaced after a statement that may have called it, with how many
    /// statements ran before it.
    replaced: Vec<(usize, MethodDef)>,
    aliases: Vec<(Symbol, Symbol, Span)>,
    /// One constant per captured String, so every method shares it.
    strings: HashMap<(String, usize), Symbol>,
    /// The lambdas slots were assigned, that read no local around them.
    lambdas: HashMap<Symbol, Expr>,
    owner: Symbol,
    sources: &'a [SourceFile],
    /// The instance methods the class has without this run, by name, for
    /// `method_defined?`; not known for a model, whose attribute readers
    /// Rails defines later.
    instance_methods: Option<&'a HashSet<Symbol>>,
    /// The class variables the class's body sets to a constant (`mattr_reader(:builder_class) { Builder }`), for a read of them.
    cvars: HashMap<Symbol, Expr>,
    /// Every class's public instance methods, by full name, for `method_defined?` inside another class's `instance_eval`.
    class_instance_methods: &'a HashMap<String, HashSet<Symbol>>,
    /// The class an `instance_eval` block runs in, where it is not the macro's caller.
    target: Option<String>,
    /// Methods defined on such a class.
    foreign: Vec<(String, MethodDef)>,
    /// The class-side methods the class's earlier calls in its body defined, for a `respond_to?` of one.
    class_defined: HashSet<Symbol>,
    /// The instance side's, for an `instance_methods.include?` of one: `field :deal`, then `deal` in the rows of `data=`.
    instance_defined: HashSet<Symbol>,
    /// Every ancestor of the class is one this program defines, so `respond_to?` of another name is false.
    class_side_known: bool,
    /// The class side known up to Rails modules of `FRAMEWORK_CLASS_SIDE`: the class methods those add.
    framework_side: Option<&'a HashSet<Symbol>>,
    /// Whether the call running now was given a block, for `block_given?`.
    block_given: bool,
    /// Inside `singleton_class.instance_eval`: a `define_method` there defines a class method.
    on_singleton: bool,
    /// `k = Class.new(Base).tap { it.class_eval(&block) }` not yet named: the base and the block it runs.
    pending_classes: HashMap<Symbol, (Vec<Symbol>, Option<Expr>)>,
    /// What `const_set(name, k)` named: the constant, the base and the call's block, the class's body.
    made_classes: Vec<(Symbol, Vec<Symbol>, Option<Expr>)>,
    /// Literal collections captured by deferred blocks (`validate`/`after_save`/
    /// `define_method`) so later in-place mutations (including via aliases) are
    /// rejected instead of diverging from Ruby's shared-identity closure semantics.
    deferred_captures: Vec<Expr>,
}

type Env = HashMap<Symbol, Val>;

impl Run<'_> {
    fn call(&mut self, name: &Symbol, args: &[Expr], block: Option<&Expr>, env: &Env, depth: usize) -> Result<(), String> {
        if depth > MAX_DEPTH {
            return Err("its calls nest too deep".into());
        }
        if self.ambiguous_methods.contains(name) {
            return Err(format!(
                "`{}` has a class-method override whose availability at this call site cannot be established",
                name.as_str()
            ));
        }
        let def = self.method_def(name).cloned().ok_or_else(|| format!("`{}` is not one of the class's methods", name.as_str()))?;
        if !super::model_macros::supported_source_signature_with(&def, self.sources, true, true, true, true) {
            return Err(format!("`{}`'s parameters are not ones it binds", name.as_str()));
        }
        if let Some(local) = reassigned_capture(&def.body) {
            return Err(format!("it reassigns `{}` after a defined method captured it", local.as_str()));
        }
        let mut bound = self.bind(&def, args, block, env)?;
        let outer_block = std::mem::replace(&mut self.block_given, block.is_some());
        let statements: Vec<Expr> = match &*def.body.node {
            ExprNode::Seq { exprs } => exprs.clone(),
            _ => vec![def.body.clone()],
        };
        let inner = def.enclosing_class.clone().or_else(|| self.scope.clone());
        let outer = std::mem::replace(&mut self.scope, inner);
        let ran = statements.iter().try_for_each(|st| match self.exec(st, &mut bound, depth) {
            Ok(true) => Err(None),
            Ok(false) => Ok(()),
            Err(why) => Err(Some(why)),
        });
        self.scope = outer;
        self.block_given = outer_block;
        match ran {
            Err(Some(why)) => Err(why),
            _ => Ok(()),
        }
    }

    /// A receiverless call of the class's own reader of a class instance variable (`def steps = @steps ||= []`).
    fn reads_class_state(&self, r: &Expr) -> bool {
        let ExprNode::Send { recv, method, args, block: None, .. } = &*r.node else { return false };
        if !args.is_empty() || recv.as_ref().is_some_and(|r| !matches!(&*r.node, ExprNode::SelfRef)) {
            return false;
        }
        let Some(def) = self.method_def(method) else { return false };
        let body = match &*def.body.node {
            ExprNode::Seq { exprs } if exprs.len() == 1 => &exprs[0],
            _ => &def.body,
        };
        def.params.is_empty() && matches!(&*body.node, ExprNode::Ivar { .. } | ExprNode::OpAssign { target: LValue::Ivar { .. }, .. })
    }

    fn method_def(&self, name: &Symbol) -> Option<&MethodDef> {
        self.table.get(name).or_else(|| self.extended.get(name))
    }

    fn bind(&mut self, def: &MethodDef, args: &[Expr], block: Option<&Expr>, env: &Env) -> Result<Env, String> {
        let mut bound = Env::default();
        // The block is captured as written: the defined bodies run it where they `instance_eval` or pass it.
        match (&def.block_param, block) {
            (Some(name), Some(block)) => {
                bound.insert(name.name.clone(), Val::Lit(block.clone()));
            }
            (Some(name), None) => {
                bound.insert(name.name.clone(), Val::Lit(lit(def.name_span, Literal::Nil)));
            }
            (None, Some(_)) => return Err("it is passed a block it does not name".into()),
            (None, None) => {}
        }
        // Both spellings of `**opts`: `from_kwrest`, or a keyword `rest` (beside `*names` or a required keyword).
        let kwrest = |p: &crate::dialect::Param| p.from_kwrest || (p.keyword && p.rest);
        let takes_keywords = def.params.iter().any(|p| p.keyword || p.from_keyword || kwrest(p));
        // A `**opts` handed on (`_define_field(key, **opts)`): the keywords it holds, as the call's own.
        let spread: Vec<Expr>;
        let args: &[Expr] = if args.iter().any(|a| matches!(&*a.node, ExprNode::KeywordSplat { .. })) {
            let mut positional = Vec::new();
            let mut entries: Vec<(Expr, Expr)> = Vec::new();
            for a in args {
                match &*a.node {
                    ExprNode::KeywordSplat { value } => match self.eval(value, env)? {
                        Val::Lit(e) => match &*e.node {
                            ExprNode::Hash { entries: held, .. } => entries.extend(held.iter().cloned()),
                            _ => return Err("a `**` hands on a value that is not a Hash literal".into()),
                        },
                        _ => return Err("a `**` hands on a value known only when it runs".into()),
                    },
                    ExprNode::Hash { entries: own, kwargs: true } => entries.extend(own.iter().cloned()),
                    _ if entries.is_empty() => positional.push(a.clone()),
                    _ => return Err("a positional argument follows a `**`".into()),
                }
            }
            let span = args.last().map_or(def.name_span, |a| a.span);
            // Not an empty `**{}` as a positional Hash: Ruby passes no argument for it.
            if !entries.is_empty() {
                positional.push(Expr::new(span, ExprNode::Hash { entries, kwargs: true }));
            }
            spread = positional;
            &spread
        } else {
            args
        };
        // Not split off without keyword parameters: Ruby hands the trailing Hash to the last positional (`opts = {}`) or a `*rest`.
        let as_hash: Vec<Expr>;
        let args: &[Expr] = match args.last().map(|a| &*a.node) {
            Some(ExprNode::Hash { entries, kwargs: true }) if !takes_keywords => {
                let mut owned = args.to_vec();
                let last = owned.last_mut().expect("matched");
                *last = Expr::new(last.span, ExprNode::Hash { entries: entries.clone(), kwargs: false });
                as_hash = owned;
                &as_hash
            }
            _ => args,
        };
        let (positional, keywords): (&[Expr], Vec<(Symbol, Expr)>) = match args.last().map(|a| &*a.node) {
            Some(ExprNode::Hash { entries, kwargs: true }) if takes_keywords => {
                let mut kw = Vec::new();
                for (k, v) in entries {
                    let ExprNode::Lit { value: Literal::Sym { value } } = &*k.node else {
                        return Err("a keyword is not a Symbol".into());
                    };
                    kw.push((value.clone(), v.clone()));
                }
                (&args[..args.len() - 1], kw)
            }
            _ => (args, Vec::new()),
        };
        let order: Vec<Symbol> = keywords.iter().map(|(k, _)| k.clone()).collect();
        let mut keywords: HashMap<Symbol, Expr> = keywords.into_iter().collect();
        let mut positional = positional.iter();
        let required_after_rest = |at: usize| def.params[at + 1..].iter().filter(|p| !p.keyword && !p.from_keyword && p.default.is_none() && !p.rest).count();
        for (at, p) in def.params.iter().enumerate() {
            // Not bound in order: a `**opts` holds the keywords no named parameter takes, which are known after them.
            if kwrest(p) {
                continue;
            }
            if p.rest {
                let mut rest = Vec::new();
                while positional.len() > required_after_rest(at) {
                    let e = positional.next().expect("counted").clone();
                    match self.eval(&e, env)? {
                        Val::Lit(v) => rest.push(v),
                        v => rest.push(self.read(&v, e.span)),
                    }
                }
                let span = rest.first().map_or(def.name_span, |e: &Expr| e.span);
                bound.insert(p.name.clone(), Val::Lit(Expr::new(span, ExprNode::Array { elements: rest, style: Default::default() })));
                continue;
            }
            let given = if p.keyword || p.from_keyword { keywords.remove(&p.name) } else { positional.next().cloned() };
            let val = match (given, &p.default) {
                (Some(e), _) => self.eval(&e, env)?,
                // A default is written in its method's class, so its constants are read from there, not from the caller.
                (None, Some(default)) => {
                    let inner = def.enclosing_class.clone().or_else(|| self.scope.clone());
                    let outer = std::mem::replace(&mut self.scope, inner);
                    let val = self.eval(default, &bound);
                    self.scope = outer;
                    val?
                }
                (None, None) => return Err(format!("`{}` is not given", p.name.as_str())),
            };
            bound.insert(p.name.clone(), val);
        }
        if let Some(p) = def.params.iter().find(|p| kwrest(p)) {
            let mut rest: Vec<(Expr, Expr)> = Vec::new();
            // Each name once, where it is first written, with its last value (`x: 1, x: 2` is `x: 2`).
            let mut unique: Vec<Symbol> = Vec::new();
            for name in &order {
                if !unique.contains(name) {
                    unique.push(name.clone());
                }
            }
            for name in unique {
                let Some(e) = keywords.remove(&name) else { continue };
                let v = match self.eval(&e, env)? {
                    Val::Lit(v) => v,
                    v => self.read(&v, e.span),
                };
                rest.push((lit(e.span, Literal::Sym { value: name }), v));
            }
            bound.insert(p.name.clone(), Val::Lit(Expr::new(def.name_span, ExprNode::Hash { entries: rest, kwargs: false })));
        }
        if positional.next().is_some() || !keywords.is_empty() {
            return Err("it is given an argument it does not take".into());
        }
        Ok(bound)
    }

    /// Runs one statement; `true` when it returned from the macro.
    fn exec(&mut self, st: &Expr, env: &mut Env, depth: usize) -> Result<bool, String> {
        // Not run on the caller: inside another class's `instance_eval`, `self` is that class, whose body this one is not.
        if self.target.is_some() {
            let own_body = touches_class_state(st)
                || matches!(&*st.node, ExprNode::Assign { target: LValue::Attr { .. }, .. })
                || matches!(&*st.node, ExprNode::Send { recv, method, .. }
                    if recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
                        && !matches!(method.as_str(), "define_method" | "define_singleton_method" | "public" | "private" | "protected" | "raise" | "fail"));
            if own_body {
                return Err("a statement inside another class's `instance_eval` would run on the calling class".into());
            }
        }
        match &*st.node {
            ExprNode::Seq { exprs } => {
                for e in exprs {
                    if self.exec(e, env, depth)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            // The macro's value is not read: a class-body call discards it.
            ExprNode::Return { .. } => Ok(true),
            ExprNode::Assign { target: LValue::Var { name, .. }, value } if let Some((base, block)) = class_factory(value) => {
                let base = match self.fold(base, env) {
                    Some(Val::Lit(base)) => base,
                    // A constant the call passes that no fold reaches: the slot it was held in, taken back as the constant itself.
                    Some(Val::Slot { name: slot, .. }) => {
                        let at = self.out.iter().position(|st| matches!(&*st.node, ExprNode::Assign { target: LValue::Const { path }, value } if path.as_slice() == std::slice::from_ref(&slot) && matches!(&*value.node, ExprNode::Const { .. })));
                        let Some(at) = at else { return Err("it makes a class whose superclass is known only when it runs".into()) };
                        let ExprNode::Assign { value, .. } = &*self.out[at].node.clone() else { unreachable!() };
                        if let ExprNode::Var { name: held, .. } = &*base.node {
                            env.insert(held.clone(), Val::Lit(value.clone()));
                        }
                        value.clone()
                    }
                    None => return Err("it makes a class whose superclass is known only when it runs".into()),
                };
                let ExprNode::Const { path } = &*base.node else { return Err("it makes a class whose superclass is not a constant".into()) };
                // A constant another expansion makes (`params base_class: Verify::Contract`): written where the call is, it reads as the call's argument does.
                let base = match self.resolve_module(path) {
                    Some(full) => full,
                    None if path.len() > 1 && self.resolve_module(&path[..path.len() - 1]).is_some() => path.clone(),
                    None => return Err("it makes a class whose superclass this program does not define".into()),
                };
                let body = match env.get(&block) {
                    Some(Val::Lit(b)) if matches!(&*b.node, ExprNode::Lambda { .. }) => Some(b.clone()),
                    Some(Val::Lit(b)) if matches!(&*b.node, ExprNode::Lit { value: Literal::Nil }) => None,
                    _ => return Err("it makes a class from a block that is not the call's literal one".into()),
                };
                self.pending_classes.insert(name.clone(), (base, body));
                Ok(false)
            }
            ExprNode::Assign { target: LValue::Var { name, .. }, value } => {
                let v = self.eval(value, env)?;
                self.pending_classes.remove(name);
                env.insert(name.clone(), v);
                Ok(false)
            }
            ExprNode::OpAssign { target: LValue::Var { name, .. }, op: crate::expr::OpAssignOp::OrOr, value } => {
                let current = env.get(name).cloned().ok_or_else(|| format!("`{}` is not bound", name.as_str()))?;
                match self.truthy(&current) {
                    Some(true) => {}
                    Some(false) => {
                        let v = self.eval(value, env)?;
                        env.insert(name.clone(), v);
                    }
                    None => return Err("a `||=` depends on a value known only when it runs".into()),
                }
                Ok(false)
            }
            ExprNode::If { cond, then_branch, else_branch } => match {
                let v = self.eval(cond, env)?;
                self.truthy(&v)
            } {
                Some(true) => self.exec(then_branch, env, depth),
                Some(false) => self.exec(else_branch, env, depth),
                None => Err("a condition depends on a value known only when it runs".into()),
            },
            ExprNode::Lit { value: Literal::Nil } => Ok(false),
            ExprNode::Send { recv, method, args, block, .. } if recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) => {
                match method.as_str() {
                    "define_method" | "define_singleton_method" => {
                        if self.on_singleton && method.as_str() == "define_singleton_method" {
                            return Err("it defines a method on the singleton class's own singleton".into());
                        }
                        let receiver = if method.as_str() == "define_method" && !self.on_singleton { MethodReceiver::Instance } else { MethodReceiver::Class };
                        // `define_method(:label, Mod.instance_method(:label))`: a copy of the app module's method.
                        if let [name, value] = args.as_slice()
                            && block.is_none()
                            && receiver == MethodReceiver::Instance
                        {
                            return self.define_from_instance_method(name, value, env).map(|()| false);
                        }
                        let [name] = args.as_slice() else { return Err("a definition is given other than one name".into()) };
                        let Some(block) = block else { return Err("a definition has no block".into()) };
                        // `define_method(name) { |*args| instance_exec(*args, &body) }` of a lambda the macro was given: a
                        // method takes what the lambda takes, checks their number as it does, and runs it on the same object.
                        if self.method_def(&Symbol::from("instance_exec")).is_none()
                            && let Some(lambda) = runs_with_its_arguments(block).and_then(|body| self.held_lambda(body, env))
                            // Not one that takes a block: the method would be handed its caller's, which `instance_exec` is not.
                            && matches!(&*lambda.node, ExprNode::Lambda { block_param: None, .. })
                        {
                            let name = lit(name.span, Literal::Sym { value: self.literal_name(name, env)? });
                            return self.define(receiver, &name, &lambda, &Env::default()).map(|()| false);
                        }
                        if !definition_syntax_kept(st, self.sources) {
                            return Err("a definition uses syntax the expansion would erase".into());
                        }
                        self.define(receiver, name, block, env).map(|()| false)
                    }
                    "const_set" if block.is_none()
                        && let [name, value] = args.as_slice()
                        && let ExprNode::Var { name: var, .. } = &*value.node
                        && self.pending_classes.contains_key(var) =>
                    {
                        let constant = match self.fold(name, env) {
                            Some(Val::Lit(e)) => match &*e.node {
                                ExprNode::Lit { value: Literal::Str { value } } => Symbol::from(value.as_str()),
                                ExprNode::Lit { value: Literal::Sym { value } } => value.clone(),
                                _ => return Err("it names a class other than with a String or Symbol".into()),
                            },
                            _ => return Err("it names a class with a name known only when it runs".into()),
                        };
                        if !constant.as_str().starts_with(|c: char| c.is_ascii_uppercase()) || !constant.as_str().chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                            return Err(format!("`{}` is not a constant name", constant.as_str()));
                        }
                        if self.made_classes.iter().any(|(c, _, _)| c == &constant) {
                            return Err(format!("it names `{}` twice", constant.as_str()));
                        }
                        let (base, body) = self.pending_classes.remove(var).expect("checked above");
                        self.made_classes.push((constant.clone(), base, body));
                        env.insert(var.clone(), Val::Lit(const_read(st.span, constant)));
                        Ok(false)
                    }
                    "alias_method" => {
                        let [new_name, old_name] = args.as_slice() else { return Err("an alias is not given two names".into()) };
                        let new_name = self.literal_name(new_name, env)?;
                        let old_name = self.literal_name(old_name, env)?;
                        self.aliases.push((new_name, old_name, st.span));
                        Ok(false)
                    }
                    "raise" | "fail" => Err("it raises".into()),
                    "public" | "private" | "protected" if block.is_none() && !args.is_empty() => {
                        let visibility = match method.as_str() {
                            "public" => MethodVisibility::Public,
                            "private" => MethodVisibility::Private,
                            _ => MethodVisibility::Protected,
                        };
                        for a in args {
                            let name = self.literal_name(a, env)?;
                            let defined = match &self.target {
                                Some(target) => self.foreign.iter_mut().filter(|(t, _)| t == target).map(|(_, m)| m).find(|m| m.name == name && m.receiver == MethodReceiver::Instance),
                                None => self.methods.iter_mut().find(|m| m.name == name && m.receiver == MethodReceiver::Instance),
                            };
                            let Some(m) = defined else { return Err(format!("it sets the visibility of `{}`, which it did not define", name.as_str())) };
                            m.visibility = visibility;
                        }
                        Ok(false)
                    }
                    "class_eval" | "class_exec" | "module_eval" if args.is_empty() => {
                        let Some(b) = block else { return Err("a `class_eval` has neither a block nor a String".into()) };
                        let ExprNode::Lambda { params, rest_param: None, body, .. } = &*b.node else {
                            return Err("a `class_eval` block takes parameters".into());
                        };
                        if !params.is_empty() {
                            return Err("a `class_eval` block takes parameters".into());
                        }
                        let statements: Vec<Expr> = match &*body.node {
                            ExprNode::Seq { exprs } => exprs.clone(),
                            _ => vec![body.clone()],
                        };
                        for statement in &statements {
                            // Not refused as a nested `def`: inside the class's own `class_eval` it is the class's method, as written.
                            if let Some(def) = statement.nested_def() {
                                let mut def = def.clone();
                                def.enclosing_class = Some(self.owner.clone());
                                self.keep(def);
                                continue;
                            }
                            if self.exec(statement, env, depth)? {
                                return Ok(true);
                            }
                        }
                        Ok(false)
                    }
                    "class_eval" | "module_eval" if block.is_none() && !args.is_empty() => {
                        let (string, ids) = self.name_own_object_id(&args[0]);
                        let Some(Val::Lit(code)) = self.fold(&string, env) else {
                            return Err("it `class_eval`s a String known only when it runs".into());
                        };
                        let ExprNode::Lit { value: Literal::Str { value: code } } = &*code.node else {
                            return Err("it `class_eval`s other than a String".into());
                        };
                        let Some(items) = replay_text(code, &ClassId(self.owner.clone()), &mut indexmap::IndexMap::new()) else {
                            return Err("the String it `class_eval`s is not a class body this can read".into());
                        };
                        // Each id has to have been read as code: in a quoted String it would be the name, not the number.
                        if own_object_ids(&items, self.owner.as_str()) < ids {
                            return Err("it `class_eval`s a String known only when it runs".into());
                        }
                        if !self.on_model {
                            for item in items {
                                match item {
                                    ModelBodyItem::Method { method, .. } => self.keep(method),
                                    ModelBodyItem::Unknown { expr, .. }
                                        if matches!(&*expr.node, ExprNode::Assign { target: LValue::Ivar { .. }, .. }) =>
                                    {
                                        self.declare(expr)
                                    }
                                    _ => return Err("it `class_eval`s a String that does more than define methods".into()),
                                }
                            }
                            return Ok(false);
                        }
                        self.evaluated.push(code.clone());
                        Ok(false)
                    }
                    "include" | "extend"
                        if block.is_none() && !args.is_empty() && args.iter().all(|a| matches!(&*a.node, ExprNode::Const { .. })) =>
                    {
                        let mut statement = st.clone();
                        if let ExprNode::Send { args, .. } = &mut *statement.node {
                            for arg in args.iter_mut() {
                                let ExprNode::Const { path } = &mut *arg.node else { continue };
                                let Some(resolved) = self.resolve_module(path) else {
                                    return Err(format!(
                                        "its `{}` is not a module this program defines",
                                        path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::")
                                    ));
                                };
                                let full = resolved.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
                                if method.as_str() == "include" {
                                    self.included.push(full);
                                } else if let Some(methods) = self.module_methods.get(&full) {
                                    for m in methods {
                                        let mut def = m.clone();
                                        def.receiver = MethodReceiver::Class;
                                        self.extended.entry(def.name.clone()).or_insert(def);
                                    }
                                }
                                *path = resolved;
                            }
                        }
                        self.declare(statement);
                        Ok(false)
                    }
                    name if name.ends_with('=')
                        && !matches!(name, "==" | "!=" | "<=" | ">=" | "===")
                        && recv.is_some()
                        && block.is_none()
                        && args.len() == 1
                        // Not run when the class's own `extend` brought the writer: the model replays the write, which calls it there (ancestry's `orphan_strategy=`).
                        && self.table.get(method).is_none_or(attr_writer) =>
                    {
                        let v = self.eval(&args[0], env)?;
                        let read = self.read(&v, args[0].span);
                        let attr = Symbol::from(name.trim_end_matches('='));
                        self.class_attrs.insert(attr.clone(), v);
                        // Not replayed as the call: the writer is the macro module's, which sets the class's own `@x`.
                        if let Some(def) = self.method_def(method)
                            && let Some(ivar) = writer_ivar(def)
                        {
                            let value = match self.class_attrs.get(&attr) {
                                Some(Val::Lit(e)) => e.clone(),
                                _ => read,
                            };
                            self.out.push(Expr::new(st.span, ExprNode::Assign { target: LValue::Ivar { name: ivar }, value }));
                            return Ok(false);
                        }
                        // The first write after the declaration is its default, which the model's cattr reads as one
                        if let Some(index) = self.unset_cattrs.remove(&attr)
                            && let ExprNode::Send { args, .. } = &mut *self.out[index].node
                        {
                            let key = lit(read.span, Literal::Sym { value: Symbol::from("default") });
                            args.push(Expr::new(read.span, ExprNode::Hash { entries: vec![(key, read)], kwargs: true }));
                            return Ok(false);
                        }
                        let mut assigned = st.clone();
                        if let ExprNode::Send { args, .. } = &mut *assigned.node {
                            args[0] = read;
                        }
                        self.declare(assigned);
                        Ok(false)
                    }
                    // Not expanded: a dedicated lowering claims such an installer (`has_markdown`), and a name it cannot read fails closed.
                    "has_one" | "has_many" | "belongs_to" | "has_and_belongs_to_many" | "scope"
                        if args.first().is_some_and(|a| matches!(&*a.node, ExprNode::Send { recv: Some(r), method, .. }
                            if method.as_str() == "to_sym" && matches!(&*r.node, ExprNode::StringInterp { .. }))) =>
                    {
                        Err(format!("it declares a `{}` whose name is built from its arguments", method.as_str()))
                    }
                    name if CLASS_BODY_DECLARATIONS.contains(&name)
                        && (block.is_none() || BLOCK_CLASS_BODY_DECLARATIONS.contains(&name))
                        && !self.ambiguous_methods.contains(method)
                        && self.method_def(method).is_none() =>
                    {
                        if let Some(blk) = block {
                            if block_writes_local(st, env, false) {
                                return Err(format!("a `{}` block changes a local it captures", method.as_str()));
                            }
                            self.record_deferred_captures(blk, env);
                        }
                        let declared = self.substitute(st, env, &HashSet::default())?;
                        if matches!(name, "cattr_accessor" | "cattr_reader" | "mattr_accessor" | "mattr_reader")
                            && let ExprNode::Send { args, .. } = &*declared.node
                            && let [arg] = args.as_slice()
                            && let ExprNode::Lit { value: Literal::Sym { value } } = &*arg.node
                        {
                            self.unset_cattrs.insert(value.clone(), self.out.len());
                        }
                        self.declare(declared);
                        Ok(false)
                    }
                    _ if self.ambiguous_methods.contains(method) => Err(format!(
                        "`{}` has a class-method override whose availability at this call site cannot be established",
                        method.as_str()
                    )),
                    // `insert new(hash)` (active_hash's `data=`): a call that defines nothing, on what is known only when it
                    // runs, is that call in the calling class's body, as the macro makes it there.
                    _ if self.method_def(method).is_some()
                        && self.target.is_none()
                        && block.is_none()
                        && !reaches_definition(method, self.table, 0)
                        && args.iter().any(|a| self.fold(a, env).is_none()) =>
                    {
                        let mut replayed = self.substitute(st, env, &HashSet::default())?;
                        replayed.decisions |= crate::expr::REPLAYED_CLASS_BODY;
                        self.out.push(replayed);
                        Ok(false)
                    }
                    _ if self.method_def(method).is_some() => {
                        let args: Vec<Expr> = args.clone();
                        // A block forwarded on (`&definition`) is the one this run holds; a literal one is passed as written.
                        let block = match block.as_ref().map(|b| &*b.node) {
                            None => None,
                            Some(ExprNode::Var { name, .. }) => match env.get(name) {
                                Some(Val::Lit(held)) if matches!(&*held.node, ExprNode::Lambda { .. }) => Some(held.clone()),
                                Some(Val::Lit(held)) if matches!(&*held.node, ExprNode::Lit { value: Literal::Nil }) => None,
                                _ => return Err(format!("it passes `{}` a block known only when it runs", method.as_str())),
                            },
                            Some(ExprNode::Lambda { .. }) => Some(self.substitute(block.as_ref().unwrap(), env, &HashSet::default())?),
                            Some(_) => return Err(format!("it passes `{}` a block known only when it runs", method.as_str())),
                        };
                        self.call(method, &args, block.as_ref(), env, depth + 1).map(|()| false)
                    }
                    _ => Err(format!("it calls `{}`", method.as_str())),
                }
            }
            ExprNode::Assign { target: LValue::Attr { recv, name }, value } if matches!(&*recv.node, ExprNode::SelfRef) => {
                let v = self.eval(value, env)?;
                let read = self.read(&v, value.span);
                self.class_attrs.insert(name.clone(), v);
                let mut assigned = st.clone();
                if let ExprNode::Assign { value, .. } = &mut *assigned.node {
                    *value = read;
                }
                self.declare(assigned);
                Ok(false)
            }
            // `array << key` on a local the run holds as a literal Array: the element joins it.
            ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                if matches!(method.as_str(), "<<" | "push")
                    && let ExprNode::Var { name, .. } = &*r.node
                    && let Some(Val::Lit(held)) = env.get(name).cloned()
                    && let ExprNode::Array { elements, style } = &*held.node =>
            {
                if self.shared(name, held.span, env) {
                    return Err(format!("a `{}` changes an Array another name holds", method.as_str()));
                }
                let mut elements = elements.clone();
                for a in args {
                    let Some(Val::Lit(v)) = self.fold(a, env) else { return Err(format!("a `{}` adds a value known only when it runs", method.as_str())) };
                    elements.push(v);
                }
                env.insert(name.clone(), Val::Lit(Expr::new(held.span, ExprNode::Array { elements, style: style.clone() })));
                Ok(false)
            }
            // `row.symbolize_keys!` / `stringify_keys!` on a local literal Hash: its keys as Ruby rewrites them.
            ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                if matches!(method.as_str(), "symbolize_keys!" | "stringify_keys!" | "deep_symbolize_keys!")
                    && args.is_empty()
                    && let ExprNode::Var { name, .. } = &*r.node
                    && let Some(Val::Lit(held)) = env.get(name).cloned()
                    && let ExprNode::Hash { entries, kwargs } = &*held.node =>
            {
                let mut changed = false;
                let rewritten = rewrite_keys(entries, method.as_str() != "stringify_keys!", method.as_str() == "deep_symbolize_keys!", &mut changed)?;
                if !changed {
                    return Ok(false);
                }
                if self.shared(name, held.span, env) {
                    return Err(format!("a `{}` changes a Hash another name holds", method.as_str()));
                }
                env.insert(name.clone(), Val::Lit(Expr::new(held.span, ExprNode::Hash { entries: rewritten, kwargs: *kwargs })));
                Ok(false)
            }
            ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                if matches!(method.as_str(), "reverse_merge!" | "merge!" | "update")
                    && let ExprNode::Var { name, .. } = &*r.node
                    && let [other] = args.as_slice() =>
            {
                let (Some(Val::Lit(mine)), Some(Val::Lit(theirs))) = (env.get(name).cloned(), self.fold(other, env)) else {
                    return Err(format!("a `{}` merges a value known only when it runs", method.as_str()));
                };
                let (ExprNode::Hash { entries: mine_entries, kwargs }, ExprNode::Hash { entries: their_entries, .. }) = (&*mine.node, &*theirs.node) else {
                    return Err(format!("a `{}` merges other than two Hashes", method.as_str()));
                };
                let mut merged = mine_entries.clone();
                let mut changed = false;
                for (k, v) in their_entries {
                    let ExprNode::Lit { value: key } = &*k.node else { return Err("a merged key is not a literal".into()) };
                    let mut at = None;
                    for (i, (mk, _)) in merged.iter().enumerate() {
                        let ExprNode::Lit { value: mkey } = &*mk.node else { return Err("a merged key is not a literal".into()) };
                        if literal_eq(mkey, key).ok_or_else(|| "a merged key is not comparable".to_string())? {
                            at = Some(i);
                        }
                    }
                    match (at, method.as_str()) {
                        (Some(_), "reverse_merge!") => {}
                        (Some(i), _) => {
                            merged[i].1 = v.clone();
                            changed = true;
                        }
                        (None, _) => {
                            merged.push((k.clone(), v.clone()));
                            changed = true;
                        }
                    }
                }
                if changed && self.shared(name, mine.span, env) {
                    return Err(format!("a `{}` changes a Hash another name holds", method.as_str()));
                }
                env.insert(name.clone(), Val::Lit(Expr::new(mine.span, ExprNode::Hash { entries: merged, kwargs: *kwargs })));
                Ok(false)
            }
            // `singleton_class.alias_method :_raw_x, :x` of a class method this run defined: a copy of it as defined now,
            // which Ruby's alias keeps when the name is defined again.
            ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                if method.as_str() == "alias_method"
                    && self.target.is_none()
                    && matches!(&*r.node, ExprNode::Send { recv: None, method: sc, args: a, block: None, .. } if sc.as_str() == "singleton_class" && a.is_empty()) =>
            {
                let [new_name, old_name] = args.as_slice() else { return Err("an alias is not given two names".into()) };
                let new_name = self.literal_name(new_name, env)?;
                let old_name = self.literal_name(old_name, env)?;
                let Some(old) = self.methods.iter().rev().find(|m| m.receiver == MethodReceiver::Class && m.name == old_name).cloned() else {
                    return Err(format!("it aliases `{}`, which it did not define", old_name.as_str()));
                };
                self.keep(MethodDef { name: new_name, ..old });
                Ok(false)
            }
            // Not replayed as written: in the model's body `@@x` would name the model's class variable, not the macro module's.
            ExprNode::Send { recv: Some(r), method, args, block: None, parenthesized }
                if let ExprNode::Var { name, .. } = &*r.node
                    && name.as_str().starts_with("@@") =>
            {
                let module = self.scope.clone().ok_or_else(|| "it writes a class variable outside a module".to_string())?;
                // The class's own macro run in its own body: `@@x` there is the class's, as written.
                if module == self.owner && self.target.is_none() {
                    let mut folded = Vec::new();
                    for a in args {
                        match self.eval(a, env)? {
                            Val::Lit(e) => folded.push(e),
                            v => folded.push(self.read(&v, a.span)),
                        }
                    }
                    let mut statement = Expr::new(st.span, ExprNode::Send { recv: Some(r.clone()), method: method.clone(), args: folded, block: None, parenthesized: *parenthesized });
                    statement.decisions |= crate::expr::REPLAYED_CLASS_BODY;
                    self.out.push(statement);
                    return Ok(false);
                }
                let reader = self
                    .cvar_readers
                    .get(&(module.as_str().to_string(), name.as_str().to_string()))
                    .ok_or_else(|| format!("its module has no reader for `{}`", name.as_str()))?;
                let mut folded = Vec::new();
                for a in args {
                    match self.eval(a, env)? {
                        Val::Lit(e) => folded.push(e),
                        v => folded.push(self.read(&v, a.span)),
                    }
                }
                let path = std::iter::once(Symbol::from("")).chain(module.as_str().split("::").map(Symbol::from)).collect();
                let mut owner = Expr::new(r.span, ExprNode::Const { path });
                owner.decisions |= crate::expr::GENERATED_CONST_REF;
                let recv = Expr::new(r.span, ExprNode::Send { recv: Some(owner), method: reader.clone(), args: Vec::new(), block: None, parenthesized: false });
                let mut statement = Expr::new(st.span, ExprNode::Send { recv: Some(recv), method: method.clone(), args: folded, block: None, parenthesized: *parenthesized });
                statement.decisions |= crate::expr::REPLAYED_CLASS_BODY;
                self.out.push(statement);
                Ok(false)
            }
            // `singleton_class.instance_eval do define_method … end` (active_hash's `the_meta_class`): the methods are the
            // calling class's own class methods.
            ExprNode::Send { recv: Some(r), method, args, block: Some(b), .. }
                if matches!(method.as_str(), "instance_eval" | "class_eval" | "class_exec")
                    && args.is_empty()
                    && self.target.is_none()
                    && self.singleton_of_self(r) =>
            {
                let ExprNode::Lambda { params, rest_param: None, body, .. } = &*b.node else {
                    return Err(format!("a `{}` block takes parameters", method.as_str()));
                };
                if !params.is_empty() {
                    return Err(format!("a `{}` block takes parameters", method.as_str()));
                }
                let outer = std::mem::replace(&mut self.on_singleton, true);
                let (emitted, attrs) = (self.out.len(), self.class_attrs.len());
                let ran = self.exec(body, env, depth);
                self.on_singleton = outer;
                // Not the class's state: Ruby writes it on the singleton class, which the expansion does not model.
                if self.out.len() != emitted || self.class_attrs.len() != attrs {
                    return Err("it writes state on the singleton class".into());
                }
                ran
            }
            // `builder_class.instance_eval do define_method … end`: the methods are that class's.
            ExprNode::Send { recv: Some(r), method, args, block: Some(b), .. }
                if matches!(method.as_str(), "instance_eval" | "class_eval" | "class_exec" | "module_eval")
                    && args.is_empty()
                    && !matches!(&*r.node, ExprNode::SelfRef) =>
            {
                let Some(Val::Lit(class)) = self.fold(r, env) else { return Err(format!("it `{}`s on a value known only when it runs", method.as_str())) };
                let ExprNode::Const { path } = &*class.node else { return Err(format!("it `{}`s on other than a class", method.as_str())) };
                let full = self.resolve_from_owner(path).ok_or_else(|| format!("it `{}`s on a class this program does not define", method.as_str()))?;
                let ExprNode::Lambda { params, rest_param: None, body, .. } = &*b.node else {
                    return Err(format!("a `{}` block takes parameters", method.as_str()));
                };
                if !params.is_empty() {
                    return Err(format!("a `{}` block takes parameters", method.as_str()));
                }
                let outer = self.target.replace(full);
                let ran = self.exec(body, env, depth);
                self.target = outer;
                ran
            }
            // A loop over what the macro was given: each element runs the block, as Ruby does.
            ExprNode::Send { recv: Some(r), method, args, block: Some(b), .. }
                if matches!(method.as_str(), "each" | "each_pair") && args.is_empty() =>
            {
                let Some(Val::Lit(over)) = self.fold(r, env) else { return Err("it loops over a value known only when it runs".into()) };
                let ExprNode::Lambda { params, rest_param: None, body, .. } = &*b.node else { return Err("a loop's block takes other than plain parameters".into()) };
                let rows: Vec<Vec<Expr>> = match &*over.node {
                    ExprNode::Hash { entries, .. } => entries.iter().map(|(k, v)| vec![k.clone(), v.clone()]).collect(),
                    ExprNode::Array { elements, .. } => elements.iter().map(|e| vec![e.clone()]).collect(),
                    _ => return Err("it loops over a value that is not a literal Hash or Array".into()),
                };
                // Not a key: Ruby hands a one-parameter block over a Hash the `[key, value]` pair
                if matches!(&*over.node, ExprNode::Hash { .. }) && params.len() != 2 {
                    return Err("a loop over a Hash binds other than its key and value".into());
                }
                for row in rows {
                    if params.len() > row.len() {
                        return Err("a loop's block takes more parameters than each element has".into());
                    }
                    let mut inner = env.clone();
                    for (param, value) in params.iter().zip(row.iter()) {
                        inner.insert(param.clone(), Val::Lit(value.clone()));
                    }
                    let returned = self.exec(body, &mut inner, depth)?;
                    // The block closes over the outer locals: what it wrote to one (`array << key`) the loop keeps.
                    for (name, value) in inner {
                        if !params.contains(&name) && env.contains_key(&name) {
                            env.insert(name, value);
                        }
                    }
                    if returned {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            // `steps << …` where `steps` is the class's `@steps ||= []`: its state, through its reader, in the calling class's body.
            ExprNode::Send { recv: Some(r), block: None, .. } if self.reads_class_state(r) => {
                let mut substituted = self.substitute(st, env, &HashSet::default())?;
                substituted.decisions |= crate::expr::REPLAYED_CLASS_BODY;
                self.out.push(substituted);
                self.forget_changed(r, env);
                Ok(false)
            }
            // `self.x |= names` (or `self.default_attributes ||= {}` of active_hash's `field`): run in the calling class's
            // body, where the reader answers what the class inherits.
            ExprNode::OpAssign { target: LValue::Attr { recv, name }, op: crate::expr::OpAssignOp::BitOr | crate::expr::OpAssignOp::Add | crate::expr::OpAssignOp::OrOr, .. }
                if matches!(&*recv.node, ExprNode::SelfRef) =>
            {
                // Not inside another class's `instance_eval`: replayed here it would change the caller's attribute.
                if self.target.is_some() {
                    return Err(format!("it changes `{}` on another class", name.as_str()));
                }
                let mut substituted = self.substitute(st, env, &HashSet::default())?;
                self.class_attrs.remove(name);
                // A later write is no longer the declaration's default: it runs after this one.
                self.unset_cattrs.remove(name);
                substituted.decisions |= crate::expr::REPLAYED_CLASS_BODY;
                self.out.push(substituted);
                Ok(false)
            }
            // `self.default_attributes[name] = value`: a change to what the class's own attribute holds, run in the
            // calling class's body.
            ExprNode::Send { recv: Some(r), method, block: None, .. }
                if matches!(method.as_str(), "[]=" | "<<" | "push" | "merge!" | "store")
                    && self.target.is_none()
                    && matches!(&*r.node, ExprNode::Send { recv: Some(owner), args, block: None, .. }
                        if matches!(&*owner.node, ExprNode::SelfRef) && args.is_empty()) =>
            {
                let mut substituted = self.substitute(st, env, &HashSet::default())?;
                substituted.decisions |= crate::expr::REPLAYED_CLASS_BODY;
                self.out.push(substituted);
                self.forget_changed(r, env);
                Ok(false)
            }
            // The class's own state: run where the macro runs, in the calling class's body.
            _ if touches_class_state(st) => {
                let substituted = self.substitute(st, env, &HashSet::default())?;
                self.out.push(substituted);
                Ok(false)
            }
            // The macro's own answer (`name` as its last line), which the class body drops.
            ExprNode::Var { .. } => Ok(false),
            _ => Err(format!("a statement is not one it can run: {}", describe(st))),
        }
    }

    // Rooted, not as written: the model's body would read `Role` as its own app's constant, not the macro module's.
    fn resolve_module(&self, path: &[Symbol]) -> Option<Vec<Symbol>> {
        let rooted = path.first().is_some_and(|s| s.as_str().is_empty());
        let written = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
        let full = |name: &str| std::iter::once(Symbol::from("")).chain(name.split("::").map(Symbol::from)).collect();
        if !rooted {
            let mut scope = self.scope.as_ref().map(|s| s.as_str().to_string());
            while let Some(outer) = scope {
                let candidate = format!("{outer}::{written}");
                if self.known.contains(&candidate) {
                    return Some(full(&candidate));
                }
                scope = outer.rsplit_once("::").map(|(o, _)| o.to_string());
            }
        }
        self.known.contains(&written).then(|| full(&written))
    }

    // Where the class body that set it reads the name: nested under the caller, then each enclosing namespace.
    fn resolve_from_owner(&self, path: &[Symbol]) -> Option<String> {
        let rooted = path.first().is_some_and(|s| s.as_str().is_empty());
        let written = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
        let mut scope = (!rooted).then(|| self.owner.as_str().to_string());
        while let Some(outer) = scope {
            let candidate = format!("{outer}::{written}");
            if self.known.contains(&candidate) {
                return Some(candidate);
            }
            scope = outer.rsplit_once("::").map(|(o, _)| o.to_string());
        }
        self.known.contains(&written).then_some(written)
    }

    /// `#{self.object_id}` in a String about to be `class_eval`ed (CarrierWave's `add_config`): the number is not known
    /// here, so the text asks the class for it by name. Returns the String and how many ids it named.
    fn name_own_object_id(&self, string: &Expr) -> (Expr, usize) {
        let mut string = string.clone();
        let mut ids = 0;
        if let ExprNode::StringInterp { parts } = &mut *string.node {
            for part in parts {
                if let crate::expr::InterpPart::Expr { expr } = part
                    && matches!(&*expr.node, ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                        if matches!(&*r.node, ExprNode::SelfRef) && method.as_str() == "object_id" && args.is_empty())
                {
                    *part = crate::expr::InterpPart::Text { value: format!("::{}.object_id", self.owner.as_str()) };
                    ids += 1;
                }
            }
        }
        (string, ids)
    }

    fn declare(&mut self, statement: Expr) {
        self.replayed.insert(self.out.len());
        self.out.push(statement);
    }

    fn literal_name(&mut self, name: &Expr, env: &Env) -> Result<Symbol, String> {
        match self.fold(name, env) {
            Some(Val::Lit(e)) => match &*e.node {
                ExprNode::Lit { value: Literal::Sym { value } } => Ok(value.clone()),
                ExprNode::Lit { value: Literal::Str { value } } => Ok(Symbol::from(value.as_str())),
                _ => Err("a defined name is not a name".into()),
            },
            _ => Err("a defined name is known only when it runs".into()),
        }
    }

    /// `define_method(name, Mod.instance_method(name2))` where `Mod` is an app
    /// module that defines `name2`: that method's `def`, copied in as `name`.
    fn define_from_instance_method(&mut self, name: &Expr, value: &Expr, env: &Env) -> Result<(), String> {
        let ExprNode::Send { recv: Some(module), method, args, block: None, .. } = &*value.node else {
            return Err("a definition is given other than one name".into());
        };
        let [source] = args.as_slice() else { return Err("a definition is given other than one name".into()) };
        if method.as_str() != "instance_method" {
            return Err("a definition is given other than one name".into());
        }
        let path = match self.fold(module, env) {
            Some(Val::Lit(e)) => match &*e.node {
                ExprNode::Const { path } => path.clone(),
                _ => return Err("an `instance_method` receiver is not a module".into()),
            },
            _ => return Err("an `instance_method` receiver is known only when it runs".into()),
        };
        let written = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
        let Some(resolved) = self.resolve_module(&path) else {
            return Err(format!("its `{written}` is not a module this program defines"));
        };
        let full = resolved.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
        let source = self.literal_name(source, env)?;
        let name = self.literal_name(name, env)?;
        if !valid_def_name(&name) {
            return Err(format!("`{}` is not a method name", name.as_str()));
        }
        let Some(found) = self.module_methods.get(&full).and_then(|methods| methods.iter().find(|m| m.name == source)) else {
            return Err(format!("`{full}` defines no `{}`", source.as_str()));
        };
        let mut def = found.clone();
        def.name = name;
        def.receiver = MethodReceiver::Instance;
        def.enclosing_class = Some(self.owner.clone());
        self.keep(def);
        Ok(())
    }

    /// Defines `def` on the class, where the run is now.
    fn keep(&mut self, def: MethodDef) {
        let now = self.out.len();
        let before = self.defined_after.insert((def.name.clone(), def.receiver), now);
        if let Some(earlier) = self.methods.iter().position(|m| m.name == def.name && m.receiver == def.receiver) {
            let earlier = self.methods.remove(earlier);
            if let Some(before) = before.filter(|before| *before < now) {
                self.replaced.push((before, earlier));
            }
        }
        self.methods.push(def);
    }

    /// How many of the run's statements ran before it defined `method`: all, for one not read from the run itself.
    fn ran_before(&self, method: &MethodDef) -> usize {
        self.defined_after.get(&(method.name.clone(), method.receiver)).copied().unwrap_or(self.out.len())
    }

    fn define(&mut self, receiver: MethodReceiver, name: &Expr, block: &Expr, env: &Env) -> Result<(), String> {
        let name = self.literal_name(name, env)?;
        if !valid_def_name(&name) {
            return Err(format!("`{}` is not a method name", name.as_str()));
        }
        // `define_method(name, &Ractor.shareable_proc { … })` defines what its block does; the `def` it becomes is shareable.
        let block = crate::expr::ractor_shareable_proc_block(block).filter(|_| receiver == MethodReceiver::Instance).unwrap_or(block);
        let ExprNode::Lambda { params, rest_param, extra_params, block_param, body, .. } = &*block.node else {
            return Err("a definition's block is not a block".into());
        };
        let mut shadow = block_params(block);
        collect_locals(body, &mut shadow);
        if let Some(captured) = env.keys().find(|k| shadow.contains(*k) && assigns(body, k)) {
            return Err(format!("the defined `{}` reassigns its captured `{}`", name.as_str(), captured.as_str()));
        }
        self.record_deferred_captures(block, env);
        let mut method_params: Vec<Param> = params.iter().map(|p| plain_param(p.clone())).collect();
        if let Some(rest) = rest_param {
            let mut p = plain_param(rest.clone());
            p.rest = true;
            method_params.push(p);
        }
        for p in extra_params {
            let mut p = p.clone();
            if let Some(d) = &p.default {
                p.default = Some(self.substitute(d, env, &HashSet::default())?);
            }
            method_params.push(p);
        }
        let body = self.substitute(body, env, &shadow)?;
        // Ruby makes these private whatever defines them.
        let visibility = if receiver == MethodReceiver::Instance && matches!(name.as_str(), "initialize" | "initialize_copy" | "initialize_dup" | "initialize_clone") {
            MethodVisibility::Private
        } else {
            MethodVisibility::Public
        };
        let def = MethodDef {
            name,
            receiver,
            visibility,
            params: method_params,
            unsupported_formals: None,
            has_anonymous_block: false,
            block_param: block_param.clone().map(plain_param),
            name_span: block.span,
            body,
            signature: None,
            effects: Default::default(),
            enclosing_class: Some(self.target.as_deref().map(Symbol::from).unwrap_or_else(|| self.owner.clone())),
            // A `def`, whatever macro defined it: not the accessor kind of some other class method in the table.
            kind: crate::dialect::AccessorKind::Method,
            is_async: false,
            mutates_self: false,
        };
        match &self.target {
            Some(target) => self.foreign.push((target.clone(), def)),
            None => self.keep(def),
        }
        Ok(())
    }

    /// What the macro computes from `e`, folded where its inputs are
    /// literal, otherwise assigned to a constant at this point.
    fn eval(&mut self, e: &Expr, env: &Env) -> Result<Val, String> {
        if let Some(v) = self.fold(e, env) {
            return Ok(v);
        }
        // `option :x, default: lambda { … }`, and rows of them (active_hash's `data=`): the keys stay readable, a value no
        // fold reaches is the constant it is assigned to.
        if self.keys_fold(e, env) && !block_writes_local(e, env, true) {
            return Ok(Val::Lit(self.eval_keyed(e, env)?));
        }
        // Not run apart from the locals it captures: the slot reads a copy of them, and the run would not see the write.
        if block_writes_local(e, env, false) {
            return Err("a block whose value is known only when it runs changes a local it captures".into());
        }
        let value = self.substitute(e, env, &HashSet::default())?;
        let truthy = matches!(&*value.node, ExprNode::Hash { .. } | ExprNode::Array { .. } | ExprNode::StringInterp { .. } | ExprNode::Lambda { .. }).then_some(true);
        let lambda = (matches!(&*value.node, ExprNode::Lambda { .. }) && moves_into_a_method(&value, self.sources)).then(|| value.clone());
        let name = self.slot(value);
        if let Some(lambda) = lambda {
            self.lambdas.insert(name.clone(), lambda);
        }
        Ok(Val::Slot { name, truthy })
    }

    fn fold(&mut self, e: &Expr, env: &Env) -> Option<Val> {
        match &*e.node {
            ExprNode::Lit { .. } | ExprNode::SelfRef => Some(Val::Lit(e.clone())),
            // A module this program defines is itself (`borrow(Gadget, :label)`).
            ExprNode::Const { path } if self.resolve_module(path).is_some() => Some(Val::Lit(e.clone())),
            // A constant of the class's line assigned a literal list (rails-settings-cached's `PROTECTED_KEYS`), as the
            // guard that reads it sees it.
            ExprNode::Const { path } if let [name] = path.as_slice()
                && let Some(value) = self.constant_owners.lookup(self.scope.as_ref(), name) =>
            {
                Some(Val::Lit(Expr { span: e.span, ..value.clone() }))
            }
            ExprNode::Var { name, .. } => env.get(name).cloned(),
            ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                if args.is_empty()
                    && let ExprNode::Const { path } = &*r.node
                    && let Some(value) = self.frozen.get(&(
                        path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::"),
                        method.clone(),
                    )) =>
            {
                Some(Val::Lit(Expr { span: e.span, ..value.clone() }))
            }
            // `mattr_reader(:builder_class) { Builder }`: the class the reader's class variable was set to.
            ExprNode::Send { recv, method, args, block: None, .. }
                if args.is_empty()
                    && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
                    && let Some(def) = self.method_def(method)
                    && def.params.is_empty()
                    && let ExprNode::Var { name, .. } = &*match &*def.body.node {
                        ExprNode::Seq { exprs } if exprs.len() == 1 => &exprs[0],
                        _ => &def.body,
                    }
                    .node
                    && let Some(value) = self.cvars.get(name) =>
            {
                Some(Val::Lit(Expr { span: e.span, ..value.clone() }))
            }
            ExprNode::Send { recv: None, method, args, block: None, .. }
                if method.as_str() == "block_given?" && args.is_empty() && self.method_def(method).is_none() =>
            {
                Some(Val::Lit(lit(e.span, Literal::Bool { value: self.block_given })))
            }
            // The class's own side as its body has it at this call: what the expansion defined so far. Not answered for a
            // name a class method of the source or a builtin may hold, nor past an ancestor this program does not define.
            ExprNode::Send { recv, method, args, block: None, .. }
                if method.as_str() == "respond_to?"
                    && self.target.is_none()
                    && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
                    && self.method_def(method).is_none()
                    && let [arg] = args.as_slice()
                    && let Some(Val::Lit(name)) = self.fold(arg, env)
                    && let ExprNode::Lit { value: Literal::Sym { value: name } } = &*name.node =>
            {
                if self.class_defined.contains(name) || self.methods.iter().any(|m| m.receiver == MethodReceiver::Class && &m.name == name) {
                    return Some(Val::Lit(lit(e.span, Literal::Bool { value: true })));
                }
                if !self.class_side_known
                    || self.table.contains_key(name)
                    || self.extended.contains_key(name)
                    || self.table.contains_key(&Symbol::from("respond_to_missing?"))
                    || crate::ruby_core::CLASS_METHODS.contains(&name.as_str())
                {
                    return None;
                }
                Some(Val::Lit(lit(e.span, Literal::Bool { value: false })))
            }
            // `body.respond_to?(:call)` of a lambda the macro was given.
            ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                if method.as_str() == "respond_to?"
                    && let ExprNode::Var { name, .. } = &*r.node
                    && self.held_lambda(name, env).is_some()
                    && matches!(args.as_slice(), [arg] if matches!(&*arg.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "call")) =>
            {
                Some(Val::Lit(lit(e.span, Literal::Bool { value: true })))
            }
            // Not answered for a name `Object` may hold: whether Ruby counts it turns on its visibility.
            ExprNode::Send { recv, method, args, block: None, .. }
                if method.as_str() == "method_defined?"
                    && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
                    && self.method_def(method).is_none()
                    && let [arg] = args.as_slice()
                    && let Some(Val::Lit(name)) = self.fold(arg, env)
                    && let ExprNode::Lit { value: Literal::Sym { value: name } } = &*name.node =>
            {
                let defined = match &self.target {
                    Some(target) => {
                        self.class_instance_methods.get(target).is_some_and(|ms| ms.contains(name))
                            || self.foreign.iter().any(|(t, m)| t == target && m.visibility != MethodVisibility::Private && &m.name == name)
                    }
                    None => {
                        self.instance_defined.contains(name)
                            || self.instance_methods?.contains(name)
                            || self.methods.iter().any(|m| m.receiver == MethodReceiver::Instance && m.visibility != MethodVisibility::Private && &m.name == name)
                    }
                };
                if !defined && crate::ruby_core::instance_methods::object_reaches_with_stdlib(name.as_str()) {
                    return None;
                }
                Some(Val::Lit(lit(e.span, Literal::Bool { value: defined })))
            }
            ExprNode::Hash { entries, kwargs } => {
                let mut folded = Vec::new();
                for (k, v) in entries {
                    let (Val::Lit(k), Val::Lit(v)) = (self.fold(k, env)?, self.fold(v, env)?) else { return None };
                    folded.push((k, v));
                }
                Some(Val::Lit(Expr::new(e.span, ExprNode::Hash { entries: folded, kwargs: *kwargs })))
            }
            ExprNode::Array { elements, style } => {
                let mut folded = Vec::new();
                for el in elements {
                    let Val::Lit(el) = self.fold(el, env)? else { return None };
                    folded.push(el);
                }
                Some(Val::Lit(Expr::new(e.span, ExprNode::Array { elements: folded, style: style.clone() })))
            }
            ExprNode::Send { recv, method, args, block: None, .. }
                if args.is_empty() && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) && self.class_attrs.contains_key(method) =>
            {
                self.class_attrs.get(method).cloned()
            }
            ExprNode::Send { recv, method, args, block: None, .. }
                if args.is_empty()
                    && matches!(method.as_str(), "to_s" | "name")
                    && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
                    && !self.class_attrs.contains_key(method)
                    && self.method_def(method).is_none() =>
            {
                Some(Val::Lit(lit(e.span, Literal::Str { value: self.owner.as_str().to_string() })))
            }
            ExprNode::Send { recv, method, args, block: None, .. }
                if args.is_empty()
                    && method.as_str() == "included_modules"
                    && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
                    && self.method_def(method).is_none() =>
            {
                let elements = self
                    .included
                    .iter()
                    .map(|name| Expr::new(e.span, ExprNode::Const { path: std::iter::once(Symbol::from("")).chain(name.split("::").map(Symbol::from)).collect() }))
                    .collect();
                Some(Val::Lit(Expr::new(e.span, ExprNode::Array { elements, style: Default::default() })))
            }
            ExprNode::Send { recv, method, args, block: None, .. }
                if args.is_empty()
                    && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
                    && !self.class_attrs.contains_key(method)
                    && !self.methods.iter().any(|m| m.receiver == MethodReceiver::Class && &m.name == method)
                    && let Some(def) = self.method_def(method)
                    && def.params.is_empty()
                    && let ExprNode::Lit { .. } = &*match &*def.body.node {
                        ExprNode::Seq { exprs } if exprs.len() == 1 => &exprs[0],
                        _ => &def.body,
                    }
                    .node =>
            {
                let body = match &*def.body.node {
                    ExprNode::Seq { exprs } if exprs.len() == 1 => exprs[0].clone(),
                    _ => def.body.clone(),
                };
                Some(Val::Lit(Expr { span: e.span, ..body }))
            }
            ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                if args.is_empty() && matches!(method.as_str(), "to_a" | "flatten" | "compact" | "uniq") =>
            {
                let Val::Lit(recv) = self.fold(r, env)? else { return None };
                let ExprNode::Array { elements, style } = &*recv.node else { return None };
                let mut out: Vec<Expr> = Vec::new();
                for el in elements {
                    match (method.as_str(), &*el.node) {
                        ("flatten", ExprNode::Array { elements: inner, .. }) => {
                            if inner.iter().any(|i| matches!(&*i.node, ExprNode::Array { .. })) {
                                return None;
                            }
                            out.extend(inner.iter().cloned());
                        }
                        ("compact", ExprNode::Lit { value: Literal::Nil }) => {}
                        ("uniq", ExprNode::Lit { value }) => {
                            let mut seen = false;
                            for o in &out {
                                let ExprNode::Lit { value: o } = &*o.node else { return None };
                                seen |= literal_eq(o, value)?;
                            }
                            if !seen {
                                out.push(el.clone());
                            }
                        }
                        ("uniq", _) => return None,
                        _ => out.push(el.clone()),
                    }
                }
                Some(Val::Lit(Expr::new(e.span, ExprNode::Array { elements: out, style: style.clone() })))
            }
            ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                if args.is_empty() && matches!(method.as_str(), "keys" | "values") =>
            {
                let Val::Lit(recv) = self.fold(r, env)? else { return None };
                let ExprNode::Hash { entries, .. } = &*recv.node else { return None };
                let elements = dedup_entries(entries)?.into_iter().map(|(k, v)| if method.as_str() == "keys" { k } else { v }).collect();
                Some(Val::Lit(Expr::new(e.span, ExprNode::Array { elements, style: Default::default() })))
            }
            // `rows.inject([]) do |acc, row| … acc end`: the block's statements run with the two bound, its last value
            // the next `acc`, as Ruby folds.
            ExprNode::Send { recv: Some(r), method, args, block: Some(b), .. }
                if matches!(method.as_str(), "inject" | "reduce") && args.len() == 1 =>
            {
                let Val::Lit(recv) = self.fold(r, env)? else { return None };
                let ExprNode::Array { elements, .. } = &*recv.node else { return None };
                let ExprNode::Lambda { params, rest_param: None, body, .. } = &*b.node else { return None };
                let [acc_param, el_param] = params.as_slice() else { return None };
                let mut acc = self.fold(&args[0], env)?;
                let statements: Vec<Expr> = match &*body.node {
                    ExprNode::Seq { exprs } => exprs.clone(),
                    _ => vec![body.clone()],
                };
                let (last, prefix) = statements.split_last()?;
                for el in elements {
                    let mut inner = env.clone();
                    inner.insert(acc_param.clone(), acc);
                    inner.insert(el_param.clone(), Val::Lit(el.clone()));
                    let emitted = self.out.len();
                    for st in prefix {
                        if self.exec(st, &mut inner, 0).ok()? {
                            return None;
                        }
                    }
                    // Not carried back to the caller: a fold's environment is the caller's to read only.
                    if env.iter().any(|(n, v)| n != acc_param && n != el_param && format!("{:?}", inner.get(n)) != format!("{:?}", Some(v))) {
                        return None;
                    }
                    // Not a fold that wrote a class-body statement: its value is the run's alone.
                    if self.out.len() != emitted {
                        return None;
                    }
                    acc = self.fold(last, &inner)?;
                }
                Some(acc)
            }
            ExprNode::Send { recv: Some(r), method, args, block: Some(b), .. }
                if args.is_empty() && matches!(method.as_str(), "map" | "collect") =>
            {
                let Val::Lit(recv) = self.fold(r, env)? else { return None };
                let ExprNode::Array { elements, style } = &*recv.node else { return None };
                let ExprNode::Lambda { params, rest_param: None, body, .. } = &*b.node else { return None };
                let [param] = params.as_slice() else { return None };
                let mut out = Vec::new();
                for el in elements {
                    let mut inner = env.clone();
                    inner.insert(param.clone(), Val::Lit(el.clone()));
                    let Val::Lit(v) = self.fold(body, &inner)? else { return None };
                    out.push(v);
                }
                Some(Val::Lit(Expr::new(e.span, ExprNode::Array { elements: out, style: style.clone() })))
            }
            ExprNode::Send { recv: Some(r), method, args, block: Some(b), .. }
                if args.is_empty() && matches!(method.as_str(), "reject" | "select" | "filter") =>
            {
                let Val::Lit(recv) = self.fold(r, env)? else { return None };
                let ExprNode::Hash { entries, kwargs } = &*recv.node else { return None };
                let ExprNode::Lambda { params, rest_param: None, body, .. } = &*b.node else { return None };
                let [key_param, value_param] = params.as_slice() else { return None };
                let mut kept = Vec::new();
                for (k, v) in entries {
                    let mut inner = env.clone();
                    inner.insert(key_param.clone(), Val::Lit(k.clone()));
                    inner.insert(value_param.clone(), Val::Lit(v.clone()));
                    let answer = self.fold(body, &inner)?;
                    if self.truthy(&answer)? == (method.as_str() != "reject") {
                        kept.push((k.clone(), v.clone()));
                    }
                }
                Some(Val::Lit(Expr::new(e.span, ExprNode::Hash { entries: kept, kwargs: *kwargs })))
            }
            ExprNode::Send { recv: Some(r), method, args, block: None, .. } if self.fold_query(r, method, args, env).is_some() => {
                self.fold_query(r, method, args, env).map(|value| Val::Lit(lit(e.span, value)))
            }
            ExprNode::Send { recv: Some(r), method, args, block: None, .. } if method.as_str() == "[]" || method.as_str() == "presence" => {
                let Val::Lit(recv) = self.fold(r, env)? else { return None };
                match (&*recv.node, method.as_str(), args.as_slice()) {
                    (ExprNode::Hash { entries, .. }, "[]", [key]) => {
                        let Val::Lit(key) = self.fold(key, env)? else { return None };
                        let ExprNode::Lit { value: key } = &*key.node else { return None };
                        // The last of a repeated key, as a Ruby literal keeps it.
                        for (k, v) in entries.iter().rev() {
                            let ExprNode::Lit { value: k } = &*k.node else { return None };
                            if literal_eq(k, key)? {
                                return Some(Val::Lit(v.clone()));
                            }
                        }
                        Some(Val::Lit(lit(e.span, Literal::Nil)))
                    }
                    (_, "presence", []) => Some(Val::Lit(if blank(&recv)? { lit(e.span, Literal::Nil) } else { recv.clone() })),
                    _ => None,
                }
            }
            ExprNode::StringInterp { .. } => {
                let mut text = String::new();
                let mut ok = true;
                let ExprNode::StringInterp { parts } = &*e.node else { unreachable!() };
                for part in parts {
                    match part {
                        crate::expr::InterpPart::Text { value } => text.push_str(value),
                        crate::expr::InterpPart::Expr { expr } => match self.fold(expr, env).and_then(|v| lit_text(&v)) {
                            Some(t) => text.push_str(&t),
                            None => ok = false,
                        },
                    }
                }
                ok.then(|| Val::Lit(lit(e.span, Literal::Str { value: text })))
            }
            ExprNode::BoolOp { op, left, right, .. } => {
                let l = self.fold(left, env)?;
                let lt = self.truthy(&l)?;
                let or = matches!(op, crate::expr::BoolOpKind::Or);
                if lt == or { Some(l) } else { self.fold(right, env) }
            }
            // Ingest's spelling of `name.classify`: `ActiveSupport.classify(name)`.
            ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                if let [arg] = args.as_slice()
                    && matches!(&*r.node, ExprNode::Const { path } if path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).eq(["ActiveSupport"])) =>
            {
                let Val::Lit(arg) = self.fold(arg, env)? else { return None };
                let ExprNode::Lit { value: Literal::Str { value: text } } = &*arg.node else { return None };
                inflected(method.as_str(), text, &[], |_| None).map(|t| Val::Lit(lit(e.span, Literal::Str { value: t })))
            }
            ExprNode::Send { recv: Some(r), method, args, block: None, .. } => {
                let recv = self.fold(r, env)?;
                let Val::Lit(recv) = recv else { return None };
                let ExprNode::Lit { value } = &*recv.node else { return None };
                if let Literal::Str { value: text } = value
                    && let Some(folded) = inflected(method.as_str(), text, args, |a| self.fold(a, env))
                {
                    return Some(Val::Lit(lit(e.span, Literal::Str { value: folded })));
                }
                match (method.as_str(), value, args.as_slice()) {
                    ("to_s", _, []) => lit_text(&Val::Lit(recv.clone())).map(|t| Val::Lit(lit(e.span, Literal::Str { value: t }))),
                    ("to_sym", _, []) => lit_text(&Val::Lit(recv.clone())).map(|t| Val::Lit(lit(e.span, Literal::Sym { value: Symbol::from(t.as_str()) }))),
                    ("nil?", v, []) => Some(Val::Lit(lit(e.span, Literal::Bool { value: matches!(v, Literal::Nil) }))),
                    // Not `<<`, which changes the string every local holding it reads.
                    ("+", Literal::Str { value: text }, [more]) => {
                        let Val::Lit(more) = self.fold(more, env)? else { return None };
                        let ExprNode::Lit { value: Literal::Str { value: more } } = &*more.node else { return None };
                        Some(Val::Lit(lit(e.span, Literal::Str { value: format!("{text}{more}") })))
                    }
                    ("==" | "!=", _, [other]) => {
                        let Val::Lit(other) = self.fold(other, env)? else { return None };
                        let ExprNode::Lit { value: o } = &*other.node else { return None };
                        let same = literal_eq(value, o)?;
                        Some(Val::Lit(lit(e.span, Literal::Bool { value: same == (method.as_str() == "==") })))
                    }
                    ("in?", _, [list]) => {
                        let ExprNode::Const { path } = &*list.node else { return None };
                        let [name] = path.as_slice() else { return None };
                        let ExprNode::Array { elements, .. } = &*self.constant_owners.lookup(self.scope.as_ref(), name)?.node else { return None };
                        let mut found = false;
                        for el in elements {
                            let ExprNode::Lit { value: o } = &*el.node else { return None };
                            found |= literal_eq(value, o)?;
                        }
                        Some(Val::Lit(lit(e.span, Literal::Bool { value: found })))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// A question with a literal answer about a literal: `is_a?`,
    /// `present?`, `blank?`, `include?`, `!`.
    fn fold_query(&mut self, r: &Expr, method: &Symbol, args: &[Expr], env: &Env) -> Option<Literal> {
        if !matches!(method.as_str(), "is_a?" | "kind_of?" | "present?" | "blank?" | "empty?" | "include?" | "!" | "key?" | "has_key?") {
            return None;
        }
        // `instance_methods.include?(:name)` / `singleton_methods.include?(:name)` (active_hash's `field`): asked as
        // `method_defined?` and `respond_to?` are, of what the class has at this call.
        if method.as_str() == "include?"
            && let ExprNode::Send { recv: listed_on, method: listing, args: listing_args, block: None, .. } = &*r.node
            && listed_on.as_ref().is_none_or(|o| matches!(&*o.node, ExprNode::SelfRef))
            && listing_args.is_empty()
            && matches!(listing.as_str(), "instance_methods" | "singleton_methods")
            && self.method_def(listing).is_none()
            && let [name] = args
        {
            if listing.as_str() == "instance_methods" {
                let query = Expr::new(r.span, ExprNode::Send { recv: None, method: Symbol::from("method_defined?"), args: vec![name.clone()], block: None, parenthesized: true });
                let Val::Lit(answer) = self.fold(&query, env)? else { return None };
                let ExprNode::Lit { value } = &*answer.node else { return None };
                return Some(value.clone());
            }
            // Not `respond_to?`: the class's own singleton methods and its ancestors', public ones, not Class's.
            if self.target.is_some() {
                return None;
            }
            let Val::Lit(name) = self.fold(name, env)? else { return None };
            let ExprNode::Lit { value: Literal::Sym { value: name } } = &*name.node else { return None };
            let defined = self.class_defined.contains(name)
                || self.methods.iter().any(|m| m.receiver == MethodReceiver::Class && &m.name == name)
                || self.table.get(name).is_some_and(|m| m.visibility != MethodVisibility::Private)
                || self.extended.contains_key(name)
                || self.framework_side.is_some_and(|names| names.contains(name));
            if defined {
                return Some(Literal::Bool { value: true });
            }
            return (self.class_side_known || self.framework_side.is_some()).then_some(Literal::Bool { value: false });
        }
        let Val::Lit(recv) = self.fold(r, env)? else { return None };
        let answer = match (method.as_str(), args) {
            ("is_a?" | "kind_of?", [class]) => {
                let ExprNode::Const { path } = &*class.node else { return None };
                let written: Vec<&str> = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect();
                let kind = match &*recv.node {
                    ExprNode::Hash { .. } => "Hash",
                    ExprNode::Array { .. } => "Array",
                    ExprNode::Lit { value: Literal::Str { .. } } => "String",
                    ExprNode::Lit { value: Literal::Sym { .. } } => "Symbol",
                    ExprNode::Lit { value: Literal::Int { .. } } => "Integer",
                    ExprNode::Lit { value: Literal::Nil } => "NilClass",
                    _ => return None,
                };
                match written.as_slice() {
                    [name] if *name == kind => true,
                    [name] if matches!(*name, "Hash" | "Array" | "String" | "Symbol" | "Integer" | "NilClass") => false,
                    _ => return None,
                }
            }
            ("present?", []) => !blank(&recv)?,
            ("blank?", []) => blank(&recv)?,
            ("empty?", []) => match &*recv.node {
                ExprNode::Hash { entries, .. } => entries.is_empty(),
                ExprNode::Array { elements, .. } => elements.is_empty(),
                ExprNode::Lit { value: Literal::Str { value } } => value.is_empty(),
                _ => return None,
            },
            ("include?", [needle]) if let ExprNode::Const { path } = &*needle.node => {
                let ExprNode::Array { elements, .. } = &*recv.node else { return None };
                // Not a module this program defines: its presence among Rails' own ancestors is not known here.
                let wanted = self.resolve_module(path)?;
                let name = |p: &[Symbol]| p.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
                elements.iter().any(|el| matches!(&*el.node, ExprNode::Const { path } if name(path) == name(&wanted)))
            }
            ("include?", [needle]) => {
                let ExprNode::Array { elements, .. } = &*recv.node else { return None };
                let Val::Lit(needle) = self.fold(needle, env)? else { return None };
                let ExprNode::Lit { value: needle } = &*needle.node else { return None };
                let mut found = false;
                for el in elements {
                    let ExprNode::Lit { value } = &*el.node else { return None };
                    found |= literal_eq(value, needle)?;
                }
                found
            }
            ("!", []) => !self.truthy(&Val::Lit(recv))?,
            ("key?" | "has_key?", [key]) => {
                let ExprNode::Hash { entries, .. } = &*recv.node else { return None };
                let Val::Lit(key) = self.fold(key, env)? else { return None };
                let ExprNode::Lit { value: key } = &*key.node else { return None };
                let mut found = false;
                for (k, _) in entries {
                    let ExprNode::Lit { value } = &*k.node else { return None };
                    found |= literal_eq(value, key)?;
                }
                found
            }
            _ => return None,
        };
        Some(Literal::Bool { value: answer })
    }

    /// Whether `r` is the calling class's singleton class: `singleton_class` on `self`, or a class method of no
    /// parameters that answers just that (active_hash's `the_meta_class`, `class << self; self; end`).
    /// Not kept as the value the run last wrote: a replayed change to the attribute makes it another, known only when
    /// it runs, and so for a local holding the same collection.
    fn forget_changed(&mut self, r: &Expr, env: &mut Env) {
        if let ExprNode::Send { recv, method: attr, args, .. } = &*r.node
            && args.is_empty()
            && recv.as_ref().is_none_or(|o| matches!(&*o.node, ExprNode::SelfRef))
            && let Some(held) = self.class_attrs.remove(attr)
            && let Val::Lit(held) = held
        {
            env.retain(|_, v| !matches!(v, Val::Lit(x) if holds_span(x, held.span)));
        }
    }

    /// Record every literal value from `env` captured by a deferred block so
    /// subsequent in-place collection mutations (direct or via aliases) fail closed.
    fn record_deferred_captures(&mut self, block: &Expr, env: &Env) {
        fn walk(e: &Expr, env: &Env, shadowed: &mut Vec<Symbol>, out: &mut Vec<Expr>) {
            if let ExprNode::Var { name, .. } = &*e.node {
                if !shadowed.contains(name)
                    && let Some(Val::Lit(held)) = env.get(name)
                {
                    out.push(held.clone());
                }
                return;
            }
            let depth = shadowed.len();
            if let ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, .. } = &*e.node {
                shadowed.extend(
                    params
                        .iter()
                        .chain(rest_param.iter())
                        .chain(extra_params.iter().map(|p| &p.name))
                        .chain(block_param.iter())
                        .chain(block_locals.iter())
                        .cloned(),
                );
            }
            e.node.for_each_child(&mut |c| walk(c, env, shadowed, out));
            shadowed.truncate(depth);
        }
        walk(block, env, &mut Vec::new(), &mut self.deferred_captures);
    }

    /// Whether a collection a local holds is also another local's, an attribute's,
    /// or captured by a deferred block, so a change to it would diverge from Ruby.
    fn shared(&self, name: &Symbol, span: Span, env: &Env) -> bool {
        env.iter().any(|(n, v)| n != name && matches!(v, Val::Lit(x) if holds_span(x, span)))
            || self.class_attrs.values().any(|v| matches!(v, Val::Lit(x) if holds_span(x, span)))
            || self.deferred_captures.iter().any(|x| holds_span(x, span))
    }

    fn singleton_of_self(&self, r: &Expr) -> bool {
        let is_singleton = |e: &Expr| {
            matches!(&*e.node, ExprNode::Send { recv, method, args, block: None, .. }
                if method.as_str() == "singleton_class" && args.is_empty() && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)))
        };
        if is_singleton(r) && self.method_def(&Symbol::from("singleton_class")).is_none() {
            return true;
        }
        let ExprNode::Send { recv, method, args, block: None, .. } = &*r.node else { return false };
        if !args.is_empty() || recv.as_ref().is_some_and(|r| !matches!(&*r.node, ExprNode::SelfRef)) {
            return false;
        }
        let Some(def) = self.method_def(method) else { return false };
        let body = match &*def.body.node {
            ExprNode::Seq { exprs } if exprs.len() == 1 => &exprs[0],
            _ => &def.body,
        };
        def.params.is_empty() && is_singleton(body)
    }

    fn truthy(&self, v: &Val) -> Option<bool> {
        match v {
            Val::Lit(e) => match &*e.node {
                ExprNode::Lit { value: Literal::Nil } => Some(false),
                ExprNode::Lit { value: Literal::Bool { value } } => Some(*value),
                _ => Some(true),
            },
            Val::Slot { truthy, .. } => *truthy,
        }
    }

    /// Whether `e` is a Hash whose keys are all known, or an Array of such.
    fn keys_fold(&mut self, e: &Expr, env: &Env) -> bool {
        match &*e.node {
            ExprNode::Hash { entries, .. } => entries.iter().all(|(k, _)| matches!(self.fold(k, env), Some(Val::Lit(_)))),
            ExprNode::Array { elements, .. } => {
                !elements.is_empty() && elements.iter().all(|row| matches!(&*row.node, ExprNode::Hash { .. }) && self.keys_fold(row, env))
            }
            _ => false,
        }
    }

    fn eval_keyed(&mut self, e: &Expr, env: &Env) -> Result<Expr, String> {
        match &*e.node {
            ExprNode::Array { elements, style } => {
                let elements = elements.iter().map(|row| self.eval_keyed(row, env)).collect::<Result<Vec<_>, _>>()?;
                Ok(Expr::new(e.span, ExprNode::Array { elements, style: style.clone() }))
            }
            ExprNode::Hash { entries, kwargs } => {
                let mut kept = Vec::new();
                for (k, v) in entries {
                    let Some(Val::Lit(k)) = self.fold(k, env) else { return Err("a key is known only when it runs".into()) };
                    let v = match self.fold(v, env) {
                        Some(Val::Lit(v)) => v,
                        _ => {
                            let value = self.substitute(v, env, &HashSet::default())?;
                            const_read(v.span, self.slot(value))
                        }
                    };
                    kept.push((k, v));
                }
                Ok(Expr::new(e.span, ExprNode::Hash { entries: kept, kwargs: *kwargs }))
            }
            _ => Err("a value is known only when it runs".into()),
        }
    }

    fn held_lambda(&self, name: &Symbol, env: &Env) -> Option<Expr> {
        match env.get(name)? {
            Val::Slot { name, .. } => self.lambdas.get(name).cloned(),
            Val::Lit(_) => None,
        }
    }

    fn slot(&mut self, value: Expr) -> Symbol {
        // Not a slot of a slot (`_2 = _1`): the body would hoist that alias above the value it names.
        if let ExprNode::Const { path } = &*value.node
            && let [name] = path.as_slice()
            && name.as_str().starts_with(self.prefix)
        {
            return name.clone();
        }
        self.counter += 1;
        let name = Symbol::from(format!("{}_{}", self.prefix, self.counter));
        let span = value.span;
        self.out.push(Expr::new(span, ExprNode::Assign { target: LValue::Const { path: vec![name.clone()] }, value }));
        name
    }

    /// `e` with each captured name replaced by what it holds, and a
    /// literal-named `send` / `__send__` on `self` called directly.
    fn substitute(&mut self, e: &Expr, env: &Env, shadow: &HashSet<Symbol>) -> Result<Expr, String> {
        let mut out = e.clone();
        let mut failed = None;
        self.substitute_in(&mut out, env, shadow, &mut failed);
        match failed {
            Some(why) => Err(why),
            None => Ok(out),
        }
    }

    fn substitute_in(&mut self, e: &mut Expr, env: &Env, shadow: &HashSet<Symbol>, failed: &mut Option<String>) {
        if let ExprNode::Var { name, .. } = &*e.node
            && !shadow.contains(name)
            && let Some(v) = env.get(name).cloned()
        {
            *e = self.read(&v, e.span);
            return;
        }
        if matches!(&*e.node, ExprNode::Lambda { .. }) {
            let mut inner = shadow.clone();
            if let ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, .. } = &*e.node {
                inner.extend(
                    params
                        .iter()
                        .cloned()
                        .chain(rest_param.iter().cloned())
                        .chain(extra_params.iter().map(|p| p.name.clone()))
                        .chain(block_param.iter().cloned())
                        .chain(block_locals.iter().cloned()),
                );
            }
            e.node.for_each_child_mut(&mut |c| self.substitute_in(c, env, &inner, failed));
            return;
        }
        e.node.for_each_child_mut(&mut |c| self.substitute_in(c, env, shadow, failed));
        // Only a name being spelled (`:"#{name}="`): other folds read the macro owner's constants, not this body's.
        if (matches!(&*e.node, ExprNode::StringInterp { .. }) || matches!(&*e.node, ExprNode::Send { method, .. } if method.as_str() == "to_sym"))
            && let Some(Val::Lit(folded)) = self.fold(e, &Env::default())
        {
            *e = folded;
        }
        collapse_literal_send(e);
        collapse_literal_index(e);
        // A name the expansion spelled out (`:"@#{attribute}"` -> `:@scopes`) is the ivar itself, as `def` bodies read it.
        if let ExprNode::Send { recv, method, args, block: None, .. } = &*e.node
            && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
            && method.as_str() == "instance_variable_get"
            && let [arg] = args.as_slice()
            && let Some(bare) = ivar_name(arg)
        {
            *e = Expr::new(arg.span, ExprNode::Ivar { name: Symbol::from(bare.as_str()) });
        }
        // Only as a condition: `instance_variable_defined?` answers true or false, where `defined?` answers a String or nil.
        if let ExprNode::If { cond, .. } = &mut *e.node
            && let ExprNode::Send { recv, method, args, block: None, .. } = &*cond.node
            && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
            && method.as_str() == "instance_variable_defined?"
            && let [arg] = args.as_slice()
            && let Some(bare) = ivar_name(arg)
        {
            let ivar = Expr::new(arg.span, ExprNode::Ivar { name: Symbol::from(bare.as_str()) });
            *cond = Expr::new(cond.span, ExprNode::Defined { operand: ivar });
        }
        // `instance_eval(&definition)` on the defining object, once the block is the call's own: its body, run where it is.
        if let ExprNode::Send { recv, method, args, block: Some(block), .. } = &*e.node
            && matches!(method.as_str(), "instance_eval" | "instance_exec")
            && args.is_empty()
            && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
            && let ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, body, .. } = &*block.node
            && params.is_empty()
            && extra_params.is_empty()
        {
            *e = body.clone();
        }
    }

    fn read(&mut self, v: &Val, span: Span) -> Expr {
        match v {
            // Not inlined: a captured String is one object every method shares, where a literal allocates a fresh one per call.
            Val::Lit(e) if matches!(&*e.node, ExprNode::Lit { value: Literal::Str { .. } }) => {
                let text = lit_text(v).unwrap_or_default();
                let key = (text, 0);
                let name = match self.strings.get(&key) {
                    Some(n) => n.clone(),
                    None => {
                        let n = self.slot(e.clone());
                        self.strings.insert(key, n.clone());
                        n
                    }
                };
                const_read(span, name)
            }
            Val::Lit(e) => Expr { span, ..e.clone() },
            Val::Slot { name, .. } => const_read(span, name.clone()),
        }
    }
}

fn source_text<'s>(span: Span, sources: &'s [SourceFile]) -> Option<&'s [u8]> {
    let source = span.file.0.checked_sub(1).and_then(|i| sources.get(i as usize))?;
    source.text.as_bytes().get(span.start as usize..span.end as usize)
}

/// The call as written has no splat, double splat or block argument,
/// which the IR would have flattened into ordinary arguments.
fn call_syntax_kept(call: &Expr, sources: &[SourceFile]) -> bool {
    let Some(text) = source_text(call.span, sources) else { return false };
    let parsed = super::prism::parse_silent(text);
    if parsed.errors().next().is_some() {
        return false;
    }
    struct Erased(bool);
    impl<'pr> ruby_prism::Visit<'pr> for Erased {
        fn visit_branch_node_enter(&mut self, node: ruby_prism::Node<'pr>) {
            let block = node.as_block_argument_node().is_some_and(|b| b.expression().is_none_or(|e| e.as_symbol_node().is_none()));
            self.0 |= node.as_splat_node().is_some() || node.as_assoc_splat_node().is_some() || block;
        }
        // Not the literal block's body: the IR keeps a splat there as written (`Alternative.new(*words)`).
        fn visit_block_node(&mut self, _: &ruby_prism::BlockNode<'pr>) {}
    }
    // `&:to_s` of a call among the arguments is that call's and stays in the IR; the macro's own does not.
    let root = parsed.node();
    let own = root.as_program_node().and_then(|p| p.statements().body().iter().next()).and_then(|n| n.as_call_node()).and_then(|c| c.block());
    if own.is_some_and(|b| b.as_block_argument_node().is_some()) {
        return false;
    }
    let mut erased = Erased(false);
    ruby_prism::Visit::visit(&mut erased, &root);
    !erased.0
}

/// A `define_method` as written has no splat, nested `def`, `defined?`,
/// and its block takes plain parameters: what the IR would have erased
/// into a simpler, different definition. A splat in a rescue clause's
/// class list (`rescue Timeout::Error, *ERRORS => e`) is not an argument
/// splat: the IR keeps it as written, a `Splat` among the clause's
/// classes, so it erases nothing.
fn definition_syntax_kept(statement: &Expr, sources: &[SourceFile]) -> bool {
    let Some(text) = source_text(statement.span, sources) else { return false };
    let parsed = super::prism::parse_silent(text);
    if parsed.errors().next().is_some() {
        return false;
    }
    struct Erased(bool, crate::det::HashSet<usize>);
    impl<'pr> ruby_prism::Visit<'pr> for Erased {
        fn visit_rescue_node(&mut self, node: &ruby_prism::RescueNode<'pr>) {
            for e in node.exceptions().iter() {
                if e.as_splat_node().is_some() {
                    self.1.insert(e.location().start_offset());
                }
            }
            ruby_prism::visit_rescue_node(self, node);
        }

        fn visit_branch_node_enter(&mut self, node: ruby_prism::Node<'pr>) {
            if node.as_splat_node().is_some() && self.1.contains(&node.location().start_offset()) {
                return;
            }
            self.0 |= node.as_splat_node().is_some()
                || node.as_assoc_splat_node().is_some_and(|s| s.value().is_none())
                || node.as_def_node().is_some()
                || node.as_defined_node().is_some()
                || node.as_multi_target_node().is_some()
                || node.as_keyword_rest_parameter_node().is_some_and(|p| p.name().is_none())
                || node.as_rest_parameter_node().is_some()
                || node.as_block_parameter_node().is_some();
        }
    }
    let mut erased = Erased(false, Default::default());
    ruby_prism::Visit::visit(&mut erased, &parsed.node());
    !erased.0
}

/// A synthetic span, not the capture's: Rubydex indexed the source, which has no such constant, and the class's own constants answer it.
fn const_read(_span: Span, name: Symbol) -> Expr {
    let mut e = Expr::new(Span::synthetic(), ExprNode::Const { path: vec![name] });
    e.decisions |= crate::expr::GENERATED_CONST_REF;
    e
}

fn touches_class_state(st: &Expr) -> bool {
    match &*st.node {
        ExprNode::Assign { target: LValue::Ivar { .. }, .. } | ExprNode::OpAssign { target: LValue::Ivar { .. }, .. } => true,
        ExprNode::Send { recv: Some(r), .. } => matches!(&*r.node, ExprNode::Ivar { .. }),
        _ => false,
    }
}

/// A short name for a statement, for a report.
fn describe(st: &Expr) -> String {
    match &*st.node {
        ExprNode::Send { method, recv, .. } => match recv {
            Some(_) => format!("a call to `.{}`", method.as_str()),
            None => format!("a call to `{}`", method.as_str()),
        },
        ExprNode::Assign { target: LValue::Index { .. }, .. } => "an index write".to_string(),
        ExprNode::Assign { target: LValue::Attr { name, .. }, .. } => format!("a write of `{}`", name.as_str()),
        other => format!("a `{}`", other.kind_str()),
    }
}

/// ActiveSupport's `blank?` on a literal.
fn blank(e: &Expr) -> Option<bool> {
    Some(match &*e.node {
        ExprNode::Lit { value: Literal::Nil } => true,
        ExprNode::Lit { value: Literal::Bool { value } } => !value,
        ExprNode::Lit { value: Literal::Str { value } } => value.trim().is_empty(),
        ExprNode::Lit { .. } => false,
        ExprNode::Hash { entries, .. } => entries.is_empty(),
        ExprNode::Array { elements, .. } => elements.is_empty(),
        _ => return None,
    })
}

/// Subset of `CLASS_BODY_DECLARATIONS` whose block form (`validate do ... end`,
/// `after_save { ... }`) is valid ActiveModel/ActiveRecord DSL and can be
/// substituted and replayed into the calling class body.
const BLOCK_CLASS_BODY_DECLARATIONS: &[&str] = &[
    "validate",
    "before_validation", "after_validation",
    "before_save", "after_save", "around_save",
    "before_create", "after_create",
    "before_update", "after_update",
    "before_destroy", "after_destroy",
    "after_commit", "after_touch",
];

/// What a macro may declare on its caller, replayed in the caller's body.
const CLASS_BODY_DECLARATIONS: &[&str] = &[
    "cattr_accessor", "cattr_reader", "cattr_writer", "mattr_accessor", "mattr_reader", "mattr_writer", "class_attribute",
    "attribute", "validates", "validate", "validates_presence_of", "validates_numericality_of", "validates_uniqueness_of",
    "before_validation", "after_validation", "before_save", "after_save", "around_save", "before_create", "after_create",
    "before_update", "after_update", "before_destroy", "after_destroy", "after_commit", "after_touch",
    "scope", "has_many", "has_one", "belongs_to", "has_and_belongs_to_many", "delegate",
    "attr_accessor", "attr_reader", "attr_writer",
];

fn lit(span: Span, value: Literal) -> Expr {
    Expr::new(span, ExprNode::Lit { value })
}

fn attr_writer(def: &MethodDef) -> bool {
    writer_ivar(def).is_some()
}

fn writer_ivar(def: &MethodDef) -> Option<Symbol> {
    let body = match &*def.body.node {
        ExprNode::Seq { exprs } if exprs.len() == 1 => &exprs[0],
        _ => &def.body,
    };
    let [param] = def.params.as_slice() else { return None };
    match &*body.node {
        ExprNode::Assign { target: LValue::Ivar { name }, value } if matches!(&*value.node, ExprNode::Var { name: v, .. } if v == &param.name) => Some(name.clone()),
        _ => None,
    }
}

// A `gsub` pattern with a metacharacter is left alone: folding it would need Ruby's regex engine.
fn inflected(method: &str, text: &str, args: &[Expr], mut fold: impl FnMut(&Expr) -> Option<Val>) -> Option<String> {
    use crate::naming;
    let pluralize = |path: &str| match path.rsplit_once('/') {
        Some((ns, last)) => format!("{ns}/{}", naming::pluralize_snake(last)),
        None => naming::pluralize_snake(path),
    };
    Some(match (method, args) {
        ("camelize", []) => naming::camelize_path(text),
        ("underscore", []) => naming::underscore(text),
        ("tableize", []) => pluralize(&naming::underscore(text)),
        ("pluralize", []) => pluralize(text),
        ("singularize", []) => naming::singularize_last(text),
        ("classify", []) => naming::classify_path(text),
        ("demodulize", []) => naming::demodulize(text).to_string(),
        ("sub", [pattern, replacement]) if matches!(&*pattern.node, ExprNode::Lit { value: Literal::Str { .. } }) => {
            let ExprNode::Lit { value: Literal::Str { value: pattern } } = &*pattern.node else { return None };
            let Val::Lit(replacement) = fold(replacement)? else { return None };
            let ExprNode::Lit { value: Literal::Str { value: replacement } } = &*replacement.node else { return None };
            text.replacen(pattern.as_str(), replacement, 1)
        }
        ("gsub", [pattern, replacement]) => {
            let ExprNode::Lit { value: Literal::Regex { pattern, flags } } = &*pattern.node else { return None };
            let plain: String = {
                let mut out = String::new();
                let mut chars = pattern.chars();
                while let Some(c) = chars.next() {
                    match c {
                        '\\' => match chars.next() {
                            Some(n) if !n.is_ascii_alphanumeric() => out.push(n),
                            _ => return None,
                        },
                        '.' | '^' | '$' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' => return None,
                        c => out.push(c),
                    }
                }
                out
            };
            if !flags.is_empty() || plain.is_empty() {
                return None;
            }
            let Val::Lit(replacement) = fold(replacement)? else { return None };
            let ExprNode::Lit { value: Literal::Str { value: replacement } } = &*replacement.node else { return None };
            if replacement.contains('\\') {
                return None;
            }
            text.replace(&plain, replacement)
        }
        _ => return None,
    })
}

fn lit_text(v: &Val) -> Option<String> {
    let Val::Lit(e) = v else { return None };
    match &*e.node {
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        ExprNode::Lit { value: Literal::Int { value } } => Some(value.to_string()),
        _ => None,
    }
}

fn literal_eq(a: &Literal, b: &Literal) -> Option<bool> {
    Some(match (a, b) {
        (Literal::Str { value: x }, Literal::Str { value: y }) => x == y,
        (Literal::Sym { value: x }, Literal::Sym { value: y }) => x == y,
        (Literal::Int { value: x }, Literal::Int { value: y }) => x == y,
        (Literal::Nil, Literal::Nil) => true,
        (Literal::Bool { value: x }, Literal::Bool { value: y }) => x == y,
        (Literal::Str { .. } | Literal::Sym { .. } | Literal::Int { .. } | Literal::Nil | Literal::Bool { .. }, _) => false,
        _ => return None,
    })
}

/// A literal Hash's entries as Ruby keeps them: a repeated key once, where it first stood, with its last value.
fn dedup_entries(entries: &[(Expr, Expr)]) -> Option<Vec<(Expr, Expr)>> {
    let mut kept: Vec<(Expr, Expr)> = Vec::new();
    for (k, v) in entries {
        let ExprNode::Lit { value: key } = &*k.node else { return None };
        let mut at = None;
        for (i, (kk, _)) in kept.iter().enumerate() {
            let ExprNode::Lit { value: kept_key } = &*kk.node else { return None };
            if literal_eq(kept_key, key)? {
                at = Some(i);
            }
        }
        match at {
            Some(i) => kept[i].1 = v.clone(),
            None => kept.push((k.clone(), v.clone())),
        }
    }
    Some(kept)
}

/// `symbolize_keys!` / `stringify_keys!` of a literal Hash's entries, into nested Hashes and Arrays for `deep`, as
/// ActiveSupport rewrites them; a key the rewrite makes twice keeps the later value.
fn rewrite_keys(entries: &[(Expr, Expr)], to_sym: bool, deep: bool, changed: &mut bool) -> Result<Vec<(Expr, Expr)>, String> {
    fn deep_value(v: &Expr, to_sym: bool, changed: &mut bool) -> Result<Expr, String> {
        Ok(match &*v.node {
            ExprNode::Hash { entries, kwargs } => Expr::new(v.span, ExprNode::Hash { entries: rewrite_keys(entries, to_sym, true, changed)?, kwargs: *kwargs }),
            ExprNode::Array { elements, style } => Expr::new(
                v.span,
                ExprNode::Array { elements: elements.iter().map(|e| deep_value(e, to_sym, changed)).collect::<Result<_, _>>()?, style: style.clone() },
            ),
            _ => v.clone(),
        })
    }
    let mut rewritten = Vec::new();
    for (k, v) in entries {
        let key = match &*k.node {
            ExprNode::Lit { value: Literal::Sym { value } } if !to_sym => lit(k.span, Literal::Str { value: value.as_str().to_string() }),
            ExprNode::Lit { value: Literal::Int { value } } if !to_sym => lit(k.span, Literal::Str { value: value.to_string() }),
            ExprNode::Lit { value: Literal::Bool { value } } if !to_sym => lit(k.span, Literal::Str { value: value.to_string() }),
            ExprNode::Lit { value: Literal::Nil } if !to_sym => lit(k.span, Literal::Str { value: String::new() }),
            ExprNode::Lit { value: Literal::Str { .. } } if !to_sym => k.clone(),
            ExprNode::Lit { .. } if !to_sym => return Err("it stringifies a key whose `to_s` is not read here".into()),
            ExprNode::Lit { value: Literal::Str { value } } if to_sym => lit(k.span, Literal::Sym { value: Symbol::from(value.as_str()) }),
            ExprNode::Lit { .. } => k.clone(),
            _ => return Err("its keys are not literals".into()),
        };
        *changed |= !matches!((&*k.node, &*key.node), (ExprNode::Lit { value: a }, ExprNode::Lit { value: b }) if literal_eq(a, b) == Some(true));
        rewritten.push((key, if deep { deep_value(v, to_sym, changed)? } else { v.clone() }));
    }
    let kept = dedup_entries(&rewritten).ok_or("its keys are not comparable")?;
    *changed |= kept.len() != rewritten.len();
    Ok(kept)
}

/// Whether a block inside `e` assigns or changes in place a local of `env`.
fn block_writes_local(e: &Expr, env: &Env, inside: bool) -> bool {
    // One copy for the walk, not one per level: the visitor is the mutable one.
    fn walk(e: &mut Expr, env: &Env, shadowed: &mut Vec<Symbol>, inside: bool) -> bool {
        let captured = |name: &Symbol, shadowed: &[Symbol]| env.contains_key(name) && !shadowed.contains(name);
        if inside {
            if let ExprNode::MultiAssign { targets, .. } = &*e.node
                && targets.iter().any(|t| matches!(t, LValue::Var { name, .. } if captured(name, shadowed)))
            {
                return true;
            }
            let target = match &*e.node {
                ExprNode::Assign { target: LValue::Var { name, .. }, .. } | ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } => Some(name),
                ExprNode::Send { recv: Some(r), method, .. }
                    if matches!(method.as_str(), "<<" | "push" | "concat" | "[]=" | "store" | "merge!" | "update" | "delete" | "clear" | "replace" | "insert" | "unshift" | "pop" | "shift")
                        || method.as_str().ends_with('!') =>
                {
                    match &*r.node {
                        ExprNode::Var { name, .. } => Some(name),
                        _ => None,
                    }
                }
                _ => None,
            };
            if target.is_some_and(|name| captured(name, shadowed)) {
                return true;
            }
        }
        // Not a block's own parameter or block-local, which shadows the captured name.
        let depth = shadowed.len();
        if let ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, .. } = &*e.node {
            shadowed.extend(params.iter().chain(rest_param.iter()).chain(extra_params.iter().map(|p| &p.name)).chain(block_param.iter()).chain(block_locals.iter()).cloned());
        }
        let inside = inside || matches!(&*e.node, ExprNode::Lambda { .. });
        let mut found = false;
        e.node.for_each_child_mut(&mut |child| found = found || walk(child, env, shadowed, inside));
        shadowed.truncate(depth);
        found
    }
    walk(&mut e.clone(), env, &mut Vec::new(), inside)
}

/// Whether a literal is `span`'s value or holds it: the one collection two names share after `b = a`.
fn holds_span(e: &Expr, span: Span) -> bool {
    e.span == span
        || match &*e.node {
            ExprNode::Array { elements, .. } => elements.iter().any(|x| holds_span(x, span)),
            ExprNode::Hash { entries, .. } => entries.iter().any(|(k, v)| holds_span(k, span) || holds_span(v, span)),
            _ => false,
        }
}

fn plain_param(name: Symbol) -> Param {
    Param { name, default: None, keyword: false, rest: false, forwarding: false, from_keyword: false, from_kwrest: false }
}

/// The names a block's parameters bind: none for a block that is not a literal one.
/// The lambda `body` in `{ |*args| instance_exec(*args, &body) }`.
fn runs_with_its_arguments(block: &Expr) -> Option<&Symbol> {
    let ExprNode::Lambda { params, rest_param: Some(rest), extra_params, block_param: None, body, .. } = &*block.node else { return None };
    let call = match &*body.node {
        ExprNode::Seq { exprs } => match exprs.as_slice() {
            [only] => only,
            _ => return None,
        },
        _ => body,
    };
    let ExprNode::Send { recv, method, args, block: Some(run), .. } = &*call.node else { return None };
    let named = |e: &Expr, name: &Symbol| matches!(&*e.node, ExprNode::Var { name: n, .. } if n == name);
    let passed = matches!(args.as_slice(), [arg] if matches!(&*arg.node, ExprNode::Splat { value } if named(value, rest)));
    match &*run.node {
        ExprNode::Var { name, .. }
            if name != rest
                && passed
                && method.as_str() == "instance_exec"
                && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
                && params.is_empty()
                && extra_params.is_empty() => Some(name),
        _ => None,
    }
}

/// Whether `lambda` as written does as a method's body what it does run by `instance_exec`. Not where it reads or writes a
/// local of the scopes around it, leaves by `next` or `break`, asks of the method it stands in, or takes an argument after
/// its rest. Asked of the whole file: on its own, or in the IR, a write to an outer local looks like one of its own.
fn moves_into_a_method(lambda: &Expr, sources: &[SourceFile]) -> bool {
    let Some(source) = lambda.span.file.0.checked_sub(1).and_then(|i| sources.get(i as usize)) else { return false };
    let parsed = super::prism::parse_silent(source.text.as_bytes());
    struct Captures {
        at: (usize, usize),
        // How many scopes deep in the lambda, once inside it.
        depth: Option<u32>,
        seen: bool,
        captured: bool,
        loops: u32,
    }
    impl Captures {
        fn leaves(&mut self) {
            self.captured |= self.depth == Some(1) && self.loops == 0;
        }

        fn local(&mut self, depth: u32) {
            self.captured |= self.depth.is_some_and(|own| depth >= own);
        }
    }
    impl<'pr> ruby_prism::Visit<'pr> for Captures {
        fn visit_lambda_node(&mut self, node: &ruby_prism::LambdaNode<'pr>) {
            let outer = self.depth;
            let here = (node.location().start_offset(), node.location().end_offset()) == self.at;
            self.seen |= here;
            if here && let Some(params) = node.parameters().and_then(|p| p.as_block_parameters_node()).and_then(|p| p.parameters()) {
                self.captured |= params.posts().iter().next().is_some();
            }
            self.depth = if here { Some(1) } else { outer.map(|d| d + 1) };
            ruby_prism::visit_lambda_node(self, node);
            self.depth = outer;
        }
        fn visit_block_node(&mut self, node: &ruby_prism::BlockNode<'pr>) {
            let outer = self.depth;
            self.depth = outer.map(|d| d + 1);
            ruby_prism::visit_block_node(self, node);
            self.depth = outer;
        }
        fn visit_while_node(&mut self, node: &ruby_prism::WhileNode<'pr>) {
            self.loops += 1;
            ruby_prism::visit_while_node(self, node);
            self.loops -= 1;
        }
        fn visit_until_node(&mut self, node: &ruby_prism::UntilNode<'pr>) {
            self.loops += 1;
            ruby_prism::visit_until_node(self, node);
            self.loops -= 1;
        }
        fn visit_next_node(&mut self, node: &ruby_prism::NextNode<'pr>) {
            self.leaves();
            ruby_prism::visit_next_node(self, node);
        }
        fn visit_break_node(&mut self, node: &ruby_prism::BreakNode<'pr>) {
            self.leaves();
            ruby_prism::visit_break_node(self, node);
        }
        fn visit_yield_node(&mut self, _: &ruby_prism::YieldNode<'pr>) {
            self.captured |= self.depth.is_some();
        }
        fn visit_super_node(&mut self, _: &ruby_prism::SuperNode<'pr>) {
            self.captured |= self.depth.is_some();
        }
        fn visit_forwarding_super_node(&mut self, _: &ruby_prism::ForwardingSuperNode<'pr>) {
            self.captured |= self.depth.is_some();
        }
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            self.captured |= self.depth.is_some()
                && node.receiver().is_none()
                && matches!(node.name().as_slice(), b"block_given?" | b"__method__" | b"__callee__" | b"binding" | b"proc" | b"lambda" | b"caller" | b"caller_locations");
            ruby_prism::visit_call_node(self, node);
        }
        fn visit_local_variable_read_node(&mut self, node: &ruby_prism::LocalVariableReadNode<'pr>) {
            self.local(node.depth());
        }
        fn visit_local_variable_target_node(&mut self, node: &ruby_prism::LocalVariableTargetNode<'pr>) {
            self.local(node.depth());
        }
        fn visit_local_variable_write_node(&mut self, node: &ruby_prism::LocalVariableWriteNode<'pr>) {
            self.local(node.depth());
            ruby_prism::visit_local_variable_write_node(self, node);
        }
        fn visit_local_variable_and_write_node(&mut self, node: &ruby_prism::LocalVariableAndWriteNode<'pr>) {
            self.local(node.depth());
            ruby_prism::visit_local_variable_and_write_node(self, node);
        }
        fn visit_local_variable_or_write_node(&mut self, node: &ruby_prism::LocalVariableOrWriteNode<'pr>) {
            self.local(node.depth());
            ruby_prism::visit_local_variable_or_write_node(self, node);
        }
        fn visit_local_variable_operator_write_node(&mut self, node: &ruby_prism::LocalVariableOperatorWriteNode<'pr>) {
            self.local(node.depth());
            ruby_prism::visit_local_variable_operator_write_node(self, node);
        }
    }
    let mut found = Captures { at: (lambda.span.start as usize, lambda.span.end as usize), depth: None, seen: false, captured: false, loops: 0 };
    ruby_prism::Visit::visit(&mut found, &parsed.node());
    found.seen && !found.captured
}

fn block_params(block: &Expr) -> HashSet<Symbol> {
    let ExprNode::Lambda { params, rest_param, extra_params, block_param, .. } = &*block.node else { return HashSet::default() };
    params.iter().chain(rest_param).chain(block_param).cloned().chain(extra_params.iter().map(|p| p.name.clone())).collect()
}

fn collect_locals(e: &Expr, out: &mut HashSet<Symbol>) {
    visit(e, &mut |x| match &*x.node {
        ExprNode::Assign { target: LValue::Var { name, .. }, .. } | ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } => {
            out.insert(name.clone());
        }
        _ => {}
    });
}

/// A local a deferred block (`define_method`, `define_singleton_method`, or
/// block-form validation/callback declaration) reads, assigned again after it:
/// the deferred block observes the later value when it runs.
fn reassigned_capture(body: &Expr) -> Option<Symbol> {
    let mut captured: HashSet<Symbol> = HashSet::default();
    let mut found = None;
    visit(body, &mut |e| match &*e.node {
        ExprNode::Send { method, block: Some(block), .. }
            if matches!(method.as_str(), "define_method" | "define_singleton_method")
                || BLOCK_CLASS_BODY_DECLARATIONS.contains(&method.as_str()) =>
        {
            let mut own = block_params(block);
            collect_locals(block, &mut own);
            visit(block, &mut |r| {
                if let ExprNode::Var { name, .. } = &*r.node
                    && !own.contains(name)
                {
                    captured.insert(name.clone());
                }
            });
        }
        ExprNode::Assign { target: LValue::Var { name, .. }, .. } | ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } if captured.contains(name) => {
            found.get_or_insert_with(|| name.clone());
        }
        _ => {}
    });
    found
}

fn assigns(e: &Expr, name: &Symbol) -> bool {
    let mut found = false;
    visit(e, &mut |x| {
        found |= matches!(&*x.node,
            ExprNode::Assign { target: LValue::Var { name: n, .. }, .. } | ExprNode::OpAssign { target: LValue::Var { name: n, .. }, .. } if n == name);
    });
    found
}

/// `__send__(:value_of, key)` / `send(:x)` on `self` with a literal
/// name is the direct call, which a private method also answers.
fn collapse_literal_send(e: &mut Expr) {
    let ExprNode::Send { recv, method, args, block, parenthesized } = &*e.node else { return };
    if !matches!(method.as_str(), "send" | "__send__") || recv.as_ref().is_some_and(|r| !matches!(&*r.node, ExprNode::SelfRef)) {
        return;
    }
    let Some(first) = args.first() else { return };
    let name = match &*first.node {
        ExprNode::Lit { value: Literal::Sym { value } } => value.clone(),
        _ => return,
    };
    if !valid_def_name(&name) {
        return;
    }
    *e.node = ExprNode::Send { recv: None, method: name, args: args[1..].to_vec(), block: block.clone(), parenthesized: *parenthesized };
}

// `options[:default]` once `options` is the Hash the call passed: its entry, not a Hash built and indexed on every call.
// Not a name Ruby would reject at run time (`:@foo?`, `:@1x`): that call raises NameError, which an `@foo?` would not.
fn ivar_name(arg: &Expr) -> Option<String> {
    let ExprNode::Lit { value: Literal::Sym { value } } = &*arg.node else { return None };
    value.as_str().strip_prefix('@').filter(|bare| ivar_ident(bare)).map(str::to_string)
}

/// A name `@name` makes an ivar of: not `ok?` or `1x`.
fn ivar_ident(bare: &str) -> bool {
    let mut chars = bare.chars();
    chars.next().is_some_and(|first| first.is_ascii_alphabetic() || first == '_' || !first.is_ascii())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || !c.is_ascii())
}

fn collapse_literal_index(e: &mut Expr) {
    let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*e.node else { return };
    let ExprNode::Hash { entries, .. } = &*r.node else { return };
    let [key] = args.as_slice() else { return };
    if method.as_str() != "[]" {
        return;
    }
    let ExprNode::Lit { value: key } = &*key.node else { return };
    let mut found = None;
    for (k, v) in entries {
        let ExprNode::Lit { value: k } = &*k.node else { return };
        match literal_eq(k, key) {
            Some(true) => found = Some(v.clone()),
            Some(false) => {}
            None => return,
        }
    }
    // Not a String: the Hash's entry is one object every call shares, where a literal in its place allocates per call.
    if found.as_ref().is_some_and(|v| matches!(&*v.node, ExprNode::Lit { value: Literal::Str { .. } } | ExprNode::StringInterp { .. })) {
        return;
    }
    *e = found.unwrap_or_else(|| lit(e.span, Literal::Nil));
}

fn valid_def_name(name: &Symbol) -> bool {
    let header = format!("def {name}\nend\n");
    let parsed = super::prism::parse_silent(header.as_bytes());
    let node = parsed.node();
    let Some(program) = node.as_program_node() else { return false };
    let nodes: Vec<_> = program.statements().body().iter().collect();
    let [node] = nodes.as_slice() else { return false };
    let Some(def) = node.as_def_node() else { return false };
    parsed.errors().next().is_none() && def.receiver().is_none() && def.name().as_slice() == name.as_str().as_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn a_naming_module_adds_class_methods_only_when_extended() {
        assert_eq!(framework_class_side("ActiveModel::Naming", false), Some(&["model_name"][..]));
        assert_eq!(framework_class_side("::ActiveModel::Naming", true), Some(&[][..]));
        assert_eq!(framework_class_side("ActiveModel::Translation", true), Some(&[][..]));
        assert_eq!(framework_class_side("ActiveModel::Conversion", false), None);
    }

    #[test]
    fn the_word_index_counts_what_the_scan_counts() {
        let texts = [
            "def foo; end\ndef self.foo; end\nfoo\nfoo()\nx.foo = 1\nfoo=1\nfoo == 2\nfoo?\nfoo!\nfoo?!\nfoo??\n",
            "foo? foo?\nfoo?=\nfoo!=\n a.foo?.bar foo!x foo?x\nundef foo\ndef  foo\nprivate def foo\n:foo :foo? :foo= :foo!\n",
            "_foo foo_ foo9 9foo Foo FOO é_foo fooé éfoo é foo é\n\"foo\" 'foo' foo.bar foo::Baz Baz::foo ::foo\n",
            "def\ndef \ndef self.\nself.foo\nfoo\nfoo=\n[]\n<=>\n== foo ==\n",
            "a\naa\na a\naaa aa a?\na=a=\n?\n!\n=\n_\n__\n1\n12\n",
            "",
            "foo",
            "foo?",
            "foo=",
        ];
        let sources: Vec<SourceFile> =
            texts.iter().enumerate().map(|(i, text)| SourceFile { path: format!("{i}.rb"), text: text.to_string() }).collect();
        let names = [
            "foo", "foo?", "foo!", "foo=", "foo??", "Foo", "FOO", "_foo", "foo_", "foo9", "9foo", "é_foo", "éfoo", "é", "bar", "baz",
            "a", "aa", "a?", "a=", "_", "__", "1", "12", "def", "self", "[]", "<=>", "==", "?", "!", "=", "", "foo bar", "foo.bar",
        ];
        let mentions = Mentions::new(&sources);
        for name in names {
            assert_eq!(mentions.count(name), mentions_scan(name, &sources), "{name:?}");
            assert_eq!(mentions.mentioned(name), mentions_scan(name, &sources) > 0, "{name:?}");
        }
        assert!(mentions.count("foo") > 0 && mentions.count("foo?") > 0 && mentions.count("a") > 0);
    }

    /// Many sources split into several chunks and counted on worker threads: the index
    /// holds the totals the one-pass scan gives, whatever the chunk boundaries.
    #[test]
    fn the_parallel_index_counts_what_the_scan_counts() {
        let sources: Vec<SourceFile> = (0..500)
            .map(|i| SourceFile {
                path: format!("{i}.rb"),
                text: format!("def run_{}\n  helper_{}(x)\n  shared? && flag!\n  self.shared = {i}\nend\nshared shared= [] ==\n", i % 7, i % 5),
            })
            .collect();
        let mentions = Mentions::new(&sources);
        for name in ["shared", "shared?", "shared=", "flag!", "helper_0", "helper_4", "run_3", "x", "end", "self", "[]", "==", "absent"] {
            assert_eq!(mentions.count(name), mentions_scan(name, &sources), "{name:?}");
        }
        assert_eq!(mentions.count("shared"), 1000);
    }

    /// A name the word index does not answer (an operator) is scanned once, however often
    /// it is asked: ingest asks `==` and `[]` per method, and scanning every source each time
    /// held a large app's ingest on one thread for ten minutes.
    #[test]
    fn a_scanned_name_is_scanned_once() {
        let sources = [SourceFile { path: "a.rb".to_string(), text: "a == b\nc[1]\n".to_string() }];
        let mentions = Mentions::new(&sources);
        for _ in 0..3 {
            assert_eq!(mentions.count("=="), 1);
            assert_eq!(mentions.count("[]"), 0);
        }
        assert_eq!(mentions.scans.borrow().len(), 2);
    }

    /// What `ancestors` and `class_method_table` were before `Named`: a scan
    /// of every model and library class per link of the chain.
    fn scanned_ancestors(app: &App, parents: &HashMap<ClassId, ClassId>, model: &ClassId) -> Vec<ClassId> {
        let mut out = Vec::new();
        let mut cur = parents.get(model);
        while let Some(p) = cur {
            if out.contains(p) || !(app.models.iter().any(|m| &m.name == p) || app.library_classes.iter().any(|lc| &lc.name == p)) {
                break;
            }
            out.push(p.clone());
            cur = parents.get(p);
        }
        out
    }

    fn scanned_class_method_table(app: &App, ancestors: &[ClassId]) -> HashMap<Symbol, MethodDef> {
        let mut table = HashMap::default();
        for id in ancestors.iter().rev() {
            let methods: Vec<&MethodDef> = match app.models.iter().find(|m| &m.name == id) {
                Some(model) => model.methods().collect(),
                None => app.library_classes.iter().filter(|lc| &lc.name == id).flat_map(|lc| lc.methods()).collect(),
            };
            for m in methods.into_iter().filter(|m| m.receiver == MethodReceiver::Class) {
                table.insert(m.name.clone(), m.clone());
            }
        }
        table
    }

    /// Models and library classes with the awkward shapes: a name reopened
    /// in two files (its methods merge, the later winning), a library class
    /// that shares a model's name (the model is read, not the library
    /// class), a parent cycle, and a parent no class defines.
    fn app() -> App {
        let tree: crate::vfs::FileTree = [
            ("db/schema.rb", "ActiveRecord::Schema.define do\n  create_table \"things\" do |t|\n    t.string \"name\"\n  end\nend\n"),
            ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  def self.shared = 1\nend\n"),
            ("app/models/thing.rb", "class Thing < ApplicationRecord\n  def self.own = 2\nend\n"),
            ("app/models/odd.rb", "class Odd < Vague\nend\n"),
        ]
        .into_iter()
        .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
        let mut app = crate::ingest::ingest_app_from_tree(tree).expect("ingest");
        for (file, src) in [
            ("lib/a.rb", "class Plain\n  def self.first = 1\nend\nclass Leaf < Plain\n  def self.leaf = 1\nend\n"),
            ("lib/b.rb", "class Plain\n  def self.second = 2\n  def self.first = 3\nend\nclass Thing\n  def self.shadowed = 4\nend\n"),
            ("lib/c.rb", "class Ping < Pong\n  def self.ping = 1\nend\nclass Pong < Ping\n  def self.pong = 1\nend\nclass Lost < Missing\nend\n"),
            ("lib/d.rb", "class Deep < Leaf\nend\nclass Deeper < Deep\nend\nclass Under < Thing\nend\n"),
        ] {
            app.library_classes.extend(crate::ingest::ingest_library_classes(src.as_bytes(), file).expect("library classes"));
        }
        app
    }

    #[test]
    fn named_lookups_match_the_scans_they_replaced() {
        let app = app();
        let parents: HashMap<ClassId, ClassId> = app
            .models
            .iter()
            .filter_map(|m| Some((m.name.clone(), m.parent.clone()?)))
            .chain(app.library_classes.iter().filter(|lc| !lc.is_module).filter_map(|lc| Some((lc.name.clone(), lc.parent.clone()?))))
            .collect();
        let named = Named::of(&app);
        let names: Vec<ClassId> =
            app.models.iter().map(|m| m.name.clone()).chain(app.library_classes.iter().map(|lc| lc.name.clone())).chain([ClassId(Symbol::from("Nobody"))]).collect();
        let mut longest = 0;
        for name in &names {
            let chain = ancestors(&named, &parents, name);
            assert_eq!(chain, scanned_ancestors(&app, &parents, name), "ancestors of {name:?}");
            longest = longest.max(chain.len());
            let mut lineage = vec![name.clone()];
            lineage.extend(chain);
            assert_eq!(class_method_table(&app, &named, &lineage), scanned_class_method_table(&app, &lineage), "class methods of {name:?}");
        }
        assert!(longest >= 3, "the fixture holds a chain of several links");
        let plain = class_method_table(&app, &named, &[ClassId(Symbol::from("Plain"))]);
        assert_eq!(plain.len(), 2, "a reopened class's methods merge: {:?}", plain.keys().collect::<Vec<_>>());
    }
}

/// The class `const_set` named, with the call's block as its body, read from the call's own source as a `class` body.
fn made_class(owner: &ClassId, name: &Symbol, base: &[Symbol], body: bool, call: Span, sources: &[SourceFile]) -> Result<LibraryClass, String> {
    let id = ClassId(Symbol::from(format!("{}::{}", owner.0.as_str(), name.as_str())));
    let parent = Some(ClassId(Symbol::from(base.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::"))));
    let mut class = LibraryClass {
        parent,
        ..LibraryClass::new(id.clone())
    };
    if !body {
        return Ok(class);
    }
    let source = call.file.0.checked_sub(1).and_then(|i| sources.get(i as usize)).ok_or("its block has no source")?;
    let parsed = super::prism::parse_silent(source.text.as_bytes());
    struct Find<'a> {
        start: usize,
        end: usize,
        id: &'a ClassId,
        path: &'a str,
        found: Option<Result<super::library_class::DeclBody, String>>,
    }
    impl<'pr> ruby_prism::Visit<'pr> for Find<'_> {
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            if self.found.is_none()
                && node.location().start_offset() == self.start
                && node.location().end_offset() == self.end
                && let Some(block) = node.block().and_then(|b| b.as_block_node())
            {
                self.found = Some(
                    super::library_class::walk_decl_body(block.body(), self.id, self.path, super::library_class::DeclBodyMode::Instance)
                        .map_err(|_| "its block is not a class body this can read".to_string()),
                );
            }
            ruby_prism::visit_call_node(self, node);
        }
    }
    let mut find = Find { start: call.start as usize, end: call.end as usize, id: &id, path: &source.path, found: None };
    ruby_prism::Visit::visit(&mut find, &parsed.node());
    let decl = find.found.ok_or("its block is not found in its source")??;
    class.replace_body(decl.ran);
    class.ran.take_walked(decl.constants, decl.includes, decl.unknown_calls);
    class.set_methods(decl.methods);
    class.conditional_definitions = decl.conditional_definitions;
    Ok(class)
}

/// `Class.new(Base, &block)`, or `Class.new(Base).tap { |k| k.class_eval(&block) if block }`: the base and the block's name.
fn class_factory(e: &Expr) -> Option<(&Expr, Symbol)> {
    fn new_of(e: &Expr) -> Option<&Expr> {
        match &*e.node {
            ExprNode::Send { recv: Some(c), method, args, .. }
                if method.as_str() == "new" && args.len() == 1 && matches!(&*c.node, ExprNode::Const { path } if path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).eq(["Class"])) =>
            {
                Some(&args[0])
            }
            _ => None,
        }
    }
    let block_var = |b: &Option<Expr>| match b.as_ref().map(|b| &*b.node) {
        Some(ExprNode::Var { name, .. }) => Some(name.clone()),
        _ => None,
    };
    let ExprNode::Send { recv, method, args, block, .. } = &*e.node else { return None };
    if let Some(base) = new_of(e) {
        return Some((base, block_var(block)?));
    }
    if method.as_str() != "tap" || !args.is_empty() {
        return None;
    }
    let base = new_of(recv.as_ref()?)?;
    if matches!(&*recv.as_ref()?.node, ExprNode::Send { block: Some(_), .. }) {
        return None;
    }
    let ExprNode::Lambda { params, rest_param: None, body, .. } = &*block.as_ref()?.node else { return None };
    let [it] = params.as_slice() else { return None };
    let body = match &*body.node {
        ExprNode::Seq { exprs } if exprs.len() == 1 => &exprs[0],
        _ => body,
    };
    let (eval, guard) = match &*body.node {
        ExprNode::If { cond, then_branch, else_branch } if matches!(&*else_branch.node, ExprNode::Lit { value: Literal::Nil }) => (then_branch, Some(cond)),
        _ => (body, None),
    };
    let ExprNode::Send { recv: Some(k), method, args, block, .. } = &*eval.node else { return None };
    let named = block_var(block)?;
    let on_it = matches!(&*k.node, ExprNode::Var { name, .. } if name == it);
    let guarded = guard.is_none_or(|c| matches!(&*c.node, ExprNode::Var { name, .. } if *name == named));
    (on_it && guarded && args.is_empty() && matches!(method.as_str(), "class_eval" | "class_exec" | "module_eval")).then_some((base, named))
}

fn makes_named_class(e: &Expr) -> bool {
    let mut found = matches!(&*e.node, ExprNode::Assign { target: LValue::Var { .. }, value } if class_factory(value).is_some());
    e.node.for_each_child(&mut |c| found = found || makes_named_class(c));
    found
}

fn defines_methods(e: &Expr) -> bool {
    let mut found = matches!(&*e.node, ExprNode::Send { method, .. }
        if matches!(method.as_str(), "define_method" | "define_singleton_method" | "class_eval" | "module_eval" | "attr_accessor" | "attr_reader" | "attr_writer" | "alias_method"));
    e.node.for_each_child(&mut |c| found = found || defines_methods(c));
    found
}

