//! A has_many's `build` and `<<` from app code (#1364). Rails 8.1.4 keeps a
//! record built on, or pushed onto, an owner in the association's target:
//! the owner validates it with itself (a has_many's `validate: true`
//! default: "Tasks is invalid") and saves it after itself, with the
//! foreign key. `<<` on a persisted owner sets the key and saves the
//! record at once (an invalid one stays unsaved, and held); on a new
//! owner it is held like a built one. A new owner's reader answers the records it
//! holds, and a record created through the association is held too, so a
//! read answers the same object. On a LOADED association it joins the
//! loaded target, saved or not, as Rails' `add_to_target` adds it: the
//! reader that answers `@<name>_cache` shows it, and so do the terminals,
//! which read that target then (`__held_<name>_unsaved` has only the
//! records it lacks).
//!
//! Only a record that is still NEW is validated and saved with a
//! persisted owner, as Rails' `associated_records_to_validate_or_save`
//! answers the whole target for a new owner and otherwise just
//! `target.find_all(&:new_record?)`. A held record that is already
//! persisted is therefore neither re-validated nor re-saved when the
//! owner saves.
//!
//! On the ruby family ([`expand`]), each has_many that app code creates,
//! builds, pushes onto or updates in place, by name (`<name>.build`,
//! `<name> << record`, `<name>.create!`, `<name>.update(…)`), gets
//! model source, after its declaration:
//!
//! ```ruby
//! def __hold_tasks(record)        # a lowered `tasks.build(…)` passes its record
//! def __push_tasks(record)        # a lowered `tasks << record`
//! def __own_tasks(record)         # the key and the type of this owner, on a record the list has made
//! def __save_new_tasks(record, bang) # a lowered `tasks.create { … }`: on the list once its save answers, unless a callback has read it there
//! def __tasks_update(attrs)       # a lowered `tasks.update(…)`
//! validate :__held_tasks_valid    # each held record still new is valid, else `errors.add(:tasks, :invalid)`
//! after_create :__held_tasks_save # each held record still new is saved, with the key; and after_update. Not after_save,
//!                                 # as in Rails: an `after_create` below the has_many reads the saved records
//! after_save_commit :__held_tasks_committed  # the held list cleared once the save commits, but of a record still new: a
//!                                 # commit may be a child's, whose save touches the owner
//! def __tasks_first(rel)          # and _last, _size, _length, _empty?, _any?, _destroy_all
//! def __tasks_first_n(rel, count) # `tasks.first(count)`, and _last_n: the rows are asked for unless the owner has no id
//! def tasks=(records)             # app code assigns it: Rails' replace
//! ```
//!
//! Rails answers a collection's `first`/`last` from its loaded target
//! when unsaved records are in it (`find_from_target?`), adds them to
//! `size` (`unsaved_records.size + count_records`), and destroys them
//! with the rest in `destroy_all`. The terminals take the seeded relation
//! and answer the held records that are still new along with it;
//! `count` and the finders stay the query's, as Rails' do. A new owner's
//! target is the held list alone (Rails doesn't query for an unsaved
//! owner), and `destroy_all` leaves the association unloaded.
//!
//! The writer is Rails' `replace`: on a new owner the records are held,
//! as pushed ones are. On a persisted owner, in a transaction, each
//! current record not among them is removed per `dependent:` (destroyed,
//! deleted, or else its key nulled in the table without callbacks, as
//! Rails' nullify is, the loaded record left as it was), and each new one is pushed (key set, saved), raising
//! `RecordNotSaved` when a save fails. A `dependent: :destroy` removal
//! is `destroy!`, so a callback's abort raises and rolls it all back. A
//! built record is already in the target: one the list keeps stays held
//! and unsaved, and one it leaves out is dropped. The association is then
//! loaded with the records, held ones included, so a read enumerates them;
//! the terminals add only the held records the loaded target doesn't
//! already have. A record pushed onto a persisted owner is saved and the
//! association unloaded, so the next read sees it. A scoped has_many
//! keeps no writer here.
//!
//! With a `before_add:` or `after_add:`, `__hold_`, `__push_` and `__create_<name>` / `__create_bang_<name>` run them
//! around the add; the rest of the callback options are reported ([`dropped_callbacks`]).
//!
//! `lower::scope_chain` routes the calls there, and the reader's unsaved
//! guard answers the held records, for a model that has them.
//!
//! A has_many `through:` a join holds what app code starts on it (`build`,
//! `new`, `find_or_initialize_by`…) or pushes onto a new owner, with fewer
//! methods: `__hold_tags`, the validation, and the two callbacks. Its reader
//! is a relation, which answers the terminals itself, and a held record is
//! saved with the row that joins it. The rows are kept as they are built
//! (`held_through_source`), and `emit::ruby::list_writes` writes the calls.

use std::collections::BTreeSet;

use crate::app::App;
use crate::dialect::{Association, AssociationCallback, AssociationCallbackHandler, CounterCache, Dependent, Model, ModelBodyItem};
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::{ClassId, Symbol};
use crate::lower::model_to_library::markers::is_abstract_class;
use crate::lower::scope_chain::polymorphic_inverse;
use crate::span::Span;

/// The has_many names app code creates on, builds on, pushes onto or
/// updates in place (`owner.items.create!`, `build`, `<<`,
/// `owner.items.update(attrs)`).
fn used_names(app: &App) -> BTreeSet<String> {
    fn walk(e: &Expr, out: &mut BTreeSet<String>) {
        if let ExprNode::Send { recv: Some(recv), method, args, .. } = &*e.node
            && matches!(method.as_str(), "build" | "<<" | "push" | "append" | "concat" | "create" | "create!" | "update")
            && let ExprNode::Send { method: name, args: assoc_args, .. } = &*recv.node
            && assoc_args.is_empty()
            && (method.as_str() != "update" || args.len() == 1)
        {
            out.insert(name.as_str().to_string());
        }
        e.node.for_each_child(&mut |c| walk(c, out));
    }
    // A reader kept in a local first (`rel = cards; rel.build(...)`): the runtime's proxy builds through the hook too.
    fn through_local(body: &Expr, out: &mut BTreeSet<String>) {
        fn locals(e: &Expr, map: &mut std::collections::BTreeMap<String, String>) {
            if let ExprNode::Assign { target: LValue::Var { name, .. }, value } = &*e.node
                && let ExprNode::Send { method: read, args, block: None, .. } = &*value.node
                && args.is_empty()
            {
                map.insert(name.as_str().to_string(), read.as_str().to_string());
            }
            e.node.for_each_child(&mut |c| locals(c, map));
        }
        fn uses(e: &Expr, map: &std::collections::BTreeMap<String, String>, out: &mut BTreeSet<String>) {
            if let ExprNode::Send { recv: Some(recv), method, args, .. } = &*e.node
                && matches!(method.as_str(), "build" | "<<" | "push" | "append" | "concat" | "create" | "create!" | "update")
                && (method.as_str() != "update" || args.len() == 1)
                && let ExprNode::Var { name, .. } = &*recv.node
                && let Some(read) = map.get(name.as_str())
            {
                out.insert(read.clone());
            }
            e.node.for_each_child(&mut |c| uses(c, map, out));
        }
        let mut map = std::collections::BTreeMap::new();
        locals(body, &mut map);
        if !map.is_empty() {
            uses(body, &map, out);
        }
    }
    let mut out = BTreeSet::new();
    each_body(app, |body| {
        walk(body, &mut out);
        through_local(body, &mut out);
    });
    out
}

/// Every body of the app's own code but its seeds and tests.
fn each_body(app: &App, mut see: impl FnMut(&Expr)) {
    for model in &app.models {
        model.methods().for_each(|m| see(&m.body));
    }
    for controller in &app.controllers {
        controller.actions().for_each(|a| see(&a.body));
        controller.class_methods().for_each(|m| see(&m.body));
    }
    for lc in &app.library_classes {
        lc.methods().for_each(|m| see(&m.body));
    }
    for view in &app.views {
        see(&view.body);
    }
}

/// Those, and its seeds and tests.
fn each_run_body(app: &App, mut see: impl FnMut(&Expr)) {
    each_body(app, &mut see);
    app.seeds.iter().for_each(&mut see);
    for tm in &app.test_modules {
        tm.setup.iter().chain(tm.tests.iter().map(|t| &t.body)).chain(tm.helpers.iter().map(|m| &m.body)).for_each(&mut see);
    }
}

/// What starts a record on a list, or a part of it, for its owner to save, and what adds one.
const STARTS: [&str; 8] = ["build", "new", "find_or_initialize_by", "first_or_initialize", "<<", "push", "append", "concat"];
/// What saves the record it starts, which the list keeps when it is not valid.
const CREATES: [&str; 8] = [
    "create", "create!", "find_or_create_by", "find_or_create_by!", "first_or_create", "first_or_create!", "create_or_find_by",
    "create_or_find_by!",
];

