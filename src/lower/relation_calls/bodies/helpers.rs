use super::*;
use crate::{det::HashMap, lower::relation_api::RelationFilter};

#[derive(Default)]
struct Group {
    write: bool,
    methods: Vec<MethodDef>,
    inputs: HashSet<Span>,
    sites: HashSet<Span>,
    fluent: HashSet<Span>,
}

fn signature(m: &mut MethodDef, read: &Read<'_>, ret: Ty) -> Option<Vec<Ty>> {
    if m.params.len() != read.inferred.len()
        || m.unsupported_formals.is_some()
        || m.block_param.is_some()
        || m.has_anonymous_block
    {
        return None;
    }
    let params = m
        .params
        .iter()
        .map(|p| {
            if p.ty_kind() != crate::ParamKind::Required {
                return None;
            }
            read.inferred.iter().find(|(k, _)| *k == p.name).cloned()
        })
        .collect::<Option<Vec<_>>>()?;
    let types = params.iter().map(|(_, ty)| ty.clone()).collect();
    m.signature = Some(fn_sig(params, ret));
    Some(types)
}

impl Group {
    fn record(&mut self, read: Read<'_>) {
        self.write |= read.write;
        self.inputs.extend(read.inputs);
        self.sites.extend(read.sites);
    }
    fn install(self, calls: &mut RelationCalls, class: &mut LibraryClass) -> bool {
        if !calls.needs_binding(&self.sites)
            || self.methods.iter().any(|m| {
                !class.methods().any(|other| {
                    m.name_span == other.name_span
                        && m.name == other.name
                        && m.receiver == other.receiver
                })
            })
        {
            return false;
        }
        for m in self.methods {
            let target = class
                .methods_mut()
                .find(|other| {
                    m.name_span == other.name_span
                        && m.name == other.name
                        && m.receiver == other.receiver
                })
                .unwrap();
            calls.instances.insert(m.name_span);
            *target = m;
        }
        calls.writes |= self.write;
        calls.inputs.extend(self.inputs);
        calls.bound.extend(self.sites);
        calls.fluent.extend(self.fluent);
        true
    }
}

fn candidates<'a>(app: &'a App, model: &'a Model) -> impl Iterator<Item = MethodDef> + 'a {
    model
        .methods()
        .filter(|m| {
            m.receiver == MethodReceiver::Instance
                && !m.name_span.is_synthetic()
                && m.signature.is_none()
                && model
                    .methods()
                    .filter(|o| m.name == o.name && o.receiver == m.receiver)
                    .count()
                    == 1
        })
        .filter_map(|m| API.lower_method(app, &model.name, m).ok())
}

