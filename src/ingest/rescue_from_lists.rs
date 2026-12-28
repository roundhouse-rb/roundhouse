//! `rescue_from` written with a list or a proc, as the two forms the lowering reads.
//!
//! - `rescue_from(*Mastodon::HTTP_CONNECTION_ERRORS, with: :unavailable)` names each class the constant holds: the
//!   dispatcher asks the exception `is_a?` one class at a time, and strict targets have no list of classes to walk.
//! - `rescue_from Error, with: ->(e) { … }` is the block form.
//!
//! - `rescue_from "Billing::Declined"` is the class of that name, where the app declares it.
//!
//! What is left unread (a list a method builds, a String that names no class here) is reported with the other controller macros:
//! dropped in silence, its errors went to a broader handler.

use crate::app::App;
use crate::dialect::{Controller, ControllerBodyItem};
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::{ClassId, Symbol};

pub(super) fn expand(app: &mut App) {
    for i in 0..app.controllers.len() {
        for j in 0..app.controllers[i].body.len() {
            let ControllerBodyItem::Unknown { expr, .. } = &app.controllers[i].body[j] else { continue };
            if !holds_rescue(expr) {
                continue;
            }
            let mut read = expr.clone();
            rewrite(app, Scope::Controller(&app.controllers[i]), &mut read);
            if let ControllerBodyItem::Unknown { expr, .. } = &mut app.controllers[i].body[j] {
                *expr = read;
            }
        }
    }
    for i in 0..app.library_classes.len() {
        for j in 0..app.library_classes[i].calls().count() {
            let Some(mut read) = app.library_classes[i].calls().nth(j).filter(|call| holds_rescue(call)).cloned() else {
                continue;
            };
            rewrite(app, Scope::Class(&app.library_classes[i].name), &mut read);
            if let Some(call) = app.library_classes[i].calls_mut().nth(j) {
                *call = read;
            }
        }
    }
}

/// Whether the lowering reads this `rescue_from`: each class a constant, handled by a block or a method's name.
pub(super) fn reads(call: &Expr) -> bool {
    let ExprNode::Send { args, block, .. } = &*call.node else { return false };
    let (classes, with) = match args.split_last() {
        Some((last, rest)) if matches!(&*last.node, ExprNode::Hash { kwargs: true, .. }) => (rest, Some(last)),
        _ => (args.as_slice(), None),
    };
    let handled = match with.map(|w| &*w.node) {
        Some(ExprNode::Hash { entries, .. }) => {
            entries.len() == 1 && is_sym(&entries[0].0, "with") && matches!(&*entries[0].1.node, ExprNode::Lit { value: Literal::Sym { .. } })
        }
        _ => block.as_ref().is_some_and(|b| matches!(&*b.node, ExprNode::Lambda { .. })),
    };
    handled && !classes.is_empty() && classes.iter().all(|c| matches!(&*c.node, ExprNode::Const { .. }))
}

#[derive(Clone, Copy)]
enum Scope<'a> {
    Controller(&'a Controller),
    Class(&'a ClassId),
}

fn is_rescue(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Send { recv: None, method, .. } if method.as_str() == "rescue_from")
}

fn holds_rescue(e: &Expr) -> bool {
    let mut found = is_rescue(e);
    e.node.for_each_child(&mut |c| found = found || holds_rescue(c));
    found
}

fn is_sym(e: &Expr, name: &str) -> bool {
    matches!(&*e.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == name)
}

fn rewrite(app: &App, scope: Scope, e: &mut Expr) {
    if !is_rescue(e) {
        e.node.for_each_child_mut(&mut |c| rewrite(app, scope, c));
        return;
    }
    let ExprNode::Send { args, block, .. } = &mut *e.node else { return };
    let mut read = Vec::with_capacity(args.len());
    for arg in args.drain(..) {
        match &*arg.node {
            ExprNode::Splat { value } => match classes_of(app, scope, value) {
                Some(classes) => read.extend(classes),
                None => read.push(arg),
            },
            ExprNode::Lit { value: Literal::Str { value } } => {
                let named = declared_as(app, scope, value).map(|name| {
                    Expr::new(arg.span, ExprNode::Const { path: name.split("::").map(Symbol::from).collect() })
                });
                read.push(named.unwrap_or(arg));
            }
            _ => read.push(arg),
        }
    }
    *args = read;
    if block.is_none()
        && let Some(ExprNode::Hash { entries, kwargs: true }) = args.last().map(|a| &*a.node)
        && let [(key, value)] = entries.as_slice()
        && is_sym(key, "with")
        && let Some(handler) = proc_literal(value)
    {
        *block = Some(handler);
        args.pop();
    }
}

