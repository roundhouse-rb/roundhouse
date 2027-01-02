//! Preserve ordinary model lowering after a materialized preload. Only
//! replace the validated relation that feeds the original assignment.
use super::*;
use crate::{dialect::MethodReceiver, expr::LValue, lower::relation_api::join_path};

pub(super) fn bind(
    calls: &mut RelationCalls,
    app: &App,
    classes: &mut [LibraryClass],
    eligible: &[(&Model, &Table, bool)],
    models: &mut Vec<ClassId>,
) {
    for class in classes.iter_mut() {
        let Some(&(owner, table, true)) = eligible.iter().find(|(m, _, _)| m.name == class.name)
        else {
            continue;
        };
        let occupied: HashSet<_> = class
            .methods()
            .map(|m| m.name.clone())
            .collect();
        for method in class.methods_mut() {
            if method.name_span.is_synthetic() {
                continue;
            }
            let Some(source) = owner.methods().find(|m| {
                m.name_span == method.name_span
                    && m.name == method.name
                    && m.receiver == method.receiver
            }) else {
                continue;
            };
            if let Some((new_body, ret, sites, links)) =
                creation(app, owner, source, method, eligible)
                && sites.is_disjoint(&calls.ambiguous)
            {
                for (name, target) in links {
                    let pair = (owner.name.clone(), name);
                    if !calls.creates.contains(&pair) {
                        calls.creates.push(pair.clone());
                    }
                    if !calls.joins.contains(&pair) {
                        calls.joins.push(pair);
                    }
                    if !models.contains(&target) {
                        models.push(target);
                    }
                }
                if !models.contains(&owner.name) {
                    models.push(owner.name.clone());
                }
                method.body = new_body;
                method.signature = Some(crate::lower::typing::fn_sig(vec![], ret));
                calls.bound.extend(sites);
                continue;
            }
            let N::Seq { exprs } = &*source.body.node else {
                continue;
            };
            let Some(N::Assign {
                target: LValue::Var { name, .. },
                value,
            }) = exprs.first().map(|e| &*e.node)
            else {
                continue;
            };
            let N::Send {
                method: terminal,
                recv: Some(mut_base),
                args,
                block: None,
                ..
            } = &*value.node
            else {
                continue;
            };
            if terminal.as_str() != "to_a" || !args.is_empty() {
                continue;
            }
            let mut cursor = mut_base;
            let mut count = 0;
            while let N::Send {
                method,
                recv: Some(base),
                args,
                block: None,
                ..
            } = &*cursor.node
            {
                match method.as_str() {
                    "preload" | "includes" => count += 1,
                    "where" if matches!(args.as_slice(),[arg] if matches!(&*arg.node,N::Hash{..})) =>
                        {}
                    "order" | "reorder" | "limit" | "offset" => {}
                    _ => break,
                }
                cursor = base;
            }
            if count != 1
                || !matches!(&*cursor.node,N::Const{path} if path==&owner.name.const_path())
            {
                continue;
            }
            let mut probe = source.clone();
            probe.body = value.clone();
            let Ok(mut prepared) = API.lower_method(app, &owner.name, &probe) else {
                continue;
            };
            let scopes = HashSet::default();
            let mut read = Read::new(
                owner,
                table,
                true,
                &scopes,
                source.receiver == MethodReceiver::Instance,
            );
            read.app = Some(app);
            read.preloading = true;
            if read.terminal(&mut prepared.body).is_none()
                || !read.sites.is_disjoint(&calls.ambiguous)
            {
                continue;
            }
            let [(message, path)] = read.paths.as_slice() else {
                continue;
            };
            let Some(edges) = join_path(app, &owner.name, path.as_str()) else {
                continue;
            };
            if occupied.contains(message)
                || edges.iter().any(|step| {
                    !eligible
                        .iter()
                        .any(|(m, _, flat)| *flat && m.name == step.target.name)
                })
                || owner
                    .methods()
                    .any(|m| m.name == *path || m.name.as_str() == format!("_preload_{path}"))
            {
                continue;
            }
            let N::Seq { exprs } = &mut *method.body.node else {
                continue;
            };
            let return_ty = exprs.last().and_then(|e| e.ty.clone());
            let Some(N::Assign {
                target: LValue::Var { name: local, .. },
                value: dest,
            }) = exprs.first_mut().map(|e| &mut *e.node)
            else {
                continue;
            };
            if name != local {
                continue;
            }
            let target = &edges.last().unwrap().target.name;
            fn refine(e: &mut Expr, name: &Symbol, id: &ClassId) {
                if matches!(&*e.node,N::Send{method,args,block:None,..} if method==name && args.is_empty())
                    && matches!(&e.ty,Some(Ty::Relation{of}) if of==id)
                {
                    e.ty = Some(Ty::Array {
                        elem: Ty::Class {
                            id: id.clone(),
                            args: Default::default(),
                        }
                        .into(),
                    });
                }
                e.node.for_each_child_mut(&mut |c| refine(c, name, id));
            }
            if !read.inferred.is_empty() {
                if read.inferred.len() != method.params.len()
                    || !read.inferred.iter().zip(&method.params).all(|((n, _), p)| {
                        n == &p.name && !p.keyword && !p.rest && p.default.is_none()
                    })
                {
                    continue;
                }
                if source.signature.is_some() {
                    continue;
                }
                let Some(ret) = method.body.ty.clone().or(return_ty) else {
                    continue;
                };
                method.signature = Some(crate::lower::typing::fn_sig(read.inferred, ret));
            }
            *dest = prepared.body;
            refine(&mut method.body, path, target);
            for id in std::iter::once(&owner.name).chain(edges.iter().map(|e| &e.target.name)) {
                if !models.contains(id) {
                    models.push(id.clone());
                }
            }
            let pair = (owner.name.clone(), path.clone());
            if !calls.joins.contains(&pair) {
                calls.joins.push(pair.clone())
            }
            if !calls.preloads.contains(&pair) {
                calls.preloads.push(pair)
            }
            let forward = (owner.name.clone(), message.clone());
            if !calls.join_methods.contains(&forward) {
                calls.join_methods.push(forward)
            }
            calls.bound.extend(read.sites);
            calls.inputs.extend(read.inputs);
        }
    }
    let mut installed = HashSet::default();
    for (owner, collection) in &calls.creates {
        let edges = join_path(app, owner, collection.as_str()).unwrap();
        let edge = &edges[0];
        let name = inverse(edge).unwrap();
        if !installed.insert((edge.target.name.clone(), name.clone())) {
            continue;
        }
        let class = classes
            .iter_mut()
            .find(|c| c.name == edge.target.name)
            .unwrap();
        install_inverse(class, owner, name, &edge.target_key);
    }
}

