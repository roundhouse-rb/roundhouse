//! An action or a helper named as the runtime's controller names a part of the response: `def status`, `def body`.
//!
//! In Rails `status` is only read by who calls it, as the response is an object of its own. Here the controller holds the
//! response, and the dispatcher asks it for `status` and `body`: a controller that defined one answered every one of its
//! actions with an error. The definition goes by another method name (`controller_to_library::util::method_name_for_action`,
//! as `new` does), its action name staying, and this pass takes the app's own calls to it there.
//!
//! An ivar meets the same way: `@session = user.sessions.create` replaced the request's session. Rails keeps its own in
//! `@_`-prefixed ivars. Here every ivar is still the app's, before the lowering writes the runtime's `@params`, so the
//! app's takes another name, in the controllers and in the views and helpers that read it.

use crate::app::App;
use crate::dialect::{Controller, ControllerBodyItem};
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::{ClassId, Symbol};

use super::controller_to_library::util::method_name_for_action;

fn renamed(name: &str) -> bool {
    name != "new" && method_name_for_action(name) != name
}

/// What runs as the controller: an action, a filter's condition, and the block of a class-body call (`rescue_from`, `before_action`).
fn item_bodies(item: &ControllerBodyItem) -> Vec<&Expr> {
    match item {
        ControllerBodyItem::Action { action, .. } => {
            let defaults = action.opt_params.iter().map(|(_, value)| value).chain(action.kw_params.iter().filter_map(|(_, value)| value.as_ref()));
            std::iter::once(&action.body).chain(defaults).collect()
        }
        ControllerBodyItem::Filter { filter, .. } => filter.if_cond_expr.iter().chain(&filter.unless_cond_expr).collect(),
        ControllerBodyItem::Unknown { expr, .. } => vec![expr],
        _ => Vec::new(),
    }
}

fn item_bodies_mut(item: &mut ControllerBodyItem) -> Vec<&mut Expr> {
    match item {
        ControllerBodyItem::Action { action, .. } => {
            let defaults = action.opt_params.iter_mut().map(|(_, value)| value).chain(action.kw_params.iter_mut().filter_map(|(_, value)| value.as_mut()));
            std::iter::once(&mut action.body).chain(defaults).collect()
        }
        ControllerBodyItem::Filter { filter, .. } => filter.if_cond_expr.iter_mut().chain(&mut filter.unless_cond_expr).collect(),
        ControllerBodyItem::Unknown { expr, .. } => vec![expr],
        _ => Vec::new(),
    }
}

fn bodies(controller: &Controller) -> Vec<&Expr> {
    controller.body.iter().flat_map(item_bodies).collect()
}

fn bodies_mut(controller: &mut Controller) -> Vec<&mut Expr> {
    controller.body.iter_mut().flat_map(item_bodies_mut).collect()
}

/// The runtime's controller state an app may assign an ivar of the name of.
const STATE: &[&str] = &["params", "session", "flash", "cookies", "action_name"];

pub(super) fn rename_ivars(app: &mut App) {
    use crate::emit::controller_ivars::{ivars_in, rename};
    let mut named = crate::det::HashSet::default();
    for body in app.controllers.iter().flat_map(bodies).chain(app.views.iter().map(|v| &v.body)) {
        ivars_in(body, &mut named);
    }
    // Not `@params = params`: it is the request's either way, and the lowerings read `@params.expect` as such.
    let params_kept = !app.controllers.iter().flat_map(bodies).any(|body| holds_other_params(body));
    // One only read is nil in Rails, and not the runtime's.
    let named: Vec<&str> = STATE
        .iter()
        .copied()
        .filter(|name| named.contains(&Symbol::from(*name)) && !(*name == "params" && params_kept))
        .collect();
    if named.is_empty() {
        return;
    }
    let map: crate::det::HashMap<Symbol, Symbol> =
        named.iter().map(|name| (Symbol::from(*name), Symbol::from(format!("roundhouse_app_{name}")))).collect();
    for body in app.controllers.iter_mut().flat_map(bodies_mut) {
        rename(body, &map);
    }
    // Not the templates of another class, a mailer or a component, whose ivars are that class's.
    let own_templates: crate::det::HashSet<String> = app
        .library_classes
        .iter()
        .filter(|lc| !lc.is_module)
        .map(|lc| crate::naming::rails_underscore(lc.name.0.as_str()))
        .collect();
    for view in &mut app.views {
        let dir = view.name.as_str().rsplit_once('/').map_or("", |(dir, _)| dir);
        if !own_templates.contains(dir) {
            rename(&mut view.body, &map);
        }
    }
    let helpers = app.helper_modules.clone();
    for method in app.library_classes.iter_mut().filter(|lc| helpers.contains(&lc.name)).flat_map(|lc| lc.methods_mut()) {
        rename(&mut method.body, &map);
    }
}

