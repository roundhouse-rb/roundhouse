//! Rails `sum(:column)` / `sum("column")`. On a relation it is SQL,
//! `SELECT SUM(...)`, as in Rails (auction-rails reads a bidder's commitments
//! inside its bid's transaction): the call stays, and on an integer/bigint
//! column (symbol or column-name string literal) it becomes
//! `sum_integer(...)`, which answers an Integer as Rails does where
//! `Relation#sum` answers a Float.
//!
//! A bare collection association read is the exception:
//! `X.tags.sum(:hotness_mod)` → `X.tags.to_a.sum { |__r| __r.hotness_mod }`
//! (lobsters' Story#calculated_hotness over its staged/loaded tags). A
//! collection writer stages a plain Array into the association cache, and
//! core `Array#sum(:sym)` reads the symbol as an INIT value
//! (`:sym + record` → NoMethodError). The block form is uniform: `to_a` is
//! identity on Array and materializes a Relation. A String arg
//! (`sum("comments.score + 1")`) stays on the Relation SQL path — lowered to
//! `sum_integer` only when it names one of the model's integer/bigint columns.

use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};

/// Relation methods that answer a relation of the same records.
const RELATION_CHAIN: &[&str] = &[
    "where", "not", "rewhere", "unscope", "order", "reorder", "joins", "left_joins", "left_outer_joins",
    "includes", "preload", "eager_load", "references", "limit", "offset", "distinct", "having",
    "merge", "or", "and", "readonly", "all", "none", "extending", "preloaded", "_inversed_from",
];

struct ModelSumInfo {
    name: ClassId,
    table: Symbol,
    has_class_sum: bool,
    collections: Vec<Symbol>,
    integers: Vec<Symbol>,
}

/// What `rewrite_node` reads of the app: each model's table, collection
/// associations (`has_many`, HABTM), integer/bigint columns, and whether the
/// model defines its own `self.sum`.
pub(crate) struct SumContext {
    models: Vec<ModelSumInfo>,
}

