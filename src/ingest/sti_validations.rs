//! A subclass of a concrete model (`class Feature < Article`, Rails'
//! STI shape) runs its parent's validations and then its own
//! (activerecord 8.1.4, #1360). `ModelBases` keeps such a subclass a
//! library class, a model only under an abstract parent, and its class
//! body's `validate` / `validates` / `validates_with` were dropped
//! (reported), so only the parent's checks ran on it.
//!
//! The subclass's declarations are ingested as model DSL and appended to
//! the nearest model ancestor's body, each guarded by `is_a?(Feature)`,
//! so the parent's one synthesized `validate` runs them for a `Feature`
//! only, after its own. A deeper subclass's come after its parent's.
//! A `validates_with` is guarded where it expands
//! (`app.validates_with_guards`); one with its own `if:` / `unless:`, or
//! a declaration ingest can't hold, stays as it was: dropped and reported.
//!
//! A `belongs_to` goes there too, and the subclass inherits its reader and
//! writer. What it asks of a record is guarded: the parent has to exist for
//! a `Feature` only, as the presence validation Rails makes of it. One the
//! model or another subclass has by the same name, and one that writes when
//! its record is saved (`touch:`, `counter_cache:`, `default:`), stays reported.
//!
//! So does a `scope`: called on the subclass, a model's scope is limited to the subclass's rows (`lower::sti_scope`).
//! Neither for a table with no `type`, where a row does not say which class it is.
//! One that names a constant or a class method of the subclass's own stays reported, as the model has neither.

use crate::dialect::{Association, ModelBodyItem};
use crate::expr::{BoolOpKind, Expr, ExprNode};
use crate::ident::{ClassId, Symbol};
use crate::App;
use crate::ingest::prism_api::PrismLocation;

use super::util::{class_name_path, constant_id_str, find_all_classes_with_scope, flatten_statements};

const DECLARATIONS: &[&str] = &["validate", "validates", "validates_with", "belongs_to", "scope"];

/// One class's declarations: ingested, guarded, and the source offsets
/// of the calls they came from.
pub(super) struct Harvested {
    class: ClassId,
    items: Vec<ModelBodyItem>,
    /// The presence validation of each `belongs_to` among them, for one that is required.
    presence: Vec<(Symbol, crate::dialect::Validation)>,
    /// Each `scope`, and its call's source offsets.
    scopes: Vec<(ModelBodyItem, (u32, u32))>,
    guard: Expr,
    calls: Vec<(u32, u32)>,
    /// The (file, start) of each `validates_with` among them.
    guards: Vec<(u32, u32)>,
}

/// The validation declarations of each class in `source` that has a
/// superclass. Which of them is under a model is known only once every
/// file is read (`apply`).
pub(super) fn harvest(source: &[u8], file: &str) -> Vec<Harvested> {
    let result = super::prism::parse_silent(source);
    let root = result.node();
    let mut out = Vec::new();
    for (scope, class) in find_all_classes_with_scope(&root) {
        if class.superclass().is_none() {
            continue;
        }
        let Some(path) = class_name_path(&class) else { continue };
        let mut full = scope.clone();
        full.extend(path);
        let id = ClassId(Symbol::from(full.join("::")));
        let Some(body) = class.body() else { continue };
        let stmts = flatten_statements(body);
        let consts = super::model::ClassConsts::collect(&stmts, file);
        let class_start = class.location().start_offset();
        let Some(guard) = guard(&full.join("::"), class_start, file, &id, &consts) else { continue };
        let mut items = Vec::new();
        let mut presence = Vec::new();
        let mut scopes = Vec::new();
        let own = own_names(&stmts);
        let mut calls = Vec::new();
        let mut guards = Vec::new();
        for stmt in &stmts {
            let Some(call) = stmt.as_call_node() else { continue };
            let method = constant_id_str(&call.name());
            if call.receiver().is_some() || !DECLARATIONS.contains(&method) {
                continue;
            }
            let (start, end) = (stmt.location().start_offset(), stmt.location().end_offset());
            let got = if method == "validates_with" {
                if has_condition(&call) {
                    continue;
                }
                // Kept as written: `validates_with::expand` reads the
                // call's own source, and adds the guard it's given.
                guards.push(start as u32);
                super::model::ingest_model_body_items(stmt, &id, file, Vec::new(), None, &consts).ok()
            } else {
                super::model::ingest_model_body_items(stmt, &id, file, Vec::new(), None, &consts).ok()
            };
            let Some(got) = got.filter(|got: &Vec<ModelBodyItem>| !got.is_empty() && got.iter().all(is_declaration)) else {
                continue;
            };
            if let [ModelBodyItem::Scope { scope, .. }] = got.as_slice() {
                if !names_any(&scope.body, &own) && !scope.params.iter().any(|p| p.default.as_ref().is_some_and(|d| names_any(d, &own))) {
                    scopes.extend(got.into_iter().map(|item| (item, (start as u32, end as u32))));
                }
                continue;
            }
            if let [ModelBodyItem::Association { assoc, .. }] = got.as_slice() {
                // `message: :required`, as Rails' builder writes it.
                let text = format!("{}validates :{}, presence: {{ message: :required }}", " ".repeat(start), assoc.name().as_str());
                let Some(ModelBodyItem::Validation { validation, .. }) =
                    ingest_text(&text, file, &id, &consts).and_then(|items| items.into_iter().next())
                else {
                    continue;
                };
                presence.push((assoc.name().clone(), validation));
            }
            items.extend(got);
            calls.push((start as u32, end as u32));
        }
        if !items.is_empty() || !scopes.is_empty() {
            crate::dialect::replace_validation_callbacks(&mut items);
            let items = items.into_iter().map(|item| guarded(item, &guard)).collect();
            let file_id = super::sources::file_id(file).0;
            let guards = guards.into_iter().filter(|g| calls.iter().any(|(s, _)| s == g)).map(|g| (file_id, g)).collect();
            out.push(Harvested { class: id, items, presence, scopes, guard, calls, guards });
        }
    }
    out
}