/// Whether `e` puts into `@params` something other than the request's `params`.
fn holds_other_params(e: &Expr) -> bool {
    let is_params = |target: &LValue| matches!(target, LValue::Ivar { name } if name.as_str() == "params");
    let mut found = match &*e.node {
        ExprNode::Assign { target, value } => {
            is_params(target)
                && !matches!(&*value.node, ExprNode::Send { recv: None, method, args, .. } if method.as_str() == "params" && args.is_empty())
        }
        ExprNode::OpAssign { target, .. } => is_params(target),
        ExprNode::MultiAssign { targets, .. } => targets.iter().any(is_params),
        _ => false,
    };
    e.node.for_each_child(&mut |c| found = found || holds_other_params(c));
    found
}

/// The names `controller` or one of its app parents defines.
fn defined(controllers: &[Controller], controller: &Controller) -> Vec<Symbol> {
    let mut out: Vec<Symbol> = Vec::new();
    let mut at: Option<ClassId> = Some(controller.name.clone());
    let mut hops = 0;
    while let Some(class) = at.and_then(|name| controllers.iter().find(|c| c.name == name)) {
        out.extend(class.actions().map(|a| a.name.clone()).filter(|n| renamed(n.as_str())));
        at = class.parent.clone();
        hops += 1;
        if hops > 32 {
            break;
        }
    }
    out
}

pub(super) fn rename_calls(app: &mut App) {
    let names: Vec<Vec<Symbol>> = app.controllers.iter().map(|c| defined(&app.controllers, c)).collect();
    // `super` reaches the runtime's method only from the topmost definition: the others go by the one new name.
    let above: Vec<Vec<Symbol>> = app
        .controllers
        .iter()
        .map(|c| {
            let parent = c.parent.as_ref().and_then(|p| app.controllers.iter().find(|c| &c.name == p));
            parent.map(|p| defined(&app.controllers, p)).unwrap_or_default()
        })
        .collect();
    let helpers: Vec<Symbol> = app.helper_method_index.keys().filter(|name| renamed(name.as_str())).cloned().collect();
    for ((controller, names), above) in app.controllers.iter_mut().zip(names).zip(above) {
        if names.is_empty() {
            continue;
        }
        for item in &mut controller.body {
            let own = match item {
                ControllerBodyItem::Action { action, .. } => {
                    (renamed(action.name.as_str()) && !above.contains(&action.name)).then(|| action.name.clone())
                }
                ControllerBodyItem::Filter { filter, .. } => {
                    for guard in [&mut filter.if_cond, &mut filter.unless_cond].into_iter().flatten() {
                        if names.contains(guard) {
                            *guard = Symbol::from(method_name_for_action(guard.as_str()));
                        }
                    }
                    None
                }
                _ => None,
            };
            for body in item_bodies_mut(item) {
                rewrite(body, &names, own.as_ref());
            }
            // Not only its method: a template finds a helper by the action's name.
            match item {
                ControllerBodyItem::Action { action, .. } if helpers.contains(&action.name) => {
                    action.name = Symbol::from(method_name_for_action(action.name.as_str()));
                }
                ControllerBodyItem::Unknown { expr, .. } => rename_declared(expr, &helpers),
                _ => {}
            }
        }
    }
    if helpers.is_empty() {
        return;
    }
    for name in &helpers {
        if let Some(owner) = app.helper_method_index.remove(name) {
            app.helper_method_index.insert(Symbol::from(method_name_for_action(name.as_str())), owner);
        }
    }
    for view in &mut app.views {
        rewrite(&mut view.body, &helpers, None);
    }
}

/// `helper_method :alert`.
fn rename_declared(e: &mut Expr, helpers: &[Symbol]) {
    let ExprNode::Send { recv: None, method, args, .. } = &mut *e.node else { return };
    if method.as_str() == "helper_method" {
        args.iter_mut().for_each(|arg| rename_symbol(arg, helpers));
    }
}

fn rename_symbol(e: &mut Expr, names: &[Symbol]) {
    if let ExprNode::Lit { value: Literal::Sym { value } } = &mut *e.node
        && names.contains(value)
    {
        *value = Symbol::from(method_name_for_action(value.as_str()));
    }
}

/// `own` is the method the body is of: its `super` is the runtime's method, which it no longer hides.
fn rewrite(e: &mut Expr, names: &[Symbol], own: Option<&Symbol>) {
    e.node.for_each_child_mut(&mut |c| rewrite(c, names, own));
    let to = match &mut *e.node {
        ExprNode::Send { recv, method, .. }
            if recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) && names.contains(method) =>
        {
            *method = Symbol::from(method_name_for_action(method.as_str()));
            None
        }
        ExprNode::Send { recv, method, args, .. }
            if recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
                && matches!(method.as_str(), "send" | "public_send" | "__send__" | "method" | "respond_to?") =>
        {
            if let Some(name) = args.first_mut() {
                rename_symbol(name, names);
            }
            None
        }
        ExprNode::MethodRef { recv, name } if recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) && names.contains(name) => {
            *name = Symbol::from(method_name_for_action(name.as_str()));
            None
        }
        ExprNode::Super { args, block } if own.is_some() && args.as_ref().is_none_or(|a| a.is_empty()) && block.is_none() => own.cloned(),
        _ => None,
    };
    if let Some(method) = to {
        *e.node = ExprNode::Send {
            recv: Some(Expr::new(e.span, ExprNode::SelfRef)),
            method,
            args: Vec::new(),
            block: None,
            parenthesized: false,
        };
    }
}

