//! Validate whole bodies against a provider. No diagnostic is retired
//! until its owner and all the calls in the replacement have been checked.
use super::*;
use crate::{
    dialect::{AccessorKind, MethodDef, MethodReceiver, MethodVisibility},
    expr::LValue,
    lower::typing::fn_sig,
};

mod helpers;
impl RelationCalls {
    pub(super) fn bind_row_groups(
        &mut self,
        app: &App,
        classes: &mut [LibraryClass],
        eligible: &[(&Model, &Table, bool)],
        models: &mut Vec<ClassId>,
    ) {
        for class in classes {
            let Some(&(model, _, _)) = eligible.iter().find(|(m, _, _)| m.name == class.name)
            else {
                continue;
            };
            for method in class.methods_mut() {
                if !method.params.is_empty() || method.name_span.is_synthetic() {
                    continue;
                }
                let Some(source) = model.methods().find(|m| {
                    m.name_span == method.name_span
                        && m.name == method.name
                        && m.receiver == method.receiver
                }) else {
                    continue;
                };
                if !matches!(&*source.body.node,N::Array{elements,..} if elements.len()>1) {
                    continue;
                }
                let Ok(mut candidate) = API.lower_method(app, &model.name, source) else {
                    continue;
                };
                let N::Array { elements, .. } = &mut *candidate.body.node else {
                    continue;
                };
                let mut sites = HashSet::default();
                let mut used = Vec::new();
                let mut types = Vec::new();
                let scopes = HashSet::default();
                if !elements.iter_mut().all(|e| {
                    if !matches!(&*e.node,N::Send{method,..} if method.as_str()=="to_a") {
                        return false;
                    }
                    let Some(Ty::Array { elem }) = &e.ty else {
                        return false;
                    };
                    let Ty::Class { id, .. } = &**elem else {
                        return false;
                    };
                    let Some(&(owner, table, flat)) =
                        eligible.iter().find(|(m, _, _)| m.name == *id)
                    else {
                        return false;
                    };
                    let mut read = Read::new(owner, table, flat, &scopes, false);
                    if read.terminal(e).is_none()
                        || !read.inferred.is_empty()
                        || !read.inputs.is_empty()
                    {
                        return false;
                    }
                    sites.extend(read.sites);
                    used.push(owner.name.clone());
                    types.push(e.ty.clone().unwrap());
                    true
                }) || !self.needs_binding(&sites)
                    || types.iter().all(|t| t == &types[0])
                {
                    continue;
                }
                let ret = Ty::Tuple {
                    elems: types.into(),
                };
                if source
                    .signature
                    .as_ref()
                    .is_some_and(|t| !matches!(t,Ty::Fn(f) if *f.ret==ret))
                {
                    continue;
                }
                candidate.body.ty = Some(ret.clone());
                method.body = candidate.body;
                method.signature = Some(fn_sig(vec![], ret));
                self.bound.extend(sites);
                for name in used {
                    if !models.contains(&name) {
                        models.push(name)
                    }
                }
            }
        }
    }

