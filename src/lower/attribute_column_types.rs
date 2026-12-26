//! `attribute :name, :type` over a column of another type: the model's column takes the declared type before the analysis,
//! so every reader follows it, and `Column::in_database` keeps the table's own for the DDL.

use crate::App;
use crate::dialect::{Association, Model, ModelBodyItem};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::Symbol;
use crate::schema::{Column, ColumnType, Table};

pub(crate) struct Replacement {
    table: Symbol,
    column: Symbol,
    col_type: ColumnType,
    default: Option<String>,
}

pub(crate) fn apply(app: &mut App) {
    let replaced = replacements(app);
    if replaced.is_empty() {
        return;
    }
    for r in &replaced {
        let Some(table) = app.schema.tables.get_mut(&r.table) else { continue };
        replace(table, r);
    }
    for model in &mut app.models {
        let Some(table) = app.schema.tables.get(&model.table.0) else { continue };
        for column in table.columns.iter().filter(|c| c.in_database.is_some()) {
            if let Some(ty) = model.attributes.fields.get_mut(&column.name) {
                *ty = crate::ingest::model::ty_of_column_slot(column);
            }
        }
    }
    // A `default:` declared with the type is the column's to take, now that the types agree.
    crate::ingest::column_attribute_defaults::apply_to(app, |table| table.columns.iter().any(|c| c.in_database.is_some()));
}

pub(crate) fn replacements(app: &App) -> Vec<Replacement> {
    use crate::emit::shared::schema_sql::Dialect;
    let mut out = Vec::new();
    // Not PostgreSQL: it casts the value to the column's own type, so a row would not answer what was assigned.
    if Dialect::for_app(app) != Dialect::Sqlite {
        return out;
    }
    for (name, table) in &app.schema.tables {
        let backing: Vec<&Model> = app.models.iter().filter(|m| m.table.0 == *name).collect();
        if backing.is_empty() {
            continue;
        }
        for column in &table.columns {
            let Some(ty) = declared_by_all(&app.models, &backing, &column.name) else { continue };
            if super::model_to_library::markers::attribute_matches_column(ty.as_str(), column) || !replaceable(app, &backing, column) {
                continue;
            }
            let Some(col_type) = declared_column_type(ty.as_str()) else { continue };
            // The DDL makes a decimal column REAL, whose 12 reads back "12.0" where Rails' answers "12".
            if matches!((&column.col_type, &col_type), (ColumnType::Decimal { .. }, ColumnType::String { .. })) {
                continue;
            }
            let Some(default) = default_as(column, &col_type) else { continue };
            out.push(Replacement { table: name.clone(), column: column.name.clone(), col_type, default });
        }
    }
    out
}

fn replace(table: &mut Table, r: &Replacement) {
    let Some(column) = table.columns.iter_mut().find(|c| c.name == r.column) else { return };
    let own = (std::mem::replace(&mut column.col_type, r.col_type.clone()), std::mem::replace(&mut column.default, r.default.clone()));
    column.in_database = Some(Box::new(own));
    // A NOT NULL row's `""` is nil as a number or a boolean.
    if !column.nullable {
        column.nullable = true;
        column.nil_until_saved = true;
    }
}

pub(crate) fn carries(app: &App, replaced: &[Replacement], model: &Model, expr: &Expr) -> bool {
    use crate::ingest::column_attribute_defaults::{column_default, public_class_methods};
    let Some((name, _)) = attribute_type(expr) else { return false };
    if !replaced.iter().any(|r| r.table == model.table.0 && r.column == name) {
        return false;
    }
    if matches!(&*expr.node, ExprNode::Send { args, .. } if args.len() == 2) {
        return true;
    }
    let Some(mut table) = app.schema.tables.get(&model.table.0).cloned() else { return false };
    for r in replaced.iter().filter(|r| r.table == model.table.0) {
        replace(&mut table, r);
    }
    column_default(expr, &model.body, &table, &model.enums, &public_class_methods(model.methods()), true).is_some()
}

/// Not the first declaration found: one schema column cannot hold a type only some of the table's models declare.
fn declared_by_all(models: &[Model], backing: &[&Model], column: &Symbol) -> Option<Symbol> {
    let mut types = backing.iter().map(|m| declared_type(models, m, column));
    let first = types.next()??;
    types.all(|t| t.as_ref() == Some(&first)).then_some(first)
}

