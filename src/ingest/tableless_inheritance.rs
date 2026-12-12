//! A subclass of a tableless model inherits its parent's model DSL.
//!
//! `class Admin::AccountAction < Admin::BaseAction`, where the base
//! includes `ActiveModel::Model` and `ActiveModel::Attributes`, is a
//! tableless model too (`ModelBases::record_tableless`). In Rails
//! (activemodel 8.1.4) the child inherits the parent's attributes,
//! defaults, validations and constructor, and adds its own:
//! `Sub.new(count: "7", extra: "8")` casts both, `Sub.attribute_names`
//! lists the parent's first, a parent validation still runs, and an
//! `attribute` the child redeclares overrides the parent's type and
//! default for the child only.
//!
//! The model path synthesizes one `initialize(attrs)` and one `validate`
//! per class from the class's own body, so the child's would cover only
//! its own declarations and shadow the parent's. This pass prepends the
//! parent's declarations to the child's body instead: its
//! `include ActiveModel::*`, `attribute` (unless the child redeclares the
//! name), `attr_*`, validations (`validates_with` too) and callbacks.
//! Methods and aliases are not copied: the emitted child is still
//! `< Parent`, so Ruby inherits them.

use crate::dialect::{Model, ModelBodyItem};
use crate::expr::{Expr, ExprNode};
use crate::ident::Symbol;

use crate::App;

pub(super) fn inherit_tableless_parents(app: &mut App) {
    let index: crate::det::HashMap<String, usize> =
        app.models.iter().enumerate().map(|(i, m)| (m.name.0.as_str().to_string(), i)).collect();
    let resolved = resolved_parents(app, &index);
    let tableless = tableless_flags(app, &resolved);
    let parent_of: Vec<Option<usize>> = resolved.iter().map(|p| p.filter(|&p| tableless[p])).collect();
    let depth = |mut i: usize| {
        let mut d = 0;
        while let Some(p) = parent_of[i] {
            d += 1;
            i = p;
            if d > parent_of.len() {
                break;
            }
        }
        d
    };
    let mut order: Vec<usize> = (0..app.models.len()).filter(|&i| parent_of[i].is_some()).collect();
    order.sort_by_key(|&i| depth(i));
    for child in order {
        let parent = parent_of[child].expect("filtered above");
        let own_attributes = attribute_names(&app.models[child].body);
        let inherited: Vec<ModelBodyItem> = app.models[parent]
            .body
            .iter()
            .filter(|item| inherited_item(item, &own_attributes))
            .cloned()
            .map(without_layout)
            .collect();
        let body = std::mem::take(&mut app.models[child].body);
        app.models[child].body = inherited.into_iter().chain(body).collect();
    }
}

/// A model under an abstract parent model runs the parent's validations
/// before its own (#1360; activerecord 8.1.4). `ModelBases` makes a
/// class a model under an app model only when that parent is abstract
/// (`self.abstract_class = true`, `ApplicationRecord`): a concrete
/// parent means STI, and its subclass stays a library class.
///
/// Each model synthesizes one `validate` from its own body, so a
/// subclass's covered only its declarations, and nothing reported the
/// parent's as left out. The parent's `validate` / `validates` items, and
/// its `validates_with` calls (expanded per class later), now start the
/// subclass's body, a grandparent's first. Its methods aren't copied: the
/// emitted subclass is still `< Parent`. A tableless parent is
/// `inherit_tableless_parents`' own.
pub(super) fn inherit_abstract_parent_validations(app: &mut App) {
    let index: crate::det::HashMap<String, usize> =
        app.models.iter().enumerate().map(|(i, m)| (m.name.0.as_str().to_string(), i)).collect();
    let resolved = resolved_parents(app, &index);
    // Every tableless parent, a chain's middle classes too: their
    // validations are already copied down.
    let tableless = tableless_flags(app, &resolved);
    let parent_of: Vec<Option<usize>> = resolved.iter().map(|p| p.filter(|&p| !tableless[p])).collect();
    let depth = |mut i: usize| {
        let mut d = 0;
        while let Some(p) = parent_of[i] {
            d += 1;
            i = p;
            if d > parent_of.len() {
                break;
            }
        }
        d
    };
    let mut order: Vec<usize> = (0..app.models.len()).filter(|&i| parent_of[i].is_some()).collect();
    order.sort_by_key(|&i| depth(i));
    for child in order {
        let parent = parent_of[child].expect("filtered above");
        let own_attributes = attribute_names(&app.models[child].body);
        // Not validations alone: an `attribute` the child does not redeclare is one of its attributes too, as Rails'
        // `attribute_names` lists it.
        let mut inherited: Vec<ModelBodyItem> = app.models[parent]
            .body
            .iter()
            .filter(|item| inherited_validation(item) || inherited_attribute(item, &own_attributes, &app.models[parent]))
            .cloned()
            .map(without_layout)
            .collect();
        inherited.extend(inherited_accessors(&app.models[parent], &app.models[child], &own_attributes));
        // An attribute whose accessors stay the parent's (one reads the parent's scope): its declaration still lists it
        // among the child's attributes, marked so the child synthesizes none and Ruby's inheritance answers them.
        inherited.extend(
            app.models[parent]
                .body
                .iter()
                .filter(|item| {
                    let ModelBodyItem::Unknown { expr, .. } = item else { return false };
                    let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { return false };
                    method.as_str() == "attribute"
                        && attribute_name(args).is_some_and(|name| {
                            !own_attributes.contains(&name) && parent_accessors(&app.models[parent], &name).is_none()
                        })
                })
                .cloned()
                .map(without_layout)
                .map(|item| mark_parent_accessors(item, &app.models[parent])),
        );
        if inherited.is_empty() {
            continue;
        }
        let body = std::mem::take(&mut app.models[child].body);
        app.models[child].body = inherited.into_iter().chain(body).collect();
    }
}