/// `request.variant` is an `ActiveSupport::ArrayInquirer`: `phone?` asks whether the list has it, and `any?(:tablet)` whether
/// it has one of those. Read from the request, or from a local that holds nothing else.
pub(super) fn name_request_variant(app: &mut App) {
    fn reads(e: &Expr) -> bool {
        matches!(&*e.node, ExprNode::Send { recv: Some(request), method, args, .. }
            if method.as_str() == "variant" && args.is_empty()
                && matches!(&*request.node, ExprNode::Send { recv: None, method, args, .. } if method.as_str() == "request" && args.is_empty()))
    }
    fn assigned(e: &Expr, held: &mut Vec<Symbol>, other: &mut Vec<Symbol>) {
        match &*e.node {
            ExprNode::Assign { target: LValue::Var { name, .. }, value } => {
                if reads(value) { held.push(name.clone()) } else { other.push(name.clone()) }
            }
            ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } => other.push(name.clone()),
            ExprNode::MultiAssign { targets, .. } => other.extend(targets.iter().filter_map(|t| match t {
                LValue::Var { name, .. } => Some(name.clone()),
                _ => None,
            })),
            ExprNode::Lambda { .. } => other.extend(super::controller::body::lambda_bindings(e)),
            _ => {}
        }
        e.node.for_each_child(&mut |c| assigned(c, held, other));
    }
    fn walk(e: &mut Expr, held: &[Symbol]) {
        e.node.for_each_child_mut(&mut |c| walk(c, held));
        let span = e.span;
        let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &mut *e.node else { return };
        if !reads(recv) && !matches!(&*recv.node, ExprNode::Var { name, .. } if held.contains(name)) {
            return;
        }
        let has = |of: Expr| Expr::new(span, ExprNode::Send {
            recv: Some(recv.clone()), method: Symbol::from("include?"), args: vec![of], block: None, parenthesized: true,
        });
        let symbol = |of: &Expr| match &*of.node {
            ExprNode::Lit { value: Literal::Sym { .. } } => of.clone(),
            _ => Expr::new(span, ExprNode::Send {
                recv: Some(of.clone()), method: Symbol::from("to_sym"), args: Vec::new(), block: None, parenthesized: false,
            }),
        };
        // Several are asked in turn, and `||` would not evaluate the ones after the first it has.
        let literal = |a: &Expr| matches!(&*a.node, ExprNode::Lit { .. });
        let asked = if method.as_str() == "any?"
            && (args.iter().all(literal) || matches!(args.as_slice(), [one] if !matches!(&*one.node, ExprNode::Splat { .. })))
        {
            args.iter().map(|a| has(symbol(a))).reduce(|left, right| Expr::new(span, ExprNode::BoolOp {
                op: crate::expr::BoolOpKind::Or, surface: crate::expr::BoolOpSurface::Symbol, left, right,
            }))
        } else {
            method
                .as_str()
                .strip_suffix('?')
                .filter(|name| args.is_empty() && !matches!(*name, "any" | "empty" | "present" | "blank" | "nil" | "none" | "one" | "all" | "frozen"))
                .map(|name| has(Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: Symbol::from(name) } })))
        };
        if let Some(asked) = asked {
            *e = asked;
        }
    }
    let rewrite = |body: &mut Expr| {
        let (mut held, mut other) = (Vec::new(), Vec::new());
        assigned(body, &mut held, &mut other);
        held.retain(|n| !other.contains(n));
        walk(body, &held);
    };
    for body in app.controllers.iter_mut().flat_map(bodies_mut) {
        rewrite(body);
    }
    for view in &mut app.views {
        rewrite(&mut view.body);
    }
}

/// `request.method` is `Object#method` where the runtime's request is not the Rack one, and `client_method` the verb it means.
pub(super) fn name_request_method(app: &mut App) {
    fn walk(e: &mut Expr) {
        e.node.for_each_child_mut(&mut |c| walk(c));
        if let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &mut *e.node
            && method.as_str() == "method"
            && args.is_empty()
            && matches!(&*recv.node, ExprNode::Send { recv: None, method, args, .. } if method.as_str() == "request" && args.is_empty())
        {
            *method = Symbol::from("client_method");
        }
    }
    for body in app.controllers.iter_mut().flat_map(bodies_mut) {
        walk(body);
    }
    for view in &mut app.views {
        walk(&mut view.body);
    }
}
