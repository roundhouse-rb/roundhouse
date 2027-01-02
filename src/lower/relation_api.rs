//! Public call forms in the typed Relation contract. A match describes one
//! send. The caller still has to establish the receiver, validate the schema
//! and check that its runtime provides the selected operation.
use crate::{
    ClassId, ParamKind, Symbol, Ty,
    expr::{Expr, ExprNode as N, Literal},
    rbs::annotated_instance_methods,
};

mod flow;
mod filters;
mod joins;
mod writes;

pub use filters::RelationFilter;
pub use joins::{JoinEdge, join_path};
pub use writes::WriteTransaction;
use writes::{batch_size, scalar_update};

fn relation_ty(model: &ClassId) -> Ty {
    let row = Ty::Class { id: model.clone(), args: vec![].into() };
    Ty::Class { id: ClassId(OWNER.into()), args: vec![row].into() }
}

const OWNER: &str = "ActiveRecord::Relation";
const PUBLIC: &str = "roundhouse:public";
const CALL: &str = "roundhouse:call";

/// The argument conversion selected by the contract, before target emission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    NoArgs,
    Map,
    SymbolMap,
    Update,
    Batch,
    Bound,
    Integer,
    Order,
    SameModel,
    Column,
    IntegerColumn,
    Join,
    Association,
    Preload,
    IntegerIds,
    Projection,
}

struct Entry {
    message: Symbol,
    name: Symbol,
    marker: Option<Symbol>,
    form: Form,
    result: Ty,
}

pub struct RelationApi(Vec<Entry>);

pub struct BoundCall<'a> {
    /// Receiver before the empty marker send in a dotted call.
    pub receiver: &'a Expr,
    marker: Option<&'a Symbol>,
    /// Original Ruby method and its public spelling, e.g. not and where_not.
    pub message: &'a Symbol,
    pub name: &'a Symbol,
    pub form: Form,
    pub result: Ty,
}

fn accepts(ty: &Ty, matches: fn(&Ty) -> bool) -> bool {
    match ty {
        Ty::Union { variants } => variants.iter().any(|v| accepts(v, matches)),
        other => matches(other),
    }
}

fn map_type(ty: &Ty) -> bool {
    matches!(ty, Ty::Hash { key, value } if **value == Ty::Untyped
        && accepts(key, |t| *t == Ty::Str) && accepts(key, |t| *t == Ty::Sym))
}

fn bind_scalar(ty: &Ty) -> bool {
    match ty {
        Ty::Int | Ty::Str => true,
        Ty::Union { variants } => !variants.is_empty() && variants.iter().all(bind_scalar),
        _ => false,
    }
}

fn symbol_map(ty: &Ty) -> bool {
    matches!(ty, Ty::Hash { key, value } if **key == Ty::Sym && **value == Ty::Untyped)
}

fn generic_relation(ty: &Ty) -> bool {
    matches!(ty, Ty::Class { id, args } if id.0.as_str() == OWNER
        && matches!(args.as_slice(), [Ty::TypeParam { binder, index: 0 }] if binder.owner == *id))
}

fn order_type(ty: &Ty) -> bool {
    let Ty::Array { elem } = ty else { return false };
    let is_symbol = |t: &Ty| *t == Ty::Sym;
    accepts(elem, is_symbol)
        && accepts(
            elem,
            |t| matches!(t, Ty::Hash { key, value } if **key == Ty::Sym && accepts(value, |v| *v == Ty::Sym)),
        )
}

fn literal_map(arg: &Expr, symbols_only: bool) -> bool {
    let N::Hash { entries, .. } = &*arg.node else {
        return false;
    };
    !entries.is_empty()
        && entries.iter().all(|(key, _)| {
            matches!(&*key.node, N::Lit { value: Literal::Sym { .. } })
                || (!symbols_only && matches!(&*key.node, N::Lit { value: Literal::Str { .. } }))
        })
}