    pub(super) fn bind_bodies(
        &mut self,
        app: &App,
        model: &Model,
        class: &mut LibraryClass,
        table: &Table,
        flat: bool,
        eligible: &[(&Model, &Table, bool)],
        models: &mut Vec<ClassId>,
    ) -> bool {
        let mut scopes = HashSet::default();
        for scope in model.scopes() {
            if !self.candidates.contains(&scope.body.span)
                || scope.params.len() > 1
                || scope
                    .params
                    .iter()
                    .any(|p| p.keyword || p.rest || p.default.is_some())
                || class
                    .methods()
                    .any(|m| m.receiver == MethodReceiver::Class && m.name == scope.name)
                || model.scopes().filter(|s| s.name == scope.name).count() != 1
            {
                continue;
            }
            let Ok(mut prepared) = API.lower_scope(app, model, scope) else {
                continue;
            };
            let mut read = Read::new(model, table, flat, &scopes, false);
            if read.validate(&mut prepared.body).is_none()
                || !read.sites.is_disjoint(&self.ambiguous)
                || read.inferred.len() != scope.params.len()
                || !read
                    .inferred
                    .iter()
                    .zip(&scope.params)
                    .all(|((n, t), p)| *n == p.name && *t == Ty::Str)
            {
                continue;
            }
            let Some(result) = prepared.body.ty.clone() else {
                continue;
            };
            class.add_method(MethodDef {
                visibility: MethodVisibility::Public,
                unsupported_formals: None,
                has_anonymous_block: false,
                name_span: scope.body.span,
                name: scope.name.clone(),
                receiver: MethodReceiver::Class,
                params: prepared.params,
                body: prepared.body,
                signature: Some(fn_sig(read.inferred, result)),
                effects: Default::default(),
                enclosing_class: Some(model.name.0.clone()),
                kind: AccessorKind::Method,
                is_async: false,
                mutates_self: false,
                block_param: None,
            });
            self.bound.extend(read.sites);
            scopes.insert(scope.name.clone());
            self.bound.insert(scope.body.span);
        }
        let mut used = !scopes.is_empty();
        let occupied: HashSet<_> = class.methods().map(|m| m.name.clone()).collect();
        for method in class.methods_mut() {
            if method.name_span.is_synthetic() {
                continue;
            }
            let Some(source) = model.methods().find(|m| {
                m.name_span == method.name_span
                    && m.name == method.name
                    && m.receiver == method.receiver
            }) else {
                continue;
            };
            if self.dynamic_projection(source, model) {
                continue;
            }
            // The public binder accepts only known scalar SQL values. The
            // application boundary can also supply a checked parameter,
            // validated by where_values before any SQL is assembled.
            let mut input = source.clone();
            let mut checked = HashSet::default();
            scalar_parameters(
                &mut input.body,
                &source.params.iter().map(|p| p.name.clone()).collect(),
                &mut checked,
            );
            let Ok(mut candidate) = API.lower_method(app, &model.name, &input) else {
                continue;
            };
            let mut read = Read::new(
                model,
                table,
                flat,
                &scopes,
                method.receiver == MethodReceiver::Instance,
            );
            // The optimizer may already have consumed every diagnostic.
            // Still bind a validated model lookup when the user explicitly
            // requested the shared provider. Keep other ordinary folds.
            let lookup = matches!(&*candidate.body.node, N::Send {method, ..}
                if matches!(method.as_str(), "first" | "find_by"));
            read.app = Some(app);
            read.checked = checked;
            let projection = if matches!(&*candidate.body.node, N::Seq{exprs} if matches!(exprs.first().map(|e|&*e.node),
                Some(N::Assign{value,..}) if matches!(&*value.node,N::Send{method,..} if method.as_str()=="select")))
            {
                let Some(inner) = read.subquery(app, &mut candidate.body, eligible) else {
                    continue;
                };
                Some(inner)
            } else {
                if read.body(&mut candidate.body).is_none() {
                    continue;
                }
                None
            };
            if read.sites.is_empty()
                || !read.sites.is_disjoint(&self.ambiguous)
                || (!lookup && !self.needs_binding(&read.sites))
                || (read.transaction && occupied.iter().any(|m| m.as_str() == "transaction"))
                || read.paths.iter().any(|(name, _)| occupied.contains(name))
            {
                continue;
            }
            if !read.inferred.is_empty()
                || projection.is_some()
                || !read.paths.is_empty()
                || read.write
            {
                let Some(ret) = candidate.body.ty.clone() else {
                    continue;
                };
                let params = method
                    .params
                    .iter()
                    .map(|p| {
                        if p.keyword || p.rest || p.default.is_some() || p.forwarding {
                            return None;
                        }
                        read.inferred
                            .iter()
                            .find(|(name, _)| name == &p.name)
                            .cloned()
                    })
                    .collect::<Option<Vec<_>>>();
                let Some(params) = params.filter(|p| p.len() == read.inferred.len()) else {
                    continue;
                };
                // Ordinary model lowering backfills scalar returns with
                // untyped parameters. Reuse an exact signature, never replace
                // a declared parameter type or change a result to fit a call.
                if let Some(sig) = &method.signature {
                    let Ty::Fn(sig) = sig else { continue };
                    if sig.block.is_some()
                        || *sig.ret != ret
                        || sig.params.len() != params.len()
                        || !sig.params.iter().zip(&params).all(|(p, (name, ty))| {
                            p.kind == crate::ParamKind::Required && p.name == *name && *p.ty == *ty
                        })
                    {
                        continue;
                    }
                } else {
                    method.signature = Some(fn_sig(params, ret));
                }
            }
            if let Some(inner) = projection {
                if !models.contains(&inner) {
                    models.push(inner);
                }
            }
            if read.transaction {
                self.transactions.insert(model.name.clone());
            }
            self.writes |= read.write;
            self.association_sites
                .extend(read.associated.into_iter().map(|s| (s, model.name.clone())));
            for (method, path) in read.paths {
                let forward = (model.name.clone(), method);
                if !self.join_methods.contains(&forward) {
                    self.join_methods.push(forward);
                }
                let entry = (model.name.clone(), path);
                if !self.joins.contains(&entry) {
                    self.joins.push(entry);
                }
            }
            method.body = candidate.body;
            self.bound.extend(read.sites);
            self.inputs.extend(read.inputs);
            used = true;
        }
        if used {
            self.linked.insert(model.name.clone(), (flat, scopes));
        }
        used
    }

