//! Rails `sum(:column)`. On a relation it is SQL, `SELECT SUM(...)`, as
//! in Rails (auction-rails reads a bidder's commitments inside its bid's
//! transaction): the call stays, and on an integer column it becomes
//! `sum_integer(:column)`, which answers an Integer as Rails does where
//! `Relation#sum` answers a Float.
//!
//! A bare collection association read is the exception:
//! `X.tags.sum(:hotness_mod)` → `X.tags.to_a.sum { |__r| __r.hotness_mod }`
//! (lobsters' Story#calculated_hotness over its staged/loaded tags). A
//! collection writer stages a plain Array into the association cache, and
//! core `Array#sum(:sym)` reads the symbol as an INIT value
//! (`:sym + record` → NoMethodError). The block form is uniform: `to_a` is
//! identity on Array and materializes a Relation. A String arg
//! (`sum("comments.score + 1")`) stays verbatim — that's the
//! SQL-expression form only the Relation path can serve.

use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};

/// Relation methods that answer a relation of the same records.
const RELATION_CHAIN: &[&str] = &[
    "where", "not", "rewhere", "unscope", "order", "reorder", "joins", "left_joins", "left_outer_joins",
    "includes", "preload", "eager_load", "references", "limit", "offset", "distinct", "group", "having",
    "merge", "or", "and", "readonly", "all", "none", "extending", "preloaded", "_inversed_from",
];

/// What `rewrite_node` reads of the app: each model's collection
/// associations (`has_many`, HABTM) and integer columns.
pub(crate) struct SumContext {
    models: Vec<(ClassId, Vec<Symbol>, Vec<Symbol>)>,
}

impl SumContext {
    pub(crate) fn of(app: &crate::App) -> Self {
        use crate::dialect::Association;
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
                (m.name.clone(), collections, integers)
            })
            .collect();
        SumContext { models }
    }

    fn model(&self, id: &ClassId) -> Option<&(ClassId, Vec<Symbol>, Vec<Symbol>)> {
        self.models.iter().find(|(m, _, _)| m == id)
    }

    /// The model a receiver's records are: an `Array[Model]` (a relation
    /// or association, as the analyzer types both) or the model class.
    fn records_of(&self, recv: &Expr) -> Option<ClassId> {
        if let ExprNode::Const { path } = &*recv.node {
            let id = ClassId(Symbol::from(path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::")));
            return self.model(&id).map(|(m, _, _)| m.clone());
        }
        if let Some(crate::ty::Ty::Array { elem }) = recv.ty.as_ref()
            && let crate::ty::Ty::Class { id, .. } = &**elem
        {
            return self.model(id).map(|(m, _, _)| m.clone());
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
        record.is_some_and(|m| self.model(m).is_some_and(|(_, collections, _)| collections.contains(method)))
    }
}

/// `record`: the model `self` is a record of in the body walked, if any.
pub(crate) fn rewrite_node(expr: &mut Expr, ctx: &SumContext, record: Option<&ClassId>) {
    let span = expr.span;
    let sym = match &*expr.node {
        ExprNode::Send { recv: Some(_), method, args, block: None, .. }
            if method.as_str() == "sum" && args.len() == 1 =>
        {
            match &*args[0].node {
                ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
                _ => None,
            }
        }
        _ => None,
    };
    let Some(col) = sym else { return };
    let ExprNode::Send { recv, method, .. } = &mut *expr.node else { return };
    let staged = recv.as_ref().is_some_and(|r| ctx.staged(r, record));
    if !staged {
        // A relation: SQL, Integer on an integer column of its model.
        let integer = recv
            .as_ref()
            .and_then(|r| ctx.records_of(r))
            .and_then(|m| ctx.model(&m))
            .is_some_and(|(_, _, integers)| integers.contains(&col));
        if integer {
            *method = Symbol::from("sum_integer");
            expr.ty = Some(crate::ty::Ty::Int);
        }
        return;
    }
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
    *expr.node = ExprNode::Send {
        recv: Some(to_a),
        method: Symbol::from("sum"),
        args: vec![],
        block: Some(lambda),
        parenthesized: false,
    };
    expr.ty = Some(crate::ty::Ty::Untyped);
}
