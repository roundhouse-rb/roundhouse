//! Active Record generates no attribute method a class between the model and `ActiveRecord::Base` defines already
//! (`instance_method_already_implemented?`): `ApplicationRecord#body`, or a module's it includes, is what
//! `article.body` calls, and the column stays readable through `self[:body]`.
//!
//! The model lowering writes each column's accessors on the model itself, ahead of that method. [`expand`] gives the
//! model a `def body; super; end` of its own, so the column's pair moves aside as for any accessor a model overrides
//! (`column_accessors`). [`copy_down`] writes the inherited body in its place for the targets where a class does not
//! reach its parent's method by `super`.

use crate::App;
use crate::dialect::{MethodDef, MethodReceiver, Model, ModelBodyItem};
use crate::expr::{Expr, ExprNode};
use crate::ident::Symbol;
use crate::lower::model_to_library::model_defines_instance_method;

pub(super) fn expand(app: &mut App) {
    let mut found: Vec<(usize, MethodDef)> = Vec::new();
    for (at, model) in app.models.iter().enumerate() {
        for (name, inherited) in inherited_column_methods(app, model) {
            let mut method = inherited.clone();
            // Not `super` for a predicate: beside one the generated `body?` stays the answer (`own_column_predicate`).
            if !name.as_str().ends_with('?') {
                method.body = Expr::new(inherited.name_span, ExprNode::Super { args: None, block: None });
            } else if calls_super(&method.body) {
                continue;
            }
            method.enclosing_class = Some(model.name.0.clone());
            found.push((at, method));
        }
    }
    for (at, method) in found {
        app.models[at].body.push(ModelBodyItem::Method { method, leading_comments: Vec::new(), leading_blank_line: false });
    }
}

/// The inherited body itself where [`expand`] wrote a `super`, for a target that is not of the Ruby family.
pub(crate) fn copy_down(app: &mut App) {
    let mut found: Vec<(usize, Symbol, Option<Expr>)> = Vec::new();
    for (at, model) in app.models.iter().enumerate() {
        let Some(table) = app.schema.tables.get(&model.table.0) else { continue };
        let is_column = |name: &Symbol| table.columns.iter().any(|c| c.name.as_str() == name.as_str().trim_end_matches('='));
        let own: Vec<&MethodDef> = model
            .body
            .iter()
            .filter_map(|item| match item {
                ModelBodyItem::Method { method, .. } if matches!(&*method.body.node, ExprNode::Super { args: None, block: None }) => Some(method),
                _ => None,
            })
            .collect();
        for (name, inherited) in own.iter().filter(|m| is_column(&m.name)).filter_map(|m| Some((&m.name, inherited_method(app, model, &m.name)?))) {
            // A body that calls `super` raises in Rails; without it the column's own accessor is all there is.
            found.push((at, name.clone(), (!calls_super(&inherited.body)).then(|| inherited.body.clone())));
        }
    }
    for (at, name, body) in found {
        app.models[at].body.retain_mut(|item| match item {
            ModelBodyItem::Method { method, .. } if method.name == name && method.receiver == MethodReceiver::Instance => match &body {
                Some(body) => {
                    method.body = body.clone();
                    true
                }
                None => false,
            },
            _ => true,
        });
    }
}

/// A `to_param` a superclass writes, or a module it includes: the model lowering gives every model one of its own that
/// answers the id, ahead of the inherited one, and a route's segment is typed by the model's own body (#1907).
pub(crate) fn copy_to_param_down(app: &mut App) {
    let name = Symbol::from("to_param");
    let found: Vec<(usize, MethodDef)> = app
        .models
        .iter()
        .enumerate()
        .filter(|(_, model)| !model_defines_instance_method(model, &name))
        .filter(|(_, model)| !model.body.iter().any(|item| matches!(item, ModelBodyItem::Alias { new, .. } if *new == name)))
        .filter_map(|(at, model)| Some((at, inherited_method(app, model, &name).filter(|m| !calls_super(&m.body))?.clone())))
        .collect();
    for (at, mut method) in found {
        method.enclosing_class = Some(app.models[at].name.0.clone());
        app.models[at].body.push(ModelBodyItem::Method { method, leading_comments: Vec::new(), leading_blank_line: false });
    }
}