/// The names of the lists app code may call one of `calls` on: each reader on the way to it (`post.tags.where(…).build`), and
/// what a local or an ivar on that way was given (`list = post.tags; list.build`).
fn started_names(app: &App, calls: &[&str]) -> BTreeSet<String> {
    type Given = std::collections::BTreeMap<String, BTreeSet<String>>;
    fn readers(e: &Expr, given: &Given, out: &mut BTreeSet<String>) {
        match &*e.node {
            ExprNode::Send { recv, method, args, .. } => {
                if args.is_empty() {
                    out.insert(method.as_str().to_string());
                }
                if let Some(recv) = recv {
                    readers(recv, given, out);
                }
            }
            ExprNode::Var { name, .. } => out.extend(given.get(name.as_str()).into_iter().flatten().cloned()),
            ExprNode::Ivar { name } => out.extend(given.get(&format!("@{name}")).into_iter().flatten().cloned()),
            _ => {}
        }
    }
    fn assigned(e: &Expr, given: &mut Given, ivars: bool) {
        let name = match &*e.node {
            ExprNode::Assign { target: LValue::Ivar { name }, .. } if ivars => Some(format!("@{name}")),
            ExprNode::Assign { target: LValue::Var { name, .. }, .. } if !ivars => Some(name.as_str().to_string()),
            _ => None,
        };
        if let (Some(name), ExprNode::Assign { value, .. }) = (name, &*e.node) {
            let mut read = BTreeSet::new();
            readers(value, given, &mut read);
            given.entry(name).or_default().extend(read);
        }
        e.node.for_each_child(&mut |c| assigned(c, given, ivars));
    }
    fn starts(e: &Expr, calls: &[&str], given: &Given, out: &mut BTreeSet<String>) {
        if let ExprNode::Send { recv: Some(recv), method, .. } = &*e.node
            && calls.contains(&method.as_str())
        {
            readers(recv, given, out);
        }
        e.node.for_each_child(&mut |c| starts(c, calls, given, out));
    }
    let mut out = BTreeSet::new();
    // An ivar is often given its list in another method, a controller's `before_action`.
    let mut ivars = Given::new();
    each_body(app, |body| assigned(body, &mut ivars, true));
    each_run_body(app, |body| {
        let mut given = ivars.clone();
        assigned(body, &mut given, false);
        starts(body, calls, &given, &mut out);
    });
    out
}

/// The Symbol keys of a Hash a model's `new` / `create` / `create!` is handed (`Article.new(comments: [...])`
/// or receiverless `new(comments: [...])` inside a class method of `Article`): Rails' mass assignment hands a
/// has_many key to the association's writer.
fn attribute_keys(app: &App) -> BTreeSet<String> {
    fn walk(e: &Expr, enclosing_class: Option<&str>, out: &mut BTreeSet<(String, String)>) {
        if let ExprNode::Send { recv, method, args, .. } = &*e.node
            && matches!(method.as_str(), "new" | "create" | "create!")
        {
            let target_class = match recv.as_ref().map(|r| &*r.node) {
                Some(ExprNode::Const { path }) => Some(
                    path.iter()
                        .map(|p| p.as_str())
                        .filter(|p| !p.is_empty())
                        .collect::<Vec<_>>()
                        .join("::"),
                ),
                None | Some(ExprNode::SelfRef) => enclosing_class.map(str::to_string),
                _ => None,
            };
            if let Some(class) = target_class {
                for arg in args {
                    if let ExprNode::Hash { entries, .. } = &*arg.node {
                        for (key, _) in entries {
                            if let ExprNode::Lit { value: Literal::Sym { value } } = &*key.node {
                                out.insert((class.clone(), value.as_str().to_string()));
                            }
                        }
                    }
                }
            }
        }
        e.node.for_each_child(&mut |c| walk(c, enclosing_class, out));
    }
    let mut out = BTreeSet::new();
    for model in &app.models {
        let model_name = model.name.0.as_str();
        model.methods().for_each(|m| {
            let enc = (m.receiver == crate::dialect::MethodReceiver::Class).then_some(model_name);
            walk(&m.body, enc, &mut out);
        });
    }
    for controller in &app.controllers {
        controller.actions().for_each(|a| walk(&a.body, None, &mut out));
        controller.class_methods().for_each(|m| walk(&m.body, None, &mut out));
    }
    for lc in &app.library_classes {
        lc.methods().for_each(|m| walk(&m.body, None, &mut out));
    }
    for view in &app.views {
        walk(&view.body, None, &mut out);
    }
    if let Some(seeds) = &app.seeds {
        walk(seeds, None, &mut out);
    }
    for tm in &app.test_modules {
        if let Some(setup) = &tm.setup {
            walk(setup, None, &mut out);
        }
        tm.tests.iter().for_each(|t| walk(&t.body, None, &mut out));
        tm.helpers.iter().for_each(|h| walk(&h.body, None, &mut out));
    }
    // Not every key of every `new`: only a model's own has_many, so an app that hands none builds no writer for it.
    out.into_iter()
        .filter(|(class, key)| {
            app.models.iter().any(|m| {
                m.name.0.as_str() == class
                    && m.associations().any(|a| matches!(a, Association::HasMany { name, .. } if name.as_str() == key))
            })
        })
        .map(|(_, key)| key)
        .collect()
}

/// The equalities a scope gives, as Rails' `scope_for_create` reads them, each with the table its key names (none for the
/// scope's own), and whether they are all that picks its rows. A value that is not a literal is left out.
fn equalities(scope: &Expr) -> (Vec<(Option<String>, Symbol, Expr)>, bool) {
    let ExprNode::Send { recv, method, args, block: None, .. } = &*scope.node else {
        return (Vec::new(), matches!(&*scope.node, ExprNode::SelfRef));
    };
    let (mut found, mut all) = recv.as_ref().map_or((Vec::new(), true), equalities);
    let entries = match (method.as_str(), args.as_slice()) {
        ("includes" | "preload" | "eager_load" | "references" | "readonly" | "order" | "reorder", _) => return (found, all),
        ("where", [arg]) => match &*arg.node {
            ExprNode::Hash { entries, .. } => entries,
            _ => return (found, false),
        },
        _ => return (found, false),
    };
    let literal = |e: &Expr| matches!(&*e.node, ExprNode::Lit { .. });
    for (key, value) in entries {
        let (table, column) = match &*key.node {
            ExprNode::Lit { value: Literal::Sym { value } } => (None, value.as_str().to_string()),
            ExprNode::Lit { value: Literal::Str { value } } => match value.split_once('.') {
                Some((table, column)) => (Some(table.to_string()), column.to_string()),
                None => (None, value.clone()),
            },
            _ => {
                all = false;
                continue;
            }
        };
        match &*value.node {
            ExprNode::Hash { entries, .. } if table.is_none() => {
                for (key, value) in entries {
                    match &*key.node {
                        ExprNode::Lit { value: Literal::Sym { value: name } } if literal(value) => {
                            found.push((Some(column.clone()), name.clone(), value.clone()));
                        }
                        _ => all = false,
                    }
                }
            }
            _ if literal(value) => found.push((table, Symbol::from(column), value.clone())),
            _ => all = false,
        }
    }
    (found, all)
}

/// The attributes Rails gives a record built through a scope that is nothing but literal equalities on its own table.
pub(crate) fn create_scope_entries(scope: &Expr) -> Option<Vec<(Expr, Expr)>> {
    let (found, all) = equalities(scope);
    if !all || found.iter().any(|(table, ..)| table.is_some()) {
        return None;
    }
    let key = |name: Symbol| Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Sym { value: name } });
    // A column given twice (`where(…).where(…)`) has the last value, and is one key.
    let last = |i: usize| !found[i + 1..].iter().any(|(_, name, _)| *name == found[i].1);
    Some((0..found.len()).filter(|&i| last(i)).map(|i| (key(found[i].1.clone()), found[i].2.clone())).collect())
}

/// `model` and the classes above it, the nearest first.
pub(crate) fn lineage<'a>(models: &'a [Model], model: &'a Model) -> impl Iterator<Item = &'a Model> {
    std::iter::successors(Some(model), move |m| m.parent.as_ref().and_then(|p| models.iter().find(|o| &o.name == p))).take(models.len())
}

/// The row that joins a has_many `through:` record to its owner, as Rails builds it.
pub(crate) struct PlainJoin {
    pub hop: Symbol,
    pub join: ClassId,
    /// The column that names the owner.
    pub owner_fk: Symbol,
    /// The join's `belongs_to` on `owner_fk`, when it declares one of the owner's class.
    pub owner: Option<Symbol>,
    /// The row's other attributes: what the hop's scope and the list's own give it, the owner's class for an `as:` hop, the
    /// record's for a polymorphic source.
    pub marks: Vec<(Symbol, Expr)>,
    /// The record's class.
    pub target: ClassId,
    /// The join's `belongs_to` to the record.
    pub source: Symbol,
    pub source_fk: Symbol,
    /// The counters the row's callbacks keep, for when it goes without them: the owner's and the record's.
    pub owner_counter: Option<Symbol>,
    pub source_counter: Option<Symbol>,
}

/// The column of the owner that counts `of`'s rows.
pub(crate) fn counter_column(of: &Model, cache: &Option<CounterCache>) -> Option<Symbol> {
    cache.as_ref().map(|cache| match cache {
        CounterCache::Default => Symbol::from(format!("{}_count", crate::naming::rails_table_name(of.name.0.as_str()))),
        CounterCache::Column(column) => column.clone(),
    })
}