    // Replace only the matching dynamic receiver error, never an unrelated
    // diagnostic in the same file. A projection parameter has no static row type.
    fn dynamic_projection(&mut self, source: &MethodDef, model: &Model) -> bool {
        let N::Send {
            recv: Some(rows),
            method,
            args,
            block: None,
            ..
        } = &*source.body.node
        else {
            return false;
        };
        if method.as_str() != "pluck" || !self.candidates.contains(&rows.span)
            || !matches!(&rows.ty,Some(Ty::Relation{of}) if *of==model.name)
            || !args.iter().any(|arg| matches!(&*arg.node,N::Var{name,..} if source.params.iter().any(|p| p.name==*name))) {return false;}
        let error = Diagnostic::unsupported(
            rows.span,
            Some(self.target.clone()),
            "dynamic_pluck",
            "cannot infer the result type of pluck from a runtime column. Use literal column names or branch into calls with fixed projections.",
        );
        self.rejected.push(error);
        true
    }
}

impl<'a> Read<'a> {
    pub(super) fn new(
        model: &'a Model,
        table: &'a Table,
        flat: bool,
        scopes: &'a HashSet<Symbol>,
        instance: bool,
    ) -> Self {
        Self {
            app: None,
            paths: vec![],
            associated: vec![],
            model,
            table,
            flat,
            scopes,
            instance,
            controller: false,
            helpers: Default::default(),
            field: None,
            handoff: None,
            lazy_tail: false,
            used_helper: false,
            preloading: false,
            inferred: vec![],
            locals: Default::default(),
            projected: None,
            write: false,
            transaction: false,
            counts: Default::default(),
            checked: Default::default(),
            sites: Default::default(),
            dynamic: Default::default(),
            request_vars: Default::default(),
            inputs: Default::default(),
        }
    }

