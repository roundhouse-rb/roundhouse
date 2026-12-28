//! `Post.new(params[:post])` → `Post.new(ActiveRecord::Base._no_raw_params?(p = params[:post]) ? {} : p)`: a request's params
//! reach the emitted program as a plain Hash, which no longer says whether a `permit` answered it. Rails refuses the
//! unpermitted ones with `ActiveModel::ForbiddenAttributesError`, so the call that hands them over does. `params[:post].to_h`
//! is refused too, with Rails' `ActionController::UnfilteredParameters`.

use crate::app::App;
use crate::det::{HashMap, HashSet};
use crate::dialect::{Controller, ControllerBodyItem};
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::{ClassId, Symbol};
use crate::ty::Ty;

/// Each takes the attributes of one record.
const WRITES: &[&str] = &["new", "build", "create", "create!", "update", "update!", "assign_attributes", "attributes="];

/// Each takes conditions, which may be a String or nil as well.
const CONDITIONS: &[&str] = &[
    "where", "find_by", "find_by!", "find_or_create_by", "find_or_create_by!", "find_or_initialize_by", "create_or_find_by", "create_or_find_by!",
];

pub fn apply_forbid_raw_params(app: &mut App) {
    // Not in an app that turns the check off by hand: the config's own setting is read at run time.
    let mut permits_all = false;
    super::for_each_hook_body_ref(app, &mut |body| permits_all |= sets_permit_all(body));
    if permits_all {
        return;
    }
    let mut models = Models::default();
    for m in app.models.iter().filter(|m| app.schema.tables.contains_key(&m.table.0)) {
        // Not to its `new`: what an `initialize` of its own takes is the app's to say.
        if m.methods().any(|d| d.name.as_str() == "initialize") {
            models.initialize.insert(m.name.clone());
        }
        models.all.insert(m.name.clone());
    }
    let parents: HashSet<ClassId> = app.controllers.iter().filter_map(|c| c.parent.clone()).collect();
    let bodies = |c: &Controller| {
        let mut out: Vec<Expr> = c.actions().map(|a| a.body.clone()).collect();
        out.extend(c.body.iter().filter_map(|item| match item {
            ControllerBodyItem::Unknown { expr, .. } => Some(expr.clone()),
            _ => None,
        }));
        out
    };
    // Not where a `permit!` stands: it marks the object itself, which any later read of the params may answer.
    let own: HashSet<ClassId> = app.controllers.iter().filter(|c| bodies(c).iter().any(permits_in_place)).map(|c| c.name.clone()).collect();
    if own.iter().any(|name| parents.contains(name)) || app.library_classes.iter().any(|lc| lc.methods().any(|m| permits_in_place(&m.body))) {
        return;
    }
    // Not a helper two classes define: the one that runs may be the other's.
    let mut defined: HashMap<Symbol, usize> = HashMap::default();
    for name in app.controllers.iter().flat_map(|c| c.actions().map(|a| &a.name)).chain(app.library_classes.iter().flat_map(|lc| lc.methods().map(|m| &m.name))) {
        *defined.entry(name.clone()).or_default() += 1;
    }
    if defined.contains_key(&Symbol::from("params")) {
        return;
    }
    let none = HashSet::default();
    for controller in app.controllers.iter_mut().filter(|c| !own.contains(&c.name)) {
        let helpers: HashSet<Symbol> = controller.actions()
            .filter(|a| a.params.fields.is_empty() && defined.get(&a.name) == Some(&1) && !has(&a.body, &|e| matches!(&*e.node, ExprNode::Return { .. })))
            .filter(|a| is_raw(tail(&a.body), &none, &none))
            .map(|a| a.name.clone())
            .collect();
        for action in controller.actions_mut() {
            let mut locals = raw_locals(&action.body, &helpers);
            // Not a parameter the body assigns as well: the caller's value may be the one it holds.
            let given = action.params.fields.keys().chain(action.opt_params.iter().map(|(n, _)| n)).chain(action.kw_params.iter().map(|(n, _)| n));
            given.for_each(|name| {
                locals.remove(name);
            });
            rewrite(&mut action.body, &models, &helpers, &locals);
        }
    }
}

#[derive(Default)]
struct Models {
    all: HashSet<ClassId>,
    /// Those of them with an `initialize` of their own.
    initialize: HashSet<ClassId>,
}

