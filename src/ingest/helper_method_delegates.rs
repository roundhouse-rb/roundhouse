//! `helper_method :params` names what a view asks the controller for anyway (`ActionView::Helpers::ControllerHelper`).
//! Kept as a method of the app's own, it hid the request's parameters behind one no pass knows.

use crate::app::App;
use crate::det::HashSet;
use crate::dialect::ControllerBodyItem;
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};

pub(super) fn drop_declared(app: &mut App) {
    // Not `request`, `response` or the rest: a view reads those alike either way, or by the declaration alone.
    let name = Symbol::from("params");
    let Some(declarers) = app.helper_method_declarers.get(&name) else { return };
    // Not any controller's, nor any class's: another's own `params` is not what this declaration shows.
    let defined = app.library_classes.iter().any(|lc| lc.is_module && lc.methods().any(|m| m.name == name))
        || declarers.iter().any(|declarer| defines(app, declarer, &name));
    if !defined {
        app.view_visible_controller_methods.remove(&name);
        app.helper_method_declarers.remove(&name);
    }
}

/// Whether the controller, or one it inherits from, has a method of that name.
fn defines(app: &App, controller: &ClassId, name: &Symbol) -> bool {
    let mut seen = HashSet::default();
    let mut at = Some(controller.clone());
    while let Some(id) = at.take().filter(|id| seen.insert(id.clone())) {
        let Some(controller) = app.controllers.iter().find(|c| c.name == id) else { break };
        let own = controller.body.iter().any(|item| match item {
            ControllerBodyItem::Action { action, .. } => action.name == *name,
            ControllerBodyItem::Unknown { expr, .. } => reads(expr, name.as_str()) || super::delegate::declarations::declares_forwarder(expr, name.as_str()),
            _ => false,
        });
        if own {
            return true;
        }
        at = controller.parent.clone();
    }
    false
}

/// `attr_reader :request`, or `attr_accessor`.
fn reads(e: &Expr, name: &str) -> bool {
    matches!(&*e.node, ExprNode::Send { recv: None, method, args, .. } if matches!(method.as_str(), "attr_reader" | "attr_accessor" | "attr")
        && args.iter().any(|arg| match &*arg.node {
            ExprNode::Lit { value: Literal::Sym { value } } => value.as_str() == name,
            ExprNode::Lit { value: Literal::Str { value } } => value == name,
            _ => false,
        }))
}