impl RelationCalls {
    pub(in crate::lower::relation_calls) fn bind_helpers(
        &mut self,
        app: &App,
        classes: &mut Vec<LibraryClass>,
        model: &Model,
        table: &Table,
        flat: bool,
    ) -> bool {
        if app.rbs_signatures.contains_key(&model.name) {
            return false;
        }
        let scopes = HashSet::default();
        let Some(index) = classes.iter().position(|c| c.name == model.name) else {
            return false;
        };
        let class = &mut classes[index];
        let mut used = false;
        let mut lazy = HashMap::default();
        let mut group = Group::default();
        let bodies = candidates(app, model).collect::<Vec<_>>();
        loop {
            let before = lazy.len();
            for mut m in bodies
                .iter()
                .filter(|m| is_relation(&m.body.ty, model))
                .cloned()
            {
                if lazy.contains_key(&m.name) {
                    continue;
                }
                let mut read = Read::new(model, table, flat, &scopes, true);
                read.lazy_tail = true;
                read.helpers = lazy.clone();
                if read.body(&mut m.body).is_none() {
                    continue;
                }
                let Some(ret) = m.body.ty.clone() else {
                    continue;
                };
                let Some(params) = signature(&mut m, &read, ret) else {
                    continue;
                };
                lazy.insert(m.name.clone(), params);
                group.record(read);
                group.methods.push(m);
            }
            if before == lazy.len() {
                break;
            }
        }
        if !lazy.is_empty() {
            let n = group.methods.len();
            for mut m in bodies
                .iter()
                .filter(|m| !is_relation(&m.body.ty, model))
                .cloned()
            {
                let mut read = Read::new(model, table, flat, &scopes, true);
                read.helpers = lazy.clone();
                if read.body(&mut m.body).is_none() || !read.used_helper {
                    continue;
                }
                let Some(ret) = m.body.ty.clone() else {
                    continue;
                };
                if signature(&mut m, &read, ret).is_none() {
                    continue;
                }
                group.record(read);
                group.methods.push(m);
            }
            if group.methods.len() > n {
                used |= group.install(self, class)
            }
        }
        for entry in &bodies {
            let Some((filter, entry, names)) = local_filter(app, model, entry) else {
                continue;
            };
            // An earlier entry may already have synthesized this model's
            // state class. Never overwrite its fields and methods.
            if classes.iter().any(|c| c.name == filter.class.name) {
                continue;
            }
            let Some((group, service)) = service_group(filter, &[entry], model, table, flat) else {
                continue;
            };
            if group.install(self, &mut classes[index]) {
                used = true;
                classes[index].retain_methods(|m| !names.contains(&m.name));
                classes.push(service);
            }
        }
        for source in &app.library_classes {
            let Some(filter) = API.lower_filter_class(app, source) else {
                continue;
            };
            if filter.model != model.name || classes.iter().any(|c| c.name == filter.class.name) {
                continue;
            }
            let Some((group, service)) = service_group(filter, &bodies, model, table, flat) else {
                continue;
            };
            if group.install(self, &mut classes[index]) {
                used = true;
                self.filters.insert(service.name.clone());
                classes.push(service);
            }
        }
        used
    }
}

struct FilterCalls {
    owner: ClassId,
    steps: HashMap<Symbol, Vec<Ty>>,
    readers: HashMap<Symbol, Ty>,
}

fn service_group(
    filter: RelationFilter,
    entries: &[MethodDef],
    model: &Model,
    table: &Table,
    flat: bool,
) -> Option<(Group, LibraryClass)> {
    let RelationFilter {
        mut class, field, ..
    } = filter;
    let mut group = Group::default();
    let mut calls = FilterCalls {
        owner: class.name.clone(),
        steps: Default::default(),
        readers: Default::default(),
    };
    let scopes = HashSet::default();
    for m in class.methods_mut() {
        let mut read = Read::new(model, table, flat, &scopes, false);
        read.field = Some(field.clone());
        if m.name.as_str() == "initialize" {
            let N::Assign { value, .. } = &mut *m.body.node else {
                return None;
            };
            read.root(value)?;
            signature(m, &read, Ty::Nil)?;
        } else if let N::Seq { exprs } = &mut *m.body.node {
            let N::Assign { value, .. } = &mut *exprs[0].node else {
                return None;
            };
            read.root(value)?;
            let ret = Ty::Class {
                id: calls.owner.clone(),
                args: Default::default(),
            };
            m.body.ty = Some(ret.clone());
            let params = signature(m, &read, ret)?;
            calls.steps.insert(m.name.clone(), params);
            group.fluent.insert(m.name_span);
            m.mutates_self = true;
        } else {
            if !m.params.is_empty() {
                return None;
            }
            read.lazy_tail = true;
            read.body(&mut m.body)?;
            let ret = m.body.ty.clone()?;
            signature(m, &read, ret.clone())?;
            m.mutates_self = true;
            calls.readers.insert(m.name.clone(), ret);
        }
        group.record(read);
    }
    for mut m in entries.iter().cloned() {
        let mut read = Read::new(model, table, flat, &scopes, true);
        if calls.entry(&mut read, &mut m.body).is_none() {
            continue;
        }
        let ret = m.body.ty.clone()?;
        signature(&mut m, &read, ret)?;
        group.record(read);
        group.methods.push(m);
    }
    (!group.methods.is_empty()).then_some((group, class))
}

