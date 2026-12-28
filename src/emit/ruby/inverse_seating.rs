//! An association that loads records seats its owner on each of them
//! through the association's inverse, as Rails' `set_inverse_instance`
//! does, so `fleet.ships.first.fleet` is `fleet` itself, read without a
//! query, rather than a second copy of its row.
//!
//! Rails seats the owner when a has_many or has_one reader loads its
//! target (`find_target`), when a preload installs one (`Preloader`'s
//! `set_inverse`), when a belongs_to reader finds its record (a has_one
//! inverse), and when a relation built off a has_many loads rows
//! (`AssociationRelation#exec_queries`, which leaves the owner's own
//! target alone). The inverse is the automatic one Rails finds
//! (`scope_chain::automatic_inverse`, `belongs_to_inverse`).
//!
//! A list a relation was built off also says how a record created through
//! it is saved (`Relation#save_in_list`): one that runs `through:` a join
//! saves the join's row with the record, as Rails' `insert_record` does.
//!
//! Ruby family only, and an emit pass rather than a shared lowering:
//! the seated record holds its owner by reference, which the strict
//! targets' records do not model.

use crate::App;
use crate::dialect::{Association, LibraryClass, MethodDef, MethodReceiver};
use crate::expr::{Expr, ExprNode, LValue};
use crate::ident::{ClassId, Symbol, VarId};
use crate::ingest::has_many_hold::{plain_join, PlainJoin};
use crate::lower::scope_chain::{automatic_inverse, belongs_to_inverse, explicit_inverse};

/// How many records the seated method hands over.
#[derive(Clone, Copy)]
enum Arity {
    /// An Array of records (a has_many reader or preload setter).
    Many,
    /// One record or nil (has_one, belongs_to).
    One,
}

pub(crate) fn apply(lcs: &mut [LibraryClass], app: &App) {
    let inverses = inverses(app);
    for lc in lcs.iter_mut() {
        let class = lc.name.clone();
        let Some(model) = app.models.iter().find(|m| m.name == class) else { continue };
        let own = |name: &Symbol| model.methods().any(|m| &m.name == name && m.receiver == MethodReceiver::Instance);
        for inv in inverses.iter().filter(|i| i.owner == class) {
            let seat = seat_method(&inv.inverse);
            if !own(&inv.name) {
                if let Some(reader) = instance_method(lc, &inv.name) {
                    seat_tail(&mut reader.body, &seat, inv.arity, &inv.name);
                }
            }
            let preload = Symbol::from(format!("_preload_{}", inv.name.as_str()));
            if !own(&preload) {
                if let Some(setter) = instance_method(lc, &preload) {
                    seat_param(setter, &seat, inv.arity);
                }
            }
            if matches!(inv.arity, Arity::One) {
                let writer = Symbol::from(format!("{}=", inv.name.as_str()));
                if !own(&writer) {
                    if let Some(setter) = instance_method(lc, &writer) {
                        seat_writer(setter, &seat);
                    }
                }
            }
        }
        // The relation hook answers for the has_many this model inherits
        // too: it replaces its parent's, and a subclass's own name comes
        // first, as its declaration replaces the parent's.
        // A name a nearer class declares is that class's, inverse or not
        // (a scoped redeclaration has none).
        let mut from_queries: Vec<&Inverse> = Vec::new();
        // Each has_many `through:` a join, with the class that declares it.
        let mut joined: Vec<(&Symbol, &ClassId, PlainJoin)> = Vec::new();
        // Whether a nearer class declares one of them again: the parent's
        // `_save_in_list` would still join it.
        let mut replaced = false;
        // The ones whose adds run callbacks (`ingest::has_many_hold`), by what it named their save.
        let mut called_back: Vec<&str> = Vec::new();
        let mut declared: Vec<&Symbol> = Vec::new();
        let mut at = Some(model);
        while let Some(m) = at {
            for inv in inverses.iter().filter(|i| i.owner == m.name && i.collection) {
                if !declared.contains(&&inv.name) {
                    from_queries.push(inv);
                }
            }
            // The last declaration of a name is the one Rails keeps.
            let mut names: Vec<&Symbol> = Vec::new();
            for assoc in m.associations().collect::<Vec<_>>().into_iter().rev() {
                if names.contains(&assoc.name()) {
                    continue;
                }
                names.push(assoc.name());
                let Some(join) = plain_join(&app.models, m, assoc) else { continue };
                if declared.contains(&assoc.name()) {
                    replaced = true;
                } else {
                    joined.push((assoc.name(), &m.name, join));
                }
            }
            called_back.extend(m.methods().filter_map(|d| d.name.as_str().strip_prefix("__create_bang_")).filter(|n| !declared.iter().any(|d| d.as_str() == *n)));
            declared.extend(m.associations().map(|a| a.name()));
            at = m.parent.as_ref().and_then(|p| app.models.iter().find(|pm| &pm.name == p));
        }
        if !from_queries.is_empty() {
            push_parsed(lc, &set_inverse_from_queries_source(&from_queries));
        }
        if !joined.is_empty() || replaced || !called_back.is_empty() {
            push_parsed(lc, &save_in_list_source(&joined, &called_back));
        }
        if !called_back.is_empty() {
            let arms: String = called_back.iter().map(|name| format!("  when :{name}\n    __hold_{name}(__own_{name}(record))\n")).collect();
            push_parsed(lc, &format!("def _add_in_list(name, record)\n  case name\n{arms}  end\n  nil\nend\n"));
        }
        // The seat each inverse this model is the target of calls.
        let mut seated: Vec<&Symbol> = Vec::new();
        for inv in inverses.iter().filter(|i| i.target == class) {
            if seated.contains(&&inv.inverse) {
                continue;
            }
            seated.push(&inv.inverse);
            let name = inv.inverse.as_str();
            push_parsed(
                lc,
                &format!("def _inverse_{name}(owner)\n  @{name}_cache = owner\n  @{name}_loaded = true\n  nil\nend\n"),
            );
        }
    }
}

