//! `prepend AfterInitialize` in an ActiveModel form, of a plain module whose methods the class does not define itself: they
//! are written as the class's own. Ruby runs a prepended method first and `super` from it goes on to the class, which has
//! none, so to its ancestors, as `super` of the class's own method does.
//!
//! Not written back as the `prepend` an ordinary class keeps: a form's `initialize` is lowered with the class
//! (`active_model_super`), and a module's `super` would reach none.

use crate::app::App;
use crate::dialect::{LibraryClass, MethodReceiver, ModelBodyItem};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::Symbol;

pub(super) fn splice(app: &mut App) {
    for index in 0..app.models.len() {
        let model = &app.models[index];
        if model.parent.is_some() || !super::active_model_super::includes_active_model(model) {
            continue;
        }
        let mut taken: Vec<Symbol> = declared_names(&model.body);
        let mut spliced: Vec<(usize, Vec<ModelBodyItem>)> = Vec::new();
        for (at, item) in model.body.iter().enumerate() {
            let ModelBodyItem::Unknown { expr, .. } = item else { continue };
            let Some(module) = prepended(expr).and_then(|path| resolve(app, model.name.0.as_str(), path)) else { continue };
            if !is_plain(module) || module.methods.iter().any(|m| taken.contains(&m.name)) {
                continue;
            }
            taken.extend(module.methods.iter().map(|m| m.name.clone()));
            let methods = module.methods.iter().map(|m| {
                let mut method = m.clone();
                method.enclosing_class = Some(model.name.0.clone());
                ModelBodyItem::Method { method, leading_comments: Vec::new(), leading_blank_line: false }
            });
            spliced.push((at, methods.collect()));
        }
        for (at, methods) in spliced.into_iter().rev() {
            app.models[index].body.splice(at..=at, methods);
        }
    }
}

fn prepended(expr: &Expr) -> Option<&[Symbol]> {
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { return None };
    if method.as_str() != "prepend" || expr.decisions & crate::expr::CONCERN_PREPEND != 0 {
        return None;
    }
    match args.as_slice() {
        [module] => match &*module.node {
            ExprNode::Const { path } => Some(path),
            _ => None,
        },
        _ => None,
    }
}

/// The one opening of the app's module `path` names from inside `owner`.
fn resolve<'a>(app: &'a App, owner: &str, path: &[Symbol]) -> Option<&'a LibraryClass> {
    let written = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
    let rooted = path.first().is_some_and(|s| s.as_str().is_empty());
    let mut scope = (!rooted).then_some(owner);
    loop {
        let name = scope.map_or_else(|| written.clone(), |s| format!("{s}::{written}"));
        let mut openings = app.library_classes.iter().filter(|c| c.name.0.as_str() == name);
        if let Some(first) = openings.next() {
            return (openings.next().is_none() && first.is_module && first.origin.is_none()).then_some(first);
        }
        scope = match scope {
            None => return None,
            Some(s) => s.rsplit_once("::").map(|(outer, _)| outer),
        };
    }
}

/// Only instance methods: a hook, a constant or a mixin of the module's own would not come along.
fn is_plain(module: &LibraryClass) -> bool {
    module.includes.is_empty()
        && module.constants.is_empty()
        && module.unknown_calls.is_empty()
        && module.class_ivar_initializers.is_empty()
        && module.conditional_definitions.is_empty()
        && !module.methods.is_empty()
        && module.methods.iter().all(|m| m.receiver == MethodReceiver::Instance)
}

/// What the class defines itself: its methods, and those of `attribute` and the `attr_*` macros.
fn declared_names(body: &[ModelBodyItem]) -> Vec<Symbol> {
    let mut names = Vec::new();
    for item in body {
        match item {
            ModelBodyItem::Method { method, .. } if method.receiver == MethodReceiver::Instance => names.push(method.name.clone()),
            ModelBodyItem::Unknown { expr, .. } => {
                let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { continue };
                if !matches!(method.as_str(), "attribute" | "attr_accessor" | "attr_reader" | "attr_writer") {
                    continue;
                }
                for arg in args {
                    let name = match &*arg.node {
                        ExprNode::Lit { value: Literal::Sym { value } } => value.as_str(),
                        ExprNode::Lit { value: Literal::Str { value } } => value.as_str(),
                        _ => continue,
                    };
                    names.push(Symbol::from(name));
                    names.push(Symbol::from(format!("{name}=")));
                }
            }
            _ => {}
        }
    }
    names
}
