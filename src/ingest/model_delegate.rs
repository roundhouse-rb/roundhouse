//! Expand model `delegate` declarations through statically known Rails
//! associations after concern items have been spliced into their models.

use crate::dialect::{LibraryClass, MethodDef, Model, ModelBodyItem};
use crate::expr::Expr;
use crate::ident::ClassId;
use crate::ingest::delegate::{expand_delegates, is_delegate_declaration};
use crate::det::{HashMap, HashSet};

#[derive(Clone, Default)]
struct MethodSurface {
    methods: HashMap<String, HashSet<usize>>,
}

pub(crate) fn lower_model_delegates(app: &mut crate::App) {
    let has_delegates = |models: &[Model]| {
        models.iter().any(|model| {
            model.body.iter().any(|item| {
                matches!(item, ModelBodyItem::Unknown { expr, .. } if is_delegate_declaration(expr))
            })
        })
    };
    if !has_delegates(&app.models) {
        return;
    }

    let mut params_specs =
        crate::lower::controller_to_library::params::collect_specs(&app.controllers);
    params_specs.mark_file_fields(&app.models);

    // Fixpoint over chained delegations: a model may delegate to a method
    // another model (or itself) only gains from an earlier `delegate`
    // (`TaxDocument` -> `City#state_abbreviation` -> `State#abbreviation`, or
    // `Task` -> `process` -> `process_instance#process`).
    const MAX_PASSES: usize = 8;
    for _ in 0..MAX_PASSES {
        let delegated_models: HashSet<_> = app
            .models
            .iter()
            .filter(|model| {
                model.body.iter().any(|item| {
                    matches!(item,
                        ModelBodyItem::Unknown { expr, .. } if is_delegate_declaration(expr))
                })
            })
            .map(|model| model.name.clone())
            .collect();
        if delegated_models.is_empty() {
            break;
        }

        let body_names = crate::lower::model_to_library::schema::share_model_body_names(&app.models, &Default::default());
        let blocked_names: HashMap<_, _> = app
            .models
            .iter()
            .filter(|model| delegated_models.contains(&model.name))
            .map(|model| {
                let names = crate::lower::model_to_library::method_names(
                    model,
                    &app.models,
                    &app.schema,
                    &params_specs,
                );
                (model.name.clone(), names)
            })
            .collect();

        let concern_methods: HashMap<_, _> = app
            .library_classes
            .iter()
            .map(|class| {
                (
                    class.name.clone(),
                    (class.methods().collect::<Vec<_>>(), class.cloned_includes()),
                )
            })
            .collect();
        let models_by_name: HashMap<_, _> = app
            .models
            .iter()
            .map(|model| (model.name.clone(), model))
            .collect();
        let concerns_by_name: HashMap<_, _> = app
            .library_classes
            .iter()
            .map(|class| (class.name.clone(), class))
            .collect();
        let association_targets: HashSet<_> = app
            .models
            .iter()
            .filter(|model| delegated_models.contains(&model.name))
            .flat_map(|model| {
                inherited_associations(model, &models_by_name)
                    .into_iter()
                    .flat_map(association_target_classes)
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .collect();
        let mut method_cache = HashMap::default();
        let available_methods: HashMap<_, _> = association_targets
            .iter()
            .filter_map(|target| {
                let model = models_by_name.get(target)?;
                Some((
                    target.clone(),
                    model_zero_argument_surface(
                        model,
                        &app.models,
                        &models_by_name,
                        &concerns_by_name,
                        &app.schema,
                        &params_specs,
                        &mut method_cache,
                    ),
                ))
            })
            .collect();

        let supported_by_model: HashMap<ClassId, HashSet<(String, String, usize)>> = app
            .models
            .iter()
            .filter(|model| delegated_models.contains(&model.name))
            .map(|model| {
                (
                    model.name.clone(),
                    supported_association_delegates(model, &models_by_name, &available_methods),
                )
            })
            .collect();
        let method_targets_by_model: HashMap<ClassId, HashSet<String>> = app
            .models
            .iter()
            .filter(|model| delegated_models.contains(&model.name))
            .map(|model| {
                let mut targets = inherited_reader_targets(model, &models_by_name, &concern_methods);
                // `Object#class` is always a zero-arg reader on a model;
                // `delegate.rs::receiver` emits `self.class.<method>` and
                // analysis checks it against the model's class methods.
                targets.insert("class".to_string());
                targets.insert("self.class".to_string());
                (model.name.clone(), targets)
            })
            .collect();

        let class_shapes_by_model: HashMap<ClassId, HashMap<String, Option<usize>>> = app
            .models
            .iter()
            .filter(|model| delegated_models.contains(&model.name))
            .map(|model| (model.name.clone(), class_side_shapes(app, model_levels(model, &models_by_name)).0))
            .collect();

        drop(body_names);
        let mut expanded_any = false;
        for model in &mut app.models {
            let mut unknown_calls: Vec<_> = model
                .body
                .iter()
                .filter_map(|item| match item {
                    ModelBodyItem::Unknown { expr, .. } if is_delegate_declaration(expr) => {
                        Some(expr.clone())
                    }
                    _ => None,
                })
                .collect();
            if unknown_calls.is_empty() {
                continue;
            }

            let methods: Vec<_> = model.methods().cloned().collect();
            let additional_methods = included_concern_method_bodies(model, &concern_methods);
            let supported_target_methods = supported_by_model
                .get(&model.name)
                .expect("supported delegate targets");
            let blocked = blocked_names
                .get(&model.name)
                .expect("delegate model surface");
            let method_targets = method_targets_by_model
                .get(&model.name)
                .expect("delegate reader targets");
            let generated = expand_delegates(
                &model.name,
                methods.iter(),
                &mut unknown_calls,
                &additional_methods,
                blocked,
                Some(supported_target_methods),
                method_targets,
                class_shapes_by_model.get(&model.name),
                &app.sources,
                &[],
                false,
            );
            if generated.is_empty() {
                continue;
            }
            expanded_any = true;
            let mut unexpanded_spans: Vec<_> = unknown_calls
                .iter()
                .filter(|expr| is_delegate_declaration(expr))
                .map(|expr| expr.span)
                .collect();
            model.body.retain(|item| match item {
                ModelBodyItem::Unknown { expr, .. } if is_delegate_declaration(expr) => {
                    if let Some(index) = unexpanded_spans.iter().position(|span| *span == expr.span) {
                        unexpanded_spans.remove(index);
                        true
                    } else {
                        false
                    }
                }
                _ => true,
            });
            model
                .body
                .extend(generated.into_iter().map(|method| ModelBodyItem::Method {
                    method,
                    leading_comments: Vec::new(),
                    leading_blank_line: true,
                }));
        }
        if !expanded_any {
            break;
        }
    }
}

/// Associations on `model` and its parent models (cycle-safe), so STI
/// subclasses can delegate through inherited `belongs_to` / `has_one`.
fn inherited_associations<'a>(
    model: &'a Model,
    models_by_name: &HashMap<ClassId, &'a Model>,
) -> Vec<&'a crate::dialect::Association> {
    let mut out = Vec::new();
    let mut seen_models = HashSet::default();
    let mut seen_names = HashSet::default();
    let mut current = Some(model);
    while let Some(m) = current {
        if !seen_models.insert(m.name.clone()) {
            break;
        }
        for assoc in m.associations() {
            if seen_names.insert(assoc.name().as_str()) {
                out.push(assoc);
            }
        }
        current = m.parent.as_ref().and_then(|p| models_by_name.get(p).copied());
    }
    out
}