// Direct, scalar scopes only. Bind to the generated collection relation,
// keeping the model's ordinary array reader for non-query callers.
fn creation(
    app: &App,
    owner: &Model,
    source: &crate::dialect::MethodDef,
    method: &crate::dialect::MethodDef,
    eligible: &[(&Model, &Table, bool)],
) -> Option<(Expr, Ty, HashSet<Span>, Vec<(Symbol, ClassId)>)> {
    if !source.params.is_empty()
        || source.signature.is_some()
        || source.receiver != MethodReceiver::Instance
    {
        return None;
    }
    let mut body = method.body.clone();
    let N::Seq { exprs } = &mut *body.node else {
        return None;
    };
    let (tail, prefix) = exprs.split_last_mut()?;
    let mut links = Vec::new();
    let mut sites = HashSet::default();
    let mut owners = HashSet::default();
    let mut records = crate::det::HashMap::default();
    for stmt in prefix {
        let N::Assign {
            target: LValue::Var { name, .. },
            value,
        } = &mut *stmt.node
        else {
            return None;
        };
        if owners.contains(name) || records.contains_key(name) {
            return None;
        }
        let N::Send {
            method,
            recv: Some(rows),
            block: None,
            args,
            ..
        } = &*value.node
        else {
            return None;
        };
        if method.as_str() == "find"
            && matches!(&*rows.node,N::Const{path} if path==&owner.name.const_path())
            && matches!(args.as_slice(),[id] if matches!(&*id.node,N::Lit{value:Literal::Int{..}}))
        {
            owners.insert(name.clone());
            continue;
        }
        if method.as_str() != "first_or_create" || !args.is_empty() {
            return None;
        }
        let N::Send {
            method: filter,
            args: conditions,
            recv: Some(collection),
            block: None,
            ..
        } = &*rows.node
        else {
            return None;
        };
        if filter.as_str() != "where" {
            return None;
        }
        let [map] = conditions.as_slice() else {
            return None;
        };
        let N::Hash { entries, .. } = &*map.node else {
            return None;
        };
        let [(column, operand)] = entries.as_slice() else {
            return None;
        };
        let N::Lit {
            value: Literal::Sym { value: key },
        } = &*column.node
        else {
            return None;
        };
        let N::Send {
            method: assoc,
            recv: receiver,
            args,
            block: None,
            ..
        } = &*collection.node
        else {
            return None;
        };
        if !args.is_empty()
            || !receiver.as_ref().is_none_or(|r| {
                matches!(&*r.node, N::SelfRef)
                    || matches!(&*r.node,N::Var{name,..} if owners.contains(name))
            })
        {
            return None;
        }
        let path = join_path(app, &owner.name, assoc.as_str())?;
        let [edge] = path.as_slice() else { return None };
        if inverse(edge).is_none()
            || edge.owner_key.as_str() != "id"
            || edge.target_key == *key
            || key.as_str() == "id"
            || !matches!(
                owner.associations().filter(|a| a.name() == assoc).last(),
                Some(crate::dialect::Association::HasMany { through: None, .. })
            )
            || owner
                .methods()
                .any(|m| m.name == *assoc || m.name.as_str() == format!("{assoc}_relation"))
            || !eligible
                .iter()
                .any(|(m, _, flat)| *flat && m.name == edge.target.name)
        {
            return None;
        }
        let table = app.schema.tables.get(&edge.target.table.0)?;
        if !table.columns.iter().any(|c| {
            c.name == edge.target_key
                && !c.array
                && matches!(c.col_type, ColumnType::Integer | ColumnType::BigInt)
        }) || !table.columns.iter().any(|c| {
            c.name == *key
                && !c.array
                && matches!(c.col_type, ColumnType::Boolean)
                && matches!(
                    &*operand.node,
                    N::Lit {
                        value: Literal::Bool { .. }
                    }
                )
        }) {
            return None;
        }
        let target = &edge.target.name;
        let ty = API.bind(value, target)?.result;
        let relation = API.bind(rows, target)?.result;
        let link = (assoc.clone(), target.clone());
        if !links.contains(&link) {
            links.push(link);
        }
        let N::Send {
            recv: Some(rows), ..
        } = &mut *value.node
        else {
            return None;
        };
        let N::Send {
            recv: Some(collection),
            ..
        } = &mut *rows.node
        else {
            return None;
        };
        let N::Send { method, recv, .. } = &mut *collection.node else {
            return None;
        };
        if recv.is_none() {
            *recv = Some(Expr::new(collection.span, N::SelfRef));
        }
        *method = format!("{method}_relation").into();
        collection.ty = Some(relation.clone());
        rows.ty = Some(relation);
        sites.insert(rows.span);
        value.ty = Some(ty.clone());
        stmt.ty = Some(ty);
        records.insert(name.clone(), edge.target);
    }
    if links.is_empty() {
        return None;
    }
    fn field(app: &App, e: &mut Expr, records: &crate::det::HashMap<Symbol, &Model>) -> Option<Ty> {
        let N::Send {
            recv: Some(r),
            method,
            args,
            block: None,
            ..
        } = &mut *e.node
        else {
            return None;
        };
        let ty = if method.as_str() == "==" {
            let [other] = args.as_mut_slice() else {
                return None;
            };
            if field(app, r, records)? != field(app, other, records)? {
                return None;
            }
            Ty::Bool
        } else {
            if !args.is_empty() {
                return None;
            }
            let N::Var { name, .. } = &*r.node else {
                return None;
            };
            let model = records.get(name)?;
            r.ty = Some(readers::row(&model.name));
            let column = app
                .schema
                .tables
                .get(&model.table.0)?
                .columns
                .iter()
                .find(|c| c.name == *method)?;
            if column.primary_key {
                Ty::Int
            } else {
                crate::ingest::model::ty_of_column_slot(column)
            }
        };
        e.ty = Some(ty.clone());
        Some(ty)
    }
    let N::Array { elements, .. } = &mut *tail.node else {
        return None;
    };
    if elements.len() < 2 {
        return None;
    }
    let elems = elements
        .iter_mut()
        .map(|e| field(app, e, &records))
        .collect::<Option<Vec<_>>>()?;
    let ret = Ty::Tuple {
        elems: elems.into(),
    };
    tail.ty = Some(ret.clone());
    body.ty = Some(ret.clone());
    Some((body, ret, sites, links))
}