impl FilterCalls {
    fn new_call(&self, e: &Expr) -> bool {
        matches!(&*e.node,N::Send{recv:Some(r),method,args,block:None,..} if method.as_str()=="new" && args.is_empty() && matches!(&*r.node,N::Const{path} if *path==self.owner.const_path()))
    }
    fn chain(&self, read: &mut Read<'_>, e: &mut Expr, local: Option<&Symbol>) -> Option<()> {
        if local.is_none() && self.new_call(e) {
            return Some(());
        }
        if let N::Var { name, .. } = &*e.node {
            return (local == Some(name)).then_some(());
        }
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
        let params = self.steps.get(method)?;
        if args.len() != params.len() {
            return None;
        }
        self.chain(read, r, local)?;
        for (arg, t) in args.iter_mut().zip(params) {
            read.param(arg, t.clone())?
        }
        Some(())
    }
    fn entry(&self, read: &mut Read<'_>, body: &mut Expr) -> Option<()> {
        let (local, tail) = if let N::Seq { exprs } = &mut *body.node {
            let [init, steps @ .., tail] = exprs.as_mut_slice() else {
                return None;
            };
            let N::Assign {
                target: LValue::Var { name, .. },
                value,
            } = &*init.node
            else {
                return None;
            };
            if !self.new_call(value) {
                return None;
            }
            for step in steps {
                let call = if let N::If {
                    cond,
                    then_branch,
                    else_branch,
                } = &mut *step.node
                {
                    if !matches!(
                        &*else_branch.node,
                        N::Lit {
                            value: Literal::Nil
                        }
                    ) {
                        return None;
                    }
                    read.guard(cond)?;
                    then_branch
                } else {
                    step
                };
                self.chain(read, call, Some(name))?;
            }
            (Some(name), tail)
        } else {
            (None, body)
        };
        let mut node = &mut *tail;
        let mut nested = false;
        loop {
            let N::Send {
                recv: Some(base),
                method,
                args,
                block: None,
                ..
            } = &mut *node.node
            else {
                return None;
            };
            if matches!(&base.ty,Some(Ty::Class{id,..}) if *id==self.owner) {
                if !args.is_empty()
                    || self.readers.get(method) != node.ty.as_ref()
                    || !self.readers.contains_key(method)
                {
                    return None;
                }
                self.chain(read, base, local)?;
                if !nested {
                    return Some(());
                }
                if !is_relation(&node.ty, read.model) {
                    return None;
                }
                read.handoff = Some(node.span);
                break;
            }
            nested = true;
            node = base;
        }
        read.terminal(tail)
    }
}