/// None for a list Rails makes read-only, or whose join's scope says more than literal attributes. `model` owns the record
/// and may inherit `assoc`: Rails asks it for the hop by name, so one it declares again comes before its parent's.
pub(crate) fn plain_join(models: &[Model], model: &Model, assoc: &Association) -> Option<PlainJoin> {
    let Association::HasMany { target, through: Some(hop), scope: own_scope, class_explicit, .. } = assoc else { return None };
    let through = lineage(models, model).find_map(|m| m.associations().filter(|a| a.name() == hop).last())?;
    let Association::HasMany { target: join, foreign_key: owner_fk, through: None, as_interface, scope, primary_key, .. } = through else {
        return None;
    };
    if primary_key.as_ref().is_some_and(|key| key.as_str() != "id") {
        return None;
    }
    let anchored = |id: &ClassId| Symbol::from(id.0.as_str().trim_start_matches("::"));
    let join_model = models.iter().find(|m| anchored(&m.name) == anchored(join))?;
    let table = join_model.table.0.as_str();
    let of_join = |name: &Option<String>| name.as_deref().is_none_or(|name| name == table);
    let (given, all) = scope.as_ref().map_or((Vec::new(), true), equalities);
    if !all || !given.iter().all(|(name, ..)| of_join(name)) {
        return None;
    }
    let own = own_scope.as_ref().map(|scope| equalities(scope).0).unwrap_or_default();
    let text = |value: &str| Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Str { value: value.to_string() } });
    let mut marks: Vec<(Symbol, Expr)> = given
        .into_iter()
        .chain(own.into_iter().filter(|(name, ..)| name.as_deref() == Some(table)))
        .map(|(_, column, value)| match &*value.node {
            ExprNode::Lit { value: Literal::Sym { value } } => (column, text(value.as_str())),
            _ => (column, value),
        })
        .collect();
    if let Some(interface) = as_interface {
        // Rails' `polymorphic_name`: the class that has the table, not one that shares it.
        let base = lineage(models, model).take_while(|m| std::ptr::eq(*m, model) || !is_abstract_class(m)).last()?;
        marks.push((Symbol::from(format!("{interface}_type")), text(base.name.0.as_str())));
    }
    let counter = |cache: &Option<CounterCache>| counter_column(join_model, cache);
    let takes_owner = |to: &ClassId| lineage(models, model).any(|m| anchored(&m.name) == anchored(to));
    let owners = join_model.associations().filter_map(|a| match a {
        Association::BelongsTo { foreign_key, polymorphic: true, counter_cache, .. } if foreign_key == owner_fk => {
            Some((None, counter(counter_cache)))
        }
        // Rails sets the inverse, and keeps its counter, on no other class than the owner's.
        Association::BelongsTo { name, foreign_key, counter_cache, target, .. } if foreign_key == owner_fk => {
            Some(if takes_owner(target) { (Some(name.clone()), counter(counter_cache)) } else { (None, None) })
        }
        _ => None,
    });
    let owners: Vec<_> = owners.collect();
    // Another `belongs_to` on the same key, with no counter, takes none away.
    let owner_counter = owners.iter().rev().find_map(|(_, counter)| counter.clone());
    let owner = owners.into_iter().last().and_then(|(owner, _)| owner);
    let Some(Association::BelongsTo { name: source, foreign_key: source_fk, polymorphic, foreign_type, primary_key, counter_cache, target: to, .. }) =
        join_model.through_source(assoc)
    else {
        return None;
    };
    if primary_key.as_ref().is_some_and(|key| key.as_str() != "id") {
        return None;
    }
    if *polymorphic {
        // Not without `source_type:`, as `through_writer_join` says.
        if !*class_explicit {
            return None;
        }
        marks.push((foreign_type.clone().unwrap_or_else(|| Symbol::from(format!("{source}_type"))), text(anchored(target).as_str())));
    } else if anchored(to) != anchored(target) {
        return None;
    }
    Some(PlainJoin {
        hop: hop.clone(),
        join: join_model.name.clone(),
        owner_fk: owner_fk.clone(),
        owner,
        marks,
        target: target.clone(),
        source: source.clone(),
        source_fk: source_fk.clone(),
        owner_counter,
        source_counter: counter(counter_cache),
    })
}

/// What a has_many `through:` a join holds for its owner's save, as Rails holds it. The list's own target: `@<name>_cache` when it is
/// loaded, as a new owner's is once it has a record, and `@__held_<name>` otherwise. And the rows that join its records, one built
/// for each record given to it (`@__rows_<name>`, with their records in `@__rowed_<name>`), which Rails keeps in the join's target: a
/// save writes every row that is not in the database, so one whose save raised or was rolled back is written by the next. A list
/// read again forgets its records, not their rows; the owner read again forgets both, but for a save of the list that is running,
/// which goes on with the rows it has. `@__paired_<name>` says which rows the list has yet to save with their record
/// (Rails' `@through_records`): a record given twice has two.
fn held_through_source(n: &str, plain: &PlainJoin) -> String {
    let PlainJoin { hop, join, owner_fk, owner, source, .. } = plain;
    let owned = owner.as_ref().map_or_else(|| format!("{owner_fk} = id"), |owner| format!("{owner} = self"));
    format!(
        r#"
  def __staged_{n}_valid
    return if @__staged_{n}_validating
    @__staged_{n}_validating = true
    begin
      invalid = false
      checked = new_record? ? __known_{n} : __unsaved_{n}
      checked.each do |child|
        next if child.destroyed? || child.valid?
        invalid = true if child.new_record? || child.has_changes_to_save?
      end
      errors.add(:{n}, :invalid) if invalid
    ensure
      @__staged_{n}_validating = false
    end
  end

  validate :__staged_{n}_valid

  def __known_{n}
    return @{n}_cache if @{n}_loaded
    @__held_{n}.nil? ? [] : @__held_{n}
  end

  def __unsaved_{n}
    held = @__held_{n}.nil? ? [] : @__held_{n}.select {{ |one| one.new_record? }}
    return held unless @{n}_loaded
    unsaved = @{n}_cache.select {{ |one| one.new_record? }}
    unsaved + held.reject {{ |record| unsaved.any? {{ |one| one.equal?(record) }} }}
  end

  def __hold_{n}(record)
    if @__writing_{n} && @{n}_loaded
      @{n}_cache << record
    elsif new_record?
      @{n}_cache = __known_{n} + [record]
      @{n}_loaded = true
    else
      @__held_{n} = [] if @__held_{n}.nil?
      @__held_{n} = @__held_{n} + [record]
      @{n}_cache = @{n}_cache + [record] if @{n}_loaded
    end
    record
  end

  def __give_{n}(record)
    __hold_{n}(record) unless record.new_record? && __known_{n}.any? {{ |one| one.equal?(record) }}
    __row_{n}(record)
    record
  end

  def __add_{n}(record, started)
    __join_{n}(record)
    known = started && (__known_{n}.any? {{ |one| one.equal?(record) }} || (!@__held_{n}.nil? && @__held_{n}.any? {{ |one| one.equal?(record) }}))
    __hold_{n}(record) unless known
    nil
  end

  def __new_{n}_row
    {join}.new
  end

  def __row_{n}(record)
    at = __row_of_{n}(record)
    return at if at >= 0
    row = __new_{n}_row
    # Its `after_initialize` may have taken a record off the list, or given it this one.
    at = __row_of_{n}(record)
    return at if at >= 0
    if @__rows_{n}.nil?
      @__rows_{n} = []
      @__rowed_{n} = []
      @__paired_{n} = []
    end
    @__rows_{n} << row
    @__rowed_{n} << record
    @__paired_{n} << true
    @__rows_{n}.length - 1
  end

  def __row_of_{n}(record)
    return -1 if @__rows_{n}.nil?
    at = 0
    while at < @__rows_{n}.length
      return at if @__paired_{n}[at] && @__rowed_{n}[at].equal?(record)
      at += 1
    end
    -1
  end

  def __write_{n}(at)
    row = @__rows_{n}[at]
    record = @__rowed_{n}[at]
    return nil unless row.new_record?
    # A row whose callback saves its owner before it is in the table: that save leaves it to this one.
    return nil if row.equal?(@__row_{n})
    record.save! if record.new_record?
    row.{source} = record
    row.{owned}
    outer = @__row_{n}
    @__row_{n} = row
    begin
      row.save!
    ensure
      @__row_{n} = outer
    end
    @{hop}_cache = @{hop}_cache + [row] if @{hop}_loaded && !@{hop}_cache.any? {{ |one| one.equal?(row) }}
    nil
  end

  def __join_{n}(record)
    at = __row_{n}(record)
    row = @__rows_{n}[at]
    begin
      __write_{n}(at)
    ensure
      at = 0
      while !@__rows_{n}.nil? && at < @__rows_{n}.length
        @__paired_{n}[at] = false if @__rows_{n}[at].equal?(row)
        at += 1
      end
    end
    nil
  end

  def __let_go_{n}(records)
    return nil if @__rows_{n}.nil?
    left = _without(@__rowed_{n}, records)
    return nil if left.length == @__rowed_{n}.length
    kept = []
    @__rowed_{n}.each_with_index {{ |record, at| kept << at if left.any? {{ |one| one.equal?(record) }} }}
    __keep_{n}_rows(kept)
  end

  def __forget_{n}_rows
    if @__rows_{n}_saving || @__held_{n}_saving
      @__reread_{n} = true
    else
      @__reread_{n} = false
      @__rows_{n} = nil
      @__rowed_{n} = nil
      @__paired_{n} = nil
    end
    nil
  end

  def __keep_{n}_rows(kept)
    @__rows_{n} = kept.map {{ |at| @__rows_{n}[at] }}
    @__rowed_{n} = kept.map {{ |at| @__rowed_{n}[at] }}
    @__paired_{n} = kept.map {{ |at| @__paired_{n}[at] }}
    nil
  end

  def __held_{n}_rows
    return nil if @__rows_{n}.nil? || @__rows_{n}_saving
    @__rows_{n}_saving = true
    begin
      at = 0
      while at < @__rows_{n}.length
        row = @__rows_{n}[at]
        __write_{n}(at)
        # A row's callback may take a record off the list, and the rows after its own move up: those written are passed over.
        at = at < @__rows_{n}.length && @__rows_{n}[at].equal?(row) ? at + 1 : 0
      end
    ensure
      @__rows_{n}_saving = false
      __forget_{n}_rows if @__reread_{n}
    end
    nil
  end

  def __held_{n}_created
    __held_{n}_rows
    return if @__held_{n}_saving
    list = __known_{n}.dup
    return if list.empty?
    @{n}_cache = list
    @{n}_loaded = true
    @__held_{n} = nil
    @__held_{n}_saving = true
    @__writing_{n} = true
    begin
      at = 0
      while at < list.length
        record = list[at]
        at += 1
        next if record.destroyed?
        record.save! if record.new_record? || record.has_changes_to_save?
        __join_{n}(record)
      end
    ensure
      @__writing_{n} = false
      @__held_{n}_saving = false
      __forget_{n}_rows if @__reread_{n}
    end
  end

  def __held_{n}_save
    __held_{n}_rows
    return if @__held_{n}_saving
    @__held_{n}_saving = true
    begin
      __unsaved_{n}.each do |record|
        next if record.destroyed?
        record.save! if record.new_record? || record.has_changes_to_save?
        __join_{n}(record)
      end
    ensure
      @__held_{n}_saving = false
      __forget_{n}_rows if @__reread_{n}
    end
  end

  after_create :__held_{n}_created
  after_update :__held_{n}_save

  def __held_{n}_committed
    @__held_{n} = @__held_{n}.select {{ |one| one.new_record? }} unless @__held_{n}.nil?
    return if @__rows_{n}.nil?
    kept = []
    @__rows_{n}.each_with_index {{ |row, at| kept << at if row.new_record? }}
    __keep_{n}_rows(kept) unless kept.length == @__rows_{n}.length
  end

  after_save_commit :__held_{n}_committed

  def __{n}_reset
    @__held_{n} = nil
    @{n}_loaded = false
    nil
  end
"#
    )
}

