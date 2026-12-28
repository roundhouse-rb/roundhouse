//! `record.clone` on an Active Record model: Rails' `ActiveRecord::Core#clone`
//! is Ruby's shallow copy, so the copy holds the original's `@attributes`
//! object and a write through either is read through both. lobsters'
//! `SettingsController#update` relies on it: it rolls the session token on
//! `@edit_user = @user.clone` and stores `@user.session_token` in the session.
//!
//! This pass marks each model a `clone` is sent to (and its STI subclasses,
//! whose records the receiver may hold), so the model lowering can give it
//! the sharing (`model_to_library::clone_share`). A model never cloned gets
//! nothing.

use crate::app::App;
use crate::det::HashSet;
use crate::expr::{Expr, ExprNode};
use crate::ident::ClassId;
use crate::ty::Ty;

pub fn mark_cloned_models(app: &mut App) {
    let models: HashSet<ClassId> = app.models.iter().map(|m| m.name.clone()).collect();
    // A table-less STI subclass is a library class: its clone is the model's it descends from.
    let parents: crate::det::HashMap<ClassId, ClassId> = app
        .library_classes
        .iter()
        .filter_map(|c| c.parent.clone().map(|p| (c.name.clone(), p)))
        .collect();
    let model_of = |id: &ClassId| -> Option<ClassId> {
        let mut at = id.clone();
        for _ in 0..32 {
            if models.contains(&at) {
                return Some(at);
            }
            at = parents.get(&at)?.clone();
        }
        None
    };
    let mut receivers: HashSet<ClassId> = HashSet::default();
    super::for_each_hook_body(app, &mut |body| collect(body, None, &mut receivers));
    super::for_each_test_body(app, &mut |body| collect(body, None, &mut receivers));
    // A bare `clone` is the record's only in an instance method; in a class method it copies the class.
    for m in &app.models {
        for method in m.methods().filter(|d| d.receiver == crate::dialect::MethodReceiver::Instance) {
            for default in method.params.iter().filter_map(|p| p.default.as_ref()) {
                collect(default, Some(&m.name), &mut receivers);
            }
            collect(&method.body, Some(&m.name), &mut receivers);
        }
    }
    for c in &app.library_classes {
        for method in c.methods().filter(|d| d.receiver == crate::dialect::MethodReceiver::Instance) {
            for default in method.params.iter().filter_map(|p| p.default.as_ref()) {
                collect(default, Some(&c.name), &mut receivers);
            }
            collect(&method.body, Some(&c.name), &mut receivers);
        }
    }
    let mut cloned: HashSet<ClassId> = receivers.iter().filter_map(model_of).collect();
    if cloned.is_empty() {
        return;
    }
    loop {
        let before = cloned.len();
        for m in &app.models {
            if m.parent.as_ref().is_some_and(|p| cloned.contains(p)) {
                cloned.insert(m.name.clone());
            }
        }
        if cloned.len() == before {
            break;
        }
    }
    for m in &mut app.models {
        if cloned.contains(&m.name) {
            m.shares_attributes_with_clones = true;
        }
    }
}

fn collect(expr: &Expr, owner: Option<&ClassId>, out: &mut HashSet<ClassId>) {
    expr.node.for_each_child(&mut |child| collect(child, owner, out));
    let ExprNode::Send { recv, method, args, block, .. } = &*expr.node else { return };
    if method.as_str() != "clone" || !args.is_empty() || block.is_some() {
        return;
    }
    match recv.as_ref().map(|r| (&*r.node, &r.ty)) {
        Some((_, Some(Ty::Class { id, .. }))) => {
            out.insert(id.clone());
        }
        // The implicit self of the class whose method this is.
        None | Some((ExprNode::SelfRef, _)) => {
            if let Some(owner) = owner {
                out.insert(owner.clone());
            }
        }
        _ => {}
    }
}
