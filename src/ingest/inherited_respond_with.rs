//! Copies an inherited `respond_with` method into the controller whose own `respond_to` it answers: Rails reads the receiver's formats.

use crate::App;
use crate::det::HashSet;
use crate::dialect::{Action, Controller, ControllerBodyItem};
use crate::expr::{Expr, ExprNode, LValue};
use crate::ident::{ClassId, Symbol};
use crate::lower::controller_to_library::{ancestor_chain, respond_with};

/// Answers the controllers whose declaration every inherited `respond_with` now reads.
pub(super) fn copy_down(app: &mut App) -> HashSet<ClassId> {
    let mut answered = HashSet::default();
    if !app.controllers.iter().any(|c| c.actions().any(|a| respond_with::calls_respond_with(&a.body))) {
        return answered;
    }
    let defined = defined_constants(app);
    // Not in source order: a class below one that gets a copy inherits the copy.
    let mut order: Vec<(usize, usize)> =
        app.controllers.iter().enumerate().map(|(i, c)| (ancestor_chain(c, &app.controllers).len(), i)).collect();
    order.sort_unstable();
    for (_, index) in order {
        let controller = &app.controllers[index];
        let inherited = respond_with::inherited(controller, &app.controllers);
        if inherited.copied.is_empty() {
            continue;
        }
        let own_calls = controller.actions().any(|a| respond_with::calls_respond_with(&a.body));
        let mut signatures = Vec::new();
        let (mut public, mut private) = (Vec::new(), Vec::new());
        for (owner, action) in &inherited.copied {
            let mut copy = Action::clone(action);
            let rename = |e: &mut Expr| keep_constants(e, owner, controller, &app.controllers, &defined);
            rename(&mut copy.body);
            copy.opt_params.iter_mut().for_each(|(_, default)| rename(default));
            copy.kw_params.iter_mut().filter_map(|(_, default)| default.as_mut()).for_each(rename);
            if let Some(sig) = app.rbs_signatures.get(&owner.name).and_then(|m| m.get(&action.name)) {
                signatures.push((action.name.clone(), sig.clone()));
            }
            let item = ControllerBodyItem::Action { action: copy, leading_comments: Vec::new(), leading_blank_line: true };
            if is_private(owner, action) { private.push(item) } else { public.push(item) }
        }
        if !own_calls && inherited.refused.is_empty() {
            answered.insert(controller.name.clone());
        }
        let name = controller.name.clone();
        let body = &mut app.controllers[index].body;
        let marker = body.iter().position(|item| matches!(item, ControllerBodyItem::PrivateMarker { .. }));
        let at = marker.unwrap_or(body.len());
        body.splice(at..at, public);
        if !private.is_empty() {
            if marker.is_none() {
                body.push(ControllerBodyItem::PrivateMarker { leading_comments: Vec::new(), leading_blank_line: true });
            }
            body.extend(private);
        }
        for (method, sig) in signatures {
            app.rbs_signatures.entry(name.clone()).or_default().entry(method).or_insert(sig);
        }
    }
    answered
}

fn is_private(owner: &Controller, action: &Action) -> bool {
    owner
        .body
        .iter()
        .take_while(|item| !matches!(item, ControllerBodyItem::Action { action: a, .. } if a.name_span == action.name_span && a.name == action.name))
        .any(|item| matches!(item, ControllerBodyItem::PrivateMarker { .. }))
}

fn defined_constants(app: &App) -> HashSet<String> {
    let mut defined: HashSet<String> = app.models.iter().map(|m| m.name.0.as_str().to_string()).collect();
    for lc in &app.library_classes {
        defined.insert(lc.name.0.as_str().to_string());
        defined.extend(lc.constants.iter().map(|(name, _)| format!("{}::{name}", lc.name.0)));
    }
    for controller in &app.controllers {
        defined.insert(controller.name.0.as_str().to_string());
        for item in &controller.body {
            if let ControllerBodyItem::Unknown { expr, .. } = item
                && let ExprNode::Assign { target: LValue::Const { path }, .. } = &*expr.node
                && let [name] = path.as_slice()
            {
                defined.insert(format!("{}::{name}", controller.name.0));
            }
        }
    }
    defined
}

/// The app constant `name` is in a method of `class`.
fn lookup(name: &Symbol, class: &Controller, all: &[Controller], defined: &HashSet<String>) -> Option<String> {
    let ancestors = ancestor_chain(class, all);
    std::iter::once(class.name.0.as_str())
        .chain(class.enclosing_nesting.iter().map(String::as_str))
        .chain(ancestors.iter().rev().map(|c| c.name.0.as_str()))
        .map(|scope| format!("{scope}::{name}"))
        .chain(std::iter::once(name.as_str().to_string()))
        .find(|full| defined.contains(full))
}

/// Roots each constant of `owner`'s body that would be another one in `to`.
fn keep_constants(expr: &mut Expr, owner: &Controller, to: &Controller, all: &[Controller], defined: &HashSet<String>) {
    expr.node.for_each_child_mut(&mut |c| keep_constants(c, owner, to, all, defined));
    let ExprNode::Const { path } = &mut *expr.node else { return };
    let Some(head) = path.first().filter(|s| !s.as_str().is_empty()).cloned() else { return };
    let meant = lookup(&head, owner, all, defined);
    if meant == lookup(&head, to, all, defined) {
        return;
    }
    let meant = meant.unwrap_or_else(|| head.as_str().to_string());
    *path = std::iter::once(Symbol::from(""))
        .chain(meant.split("::").map(Symbol::from))
        .chain(path[1..].iter().cloned())
        .collect();
}