fn adds(callback: &AssociationCallback) -> bool {
    matches!(callback.kind.as_str(), "before_add" | "after_add")
}

/// The `before_add:` and `after_add:` handlers of a has_many whose adds all go through what [`expand`] writes for it.
fn add_callbacks(model: &Model, assoc: &Association) -> Option<Vec<(bool, Vec<AssociationCallbackHandler>)>> {
    let Association::HasMany { name, through: None, primary_key: None, callbacks, .. } = assoc else { return None };
    // A through collection on this one builds the join's rows without it.
    if model.associations().any(|a| matches!(a, Association::HasMany { through: Some(hop), .. } if hop == name)) {
        return None;
    }
    let adds: Vec<_> = callbacks.iter().filter(|c| adds(c)).collect();
    if adds.is_empty() {
        return None;
    }
    // Rails stops the add at a `throw :abort`, which nothing here catches.
    let throws = |handler: &AssociationCallbackHandler| match handler {
        AssociationCallbackHandler::Method(name) => !model.methods().any(|m| &m.name == name) || reaches_throw(model, name, &mut BTreeSet::new()),
        AssociationCallbackHandler::Proc { body, .. } => body.contains("throw"),
    };
    adds.into_iter()
        .map(|c| {
            let handlers = c.handlers.clone()?;
            (!handlers.iter().any(throws)).then(|| (c.kind.as_str() == "before_add", handlers))
        })
        .collect()
}

/// Whether the method, or one of the model's own it calls, throws.
fn reaches_throw(model: &Model, name: &Symbol, seen: &mut BTreeSet<Symbol>) -> bool {
    fn walk(model: &Model, e: &Expr, seen: &mut BTreeSet<Symbol>) -> bool {
        if let ExprNode::Send { recv: Some(recv), method, .. } = &*e.node
            && method.as_str() == "throw"
            && matches!(&*recv.node, ExprNode::Const { path } if path.last().is_some_and(|c| c.as_str() == "Kernel"))
        {
            return true;
        }
        if let ExprNode::Send { recv, method, .. } = &*e.node
            && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
            && (method.as_str() == "throw" || reaches_throw(model, method, seen))
        {
            return true;
        }
        let mut found = false;
        e.node.for_each_child(&mut |c| found = found || walk(model, c, seen));
        found
    }
    seen.insert(name.clone()) && model.methods().filter(|m| &m.name == name).any(|m| walk(model, &m.body, seen))
}

/// Rails keeps the last declaration of a name.
fn declared_again(body: &[ModelBodyItem], index: usize, name: &Symbol) -> bool {
    body[index + 1..].iter().any(|later| matches!(later, ModelBodyItem::Association { assoc, .. } if assoc.name() == name))
}

/// The held has_many's source with its callbacks around each add, as Rails' `replace_on_target` runs them: a created or
/// pushed record is saved between the two, and one that would not save is still added.
fn with_add_callbacks(
    src: &str,
    n: &str,
    fk: &str,
    owner: &str,
    own: &str,
    set_owner: &str,
    set_type: &str,
    callbacks: &[(bool, Vec<AssociationCallbackHandler>)],
) -> String {
    let (mut before, mut after, mut procs) = (String::new(), String::new(), String::new());
    let mut count = 0;
    for (is_before, handlers) in callbacks {
        let calls = if *is_before { &mut before } else { &mut after };
        for handler in handlers {
            match handler {
                AssociationCallbackHandler::Method(name) => calls.push_str(&format!("    {name}(record)\n")),
                AssociationCallbackHandler::Proc { owner, record, body } => {
                    calls.push_str(&format!("    __{n}_callback_{count}(self, record)\n"));
                    procs.push_str(&format!("  def __{n}_callback_{count}({owner}, {record})\n    {body}\n  end\n\n"));
                    count += 1;
                }
            }
        }
    }
    let push = src.find(&format!("  def __push_{n}(record)\n")).expect("the held source pushes");
    let rest = src.find(&format!("  def __{n}_update(attrs)\n")).expect("the held source updates in place");
    let head = src[..push].replacen(&format!("def __hold_{n}("), &format!("def __keep_{n}("), 1);
    // A record held already stays one: Rails finds it in the target.
    let add = format!("    @__held_{n} << record\n");
    assert!(head.contains(&add), "the held list's add moved");
    let head = head.replacen(&add, &format!("    @__held_{n} << record unless @__held_{n}.any? {{ |held| held.equal?(record) }}\n"), 1);
    let saved_owner = "    raise ActiveRecord::RecordNotSaved, \"You cannot call create unless the parent is saved\" if new_record?\n";
    let adopt = if set_owner.is_empty() { format!("record.{fk} = id\n{set_type}") } else { format!("{}{set_type}", set_owner.trim_start()) };
    format!(
        "{head}{procs}  def __adding_{n}(record)\n{before}    nil\n  end\n\n  def __added_{n}(record)\n{after}    nil\n  end\n\n  \
         def __own_{n}(record)\n{own}    record\n  end\n\n  \
         def __hold_{n}(record)\n    __adding_{n}(record)\n    __keep_{n}(record)\n    __added_{n}(record)\n    record\n  end\n\n  \
         def __create_{n}(record)\n{saved_owner}    {owner}.transaction do\n      __adding_{n}(record)\n      {adopt}      saved = record.save\n      __keep_{n}(record)\n      __added_{n}(record)\n      raise ActiveRecord::Rollback unless saved\n    end\n    record\n  end\n\n  \
         def __create_bang_{n}(record)\n{saved_owner}    {owner}.transaction do\n      __adding_{n}(record)\n      {adopt}      record.save!\n      __keep_{n}(record)\n      __added_{n}(record)\n    end\n    record\n  end\n\n  \
         def __push_{n}(record)\n    __push_all_{n}([record])\n  end\n\n  \
         def __push_all_{n}(records)\n    if new_record?\n      records.each do |record|\n        __adding_{n}(record)\n        __keep_{n}(record)\n        __added_{n}(record)\n      end\n      return {n}\n    end\n    pushed = true\n    before = __held_{n}_list.dup\n    {owner}.transaction do\n      records.each do |record|\n        __adding_{n}(record)\n        {adopt}        if pushed\n          pushed = record.save\n          @{n}_loaded = false\n        end\n        __keep_{n}(record) unless pushed\n        __added_{n}(record)\n      end\n      raise ActiveRecord::Rollback unless pushed\n    end\n    return {n} if pushed\n    @__held_{n} = before + records.reject {{ |record| before.any? {{ |held| held.equal?(record) }} }}\n    nil\n  end\n\n{}",
        &src[rest..]
    )
}

/// The writer on a new owner, which keeps what it holds already: Rails adds only the records that are not there.
fn kept_by_writer(writer: &str, n: &str) -> String {
    let all = format!("      @__held_{n} = nil\n      records.each {{ |record| __push_{n}(record) }}\n");
    assert!(writer.contains(&all), "the writer's new-owner branch moved");
    // What a callback reads of the association no longer has the records just removed.
    let adds = "      records.each do |record|\n        next if !record.new_record? && current";
    assert!(writer.contains(adds), "the writer's adds moved");
    let writer = writer.replacen(adds, &format!("      @{n}_loaded = false\n{adds}"), 1);
    writer.replacen(
        &all,
        &format!(
            "      before = __held_{n}_list\n      stay = before.select {{ |h| records.any? {{ |record| record.equal?(h) || (!record.new_record? && record.id == h.id) }} }}\n      @__held_{n} = stay.empty? ? nil : stay\n      records.each {{ |record| __push_{n}(record) unless before.any? {{ |h| h.equal?(record) || (!record.new_record? && record.id == h.id) }} }}\n"
        ),
        1,
    )
}

