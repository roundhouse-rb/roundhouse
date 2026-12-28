//! What app code takes out of a has_many: `delete(record)`, `destroy(record)`, `clear` and `delete_all`, and for a plain
//! `through:` one `destroy_all` and `<<` as well.
//!
//! Rails 8.1.4 removes per `dependent:`. A direct has_many destroys (`:destroy`, except for `delete_all` and `clear`,
//! which only delete), deletes (`:delete_all`) or else nulls the key of the records. A `through:` one removes the rows of
//! the join, and never the records themselves. The reader answers an Array or a relation of the records, whose own
//! `delete`, `clear` and `delete_all` mean something else: nothing in the table, or the records' rows deleted.
//!
//! On the ruby family each has_many app code does this to, by name, gets the methods it calls, after its declaration;
//! `lower::scope_chain` routes the calls there.

use std::collections::BTreeSet;

use super::has_many_hold::{PlainJoin, plain_join};
use crate::app::App;
use crate::dialect::{Association, CounterCache, Dependent, Model, ModelBodyItem};
use crate::expr::{Expr, ExprNode};
use crate::ident::{ClassId, Symbol};
use crate::ty::{FnTy, Param, ParamKind, Ty};

/// The generated methods, each a prefix of the association's name.
pub(crate) const DELETE: &str = "__delete_from_";
pub(crate) const DESTROY: &str = "__destroy_from_";
pub(crate) const DELETE_ALL: &str = "__delete_all_from_";
pub(crate) const DESTROY_ALL: &str = "__destroy_all_from_";
pub(crate) const APPEND: &str = "__append_to_";
pub(crate) const CLEAR: &str = "__clear_from_";
/// `delete` and `destroy` given ids, which Rails looks up in the association.
pub(crate) const DELETE_IDS: &str = "__delete_ids_from_";
pub(crate) const DESTROY_IDS: &str = "__destroy_ids_from_";
pub(crate) const ALL: [&str; 8] = [DELETE, DESTROY, DELETE_ALL, DESTROY_ALL, APPEND, CLEAR, DELETE_IDS, DESTROY_IDS];

/// The generated method a call on an association goes to.
pub(crate) fn method_for(call: &str, args: usize) -> Option<&'static str> {
    match (call, args) {
        ("delete", 1..) => Some(DELETE),
        ("destroy", 1..) => Some(DESTROY),
        ("delete_all", 0) => Some(DELETE_ALL),
        ("clear", 0) => Some(CLEAR),
        ("destroy_all", 0) => Some(DESTROY_ALL),
        ("<<", 1) | ("push" | "append" | "concat", 1..) => Some(APPEND),
        _ => None,
    }
}