    // A selected relation is an operand only, never a request to
    // hydrate a partial model. Bind both models as a single operation.
    fn subquery(
        &mut self,
        app: &App,
        body: &mut Expr,
        eligible: &[(&Model, &Table, bool)],
    ) -> Option<ClassId> {
        let N::Seq { exprs } = &mut *body.node else {
            return None;
        };
        let [stmt, terminal] = exprs.as_mut_slice() else {
            return None;
        };
        let N::Assign {
            target: LValue::Var { name, .. },
            value,
        } = &mut *stmt.node
        else {
            return None;
        };
        let Ty::Class { id, args } = value.ty.as_ref()? else {
            return None;
        };
        if id.0.as_str() != "ActiveRecord::Relation" {
            return None;
        }
        let [Ty::Class { id, .. }] = args.as_slice() else {
            return None;
        };
        let &(model, table, true) = eligible.iter().find(|(m, _, _)| m.name == *id)? else {
            return None;
        };
        let N::Send {
            recv: Some(base),
            method,
            args,
            block: None,
            ..
        } = &mut *value.node
        else {
            return None;
        };
        if method.as_str() != "select"
            || !matches!(&*terminal.node,N::Send{method,..} if method.as_str()=="pluck")
        {
            return None;
        }
        let [arg] = args.as_mut_slice() else {
            return None;
        };
        let N::Lit {
            value: Literal::Sym { value: column },
        } = &*arg.node
        else {
            return None;
        };
        if !super::super::relation_api::integer_column(app, &model.name, arg)
            || !table
                .columns
                .iter()
                .any(|c| c.name == *column && !c.array && c.in_database.is_none())
        {
            return None;
        }
        let scopes = HashSet::default();
        let mut inner = Read::new(model, table, true, &scopes, false);
        inner.root(base)?;
        if inner.inferred.iter().any(|(arg, _)| arg == name) {
            return None;
        }
        self.sites.extend(inner.sites);
        self.inputs.extend(inner.inputs);
        self.sites.insert(value.span);
        self.inferred.extend(inner.inferred);
        *arg = super::super::typing::lit_str(column.to_string());
        stmt.ty = Some(operand_ty());
        value.ty = Some(operand_ty());
        self.projected = Some(name.clone());
        self.terminal(terminal)?;
        self.projected.is_none().then(|| model.name.clone())
    }

    // Only a discarded, parameterless transaction over direct writes on one
    // model. Normal Ruby values, including false, never signal a rollback.
    fn write_transaction(&mut self, stmt: &mut Expr) -> Option<()> {
        if self.controller || self.transaction {
            return None;
        }
        let tx = API.write_transaction(self.app?, &self.model.name, stmt)?;
        let mut exprs = tx.writes.to_vec();
        let rollback = tx.rollback;
        for write in &mut exprs {
            self.terminal(write)?;
        }
        let N::Send {
            block: Some(block), ..
        } = &mut *stmt.node
        else {
            return None;
        };
        let N::Lambda { body, .. } = &mut *block.node else {
            return None;
        };
        let decision = if rollback { "rollback" } else { "commit" };
        let ty = Ty::Class {
            id: ClassId("ActiveRecord::TransactionOutcome".into()),
            args: Default::default(),
        };
        let result = Expr::new(
            stmt.span,
            N::Send {
                recv: Some(Expr::new(
                    stmt.span,
                    N::Const {
                        path: vec!["ActiveRecord".into(), "TransactionOutcome".into()],
                    },
                )),
                method: decision.into(),
                args: vec![],
                block: None,
                parenthesized: true,
            },
        );
        exprs.push(super::super::typing::with_ty(result, ty.clone()));
        *body = Expr::new(body.span, N::Seq { exprs });
        body.ty = Some(ty.clone());
        block.ty = Some(fn_sig(vec![], ty));
        stmt.ty = Some(Ty::Nil);
        self.transaction = true;
        Some(())
    }