/// Zero-arg non-association reader methods on `model`, its included concerns,
/// and its parent models (cycle-safe).
fn inherited_reader_targets(
    model: &Model,
    models_by_name: &HashMap<ClassId, &Model>,
    concern_methods: &HashMap<ClassId, (Vec<&MethodDef>, Vec<ClassId>)>,
) -> HashSet<String> {
    let mut names = HashSet::default();
    let mut seen_models = HashSet::default();
    let associations: HashSet<String> = inherited_associations(model, models_by_name)
        .into_iter()
        .map(|a| a.name().as_str().to_string())
        .collect();
    let mut shadowed: HashSet<String> = HashSet::default();
    let mut current = Some(model);
    while let Some(m) = current {
        if !seen_models.insert(m.name.clone()) {
            break;
        }
        for method in m.methods().filter(|method| method.receiver == crate::dialect::MethodReceiver::Instance) {
            let name = method.name.as_str().to_string();
            if shadowed.insert(name.clone())
                && !associations.contains(&name)
                && accepts_zero_args(method)
            {
                names.insert(name);
            }
        }
        // `attr_accessor :topic` / `attr_reader :topic` is still a class-body call here: its reader is lowered later.
        for reader in crate::lower::model_to_library::markers::attr_declared(m, true) {
            let name = reader.as_str().to_string();
            if shadowed.insert(name.clone()) && !associations.contains(&name) {
                names.insert(name);
            }
        }
        // `has_one_attached :file` / `has_many_attached :files` / `has_rich_text :body`
        // synthesize attachment/rich-text reader methods later in lowering, so
        // `delegate :filename, :byte_size, to: :file` targets them as methods on self.
        for (_, attr) in crate::lower::attached::attached_attrs(m)
            .into_iter()
            .chain(crate::lower::attached::many_attached_attrs(m))
        {
            let name = attr.as_str().to_string();
            if shadowed.insert(name.clone()) && !associations.contains(&name) {
                names.insert(name);
            }
        }
        for item in &m.body {
            if let ModelBodyItem::Unknown { expr, .. } = item
                && let crate::expr::ExprNode::Send { recv: None, method, args, .. } = &*expr.node
                && method.as_str() == "has_rich_text"
                && let Some(first) = args.first()
            {
                let rich_name = match &*first.node {
                    crate::expr::ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => Some(value.as_str().to_string()),
                    crate::expr::ExprNode::Lit { value: crate::expr::Literal::Str { value } } => Some(value.clone()),
                    _ => None,
                };
                if let Some(name) = rich_name
                    && shadowed.insert(name.clone())
                    && !associations.contains(&name)
                {
                    names.insert(name);
                }
            }
        }
        let mut concern_seen = HashSet::default();
        let mut concern_pending = crate::analyze::model_includes(m);
        while let Some(concern) = concern_pending.pop() {
            if !concern_seen.insert(concern.clone()) {
                continue;
            }
            if let Some((included_methods, includes)) = concern_methods.get(&concern) {
                for method in included_methods
                    .iter()
                    .filter(|method| method.receiver == crate::dialect::MethodReceiver::Instance)
                {
                    let name = method.name.as_str().to_string();
                    if shadowed.insert(name.clone())
                        && !associations.contains(&name)
                        && accepts_zero_args(method)
                    {
                        names.insert(name);
                    }
                }
                concern_pending.extend(includes.iter().cloned());
            }
        }
        current = m.parent.as_ref().and_then(|p| models_by_name.get(p).copied());
    }
    names
}