fn proc_literal(value: &Expr) -> Option<Expr> {
    match &*value.node {
        ExprNode::Lambda { .. } => Some(value.clone()),
        ExprNode::Send { recv: None, method, args, block: Some(block), .. }
            if matches!(method.as_str(), "proc" | "lambda") && args.is_empty() && matches!(&*block.node, ExprNode::Lambda { .. }) =>
        {
            Some(block.clone())
        }
        _ => None,
    }
}

/// The classes `value` lists: an Array written out, or the constant that holds one.
fn classes_of(app: &App, scope: Scope, value: &Expr) -> Option<Vec<Expr>> {
    match &*value.node {
        ExprNode::Array { elements, .. } => {
            elements.iter().all(|c| matches!(&*c.node, ExprNode::Const { .. })).then(|| elements.clone())
        }
        ExprNode::Send { recv: Some(list), method, args, block: None, .. } if method.as_str() == "freeze" && args.is_empty() => {
            classes_of(app, scope, list)
        }
        ExprNode::Const { path } => {
            let (owner, held) = held(app, scope, path)?;
            // A list of lists is not followed: its inner constants are of another scope.
            let list = match &*held.node {
                ExprNode::Send { recv: Some(list), method, args, block: None, .. } if method.as_str() == "freeze" && args.is_empty() => list,
                _ => held,
            };
            let ExprNode::Array { elements, .. } = &*list.node else { return None };
            elements.iter().map(|c| written_from(app, &owner, c)).collect()
        }
        _ => None,
    }
}

/// The value the constant `path` holds as `scope` reads it, and the name of the class or module it is written in.
fn held<'a>(app: &'a App, scope: Scope<'a>, path: &[Symbol]) -> Option<(String, &'a Expr)> {
    let (name, owner) = path.split_last()?;
    let of_controller = |c: &'a Controller| {
        c.body.iter().find_map(|item| match item {
            ControllerBodyItem::Unknown { expr, .. } => match &*expr.node {
                ExprNode::Assign { target: LValue::Const { path }, value } if path.as_slice() == [name.clone()] => Some(value),
                _ => None,
            },
            _ => None,
        })
    };
    let of_class = |class: &str| {
        let lc = app.library_classes.iter().find(|lc| lc.name.0.as_str() == class)?;
        lc.own_constants().chain(lc.hosted_constants()).find(|(n, _)| n == name).map(|(_, value)| (class.to_string(), value))
    };
    if !owner.is_empty() {
        let owner = owner.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::");
        let owner = owner.trim_start_matches("::");
        return match app.controllers.iter().find(|c| c.name.0.as_str() == owner) {
            Some(c) => of_controller(c).map(|value| (owner.to_string(), value)),
            None => of_class(owner),
        };
    }
    let start = match scope {
        Scope::Class(id) => {
            return enclosing(id.0.as_str()).into_iter().find_map(|class| of_class(&class));
        }
        Scope::Controller(c) => c,
    };
    let mut at = Some(start);
    let mut hops = 0;
    while let Some(c) = at.filter(|_| hops < 32) {
        if let Some(value) = of_controller(c) {
            return Some((c.name.0.as_str().to_string(), value));
        }
        at = c.parent.as_ref().and_then(|p| app.controllers.iter().find(|c| &c.name == p));
        hops += 1;
    }
    enclosing(start.name.0.as_str()).into_iter().find_map(|class| of_class(&class))
}

/// `A::B::C`, `A::B`, `A`.
fn enclosing(name: &str) -> Vec<String> {
    let mut out = vec![name.to_string()];
    while let Some((outer, _)) = out[out.len() - 1].rsplit_once("::") {
        let outer = outer.to_string();
        out.push(outer);
    }
    out
}

/// `class` as `owner` reads it, named so that it reads the same from anywhere.
fn written_from(app: &App, owner: &str, class: &Expr) -> Option<Expr> {
    let ExprNode::Const { path } = &*class.node else { return None };
    let written = path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::");
    let full = enclosing(owner).into_iter().map(|scope| format!("{scope}::{written}")).find(|name| declares(app, name));
    let mut out = class.clone();
    if let Some(full) = full {
        *out.node = ExprNode::Const { path: full.split("::").map(Symbol::from).collect() };
    }
    Some(out)
}

fn declares(app: &App, name: &str) -> bool {
    app.library_classes.iter().any(|lc| lc.name.0.as_str() == name)
        || app.models.iter().any(|m| m.name.0.as_str() == name)
        || app.controllers.iter().any(|c| c.name.0.as_str() == name || c.sibling_classes.iter().any(|s| s.name.as_str() == name))
}

/// The class a String names, looked up as Rails does: from the class that declares the handler, then from the top.
fn declared_as(app: &App, scope: Scope, name: &str) -> Option<String> {
    let owner = match scope {
        Scope::Controller(c) => c.name.0.as_str(),
        Scope::Class(id) => id.0.as_str(),
    };
    let name = name.trim_start_matches("::");
    std::iter::once(format!("{owner}::{name}")).chain(std::iter::once(name.to_string())).find(|full| declares(app, full))
}