/// The guard `is_a?(<class>)`, as `if: -> { … }` builds it.
fn guard(class: &str, at: usize, file: &str, owner: &ClassId, consts: &super::model::ClassConsts) -> Option<Expr> {
    let text = format!("{}validates :__sti, presence: true, if: -> {{ is_a?({class}) }}", " ".repeat(at));
    match ingest_text(&text, file, owner, consts)?.into_iter().next()? {
        ModelBodyItem::Validation { validation, .. } => validation.if_cond,
        _ => None,
    }
}

fn ingest_text(text: &str, file: &str, owner: &ClassId, consts: &super::model::ClassConsts) -> Option<Vec<ModelBodyItem>> {
    let result = super::prism::parse_silent(text.as_bytes());
    let root = result.node();
    let stmt = root.as_program_node()?.statements().body().iter().next()?;
    super::model::ingest_model_body_items(&stmt, owner, file, Vec::new(), None, consts).ok()
}

fn has_condition(call: &ruby_prism::CallNode<'_>) -> bool {
    call.arguments().is_some_and(|args| {
        args.arguments().iter().any(|arg| {
            arg.as_keyword_hash_node().is_some_and(|hash| {
                hash.elements().iter().any(|el| {
                    el.as_assoc_node()
                        .and_then(|a| super::util::symbol_value(&a.key()))
                        .is_some_and(|k| k == "if" || k == "unless")
                })
            })
        })
    })
}

fn is_declaration(item: &ModelBodyItem) -> bool {
    match item {
        ModelBodyItem::Validation { .. } => true,
        ModelBodyItem::Association {
            assoc: Association::BelongsTo { polymorphic: false, touch: None, counter_cache: None, default: None, .. }, ..
        } => true,
        ModelBodyItem::Scope { .. } => true,
        ModelBodyItem::Unknown { expr, .. } => {
            matches!(&*expr.node, ExprNode::Send { recv: None, method, .. } if method.as_str() == "validates_with")
        }
        _ => false,
    }
}

/// `item`, run only when `guard` holds (and its own `if:` too).
fn guarded(item: ModelBodyItem, guard: &Expr) -> ModelBodyItem {
    match item {
        ModelBodyItem::Validation { mut validation, span, leading_comments, leading_blank_line } => {
            validation.if_cond = Some(match validation.if_cond.take() {
                None => guard.clone(),
                Some(own) => Expr::new(
                    own.span,
                    ExprNode::BoolOp { op: BoolOpKind::And, surface: Default::default(), left: guard.clone(), right: own },
                ),
            });
            ModelBodyItem::Validation { validation, span, leading_comments, leading_blank_line }
        }
        other => other,
    }
}