/// Each model's parent among the app's models.
fn resolved_parents(app: &App, index: &crate::det::HashMap<String, usize>) -> Vec<Option<usize>> {
    app.models.iter().map(|m| resolve_parent(index, m.name.0.as_str(), m.parent.as_ref()?.0.as_str())).collect()
}

/// Which models are tableless parents. A parent qualifies by its own body
/// or, in the middle of a chain, by having a tableless parent itself;
/// closed over until nothing changes, so file order doesn't matter.
fn tableless_flags(app: &App, resolved: &[Option<usize>]) -> Vec<bool> {
    let mut tableless: Vec<bool> = app.models.iter().map(|m| m.parent.is_none() && is_tableless_parent(m)).collect();
    loop {
        let mut added = false;
        for (i, m) in app.models.iter().enumerate() {
            if !tableless[i] && !defines_initialize(m) && resolved[i].is_some_and(|p| tableless[p]) {
                tableless[i] = true;
                added = true;
            }
        }
        if !added {
            break;
        }
    }
    tableless
}

fn inherited_validation(item: &ModelBodyItem) -> bool {
    match item {
        ModelBodyItem::Validation { .. } => true,
        ModelBodyItem::Unknown { expr, .. } => {
            matches!(&*expr.node, ExprNode::Send { recv: None, method, .. } if method.as_str() == "validates_with")
        }
        _ => false,
    }
}

/// `parent` as written in `child`'s file, resolved the way Ruby's
/// constant lookup walks the child's enclosing modules.
fn resolve_parent(index: &crate::det::HashMap<String, usize>, child: &str, parent: &str) -> Option<usize> {
    if !parent.contains("::") {
        let mut segs: Vec<&str> = child.split("::").collect();
        segs.pop();
        while !segs.is_empty() {
            if let Some(&i) = index.get(&format!("{}::{}", segs.join("::"), parent)) {
                return Some(i);
            }
            segs.pop();
        }
    }
    index.get(parent).copied()
}

/// The test `ModelBases::record_tableless` applies to a superclass-less
/// class's source, on its ingested body.
fn is_tableless_parent(model: &Model) -> bool {
    let includes = model.body.iter().any(|item| {
        active_model_include(item).is_some_and(|leaf| leaf == "Model" || leaf == "Validations")
    });
    includes && !defines_initialize(model)
}

fn defines_initialize(model: &Model) -> bool {
    model.body.iter().any(|item| {
        matches!(item, ModelBodyItem::Method { method, .. } if method.name.as_str() == "initialize")
    })
}