fn callback_dropped(name: &Symbol, callback: &AssociationCallback) -> crate::diagnostic::Diagnostic {
    let mut diagnostic = crate::diagnostic::Diagnostic::unsupported(
        callback.span,
        None,
        format!("has_many :{name}, {}:", callback.kind),
        "this association option is not modelled and is ignored",
    );
    diagnostic.severity = crate::diagnostic::Severity::Warning;
    diagnostic
}

/// Reports, and takes off its has_many, each callback no target runs, so that `check` says so with no target chosen.
/// What stays is left to [`expand`], or to [`dropped_callbacks`] where the target has no such expansion.
pub(crate) fn report_callbacks_no_target_runs(app: &mut App) {
    for model in &mut app.models {
        if !model.associations().any(|a| matches!(a, Association::HasMany { callbacks, .. } if !callbacks.is_empty())) {
            continue;
        }
        let snapshot = model.clone();
        for (index, item) in model.body.iter_mut().enumerate() {
            let ModelBodyItem::Association { assoc, .. } = item else { continue };
            let runs = add_callbacks(&snapshot, assoc).is_some();
            let Association::HasMany { name, callbacks, .. } = assoc else { continue };
            if declared_again(&snapshot.body, index, name) {
                callbacks.clear();
                continue;
            }
            callbacks.retain(|callback| {
                let kept = runs && adds(callback);
                if !kept {
                    super::prism::push(callback_dropped(name, callback));
                }
                kept
            });
        }
    }
}

/// The has_many names a callback lambda adds to: its body is source here, which [`used_names`] cannot walk.
fn names_in_callbacks(app: &App) -> BTreeSet<String> {
    static ADDS: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\.(\w+)(?:\.(?:build|create!?|update)\b|\s*<<)").expect("literal pattern"));
    let mut out = BTreeSet::new();
    for assoc in app.models.iter().flat_map(|m| m.associations()) {
        let Association::HasMany { callbacks, .. } = assoc else { continue };
        for handler in callbacks.iter().flat_map(|c| c.handlers.iter().flatten()) {
            if let AssociationCallbackHandler::Proc { body, .. } = handler {
                out.extend(ADDS.captures_iter(body).map(|c| c[1].to_string()));
            }
        }
    }
    out
}

/// Whether a model freezes a record of its own (`after_initialize { freeze if new_record? }`), or a module it may include does.
fn freezes_itself(app: &App) -> bool {
    fn freezes(e: &Expr) -> bool {
        let mut found = matches!(&*e.node, ExprNode::Send { recv, method, args, .. }
            if method.as_str() == "freeze" && args.is_empty() && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)));
        e.node.for_each_child(&mut |c| found = found || freezes(c));
        found
    }
    app.models.iter().flat_map(|model| &model.body).any(|item| match item {
        ModelBodyItem::Method { method, .. } => freezes(&method.body),
        ModelBodyItem::Unknown { expr, .. } => freezes(expr),
        _ => false,
    }) || app.library_classes.iter().any(|lc| lc.methods().any(|m| freezes(&m.body)))
}

/// The `belongs_to` by which `__own_<list>` gives a record its owner, where Rails finds the list an inverse.
pub(crate) fn owner_given(model: &Model, list: &crate::ident::Symbol) -> Option<crate::ident::Symbol> {
    fn given(e: &Expr) -> Option<crate::ident::Symbol> {
        match &*e.node {
            ExprNode::Assign { target: LValue::Attr { name, .. }, value } if matches!(&*value.node, ExprNode::SelfRef) => return Some(name.clone()),
            ExprNode::Send { recv: Some(_), method, args, .. } if matches!(args.as_slice(), [given] if matches!(&*given.node, ExprNode::SelfRef)) => {
                return method.as_str().strip_suffix('=').map(crate::ident::Symbol::from);
            }
            _ => {}
        }
        let mut found = None;
        e.node.for_each_child(&mut |child| {
            if found.is_none() {
                found = given(child);
            }
        });
        found
    }
    let own = format!("__own_{list}");
    model.methods().find(|m| m.name.as_str() == own).and_then(|m| given(&m.body))
}

/// The rest, for a target that does not expand them.
pub(crate) fn dropped_callbacks(app: &App, expands: bool) -> Vec<crate::diagnostic::Diagnostic> {
    let mut out = Vec::new();
    for model in &app.models {
        for assoc in model.associations() {
            let Association::HasMany { name, callbacks, .. } = assoc else { continue };
            if expands && model.methods().any(|m| m.name.as_str() == format!("__adding_{name}")) {
                continue;
            }
            out.extend(callbacks.iter().map(|callback| callback_dropped(name, callback)));
        }
    }
    out
}