/// For each model concern, the class-method shapes its includers answer, `None` where two includers disagree.
pub(super) fn concern_class_shapes(
    app: &crate::App,
    model_concerns: &HashSet<ClassId>,
) -> HashMap<ClassId, HashMap<String, Option<usize>>> {
    // Not walked for an app none of whose concerns delegates to its class: the shapes would go unread.
    let delegates_to_class = app.library_classes.iter().any(|class| {
        model_concerns.contains(&class.name)
            && class.calls().any(|call| super::delegate::is_delegate_declaration(call) && super::delegate::includer_free_target(call))
    });
    if !delegates_to_class {
        return HashMap::default();
    }
    let models_by_name: HashMap<_, _> = app.models.iter().map(|model| (model.name.clone(), model)).collect();
    // Not one includer per opening: a class reopened in another file answers with all of its openings.
    let mut openings: HashMap<ClassId, Vec<&LibraryClass>> = HashMap::default();
    for class in app.library_classes.iter().filter(|class| !class.is_module) {
        openings.entry(class.name.clone()).or_default().push(class);
    }
    let mut out: HashMap<ClassId, HashMap<String, Option<usize>>> = HashMap::default();
    let mut consumers: HashMap<ClassId, usize> = HashMap::default();
    let mut merge = |modules: &[ClassId], shapes: &HashMap<String, Option<usize>>| {
        for concern in modules.iter().filter(|concern| model_concerns.contains(*concern)) {
            let merged = out.entry(concern.clone()).or_default();
            let earlier = consumers.entry(concern.clone()).or_default();
            // An includer without the method answers it elsewhere (`Class#name`), so one shape is no agreement.
            for (name, known) in merged.iter_mut() {
                if !shapes.contains_key(name) {
                    *known = None;
                }
            }
            for (name, shape) in shapes {
                let shape = if *earlier > 0 && !merged.contains_key(name) { None } else { *shape };
                merged.entry(name.clone()).and_modify(|known| if *known != shape { *known = None }).or_insert(shape);
            }
            *earlier += 1;
        }
    };
    for model in &app.models {
        let (shapes, modules) = class_side_shapes(app, model_levels(model, &models_by_name));
        merge(&modules, &shapes);
    }
    let mut names: Vec<&ClassId> = openings.keys().collect();
    names.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
    for name in names {
        let mut levels = Vec::new();
        let mut seen = HashSet::default();
        let mut current = Some(name);
        while let Some(c) = current {
            let Some(parts) = openings.get(c) else { break };
            if !seen.insert(c.clone()) {
                break;
            }
            levels.push((
                parts.iter().flat_map(|part| part.methods()).collect(),
                parts.iter().flat_map(|part| super::app::include_statements(part)).collect(),
            ));
            current = parts.iter().find_map(|part| part.parent.as_ref());
        }
        let (shapes, modules) = class_side_shapes(app, levels);
        merge(&modules, &shapes);
    }
    out
}