fn declared_type(models: &[Model], model: &Model, column: &Symbol) -> Option<Symbol> {
    let mut current = Some(model);
    for _ in 0..32 {
        let model = current?;
        let own = model.body.iter().rev().find_map(|item| match item {
            ModelBodyItem::Unknown { expr, .. } => attribute_type(expr).filter(|(name, _)| name == column).map(|(_, ty)| ty),
            _ => None,
        });
        if own.is_some() {
            return own;
        }
        current = model.parent.as_ref().and_then(|p| models.iter().find(|m| m.name == *p));
    }
    None
}

fn attribute_type(expr: &Expr) -> Option<(Symbol, Symbol)> {
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { return None };
    if method.as_str() != "attribute" {
        return None;
    }
    let sym = |e: &Expr| match &*e.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
        _ => None,
    };
    let only_default = |e: &Expr| {
        matches!(&*e.node, ExprNode::Hash { entries, .. } if entries.iter().all(|(k, _)| sym(k).is_some_and(|k| {
            matches!(k.as_str(), "default" | super::model_to_library::markers::PARENT_ACCESSORS)
        })))
    };
    match args.as_slice() {
        [name, ty] => Some((sym(name)?, sym(ty)?)),
        [name, ty, options] if only_default(options) => Some((sym(name)?, sym(ty)?)),
        _ => None,
    }
}

fn declared_column_type(ty: &str) -> Option<ColumnType> {
    Some(match ty {
        "string" => ColumnType::String { limit: None },
        "integer" => ColumnType::Integer,
        "float" => ColumnType::Float,
        "decimal" => ColumnType::Decimal { precision: None, scale: None },
        "boolean" => ColumnType::Boolean,
        _ => return None,
    })
}

/// Not a column whose stored form something else owns too: a key, STI's, locking's, an enum's, an encrypted or serialized one.
fn replaceable(app: &App, backing: &[&Model], column: &Column) -> bool {
    let name = &column.name;
    let scalar = matches!(
        column.col_type,
        ColumnType::String { .. } | ColumnType::Text | ColumnType::Integer | ColumnType::BigInt | ColumnType::Float | ColumnType::Decimal { .. } | ColumnType::Boolean
    );
    scalar
        && !column.primary_key
        && !column.array
        && column.generated.is_none()
        && column.default_expression.is_none()
        && !matches!(name.as_str(), "type" | "lock_version")
        && !backing.iter().any(|m| {
            m.enums.contains_key(name)
                || super::encrypts::encrypts_decls(m).iter().any(|d| d.column == *name)
                || super::serialize::serialize_decls(m).iter().any(|d| d.column == *name)
                || super::serialize::coded_serialize_decls(m).iter().any(|d| d.column == *name)
                || super::has_json::has_json_decls(&m.body).iter().any(|d| d.column == *name)
        })
        && !app.models.iter().flat_map(|m| m.associations()).any(|a| match a {
            Association::BelongsTo { foreign_key, .. }
            | Association::HasMany { foreign_key, .. }
            | Association::HasOne { foreign_key, .. } => foreign_key == name,
            _ => false,
        })
}

fn default_as(column: &Column, ty: &ColumnType) -> Option<Option<String>> {
    let Some(raw) = column.default.as_deref() else { return Some(None) };
    let text = match &column.col_type {
        // Rails reads a new record's as "t" and the saved row's as "1".
        ColumnType::Boolean if matches!(ty, ColumnType::String { .. }) => return None,
        ColumnType::Boolean => if matches!(raw, "true" | "t" | "1") { "1".to_string() } else { "0".to_string() },
        ColumnType::Float | ColumnType::Decimal { .. } => {
            let value: f64 = raw.parse().ok()?;
            // Outside this Ruby writes a Float with an exponent.
            if value != 0.0 && !(1e-4..1e15).contains(&value.abs()) {
                return None;
            }
            format!("{value:?}")
        }
        _ => raw.to_string(),
    };
    let blank = text.trim().is_empty();
    let number = || {
        let t = text.trim_start();
        let end = t.char_indices().take_while(|(i, c)| c.is_ascii_digit() || (*i == 0 && matches!(c, '-' | '+'))).count();
        t[..end].to_string()
    };
    Some(match ty {
        ColumnType::String { .. } => Some(text),
        ColumnType::Boolean if text.is_empty() => None,
        ColumnType::Boolean => Some((!matches!(text.as_str(), "0" | "f" | "F" | "false" | "FALSE" | "off" | "OFF")).to_string()),
        _ if blank => None,
        ColumnType::Integer => Some(number().parse::<i64>().unwrap_or(0).to_string()),
        // A text `to_f` reads only part of is left to the error.
        _ => Some(format!("{:?}", text.trim().parse::<f64>().ok().filter(|v| v.is_finite())?)),
    })
}