// Preserve the column and direction as data. The provider checks the
// column against its schema and the Ruby library owns identifier quoting.
fn order_term(arg: &Expr) -> bool {
    match &*arg.node {
        N::Lit { value: Literal::Sym { .. } } => true,
        N::Hash { entries, .. } => {
            let mut seen = crate::det::HashSet::default();
            !entries.is_empty() && entries.iter().all(|(key, dir)| {
                matches!(&*key.node, N::Lit { value: Literal::Sym { value } } if seen.insert(value))
                    && matches!(&*dir.node, N::Lit { value: Literal::Sym { value } }
                        if matches!(value.as_str(), "asc" | "desc" | "ASC" | "DESC"))
            })
        }
        _ => false,
    }
}

// select(:id) quotes the literal name. Only pluck can substitute a
// differently named primary key on tables without an id column.
fn stored_column(app: &crate::App, owner: &ClassId, arg: &Expr) -> Option<Ty> {
    let N::Lit { value: Literal::Sym { value } } = &*arg.node else { return None };
    let model = app.models.iter().find(|m| m.name == *owner)?;
    let table = app.schema.tables.get(&model.table.0)?;
    let column = table.columns.iter().find(|c| c.name == *value)?;
    Some(super::model_to_library::ty_of_column_read(column))
}

// A stored integer is not necessarily the Ruby read type. Keep this
// overload closed to plain models, including inherited declarations.
pub(super) fn integer_column(app: &crate::App, owner: &ClassId, arg: &Expr) -> bool {
    if !matches!(&*arg.node, N::Lit { value: Literal::Sym { value } } if identifier(value.as_str()))
        || !stored_column(app, owner, arg).is_some_and(|ty| *ty.peel_nilable() == Ty::Int)
    {
        return false;
    }
    plain_model(app, owner)
}

fn plain_model(app: &crate::App, owner: &ClassId) -> bool {
    fn changes_read_type(e: &Expr) -> bool {
        if matches!(&*e.node, N::Send { method, .. }
            if matches!(method.as_str(), "serialize" | "store" | "encrypts" | "alias_attribute"
                | "attribute" | "enum" | "include" | "prepend" | "extend"))
        {
            return true;
        }
        let mut found = false;
        e.node.for_each_child(&mut |child| found |= changes_read_type(child));
        found
    }
    let mut current = owner;
    for _ in 0..=app.models.len() {
        let Some(model) = app.models.iter().find(|m| m.name == *current) else {
            return current.0.as_str() == "ActiveRecord::Base";
        };
        if !model.enums.is_empty() || model.body.iter().any(|item| matches!(item,
            crate::dialect::ModelBodyItem::Unknown { expr, .. } if changes_read_type(expr)))
        {
            return false;
        }
        let Some(parent) = &model.parent else { return true };
        current = parent;
    }
    false
}

// A projection reads the stored column, not a possibly overridden Ruby
// accessor. Unsaved-record nullability drops out, but joined rows may be absent.
fn projected_field(app: &crate::App, model: &crate::dialect::Model, label: Symbol, outer: bool) -> Option<Ty> {
    let table = app.schema.tables.get(&model.table.0)?;
    let id = table.columns.iter().any(|c| c.name.as_str() == "id");
    let key = model
        .primary_key
        .as_ref()
        .or_else(|| table.columns.iter().find(|c| c.primary_key).map(|c| &c.name));
    let name = crate::schema::pluck_argument(label, id, key);
    stored_projection(app, model, name, outer)
}

// Qualified names are rendered verbatim. Only a bare :id can stand for
// the model's primary key when there is no physical id column.
fn stored_projection(app: &crate::App, model: &crate::dialect::Model, name: Symbol, outer: bool) -> Option<Ty> {
    let table = app.schema.tables.get(&model.table.0)?;
    let col = table.columns.iter().find(|c| c.name == name)?;
    let ty = crate::ingest::model::ty_of_column_slot(col);
    if ty.find_type(&|t| matches!(t, Ty::Untyped)).is_some() {
        return None;
    }
    Some(if outer {
        crate::analyze::union_of(ty, Ty::Nil)
    } else if col.nil_until_saved && col.in_database.is_none() {
        ty.peel_nilable().clone()
    } else {
        ty
    })
}