    fn body(&mut self, body: &mut Expr) -> Option<()> {
        let terminal = if let N::Seq { exprs } = &mut *body.node {
            let (tail, prefix) = exprs.split_last_mut()?;
            for stmt in prefix {
                match &mut *stmt.node {
                    N::Assign {
                        target: LValue::Var { name, .. },
                        value,
                    } if self.controller && params_read(value) => {
                        if self.locals.contains(name) || !self.request_vars.insert(name.clone()) {
                            return None;
                        }
                        continue;
                    }
                    N::Assign {
                        target: LValue::Ivar { .. },
                        value,
                    } if self.controller && matches!(&*value.node, N::Lit { .. }) => {
                        continue;
                    }
                    N::If {
                        cond,
                        then_branch,
                        else_branch,
                    } if matches!(
                        &*else_branch.node,
                        N::Lit {
                            value: Literal::Nil
                        }
                    ) =>
                    {
                        self.guard(cond)?;
                        self.assignment(then_branch, true)?;
                    }
                    N::If {
                        cond,
                        then_branch,
                        else_branch,
                    } if matches!(
                        &*then_branch.node,
                        N::Lit {
                            value: Literal::Nil
                        }
                    ) =>
                    {
                        let N::Send {
                            recv: Some(r),
                            method,
                            args,
                            block: None,
                            ..
                        } = &mut *cond.node
                        else {
                            return None;
                        };
                        if method.as_str() != "nil?" || !args.is_empty() {
                            return None;
                        }
                        self.guard(r)?;
                        self.assignment(else_branch, true)?;
                    }
                    N::Assign {
                        target: LValue::Var { name, .. },
                        value,
                    } if matches!(&*value.node,N::Send{method,..} if matches!(method.as_str(),"count"|"update_all"|"delete_all")) =>
                    {
                        if self.locals.contains(name) || !self.counts.insert(name.clone()) {
                            return None;
                        }
                        self.terminal(value)?;
                    }
                    N::Send { method, .. } if method.as_str() == "transaction" => {
                        self.write_transaction(stmt)?
                    }
                    _ => self.assignment(stmt, false)?,
                }
            }
            tail
        } else {
            &mut *body
        };
        let terminal = if self.controller {
            let N::Assign {
                target: LValue::Ivar { .. },
                value,
            } = &mut *terminal.node
            else {
                return None;
            };
            value
        } else {
            terminal
        };
        if let N::Array { elements, .. } = &mut *terminal.node {
            // A write result is represented by a tuple. The empty Ruby
            // array is a vector, not the unit value emitted for Tuple[].
            if self.write && elements.is_empty() {
                return None;
            }
            for item in elements.iter_mut() {
                // A count can share an array with nullable extrema. Mark both
                // forms so the provider can lift the integer into the element type.
                if matches!(&*item.node,N::Var{name,..} if self.counts.contains(name)) {
                    self.inputs.insert(item.span);
                    item.ty = Some(Ty::Int);
                    continue;
                }
                if !matches!(&*item.node,N::Send{method,..} if matches!(method.as_str(), "count"|"pluck"|"sum_integer"|"minimum"|"maximum"))
                {
                    return None;
                }
                self.terminal(item)?;
                if item.ty == Some(Ty::Int) {
                    self.inputs.insert(item.span);
                }
            }
            if self.write {
                let t = Ty::Tuple {
                    elems: elements
                        .iter()
                        .map(|e| e.ty.clone())
                        .collect::<Option<Vec<_>>>()?
                        .into(),
                };
                terminal.ty = Some(t.clone());
                body.ty = Some(t);
            }
            return Some(());
        }
        if self.lazy_tail && is_relation(&terminal.ty, self.model) {
            return self.root(terminal);
        }
        self.terminal(terminal)?;
        if self.write {
            body.ty = terminal.ty.clone();
        }
        Some(())
    }