/// One association with an automatic inverse: `owner.<name>` loads
/// `target` records, each seated through `target#<inverse>`.
struct Inverse {
    owner: ClassId,
    name: Symbol,
    target: ClassId,
    inverse: Symbol,
    arity: Arity,
    /// A has_many, whose relations seat their rows too.
    collection: bool,
    /// The key column on `target` that names the owner's `id`.
    foreign_key: Symbol,
}

/// Every association of the app's models that has an automatic inverse,
/// read off the declarations alone, so a model's seats do not depend on
/// which other models are emitted with it.
fn inverses(app: &App) -> Vec<Inverse> {
    let mut out = Vec::new();
    for model in &app.models {
        // The last declaration of a name is the one Rails keeps.
        let mut names: Vec<&Symbol> = Vec::new();
        for assoc in model.associations().collect::<Vec<_>>().into_iter().rev() {
            if names.contains(&assoc.name()) {
                continue;
            }
            names.push(assoc.name());
            let (target, foreign_key, inverse, arity) = match assoc {
                Association::HasMany { target, foreign_key, .. } => (
                    target,
                    foreign_key,
                    explicit_inverse(&app.models, model, assoc).or_else(|| automatic_inverse(&app.models, model, assoc)),
                    Arity::Many,
                ),
                Association::HasOne { target, foreign_key, .. } => (
                    target,
                    foreign_key,
                    explicit_inverse(&app.models, model, assoc).or_else(|| automatic_inverse(&app.models, model, assoc)),
                    Arity::One,
                ),
                Association::BelongsTo { target, foreign_key, .. } => {
                    let inv = explicit_inverse(&app.models, model, assoc)
                        .filter(|inv_name| {
                            app.models.iter().find(|tm| &tm.name == target).is_some_and(|tm| {
                                tm.associations()
                                    .filter(|a| a.name() == inv_name)
                                    .last()
                                    .is_some_and(|a| matches!(a, Association::HasOne { .. }))
                            })
                        })
                        .or_else(|| belongs_to_inverse(&app.models, model, assoc));
                    (target, foreign_key, inv, Arity::One)
                }
                Association::HasAndBelongsToMany { .. } => continue,
            };
            let Some(inverse) = inverse else { continue };
            out.push(Inverse {
                owner: model.name.clone(),
                name: assoc.name().clone(),
                target: target.clone(),
                inverse,
                arity,
                collection: matches!(assoc, Association::HasMany { .. }),
                foreign_key: foreign_key.clone(),
            });
        }
    }
    out
}

fn seat_method(inverse: &Symbol) -> Symbol {
    Symbol::from(format!("_inverse_{}", inverse.as_str()))
}

fn instance_method<'a>(lc: &'a mut LibraryClass, name: &Symbol) -> Option<&'a mut MethodDef> {
    lc.methods_mut().find(|m| &m.name == name && m.receiver == MethodReceiver::Instance)
}