pub(crate) fn inverse<'a>(edge: &crate::lower::relation_api::JoinEdge<'a>) -> Option<&'a Symbol> {
    let mut matches = edge.target.associations().filter_map(|assoc| {
        let crate::dialect::Association::BelongsTo {
            name,
            target,
            foreign_key,
            scope: None,
            polymorphic: false,
            primary_key: None,
            ..
        } = assoc
        else {
            return None;
        };
        (target == &edge.owner.name
            && foreign_key == &edge.target_key
            && !edge
                .target
                .methods()
                .any(|m| m.name == *name || m.name.as_str() == format!("_preload_{name}")))
        .then_some(name)
    });
    let name = matches.next()?;
    matches.next().is_none().then_some(name)
}

fn install_inverse(class: &mut LibraryClass, owner: &ClassId, name: &Symbol, fk: &Symbol) {
    use crate::lower::typing::{lit_bool, nil_lit, with_ty};
    let expr = |node| Expr::new(Span::synthetic(), node);
    let loaded: Symbol = format!("{name}_loaded").into();
    let cache: Symbol = format!("{name}_cache").into();
    let ty = Ty::Union {
        variants: vec![readers::row(owner), Ty::Nil].into(),
    };
    let mut setter = crate::lower::model_to_library::associations::synth_has_one_preload_setter(
        &class.name,
        name,
        owner,
    );
    // This method is installed after normal inference. Retain the optional
    // model type at the cache write as well as on the method signature.
    if let N::Seq { exprs } = &mut *setter.body.node {
        for statement in exprs {
            if let N::Assign {
                target: LValue::Ivar { name: slot },
                value,
            } = &mut *statement.node
            {
                value.ty = Some(if *slot == cache { ty.clone() } else { Ty::Bool });
            }
        }
    }
    for m in class.methods_mut() {
        if !m.name_span.is_synthetic() {
            continue;
        }
        if m.name == *name {
            let get = with_ty(
                expr(N::Ivar {
                    name: cache.clone(),
                }),
                ty.clone(),
            );
            let cond = with_ty(
                expr(N::Ivar {
                    name: loaded.clone(),
                }),
                Ty::Bool,
            );
            m.body = with_ty(
                expr(N::If {
                    cond,
                    then_branch: get,
                    else_branch: m.body.clone(),
                }),
                ty.clone(),
            );
        } else if m.name.as_str() == "initialize" {
            if let N::Seq { exprs } = &mut *m.body.node {
                exprs.insert(
                    0,
                    expr(N::Assign {
                        target: LValue::Ivar {
                            name: cache.clone(),
                        },
                        value: with_ty(nil_lit(), ty.clone()),
                    }),
                );
            }
        } else if m.name.as_str() == format!("{fk}=") || m.name.as_str() == format!("{name}=") {
            let invalidate = expr(N::Assign {
                target: LValue::Ivar {
                    name: loaded.clone(),
                },
                value: lit_bool(false),
            });
            m.body = with_ty(
                expr(N::Seq {
                    exprs: vec![invalidate, m.body.clone()],
                }),
                m.body.ty.clone().unwrap_or(Ty::Nil),
            );
        }
    }
    class.add_method(setter);
}