fn projection(
    app: &crate::App, owner: &ClassId, receiver: &Expr, args: &[Expr], prior: Option<&Expr>,
) -> Option<Ty> {
    let model = app.models.iter().find(|m| m.name == *owner)?;
    let mut fields = Vec::new();
    if let [arg] = args && matches!(&*arg.node, N::Hash { .. }) {
        let tables = joins::tables(app, owner, receiver, prior)?;
        for (table, column) in joins::fields(arg)? {
            let (source, outer) = tables.iter().find(|(m, _)| m.table.0 == *table)?;
            // The standalone reader cannot apply a joined model's casts.
            // Accept only values already returned in their Ruby representation.
            if source.name != *owner {
                use crate::schema::ColumnType::*;
                let table = app.schema.tables.get(&source.table.0)?;
                let col = table.columns.iter().find(|c| c.name == *column)?;
                if !plain_model(app, &source.name)
                    || !matches!(col.col_type, Integer | BigInt | Float | String { .. } | Text)
                {
                    return None;
                }
            }
            fields.push(stored_projection(app, source, column.clone(), *outer)?);
        }
    } else {
        for arg in args {
            let label = match &*arg.node {
                N::Lit { value: Literal::Sym { value } } => value.clone(),
                N::Lit { value: Literal::Str { value } } => Symbol::from(value.as_str()),
                _ => return None,
            };
            fields.push(projected_field(app, model, label, false)?);
        }
    }
    let elem = match fields.len() {
        0 => return None,
        1 => fields.pop()?,
        _ => Ty::Tuple { elems: fields.into() },
    };
    Some(Ty::Array { elem: elem.into() })
}

