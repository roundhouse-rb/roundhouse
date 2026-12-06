//! `pluck([:title, :qty])`: Rails flattens a column call's Array argument into its arguments (`pluck`, `pick`,
//! `select`, `group`, `order`, `reorder`), and the runtime's methods take the names one by one, so the Array's elements
//! become the call's arguments. Only on a call proved to be the model's query: a receiverless call or `self` in a
//! model's body or in an association's scope (its target's), a constant naming a model, a relation, or an untyped
//! chain link rooted on one, or another class object of a model; and not where the model writes a method of that name,
//! which Ruby calls with the Array as written, on the side the receiver is on (`alias_attribute_keys::receiver_sides`,
//! as the alias rename reads it).

use super::alias_attribute_keys::{LISTS, RELATIONS, model_ty, reaches_own, receiver_sides};
use crate::app::App;
use crate::det::HashSet;
use crate::dialect::MethodReceiver;
use crate::expr::{Expr, ExprNode};
use crate::ident::ClassId;
use crate::ty::Ty;

struct Models {
    models: HashSet<ClassId>,
    /// The listed methods a model writes (or inherits from one that does), and whether each is an instance method.
    own: HashSet<(ClassId, &'static str, bool)>,
}

pub fn apply_column_lists(app: &mut App) {
    let subclasses = super::sti_bases(app).into_keys().chain(super::plain_subclass_bases(app).into_keys());
    let models: HashSet<ClassId> = app.models.iter().map(|m| m.name.clone()).chain(subclasses).collect();
    let own = super::alias_attribute_keys::own_methods(app, &models, LISTS);
    if own.iter().any(|&(_, _, instance)| instance) {
        super::attribute_aliases::receiver::prove(app);
    }
    let cx = Models { models, own };
    super::for_each_sided_hook_body(app, &mut |owner, side, body| flatten(body, owner, side, &cx));
    super::for_each_view_and_test_body(app, &mut |body| flatten(body, None, None, &cx));
    super::for_each_association_scope(app, &mut |target, scope| flatten(scope, Some(target), None, &cx));
}

fn flatten(expr: &mut Expr, owner: Option<&ClassId>, side: Option<MethodReceiver>, cx: &Models) {
    expr.node.for_each_child_mut(&mut |c| flatten(c, owner, side, cx));
    let ExprNode::Send { recv, method, args, .. } = &mut *expr.node else { return };
    if LISTS.contains(&method.as_str())
        && args.iter().any(|a| matches!(&*a.node, ExprNode::Array { .. }))
        && on_model(recv.as_ref(), owner, side, method.as_str(), cx)
    {
        flatten_array_args(args);
    }
}

/// `f([a, b], c)` → `f(a, b, c)`: each Array argument's elements in its place.
pub(super) fn flatten_array_args(args: &mut Vec<Expr>) {
    let mut flat = Vec::with_capacity(args.len());
    for arg in std::mem::take(args) {
        match *arg.node {
            ExprNode::Array { elements, .. } => flat.extend(elements),
            _ => flat.push(arg),
        }
    }
    *args = flat;
}

/// Whether `method` on `recv` is the model's query method.
fn on_model(recv: Option<&Expr>, owner: Option<&ClassId>, side: Option<MethodReceiver>, method: &str, cx: &Models) -> bool {
    let model = match recv.map(|recv| (&*recv.node, model_ty(recv))) {
        None | Some((ExprNode::SelfRef, _)) => owner.cloned(),
        Some((ExprNode::Const { path }, _)) => Some(crate::analyze::mixin_path_id(path)),
        Some((_, Some(Ty::Relation { .. }))) => return true,
        Some((ExprNode::Send { recv: inner, method: link, .. }, None | Some(Ty::Untyped | Ty::Var { .. })))
            if RELATIONS.contains(&link.as_str()) =>
        {
            return on_model(inner.as_ref(), owner, side, link.as_str(), cx);
        }
        Some((_, Some(Ty::Class { id, .. }))) => Some(id.clone()),
        _ => None,
    };
    model.is_some_and(|class| {
        let own = |instance| cx.own.contains(&(class.clone(), method, instance));
        cx.models.contains(&class) && reaches_own(receiver_sides(recv, side), method, own) == Some(false)
    })
}
