//! A strong-parameters filter named by a constant: `params.expect(auction:
//! FIELDS)` or `params.require(:auction).permit(*FIELDS)`, with `FIELDS = [
//! :title, { invitee_ids: [] } ].freeze` defined once and shared by the
//! controllers that read the same form. Rails reads the constant's value;
//! that value is a literal list, so the filter becomes the list itself and
//! every params lowering, which reads filters as literals, sees the keys.
//!
//! Only a constant the app defines once, on a library class (a module such
//! as a controller concern) or on a controller, whose value is a frozen Array literal of
//! Symbols, Strings and Hashes of the same: an unfrozen list could change
//! before the filter reads it, and a name defined twice (a fallback behind
//! `unless defined?`) has no one value here. A relative reference folds
//! only when one candidate scope defines it, and a rooted one
//! (`::Fields::LIST`) reads the top level. Anything else stays a
//! reference, and the lowerings that cannot read it say so. Nested elements
//! of the frozen list are read as written; code that reaches into one to
//! mutate it is not modeled.

use crate::App;
use crate::dialect::ControllerBodyItem;
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::Symbol;

pub(super) fn fold(app: &mut App) {
    // Every definition counts, foldable or not: a name defined twice is
    // left as a reference.
    let mut definitions: crate::det::HashMap<String, usize> = crate::det::HashMap::default();
    let mut lists: crate::det::HashMap<String, Expr> = crate::det::HashMap::default();
    for class in &app.library_classes {
        for (name, value) in &class.constants {
            let key = format!("{}::{}", class.name.0.as_str(), name.as_str());
            *definitions.entry(key.clone()).or_default() += 1;
            if let Some(list) = literal_list(value) {
                lists.insert(key, list);
            }
        }
    }
    for controller in &app.controllers {
        for item in &controller.body {
            let ControllerBodyItem::Unknown { expr, .. } = item else { continue };
            let direct = matches!(&*expr.node, ExprNode::Assign { .. });
            each_constant_write(expr, &mut |path, value| {
                let written = path.iter().map(Symbol::as_str).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
                // `PostsController::FIELDS = …` in the body is a second definition of the same name.
                let key = if path.len() == 1 { format!("{}::{written}", controller.name.0.as_str()) } else { written };
                *definitions.entry(key.clone()).or_default() += 1;
                // Not one under an `if`: it counts, so that a parent's list does not stand in for it, and its value may not be the one.
                if direct && let Some(list) = literal_list(value) {
                    lists.insert(key, list);
                }
            });
        }
    }
    lists.retain(|key, _| definitions.get(key) == Some(&1));
    if lists.is_empty() {
        return;
    }
    let parents: crate::det::HashMap<String, String> = app
        .controllers
        .iter()
        .filter_map(|c| Some((c.name.0.as_str().to_string(), c.parent.as_ref()?.0.as_str().to_string())))
        .collect();
    for controller in &mut app.controllers {
        let own = controller.name.0.as_str().to_string();
        let mut inherited: Vec<String> = Vec::new();
        let mut at = parents.get(&own);
        while let Some(parent) = at.filter(|p| !inherited.contains(p)) {
            inherited.push(parent.clone());
            at = parents.get(parent);
        }
        // The modules enclosing the controller, innermost first.
        let segments: Vec<&str> = controller.name.0.as_str().split("::").collect();
        let scopes: Vec<String> = (1..segments.len()).rev().map(|n| segments[..n].join("::")).collect();
        let lookup = Lookup { lists: &lists, definitions: &definitions, scopes: &scopes, own: &own, inherited: &inherited };
        for item in &mut controller.body {
            if let crate::dialect::ControllerBodyItem::Action { action, .. } = item {
                rewrite(&mut action.body, &lookup);
            }
        }
    }
}

fn each_constant_write(e: &Expr, f: &mut impl FnMut(&[Symbol], &Expr)) {
    if let ExprNode::Assign { target: LValue::Const { path }, value } | ExprNode::OpAssign { target: LValue::Const { path }, value, .. } = &*e.node {
        f(path, value);
    }
    e.node.for_each_child(&mut |c| each_constant_write(c, f));
}

struct Lookup<'a> {
    lists: &'a crate::det::HashMap<String, Expr>,
    definitions: &'a crate::det::HashMap<String, usize>,
    scopes: &'a [String],
    own: &'a str,
    /// The controller's app parents, nearest first.
    inherited: &'a [String],
}

