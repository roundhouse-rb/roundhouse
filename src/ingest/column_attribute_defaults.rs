//! `attribute :column, default: v` over one of the model's own table
//! columns (activerecord 8.1.4): the column keeps its type, reader and
//! storage, and a new record whose attributes do not name it starts at `v`
//! instead of the column default. A record read back keeps what the row
//! holds. A lambda's body runs with the class as `self` each time a record
//! is built, so `default: -> { defaults[:title] }` calls the class method.
//!
//! The declaration leaves the class body for `Model::attribute_defaults`,
//! which the constructor reads where it reads the column default
//! (`lower::model_to_library::schema`); left in the body, every reader of
//! `attribute` declarations would take it for a virtual attribute of its
//! own. What stays in the body is what stayed before: a declared type
//! other than the column's, a default this lowering does not read, an
//! enum column, a writer the model defines itself.

use crate::App;
use crate::dialect::ModelBodyItem;
use crate::expr::{Expr, ExprNode};
use crate::ident::Symbol;
use crate::lower::model_to_library::markers;

pub(super) fn apply(app: &mut App) {
    apply_to(app, |_| true);
}

/// `apply` for the models of the tables `of` picks.
pub(crate) fn apply_to(app: &mut App, of: impl Fn(&crate::schema::Table) -> bool) {
    for model in &mut app.models {
        let Some(table) = app.schema.tables.get(&model.table.0).filter(|t| of(t)) else { continue };
        let owner: Vec<Symbol> = model.name.0.as_str().split("::").map(Symbol::from).collect();
        let class_methods = public_class_methods(model.methods());
        let mut taken = Vec::new();
        for (i, item) in model.body.iter().enumerate() {
            let ModelBodyItem::Unknown { expr, .. } = item else { continue };
            let Some((name, default)) = column_default(expr, &model.body, table, &model.enums, &class_methods, true) else { continue };
            taken.push((i, name, as_class_body(default, &owner)));
        }
        for (i, _, _) in taken.iter().rev() {
            model.body.remove(*i);
        }
        model.attribute_defaults.extend(taken.into_iter().map(|(_, name, default)| (name, default)));
    }
}

/// The column an `attribute` call defaults, and its default, when the column keeps its own type.
pub(crate) fn column_default(
    expr: &Expr,
    body: &[ModelBodyItem],
    table: &crate::schema::Table,
    enums: &indexmap::IndexMap<Symbol, Vec<(String, crate::expr::Literal)>>,
    class_methods: &crate::det::HashSet<Symbol>,
    temporal_ok: bool,
) -> Option<(Symbol, Expr)> {
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { return None };
    if method.as_str() != "attribute" || markers::default_beside_source_writer(body, args) {
        return None;
    }
    let (name, ty, options) = match markers::attribute_api_decl(args) {
        Some(decl) => (decl.name.clone(), decl.ty.cloned(), decl.options?),
        // Not refused for a String default with no type or a constant/expression
        // default: the column's type casts it and `readable` validates it below.
        None => match args.as_slice() {
            [name, options] => match &*name.node {
                ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => (value.clone(), None, options),
                _ => return None,
            },
            [name, ty, options] => match (&*name.node, &*ty.node) {
                (
                    ExprNode::Lit { value: crate::expr::Literal::Sym { value: name } },
                    ExprNode::Lit { value: crate::expr::Literal::Sym { value: ty } },
                ) => (name.clone(), Some(ty.clone()), options),
                _ => return None,
            },
            _ => return None,
        },
    };
    let setter = format!("{}=", name.as_str());
    if body.iter().any(|item| {
        matches!(item, ModelBodyItem::Method { method, .. }
            if method.name.as_str() == setter && method.receiver == crate::dialect::MethodReceiver::Instance)
    }) {
        return None;
    }
    let column = table.columns.iter().find(|c| c.name == name)?;
    // A temporal column only where the caller formats the default (the model's own constructor,
    // `temporal_ok`): the STI subclass path stores it raw, where it would reach the column unformatted.
    // JSON/JSONB columns store serialized text in the raw slot, so leave array/hash defaults unclaimed
    // rather than writing unserialized Ruby collections directly.
    let temporal = matches!(column.col_type, crate::schema::ColumnType::Date | crate::schema::ColumnType::DateTime | crate::schema::ColumnType::Time | crate::schema::ColumnType::Clock);
    let json = matches!(column.col_type, crate::schema::ColumnType::Json | crate::schema::ColumnType::Jsonb | crate::schema::ColumnType::Hstore);
    if json || (temporal && !temporal_ok) || ty.is_some_and(|ty| !markers::attribute_matches_column(ty.as_str(), column)) {
        return None;
    }
    let mut default = column_default_option(options)?.unwrap_or_else(|| Expr::new(options.span, ExprNode::Lit { value: crate::expr::Literal::Nil }));
    if let ExprNode::Lit { value } = &mut *default.node {
        // The column's type casts it, as Rails does.
        if let (crate::expr::Literal::Int { value: whole }, crate::schema::ColumnType::Float) = (&*value, &column.col_type) {
            *value = crate::expr::Literal::Float { value: *whole as f64 };
        }
        if matches!(value, crate::expr::Literal::Nil) {
            // In place of the column's own default, where the record's slot can hold it.
            return (column.nullable && !column.primary_key && !temporal && !column.array).then_some((name, default));
        }
    }
    // Only the stored value of a label: the constructor keeps the default as the row would hold it.
    if let Some(labels) = enums.get(&name)
        && !matches!(&*default.node, ExprNode::Lit { value } if labels.iter().any(|(_, stored)| stored == value))
    {
        return None;
    }
    // Not a literal (or local constant bound to a literal) of another type (`"12"` over an integer
    // column): the subclass path writes it uncast.
    let literal_check = match &*default.node {
        ExprNode::Lit { value } => Some(value),
        ExprNode::Const { path } if path.len() == 1 => local_const_literal(body, &path[0]),
        _ => None,
    };
    if let Some(value) = literal_check
        && !literal_fits(value, &column.col_type)
    {
        return None;
    }
    if !readable(&default, class_methods) {
        return None;
    }
    let default = if literal_check.is_some() {
        default
    } else {
        cast_nonliteral_default(default, column)
    };
    Some((name, default))
}

