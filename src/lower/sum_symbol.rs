//! Rails `sum(:column)` / `sum("column")`. On a relation it is SQL,
//! `SELECT SUM(...)`, as in Rails (auction-rails reads a bidder's commitments
//! inside its bid's transaction): the call stays, and on an integer/bigint
//! column (symbol or column-name string literal) it becomes
//! `sum_integer(...)`, which answers an Integer as Rails does where
//! `Relation#sum` answers a Float.
//!
//! A collection association a model reads off itself is the exception,
//! but for a plain has_many on the Ruby family (no `through:`, no scope, no
//! reader of the app's own), whose reads are lowered to a query on the
//! owner's key:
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
    "where", "not", "rewhere", "in_order_of", "unscope", "order", "reorder", "joins", "left_joins", "left_outer_joins",
    "includes", "preload", "eager_load", "references", "limit", "offset", "distinct", "having",
    "merge", "or", "and", "readonly", "all", "none", "extending", "_null_without", "preloaded", "_inversed_from",
];

struct ModelSumInfo {
    name: ClassId,
    table: Symbol,
    has_class_sum: bool,
    collections: Vec<Symbol>,
    integers: Vec<Symbol>,
    /// Empty for a strict target, whose decimal column is a Float.
    decimals: Vec<Symbol>,
}

/// What `rewrite_node` reads of the app: each model's table, the collection
/// associations (`has_many`, HABTM) whose cache a writer may have staged as a
/// plain Array, integer/bigint columns, and whether the model defines its own
/// `self.sum`.
pub(crate) struct SumContext {
    models: Vec<ModelSumInfo>,
    ruby_family: bool,
}

impl SumContext {
    pub(crate) fn of(app: &crate::App, ruby_family: bool) -> Self {
        use crate::dialect::{Association, MethodReceiver};
        // A reader the app defines once more (a concern's `def books; super.where(…); end`) is the one Rails sums.
        let own = if ruby_family && sums_an_own_read(app) {
            super::scope_chain::build_assoc_registry(&app.models).own_readers(app)
        } else {
            Default::default()
        };
        let models = app
            .models
            .iter()
            .map(|m| {
                let collections = m
                    .associations()
                    .filter_map(|a| match a {
                        // Its sum is SQL there, as Rails' is whatever is loaded or built.
                        Association::HasMany { name, through: None, scope: None, .. }
                            if ruby_family && !own.contains(&(m.name.clone(), name.clone())) =>
                        {
                            None
                        }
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
                let mut integers: Vec<Symbol> = integers;
                let mut decimals = Vec::new();
                for (name, scale) in app.schema.tables.get(&m.table.0).filter(|_| ruby_family).into_iter().flat_map(decimal_columns) {
                    if scale == Some(0) { integers.push(name) } else { decimals.push(name) }
                }
                let has_class_sum = m.methods().any(|md| {
                    md.receiver == MethodReceiver::Class && md.name.as_str() == "sum"
                });
                ModelSumInfo {
                    name: m.name.clone(),
                    table: m.table.0.clone(),
                    has_class_sum,
                    collections,
                    integers,
                    decimals,
                }
            })
            .collect();
        SumContext { models, ruby_family }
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

/// Whether a body asks `sum` of something it reads off `self`, which may be an
/// association: the readers the app defines are looked for only then.
fn sums_an_own_read(app: &crate::App) -> bool {
    fn asks(e: &Expr) -> bool {
        let read = |r: &Expr| {
            matches!(&*r.node, ExprNode::Send { recv, args, block: None, .. }
                if args.is_empty() && recv.as_ref().is_none_or(|o| matches!(&*o.node, ExprNode::SelfRef)))
        };
        let mut found =
            matches!(&*e.node, ExprNode::Send { recv: Some(r), method, .. } if method.as_str() == "sum" && read(r));
        e.node.for_each_child(&mut |c| found = found || asks(c));
        found
    }
    let mut found = false;
    super::for_each_owned_hook_body_ref(app, &mut |_, body| found = found || asks(body));
    found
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

/// Each decimal column with its scale: 0 for a precision alone, `None` for a bare `t.decimal`.
pub(crate) fn decimal_columns(table: &crate::schema::Table) -> Vec<(Symbol, Option<u8>)> {
    let scale = |c: &crate::schema::Column| match c.col_type {
        crate::schema::ColumnType::Decimal { precision, scale } => Some((c.name.clone(), precision.map(|_| scale.unwrap_or(0)))),
        _ => None,
    };
    table.columns.iter().filter_map(scale).collect()
}

enum SumArg {
    Sym(Symbol),
    Str(String),
    /// A column picked as the program runs.
    Picked,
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
                // Not a literal: `sum(0.0)` starts an Array's sum.
                ExprNode::Lit { .. } | ExprNode::Splat { .. } => None,
                _ if ctx.ruby_family => Some(SumArg::Picked),
                _ => None,
            }
        }
        _ => None,
    };
    let Some(arg) = arg else { return };
    let ExprNode::Send { recv, method, args, .. } = &mut *expr.node else { return };
    if let SumArg::Picked = arg {
        // Not what the analyzer types an Array of records: that may be one, whose argument is the value it starts from.
        let info = recv
            .as_ref()
            .filter(|r| !matches!(r.ty, Some(crate::ty::Ty::Array { .. })) && !matches!(&*r.node, ExprNode::Const { .. }) && !chain_has_group(r))
            .and_then(|r| ctx.model(&ctx.records_of(r)?));
        if let Some(info) = info {
            let integers: String = info.integers.iter().map(|c| format!("{},", c.as_str())).collect();
            *method = Symbol::from("sum_value");
            args.push(Expr::new(span, ExprNode::Lit { value: Literal::Str { value: format!(",{integers}") } }));
            expr.ty = Some(crate::ty::Ty::Untyped);
        }
        return;
    }
    let staged = matches!(arg, SumArg::Sym(_)) && recv.as_ref().is_some_and(|r| ctx.staged(r, record));
    if !staged {
        // A relation: SQL, Integer on an integer/bigint column of its model.
        let kind = recv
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
                    SumArg::Picked => None,
                }?;
                let decimal = || crate::ty::Ty::Class { id: ClassId(Symbol::from("BigDecimal")), args: vec![].into() };
                if info.integers.contains(&col) {
                    Some(("sum_integer", crate::ty::Ty::Int))
                } else {
                    info.decimals.contains(&col).then(|| ("sum_decimal", decimal()))
                }
            });
        if let Some((name, ty)) = kind {
            *method = Symbol::from(name);
            expr.ty = Some(ty);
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
