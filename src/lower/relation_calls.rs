//! Bind validated calls to the typed Relation API after model lowering.
//! Keep relations lazy across helper calls and leave unmatched sites in
//! the diagnostics ledger.
use crate::{
    App, Ty,
    det::HashSet,
    diagnostic::{Diagnostic, DiagnosticKind},
    dialect::{LibraryClass, Model, ModelBodyItem},
    expr::{Expr, ExprNode as N, Literal},
    ident::{ClassId, Symbol},
    schema::{ColumnType, Table},
    span::Span,
};

mod associations;
mod bodies;
mod readers;
pub(crate) use associations::inverse;
fn is_relation(ty: &Option<Ty>, model: &Model) -> bool {
    matches!(ty,Some(Ty::Class{id,args}) if id.0.as_str()=="ActiveRecord::Relation" && matches!(args.as_slice(),[Ty::Class{id,..}] if id==&model.name))
}
use super::relation_api::RelationApi;
static API: std::sync::LazyLock<RelationApi> = std::sync::LazyLock::new(|| {
    RelationApi::parse(super::shared_relation::CONTRACT).expect("checked read contract")
});

fn dynamic_read(d: &Diagnostic) -> bool {
    matches!(&d.kind, DiagnosticKind::LowerResidue { pass, construct, .. }
        if pass.as_str() == "relation_residue" && construct.as_str() == "dynamic_relation")
}

/// Keep normal SQL lowering and diagnostics for every site the runtime
/// cannot handle. Never generalize a successful binding to a whole model.
pub(crate) struct RelationCalls {
    target: Symbol,
    pub(crate) writes: bool,
    pub(crate) transactions: HashSet<ClassId>,
    association_sites: HashSet<(Span, ClassId)>,
    pub(crate) creates: Vec<(ClassId, Symbol)>,
    pub(crate) preloads: Vec<(ClassId, Symbol)>,
    pub(crate) joins: Vec<(ClassId, Symbol)>,
    pub(crate) join_methods: Vec<(ClassId, Symbol)>,
    pub(crate) filters: HashSet<ClassId>,
    pub(crate) instances: HashSet<Span>,
    pub(crate) fluent: HashSet<Span>,
    candidates: HashSet<Span>,
    ambiguous: HashSet<Span>,
    linked: crate::det::HashMap<ClassId, (bool, HashSet<Symbol>)>,
    pub(crate) inputs: HashSet<Span>,
    bound: HashSet<Span>,
    rejected: Vec<Diagnostic>,
}

impl RelationCalls {
    pub(crate) fn new(diagnostics: &[Diagnostic], target: Symbol) -> Self {
        // A concern can copy one call into multiple owners. The residue
        // ledger records a span per copy but no owner. Only bind sites
        // where we can identify the exact diagnostic to retire.
        let mut candidates = HashSet::default();
        let mut shared = HashSet::default();
        for d in diagnostics.iter().filter(|d| dynamic_read(d)) {
            if !candidates.insert(d.span) {
                shared.insert(d.span);
            }
        }
        candidates.retain(|span| !shared.contains(span));
        Self {
            target,
            writes: false,
            transactions: Default::default(),
            filters: Default::default(),
            instances: Default::default(),
            fluent: Default::default(),
            candidates,
            ambiguous: shared,
            linked: Default::default(),
            inputs: Default::default(),
            association_sites: Default::default(),
            creates: vec![],
            preloads: vec![],
            joins: vec![],
            join_methods: vec![],
            bound: HashSet::default(),
            rejected: vec![],
        }
    }

    // With optimization on, the initial assignment may already have been
    // folded to SQL. Rebind the complete validated method only when some
    // call still needs the provider, and no diagnostic has multiple owners.
    fn needs_binding(&self, sites: &HashSet<Span>) -> bool {
        !sites.is_disjoint(&self.candidates) && sites.is_disjoint(&self.ambiguous)
    }