/// The owner's `_set_inverse_from_queries`, which `Relation#load_records`
/// calls for a relation built off one of its has_many (`_inversed_from`).
/// A row is seated only when its key names this owner, or the owner is
/// unsaved, as Rails' `inversed_from_queries` checks `matches_foreign_key?`:
/// a chain can drop the key's condition (`unscope(where: :fleet_id)`) and
/// load other owners' rows. A row whose `select` left the key out is not
/// seated, and its key is not read (which would raise).
fn set_inverse_from_queries_source(arms: &[&Inverse]) -> String {
    let mut src = String::from("def _set_inverse_from_queries(name, records)\n  case name\n");
    for inv in arms {
        let (name, seat, fk) = (&inv.name, seat_method(&inv.inverse), &inv.foreign_key);
        src.push_str(&format!(
            "  when :{name}\n    records.each {{ |r| r.{seat}(self) if new_record? || (r.has_attribute?(:{fk}) && r.{fk} == id) }}\n"
        ));
    }
    src.push_str("  end\nend\n");
    src
}

/// The owner's `_save_in_list`: a record created through a has_many that
/// runs `through:` a join is saved with the join's row, or neither is. The
/// row is given the records themselves: read by their keys, one outside its
/// model's default scope would not be found. With no such list, the record
/// alone, as the runtime's own.
fn save_in_list_source(joined: &[(&Symbol, &ClassId, PlainJoin)], called_back: &[&str]) -> String {
    if joined.is_empty() && called_back.is_empty() {
        return "def _save_in_list(name, record, bang)\n  record.save! if bang\n  bang || record.save\nend\n".to_string();
    }
    // A list already loaded reads its rows again, unless one has changes to keep.
    let reread = |list: &Symbol, added: &str| {
        format!(
            "        if @{list}_loaded && {list}_target.any? {{ |kept| kept.changed? }}\n          @{list}_cache = {list}_target + [{added}]\n        else\n          @{list}_loaded = false\n        end\n"
        )
    };
    let mut src = String::from("def _save_in_list(name, record, bang)\n  saved = false\n  case name\n");
    for (name, class, join) in joined {
        let class = &class.0;
        let PlainJoin { hop, join, owner_fk, owner, interface, source, .. } = join;
        let owned = owner.as_ref().map_or_else(|| format!("{owner_fk} = id"), |o| format!("{o} = self"));
        let owner_type = interface.as_ref().map(|i| format!("        row.{i}_type = \"{class}\"\n")).unwrap_or_default();
        src.push_str(&format!(
            "  when :{name}\n    {class}.transaction do\n      record.save! if bang\n      saved = bang || record.save\n      if saved\n        row = {}.new\n        row.{owned}\n{owner_type}        row.{source} = record\n        row.save!\n{}{}      end\n      raise ActiveRecord::Rollback unless saved\n    end\n",
            join.0,
            reread(name, "record"),
            reread(hop, "row"),
        ));
    }
    for name in called_back {
        src.push_str(&format!(
            "  when :{name}\n    if bang\n      __create_bang_{name}(__own_{name}(record))\n    else\n      __create_{name}(__own_{name}(record))\n    end\n    saved = !record.new_record?\n"
        ));
    }
    src.push_str("  else\n    record.save! if bang\n    saved = bang || record.save\n  end\n  saved\nend\n");
    src
}

fn push_parsed(lc: &mut LibraryClass, src: &str) {
    let methods = crate::runtime_src::parse_methods(src)
        .unwrap_or_else(|e| panic!("inverse_seating: generated source failed to parse: {e}\n{src}"));
    for mut m in methods {
        if lc.methods().any(|existing| existing.name == m.name && existing.receiver == m.receiver) {
            continue;
        }
        m.enclosing_class = Some(lc.name.0.clone());
        lc.add_method(m);
    }
}