pub(crate) fn expand(app: &mut App) {
    // A has_many app code assigns (`owner.tasks = records`, or `Owner.new(tasks: records)`) holds too: a new owner
    // holds what it's handed, and the writer pushes through `__push_<name>`.
    let mut assigned = super::has_one_write::assigned_names(app);
    assigned.extend(attribute_keys(app));
    // `owner.items.replace(records)` is the same writer (`lower::scope_chain`).
    assigned.extend(started_names(app, &["replace"]));
    let mut used = used_names(app);
    used.extend(assigned.iter().cloned());
    used.extend(names_in_callbacks(app));
    used.extend(started_names(app, &STARTS));
    let mut started = used.clone();
    started.extend(started_names(app, &CREATES));
    if started.is_empty() && !app.models.iter().any(|m| m.associations().any(|a| matches!(a, Association::HasMany { callbacks, .. } if !callbacks.is_empty()))) {
        return;
    }
    // The through lists that hold what is started on them, for their signatures below.
    let mut joined: Vec<(ClassId, String, ClassId, ClassId)> = Vec::new();
    let snapshot = app.models.clone();
    // The generated methods' signatures: their calls are written after
    // analysis (`lower::scope_chain`), so no call site types `record`.
    let mut signatures: Vec<(crate::ident::ClassId, String, crate::ident::ClassId, bool)> = Vec::new();
    let mut called_back: Vec<(crate::ident::ClassId, String, crate::ident::ClassId)> = Vec::new();
    let scopes_without_inverse = app.scopes_without_inverse;
    let freezes = freezes_itself(app);
    // The lists that give what they make its owner, with those that only save it and hold none of it.
    let mut owning: Vec<(crate::ident::ClassId, String, crate::ident::ClassId)> = Vec::new();
    for model in &mut app.models {
        let mut inserts: Vec<(usize, Vec<ModelBodyItem>)> = Vec::new();
        for (index, item) in model.body.iter().enumerate() {
            let ModelBodyItem::Association { assoc, .. } = item else { continue };
            // Not an earlier declaration of a name declared again: Rails keeps the last.
            let last = !model.body[index + 1..]
                .iter()
                .any(|later| matches!(later, ModelBodyItem::Association { assoc: a, .. } if a.name() == assoc.name()));
            // Not every invalid target: Rails' association_valid? lets a persisted one with nothing to save stay referenced.
            // A through collection's writer stages its targets for the save (`lower::model_to_library::associations`):
            // the owner validates them with itself, as Rails' has_many `validate: true` default does ("Tags is invalid"),
            // once per pass: Rails' `define_non_cyclic_method` stops a reciprocal pair (`a.tags = [t]`, `t.articles = [a]`)
            // validating each other without end.
            if let Association::HasMany { name, target, through: Some(_), .. } = assoc
                && started.contains(name.as_str())
                && snapshot.iter().any(|m| &m.name == target)
                && !model.methods().any(|m| m.name.as_str() == format!("__staged_{name}_valid"))
                && last
            {
                let n = name.as_str();
                let src = if let Some(join) = plain_join(&snapshot, model, assoc) {
                    let mut held = held_through_source(n, &join);
                    // Nested attributes autosave the list: theirs is the check, and their save comes before the new records'.
                    if model.methods().any(|m| m.name.as_str() == format!("__nested_{n}_save")) {
                        held = held.replacen(&format!("  validate :__staged_{n}_valid\n"), "", 1).replacen(
                            &format!("  after_create :__held_{n}_created\n"),
                            &format!("  after_create :__nested_{n}_save\n  after_create :__held_{n}_created\n"),
                            1,
                        ).replacen(
                            &format!("  after_update :__held_{n}_save\n"),
                            &format!("  after_update :__nested_{n}_save\n  after_update :__held_{n}_save\n"),
                            1,
                        );
                    }
                    let src = format!("class Generated{held}end\n");
                    joined.push((model.name.clone(), n.to_string(), target.clone(), join.join));
                    src
                } else {
                    format!(
                        "class Generated\n  def __staged_{n}_valid\n    return unless @{n}_stale\n    return if @__staged_{n}_validating\n    @__staged_{n}_validating = true\n    begin\n      invalid = false\n      (@{n}_cache || []).each do |child|\n        next if child.destroyed? || (!new_record? && !child.new_record?)\n        next if child.valid?\n        invalid = true if child.new_record? || child.has_changes_to_save?\n      end\n      errors.add(:{n}, :invalid) if invalid\n    ensure\n      @__staged_{n}_validating = false\n    end\n  end\n\n  validate :__staged_{n}_valid\nend\n"
                    )
                };
                if let Some(items) = super::validates_with::ingest_source(&src, &model.name) {
                    inserts.push((index + 1, items));
                }
                continue;
            }
            let Association::HasMany {
                name, target, foreign_key, through: None, as_interface, dependent, scope, inverse_of, ..
            } = assoc
            else {
                continue;
            };
            if !last {
                continue;
            }
            let adds = add_callbacks(model, assoc);
            // Only an app model: a gem's (`Doorkeeper::Application`) has no
            // `save` here to call.
            if (!started.contains(name.as_str()) && adds.is_none()) || !snapshot.iter().any(|m| &m.name == target) {
                continue;
            }
            let hold = format!("__hold_{}", name.as_str());
            if model.methods().any(|m| m.name.as_str().starts_with(&hold) || m.name.as_str() == format!("__push_{name}")) {
                continue;
            }
            // The target's `belongs_to` on the same key, set to the owner as
            // Rails sets the inverse, so a required one holds before the save.
            // The polymorphic one of an `as:` list too, which writes its type.
            let inverse = snapshot.iter().find(|m| &m.name == target).and_then(|t| {
                t.associations().find_map(|a| match a {
                    Association::BelongsTo { name: bt, foreign_key: fk, polymorphic, .. }
                        if fk == foreign_key && (!polymorphic || as_interface.as_ref() == Some(bt)) =>
                    {
                        Some(bt.as_str().to_string())
                    }
                    _ => None,
                })
            });
            let set_type = as_interface
                .as_ref()
                .map(|i| format!("      record.{i}_type = \"{}\"\n", model.name.0.as_str()))
                .unwrap_or_default();
            let n = name.as_str();
            let fk = foreign_key.as_str();
            let key = assoc.owner_key();
            // A new owner's `primary_key:` column may be set already, and finds rows then.
            let unkeyed = if key.as_str() == "id" { "new_record?".to_string() } else { format!("new_record? && {key}.nil?") };
            // Of such an owner's list, a record saved elsewhere waits too until its row has the key; in memory it may have it already,
            // from its `belongs_to`.
            let (waits, stays, destroys) = if key.as_str() == "id" {
                ("record.new_record?".to_string(), "h.new_record?", "")
            } else {
                (
                    format!("record.new_record? || (new_record? && record.{fk}_in_database != {key})"),
                    "(new_record? || h.new_record?)",
                    "        record.destroy if record.persisted?\n",
                )
            };
            // The record is this owner's, whatever key or owner the caller gave it. Where Rails finds no inverse (`inverse_of: false`, or a
            // scope in an app of before 7.0) it has the owner's key alone: with a new owner on it, its own save would save that one too.
            let mut unscoped = assoc.clone();
            if let Association::HasMany { scope, .. } = &mut unscoped {
                *scope = None;
            }
            let inverted = match (inverse_of, as_interface) {
                (Some(named), _) => inverse.as_deref() == Some(named.as_str()),
                _ if scope.is_some() && scopes_without_inverse => false,
                (None, Some(_)) => {
                    polymorphic_inverse(&snapshot, &unscoped).is_some() && !super::nested_attributes::inverse_off(model, name, &app.sources)
                }
                (None, None) => snapshot
                    .iter()
                    .find(|m| &m.name == target)
                    .is_some_and(|t| super::nested_attributes::inverse_name(model, name, foreign_key, None, t, &app.sources).is_some()),
            };
            let given = inverse.as_ref().filter(|_| inverted);
            // On a saved owner the list's own key is stored after it: the writer stores the id, where the list may have a `primary_key:`.
            let seat = if as_interface.is_some() { given } else { inverse.as_ref() };
            let seat = seat.map(|bt| format!("      record.{bt} = self\n")).unwrap_or_default();
            // A held child is checked as Rails checks it with the inverse
            // set: its `belongs_to`'s "must exist" reads the key, which the
            // save sets, so that error alone doesn't make it invalid.
            let counts = match given {
                Some(bt) => format!("      child.errors.each {{ |error| invalid = true unless error.attribute.to_s == \"{bt}\" }}\n"),
                None => "      invalid = true\n".to_string(),
            };
            let mut own = match given {
                Some(bt) => format!("    record.{bt} = self\n"),
                None => set_type.replacen("  ", "", 1),
            };
            if !inverted || key.as_str() != "id" {
                own.push_str(&format!("    record.{fk} = {key}\n"));
            }
            // Rails gives a record its owner before its `after_initialize`, which may freeze it: by then it has the key it was made with.
            if freezes {
                own = own.lines().map(|line| format!("{line} unless record.frozen?\n")).collect();
            }
            // Again as the list takes it, as Rails sets the inverse: a block may have given the record another owner since.
            let seated = if inverted { own.as_str() } else { "" };
            let typed = set_type.replacen("      record", "        child", 1);
            // `find_or_create_by`, `create_or_find_by`, `where(…).create`: the record is saved at once, and its owner's all the same.
            if !used.contains(n) && adds.is_none() {
                let src = format!("class Generated\n  def __own_{n}(record)\n{own}    record\n  end\nend\n");
                if let Some(items) = super::validates_with::ingest_source(&src, &model.name) {
                    inserts.push((index + 1, items));
                    owning.push((model.name.clone(), format!("__own_{n}"), target.clone()));
                }
                continue;
            }
            // The model by name, not `self.class`: Spinel loses a local a
            // block assigns when the block raises out of a `self.class` call
            // (matz/spinel#10291).
            let owner = model.name.0.as_str();
            // The loaded records are read from `@{n}_cache`, not through
            // `{n}_target`: the lowering adds that reader only after
            // analysis, so the analyzer could not type the call (#2722).
            // It reads the same ivar, and the ruby family's lazy cache
            // pass still turns the read into its getter.
            // Only an autosaving association reads the mark: Rails saves a marked built record of any other.
            let autosaves = model.methods().any(|m| m.name.as_str() == format!("__autosave_{n}_save"));
            let (skip_marked, drop_marked) = if autosaves {
                (
                    "      next if child.marked_for_destruction?\n".to_string(),
                    format!("      @__held_{n} = __held_{n}_list.reject {{ |record| record.marked_for_destruction? }}\n"),
                )
            } else {
                (String::new(), String::new())
            };
            // An autosaved child's own messages, as Rails imports them, not "is invalid".
            let (counts, added) = if autosaves {
                let skip = given
                    .map(|bt| format!("        next if attribute == \"{bt}\" && error.type.to_s == \"blank\"\n"))
                    .unwrap_or_default();
                (super::nested_attributes::copied_errors(n, &super::nested_attributes::humanize(n), &skip), "    added = []\n")
            } else {
                (counts, "")
            };
            let src = format!(
                "class Generated\n  def __hold_{n}(record)\n{seated}    @__held_{n} = [] if @__held_{n}.nil?\n    @__held_{n} << record\n    if @{n}_loaded\n      loaded = @{n}_cache\n      unless loaded.any? {{ |c| c.equal?(record) }}\n        cache = []\n        loaded.each {{ |c| cache << c }}\n        cache << record\n        @{n}_cache = cache\n      end\n    end\n    record\n  end\n\n  def __push_{n}(record)\n    if new_record?\n      __hold_{n}(record)\n      {n}\n    else\n{seat}      record.{fk} = {key}\n{set_type}      return __stay_{n}([record]) unless record.save\n      @{n}_loaded = false\n      {n}\n    end\n  end\n\n  def __own_{n}(record)\n{own}    record\n  end\n\n  def __save_new_{n}(record, bang)\n    @__saving_{n} = record\n    saved = true\n    begin\n      if bang\n        record.save!\n      else\n        saved = record.save\n      end\n    ensure\n      @__saving_{n} = nil\n    end\n    read = record.persisted? && @{n}_loaded && @{n}_cache.any? {{ |row| row.id == record.id }}\n    __hold_{n}(record) unless read\n    saved\n  end\n\n  def __stay_{n}(records)\n    records.each do |record|\n      next if !record.new_record? || __held_{n}_list.any? {{ |held| held.equal?(record) }}\n      __hold_{n}(record)\n    end\n    nil\n  end\n\n  def __push_all_{n}(records)\n    if new_record?\n      records.each {{ |record| __push_{n}(record) }}\n      return {n}\n    end\n    pushed = true\n    {owner}.transaction do\n      records.each do |record|\n        next unless __push_{n}(record).nil?\n        pushed = false\n        raise ActiveRecord::Rollback\n      end\n    end\n    pushed ? {n} : __stay_{n}(records)\n  end\n\n  def __{n}_update(attrs)\n    records = {n}\n    records.each {{ |record| record.update(attrs) }}\n    records\n  end\n\n  def __held_{n}_list\n    @__held_{n}.nil? ? [] : @__held_{n}\n  end\n\n  def __held_{n}_unsaved\n    unsaved = __held_{n}_list.select {{ |record| {waits} }}\n    return unsaved unless {n}_loaded?\n    loaded = @{n}_cache\n    unsaved.reject {{ |record| loaded.any? {{ |c| c.equal?(record) }} }}\n  end\n\n  def __{n}_first(rel)\n    return __held_{n}_list.first if {unkeyed}\n    unsaved = __held_{n}_unsaved\n    return rel.first if unsaved.empty?\n    found = rel.first\n    found.nil? ? unsaved.first : found\n  end\n\n  def __{n}_last(rel)\n    return __held_{n}_list.last if {unkeyed}\n    unsaved = __held_{n}_unsaved\n    unsaved.empty? ? rel.last : unsaved.last\n  end\n\n  def __{n}_first_n(rel, count)\n    return __held_{n}_list.first(count < 0 ? 0 : count) if new_record? && {key}.nil?\n    found = rel.first(count)\n    return found if @__held_{n}.nil?\n    __held_{n}_unsaved.each {{ |record| found << record if found.length < count }}\n    found\n  end\n\n  def __{n}_last_n(rel, count)\n    return __held_{n}_list.last(count) if new_record? && {key}.nil?\n    return rel.last(count) if @__held_{n}.nil?\n    unsaved = __held_{n}_unsaved\n    return unsaved.last(count) if unsaved.length >= count\n    found = rel.last(count - unsaved.length)\n    unsaved.each {{ |record| found << record }}\n    found\n  end\n\n  def __{n}_size(rel)\n    return __held_{n}_list.size if {unkeyed}\n    rel.size + __held_{n}_unsaved.size\n  end\n\n  def __{n}_length(rel)\n    return __held_{n}_list.size if {unkeyed}\n    rel.length + __held_{n}_unsaved.size\n  end\n\n  def __{n}_empty?(rel)\n    return __held_{n}_list.empty? if {unkeyed}\n    __held_{n}_unsaved.empty? && rel.empty?\n  end\n\n  def __{n}_any?(rel)\n    return !__held_{n}_list.empty? if {unkeyed}\n    !__held_{n}_unsaved.empty? || rel.any?\n  end\n\n  def __{n}_destroy_all(rel)\n    if {unkeyed}\n      destroyed = __held_{n}_list\n      destroyed.each {{ |record| record.destroy if record.persisted? }}\n    else\n      unsaved = __held_{n}_unsaved\n      destroyed = rel.destroy_all\n      unsaved.each do |record|\n{destroys}        destroyed << record unless destroyed.any? {{ |gone| gone.equal?(record) }}\n      end\n    end\n    @__held_{n} = nil\n    @{n}_loaded = false\n    destroyed\n  end\n\n  def __{n}_reset\n    @__held_{n} = nil\n    @{n}_loaded = false\n    @{n}_cache = nil\n    nil\n  end\n\n  def __held_{n}_valid\n    return if @__held_{n}.nil?\n    invalid = false\n{added}    __held_{n}_list.each do |child|\n      next if child.destroyed? || (!new_record? && !child.new_record?)\n{skip_marked}      next if child.valid?\n{counts}    end\n    errors.add(:{n}, :invalid) if invalid\n  end\n\n  validate :__held_{n}_valid\n\n  def __held_{n}_save\n    return if @__held_{n}.nil? || @__held_{n}_saving\n    @__held_{n}_saving = true\n    begin\n{drop_marked}      __held_{n}_list.each do |child|\n        next if child.destroyed? || (!previously_new_record? && !child.new_record?)\n        child.{fk} = {key}\n{typed}        child.save!\n      end\n    ensure\n      @__held_{n}_saving = false\n    end\n  end\n\n  after_create :__held_{n}_save\n  after_update :__held_{n}_save\n\n  def __held_{n}_committed\n    return if @__held_{n}.nil?\n    left = @__held_{n}.select {{ |record| record.new_record? }}\n    @__held_{n} = left.empty? ? nil : left\n  end\n\n  after_save_commit :__held_{n}_committed\nend\n"
            );
            let src = match &adds {
                Some(callbacks) => {
                    with_add_callbacks(&src, n, fk, owner, &own, &seat, &set_type, callbacks)
                }
                None => src,
            };
            let writer = format!("{n}=");
            let writes = assigned.contains(n)
                && scope.is_none()
                && !matches!(dependent, Dependent::DestroyAsync)
                && !model.methods().any(|m| m.name.as_str() == writer);
            let src = if writes {
                let remove = match dependent {
                    Dependent::Destroy => "        old.destroy!\n".to_string(),
                    Dependent::Delete | Dependent::DeleteAll => "        old.delete\n".to_string(),
                    // Rails nullifies with a scoped `update_all`, leaving the
                    // loaded record as it was: a rolled-back replacement
                    // keeps its key, and so does a removed one in memory.
                    _ => {
                        let t = target.0.as_str();
                        match as_interface {
                            Some(i) => format!("        {t}.where(id: old.id).update_all({fk}: nil, {i}_type: nil)\n"),
                            None => format!("        {t}.where(id: old.id).update_all({fk}: nil)\n"),
                        }
                    }
                };
                let writer_src = format!(
                    "  def {n}=(records)\n    if {unkeyed}\n      @__held_{n} = nil\n      records.each {{ |record| __push_{n}(record) }}\n      return records\n    end\n    held = __held_{n}_list\n    current = {n}\n    {owner}.transaction do\n      current.each do |old|\n        next if records.any? {{ |record| record.id == old.id }}\n{remove}      end\n      records.each do |record|\n        next if !record.new_record? && current.any? {{ |old| old.id == record.id }}\n        next if record.new_record? && held.any? {{ |h| h.equal?(record) }}\n        if __push_{n}(record).nil?\n          raise ActiveRecord::RecordNotSaved, \"Failed to replace {n} because one or more of the new records could not be saved.\"\n        end\n      end\n    end\n    kept = __held_{n}_list.select {{ |h| {stays} && records.any? {{ |record| record.equal?(h) }} }}\n    @__held_{n} = kept.empty? ? nil : kept\n    @{n}_cache = records.dup\n    @{n}_loaded = true\n    records\n  end\nend\n"
                );
                let writer_src = if adds.is_some() { kept_by_writer(&writer_src, n) } else { writer_src };
                format!("{}\n{writer_src}", src.strip_suffix("end\n").unwrap_or(&src))
            } else {
                src
            };
            if let Some(mut items) = super::validates_with::ingest_source(&src, &model.name) {
                // The association's own writer, not an app def overriding
                // it (`diagnostics::overridden_synthesized_accessors`).
                for item in &mut items {
                    if let ModelBodyItem::Method { method, .. } = item
                        && method.name.as_str() == writer
                    {
                        method.name_span = crate::span::Span::synthetic();
                    }
                }
                inserts.push((index + 1, items));
                signatures.push((model.name.clone(), n.to_string(), target.clone(), adds.is_some()));
                owning.push((model.name.clone(), format!("__own_{n}"), target.clone()));
                if adds.is_some() {
                    called_back.push((model.name.clone(), n.to_string(), target.clone()));
                }
            }
        }
        for (at, items) in inserts.into_iter().rev() {
            for (k, item) in items.into_iter().enumerate() {
                model.body.insert(at + k, item);
            }
        }
    }
    // A list declared again below a class that declares it: Rails keeps one callback of a name, in the place of its last
    // declaration. The methods of the class below take a name of their own, and the callback above finds nothing to do there.
    let callbacks = |model: &Model| -> BTreeSet<Symbol> {
        let targets = model.body.iter().filter_map(|item| match item {
            ModelBodyItem::Callback { callback, .. } => callback.targets.first(),
            _ => None,
        });
        targets.filter(|name| name.as_str().starts_with("__held_")).cloned().collect()
    };
    // One the class below has no use for, of a list it keeps in another way (its own rows, where a class above has a join's), would
    // save that list as the class above does.
    let unheard: Vec<Vec<Symbol>> = app
        .models
        .iter()
        .map(|model| {
            let own = callbacks(model);
            let above: BTreeSet<Symbol> = lineage(&app.models, model).skip(1).flat_map(callbacks).collect();
            let kept = model.associations().map(|a| a.name()).filter(|name| own.contains(&Symbol::from(format!("__held_{name}_save"))));
            kept.map(|name| Symbol::from(format!("__held_{name}_created"))).filter(|name| above.contains(name) && !own.contains(name)).collect()
        })
        .collect();
    let again: Vec<Vec<(Symbol, usize)>> = app
        .models
        .iter()
        .map(|model| {
            let above: Vec<BTreeSet<Symbol>> = lineage(&app.models, model).skip(1).map(callbacks).collect();
            let times = |name: &Symbol| above.iter().filter(|names| names.contains(name)).count();
            callbacks(model).into_iter().map(|name| (name.clone(), times(&name))).filter(|(_, times)| *times > 0).collect()
        })
        .collect();
    for (model, unheard) in app.models.iter_mut().zip(unheard).filter(|(_, unheard)| !unheard.is_empty()) {
        let nothing: String = unheard.iter().map(|name| format!("  def {name}\n    nil\n  end\n\n")).collect();
        model.body.extend(super::validates_with::ingest_source(&format!("class Generated\n{nothing}end\n"), &model.name).unwrap_or_default());
    }
    for (model, again) in app.models.iter_mut().zip(again) {
        for (name, times) in again {
            let nth = |n: usize| if n == 0 { name.clone() } else { Symbol::from(format!("{name}_{n}")) };
            for item in &mut model.body {
                match item {
                    ModelBodyItem::Callback { callback, .. } => {
                        callback.targets.iter_mut().filter(|target| **target == name).for_each(|target| *target = nth(times));
                    }
                    ModelBodyItem::Method { method, .. } if method.name == name => method.name = nth(times),
                    _ => {}
                }
            }
            let nothing: String = (0..times).map(|n| format!("  def {}\n    nil\n  end\n\n", nth(n))).collect();
            model.body.extend(super::validates_with::ingest_source(&format!("class Generated\n{nothing}end\n"), &model.name).unwrap_or_default());
        }
    }
    let param = |name: &str, ty: crate::ty::Ty| crate::ty::Param {
        name: Symbol::from(name),
        ty: ty.into(),
        kind: crate::ty::ParamKind::Required,
    };
    let method = |params: Vec<crate::ty::Param>, ret: crate::ty::Ty| {
        crate::ty::Ty::Fn(Box::new(crate::ty::FnTy { params: params.into(), block: None, ret: ret.into(), effects: Default::default() }))
    };
    for (model, name, target, join) in joined {
        let class = |id: ClassId| crate::ty::Ty::Class { id, args: vec![].into() };
        let list = |elem: crate::ty::Ty| crate::ty::Ty::Array { elem: elem.into() };
        let (record, row) = (class(target), class(join));
        let (int, bool, nil) = (crate::ty::Ty::Int, crate::ty::Ty::Bool, crate::ty::Ty::Nil);
        let table = app.rbs_signatures.entry(model).or_default();
        for (method_name, params, ret) in [
            (format!("__known_{name}"), vec![], list(record.clone())),
            (format!("__unsaved_{name}"), vec![], list(record.clone())),
            (format!("__hold_{name}"), vec![param("record", record.clone())], record.clone()),
            (format!("__give_{name}"), vec![param("record", record.clone())], record.clone()),
            (format!("__add_{name}"), vec![param("record", record.clone()), param("started", bool.clone())], nil.clone()),
            (format!("__new_{name}_row"), vec![], row),
            (format!("__row_{name}"), vec![param("record", record.clone())], int.clone()),
            (format!("__write_{name}"), vec![param("at", int.clone())], nil.clone()),
            (format!("__join_{name}"), vec![param("record", record.clone())], nil.clone()),
            (format!("__let_go_{name}"), vec![param("records", list(record.clone()))], nil.clone()),
            (format!("__forget_{name}_rows"), vec![], nil.clone()),
            (format!("__keep_{name}_rows"), vec![param("kept", list(int))], nil),
        ] {
            table.insert(Symbol::from(method_name), method(params, ret));
        }
        // The runtime's (`connection.rb`), which the analyzer does not read. One for every list of the model, so not one's type.
        let given = vec![param("name", crate::ty::Ty::Sym), param("record", crate::ty::Ty::Untyped), param("bang", crate::ty::Ty::Bool)];
        table.insert(Symbol::from("_save_in_list"), method(given, crate::ty::Ty::Bool));
    }
    for (model, own, target) in owning {
        let record = crate::ty::Ty::Class { id: target, args: vec![].into() };
        let given = crate::ty::Param { name: Symbol::from("record"), ty: record.clone().into(), kind: crate::ty::ParamKind::Required };
        let ty = crate::ty::FnTy { params: vec![given].into(), block: None, ret: record.into(), effects: Default::default() };
        app.rbs_signatures.entry(model).or_default().insert(Symbol::from(own), crate::ty::Ty::Fn(Box::new(ty)));
    }
    for (model, name, target) in called_back {
        let record = crate::ty::Ty::Class { id: target, args: vec![].into() };
        let takes = |ret: crate::ty::Ty| crate::ty::Ty::Fn(Box::new(crate::ty::FnTy {
            params: vec![crate::ty::Param {
                name: crate::ident::Symbol::from("record"),
                ty: record.clone().into(),
                kind: crate::ty::ParamKind::Required,
            }]
            .into(),
            block: None,
            ret: ret.into(),
            effects: Default::default(),
        }));
        let table = app.rbs_signatures.entry(model).or_default();
        for kept in ["keep", "create", "create_bang"] {
            table.insert(crate::ident::Symbol::from(format!("__{kept}_{name}")), takes(record.clone()));
        }
        for around in ["adding", "added"] {
            table.insert(crate::ident::Symbol::from(format!("__{around}_{name}")), takes(crate::ty::Ty::Nil));
        }
    }
    for (model, name, target, called_back) in signatures {
        let relation = crate::ty::Ty::Relation { of: target.clone() };
        let record = crate::ty::Ty::Class { id: target, args: vec![].into() };
        let takes = |ret: crate::ty::Ty| crate::ty::Ty::Fn(Box::new(crate::ty::FnTy {
            params: vec![crate::ty::Param {
                name: crate::ident::Symbol::from("record"),
                ty: record.clone().into(),
                kind: crate::ty::ParamKind::Required,
            }]
            .into(),
            block: None,
            ret: ret.into(),
            effects: Default::default(),
        }));
        let table = app.rbs_signatures.entry(model).or_default();
        table.insert(crate::ident::Symbol::from(format!("__hold_{name}")), takes(record.clone()));
        if !called_back {
            let saves = vec![param("record", record.clone()), param("bang", crate::ty::Ty::Bool)];
            table.insert(crate::ident::Symbol::from(format!("__save_new_{name}")), method(saves, crate::ty::Ty::Bool));
        }
        // Not the record: `<<` answers the association (the body's last read, the reader's Array), and a declared
        // record had Spinel unbox that Array as one. Nil when a persisted owner's save of it fails, as Rails' `<<` is.
        let pushed = crate::ty::Ty::Union {
            variants: vec![crate::ty::Ty::Array { elem: record.clone().into() }, crate::ty::Ty::Nil].into(),
        };
        table.insert(crate::ident::Symbol::from(format!("__push_{name}")), takes(pushed.clone()));
        // `<<` with an Array adds each element (`concat(records.flatten)`).
        table.insert(
            crate::ident::Symbol::from(format!("__push_all_{name}")),
            crate::ty::Ty::Fn(Box::new(crate::ty::FnTy {
                params: vec![crate::ty::Param {
                    name: crate::ident::Symbol::from("records"),
                    ty: crate::ty::Ty::Array { elem: record.clone().into() }.into(),
                    kind: crate::ty::ParamKind::Required,
                }]
                .into(),
                block: None,
                ret: pushed.into(),
                effects: Default::default(),
            })),
        );
        // `owner.items.update(attrs)` — Rails' `CollectionProxy#update`
        // updates every record the association holds and answers them.
        table.insert(
            crate::ident::Symbol::from(format!("__{name}_update")),
            crate::ty::Ty::Fn(Box::new(crate::ty::FnTy {
                params: vec![crate::ty::Param {
                    name: crate::ident::Symbol::from("attrs"),
                    ty: crate::ty::Ty::Hash {
                        key: std::sync::Arc::new(crate::ty::Ty::Sym),
                        value: std::sync::Arc::new(crate::ty::Ty::Untyped),
                    }
                    .into(),
                    kind: crate::ty::ParamKind::Required,
                }]
                .into(),
                block: None,
                ret: crate::ty::Ty::Array { elem: record.clone().into() }.into(),
                effects: Default::default(),
            })),
        );
        // The collection terminals that answer the held records too
        // (`lower::scope_chain` hands them the seeded relation).
        let on_relation = |ret: crate::ty::Ty| crate::ty::Ty::Fn(Box::new(crate::ty::FnTy {
            params: vec![crate::ty::Param {
                name: crate::ident::Symbol::from("rel"),
                ty: relation.clone().into(),
                kind: crate::ty::ParamKind::Required,
            }]
            .into(),
            block: None,
            ret: ret.into(),
            effects: Default::default(),
        }));
        let maybe = crate::ty::Ty::Union { variants: vec![record.clone(), crate::ty::Ty::Nil].into() };
        for (terminal, ret) in [
            ("first", maybe.clone()),
            ("last", maybe),
            ("size", crate::ty::Ty::Int),
            ("length", crate::ty::Ty::Int),
            ("empty?", crate::ty::Ty::Bool),
            ("any?", crate::ty::Ty::Bool),
            ("destroy_all", crate::ty::Ty::Array { elem: record.clone().into() }),
        ] {
            table.insert(crate::ident::Symbol::from(format!("__{name}_{terminal}")), on_relation(ret));
        }
        let param = |name: &str, ty: crate::ty::Ty| crate::ty::Param {
            name: crate::ident::Symbol::from(name),
            ty: ty.into(),
            kind: crate::ty::ParamKind::Required,
        };
        for terminal in ["first_n", "last_n"] {
            table.insert(
                crate::ident::Symbol::from(format!("__{name}_{terminal}")),
                crate::ty::Ty::Fn(Box::new(crate::ty::FnTy {
                    params: vec![param("rel", relation.clone()), param("count", crate::ty::Ty::Int)].into(),
                    block: None,
                    ret: crate::ty::Ty::Array { elem: record.clone().into() }.into(),
                    effects: Default::default(),
                })),
            );
        }
        table.insert(
            crate::ident::Symbol::from(format!("__{name}_reset")),
            crate::ty::Ty::Fn(Box::new(crate::ty::FnTy {
                params: vec![].into(),
                block: None,
                ret: crate::ty::Ty::Nil.into(),
                effects: Default::default(),
            })),
        );
        table.insert(
            crate::ident::Symbol::from(format!("__held_{name}_list")),
            crate::ty::Ty::Fn(Box::new(crate::ty::FnTy {
                params: vec![].into(),
                block: None,
                ret: crate::ty::Ty::Array { elem: record.clone().into() }.into(),
                effects: Default::default(),
            })),
        );
    }
}
