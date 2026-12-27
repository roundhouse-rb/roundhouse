//! `record.errors&.full_messages` → `record.errors.full_messages`, and the
//! same for every link of a `&.` chain whose receiver cannot be nil.
//!
//! `&.` binds a receiver that is not a plain read to a local first
//! (`(__safe_nav1 = record.errors) && __safe_nav1.full_messages`, see
//! `ingest::expr`), and the lowerings that rewrite a chain match its
//! receiver as a send: every `errors` lowering, `association(:x).loaded?`
//! (`assoc_loaded`), a has_many reader followed by a query method. The
//! local hid the site from all of them, so `full_messages` stayed a call
//! on the Array of full messages, and `association` a call nothing
//! defines. When the receiver cannot be nil the guard never fires, and
//! the send reads it directly. `record&.errors&.m` keeps the guard on
//! `record`: `record && record.errors.m`.
//!
//! A receiver that cannot be nil, by its type, never by its name:
//! - `errors` of `ActiveModel::Errors`, never an app's own `errors` that
//!   may answer nil (an untyped `errors&.full_messages` is folded by
//!   `errors_full_messages`, where the hop is an identity);
//! - `association(:name)` on a record of an app model (Rails raises for
//!   an unknown name, it never answers nil);
//! - a has_many reader on a record of a model that declares it
//!   (`owner&.gadgets&.where(...)`), a value typed as a relation, and the
//!   query methods chained on either;
//! - a has_many reader on an owner the analysis left untyped, when the
//!   owner itself says which model it is: its name names a model whose
//!   chain declares the association (`widget&.gadgets`, the rung
//!   `scope_chain::assoc_read_target` reads first for such an owner), or
//!   it is a finder called on a model that declares it
//!   (`Widget.find_by(...)&.gadgets`). A model that includes a module the
//!   tree does not define (a gem's concern) has finders of unknown
//!   ownership, so `Owner.find_by(...)&.gadgets&.recent` reads an untyped
//!   owner, and the guard on the reader hid `gadgets.recent` from the arm
//!   that would have seeded it, leaving a scope called on an Array. That
//!   some other model declares the name is no evidence: an untyped
//!   `owner.gadgets` may be any object's plain method, which can answer
//!   nil, so its guard stays.

use crate::app::App;
use crate::expr::{BoolOpKind, Expr, ExprNode, LValue, Literal};
use crate::ident::{ClassId, Symbol};
use crate::ty::Ty;

/// Every app model, with its has_many names.
type Models = crate::det::HashMap<ClassId, crate::det::HashSet<crate::ident::Symbol>>;

/// What a receiver is checked against: the models' has_many names, and
/// the association registry the seed arm resolves an untyped owner with.
struct Known<'a> {
    models: &'a Models,
    assocs: &'a super::scope_chain::AssocRegistry,
}

/// A type the analysis could not give (`untyped`), alone or beside `nil`.
fn is_untyped(ty: Option<&Ty>) -> bool {
    match ty {
        None | Some(Ty::Untyped) => true,
        Some(Ty::Union { variants }) => variants.iter().all(|v| matches!(v, Ty::Untyped | Ty::Nil))
            && variants.iter().any(|v| matches!(v, Ty::Untyped)),
        _ => false,
    }
}

/// Rails' query methods: each answers a relation, never nil.
const QUERY_METHODS: &[&str] = &[
    "where", "not", "rewhere", "in_order_of", "order", "reorder", "reverse_order", "limit", "offset", "includes",
    "preload", "eager_load", "joins", "left_joins", "left_outer_joins", "distinct", "group", "having",
    "unscope", "references", "readonly", "all", "none",
];

pub fn apply_errors_safe_nav_lowering(app: &mut App) {
    let models: Models = super::assoc_loaded::has_many_by_model(app);
    let assocs = super::scope_chain::build_assoc_registry_for_app(app);
    let known = Known { models: &models, assocs: &assocs };
    let rewrite = &mut |e: &mut Expr| rewrite(e, &known);
    super::for_each_hook_body(app, rewrite);
    super::for_each_test_body(app, rewrite);
    for view in &mut app.views {
        rewrite(&mut view.body);
    }
}

fn is_model_errors(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Send { method, args, block: None, .. } if method.as_str() == "errors" && args.is_empty())
        && matches!(&e.ty, Some(Ty::Class { id, .. }) if id.0.as_str() == "ActiveModel::Errors")
}

/// A record of an app model: `Widget`, or `Widget | nil` (the guard in
/// front has already ruled nil out).
fn is_model_record(ty: Option<&Ty>, models: &Models) -> bool {
    !record_models(ty, models).is_empty()
}