fn inherited_item(item: &ModelBodyItem, own_attributes: &[Symbol]) -> bool {
    match item {
        ModelBodyItem::Validation { .. } | ModelBodyItem::Callback { .. } => true,
        ModelBodyItem::Unknown { expr, .. } => {
            if active_model_include_expr(expr).is_some() {
                return true;
            }
            let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { return false };
            match method.as_str() {
                "attr_accessor" | "attr_reader" | "attr_writer" => true,
                // Expanded per class later, as the abstract-parent pass's.
                "validates_with" => true,
                "attribute" => attribute_name(args).is_some_and(|name| !own_attributes.contains(&name)),
                _ => false,
            }
        }
        _ => false,
    }
}

fn inherited_attribute(item: &ModelBodyItem, own_attributes: &[Symbol], parent: &Model) -> bool {
    let ModelBodyItem::Unknown { expr, .. } = item else { return false };
    let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { return false };
    method.as_str() == "attribute"
        && attribute_name(args).is_some_and(|name| !own_attributes.contains(&name) && parent_accessors(parent, &name).is_some())
}

/// The reader and writer `parent` defines itself for its attribute `name`, which the child takes with the declaration
/// so the copy's synthesized accessors do not shadow them. `None` when one calls `super`: in the child it would reach
/// the parent's own method, not the attribute's, so the declaration is not copied.
fn parent_accessors<'a>(parent: &'a Model, name: &Symbol) -> Option<Vec<&'a ModelBodyItem>> {
    let writer = format!("{}=", name.as_str());
    let accessors: Vec<&ModelBodyItem> = parent
        .body
        .iter()
        .filter(|i| matches!(i, ModelBodyItem::Method { method, .. }
            if method.receiver == crate::dialect::MethodReceiver::Instance && (method.name == *name || method.name.as_str() == writer)))
        .collect();
    // Not one that reads a constant by its bare name either: copied into the child it would resolve in the child's scope.
    let unsafe_copy = accessors.iter().any(|i| {
        matches!(i, ModelBodyItem::Method { method, .. } if contains_super(&method.body)
            || reads_bare_constant(&method.body)
            || method.params.iter().filter_map(|p| p.default.as_ref()).any(|d| reads_bare_constant(d) || contains_super(d)))
    });
    (!unsafe_copy).then_some(accessors)
}

/// The parent's own accessors of each attribute the child inherits, where the child defines no method by that name.
fn inherited_accessors(parent: &Model, child: &Model, own_attributes: &[Symbol]) -> Vec<ModelBodyItem> {
    let declared_readers = crate::lower::model_to_library::markers::attr_declared(child, true);
    let declared_writers = crate::lower::model_to_library::markers::attr_declared(child, false);
    // Not a `def` alone: an accessor the child declares (`attr_reader :region`) is its own method too.
    let child_defines = |name: &Symbol| {
        child.body.iter().any(|i| matches!(i, ModelBodyItem::Method { method, .. }
            if method.receiver == crate::dialect::MethodReceiver::Instance && method.name == *name))
            || declared_readers.contains(name)
            || name.as_str().strip_suffix('=').is_some_and(|base| declared_writers.iter().any(|w| w.as_str() == base))
    };
    attribute_names(&parent.body)
        .into_iter()
        .filter(|name| !own_attributes.contains(name))
        .filter_map(|name| parent_accessors(parent, &name))
        .flatten()
        .filter(|i| matches!(i, ModelBodyItem::Method { method, .. } if !child_defines(&method.name)))
        .cloned()
        .collect()
}

fn reads_bare_constant(expr: &crate::expr::Expr) -> bool {
    // Not a one-segment name alone: `Labels::DEFAULT` resolves its first segment lexically too.
    let mut found = matches!(&*expr.node, ExprNode::Const { path } if path.first().is_some_and(|p| !p.as_str().is_empty()));
    // Not skipped as a leaf: `defined?(LABEL)` asks the same lexical scope a read of LABEL does.
    if let ExprNode::Defined { operand } = &*expr.node {
        found = found || reads_bare_constant(operand);
    }
    expr.node.for_each_child(&mut |c| found = found || reads_bare_constant(c));
    found
}