/// The statement seating `self` on `value` (a list or one record or nil).
/// When a has_many reader hands back a lazy `ActiveRecord::Relation`
/// (from `_association_proxy`), attach the inverse via `_inversed_from`
/// rather than enumerating with `.each` — enumerating eagerly would load
/// and cache the entire association even on `.exists?` / `.where(...)` /
/// `.count`, causing both extra queries and stale caches.
fn seat_stmt(value: Expr, seat: &Symbol, arity: Arity, assoc_name: Option<&Symbol>) -> Expr {
    let src = match (arity, assoc_name) {
        (Arity::Many, Some(assoc)) => format!(
            "def __seat(v)\n  if v.is_a?(ActiveRecord::Relation) || (defined?(ActiveRecord::Associations::UnloadedCollectionProxy) && v.is_a?(ActiveRecord::Associations::UnloadedCollectionProxy))\n    v._inversed_from(self, :{assoc})\n  else\n    v.each {{ |r| r.{seat}(self) }}\n  end\nend\n"
        ),
        (Arity::Many, None) => format!("def __seat(v)\n  v.each {{ |r| r.{seat}(self) }}\nend\n"),
        (Arity::One, _) => format!("def __seat(v)\n  v.{seat}(self) unless v.nil?\nend\n"),
    };
    let mut body = crate::runtime_src::parse_methods(&src).expect("seat statement parses").remove(0).body;
    replace_var(&mut body, "v", &value);
    body
}

fn replace_var(expr: &mut Expr, name: &str, with: &Expr) {
    if matches!(&*expr.node, ExprNode::Var { name: n, .. } if n.as_str() == name) {
        *expr = with.clone();
        return;
    }
    expr.node.for_each_child_mut(&mut |c| replace_var(c, name, with));
}

/// `..., value` -> `..., __rh_seated = value, <seat>, __rh_seated`, into
/// the last statement of nested sequences, so every path that reaches the
/// end of the reader seats what it answers. An early `return` (the cache
/// guard, an unsaved owner) answers records that are already seated.
fn seat_tail(body: &mut Expr, seat: &Symbol, arity: Arity, assoc_name: &Symbol) {
    if let ExprNode::Seq { exprs } = &mut *body.node {
        if let Some(last) = exprs.last_mut() {
            seat_tail(last, seat, arity, assoc_name);
        }
        return;
    }
    let span = body.span;
    let var = Symbol::from("__rh_seated");
    let read = Expr::new(span, ExprNode::Var { id: VarId(0), name: var.clone() });
    let value = std::mem::replace(body, read.clone());
    *body = Expr::new(
        span,
        ExprNode::Seq {
            exprs: vec![
                Expr::new(span, ExprNode::Assign { target: LValue::Var { id: VarId(0), name: var }, value }),
                seat_stmt(read.clone(), seat, arity, Some(assoc_name)),
                read,
            ],
        },
    );
}

/// `def _preload_<name>(list) … end` gains the seat of its parameter.
fn seat_param(setter: &mut MethodDef, seat: &Symbol, arity: Arity) {
    let Some(param) = setter.params.first() else { return };
    let read = Expr::new(setter.body.span, ExprNode::Var { id: VarId(0), name: param.name.clone() });
    let stmt = seat_stmt(read, seat, arity, None);
    let span = setter.body.span;
    let old = std::mem::replace(&mut setter.body, Expr::new(span, ExprNode::Seq { exprs: vec![] }));
    let mut exprs = match *old.node {
        ExprNode::Seq { exprs } => exprs,
        _ => vec![old],
    };
    // The setter answers nil, as it did.
    let nil = |e: &Expr| matches!(&*e.node, ExprNode::Lit { value: crate::expr::Literal::Nil });
    if exprs.last().is_some_and(nil) {
        exprs.pop();
    }
    exprs.push(stmt);
    exprs.push(Expr::new(span, ExprNode::Lit { value: crate::expr::Literal::Nil }));
    setter.body = Expr::new(span, ExprNode::Seq { exprs });
}

/// `def <name>=(value) … end` for a singular association (`belongs_to` with a
/// `has_one` inverse, or `has_one` with a `belongs_to` inverse) seats `self`
/// on `value` when assigned, matching Rails' `SingularAssociation#replace`.
fn seat_writer(setter: &mut MethodDef, seat: &Symbol) {
    let Some(param) = setter.params.first() else { return };
    let read = Expr::new(setter.body.span, ExprNode::Var { id: VarId(0), name: param.name.clone() });
    let src = format!("def __seat(v)\n  v.{seat}(self) if !v.nil? && v.respond_to?(:{seat})\nend\n");
    let mut stmt = crate::runtime_src::parse_methods(&src).expect("seat writer parses").remove(0).body;
    replace_var(&mut stmt, "v", &read);
    let span = setter.body.span;
    let old = std::mem::replace(&mut setter.body, Expr::new(span, ExprNode::Seq { exprs: vec![] }));
    let mut exprs = match *old.node {
        ExprNode::Seq { exprs } => exprs,
        _ => vec![old],
    };
    exprs.push(stmt);
    exprs.push(read);
    setter.body = Expr::new(span, ExprNode::Seq { exprs });
}
