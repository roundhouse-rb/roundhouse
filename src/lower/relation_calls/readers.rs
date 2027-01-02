use super::*;
use crate::{
    dialect::{Association, MethodReceiver},
    lower::{relation_api::join_path, typing::*},
};

fn send(base: Expr, name: &str, args: Vec<Expr>, ty: Ty) -> Expr {
    with_ty(
        Expr::new(
            Span::synthetic(),
            N::Send {
                recv: Some(base),
                method: name.into(),
                args,
                block: None,
                parenthesized: true,
            },
        ),
        ty,
    )
}
pub(super) fn row(id: &ClassId) -> Ty {
    Ty::Class {
        id: id.clone(),
        args: Default::default(),
    }
}
pub(super) fn relation(id: &ClassId) -> Ty {
    Ty::Class {
        id: ClassId("ActiveRecord::Relation".into()),
        args: vec![row(id)].into(),
    }
}
fn class_expr(id: &ClassId) -> Expr {
    with_ty(
        Expr::new(
            Span::synthetic(),
            N::Const {
                path: id.const_path(),
            },
        ),
        row(id),
    )
}
fn fix(e: &mut Expr, name: &Symbol, array: &Ty) {
    if let N::Send {
        method, recv, args, ..
    } = &*e.node
        && method == name
        && args.is_empty()
        && recv.as_ref().is_none_or(|r| matches!(*r.node, N::SelfRef))
    {
        e.ty = Some(array.clone());
    }
    e.node.for_each_child_mut(&mut |c| fix(c, name, array));
}
pub(super) fn bind(
    app: &App,
    classes: &mut [LibraryClass],
    eligible: &[(&Model, &Table, bool)],
    models: &mut Vec<ClassId>,
    joins: &[(ClassId, Symbol)],
) {
    let involved: HashSet<_> = joins
        .iter()
        .filter_map(|(id, p)| join_path(app, id, p.as_str()))
        .flatten()
        .map(|edge| edge.owner.name.clone())
        .collect();
    for class in classes {
        if !involved.contains(&class.name) {
            continue;
        }
        let Some(&(owner, _, true)) = eligible.iter().find(|(m, _, _)| m.name == class.name) else {
            continue;
        };
        for assoc in owner
            .associations()
            .filter(|a| matches!(a, Association::HasMany { .. }))
        {
            let name = assoc.name();
            let Some(edges) = join_path(app, &owner.name, name.as_str()) else {
                continue;
            };
            if edges.len() > 2
                || edges.iter().any(|e| {
                    e.owner_key.as_str() != "id"
                        || !eligible
                            .iter()
                            .any(|(m, _, flat)| *flat && m.name == e.target.name)
                })
            {
                continue;
            }
            let Some(first) = edges.first() else { continue };
            let target = &edges.last().unwrap().target.name;
            let array = Ty::Array {
                elem: row(target).into(),
            };
            {
                let Some(m) = class.methods_mut().find(|m| {
                    m.name == *name
                        && m.name_span.is_synthetic()
                        && m.receiver == MethodReceiver::Instance
                }) else {
                    continue;
                };
                let N::Seq { exprs } = &mut *m.body.node else {
                    continue;
                };
                let Some(tail) = exprs.last_mut() else {
                    continue;
                };
                let mut query = tail.clone();
                let N::Send {
                    recv: Some(base),
                    method,
                    args,
                    block: None,
                    ..
                } = &mut *query.node
                else {
                    continue;
                };
                if method.as_str() != "where"
                    || !matches!(&*base.node,N::Const{path} if path==&target.const_path())
                {
                    continue;
                }
                let [cond] = args.as_mut_slice() else {
                    continue;
                };
                let N::Hash { entries, .. } = &mut *cond.node else {
                    continue;
                };
                let [(key, value)] = entries.as_mut_slice() else {
                    continue;
                };
                if !matches!(&*value.node,N::Ivar{name} if *name==first.owner_key) {
                    continue;
                }
                *base = class_expr(&first.target.name);
                *key = lit_sym(first.target_key.clone());
                query.ty = Some(relation(&first.target.name));
                if let Some(second) = edges.get(1) {
                    let sub = send(
                        query,
                        "select",
                        vec![lit_str(second.owner_key.to_string())],
                        operand_ty(),
                    );
                    query = send(
                        class_expr(target),
                        "where_subquery",
                        vec![lit_str(second.target_key.to_string()), sub],
                        relation(target),
                    );
                }
                *tail = send(query, "to_a", vec![], array.clone());
                m.body.ty = Some(array.clone());
                m.signature = Some(fn_sig(vec![], array.clone()));
            }
            for edge in &edges {
                if !models.contains(&edge.target.name) {
                    models.push(edge.target.name.clone());
                }
            }
            for m in class
                .methods_mut()
                .filter(|m| m.name_span.is_synthetic() && m.receiver == MethodReceiver::Instance)
            {
                fix(&mut m.body, name, &array);
            }
        }
    }
}