/// Each harvested class under a model: its declarations go on the
/// nearest model ancestor, a nearer subclass's first, and its calls
/// leave the library class's dropped list.
pub(super) fn apply(
    app: &mut App,
    harvested: Vec<Harvested>,
    owned: &crate::det::HashSet<(ClassId, crate::span::Span)>,
    required_by_default: bool,
) {
    let parent_of = |app: &App, name: &str| -> Option<String> {
        let lc = app.library_classes.iter().find(|c| c.name.0.as_str() == name)?;
        Some(lc.parent.as_ref()?.0.as_str().trim_start_matches("::").to_string())
    };
    // (depth below the model, model index, harvest)
    let mut placed: Vec<(usize, usize, Harvested)> = Vec::new();
    for mut h in harvested {
        let declined: Vec<_> = h.items.iter().filter(|item| owned.contains(&(h.class.clone(), item.span()))).map(ModelBodyItem::span).collect();
        h.items.retain(|item| !declined.contains(&item.span()));
        h.calls.retain(|(start, end)| !declined.iter().any(|span| (span.start, span.end) == (*start, *end)));
        let mut cur = h.class.0.as_str().to_string();
        let mut depth = 0;
        let model = loop {
            let Some(parent) = parent_of(app, &cur) else { break None };
            depth += 1;
            if let Some(i) = app.models.iter().position(|m| m.name.0.as_str() == parent) {
                break Some(i);
            }
            if depth > 32 {
                break None;
            }
            cur = parent;
        };
        if let Some(i) = model {
            placed.push((depth, i, h));
        }
    }
    placed.sort_by_key(|(depth, ..)| *depth);
    decline_shared_names(app, &mut placed);
    for (_, i, mut h) in placed {
        require_parents(&mut h, required_by_default);
        // Replacing a callback in one STI subclass must leave its parent's
        // callback intact for the parent and sibling records.
        let methods: Vec<_> = h.items.iter().filter_map(|item| match item {
            ModelBodyItem::Validation { validation, .. } => match validation.rules.first() {
                Some(crate::dialect::ValidationRule::Custom { method, .. }) => Some(method),
                _ => None,
            },
            _ => None,
        }).collect();
        for item in &mut app.models[i].body {
            if let ModelBodyItem::Validation { validation, .. } = item
                && validation.rules.iter().any(|r| matches!(r, crate::dialect::ValidationRule::Custom { method, .. } if methods.contains(&method)))
            {
                let outside = Expr::new(h.guard.span, ExprNode::Send {
                    recv: Some(h.guard.clone()), method: Symbol::from("!"), args: vec![], block: None, parenthesized: false,
                });
                validation.if_cond = Some(match validation.if_cond.take() {
                    Some(own) => Expr::new(own.span, ExprNode::BoolOp { op: BoolOpKind::And, surface: Default::default(), left: outside, right: own }),
                    None => outside,
                });
            }
        }
        app.models[i].body.extend(h.items);
        for (scope, call) in h.scopes {
            app.models[i].body.push(scope);
            h.calls.push(call);
        }
        for key in h.guards {
            let (file, start) = key;
            app.validates_with_guards.push(crate::app::ValidatesWithGuard { file, start, class: h.class.0.as_str().to_string() });
        }
        if let Some(lc) = app.library_classes.iter_mut().find(|c| c.name == h.class) {
            lc.unknown_calls.retain(|call| !h.calls.contains(&(call.span.start, call.span.end)));
        }
    }
}