    pub(super) fn terminal(&mut self, terminal: &mut Expr) -> Option<()> {
        let N::Send {
            recv: Some(rows),
            method,
            args,
            block: None,
            ..
        } = &mut *terminal.node
        else {
            return None;
        };
        if matches!(method.as_str(), "update_all" | "delete_all") {
            if !self.flat
                || self.controller
                || self
                    .table
                    .columns
                    .iter()
                    .any(|c| c.name.as_str() == "lock_version")
            {
                return None;
            }
            // A cursor on the whole model cannot page an already windowed,
            // grouped, joined or scoped query. Admit only direct flat filters.
            let scope = if matches!(&*rows.node,N::Send{method,..} if method.as_str()=="in_batches")
            {
                self.sites.insert(rows.span);
                let N::Send {
                    recv: Some(base),
                    args,
                    block: None,
                    ..
                } = &mut *rows.node
                else {
                    return None;
                };
                if !matches!(args.as_slice(), [n] if matches!(&*n.node,N::Lit{value:Literal::Int{value}} if *value>0))
                {
                    return None;
                }
                base
            } else {
                rows
            };
            let mut cursor = &*scope;
            while let N::Send {
                recv: Some(r),
                method,
                block: None,
                ..
            } = &*cursor.node
            {
                if !matches!(method.as_str(), "where" | "where_not") {
                    return None;
                }
                cursor = r;
            }
            if !matches!(&*scope.node, N::Send { .. })
                || !matches!(&*cursor.node,N::Const{path} if *path==self.model.name.const_path())
            {
                return None;
            }
            self.root(scope)?;
            self.write = true;
            terminal.ty = Some(Ty::Int);
            return Some(());
        }
        if matches!(method.as_str(), "sum_integer" | "minimum" | "maximum") {
            let [arg] = args.as_mut_slice() else {
                return None;
            };
            let N::Lit {
                value: Literal::Sym { value },
            } = &*arg.node
            else {
                return None;
            };
            let column = self.table.columns.iter().find(|c| c.name == *value)?;
            if !self.flat
                || column.array
                || column.in_database.is_some()
                || !matches!(column.col_type, ColumnType::Integer | ColumnType::BigInt)
                || !value
                    .as_str()
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
                || matches!(&*rows.node, N::Const { .. })
            {
                return None;
            }
            *arg = super::super::typing::lit_str(value.to_string());
            self.inputs.insert(terminal.span);
            return self.root(rows);
        }
        if method.as_str() == "ids" && args.is_empty() {
            self.root(rows)?;
            return (!self.paths.is_empty()).then_some(());
        }
        if method.as_str() == "pluck" {
            let width = args.len();
            if !(1..=3).contains(&width) || !self.flat {
                return None;
            }
            for arg in args {
                let name = match &*arg.node {
                    N::Lit {
                        value: Literal::Sym { value },
                    } => value.to_string(),
                    N::Lit {
                        value: Literal::Str { value },
                    } => value.clone(),
                    _ => return None,
                };
                if width > 1 && !self.write && !name.contains('.') {
                    return None;
                }
                let column = self.column_on(Some(rows), &name)?;
                if column.array
                    || column.in_database.is_some()
                    || !matches!(
                        column.col_type,
                        ColumnType::Integer
                            | ColumnType::BigInt
                            | ColumnType::String { .. }
                            | ColumnType::Text
                            | ColumnType::Boolean
                    )
                {
                    return None;
                }
                *arg = super::super::typing::lit_str(name);
            }
            if width > 1 {
                *method = format!("pluck{width}").into();
            }
            return self.root(rows);
        }
        if method.as_str() == "find_by"
            && matches!(&*rows.node,N::Const{path} if *path==self.model.name.const_path())
        {
            if self
                .model
                .methods()
                .any(|m| m.receiver == MethodReceiver::Class && m.name.as_str() == "find_by")
            {
                return None;
            }
            let result = terminal.ty.clone();
            *method = "where".into();
            let row = Ty::Class {
                id: self.model.name.clone(),
                args: Default::default(),
            };
            terminal.ty = Some(Ty::Class {
                id: ClassId("ActiveRecord::Relation".into()),
                args: vec![row].into(),
            });
            self.root(terminal)?;
            let inner = terminal.clone();
            *terminal.node = N::Send {
                recv: Some(inner),
                method: "take".into(),
                args: vec![],
                block: None,
                parenthesized: true,
            };
            terminal.ty = result;
            return Some(());
        }
        if !matches!(
            method.as_str(),
            "first" | "to_a" | "last" | "take" | "second" | "count" | "exists?"
        ) || !args.is_empty()
        {
            return None;
        }
        self.root(rows)
    }