fn identifier(word: &str) -> bool {
    word.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && word.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

impl RelationApi {
    /// Read only explicitly exported instance methods. The ordinary Ruby
    /// signature may be wider than any one direct call form.
    pub fn parse(source: &str) -> Result<Self, String> {
        let mut entries: Vec<Entry> = vec![];
        for method in annotated_instance_methods(source, OWNER, &[PUBLIC, CALL])? {
            let message = method.name;
            let invalid =
                || format!("invalid Relation binding for {message}: {}", method.annotation);
            let Ty::Fn(sig) = method.signature else {
                return Err(invalid());
            };
            // Only a single model parameter is supplied at the call site.
            // A shadowing method variable erases to untyped in ordinary RBS.
            let projection = method.annotation.split_whitespace().eq([PUBLIC, "projection"])
                && matches!(&*sig.ret, Ty::Array { elem } if **elem == Ty::Untyped);
            if method.class_arity != 1
                || method.required_block
                || (!projection && sig.ret.find_type(&|t| matches!(t, Ty::Untyped)).is_some())
            {
                return Err(invalid());
            }
            let params = sig.params.as_slice();
            let head = match params {
                [p] | [p, _] if matches!(p.kind, ParamKind::Required | ParamKind::Optional) => {
                    Some(&*p.ty)
                }
                _ => None,
            };
            let rest = matches!(params, [_, p] if p.kind == ParamKind::Rest
                && matches!(&*p.ty, Ty::Array { elem } if **elem == Ty::Untyped));
            let words: Vec<_> = method.annotation.split_whitespace().collect();
            let mut exposed = message.clone();
            let (name, marker, form) = match words.as_slice() {
                [PUBLIC] if params.is_empty() => (message.clone(), None, Form::NoArgs),
                // Rest arguments, optional parameters and optional blocks can be omitted.
                [PUBLIC, "zero"] if matches!(params, [p] if matches!(p.kind, ParamKind::Block | ParamKind::Rest | ParamKind::Optional)) => {
                    (message.clone(), None, Form::NoArgs)
                }
                [PUBLIC, "create"]
                    if matches!(params, [attrs, block] if attrs.kind == ParamKind::Optional
                        && symbol_map(&attrs.ty) && block.kind == ParamKind::Block)
                        && matches!(&*sig.ret, Ty::TypeParam { binder, index: 0 }
                            if binder.owner.0.as_str() == OWNER) =>
                {
                    (message.clone(), None, Form::NoArgs)
                }
                [PUBLIC, "integer"]
                    if params.len() == 1 && head.is_some_and(|t| accepts(t, |t| *t == Ty::Int)) =>
                {
                    (message.clone(), None, Form::Integer)
                }
                [PUBLIC, "relation"]
                    if matches!(params, [p] if p.kind == ParamKind::Required
                        && p.ty == sig.ret && generic_relation(&p.ty)) =>
                {
                    (message.clone(), None, Form::SameModel)
                }
                [PUBLIC, kind @ ("column" | "join" | "preload")]
                    if generic_relation(&sig.ret)
                        && matches!(params, [p] if p.kind == ParamKind::Rest
                            && matches!(&*p.ty, Ty::Array { elem } if accepts(elem, |t| *t == Ty::Sym))) =>
                {
                    (message.clone(), None, match *kind { "join" => Form::Join, "preload" => Form::Preload, _ => Form::Column })
                }
                [PUBLIC, path, "association"]
                    if generic_relation(&sig.ret)
                        && matches!(params, [p] if p.kind == ParamKind::Required && *p.ty == Ty::Sym) =>
                {
                    let (prefix, suffix) = path.split_once('.').ok_or_else(invalid)?;
                    if !identifier(prefix) || !identifier(suffix) || message.as_str() != format!("{prefix}_{suffix}") {
                        return Err(invalid());
                    }
                    exposed = Symbol::new(suffix);
                    (message.clone(), Some(Symbol::new(prefix)), Form::Association)
                }
                [PUBLIC, "integer_ids"] if params.is_empty()
                    && matches!(&*sig.ret, Ty::Array { elem } if **elem == Ty::Int) =>
                {
                    (message.clone(), None, Form::IntegerIds)
                }
                [PUBLIC, "integer_column"]
                    if *sig.ret.peel_nilable() == Ty::Int
                        && matches!(params, [p] if p.kind == ParamKind::Required
                            && accepts(&p.ty, |t| *t == Ty::Sym)) =>
                {
                    (message.clone(), None, Form::IntegerColumn)
                }
                [PUBLIC, "projection"]
                    if projection
                        && matches!(params, [p]
                    if p.kind == ParamKind::Rest && matches!(&*p.ty, Ty::Array { elem }
                        if accepts(elem, |t| *t == Ty::Sym) && accepts(elem, |t| *t == Ty::Str))) =>
                {
                    (message.clone(), None, Form::Projection)
                }
                [PUBLIC, "order"] if matches!(params, [p] if p.kind == ParamKind::Rest && order_type(&p.ty)) => {
                    (message.clone(), None, Form::Order)
                }
                [PUBLIC, "batch"]
                    if matches!(params, [a,b,block] if block.kind == ParamKind::Block
                        && matches!(&*block.ty,Ty::Fn(f) if f.params.len()==1 && f.params[0].kind==ParamKind::Required
                            && *f.params[0].ty == *sig.ret && *f.ret == Ty::Nil)
                        && [a,b].iter().all(|p| p.kind == (ParamKind::Keyword { required:false }))
                        && [a,b].iter().any(|p| p.name.as_str()=="of" && *p.ty==Ty::Int)
                        && [a,b].iter().any(|p| p.name.as_str()=="order" && *p.ty==Ty::Sym))
                        && matches!(&*sig.ret, Ty::Class {id,args} if id.0.as_str()==OWNER
                            && matches!(args.as_slice(), [Ty::TypeParam {index:0,..}])) =>
                {
                    (message.clone(), None, Form::Batch)
                }
                [PUBLIC, "update"]
                    if matches!(params, [p] if p.kind == ParamKind::Required && accepts(&p.ty, symbol_map))
                        && *sig.ret == Ty::Int =>
                {
                    (message.clone(), None, Form::Update)
                }
                [PUBLIC, "map"] if params.len() == 1 && head.is_some_and(|t| accepts(t, symbol_map)) => {
                    (message.clone(), None, Form::SymbolMap)
                }
                [PUBLIC, "map"] | [PUBLIC, _, "map"]
                    if (params.len() == 1 || rest)
                        && head.is_some_and(|t| accepts(t, map_type)) =>
                {
                    if let [_, path, _] = words.as_slice() {
                        let (prefix, suffix) = path.split_once('.').ok_or_else(invalid)?;
                        if !identifier(prefix) || suffix != message.as_str() {
                            return Err(invalid());
                        }
                        (
                            Symbol::new(format!("{prefix}_{suffix}")),
                            Some(Symbol::new(prefix)),
                            Form::Map,
                        )
                    } else {
                        (message.clone(), None, Form::Map)
                    }
                }
                [CALL, name, "bound"]
                    if identifier(name)
                        && rest
                        && head.is_some_and(|t| accepts(t, |t| *t == Ty::Str)) =>
                {
                    (Symbol::new(name), None, Form::Bound)
                }
                _ => return Err(invalid()),
            };
            if entries.iter().any(|e| e.name == name || (e.message == exposed && e.form == form)) {
                return Err(format!("duplicate Relation binding for {name}"));
            }
            entries.push(Entry { message: exposed, name, marker, form, result: (*sig.ret).clone() });
        }
        Ok(Self(entries))
    }

    /// Match a direct call without rewriting the original expression. A
    /// dotted alias consumes only a blockless, zero-argument marker.
    pub fn bind<'a>(&'a self, call: &'a Expr, model: &ClassId) -> Option<BoundCall<'a>> {
        self.bind_call(call, model, None, None)
    }

    fn bind_call<'a>(
        &'a self,
        call: &'a Expr,
        model: &ClassId,
        app: Option<&crate::App>,
        prior: Option<&Expr>,
    ) -> Option<BoundCall<'a>> {
        let N::Send { recv: Some(recv), method, args, block: None, .. } = &*call.node else {
            return None;
        };
        let entry = self.0.iter().find(|e| {
            e.message == *method
                && match (e.form, args.as_slice()) {
                    (Form::NoArgs, []) => true,
                    (Form::Batch, [arg]) => app.is_some() && batch_size(arg).is_some(),
                    (Form::Update, [arg]) => app.is_some_and(|app| scalar_update(app, model, arg)),
                    (Form::SymbolMap, [arg]) => literal_map(arg, true),
                    (Form::Map, [arg]) => literal_map(arg, false),
                    (Form::Integer, [arg]) => arg.ty == Some(Ty::Int),
                    (Form::Order, args) => !args.is_empty() && args.iter().all(order_term),
                    (Form::SameModel, [arg]) => arg.ty == Some(relation_ty(model)),
                    (Form::Association, [arg]) => app.is_some_and(|app| joins::direct_collection(app, model, arg)),
                    (Form::IntegerIds, []) => app.is_some_and(|app| joins::integer_id(app, model)),
                    (Form::Preload, [arg]) => app.is_some_and(|app| joins::preload_path(app,model,arg).is_some()),
                    (Form::Join, [arg]) => app.is_some_and(|app| {
                        joins::path_name(arg).and_then(|path| join_path(app, model, path.as_str())).is_some()
                    }),
                    (Form::Column, [arg]) => {
                        app.and_then(|app| stored_column(app, model, arg)).is_some()
                    }
                    (Form::IntegerColumn, [arg]) => app.is_some_and(|app| integer_column(app, model, arg)),
                    (Form::Projection, _) => app.is_some(),
                    (Form::Bound, [sql, binds @ ..]) => {
                        matches!(&*sql.node, N::Lit { value: Literal::Str { .. } })
                            && binds.iter().all(|arg| arg.ty.as_ref().is_some_and(bind_scalar))
                    }
                    _ => false,
                }
        })?;
        let receiver = if let Some(marker) = &entry.marker {
            let N::Send { recv: Some(base), method, args, block: None, .. } = &*recv.node else {
                return None;
            };
            if method != marker || !args.is_empty() {
                return None;
            }
            base
        } else {
            recv
        };
        let relation = relation_ty(model);
        Some(BoundCall {
            receiver,
            marker: entry.marker.as_ref(),
            message: &entry.message,
            name: &entry.name,
            form: entry.form,
            result: if entry.form == Form::Projection {
                projection(app?, model, receiver, args, prior)?
            } else {
                entry.result.subst_self(&relation)
            },
        })
    }
}