/// Leaves reported each `belongs_to` whose name the model, or another of its subclasses, gives something else, and one
/// whose target a class in another module would find elsewhere, or whose key is no column of the table.
fn decline_shared_names(app: &App, placed: &mut [(usize, usize, Harvested)]) {
    let module = |class: &ClassId| class.0.as_str().rsplit_once("::").map(|(module, _)| module.to_string());
    let associations = |h: &Harvested| -> Vec<Association> {
        h.items.iter().filter_map(|item| match item { ModelBodyItem::Association { assoc, .. } => Some(assoc.clone()), _ => None }).collect()
    };
    let all: Vec<(usize, ClassId, Association)> =
        placed.iter().flat_map(|(_, i, h)| associations(h).into_iter().map(|a| (*i, h.class.clone(), a))).collect();
    let scope_name = |item: &ModelBodyItem| match item { ModelBodyItem::Scope { scope, .. } => Some(scope.name.clone()), _ => None };
    let scopes: Vec<(usize, ClassId, Symbol)> = placed
        .iter()
        .flat_map(|(_, i, h)| h.scopes.iter().filter_map(|(item, _)| Some((*i, h.class.clone(), scope_name(item)?))).collect::<Vec<_>>())
        .collect();
    let sti = crate::lower::sti_scope::sti_bases_during_ingest(app);
    for (_, i, h) in placed.iter_mut() {
        let model = &app.models[*i];
        let class = h.class.clone();
        let typed = sti.contains_key(&class);
        h.scopes.retain(|(item, _)| {
            let Some(name) = scope_name(item) else { return false };
            // Not one the subclass, or a class under the same model, writes as a class method: that one answers there.
            let written = app.library_classes.iter().any(|lc| {
                sti.get(&lc.name) == Some(&model.name)
                    && lc.methods.iter().any(|m| m.receiver == crate::dialect::MethodReceiver::Class && m.name == name)
            });
            typed
                && !written
                && module(&class) == module(&model.name)
                && model.scopes().all(|own| own.name != name)
                && model.methods().all(|m| m.name != name)
                && !scopes.iter().any(|(at, other, taken)| at == i && *other != class && *taken == name)
        });
        let table = app.schema.tables.get(&model.table.0);
        let taken = |assoc: &Association| {
            // Rails looks for the target inside the class that declares it first.
            let inside = |class: &ClassId, target: &ClassId| {
                let name = format!("{}::{}", class.0.as_str(), target.0.as_str());
                app.models.iter().any(|m| m.name.0.as_str() == name)
            };
            !typed
                || module(&h.class) != module(&model.name)
                || matches!(assoc, Association::BelongsTo { target, .. } if inside(&class, target) || inside(&model.name, target))
                || matches!(assoc, Association::BelongsTo { foreign_key, .. } if table.is_some_and(|t| t.columns.iter().all(|c| c.name != *foreign_key)))
                || model.associations().any(|own| own.name() == assoc.name())
                || model.methods().any(|m| m.name == *assoc.name())
                || all.iter().any(|(at, class, other)| at == i && *class != h.class && other.name() == assoc.name())
        };
        let declined: Vec<_> = h
            .items
            .iter()
            .filter(|item| matches!(item, ModelBodyItem::Association { assoc, .. } if taken(assoc)))
            .map(ModelBodyItem::span)
            .collect();
        h.items.retain(|item| !declined.contains(&item.span()));
        h.calls.retain(|(start, end)| !declined.iter().any(|span| (span.start, span.end) == (*start, *end)));
    }
}

/// Makes each `belongs_to` optional on the model, and a required one's presence the subclass's own validation.
fn require_parents(h: &mut Harvested, required_by_default: bool) {
    let mut items = Vec::new();
    for mut item in std::mem::take(&mut h.items) {
        let mut required = None;
        if let ModelBodyItem::Association { assoc: Association::BelongsTo { name, optional, optional_unwritten, .. }, span, .. } = &mut item {
            if if *optional_unwritten { required_by_default } else { !*optional } {
                required = h.presence.iter().find(|(of, _)| of == name).map(|(_, validation)| (validation.clone(), *span));
            }
            (*optional, *optional_unwritten) = (true, false);
        }
        items.push(item);
        if let Some((validation, span)) = required {
            items.push(guarded(ModelBodyItem::Validation { validation, span, leading_comments: Vec::new(), leading_blank_line: false }, &h.guard));
        }
    }
    h.items = items;
}

/// The constants, classes and class methods a class body gives the class itself.
fn own_names(stmts: &[ruby_prism::Node<'_>]) -> Vec<String> {
    let mut names = Vec::new();
    for stmt in stmts {
        if let Some(write) = stmt.as_constant_write_node() {
            names.push(constant_id_str(&write.name()).to_string());
        } else if let Some(path) = stmt.as_class_node().and_then(|c| class_name_path(&c)) {
            names.extend(path);
        } else if let Some(def) = stmt.as_def_node().filter(|d| d.receiver().is_some()) {
            names.push(constant_id_str(&def.name()).to_string());
        } else if let Some(body) = stmt.as_singleton_class_node().and_then(|c| c.body()) {
            for inner in flatten_statements(body) {
                if let Some(def) = inner.as_def_node() {
                    names.push(constant_id_str(&def.name()).to_string());
                } else if let Some(call) = inner.as_call_node().filter(|c| c.name().as_slice().starts_with(b"attr")) {
                    names.extend(call.arguments().iter().flat_map(|a| a.arguments().iter().collect::<Vec<_>>()).filter_map(|a| super::util::symbol_value(&a)));
                }
            }
        }
    }
    names
}

/// Whether `expr` reads one of `names` as the class body does: bare, or on `self`.
fn names_any(expr: &Expr, names: &[String]) -> bool {
    let has = |name: &Symbol| names.iter().any(|n| n == name.as_str());
    let here = match &*expr.node {
        ExprNode::Const { path } => path.first().is_some_and(has),
        ExprNode::Send { recv, method, .. } => recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) && has(method),
        ExprNode::MethodRef { name, .. } => has(name),
        _ => false,
    };
    let mut found = here;
    expr.node.for_each_child(&mut |child| found = found || names_any(child, names));
    found
}