    pub(crate) fn retain_unbound(&self, diagnostics: &mut Vec<Diagnostic>) {
        diagnostics.retain(|d| !matches!(&d.kind,DiagnosticKind::SendDispatchFailed{method,recv_ty:Ty::Relation{of}} if method.as_str()=="associated" && self.association_sites.contains(&(d.span,of.clone()))));
        diagnostics.retain(|d| !dynamic_read(d) || !self.bound.contains(&d.span));
        for precise in &self.rejected {
            if let Some(rejection) = diagnostics
                .iter_mut()
                .find(|d| dynamic_read(d) && d.span == precise.span)
            {
                *rejection = precise.clone();
            }
        }
    }

    pub(crate) fn bind(&mut self, app: &App, classes: &mut Vec<LibraryClass>) -> Vec<ClassId> {
        let mut models = Vec::new();
        let mut eligible = Vec::new();
        for class in classes.iter_mut() {
            let Some(model) = app.models.iter().find(|m| m.name == class.name) else {
                continue;
            };
            let name = model.name.0.as_str();
            let plain = model.parent.as_ref().is_some_and(|p| {
                matches!(p.0.as_str(), "ApplicationRecord" | "ActiveRecord::Base")
            });
            let Some(table) = app.schema.tables.get(&model.table.0) else {
                continue;
            };
            let keyed = !table.known_keyless
                && table.primary_key_columns.len() <= 1
                && table.columns.iter().any(|c| {
                    c.primary_key
                        && c.name.as_str() == "id"
                        && matches!(c.col_type, ColumnType::Integer | ColumnType::BigInt)
                })
                && !table.columns.iter().any(|c| c.name.as_str() == "type");
            let parent = app
                .models
                .iter()
                .find(|m| Some(&m.name) == model.parent.as_ref());
            let is_abstract = super::model_to_library::markers::is_abstract_class;
            if !plain
                || is_abstract(model)
                || parent.is_some_and(|p| {
                    !is_abstract(p)
                        || p.parent
                            .as_ref()
                            .is_none_or(|base| base.0.as_str() != "ActiveRecord::Base")
                        || super::default_scope::declarations(p).next().is_some()
                        || p.methods().any(conflicts_with_binding)
                })
                || !keyed
                || name.contains("::")
                || !model.sti_subclass_names.is_empty()
                || model
                    .primary_key
                    .as_ref()
                    .is_some_and(|k| k.as_str() != "id")
                || super::default_scope::declarations(model).next().is_some()
                || class.methods().any(conflicts_with_binding)
                || model.scopes().any(|scope| reserved_entry_point(scope.name.as_str()))
            {
                continue;
            }
            let flat = plain_columns(model) && parent.is_none_or(plain_columns);
            eligible.push((model, table, flat));
        }
        for class in classes.iter_mut() {
            let Some(&(model, table, flat)) =
                eligible.iter().find(|(m, _, _)| m.name == class.name)
            else {
                continue;
            };
            if self.bind_bodies(app, model, class, table, flat, &eligible, &mut models)
                && !models.contains(&model.name)
            {
                models.push(model.name.clone());
            }
        }
        for &(model, table, flat) in &eligible {
            if self.bind_helpers(app, classes, model, table, flat) && !models.contains(&model.name)
            {
                models.push(model.name.clone());
            }
        }
        self.bind_row_groups(app, classes, &eligible, &mut models);
        associations::bind(self, app, classes, &eligible, &mut models);
        readers::bind(app, classes, &eligible, &mut models, &self.joins);
        models
    }
}

fn conflicts_with_binding(method: &crate::dialect::MethodDef) -> bool {
    reserved_entry_point(method.name.as_str())
}