/// `attribute :name, …` with `__parent_accessors: :reader` (`:writer`, `:both`: what the parent defines) among its
/// options (`markers::PARENT_ACCESSORS`).
fn mark_parent_accessors(item: ModelBodyItem, parent: &Model) -> ModelBodyItem {
    let ModelBodyItem::Unknown { expr, .. } = &item else { return item };
    let ExprNode::Send { recv: None, method, args, block, parenthesized } = &*expr.node else { return item };
    let Some(name) = attribute_name(args) else { return item };
    let defines = |m: &str| parent.body.iter().any(|i| matches!(i, ModelBodyItem::Method { method, .. }
        if method.receiver == crate::dialect::MethodReceiver::Instance && method.name.as_str() == m));
    let marker = crate::lower::model_to_library::markers::PARENT_ACCESSORS;
    let is_marker = |k: &crate::expr::Expr| matches!(&*k.node, ExprNode::Lit { value: crate::expr::Literal::Sym { value } } if value.as_str() == marker);
    // Not a second marker beside one a grandparent's copy left: the accessors the chain above defines, combined.
    let earlier = args.iter().find_map(|a| match &*a.node {
        ExprNode::Hash { entries, .. } => entries.iter().find(|(k, _)| is_marker(k)).and_then(|(_, v)| match &*v.node {
            ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => Some(value.as_str().to_string()),
            _ => None,
        }),
        _ => None,
    });
    let reader = defines(name.as_str()) || earlier.as_deref().is_some_and(|k| k != "writer");
    let writer = defines(&format!("{}=", name.as_str())) || earlier.as_deref().is_some_and(|k| k != "reader");
    let which = match (reader, writer) {
        (true, true) => "both",
        (false, true) => "writer",
        _ => "reader",
    };
    let flag = (
        crate::expr::Expr::new(expr.span, ExprNode::Lit { value: crate::expr::Literal::Sym { value: Symbol::from(crate::lower::model_to_library::markers::PARENT_ACCESSORS) } }),
        crate::expr::Expr::new(expr.span, ExprNode::Lit { value: crate::expr::Literal::Sym { value: Symbol::from(which) } }),
    );
    let mut args = args.clone();
    match args.last_mut().map(|a| &mut *a.node) {
        Some(ExprNode::Hash { entries, .. }) => {
            entries.retain(|(k, _)| !is_marker(k));
            entries.push(flag)
        }
        _ => args.push(crate::expr::Expr::new(expr.span, ExprNode::Hash { entries: vec![flag], kwargs: true })),
    }
    let mut out = item.clone();
    if let ModelBodyItem::Unknown { expr: e, .. } = &mut out {
        *e = crate::expr::Expr::new(expr.span, ExprNode::Send { recv: None, method: method.clone(), args, block: block.clone(), parenthesized: *parenthesized });
    }
    out
}

fn contains_super(expr: &crate::expr::Expr) -> bool {
    let mut found = matches!(&*expr.node, ExprNode::Super { .. });
    expr.node.for_each_child(&mut |c| found = found || contains_super(c));
    found
}

fn without_layout(item: ModelBodyItem) -> ModelBodyItem {
    match item {
        ModelBodyItem::Validation { validation, span, .. } => {
            ModelBodyItem::Validation { validation, span, leading_comments: Vec::new(), leading_blank_line: false }
        }
        ModelBodyItem::Callback { callback, span, .. } => {
            ModelBodyItem::Callback { callback, span, leading_comments: Vec::new(), leading_blank_line: false }
        }
        ModelBodyItem::Unknown { expr, .. } => {
            ModelBodyItem::Unknown { expr, leading_comments: Vec::new(), leading_blank_line: false }
        }
        other => other,
    }
}

fn attribute_names(body: &[ModelBodyItem]) -> Vec<Symbol> {
    body.iter()
        .filter_map(|item| {
            let ModelBodyItem::Unknown { expr, .. } = item else { return None };
            let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { return None };
            (method.as_str() == "attribute").then(|| attribute_name(args)).flatten()
        })
        .collect()
}

fn attribute_name(args: &[Expr]) -> Option<Symbol> {
    match args.first().map(|a| &*a.node) {
        Some(ExprNode::Lit { value: crate::expr::Literal::Sym { value } }) => Some(value.clone()),
        _ => None,
    }
}

fn active_model_include(item: &ModelBodyItem) -> Option<&str> {
    let ModelBodyItem::Unknown { expr, .. } = item else { return None };
    active_model_include_expr(expr)
}

/// `include ActiveModel::<leaf>`: the leaf.
fn active_model_include_expr(expr: &Expr) -> Option<&str> {
    let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { return None };
    if method.as_str() != "include" {
        return None;
    }
    args.iter().find_map(|a| match &*a.node {
        ExprNode::Const { path } if path.len() == 2 && path[0].as_str() == "ActiveModel" => Some(path[1].as_str()),
        _ => None,
    })
}