fn inherited_column_methods<'a>(app: &'a App, model: &Model) -> Vec<(Symbol, &'a MethodDef)> {
    let Some(table) = app.schema.tables.get(&model.table.0) else { return Vec::new() };
    // An STI subclass has its parent's accessors, not a pair of its own.
    if model.parent.is_none() || ancestors(app, model).iter().any(|a| a.table == model.table) {
        return Vec::new();
    }
    table
        .columns
        .iter()
        .flat_map(|c| ["", "=", "?"].map(|suffix| Symbol::from(format!("{}{suffix}", c.name.as_str()))))
        .filter(|name| !model_defines_instance_method(model, name))
        // Nor one the model gives by `alias body custom`: the forwarder would stand after it.
        .filter(|name| !model.body.iter().any(|item| matches!(item, ModelBodyItem::Alias { new, .. } if new == name)))
        .filter_map(|name| inherited_method(app, model, &name).map(|m| (name, m)))
        .collect()
}

/// The nearest `name` a class above `model` defines, or a module that class includes.
fn inherited_method<'a>(app: &'a App, model: &Model, name: &Symbol) -> Option<&'a MethodDef> {
    ancestors(app, model).into_iter().find_map(|ancestor| {
        let own = ancestor.body.iter().rev().find_map(|item| match item {
            ModelBodyItem::Method { method, .. } if method.name == *name && method.receiver == MethodReceiver::Instance => Some(method),
            _ => None,
        });
        let mixed = |how: &str| mixed_in(ancestor, how).iter().rev().find_map(|module| module_method(app, module, name, 0));
        mixed("prepend").or(own).or_else(|| mixed("include"))
    })
}

fn ancestors<'a>(app: &'a App, model: &Model) -> Vec<&'a Model> {
    let mut out: Vec<&Model> = Vec::new();
    let mut parent = model.parent.as_ref();
    while let Some(ancestor) = parent.and_then(|p| app.models.iter().find(|m| m.name == *p)) {
        if out.iter().any(|a| a.name == ancestor.name) {
            break;
        }
        out.push(ancestor);
        parent = ancestor.parent.as_ref();
    }
    out
}

fn mixed_in(model: &Model, how: &str) -> Vec<String> {
    model
        .body
        .iter()
        .filter_map(|item| match item {
            ModelBodyItem::Unknown { expr, .. } => match &*expr.node {
                ExprNode::Send { recv: None, method, args, .. } if method.as_str() == how => Some(args),
                _ => None,
            },
            _ => None,
        })
        .flatten()
        .filter_map(|arg| match &*arg.node {
            ExprNode::Const { path } => Some(path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::")),
            _ => None,
        })
        .collect()
}

fn module_method<'a>(app: &'a App, module: &str, name: &Symbol, depth: usize) -> Option<&'a MethodDef> {
    let found: Vec<_> = app.library_classes.iter().filter(|c| c.is_module && c.name.0.as_str() == module).collect();
    found
        .iter()
        .flat_map(|c| c.methods())
        .rfind(|m| m.name == *name && m.receiver == MethodReceiver::Instance)
        .or_else(|| {
            // Not without end: a module can only be reached again through a name two files spell the same.
            let nested = found.iter().flat_map(|c| c.includes()).filter(|_| depth < 16);
            nested.rev().find_map(|inc| module_method(app, inc.0.as_str(), name, depth + 1))
        })
}

fn calls_super(e: &Expr) -> bool {
    if matches!(&*e.node, ExprNode::Super { .. }) {
        return true;
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| found = found || calls_super(c));
    found
}