    fn assignment(&mut self, stmt: &mut Expr, conditional: bool) -> Option<()> {
        let N::Assign {
            target: LValue::Var { name, .. },
            value,
        } = &mut *stmt.node
        else {
            return None;
        };
        if self.counts.contains(name)
            || self.request_vars.contains(name)
            || (conditional && !self.locals.contains(name))
        {
            return None;
        }
        self.root(value)?;
        self.locals.insert(name.clone());
        Some(())
    }

    pub(super) fn root(&mut self, e: &mut Expr) -> Option<()> {
        self.validate(e)?;
        if matches!(&*e.node, N::Send { .. }) {
            self.sites.insert(e.span);
        }
        Some(())
    }
}

fn params_read(e: &Expr) -> bool {
    matches!(&*e.node,N::Send {recv:Some(r),method,args,block:None,..}
        if method.as_str()=="[]" && matches!(args.as_slice(),[k] if matches!(&*k.node,N::Lit{value:Literal::Str{..}|Literal::Sym{..}}))
        && matches!(&*r.node,N::Send{recv:None,method,args,block:None,..} if method.as_str()=="params" && args.is_empty()))
}

impl Read<'_> {
    fn guard(&mut self, cond: &mut Expr) -> Option<()> {
        let input = match &mut *cond.node {
            N::Var { .. } => cond,
            N::Send {
                recv: Some(r),
                method,
                args,
                block: None,
                ..
            } if method.as_str() == "present?"
                && args.len() == 1
                && matches!(&*r.node,N::Const{path} if matches!(path.as_slice(),[id] if id.as_str()=="ActiveSupport")) =>
            {
                *r.node = N::Const {
                    path: vec!["ActiveRecord".into(), "QueryParameter".into()],
                };
                &mut args[0]
            }
            _ => return None,
        };
        if let N::Var { name, .. } = &*input.node {
            if self.locals.contains(name) {
                return None;
            }
            if self.controller {
                if !self.request_vars.contains(name) {
                    return None;
                }
            } else {
                if !matches!(input.ty, Some(Ty::Untyped | Ty::Var { .. })) {
                    return None;
                }
                match self.inferred.iter().find(|(k, _)| k == name) {
                    None => self.inferred.push((name.clone(), Ty::Untyped)),
                    Some((_, Ty::Untyped)) => (),
                    Some(_) => return None,
                }
            }
            self.dynamic.insert(name.clone());
        } else if !self.controller || !params_read(input) {
            return None;
        }
        self.inputs.insert(input.span);
        input.ty = Some(Ty::Untyped);
        Some(())
    }

    pub(super) fn conversion(&mut self, value: &mut Expr, expected: &Ty) -> Option<()> {
        let N::Send {
            recv: Some(r),
            method,
            args,
            block: None,
            ..
        } = &mut *value.node
        else {
            return None;
        };
        if !args.is_empty()
            || !matches!(
                (method.as_str(), expected),
                ("to_i", Ty::Int) | ("to_s", Ty::Str)
            )
        {
            return None;
        }
        if let N::Var { name, .. } = &*r.node {
            if !matches!(r.ty, Some(Ty::Untyped | Ty::Var { .. })) {
                return None;
            }
            match self.inferred.iter().find(|(k, _)| k == name) {
                Some((_, Ty::Untyped)) => (),
                Some(_) => return None,
                None => self.inferred.push((name.clone(), Ty::Untyped)),
            }
        } else if !self.controller || !params_read(r) {
            return None;
        }
        self.inputs.insert(value.span);
        r.ty = Some(Ty::Untyped);
        Some(())
    }
}