// A model can also own temporary state. Treat it as a filter only for an
// isolated sequence that initializes the entire state before reading it.
// Never infer that a nullable field is non-null across arbitrary calls.
fn local_filter(
    app: &App,
    model: &Model,
    entry: &MethodDef,
) -> Option<(RelationFilter, MethodDef, HashSet<Symbol>)> {
    use crate::{ident::VarId, lower::typing::with_ty};
    let mut entry = entry.clone();
    let N::Seq { exprs } = &mut *entry.body.node else {
        return None;
    };
    let [init, steps @ .., tail] = exprs.as_mut_slice() else {
        return None;
    };
    if steps.is_empty() {
        return None;
    }
    let N::Assign {
        target: LValue::Ivar { name: field },
        value,
    } = &*init.node
    else {
        return None;
    };
    if !matches!(&*value.node,N::Send{recv:Some(r),method,args,block:None,..} if method.as_str()=="all" && args.is_empty() && matches!(&*r.node,N::Const{path} if *path==model.name.const_path()))
        || !is_relation(&value.ty, model)
    {
        return None;
    }
    let field = field.clone();
    let rows = value.ty.clone()?;
    let owner = ClassId(format!("{}QueryState", model.name.0).into());
    let name = Symbol::from("query_state");
    if app.library_classes.iter().any(|c| c.name == owner)
        || app.models.iter().any(|c| c.name == owner)
        || entry.params.iter().any(|p| p.name == name)
    {
        return None;
    }
    let ty = Ty::Class {
        id: owner.clone(),
        args: Default::default(),
    };
    let id = VarId(u32::MAX - 1);
    let local = with_ty(
        Expr::new(
            init.span,
            N::Var {
                id,
                name: name.clone(),
            },
        ),
        ty.clone(),
    );
    let mut names = HashSet::default();
    for step in steps {
        let mut call = step;
        loop {
            let N::Send {
                recv,
                method,
                block: None,
                ..
            } = &mut *call.node
            else {
                return None;
            };
            if method.as_str() == "initialize" || method == &field {
                return None;
            }
            names.insert(method.clone());
            call.ty = Some(ty.clone());
            if recv.is_none() || matches!(recv,Some(r) if matches!(&*r.node,N::SelfRef)) {
                *recv = Some(local.clone());
                break;
            }
            call = recv.as_mut()?;
        }
    }
    fn outside(e: &Expr, names: &HashSet<Symbol>, field: Option<&Symbol>) -> bool {
        let mut found = match &*e.node {
            N::Ivar { name }
            | N::Assign {
                target: LValue::Ivar { name },
                ..
            } => field == Some(name),
            N::Send { method, .. } => names.contains(method),
            _ => false,
        };
        e.node
            .for_each_child(&mut |c| found |= outside(c, names, field));
        found
    }
    if app
        .controllers
        .iter()
        .flat_map(|c| c.actions())
        .any(|a| outside(&a.body, &names, None))
        || app.views.iter().any(|v| outside(&v.body, &names, None))
        || app
            .library_classes
            .iter()
            .flat_map(|c| c.methods())
            .any(|m| outside(&m.body, &names, None))
        || app.models.iter().any(|c| {
            c.scopes().any(|s| outside(&s.body, &names, None))
                || c.methods().any(|m| {
                    m.name_span != entry.name_span
                        && !(c.name == model.name && names.contains(&m.name))
                        && outside(&m.body, &names, (c.name == model.name).then_some(&field))
                })
        })
    {
        return None;
    }
    let mut class = LibraryClass::new(owner.clone());
    let mut ctor = model
        .methods()
        .find(|m| m.name_span == entry.name_span)?
        .clone();
    ctor.params.clear();
    ctor.name = "initialize".into();
    ctor.enclosing_class = Some(owner.0.clone());
    ctor.body = init.clone();
    class.add_method(ctor.clone());
    for name in &names {
        let mut iter = model.methods().filter(|m| m.name == *name);
        let mut m = iter.next()?.clone();
        if iter.next().is_some()
            || m.receiver != MethodReceiver::Instance
            || m.signature.is_some()
            || m.visibility != MethodVisibility::Public
        {
            return None;
        }
        let N::Seq { exprs } = &mut *m.body.node else {
            return None;
        };
        let [assign, last] = exprs.as_mut_slice() else {
            return None;
        };
        let N::Assign {
            target: LValue::Ivar { name: slot },
            value,
        } = &mut *assign.node
        else {
            return None;
        };
        let N::Send { recv: Some(r), .. } = &mut *value.node else {
            return None;
        };
        if *slot != field
            || !matches!(&*r.node,N::Ivar{name} if *name==field)
            || !matches!(&*last.node, N::SelfRef)
        {
            return None;
        }
        r.ty = Some(Ty::Relation {
            of: model.name.clone(),
        });
        last.ty = Some(ty.clone());
        m.enclosing_class = Some(owner.0.clone());
        class.add_method(API.lower_method(app, &owner, &m).ok()?);
    }
    let mut node = tail;
    while matches!(&*node.node, N::Send { .. }) {
        let N::Send { recv: Some(r), .. } = &mut *node.node else {
            return None;
        };
        node = r;
    }
    if !matches!(&*node.node,N::Ivar{name} if *name==field) || node.ty.as_ref() != Some(&rows) {
        return None;
    }
    ctor.name = field.clone();
    ctor.body = node.clone();
    class.add_method(ctor);
    *node.node = N::Send {
        recv: Some(local),
        method: field.clone(),
        args: vec![],
        block: None,
        parenthesized: true,
    };
    let base = with_ty(
        Expr::new(
            init.span,
            N::Const {
                path: owner.const_path(),
            },
        ),
        ty.clone(),
    );
    let new = with_ty(
        Expr::new(
            init.span,
            N::Send {
                recv: Some(base),
                method: "new".into(),
                args: vec![],
                block: None,
                parenthesized: true,
            },
        ),
        ty.clone(),
    );
    *init.node = N::Assign {
        target: LValue::Var { id, name },
        value: new,
    };
    init.ty = Some(ty);
    Some((
        RelationFilter {
            class,
            field,
            model: model.name.clone(),
        },
        entry,
        names,
    ))
}