/// Cast a non-literal column default (constant or computed expression) to the
/// column's runtime type so values like `DEFAULT_WIP = "12"` over an integer
/// column arrive with the column's type rather than raw uncast values.
fn cast_nonliteral_default(mut default: Expr, column: &crate::schema::Column) -> Expr {
    use crate::expr::Literal;
    use crate::schema::ColumnType;
    use crate::ty::Ty;

    // Not by the element's type: `[1].to_i` is no method, and `to_s` would write the list's text.
    if column.array {
        return default;
    }
    let (base_ty, method): (Ty, Option<&str>) = match column.col_type {
        ColumnType::Integer | ColumnType::BigInt => (Ty::Int, Some("to_i")),
        ColumnType::Float => (Ty::Float, Some("to_f")),
        ColumnType::String { .. } | ColumnType::Text | ColumnType::Uuid => (Ty::Str, Some("to_s")),
        ColumnType::Boolean => (Ty::Bool, None),
        _ => return default,
    };
    let target_ty = if column.nullable {
        Ty::Union { variants: vec![base_ty.clone(), Ty::Nil].into() }
    } else {
        base_ty.clone()
    };
    let span = default.span;
    let temp = Symbol::from(format!("__rh_attr_default_{}", column.name.as_str()));
    default.ty = Some(Ty::Untyped);
    let read = || Expr {
        ty: Some(Ty::Untyped),
        ..Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: temp.clone() })
    };
    let coerced = match method {
        Some(m) => {
            let cast_call = Expr {
                ty: Some(base_ty),
                ..Expr::new(
                    span,
                    ExprNode::Send {
                        recv: Some(read()),
                        method: Symbol::from(m),
                        args: Vec::new(),
                        block: None,
                        parenthesized: false,
                    },
                )
            };
            if column.nullable {
                let is_nil = Expr {
                    ty: Some(Ty::Bool),
                    ..Expr::new(
                        span,
                        ExprNode::Send {
                            recv: Some(read()),
                            method: Symbol::from("nil?"),
                            args: Vec::new(),
                            block: None,
                            parenthesized: false,
                        },
                    )
                };
                Expr {
                    ty: Some(target_ty.clone()),
                    ..Expr::new(
                        span,
                        ExprNode::If {
                            cond: is_nil,
                            then_branch: Expr { ty: Some(Ty::Nil), ..Expr::new(span, ExprNode::Lit { value: Literal::Nil }) },
                            else_branch: cast_call,
                        },
                    )
                }
            } else {
                cast_call
            }
        }
        None => Expr {
            ty: Some(target_ty.clone()),
            ..Expr::new(span, ExprNode::Cast { value: read(), target_ty: target_ty.clone() })
        },
    };
    Expr {
        ty: Some(target_ty),
        ..Expr::new(span, ExprNode::Let { id: crate::ident::VarId(0), name: temp, value: default, body: coerced })
    }
}