/// A model and its model superclasses, nearest first: each one's methods and its include calls.
fn model_levels<'m>(model: &'m Model, models_by_name: &HashMap<ClassId, &'m Model>) -> Vec<(Vec<&'m MethodDef>, Vec<Vec<ClassId>>)> {
    let mut levels = Vec::new();
    let mut seen = HashSet::default();
    let mut current = Some(model);
    while let Some(m) = current {
        if !seen.insert(m.name.clone()) {
            break;
        }
        levels.push((m.methods().collect(), crate::app::model_include_groups(m)));
        current = m.parent.as_ref().and_then(|p| models_by_name.get(p).copied());
    }
    levels
}

/// The positional arity of each class method a class answers, read in Ruby's lookup order, `None` where a fixed-arity
/// forwarder cannot reproduce the signature; with the modules that order passes through. `levels` is the class and
/// its superclasses, nearest first.
fn class_side_shapes(app: &crate::App, levels: Vec<(Vec<&MethodDef>, Vec<Vec<ClassId>>)>) -> (HashMap<String, Option<usize>>, Vec<ClassId>) {
    // Not one opening per module: a reopened module's carrier defs may sit in any of its openings.
    let mut modules_by_name: HashMap<ClassId, Vec<&MethodDef>> = HashMap::default();
    for class in app.library_classes.iter().filter(|class| class.is_module) {
        modules_by_name.entry(class.name.clone()).or_default().extend(class.methods());
    }
    // Not each level's includes on their own: a module a superclass already mixes in keeps the superclass's place.
    let include_graph = crate::app::IncludeGraph::new(&app.library_classes);
    let mut inherited: HashSet<ClassId> = HashSet::default();
    let mut mixins: Vec<Vec<ClassId>> = vec![Vec::new(); levels.len()];
    for (at, (_, groups)) in levels.iter().enumerate().rev() {
        mixins[at] = include_graph.ancestors(groups.clone(), &inherited);
        inherited.extend(mixins[at].iter().cloned());
    }
    let mut shapes: HashMap<String, Option<usize>> = HashMap::default();
    for ((methods, _), modules) in levels.iter().zip(&mixins) {
        // Not a concern's carrier def spliced into the class: it answers from the module's place in the order.
        let own = methods.iter().copied().filter(|method| !app.concern_class_side_spans.contains(&method.name_span));
        absorb(&mut shapes, owner_class_shapes(own));
        for module in modules {
            let carried = modules_by_name
                .get(module)
                .into_iter()
                .flat_map(|methods| methods.iter().copied())
                .filter(|method| app.concern_class_side_spans.contains(&method.name_span));
            absorb(&mut shapes, owner_class_shapes(carried));
        }
    }
    (shapes, mixins.into_iter().flatten().collect())
}