// The model and the provider share an inherent method namespace, including
// instance methods and attribute readers. Check scopes before adding them.
fn reserved_entry_point(name: &str) -> bool {
    matches!(
        name,
        "none"
            | "order_column"
            | "reorder_column"
            | "where_from"
            | "_relation_path"
            | "_load_path"
            | "where"
            | "where_subquery"
            | "where_not_subquery"
            | "order_key"
            | "group_column"
            | "having_values"
            | "having_sql"
            | "where_values"
            | "where_sql"
            | "where_not"
            | "_shared_relation"
    )
}

// These declarations can change how a column name or value is interpreted.
fn plain_columns(model: &Model) -> bool {
    model.enums.is_empty() && !model.body.iter().any(|item| matches!(item,
        ModelBodyItem::Unknown { expr, .. } if matches!(&*expr.node, N::Send { method, .. }
            if matches!(method.as_str(), "serialize" | "store" | "encrypts" | "alias_attribute" | "attribute"))))
}

struct Read<'a> {
    app: Option<&'a App>,
    associated: Vec<Span>,
    paths: Vec<(Symbol, Symbol)>,
    model: &'a Model,
    table: &'a Table,
    flat: bool,
    inferred: Vec<(Symbol, Ty)>,
    scopes: &'a HashSet<Symbol>,
    locals: HashSet<Symbol>,
    projected: Option<Symbol>,
    write: bool,
    transaction: bool,
    counts: HashSet<Symbol>,
    checked: HashSet<Span>,
    dynamic: HashSet<Symbol>,
    request_vars: HashSet<Symbol>,
    inputs: HashSet<Span>,
    sites: HashSet<Span>,
    instance: bool,
    controller: bool,
    helpers: crate::det::HashMap<Symbol, Vec<Ty>>,
    field: Option<Symbol>,
    handoff: Option<Span>,
    lazy_tail: bool,
    used_helper: bool,
    preloading: bool,
}