fn has(e: &Expr, is: &impl Fn(&Expr) -> bool) -> bool {
    let mut found = is(e);
    e.node.for_each_child(&mut |c| found = found || has(c, is));
    found
}

fn permits_in_place(e: &Expr) -> bool {
    has(e, &|e| matches!(&*e.node, ExprNode::Send { method, .. } if method.as_str() == "permit!"))
}

fn sets_permit_all(e: &Expr) -> bool {
    let mut found = matches!(&*e.node, ExprNode::Send { method, .. } if method.as_str() == "permit_all_parameters=")
        || matches!(&*e.node, ExprNode::Assign { target: LValue::Attr { name, .. }, .. } if name.as_str().trim_end_matches('=') == "permit_all_parameters");
    e.node.for_each_child(&mut |c| found |= sets_permit_all(c));
    found
}

fn tail(e: &Expr) -> &Expr {
    match &*e.node {
        ExprNode::Seq { exprs } if !exprs.is_empty() => tail(exprs.last().unwrap()),
        _ => e,
    }
}

/// The request's params, or a part of them, that no `permit` answered.
fn is_raw(e: &Expr, helpers: &HashSet<Symbol>, locals: &HashSet<Symbol>) -> bool {
    match &*e.node {
        ExprNode::Var { name, .. } => locals.contains(name),
        ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() => {
            method.as_str() == "params" || helpers.contains(method)
        }
        // `params[:post] || {}`: Rails refuses the first, and an empty Hash has nothing to refuse.
        ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, left, right, .. } => {
            let empty = matches!(&*right.node, ExprNode::Hash { entries, .. } if entries.is_empty());
            is_raw(left, helpers, locals) && (empty || is_raw(right, helpers, locals))
        }
        // Not with a default of the app's own: Rails hands a String or a Hash of its own back as it is.
        ExprNode::Send { recv: Some(r), method, args, block: None, .. } if method.as_str() == "fetch" => {
            let empty = |d: &Expr| matches!(&*d.node, ExprNode::Hash { entries, .. } if entries.is_empty());
            args.iter().skip(1).all(empty) && is_raw(r, helpers, locals)
        }
        ExprNode::Send { recv: Some(r), method, block: None, .. } => {
            matches!(method.as_str(), "[]" | "require" | "dig" | "except" | "slice" | "without" | "merge" | "reverse_merge" | "with_defaults" | "compact" | "compact_blank" | "deep_dup")
                && is_raw(r, helpers, locals)
        }
        _ => false,
    }
}

/// The locals each of whose assignments is raw: one also assigned a permitted Hash may hold that, and so may its copy.
fn raw_locals(body: &Expr, helpers: &HashSet<Symbol>) -> HashSet<Symbol> {
    fn visit<'a>(e: &'a Expr, given: &mut Vec<(&'a Symbol, Option<&'a Expr>)>) {
        let mut assigned = |target: &'a LValue, value| {
            if let LValue::Var { name, .. } = target {
                given.push((name, value));
            }
        };
        match &*e.node {
            ExprNode::Assign { target, value } => assigned(target, Some(value)),
            ExprNode::OpAssign { target, .. } => assigned(target, None),
            ExprNode::MultiAssign { targets, .. } => targets.iter().for_each(|t| assigned(t, None)),
            // Not the outer local of the same name.
            ExprNode::Lambda { params, .. } => given.extend(params.iter().map(|p| (p, None))),
            _ => {}
        }
        e.node.for_each_child(&mut |c| visit(c, given));
    }
    let mut given = Vec::new();
    visit(body, &mut given);
    let mut raw: HashSet<Symbol> = given.iter().map(|(name, _)| (*name).clone()).collect();
    loop {
        let other: Vec<Symbol> = given.iter()
            .filter(|(name, value)| raw.contains(*name) && !value.is_some_and(|v| is_raw(v, helpers, &raw)))
            .map(|(name, _)| (*name).clone())
            .collect();
        if other.is_empty() {
            return raw;
        }
        other.iter().for_each(|name| {
            raw.remove(name);
        });
    }
}