/// One owner's class-method shapes: within an owner the later `def` replaces the earlier.
fn owner_class_shapes<'m>(methods: impl Iterator<Item = &'m MethodDef>) -> HashMap<String, Option<usize>> {
    methods
        .filter(|method| method.receiver == crate::dialect::MethodReceiver::Class)
        .map(|method| {
            let shape = exact_positional_arity(method).filter(|_| !uses_implicit_block(&method.body));
            (method.name.as_str().to_string(), shape)
        })
        .collect()
}

fn absorb(shapes: &mut HashMap<String, Option<usize>>, owner: HashMap<String, Option<usize>>) {
    for (name, shape) in owner {
        shapes.entry(name).or_insert(shape);
    }
}

fn accepts_zero_args(method: &MethodDef) -> bool {
    exact_positional_arity(method) == Some(0) && !uses_implicit_block(&method.body)
}

fn included_concern_method_bodies(
    model: &Model,
    concern_methods: &HashMap<ClassId, (Vec<&MethodDef>, Vec<ClassId>)>,
) -> Vec<Expr> {
    let mut pending = crate::analyze::model_includes(model);
    let mut methods = Vec::new();
    let mut seen = HashSet::default();
    while let Some(concern) = pending.pop() {
        if !seen.insert(concern.clone()) {
            continue;
        }
        if let Some((included_methods, includes)) = concern_methods.get(&concern) {
            methods.extend(
                included_methods
                    .iter()
                    .filter(|method| {
                        method.receiver == crate::dialect::MethodReceiver::Instance
                    })
                    .map(|method| method.body.clone()),
            );
            pending.extend(includes.iter().cloned());
        }
    }
    methods
}

fn exact_positional_arity(method: &MethodDef) -> Option<usize> {
    if method.unsupported_formals.is_some()
        || method.has_anonymous_block
        || method.block_param.is_some()
        || method
            .params
            .iter()
            .any(|param| param.default.is_some() || param.keyword || param.rest || param.forwarding)
    {
        return None;
    }
    Some(method.params.len())
}

fn model_zero_argument_surface(
    model: &Model,
    all_models: &[Model],
    models: &HashMap<ClassId, &Model>,
    library_classes: &HashMap<ClassId, &LibraryClass>,
    schema: &crate::schema::Schema,
    params_specs: &crate::lower::controller_to_library::params::ParamsSpecs,
    cache: &mut HashMap<ClassId, MethodSurface>,
) -> MethodSurface {
    if let Some(surface) = cache.get(&model.name) {
        return surface.clone();
    }

    // Ingest does not produce a model whose parents loop: classes that only
    // inherit from each other are not models. Should that ever change, this
    // walk must end rather than abort `check`, so the model in progress
    // answers empty to anything that reaches it again.
    cache.insert(model.name.clone(), MethodSurface::default());

    let mut surface = MethodSurface::default();
    if let Some(parent) = &model.parent {
        if let Some(parent_model) = models.get(parent) {
            surface = model_zero_argument_surface(
                parent_model,
                all_models,
                models,
                library_classes,
                schema,
                params_specs,
                cache,
            );
        }
    }

    // Use the same synthesized model methods that the emitter will lower;
    // hand-building fields and association accessors here can silently drift
    // from the real model surface as Rails support grows.
    let model_methods =
        crate::lower::model_to_library::build_methods(model, all_models, schema, params_specs);
    add_method_definitions(model_methods.iter(), &mut surface);

    let mut seen = HashSet::default();
    // Surface insertion is last-definition-wins, and Ruby gives the last
    // included concern lookup precedence. Preserve source order here.
    for include in crate::analyze::model_includes(model) {
        append_concern_surface(&include, library_classes, &mut seen, &mut surface);
    }
    add_method_definitions(model.methods(), &mut surface);

    cache.insert(model.name.clone(), surface.clone());
    surface
}

fn append_concern_surface(
    concern: &ClassId,
    library_classes: &HashMap<ClassId, &LibraryClass>,
    seen: &mut HashSet<ClassId>,
    surface: &mut MethodSurface,
) {
    if !seen.insert(concern.clone()) {
        return;
    }
    let Some(class) = library_classes.get(concern) else {
        return;
    };
    for include in class.includes() {
        append_concern_surface(include, library_classes, seen, surface);
    }
    add_method_definitions(class.methods(), surface);
}