impl<'a> Read<'a> {
    fn validate(&mut self, e: &mut Expr) -> Option<()> {
        if self.handoff == Some(e.span) && is_relation(&e.ty, self.model) {
            return Some(());
        }
        if let N::Ivar { name } = &*e.node {
            return (self.field.as_ref() == Some(name) && is_relation(&e.ty, self.model))
                .then_some(());
        }
        if let N::Send {
            recv,
            method,
            args,
            block: None,
            ..
        } = &mut *e.node
            && recv.as_ref().is_none_or(|r| matches!(&*r.node, N::SelfRef))
            && let Some(params) = self.helpers.get(method).cloned()
        {
            if !is_relation(&e.ty, self.model) || params.len() != args.len() {
                return None;
            }
            self.used_helper = true;
            if recv.is_none() {
                *recv = Some(super::typing::with_ty(
                    Expr::new(e.span, N::SelfRef),
                    Ty::Class {
                        id: self.model.name.clone(),
                        args: Default::default(),
                    },
                ));
            }
            for (p, a) in params.into_iter().zip(args) {
                self.param(a, p)?
            }
            return Some(());
        }
        if let N::Var { name, .. } = &*e.node {
            return self.locals.contains(name).then_some(());
        }
        let N::Send {
            recv: Some(base),
            method,
            args,
            block: None,
            ..
        } = &mut *e.node
        else {
            return None;
        };
        let class =
            matches!(&*base.node, N::Const { path } if *path == self.model.name.const_path());
        match (method.as_str(), args.as_mut_slice()) {
            ("preload" | "includes", [arg]) if self.locals.is_empty() && self.preloading => {
                let N::Lit {
                    value: Literal::Sym { value },
                } = &*arg.node
                else {
                    return None;
                };
                self.paths.push((method.clone(), value.clone()));
                let mut path = super::typing::lit_str(value.to_string());
                path.span = arg.span;
                if !class {
                    self.inputs.insert(arg.span);
                }
                *arg = if class {
                    path
                } else {
                    super::typing::with_ty(
                        Expr::new(
                            arg.span,
                            N::Array {
                                elements: vec![path],
                                style: Default::default(),
                            },
                        ),
                        Ty::Array {
                            elem: Ty::Str.into(),
                        },
                    )
                };
            }
            ("offset" | "limit", [n])
                if !class && matches!(&*n.node,N::Lit{value:Literal::Int{value}} if *value>=0) => {}
            ("all", []) if class => *method = "_shared_relation".into(),
            ("none", []) => {}
            (
                "joins" | "left_joins" | "left_outer_joins" | "where_associated" | "where_missing",
                [arg],
            ) if class => {
                let N::Lit {
                    value: Literal::Sym { value },
                } = &*arg.node
                else {
                    return None;
                };
                let edges =
                    super::relation_api::join_path(self.app?, &self.model.name, value.as_str())?;
                if !self.flat
                    || edges.iter().any(|e| {
                        !plain_columns(e.target)
                            || !e.target.sti_subclass_names.is_empty()
                            || super::default_scope::declarations(e.target)
                                .next()
                                .is_some()
                    })
                {
                    return None;
                }
                if method.as_str() == "where_associated" {
                    self.associated.push(e.span);
                }
                self.paths.push((method.clone(), value.clone()));
                *arg = super::typing::lit_str(value.to_string());
            }
            // Both sides are independent relation roots. Validate and retain
            // the right-hand site for the same all-or-nothing binding.
            ("or", [other]) if !class => self.root(other)?,
            ("group", [arg]) => {
                let N::Lit {
                    value: Literal::Sym { value },
                } = &*arg.node
                else {
                    return None;
                };
                if !self.flat
                    || !self
                        .table
                        .columns
                        .iter()
                        .any(|c| c.name == *value && !c.array)
                    || !value
                        .as_str()
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    return None;
                }
                *arg = super::typing::lit_str(value.to_string());
                *method = "group_column".into();
            }
            ("distinct", []) if !class => {}
            ("order" | "reorder", terms) => {
                let mut next = if method.as_str() == "reorder" {
                    "reorder_column"
                } else {
                    "order_column"
                };
                if !class {
                    self.validate(base)?;
                }
                let mut rows = base.clone();
                for term in terms {
                    let keys = match &*term.node {
                        N::Lit {
                            value: Literal::Sym { value },
                        } => vec![(value, "ASC")],
                        N::Hash { entries, .. } => entries
                            .iter()
                            .map(|(key, dir)| {
                                let N::Lit {
                                    value: Literal::Sym { value },
                                } = &*key.node
                                else {
                                    return None;
                                };
                                let N::Lit {
                                    value: Literal::Sym { value: d },
                                } = &*dir.node
                                else {
                                    return None;
                                };
                                Some((value, d.as_str()))
                            })
                            .collect::<Option<Vec<_>>>()?,
                        _ => return None,
                    };
                    for (name, dir) in keys {
                        if !self.table.columns.iter().any(|c| c.name == *name) {
                            return None;
                        }
                        let call = N::Send {
                            recv: Some(rows),
                            method: next.into(),
                            args: vec![
                                super::typing::lit_str(name.to_string()),
                                super::typing::lit_str(dir.to_ascii_uppercase()),
                            ],
                            block: None,
                            parenthesized: true,
                        };
                        rows = Expr::new(e.span, call);
                        rows.ty = e.ty.clone();
                        next = "order_column";
                    }
                }
                *e = rows;
                return Some(());
            }
            (_, [arg])
                if class
                    && self.scopes.contains(method)
                    && self
                        .model
                        .scopes()
                        .any(|s| s.name == *method && s.params.len() == 1) =>
            {
                self.param(arg, Ty::Str)?
            }
            (_, []) if class && self.scopes.contains(method) => {}
            ("where", [condition])
                if matches!(&*condition.node,N::Hash{entries,..}
                if matches!(entries.as_slice(), [(_, value)] if matches!(&*value.node, N::Range {..}))) =>
            {
                let N::Hash { entries, .. } = &*condition.node else {
                    return None;
                };
                let (key, value) = &entries[0];
                let N::Lit {
                    value: Literal::Sym { value: column },
                } = &*key.node
                else {
                    return None;
                };
                if !self.flat
                    || !self.table.columns.iter().any(|c| {
                        c.name == *column
                            && !c.array
                            && c.integer_limit.is_none()
                            && matches!(c.col_type, ColumnType::Integer | ColumnType::BigInt)
                    })
                {
                    return None;
                }
                let N::Range {
                    begin: Some(lower),
                    end: None,
                    ..
                } = &*value.node
                else {
                    return None;
                };
                let mut lower = lower.clone();
                self.param(&mut lower, Ty::Int)?;
                *args = vec![super::typing::lit_str(column.to_string()), lower];
                *method = "where_from".into();
            }
            ("where" | "where_not", [condition])
                if self.projected.is_some()
                    && matches!(&*condition.node,N::Hash{entries,..} if matches!(entries.as_slice(), [(_, item)]
                    if matches!(&*item.node, N::Var{name,..} if Some(name)==self.projected.as_ref()))) =>
            {
                let N::Hash { entries, .. } = &*condition.node else {
                    return None;
                };
                let (key, item) = &entries[0];
                let N::Lit {
                    value: Literal::Sym { value },
                } = &*key.node
                else {
                    return None;
                };
                if !self.flat
                    || self.model.associations().any(|a| a.name() == value)
                    || !self.table.columns.iter().any(|c| {
                        c.name == *value
                            && !c.array
                            && c.integer_limit.is_none()
                            && c.in_database.is_none()
                            && matches!(c.col_type, ColumnType::Integer | ColumnType::BigInt)
                    })
                {
                    return None;
                }
                let mut operand = item.clone();
                operand.ty = Some(operand_ty());
                *args = vec![super::typing::lit_str(value.to_string()), operand];
                *method = if method.as_str() == "where" {
                    "where_subquery"
                } else {
                    "where_not_subquery"
                }
                .into();
                self.projected = None;
            }
            ("where" | "where_not", [condition]) => self.conditions_on(condition, Some(base))?,
            ("where_sql" | "having", [condition, values]) => {
                let having = method.as_str() == "having";
                if having && class {
                    return None;
                }
                let N::Lit {
                    value: Literal::Str { value },
                } = &*condition.node
                else {
                    return None;
                };
                let N::Array { elements, .. } = &mut *values.node else {
                    return None;
                };
                if (!value.is_empty() && value.trim().is_empty())
                    || value.matches('?').count() != elements.len()
                {
                    return None;
                }
                // Resolve implicit receivers for integer-only binds as well as
                // mixed ones. A bare id must keep this an instance method.
                for arg in elements.iter_mut() {
                    match &mut *arg.node {
                        N::Send { recv, method, args, block: None, .. }
                            if self.instance && method.as_str() == "id" && args.is_empty()
                                && recv.as_ref().is_none_or(|r| matches!(&*r.node, N::SelfRef))
                                && !self.model.methods().any(|m| m.name.as_str() == "id") =>
                        {
                            *recv = Some(Expr::new(arg.span, N::SelfRef));
                        }
                        N::StringInterp { parts } => {
                            for part in parts {
                                if let crate::expr::InterpPart::Expr { expr } = part {
                                    self.param(expr, Ty::Str)?;
                                }
                            }
                        }
                        N::Send { method, .. } if method.as_str() == "to_i" => {
                            self.conversion(arg, &Ty::Int)?;
                            cast_parameter(arg, "integer_bind");
                        }
                        N::Var { name, .. } if self.checked.contains(&arg.span) => {
                            if !self.inferred.iter().any(|(n, _)| n == name) {
                                self.inferred.push((name.clone(), Ty::Untyped));
                            }
                            arg.ty = Some(Ty::Untyped);
                        }
                        N::Var { .. } | N::Lit { .. } if matches!(arg.ty, Some(Ty::Int | Ty::Str)) => {}
                        _ => return None,
                    }
                }
                if elements.iter().any(|a| a.ty != Some(Ty::Int)) {
                    values.ty = Some(Ty::Array {
                        elem: Ty::Union {
                            variants: vec![Ty::Int, Ty::Str].into(),
                        }
                        .into(),
                    });
                    *method = if having {
                        "having_values"
                    } else {
                        "where_values"
                    }
                    .into();
                } else if having {
                    *method = "having_sql".into();
                }
            }
            _ => return None,
        }
        if !class {
            self.validate(base)?;
        }
        Some(())
    }

    fn param(&mut self, arg: &mut Expr, ty: Ty) -> Option<()> {
        if let N::Var { name, .. } = &*arg.node {
            if let Some((_, prior)) = self.inferred.iter().find(|(k, _)| k == name) {
                if prior != &ty {
                    return None;
                }
            } else {
                self.inferred.push((name.clone(), ty.clone()));
            }
            arg.ty = Some(ty);
            Some(())
        } else {
            (matches!(&*arg.node, N::Lit { .. }) && arg.ty.as_ref() == Some(&ty)).then_some(())
        }
    }

    fn conditions(&mut self, condition: &mut Expr) -> Option<()> {
        self.conditions_on(condition, None)
    }

    // Only the validated receiver can make a joined table available.
    fn column_on(&self, mut rows: Option<&Expr>, label: &str) -> Option<&'a crate::schema::Column> {
        let Some((table, field)) = label.split_once('.') else {
            return self.table.columns.iter().find(|c| c.name.as_str() == label);
        };
        let app = self.app?;
        while let Some(row) = rows {
            let N::Send {
                recv: Some(base),
                method,
                args,
                block: None,
                ..
            } = &*row.node
            else {
                return None;
            };
            match method.as_str() {
                "joins" | "left_joins" | "left_outer_joins" => {
                    let [arg] = args.as_slice() else { return None };
                    let N::Lit {
                        value: Literal::Sym { value },
                    } = &*arg.node
                    else {
                        return None;
                    };
                    let path =
                        super::relation_api::join_path(app, &self.model.name, value.as_str())?;
                    let target = if self.model.table.0.as_str() == table {
                        self.model
                    } else {
                        path.iter()
                            .find(|step| step.target.table.0.as_str() == table)?
                            .target
                    };
                    return app
                        .schema
                        .tables
                        .get(&target.table.0)?
                        .columns
                        .iter()
                        .find(|c| c.name.as_str() == field);
                }
                "where" | "where_not" | "order" | "reorder" | "limit" | "offset" | "distinct" => {
                    rows = Some(base)
                }
                _ => return None,
            }
        }
        None
    }

    fn conditions_on(&mut self, condition: &mut Expr, rows: Option<&Expr>) -> Option<()> {
        let N::Hash { entries, .. } = &mut *condition.node else {
            return None;
        };
        if !self.flat || entries.is_empty() {
            return None;
        }
        let mut seen = HashSet::default();
        for (key, value) in entries {
            let name = match &*key.node {
                N::Lit {
                    value: Literal::Sym { value },
                } => value.as_str(),
                N::Lit {
                    value: Literal::Str { value },
                } => value.as_str(),
                _ => return None,
            };
            if !seen.insert(name) || self.model.associations().any(|a| a.name().as_str() == name) {
                return None;
            }
            let col = self.column_on(rows, name)?;
            if col.array || col.in_database.is_some() || col.integer_limit.is_some() {
                return None;
            }
            let ty = match col.col_type {
                ColumnType::Integer | ColumnType::BigInt => Ty::Int,
                ColumnType::Boolean => Ty::Bool,
                ColumnType::String { .. } | ColumnType::Text => Ty::Str,
                _ => return None,
            };
            if let N::Array { elements, .. } = &mut *value.node {
                for arg in elements {
                    self.param(arg, ty.clone())?;
                }
                value.ty = Some(Ty::Array { elem: ty.into() });
                continue;
            }
            if self.conversion(value, &ty).is_some() {
                if ty == Ty::Int {
                    cast_parameter(value, "integer_key");
                }
                continue;
            }
            match &*value.node {
                N::Lit {
                    value: Literal::Nil,
                } => (),
                N::Lit { .. } | N::Var { .. } if value.ty.as_ref() == Some(&ty) => (),
                N::Send {
                    recv: Some(this),
                    method,
                    args,
                    block: None,
                    ..
                } if self.instance
                    && matches!(&*this.node, N::SelfRef)
                    && method.as_str() == "id"
                    && args.is_empty()
                    && ty == Ty::Int
                    && value.ty == Some(Ty::Int)
                    && !self.model.methods().any(|m| m.name.as_str() == "id") =>
                {
                    ()
                }
                N::Var { name: param, .. }
                    if matches!(value.ty, Some(Ty::Var { .. } | Ty::Untyped))
                        || (self.controller && self.dynamic.contains(param)) =>
                {
                    let input_ty = if self.dynamic.contains(param)
                        || (self.instance
                            && (name == "id" || name.ends_with(".id") || ty == Ty::Str))
                    {
                        Ty::Untyped
                    } else {
                        ty.clone()
                    };
                    let name = param;
                    if let Some((_, prior)) = self.inferred.iter().find(|(n, _)| n == name) {
                        if *prior != input_ty {
                            return None;
                        }
                    } else {
                        self.inferred.push((name.clone(), input_ty.clone()));
                    }
                    value.ty = Some(input_ty);
                    if value.ty == Some(Ty::Untyped) {
                        match ty {
                            Ty::Int => cast_parameter(value, "integer"),
                            Ty::Bool => cast_parameter(value, "boolean"),
                            _ => (),
                        }
                    }
                }
                _ => return None,
            }
        }
        Some(())
    }
}

