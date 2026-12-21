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
    for model in &mut app.models {
        let Some(table) = app.schema.tables.get(&model.table.0) else { continue };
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
        // Not refused for a String default with no type, as a virtual attribute is: the column's type casts it.
        None => match args.as_slice() {
            [name, options] => match &*name.node {
                ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => (value.clone(), None, options),
                _ => return None,
            },
            _ => return None,
        },
    };
    let column = table.columns.iter().find(|c| c.name == name)?;
    // A temporal column only where the caller formats the default (the model's own constructor,
    // `temporal_ok`): the STI subclass path stores it raw, where it would reach the column unformatted.
    let temporal = matches!(column.col_type, crate::schema::ColumnType::Date | crate::schema::ColumnType::DateTime | crate::schema::ColumnType::Time);
    if (temporal && !temporal_ok) || enums.contains_key(&name) || ty.is_some_and(|ty| !markers::attribute_matches_column(ty.as_str(), column)) {
        return None;
    }
    let default = markers::attribute_api_default(options)??;
    // Not a literal of another type (`"12"` over an integer column): the subclass path writes it uncast.
    if let ExprNode::Lit { value } = &*default.node
        && !literal_fits(value, &column.col_type)
    {
        return None;
    }
    readable(&default, class_methods).then_some((name, default))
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