impl SumContext {
    pub(crate) fn of(app: &crate::App) -> Self {
        use crate::dialect::{Association, MethodReceiver};
        let models = app
            .models
            .iter()
            .map(|m| {
                let collections = m
                    .associations()
                    .filter_map(|a| match a {
                        Association::HasMany { name, .. } | Association::HasAndBelongsToMany { name, .. } => Some(name.clone()),
                        _ => None,
                    })
                    .collect();
                let integers = app
                    .schema
                    .tables
                    .get(&m.table.0)
                    .map(|t| {
                        t.columns
                            .iter()
                            .filter(|c| matches!(c.col_type, crate::schema::ColumnType::Integer | crate::schema::ColumnType::BigInt))
                            .map(|c| c.name.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                let has_class_sum = m.methods().any(|md| {
                    md.receiver == MethodReceiver::Class && md.name.as_str() == "sum"
                });
                ModelSumInfo {
                    name: m.name.clone(),
                    table: m.table.0.clone(),
                    has_class_sum,
                    collections,
                    integers,
                }
            })
            .collect();
        SumContext { models }
    }

    fn model(&self, id: &ClassId) -> Option<&ModelSumInfo> {
        self.models.iter().find(|m| &m.name == id)
    }

    /// The model a receiver's records are: a `Relation[Model]`, an
    /// `Array[Model]` (a relation or association, as the analyzer types both),
    /// or the model class.
    fn records_of(&self, recv: &Expr) -> Option<ClassId> {
        if let ExprNode::Const { path } = &*recv.node {
            let id = ClassId(Symbol::from(path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::")));
            return self.model(&id).map(|m| m.name.clone());
        }
        if let Some(crate::ty::Ty::Relation { of }) = recv.ty.as_ref() {
            return self.model(of).map(|m| m.name.clone());
        }
        if let Some(crate::ty::Ty::Array { elem }) = recv.ty.as_ref()
            && let crate::ty::Ty::Class { id, .. } = &**elem
        {
            return self.model(id).map(|m| m.name.clone());
        }
        // An association read is already lowered to a relation built on its
        // target (`ActiveRecord::Relation.new(Tree).where(orchard_id: …)…`),
        // untyped: the chain's methods keep the records its root names.
        let ExprNode::Send { recv: Some(inner), method, args, .. } = &*recv.node else { return None };
        if method.as_str() == "new"
            && matches!(&*inner.node, ExprNode::Const { path } if path.len() == 2 && path[0].as_str() == "ActiveRecord" && path[1].as_str() == "Relation")
        {
            return args.first().and_then(|a| self.records_of(a));
        }
        RELATION_CHAIN.contains(&method.as_str()).then(|| self.records_of(inner)).flatten()
    }

    /// Whether `recv` reads one of the record's own collection
    /// associations (`tags`, `self.tags`) in a model's instance method,
    /// whose cache a writer may have staged as a plain Array (lobsters'
    /// Story#calculated_hotness). Read off another record (`a.posts`) or
    /// anywhere else, a sum is SQL, which leaves an unsaved built record
    /// out, as Rails does. `record` is the model `self` is a record of.
    fn staged(&self, recv: &Expr, record: Option<&ClassId>) -> bool {
        let ExprNode::Send { recv: owner, method, args, block: None, .. } = &*recv.node else { return false };
        if !args.is_empty() || !owner.as_ref().is_none_or(|o| matches!(&*o.node, ExprNode::SelfRef)) {
            return false;
        }
        record.is_some_and(|m| self.model(m).is_some_and(|info| info.collections.contains(method)))
    }
}

/// Strips an optional table prefix (bare or double-quoted) and optional
/// double quotes around a SQL column identifier, keeping only valid SQL
/// identifiers so arbitrary SQL expressions (like `a+b` or `fruit * 2`)
/// stay `None` (`Float`). Uses Ruby `String#strip` ASCII whitespace rules so
/// non-ASCII spaces like U+00A0 stay part of the identifier key.
pub(crate) fn normalize_sum_column(raw: &str, table: Option<&str>) -> Option<Symbol> {
    let expr = raw.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0B' | '\x0C' | '\0'));
    let stripped = if let Some(table) = table {
        let quoted_table = format!("\"{}\"", table.replace('"', "\"\""));
        expr.strip_prefix(&format!("{table}."))
            .or_else(|| expr.strip_prefix(&format!("{quoted_table}.")))
            .unwrap_or(expr)
    } else {
        expr
    };
    let unquoted = if stripped.len() >= 2 && stripped.starts_with('"') && stripped.ends_with('"') {
        let inner = &stripped[1..stripped.len() - 1];
        if inner.replace("\"\"", "").contains('"') {
            return None;
        }
        inner.replace("\"\"", "\"")
    } else {
        if !is_unquoted_sql_identifier(stripped) {
            return None;
        }
        stripped.to_string()
    };
    if unquoted.is_empty() {
        return None;
    }
    Some(Symbol::from(unquoted.as_str()))
}

fn is_unquoted_sql_identifier(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    bytes.iter().enumerate().all(|(i, &b)| {
        b.is_ascii_alphabetic()
            || b == b'_'
            || b >= 0x80
            || (i > 0 && (b.is_ascii_digit() || b == b'$'))
    })
}

fn chain_has_group(mut expr: &Expr) -> bool {
    while let ExprNode::Send { recv: Some(inner), method, .. } = &*expr.node {
        if method.as_str() == "group" {
            return true;
        }
        expr = inner;
    }
    false
}

enum SumArg {
    Sym(Symbol),
    Str(String),
}

/// `record`: the model `self` is a record of in the body walked, if any.
pub(crate) fn rewrite_node(expr: &mut Expr, ctx: &SumContext, record: Option<&ClassId>) {
    let span = expr.span;
    let arg = match &*expr.node {
        ExprNode::Send { recv: Some(_), method, args, block: None, .. }
            if method.as_str() == "sum" && args.len() == 1 =>
        {
            match &*args[0].node {
                ExprNode::Lit { value: Literal::Sym { value } } => Some(SumArg::Sym(value.clone())),
                ExprNode::Lit { value: Literal::Str { value } } => Some(SumArg::Str(value.clone())),
                _ => None,
            }
        }
        _ => None,
    };
    let Some(arg) = arg else { return };
    let ExprNode::Send { recv, method, .. } = &mut *expr.node else { return };
    let staged = matches!(arg, SumArg::Sym(_)) && recv.as_ref().is_some_and(|r| ctx.staged(r, record));
    if !staged {
        // A relation: SQL, Integer on an integer/bigint column of its model.
        let integer = recv
            .as_ref()
            .filter(|r| !chain_has_group(r))
            .and_then(|r| {
                let info = ctx.model(&ctx.records_of(r)?)?;
                if matches!(&*r.node, ExprNode::Const { .. }) && info.has_class_sum {
                    return None;
                }
                let col = match &arg {
                    SumArg::Sym(s) => Some(s.clone()),
                    SumArg::Str(raw) => normalize_sum_column(raw, Some(info.table.as_str())),
                }?;
                Some(info.integers.contains(&col))
            })
            .unwrap_or(false);
        if integer {
            *method = Symbol::from("sum_integer");
            expr.ty = Some(crate::ty::Ty::Int);
        }
        return;
    }
    let SumArg::Sym(col) = arg else { return };
    let receiver = recv.take().unwrap();
    // The new sends are built after analysis. A typed receiver with an
    // unstamped send is `no known method`, so `check` would reject the
    // rewrite it just asked for. `to_a` is the identity on an Array, so
    // that result keeps the receiver type; a Relation materializes and
    // the block sum is left untyped rather than still claiming the query.
    let materialized = match receiver.ty.as_ref() {
        Some(crate::ty::Ty::Array { .. }) => receiver.ty.clone(),
        _ => Some(crate::ty::Ty::Untyped),
    };
    let mut to_a = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(receiver),
            method: Symbol::from("to_a"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    to_a.ty = materialized;
    let record = Symbol::from("__r");
    let read = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(Expr::new(
                span,
                ExprNode::Var { id: crate::ident::VarId(0), name: record.clone() },
            )),
            method: col,
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let lambda = Expr::new(
        span,
        ExprNode::Lambda { extra_params: Vec::new(), rest_param: None,
            params: vec![record],
            block_param: None,
            block_locals: Vec::new(),
            body: read,
            block_style: crate::expr::BlockStyle::Brace,
        },
    );
    // A Float-typed sum (float or decimal column) must return 0.0 on an empty
    // collection rather than Ruby's default integer 0, matching the inferred
    // Float return type and Relation#sum.
    let init_args = if matches!(expr.ty, Some(crate::ty::Ty::Float)) {
        let mut zero = Expr::new(span, ExprNode::Lit { value: Literal::Float { value: 0.0 } });
        zero.ty = Some(crate::ty::Ty::Float);
        vec![zero]
    } else {
        vec![]
    };
    let parenthesized = !init_args.is_empty();
    *expr.node = ExprNode::Send {
        recv: Some(to_a),
        method: Symbol::from("sum"),
        args: init_args,
        block: Some(lambda),
        parenthesized,
    };
    expr.ty = Some(crate::ty::Ty::Untyped);
}