// Specialization removes column_bound_value for already typed hashes.
// At a dynamic boundary the column still determines the cast. Keep the
// input dynamic (it can be a list), and cast only at this use site.
fn cast_parameter(value: &mut Expr, method: &str) {
    let arg = match &*value.node {
        N::Send { recv: Some(input), .. } => input.clone(), // validated to_i
        _ => value.clone(),
    };
    *value.node = N::Send {
        recv: Some(Expr::new(
            value.span,
            N::Const {
                path: vec!["ActiveRecord".into(), "QueryParameter".into()],
            },
        )),
        method: method.into(),
        args: vec![arg],
        block: None,
        parenthesized: true,
    };
    value.ty = Some(Ty::Untyped);
}

pub(crate) fn parameter_library() -> Result<Vec<LibraryClass>, String> {
    let mut classes = crate::runtime_src::parse_library_with_rbs(
        include_bytes!("relation_calls/parameter.rb"),
        "class QueryParameter\n  def self.present?: (untyped value) -> bool\nend",
        "parameter.rb",
    )?;
    // Use the Ruby runtime's false-value set, including its case semantics.
    let mut support = crate::runtime_src::parse_library_with_rbs(
        include_bytes!("../../runtime/ruby/active_support_ext.rb"),
        include_str!("../../runtime/ruby/active_support_ext.rbs"),
        "active_support_ext.rb",
    )?
    .into_iter()
    .find(|class| class.name.0.as_str() == "ActiveSupport")
    .ok_or("missing ActiveSupport")?;
    support.retain_methods(|method| method.name.as_str() == "cast_boolean");
    if support.methods().count() != 1 {
        return Err("expected ActiveSupport.cast_boolean".into());
    }
    classes.push(support);
    Ok(classes)
}

fn operand_ty() -> Ty {
    Ty::Class {
        id: ClassId("Subquery".into()),
        args: Default::default(),
    }
}