/// The models a record type names: `Widget`, or each of `Widget | Gadget
/// | nil`. Empty when any non-nil member is not an app model.
fn record_models<'a>(ty: Option<&'a Ty>, models: &Models) -> Vec<&'a ClassId> {
    match ty {
        Some(Ty::Class { id, args }) if args.is_empty() && models.contains_key(id) => vec![id],
        Some(Ty::Union { variants }) => {
            let mut out = Vec::new();
            for v in variants.iter().filter(|v| !matches!(v, Ty::Nil)) {
                match v {
                    Ty::Class { id, args } if args.is_empty() && models.contains_key(id) => out.push(id),
                    _ => return Vec::new(),
                }
            }
            out
        }
        _ => Vec::new(),
    }
}

/// Rails' finders on a model class: each answers a record of it (or nil,
/// which the `&.` before the reader guards).
const FINDERS: &[&str] = &[
    "find", "find_by", "find_by!", "first", "first!", "last", "last!", "take", "take!", "sole", "find_sole_by",
    "find_or_create_by", "find_or_create_by!", "find_or_initialize_by", "new", "create", "create!",
];

/// Whether the untyped `owner` is a record of a model that declares the
/// has_many `name`: by its name (`widget`, `@widget`), as the seed arm's
/// name rung reads it, or as a finder on the model (`Widget.find_by(...)`).
/// `bound` is the temporary a `&.` bound and the value it holds, read in
/// its place. A declaration on some other model alone is not enough.
fn untyped_owner_declares(owner: &Expr, name: &str, known: &Known<'_>, bound: Option<(&Symbol, &Expr)>) -> bool {
    let owner = match (&*owner.node, bound) {
        (ExprNode::Var { name: var, .. }, Some((temp, value))) if var == temp => value,
        _ => owner,
    };
    let method = Symbol::from(name);
    if matches!(super::scope_chain::assoc_read_target(owner, &method, known.assocs), Some((Some(_), _, _))) {
        return true;
    }
    let ExprNode::Send { recv: Some(class), method: finder, block: None, .. } = &*owner.node else { return false };
    let ExprNode::Const { path } = &*class.node else { return false };
    let id = ClassId(Symbol::from(path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::").as_str()));
    FINDERS.contains(&finder.as_str())
        && known.models.get(&id).is_some_and(|names| names.iter().any(|n| n.as_str() == name))
}

/// Whether `e` answers a value that is never nil (nor false), so `&.`
/// after it never short-circuits. `bound` is the temporary a `&.` before
/// `e` bound, with its value (see [`untyped_owner_declares`]).
fn never_nil(e: &Expr, known: &Known<'_>, bound: Option<(&Symbol, &Expr)>) -> bool {
    let models = known.models;
    if is_model_errors(e) || matches!(&e.ty, Some(Ty::Relation { .. })) {
        return true;
    }
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*e.node else { return false };
    match method.as_str() {
        "association" => {
            matches!(args.as_slice(), [arg] if matches!(&*arg.node, ExprNode::Lit { value: Literal::Sym { .. } }))
                && is_model_record(recv.ty.as_ref(), models)
        }
        // A has_many reader: every model the record may be declares it.
        name if args.is_empty() => {
            let owners = record_models(recv.ty.as_ref(), models);
            if owners.is_empty() {
                return is_untyped(recv.ty.as_ref()) && untyped_owner_declares(recv, name, known, bound);
            }
            owners.iter().all(|id| models[*id].iter().any(|n| n.as_str() == name))
        }
        // A query method on a has_many reader or another relation.
        name => QUERY_METHODS.contains(&name) && never_nil(recv, known, bound),
    }
}

fn rewrite(expr: &mut Expr, known: &Known<'_>) {
    expr.node.for_each_child_mut(&mut |c| rewrite(c, known));
    let ExprNode::BoolOp { op: BoolOpKind::And, left, right, .. } = &mut *expr.node else { return };
    let ExprNode::Assign { target: LValue::Var { name: temp, .. }, value } = &mut *left.node else { return };
    let ExprNode::Send { recv: Some(read), .. } = &*right.node else { return };
    if !matches!(&*read.node, ExprNode::Var { name, .. } if name == temp) {
        return;
    }
    if never_nil(value, known, None) {
        let value = value.clone();
        let mut send = right.clone();
        let ExprNode::Send { recv, .. } = &mut *send.node else { unreachable!() };
        *recv = Some(value);
        *expr = send;
        return;
    }
    // `record&.errors` is `record && record.errors`; the guard stays on `record`.
    let ExprNode::BoolOp { op: BoolOpKind::And, left: guard, right: inner, .. } = &*value.node else { return };
    let bound = match &*guard.node {
        ExprNode::Assign { target: LValue::Var { name, .. }, value } => Some((name, value)),
        _ => None,
    };
    if !never_nil(inner, known, bound) {
        return;
    }
    let (guard, inner) = (guard.clone(), inner.clone());
    let mut send = right.clone();
    let ExprNode::Send { recv, .. } = &mut *send.node else { unreachable!() };
    *recv = Some(inner);
    let ExprNode::BoolOp { left, right, .. } = &mut *expr.node else { unreachable!() };
    *left = guard;
    *right = send;
}