fn add_method_definitions<'a>(
    methods: impl IntoIterator<Item = &'a MethodDef>,
    surface: &mut MethodSurface,
) {
    for method in methods {
        if method.receiver != crate::dialect::MethodReceiver::Instance {
            continue;
        }
        let name = method.name.as_str().to_string();
        let arities = if method.visibility == crate::dialect::MethodVisibility::Public {
            exact_positional_arity(method)
                .filter(|_| !uses_implicit_block(&method.body))
                .map(|arity| [arity].into_iter().collect())
                .unwrap_or_default()
        } else {
            HashSet::default()
        };
        surface.methods.insert(name, arities);
    }
}

fn uses_implicit_block(expr: &Expr) -> bool {
    if matches!(&*expr.node, crate::expr::ExprNode::Yield { .. })
        || matches!(&*expr.node, crate::expr::ExprNode::Send { method, .. } if method.as_str() == "block_given?")
    {
        return true;
    }
    let mut found = false;
    expr.node
        .for_each_child(&mut |child| found |= uses_implicit_block(child));
    found
}

fn association_target_classes(association: &crate::dialect::Association) -> Vec<&ClassId> {
    use crate::dialect::Association;

    match association {
        Association::BelongsTo {
            target,
            polymorphic_targets,
            ..
        } => {
            if polymorphic_targets.is_empty() {
                vec![target]
            } else {
                polymorphic_targets.iter().collect()
            }
        }
        Association::HasOne { target, .. }
        | Association::HasMany { target, .. }
        | Association::HasAndBelongsToMany { target, .. } => vec![target],
    }
}

fn supported_association_delegates(
    model: &Model,
    models_by_name: &HashMap<ClassId, &Model>,
    available_methods: &HashMap<ClassId, MethodSurface>,
) -> HashSet<(String, String, usize)> {
    let mut supported = HashSet::default();
    for association in inherited_associations(model, models_by_name) {
        if !matches!(
            association,
            crate::dialect::Association::BelongsTo { .. }
                | crate::dialect::Association::HasOne { .. }
        ) {
            continue;
        }
        let targets = association_target_classes(association);
        let Some((first, rest)) = targets.split_first() else {
            continue;
        };
        let Some(first_methods) = available_methods.get(*first) else {
            continue;
        };
        for (method, arities) in &first_methods.methods {
            for arity in arities {
                if rest.iter().all(|target| {
                    available_methods.get(*target).is_some_and(|methods| {
                        methods
                            .methods
                            .get(method)
                            .is_some_and(|set| set.contains(arity))
                    })
                }) {
                    supported.insert((
                        association.name().as_str().to_string(),
                        method.clone(),
                        *arity,
                    ));
                }
            }
        }
    }
    supported
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ident::Symbol;
    use std::path::PathBuf;

    /// No source reaches this today, so the loop is built by hand.
    #[test]
    fn a_parent_cycle_ends_the_surface_walk_with_what_the_classes_define() {
        let files = [
            ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n"),
            ("app/models/a.rb", "class A < ApplicationRecord\n  def from_a\n    'a'\n  end\nend\n"),
            ("app/models/b.rb", "class B < ApplicationRecord\n  def from_b\n    'b'\n  end\nend\n"),
        ];
        let mut app = crate::ingest::ingest_app_from_tree(
            files
                .iter()
                .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
                .collect(),
        )
        .expect("ingest");
        for (name, parent) in [("A", "B"), ("B", "A")] {
            let model = app.models.iter_mut().find(|m| m.name.0.as_str() == name).expect(name);
            model.parent = Some(ClassId(Symbol::from(parent)));
        }

        let models: HashMap<_, _> = app.models.iter().map(|m| (m.name.clone(), m)).collect();
        let classes: HashMap<_, _> = app.library_classes.iter().map(|c| (c.name.clone(), c)).collect();
        let specs = crate::lower::controller_to_library::params::collect_specs(&app.controllers);
        let surface = model_zero_argument_surface(
            models[&ClassId(Symbol::from("B"))],
            &app.models,
            &models,
            &classes,
            &app.schema,
            &specs,
            &mut HashMap::default(),
        );
        assert!(surface.methods.contains_key("from_a"));
        assert!(surface.methods.contains_key("from_b"));
    }
}