impl RelationCalls {
    pub(crate) fn bind_controllers(&mut self, app: &App, classes: &mut [LibraryClass]) {
        if self.linked.is_empty() {
            return;
        }
        for ctrl in &app.controllers {
            let Some(class) = classes.iter_mut().find(|c| c.name == ctrl.name) else {
                continue;
            };
            for action in ctrl.actions() {
                let Some(method) = class.methods_mut().find(|m| m.name == action.name) else {
                    continue;
                };
                for model in &app.models {
                    let Some((flat, scopes)) = self.linked.get(&model.name) else {
                        continue;
                    };
                    let Some(table) = app.schema.tables.get(&model.table.0) else {
                        continue;
                    };
                    let Ok(mut body) = API.lower_action(app, &action.body) else {
                        continue;
                    };
                    let mut read = Read::new(model, table, *flat, scopes, false);
                    read.controller = true;
                    if read.body(&mut body).is_none() || !self.needs_binding(&read.sites) {
                        continue;
                    }
                    if install(&body, &mut method.body).is_some() {
                        self.bound.extend(read.sites);
                        self.inputs.extend(read.inputs);
                        break;
                    }
                }
            }
        }
    }
}

// Keep controller setup, parameter access and rendering from normal lowering.
fn install(src: &Expr, dst: &mut Expr) -> Option<()> {
    let (N::Seq { exprs: from }, N::Seq { exprs: to }) = (&*src.node, &mut *dst.node) else {
        return None;
    };
    let mut next = to.clone();
    for stmt in from {
        if matches!(&*stmt.node,N::Assign{value,..} if matches!(&*value.node,N::Lit{..})) {
            continue;
        }
        let slot = next.iter_mut().find(|e| {
            e.span == stmt.span
                && std::mem::discriminant(&*e.node) == std::mem::discriminant(&*stmt.node)
        })?;
        let mut replacement = stmt.clone();
        reuse_params(&mut replacement, slot)?;
        if matches!(&*stmt.node,N::Assign{value,..} if params_read(value)) {
            replacement.ty = Some(Ty::Untyped);
        }
        *slot = replacement;
    }
    *to = next;
    Some(())
}
fn reuse_params(e: &mut Expr, lowered: &Expr) -> Option<()> {
    fn find<'a>(e: &'a Expr, span: Span) -> Option<&'a Expr> {
        if e.span == span && matches!(&*e.node,N::Send{method,..} if method.as_str()=="[]") {
            return Some(e);
        }
        let mut found = None;
        e.node.for_each_child(&mut |c| {
            if found.is_none() {
                found = find(c, span)
            }
        });
        found
    }
    if params_read(e) {
        *e = find(lowered, e.span)?.clone();
        e.ty = Some(Ty::Untyped);
        return Some(());
    }
    let mut result = Some(());
    e.node.for_each_child_mut(&mut |c| {
        if result.is_some() {
            result = reuse_params(c, lowered)
        }
    });
    result
}

fn scalar_parameters(e: &mut Expr, params: &HashSet<Symbol>, checked: &mut HashSet<Span>) {
    if let N::Send {
        method,
        args,
        block: None,
        ..
    } = &mut *e.node
        && matches!(method.as_str(), "where" | "having")
        && let [sql, binds @ ..] = args.as_mut_slice()
        && matches!(
            &*sql.node,
            N::Lit {
                value: Literal::Str { .. }
            }
        )
    {
        for bind in binds {
            if matches!(bind.ty, Some(Ty::Untyped | Ty::Var { .. }))
                && matches!(&*bind.node,N::Var{name,..} if params.contains(name))
            {
                checked.insert(bind.span);
                bind.ty = Some(Ty::Union {
                    variants: vec![Ty::Int, Ty::Str].into(),
                });
            }
        }
    }
    e.node
        .for_each_child_mut(&mut |c| scalar_parameters(c, params, checked));
}