/// `(association name, generated method)` for every such call in app code.
fn called(app: &App) -> BTreeSet<(String, &'static str)> {
    fn walk(e: &Expr, out: &mut BTreeSet<(String, &'static str)>) {
        if let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*e.node
            && let Some(prefix) = method_for(method.as_str(), args.len())
        {
            // `tags << a << b` appends both to `tags`.
            let mut base = recv;
            while prefix == APPEND
                && let ExprNode::Send { recv: Some(inner), method, .. } = &*base.node
                && method.as_str() == "<<"
            {
                base = inner;
            }
            if let ExprNode::Send { method: name, args, .. } = &*base.node
                && args.is_empty()
            {
                out.insert((name.as_str().to_string(), prefix));
            }
        }
        e.node.for_each_child(&mut |c| walk(c, out));
    }
    let mut out = BTreeSet::new();
    for model in &app.models {
        for item in &model.body {
            match item {
                ModelBodyItem::Method { method, .. } => walk(&method.body, &mut out),
                ModelBodyItem::Unknown { expr, .. } => walk(expr, &mut out),
                _ => {}
            }
        }
    }
    for controller in &app.controllers {
        controller.actions().for_each(|a| walk(&a.body, &mut out));
        controller.class_methods().for_each(|m| walk(&m.body, &mut out));
    }
    app.library_classes.iter().flat_map(|c| c.methods()).for_each(|m| walk(&m.body, &mut out));
    app.views.iter().for_each(|v| walk(&v.body, &mut out));
    app.seeds.iter().for_each(|s| walk(s, &mut out));
    for module in &app.test_modules {
        module.setup.iter().for_each(|s| walk(s, &mut out));
        module.tests.iter().for_each(|t| walk(&t.body, &mut out));
        module.helpers.iter().for_each(|h| walk(&h.body, &mut out));
    }
    out
}

/// The column a `belongs_to` of `on` keeps of the records whose `foreign_key` names their owner.
fn counter(on: &Model, foreign_key: &Symbol) -> Option<String> {
    let cache = on.associations().find_map(|a| match a {
        Association::BelongsTo { foreign_key: fk, counter_cache: Some(cache), .. } if fk == foreign_key => Some(cache),
        _ => None,
    })?;
    Some(match cache {
        CounterCache::Default => format!("{}_count", on.table.0.as_str()),
        CounterCache::Column(column) => column.as_str().to_string(),
    })
}

/// The source of the methods of a direct has_many.
fn direct(model: &Model, assoc: &Association, target: &Model) -> Option<String> {
    let Association::HasMany { name: n, foreign_key: fk, through: None, as_interface, primary_key: None, dependent, scope, .. } = assoc
    else {
        return None;
    };
    let (owner, t) = (model.name.0.as_str(), target.name.0.as_str());
    let nulled = match as_interface {
        Some(i) => format!("update_all({fk}: nil, {i}_type: nil)"),
        None => format!("update_all({fk}: nil)"),
    };
    let count = match counter(target, fk) {
        Some(column) => format!("    increment!(:{column}, -removed) unless removed == 0\n"),
        None => String::new(),
    };
    let deletes = matches!(dependent, Dependent::Destroy | Dependent::Delete | Dependent::DeleteAll);
    let composite = crate::lower::composite_key::declared(target).is_some();
    let bulk = if deletes { "delete_all".to_string() } else { nulled };
    let remove = if matches!(dependent, Dependent::Destroy) {
        format!("      {owner}.transaction do\n        rows.each {{ |row| row.destroy! }}\n      end\n")
    } else {
        // A key of several columns is no `id` to list.
        if composite {
            format!("      removed = {n}.where({t}._key_condition_sql(rows.map {{ |row| row.id }})).{bulk}\n  {count}")
        } else {
            format!("      removed = {n}.where(id: rows.map {{ |row| row.id }}).{bulk}\n  {count}")
        }
    };
    // Not `{n}.delete_all`, which is routed here.
    let all = match (scope, as_interface) {
        (None, Some(i)) => format!("{t}.where({fk}: id, {i}_type: \"{owner}\")"),
        (None, None) => format!("{t}.where({fk}: id)"),
        _ if composite => format!("{n}.where.not({fk}: nil)"),
        _ => format!("{n}.where.not(id: nil)"),
    };
    // What the owner holds unsaved leaves it too.
    let held = model.methods().any(|m| m.name.as_str() == format!("__hold_{n}"));
    let (drop, drop_all) = if held {
        (
            format!("    kept = __held_{n}_list.reject {{ |one| records.any? {{ |record| record.equal?(one) || (!record.new_record? && record.id == one.id) }} }}\n    @__held_{n} = kept.empty? ? nil : kept\n"),
            format!("    @__held_{n} = nil\n"),
        )
    } else {
        (String::new(), String::new())
    };
    Some(format!(
        "  def {DELETE}{n}(records)\n    rows = records.reject {{ |record| record.new_record? }}\n    unless rows.empty?\n{remove}    end\n{drop}    @{n}_loaded = false\n    records\n  end\n\n  \
         def {DESTROY}{n}(records)\n    {owner}.transaction do\n      records.each {{ |record| record.destroy! unless record.new_record? }}\n    end\n{drop}    @{n}_loaded = false\n    records\n  end\n\n  \
         def {DELETE_ALL}{n}\n{drop_all}    @{n}_loaded = false\n    return 0 if new_record?\n    removed = {all}.{bulk}\n{count}    removed\n  end\n\n{}",
        shared(n)
    ))
}

/// The methods written over the others. `clear` answers the association, where `delete_all` counts.
fn shared(n: &Symbol) -> String {
    format!(
        "  def {CLEAR}{n}\n    {DELETE_ALL}{n}\n    {n}\n  end\n\n  \
         def {DELETE_IDS}{n}(ids)\n    {DELETE}{n}({n}.find(ids))\n  end\n\n  \
         def {DESTROY_IDS}{n}(ids)\n    {DESTROY}{n}({n}.find(ids))\n  end\n"
    )
}

/// The source of the methods of a `through:` has_many: the rows of the join go, or come.
fn through(model: &Model, snapshot: &[Model], assoc: &Association, target: &Model, keyless_table: &dyn Fn(&Symbol) -> bool) -> Option<String> {
    let Association::HasMany { name: n, dependent, .. } = assoc else { return None };
    let PlainJoin { hop, join, owner_fk, interface, source_fk, .. } = plain_join(snapshot, model, assoc)?;
    let (owner, t, j) = (model.name.0.as_str(), target.name.0.as_str(), join.0.as_str());
    let join_model = snapshot.iter().find(|m| m.name == join)?;
    let (typed, set_type) = match &interface {
        Some(i) => (format!(", {i}_type: \"{owner}\""), format!("          join.{i}_type = \"{owner}\"\n")),
        None => (String::new(), String::new()),
    };
    let rows = format!("{j}.where({owner_fk}: id{typed}, {source_fk}: ids)");
    // What each record counts of the join falls when its row goes or no longer names it; the owner's, only when the row goes.
    let (counted, source_count) = match counter(join_model, &source_fk) {
        // By the rows there are, not the records given: one may be linked twice, or not at all.
        Some(column) => (
            format!("      counted = {rows}.pluck(:{source_fk})\n"),
            format!("      counted.each {{ |one| {t}.update_counters(one, {column}: -1) }}\n"),
        ),
        None => (String::new(), String::new()),
    };
    let mut counts = source_count.clone();
    if let Some(column) = counter(join_model, &owner_fk) {
        counts.push_str(&format!("      increment!(:{column}, -removed) unless removed == 0\n"));
    }
    let bulk = match dependent {
        Dependent::Nullify => format!("{counted}      {rows}.update_all({source_fk}: nil)\n{source_count}"),
        _ => format!("{counted}      removed = {rows}.delete_all\n{counts}"),
    };
    // A row with no `id` cannot be destroyed by itself, and has no callbacks of the app's to run.
    let keyless = join.0.as_str().contains(super::habtm::JOIN_MARK) || (keyless_table(&join_model.table.0) && join_model.primary_key.is_none() && crate::lower::composite_key::declared(join_model).is_none());
    let destroyed = if keyless { bulk.clone() } else { format!("      {rows}.destroy_all\n") };
    let remove = if matches!(dependent, Dependent::Destroy) { destroyed.clone() } else { bulk.clone() };
    // What `build` staged leaves with the others, or the next save would write it (`ingest::has_many_hold`).
    let staged = if model.methods().any(|m| m.name.as_str() == format!("__build_{n}")) {
        format!("      @__built_{n} = @__built_{n}.reject {{ |one| records.any? {{ |record| record.equal?(one) }} }} unless @__built_{n}.nil?\n")
    } else {
        String::new()
    };
    let unstage_all = if staged.is_empty() { String::new() } else { format!("    @__built_{n} = nil\n") };
    let method = |prefix: &str, remove: &str| {
        format!(
            "  def {prefix}{n}(records)\n    if new_record?\n      self.{n} = {n}.to_a.reject {{ |one| records.any? {{ |record| record.equal?(one) || (!record.new_record? && record.id == one.id) }} }}\n    else\n      ids = records.reject {{ |record| record.new_record? }}.map {{ |record| record.id }}\n{remove}{staged}      @{n}_loaded = false\n      @{hop}_loaded = false\n    end\n    records\n  end\n\n"
        )
    };
    let delete = method(DELETE, &remove);
    let destroy = method(DESTROY, &destroyed);
    Some(format!(
        "{delete}{destroy}  def {DELETE_ALL}{n}\n    records = {n}.to_a\n{unstage_all}    if new_record?\n      self.{n} = []\n    else\n      ids = records.map {{ |record| record.id }}\n{bulk}      @{n}_loaded = false\n      @{hop}_loaded = false\n    end\n    records.length\n  end\n\n  \
         def {DESTROY_ALL}{n}\n    removed = {DESTROY}{n}({n}.to_a)\n{unstage_all}    removed\n  end\n\n  \
         def {APPEND}{n}(records)\n    if new_record?\n      self.{n} = {n}.to_a + records\n      return {n}.to_a\n    end\n    saved = true\n    {owner}.transaction do\n      records.each do |record|\n        if (record.new_record? || record.changed?) && !record.save\n          saved = false\n        else\n          join = {j}.new\n          join.{owner_fk} = id\n{set_type}          join.{source_fk} = record.id\n          join.save!\n        end\n      end\n      raise ActiveRecord::Rollback unless saved\n    end\n    @{n}_loaded = false\n    @{hop}_loaded = false\n    return nil unless saved\n    {n}.to_a\n  end\n\n{}",
        shared(n)
    ))
}

/// After `has_many_hold::expand`, whose held records leave with the others.
pub(crate) fn expand(app: &mut App) {
    let called = called(app);
    if called.is_empty() {
        return;
    }
    let snapshot = app.models.clone();
    let schema = &app.schema;
    let keyless_table = |name: &Symbol| schema.tables.get(name).is_some_and(|t| t.known_keyless && !t.columns.iter().any(|c| c.primary_key));
    let mut signatures: Vec<(ClassId, Symbol, Ty)> = Vec::new();
    for model in &mut app.models {
        let mut inserts: Vec<(usize, Vec<ModelBodyItem>)> = Vec::new();
        for (index, item) in model.body.iter().enumerate() {
            let ModelBodyItem::Association { assoc, .. } = item else { continue };
            let Association::HasMany { name, target, through: hop, .. } = assoc else { continue };
            let n = name.as_str();
            // Rails keeps the last declaration of a name.
            if !ALL.iter().any(|prefix| called.contains(&(n.to_string(), *prefix)))
                || model.body[index + 1..].iter().any(|later| matches!(later, ModelBodyItem::Association { assoc: a, .. } if a.name() == name))
            {
                continue;
            }
            // Only an app model: a gem's has no table this can name.
            let Some(target_model) = snapshot.iter().find(|m| &m.name == target) else { continue };
            let source = if hop.is_some() {
                through(model, &snapshot, assoc, target_model, &keyless_table)
            } else {
                direct(model, assoc, target_model)
            };
            let Some(source) = source else { continue };
            let Some(mut items) = super::validates_with::ingest_source(&format!("class Generated\n{source}end\n"), &model.name) else { continue };
            // Not the ones nothing calls, except what those called call.
            let wanted = |method: &str| {
                let has = |prefix: &'static str| called.contains(&(n.to_string(), prefix));
                has_prefix(method, n).is_some_and(|prefix| {
                    has(prefix)
                        || (prefix == DELETE_IDS && has(DELETE))
                        || (prefix == DESTROY_IDS && has(DESTROY))
                        || (prefix == DELETE_ALL && has(CLEAR))
                        || (prefix == DESTROY && has(DESTROY_ALL))
                })
            };
            items.retain(|item| matches!(item, ModelBodyItem::Method { method, .. } if wanted(method.name.as_str())));
            let record = Ty::Class { id: target.clone(), args: vec![].into() };
            let records = Ty::Array { elem: record.into() };
            for item in &items {
                let ModelBodyItem::Method { method, .. } = item else { continue };
                let ret = match has_prefix(method.name.as_str(), n) {
                    Some(DELETE_ALL) => Ty::Int,
                    // The reader's own.
                    Some(CLEAR) => Ty::Untyped,
                    Some(APPEND) => Ty::Union { variants: vec![records.clone(), Ty::Nil].into() },
                    _ => records.clone(),
                };
                let given = match has_prefix(method.name.as_str(), n) {
                    Some(DELETE_IDS | DESTROY_IDS) => Ty::Array { elem: Ty::Untyped.into() },
                    _ => records.clone(),
                };
                let params = method.params.iter().map(|p| Param { name: p.name.clone(), ty: given.clone().into(), kind: ParamKind::Required }).collect::<Vec<_>>();
                signatures.push((
                    model.name.clone(),
                    method.name.clone(),
                    Ty::Fn(Box::new(FnTy { params: params.into(), block: None, ret: ret.into(), effects: Default::default() })),
                ));
            }
            inserts.push((index + 1, items));
        }
        for (at, items) in inserts.into_iter().rev() {
            for (k, item) in items.into_iter().enumerate() {
                model.body.insert(at + k, item);
            }
        }
    }
    for (model, method, ty) in signatures {
        app.rbs_signatures.entry(model).or_default().insert(method, ty);
    }
}

/// The prefix `method` is the association `name`'s with.
fn has_prefix(method: &str, name: &str) -> Option<&'static str> {
    ALL.into_iter().find(|prefix| method.strip_prefix(prefix) == Some(name))
}