/// `params[:post].to_h` (`to_hash`, `Hash(params[:post])`), which would hand the model an ordinary Hash: the params are
/// checked, and the call stays what it was.
fn refuse_hash_of_raw(e: &mut Expr, helpers: &HashSet<Symbol>, locals: &HashSet<Symbol>) {
    let ExprNode::Send { recv, method, args, .. } = &mut *e.node else { return };
    let given = match (recv, method.as_str(), args.as_mut_slice()) {
        (Some(r), "to_h" | "to_hash", []) => r,
        (None, "Hash", [arg]) => arg,
        _ => return,
    };
    if !is_raw(given, helpers, locals) {
        return;
    }
    let error = Expr::new(given.span, ExprNode::Const { path: vec![Symbol::from("ActionController"), Symbol::from("UnfilteredParameters")] });
    let ty = given.ty.clone();
    let mut checked = Expr::new(
        given.span,
        ExprNode::Send { recv: Some(error), method: Symbol::from("refuse"), args: vec![given.clone()], block: None, parenthesized: true },
    );
    checked.ty = ty;
    *given = checked;
}

fn rewrite(e: &mut Expr, models: &Models, helpers: &HashSet<Symbol>, locals: &HashSet<Symbol>) {
    e.node.for_each_child_mut(&mut |c| rewrite(c, models, helpers, locals));
    refuse_hash_of_raw(e, helpers, locals);
    let empty_for_nil = match &*e.node {
        ExprNode::Send { recv: Some(r), method, args, .. } if matches!(args.as_slice(), [arg] if is_raw(arg, helpers, locals)) => {
            let name = method.as_str();
            // Not on a receiver of no known class: a Hash has an `update` too. Only a record answers `assign_attributes`.
            let record = takes_attributes(r, &models.all) || (r.ty.as_ref().is_none_or(|t| matches!(t, Ty::Untyped | Ty::Var { .. })) && matches!(name, "assign_attributes" | "attributes="));
            match name {
                _ if !record => return,
                "new" | "build" | "create" | "create!" if takes_attributes(r, &models.initialize) => return,
                // Not nil's: Rails builds an empty record from it, and refuses it in an `update`.
                "new" | "build" | "create" | "create!" => true,
                _ if WRITES.contains(&name) || CONDITIONS.contains(&name) => false,
                _ => return,
            }
        }
        _ => return,
    };
    let ExprNode::Send { args, .. } = &mut *e.node else { return };
    let arg = args.remove(0);
    let span = arg.span;
    let ty = arg.ty.clone();
    let typed = |node: ExprNode, ty: Option<Ty>| {
        let mut e = Expr::new(span, node);
        e.ty = ty;
        e
    };
    let name = Symbol::from(format!("__raw_params{}", span.end));
    let bound = typed(ExprNode::Assign { target: LValue::Var { id: crate::ident::VarId(0), name: name.clone() }, value: arg }, ty.clone());
    let base = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("ActiveRecord"), Symbol::from("Base")] });
    let refused = ExprNode::Send { recv: Some(base), method: Symbol::from("_no_raw_params?"), args: vec![bound], block: None, parenthesized: true };
    let absent = if empty_for_nil {
        typed(ExprNode::Hash { entries: Vec::new(), kwargs: false }, None)
    } else {
        typed(ExprNode::Lit { value: Literal::Nil }, Some(Ty::Nil))
    };
    // Not a call that answers the value it checked: Spinel would hold every Hash it is handed as one type.
    args.push(typed(
        ExprNode::If {
            cond: typed(refused, Some(Ty::Bool)),
            then_branch: absent,
            else_branch: typed(ExprNode::Var { id: crate::ident::VarId(0), name }, ty),
        },
        Some(Ty::Untyped),
    ));
}

/// A model, a record, a Relation or an association of one.
fn takes_attributes(e: &Expr, models: &HashSet<ClassId>) -> bool {
    if let ExprNode::Const { path } = &*e.node {
        let name = path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::");
        return models.contains(&ClassId(Symbol::from(name.as_str())));
    }
    fn of(ty: &Ty, models: &HashSet<ClassId>) -> bool {
        match ty.peel_nilable() {
            Ty::Class { id, .. } => models.contains(id),
            Ty::Relation { of } => models.contains(of),
            Ty::Array { elem } => of(elem, models),
            _ => false,
        }
    }
    e.ty.as_ref().is_some_and(|ty| of(ty, models))
}