/// Extract the `default:` expression from an `attribute` options Hash for a
/// schema-backed column. Extends `markers::attribute_api_default` (literals and
/// zero-arg lambdas) to also accept constant references such as
/// `default: DEFAULT_WIP`, avoiding arbitrary expressions whose evaluation time
/// differs between class load and record instantiation.
fn column_default_option(options: &Expr) -> Option<Option<Expr>> {
    if let Some(found) = markers::attribute_api_default(options) {
        return Some(found);
    }
    let ExprNode::Hash { entries, .. } = &*options.node else { return None };
    let entries: Vec<&(Expr, Expr)> = entries
        .iter()
        .filter(|(k, _)| !matches!(&*k.node, ExprNode::Lit { value: crate::expr::Literal::Sym { value } } if value.as_str() == markers::PARENT_ACCESSORS))
        .collect();
    let [(key, value)] = entries.as_slice() else { return None };
    if !matches!(&*key.node, ExprNode::Lit { value: crate::expr::Literal::Sym { value } } if value.as_str() == "default") {
        return None;
    }
    Some(Some(value.clone()))
}

/// If `name` is assigned a literal (optionally `.freeze`) directly in the model
/// body, return that literal so `literal_fits` can validate constant defaults.
fn local_const_literal<'a>(body: &'a [ModelBodyItem], name: &Symbol) -> Option<&'a crate::expr::Literal> {
    body.iter().rev().find_map(|item| {
        let ModelBodyItem::Unknown { expr, .. } = item else { return None };
        let ExprNode::Assign { target: crate::expr::LValue::Const { path }, value } = &*expr.node else {
            return None;
        };
        if path.len() != 1 || &path[0] != name {
            return None;
        }
        let inner = match &*value.node {
            ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                if method.as_str() == "freeze" && args.is_empty() =>
            {
                r
            }
            _ => value,
        };
        match &*inner.node {
            ExprNode::Lit { value: lit } => Some(lit),
            _ => None,
        }
    })
}

/// Whether a literal default is already a value of the column's type.
fn literal_fits(value: &crate::expr::Literal, col_type: &crate::schema::ColumnType) -> bool {
    use crate::expr::Literal;
    use crate::schema::ColumnType;
    matches!(
        (value, col_type),
        (Literal::Str { .. }, ColumnType::String { .. } | ColumnType::Text)
            | (Literal::Int { .. }, ColumnType::Integer | ColumnType::BigInt)
            | (Literal::Float { .. }, ColumnType::Float)
            | (Literal::Bool { .. }, ColumnType::Boolean)
    )
}

/// The public class methods a default's receiverless calls may name: the class's own `def self.` / `class << self`.
pub(crate) fn public_class_methods<'a>(methods: impl Iterator<Item = &'a crate::dialect::MethodDef>) -> crate::det::HashSet<Symbol> {
    methods
        .filter(|m| m.receiver == crate::dialect::MethodReceiver::Class && m.visibility == crate::dialect::MethodVisibility::Public)
        .map(|m| m.name.clone())
        .collect()
}

/// A default that reads the same once moved into the constructor with its implicit `self` made the class: literals,
/// Arrays and Hashes of them, constants, `self`, the class's public class methods and calls on what those answer.
/// Not a block (`instance_eval` rebinds `self`), an instance variable (the class's, not the record's), a local, or a
/// receiverless call the class does not define publicly (`Integer("1")`, a private helper).
fn readable(expr: &Expr, class_methods: &crate::det::HashSet<Symbol>) -> bool {
    let all = |es: &[Expr]| es.iter().all(|e| readable(e, class_methods));
    match &*expr.node {
        ExprNode::Lit { .. } | ExprNode::SelfRef => true,
        // Not the framework's configuration (`Rails.application.config…`): its reads are lifted by passes that walk the
        // model body, which this default has left.
        ExprNode::Const { path } => path.iter().find(|s| !s.as_str().is_empty()).is_none_or(|s| s.as_str() != "Rails"),
        ExprNode::Seq { exprs } => all(exprs),
        ExprNode::Array { elements, .. } => all(elements),
        ExprNode::Hash { entries, .. } => entries.iter().all(|(k, v)| readable(k, class_methods) && readable(v, class_methods)),
        ExprNode::StringInterp { parts } => parts.iter().all(|p| match p {
            crate::expr::InterpPart::Text { .. } => true,
            crate::expr::InterpPart::Expr { expr } => readable(expr, class_methods),
        }),
        ExprNode::Send { recv: None, method, args, block: None, .. } => class_methods.contains(method) && all(args),
        ExprNode::Send { recv: Some(recv), args, block: None, .. } => readable(recv, class_methods) && all(args),
        _ => false,
    }
}

/// The default read where a record is built: a receiverless call or `self` in the lambda is the declaring class's.
pub(crate) fn as_class_body(mut expr: Expr, owner: &[Symbol]) -> Expr {
    fn walk(e: &mut Expr, owner: &[Symbol]) {
        e.node.for_each_child_mut(&mut |c| walk(c, owner));
        let span = e.span;
        let class = || Expr::new(span, ExprNode::Const { path: owner.to_vec() });
        match &mut *e.node {
            ExprNode::SelfRef => *e = class(),
            ExprNode::Send { recv: recv @ None, .. } => *recv = Some(class()),
            _ => {}
        }
    }
    walk(&mut expr, owner);
    expr
}
