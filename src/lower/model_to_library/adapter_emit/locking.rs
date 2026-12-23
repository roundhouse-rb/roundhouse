//! Optimistic locking (Rails' `ActiveRecord::Locking::Optimistic`): a table's integer `lock_version` goes into the
//! `WHERE` of every write of a loaded record and up by one with it, and a write that finds no such row raises
//! `StaleObjectError`. The runtime half is `runtime/ruby/active_record/locking.rb`.

use super::*;
use crate::lower::typing::{lit_str, with_ty};
use crate::schema::{Column, ColumnType};

const WAS: &str = "__lock_was";

fn parent<'a>(models: &'a [Model], model: &Model) -> Option<&'a Model> {
    let parent = model.parent.as_ref()?;
    models.iter().find(|m| m.name == *parent && m.name != model.name)
}

/// The column the model locks on, unless it or an ancestor turns locking off. `locking_column` is the model's own alone:
/// Rails starts each class from `lock_version`, whatever its parent declares.
pub(crate) fn lock_column<'a>(models: &[Model], model: &Model, table: &'a Table) -> Option<&'a Column> {
    // The last one written, as each runs in turn.
    let written = |model: &Model, name: &str| {
        model.body.iter().rev().find_map(|item| match item {
            crate::dialect::ModelBodyItem::Unknown { expr, .. } => match &*expr.node {
                ExprNode::Send { recv: Some(recv), method, args, .. }
                    if method.as_str() == name && matches!(&*recv.node, ExprNode::SelfRef) =>
                {
                    args.first().map(|a| a.node.clone())
                }
                _ => None,
            },
            _ => None,
        })
    };
    let mut class = Some(model);
    for _ in 0..32 {
        let Some(at) = class else { break };
        match written(at, "lock_optimistically=").as_deref() {
            Some(ExprNode::Lit { value: crate::expr::Literal::Bool { value: false } }) => return None,
            Some(_) => break,
            None => class = parent(models, at),
        }
    }
    let setting = |name: &str| written(model, name);
    let name = match setting("locking_column=").as_deref() {
        Some(ExprNode::Lit { value: crate::expr::Literal::Str { value } }) => value.clone(),
        Some(ExprNode::Lit { value: crate::expr::Literal::Sym { value } }) => value.as_str().to_string(),
        _ => "lock_version".to_string(),
    };
    table
        .columns
        .iter()
        .find(|c| c.name.as_str() == name && c.generated.is_none() && matches!(c.col_type, ColumnType::Integer | ColumnType::BigInt))
}

/// Whether a model this one inherits from locks: its `_lock_column` would answer for a child that does not.
pub(super) fn parent_locks(models: &[Model], model: &Model, schema: &Schema) -> bool {
    let mut class = parent(models, model);
    for _ in 0..32 {
        let Some(at) = class else { return false };
        if schema.tables.get(&at.table.0).is_some_and(|table| lock_column(models, at, table).is_some()) {
            return true;
        }
        class = parent(models, at);
    }
    false
}

/// `_lock_column`, "" for no locking.
pub(super) fn lock_column_method(owner: &ClassId, like: &MethodDef, name: &str) -> MethodDef {
    let mut version = like.clone();
    version.name = Symbol::from("_lock_column");
    version.receiver = MethodReceiver::Class;
    version.body = lit_str(name.to_string());
    version.signature = Some(fn_sig(vec![], Ty::Str));
    version.enclosing_class = Some(owner.0.clone());
    version
}

/// A setting [`lock_column`] reads: a literal `self.lock_optimistically =` or `self.locking_column =`.
pub(crate) fn is_setting(expr: &Expr) -> bool {
    use crate::expr::Literal;
    let ExprNode::Send { recv: Some(recv), method, args, .. } = &*expr.node else { return false };
    let [arg] = args.as_slice() else { return false };
    let ExprNode::Lit { value } = &*arg.node else { return false };
    matches!(&*recv.node, ExprNode::SelfRef)
        && matches!(
            (method.as_str(), value),
            ("lock_optimistically=", Literal::Bool { .. }) | ("locking_column=", Literal::Str { .. } | Literal::Sym { .. })
        )
}

/// `key`, and the version the record was read with: NULL matches a row whose version is NULL, as Rails compares it.
pub(super) fn of_version(key: Predicate, table: &Table, locked: Option<&Column>) -> Predicate {
    let Some(column) = locked else { return key };
    let was = Value::Runtime { expr: ivar_ref(&Symbol::from(WAS)), ty: ValueType::IntOpt };
    let version = Predicate::NullSafeEq(ColRef { table: TableRef(table.name.clone()), column: column.name.clone() }, was);
    Predicate::And(Box::new(key), Box::new(version))
}

/// Each write keeps its SQL under `<name>_row`, and its own name becomes the runtime's guard around it, which sets the
/// version compared, moves it, and counts the rows.
pub(super) fn guard_writes(owner: &ClassId, writes: &mut Vec<MethodDef>, column: &Column) {
    let mut guards = Vec::new();
    for write in writes.iter_mut() {
        let name = write.name.clone();
        let mut guard = write.clone();
        guard.body = with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Send { recv: None, method: Symbol::from(format!("{}_locked", name.as_str())), args: vec![], block: None, parenthesized: false },
            ),
            Ty::Nil,
        );
        guards.push(guard);
        write.name = Symbol::from(format!("{}_row", name.as_str()));
    }
    let version = lock_column_method(owner, &guards[0], column.name.as_str());
    guards.push(version);
    writes.extend(guards);
}