/// `[...].freeze` whose elements are filter keys.
fn literal_list(value: &Expr) -> Option<Expr> {
    let list = match &*value.node {
        ExprNode::Send { recv: Some(recv), method, args, block: None, .. } if method.as_str() == "freeze" && args.is_empty() => recv,
        _ => return None,
    };
    let ExprNode::Array { elements, .. } = &*list.node else { return None };
    elements.iter().all(filter_key).then(|| list.clone())
}

fn filter_key(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Lit { value: Literal::Sym { .. } | Literal::Str { .. } } => true,
        ExprNode::Array { elements, .. } => elements.iter().all(filter_key),
        ExprNode::Hash { entries, .. } => entries.iter().all(|(k, v)| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { .. } | Literal::Str { .. } }) && filter_key(v)),
        _ => false,
    }
}

/// The list a reference names: a rooted path (`::Fields::LIST`) from the
/// top; a relative one only when exactly one of the controller's enclosing
/// namespaces or the top level defines it. The controller's name is not its
/// lexical nesting (`class Admin::UsersController` does not open `Admin`),
/// so two candidates leave the reference in place. A concern's body
/// spliced into a controller already carries the qualified spelling.
fn resolve<'a>(e: &Expr, lookup: &Lookup<'a>) -> Option<&'a Expr> {
    let ExprNode::Const { path } = &*e.node else { return None };
    let rooted = path.first().is_some_and(|s| s.as_str().is_empty());
    let written = path.iter().map(Symbol::as_str).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
    if !rooted {
        // The class body's own, before any other scope.
        let own = format!("{}::{written}", lookup.own);
        if lookup.definitions.contains_key(&own) {
            return lookup.lists.get(&own);
        }
    }
    let inherited = lookup.inherited.iter().map(|class| format!("{class}::{written}")).find(|key| !rooted && lookup.definitions.contains_key(key));
    let scoped = if rooted { Vec::new() } else { lookup.scopes.iter().map(|scope| format!("{scope}::{written}")).collect() };
    let mut defined = scoped.into_iter().chain(inherited).chain(std::iter::once(written)).filter(|key| lookup.definitions.contains_key(key));
    let key = defined.next()?;
    if defined.next().is_some() {
        return None;
    }
    lookup.lists.get(&key)
}

fn is_params_receiver(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Send { recv: None, method, args, .. } => method.as_str() == "params" && args.is_empty(),
        ExprNode::Ivar { name } => name.as_str() == "params",
        ExprNode::Send { recv: Some(recv), method, .. } => method.as_str() == "require" && is_params_receiver(recv),
        _ => false,
    }
}

fn rewrite(e: &mut Expr, lists: &Lookup<'_>) {
    e.node.for_each_child_mut(&mut |child| rewrite(child, lists));
    let ExprNode::Send { recv: Some(recv), method, args, .. } = &mut *e.node else { return };
    if !matches!(method.as_str(), "expect" | "permit") || !is_params_receiver(recv) {
        return;
    }
    let mut out: Vec<Expr> = Vec::with_capacity(args.len());
    for arg in args.drain(..) {
        match &*arg.node {
            // `permit(*FIELDS)`: the list's elements, in place.
            ExprNode::Splat { value } => match resolve(value, lists) {
                Some(list) => {
                    let ExprNode::Array { elements, .. } = &*list.node else { unreachable!() };
                    out.extend(elements.iter().cloned());
                }
                None => out.push(arg),
            },
            // `permit(FIELDS)`: Rails flattens a list argument the same way.
            ExprNode::Const { .. } if method.as_str() == "permit" => match resolve(&arg, lists) {
                Some(list) => {
                    let ExprNode::Array { elements, .. } = &*list.node else { unreachable!() };
                    out.extend(elements.iter().cloned());
                }
                None => out.push(arg),
            },
            // `expect(auction: FIELDS)` / `permit(tags: TAGS)`: the value.
            ExprNode::Hash { .. } => {
                let mut arg = arg;
                if let ExprNode::Hash { entries, .. } = &mut *arg.node {
                    for (_, value) in entries.iter_mut() {
                        if let Some(list) = resolve(value, lists) {
                            let span = value.span;
                            *value = list.clone();
                            value.span = span;
                        }
                    }
                }
                out.push(arg);
            }
            _ => out.push(arg),
        }
    }
    *args = out;
}
