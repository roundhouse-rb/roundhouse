//! A has_many's `build` and `<<` from app code (#1364). Rails 8.1.4 keeps a
//! record built on, or pushed onto, an owner in the association's target:
//! the owner validates it with itself (a has_many's `validate: true`
//! default: "Tasks is invalid") and saves it after itself, with the
//! foreign key. `<<` on a persisted owner sets the key and saves the
//! record at once (an invalid one stays unsaved); on a new owner it is
//! held like a built one. A new owner's reader answers the records it
//! holds, and a record created through the association is held too, so a
//! read answers the same object. On a LOADED association the created
//! record joins the loaded target as Rails' `add_to_target` adds it, so
//! the reader that answers `@<name>_cache` shows it. A held UNSAVED one
//! stays out of that cache: the terminals and `destroy_all` reach it
//! through `__held_<name>_unsaved`, and counting it in both places would
//! count it twice.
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
//! def __tasks_update(attrs)       # a lowered `tasks.update(…)`
//! validate :__held_tasks_valid    # each held record still new is valid, else `errors.add(:tasks, :invalid)`
//! after_create :__held_tasks_save # each held record still new is saved, with the key; and after_update. Not after_save,
//!                                 # as in Rails: an `after_create` below the has_many reads the saved records
//! after_save_commit :__held_tasks_committed  # the held list cleared once the save commits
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

use std::collections::BTreeSet;

use crate::app::App;
use crate::dialect::{Association, AssociationCallback, AssociationCallbackHandler, Dependent, Model, ModelBodyItem};
use crate::expr::{Expr, ExprNode};
use crate::ident::{ClassId, Symbol};
use crate::lower::model_to_library::markers::is_abstract_class;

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
            if let ExprNode::Assign { target: crate::expr::LValue::Var { name, .. }, value } = &*e.node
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
    let mut each = |body: &Expr, out: &mut BTreeSet<String>| {
        walk(body, out);
        through_local(body, out);
    };
    for model in &app.models {
        model.methods().for_each(|m| each(&m.body, &mut out));
    }
    for controller in &app.controllers {
        controller.actions().for_each(|a| each(&a.body, &mut out));
        controller.class_methods().for_each(|m| each(&m.body, &mut out));
    }
    for lc in &app.library_classes {
        lc.methods().for_each(|m| each(&m.body, &mut out));
    }
    for view in &app.views {
        each(&view.body, &mut out);
    }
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
                            if let ExprNode::Lit { value: crate::expr::Literal::Sym { value } } = &*key.node {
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

/// A scope of `where(key: literal, …)` alone: the attributes Rails' `scope_for_create` gives a record built through it.
pub(crate) fn create_scope_entries(scope: &Expr) -> Option<&Vec<(Expr, Expr)>> {
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*scope.node else { return None };
    if method.as_str() != "where" {
        return None;
    }
    let [arg] = args.as_slice() else { return None };
    let ExprNode::Hash { entries, .. } = &*arg.node else { return None };
    let literal = |e: &Expr| {
        matches!(&*e.node, ExprNode::Lit { value: crate::expr::Literal::Str { .. } | crate::expr::Literal::Int { .. }
            | crate::expr::Literal::Sym { .. } | crate::expr::Literal::Bool { .. } | crate::expr::Literal::Nil | crate::expr::Literal::Float { .. } })
    };
    (!entries.is_empty() && entries.iter().all(|(k, v)| matches!(&*k.node, ExprNode::Lit { value: crate::expr::Literal::Sym { .. } }) && literal(v)))
        .then_some(entries)
}

/// The row that joins a has_many `through:` record to its owner: `join.<owner_fk>` names the owner,
/// `join.<source_fk>` the record.
pub(crate) struct PlainJoin {
    pub hop: Symbol,
    pub join: ClassId,
    pub owner_fk: Symbol,
    /// The join's `belongs_to` on `owner_fk`, when it declares one.
    pub owner: Option<Symbol>,
    /// The hop is `as:` this name: the row says the owner's class too.
    pub interface: Option<Symbol>,
    /// The join's `belongs_to` on `source_fk`.
    pub source: Symbol,
    pub source_fk: Symbol,
}

/// Only a plain join: the through hop a has_many of the owner's own, the source a `belongs_to` of the join. Not a scoped
/// hop: its row needs the scope's attributes. Nor an `as:` hop of a class that may not be the one Rails names in the row, its
/// owner's `base_class`: an abstract one, or one with a parent model that is not.
pub(crate) fn plain_join(models: &[Model], model: &Model, assoc: &Association) -> Option<PlainJoin> {
    let Association::HasMany { name, target, through: Some(hop), source, .. } = assoc else { return None };
    let through = model.associations().filter(|a| a.name() == hop).last()?;
    let Association::HasMany { target: join, foreign_key: owner_fk, through: None, as_interface, scope: None, .. } = through else {
        return None;
    };
    let parent = model.parent.as_ref().and_then(|p| models.iter().find(|m| &m.name == p));
    if as_interface.is_some() && (is_abstract_class(model) || parent.is_some_and(|p| !is_abstract_class(p))) {
        return None;
    }
    let wanted = source.clone().unwrap_or_else(|| Symbol::from(crate::naming::singularize(name.as_str())));
    let of_join: Vec<&Association> = models.iter().find(|m| &m.name == join)?.associations().collect();
    let owner = of_join.iter().rev().find_map(|a| match a {
        Association::BelongsTo { name, foreign_key, polymorphic: false, .. } if foreign_key == owner_fk => Some(name.clone()),
        _ => None,
    });
    match of_join.into_iter().filter(|a| a.name() == &wanted).last()? {
        Association::BelongsTo { foreign_key, polymorphic: false, target: t, .. } if t == target => Some(PlainJoin {
            hop: hop.clone(),
            join: join.clone(),
            owner_fk: owner_fk.clone(),
            owner,
            interface: as_interface.clone(),
            source: wanted,
            source_fk: foreign_key.clone(),
        }),
        _ => None,
    }
}

/// The association names app code calls `method` on (`owner.tags.build(…)`).
fn called_names(app: &App, wanted: &str) -> BTreeSet<String> {
    fn walk(e: &Expr, wanted: &str, out: &mut BTreeSet<String>) {
        if let ExprNode::Send { recv: Some(recv), method, .. } = &*e.node
            && method.as_str() == wanted
            && let ExprNode::Send { method: name, args, .. } = &*recv.node
            && args.is_empty()
        {
            out.insert(name.as_str().to_string());
        }
        e.node.for_each_child(&mut |c| walk(c, wanted, out));
    }
    let mut out = BTreeSet::new();
    for model in &app.models {
        model.methods().for_each(|m| walk(&m.body, wanted, &mut out));
    }
    for controller in &app.controllers {
        controller.actions().for_each(|a| walk(&a.body, wanted, &mut out));
        controller.class_methods().for_each(|m| walk(&m.body, wanted, &mut out));
    }
    for lc in &app.library_classes {
        lc.methods().for_each(|m| walk(&m.body, wanted, &mut out));
    }
    for view in &app.views {
        walk(&view.body, wanted, &mut out);
    }
    out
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
    // The owner itself where the record has a reader of it, as Rails sets the inverse; its writer stores the key too.
    let own = set_owner.replace("      ", "    ");
    let saved_owner = "    raise ActiveRecord::RecordNotSaved, \"You cannot call create unless the parent is saved\" if new_record?\n";
    let adopt = if set_owner.is_empty() { format!("record.{fk} = id\n{set_type}") } else { format!("{}{set_type}", set_owner.trim_start()) };
    format!(
        "{head}{procs}  def __adding_{n}(record)\n{before}    nil\n  end\n\n  def __added_{n}(record)\n{after}    nil\n  end\n\n  \
         def __own_{n}(record)\n{own}    record\n  end\n\n  \
         def __hold_{n}(record)\n    __adding_{n}(record)\n    __keep_{n}(record)\n    __added_{n}(record)\n    record\n  end\n\n  \
         def __create_{n}(record)\n{saved_owner}    {owner}.transaction do\n      __adding_{n}(record)\n      {adopt}      saved = record.save\n      __keep_{n}(record)\n      __added_{n}(record)\n      raise ActiveRecord::Rollback unless saved\n    end\n    record\n  end\n\n  \
         def __create_bang_{n}(record)\n{saved_owner}    {owner}.transaction do\n      __adding_{n}(record)\n      {adopt}      record.save!\n      __keep_{n}(record)\n      __added_{n}(record)\n    end\n    record\n  end\n\n  \
         def __push_{n}(record)\n    __push_all_{n}([record])\n  end\n\n  \
         def __push_all_{n}(records)\n    if new_record?\n      records.each do |record|\n        __adding_{n}(record)\n{set_owner}{set_type}        __keep_{n}(record)\n        __added_{n}(record)\n      end\n      return {n}\n    end\n    pushed = true\n    before = __held_{n}_list.dup\n    {owner}.transaction do\n      records.each do |record|\n        __adding_{n}(record)\n        {adopt}        if pushed\n          pushed = record.save\n          @{n}_loaded = false\n        end\n        __keep_{n}(record) unless pushed\n        __added_{n}(record)\n      end\n      raise ActiveRecord::Rollback unless pushed\n    end\n    return {n} if pushed\n    @__held_{n} = before + records.reject {{ |record| before.any? {{ |held| held.equal?(record) }} }}\n    nil\n  end\n\n{}",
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
    assigned.extend(called_names(app, "replace"));
    let mut used = used_names(app);
    used.extend(assigned.iter().cloned());
    used.extend(names_in_callbacks(app));
    if used.is_empty() && !app.models.iter().any(|m| m.associations().any(|a| matches!(a, Association::HasMany { callbacks, .. } if !callbacks.is_empty()))) {
        return;
    }
    let mut built = called_names(app, "build");
    built.extend(names_in_callbacks(app));
    // The staged `build`s' signatures, as the held ones' below.
    let mut builds: Vec<(crate::ident::ClassId, String, crate::ident::ClassId)> = Vec::new();
    let snapshot = app.models.clone();
    // The generated methods' signatures: their calls are written after
    // analysis (`lower::scope_chain`), so no call site types `record`.
    let mut signatures: Vec<(crate::ident::ClassId, String, crate::ident::ClassId)> = Vec::new();
    let mut called_back: Vec<(crate::ident::ClassId, String, crate::ident::ClassId)> = Vec::new();
    for model in &mut app.models {
        let mut inserts: Vec<(usize, Vec<ModelBodyItem>)> = Vec::new();
        for (index, item) in model.body.iter().enumerate() {
            let ModelBodyItem::Association { assoc, .. } = item else { continue };
            // Not every invalid target: Rails' association_valid? lets a persisted one with nothing to save stay referenced.
            // A through collection's writer stages its targets for the save (`lower::model_to_library::associations`):
            // the owner validates them with itself, as Rails' has_many `validate: true` default does ("Tags is invalid"),
            // once per pass: Rails' `define_non_cyclic_method` stops a reciprocal pair (`a.tags = [t]`, `t.articles = [a]`)
            // validating each other without end.
            if let Association::HasMany { name, target, through: Some(_), scope, .. } = assoc
                && used.contains(name.as_str())
                && snapshot.iter().any(|m| &m.name == target)
                && !model.methods().any(|m| m.name.as_str() == format!("__staged_{name}_valid"))
                // Not an earlier declaration of a name declared again: Rails keeps the last, and its scope decides.
                && !model.body[index + 1..].iter().any(|later| matches!(later, ModelBodyItem::Association { assoc: a, .. } if a.name() == name))
            {
                let n = name.as_str();
                // `owner.<name>.build(attrs)`: the owner stages the record, validates it with itself and, after its own
                // save, saves it and the join row (`lower::scope_chain` routes the call), as Rails' through `build` does.
                let build_src = match plain_join(&snapshot, model, assoc) {
                    // A scoped one only when its scope is a `where` of literal attributes: its build takes them, as Rails'
                    // `scope_for_create` does (`lower::scope_chain` merges them into the constructor's).
                    Some(PlainJoin { join, owner_fk, source_fk, interface: None, .. })
                        if built.contains(n) && scope.as_ref().is_none_or(|sc| create_scope_entries(sc).is_some()) =>
                    {
                        let j = join.0.as_str();
                        builds.push((model.name.clone(), n.to_string(), target.clone()));
                        format!(
                            "  def __build_{n}(record)\n    @__built_{n} = [] if @__built_{n}.nil?\n    @__built_{n} << record\n    record\n  end\n\n  def __built_{n}_valid\n    return if @__built_{n}.nil?\n    return if @__built_{n}_validating\n    @__built_{n}_validating = true\n    begin\n      invalid = false\n      @__built_{n}.each do |child|\n        next unless child.new_record?\n        invalid = true unless child.valid?\n      end\n      errors.add(:{n}, :invalid) if invalid\n    ensure\n      @__built_{n}_validating = false\n    end\n  end\n\n  validate :__built_{n}_valid\n\n  def __built_{n}_save\n    built = @__built_{n}\n    return if built.nil? || @__built_{n}_saving\n    @__built_{n}_saving = true\n    begin\n      built.each do |child|\n        next unless child.new_record?\n        child.save!\n        join = {j}.new\n        join.{owner_fk} = id\n        join.{source_fk} = child.id\n        join.save!\n      end\n    ensure\n      @__built_{n}_saving = false\n    end\n    @{n}_loaded = false\n  end\n\n  after_create :__built_{n}_save\n\n  after_update :__built_{n}_save\n\n  def __built_{n}_committed\n    built = @__built_{n}\n    return if built.nil?\n    left = built.select {{ |child| child.new_record? }}\n    @__built_{n} = left.empty? ? nil : left\n  end\n\n  after_save_commit :__built_{n}_committed\n"
                        )
                    }
                    _ => String::new(),
                };
                let src = format!(
                    "class Generated\n  def __staged_{n}_valid\n    return unless @{n}_stale\n    return if @__staged_{n}_validating\n    @__staged_{n}_validating = true\n    begin\n      invalid = false\n      __{n}_cache.each do |child|\n        next if !new_record? && !child.new_record?\n        next if child.valid?\n        invalid = true if child.new_record? || child.has_changes_to_save?\n      end\n      errors.add(:{n}, :invalid) if invalid\n    ensure\n      @__staged_{n}_validating = false\n    end\n  end\n\n  validate :__staged_{n}_valid\n{build_src}end\n"
                );
                if let Some(items) = super::validates_with::ingest_source(&src, &model.name) {
                    inserts.push((index + 1, items));
                }
                continue;
            }
            let Association::HasMany {
                name, target, foreign_key, through: None, as_interface, primary_key: None, dependent, scope, ..
            } = assoc
            else {
                continue;
            };
            if declared_again(&model.body, index, name) {
                continue;
            }
            let adds = add_callbacks(model, assoc);
            if !used.contains(name.as_str()) && adds.is_none() {
                continue;
            }
            // Only an app model: a gem's (`Doorkeeper::Application`) has no
            // `save` here to call.
            if !snapshot.iter().any(|m| &m.name == target) {
                continue;
            }
            let hold = format!("__hold_{}", name.as_str());
            if model.methods().any(|m| m.name.as_str().starts_with(&hold) || m.name.as_str() == format!("__push_{name}")) {
                continue;
            }
            // The target's `belongs_to` on the same key, set to the owner as
            // Rails sets the inverse, so a required one holds before the save.
            let inverse = snapshot.iter().find(|m| &m.name == target).and_then(|t| {
                t.associations().find_map(|a| match a {
                    Association::BelongsTo { name: bt, foreign_key: fk, polymorphic: false, .. } if fk == foreign_key => {
                        Some(bt.as_str().to_string())
                    }
                    _ => None,
                })
            });
            // A held child is checked as Rails checks it with the inverse
            // set: its `belongs_to`'s "must exist" reads the key, which the
            // save sets, so that error alone doesn't make it invalid.
            let counts = match &inverse {
                Some(bt) => format!("      child.errors.each {{ |error| invalid = true unless error.attribute.to_s == \"{bt}\" }}\n"),
                None => "      invalid = true\n".to_string(),
            };
            let set_owner = match &inverse {
                Some(bt) => format!("      record.{bt} = self\n"),
                None => String::new(),
            };
            let set_type = as_interface
                .as_ref()
                .map(|i| format!("      record.{i}_type = \"{}\"\n", model.name.0.as_str()))
                .unwrap_or_default();
            let n = name.as_str();
            let fk = foreign_key.as_str();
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
                let skip = inverse
                    .as_ref()
                    .map(|bt| format!("        next if attribute == \"{bt}\" && error.type.to_s == \"blank\"\n"))
                    .unwrap_or_default();
                (super::nested_attributes::copied_errors(n, &super::nested_attributes::humanize(n), &skip), "    added = []\n")
            } else {
                (counts, "")
            };
            let src = format!(
                "class Generated\n  def __hold_{n}(record)\n    @__held_{n} = [] if @__held_{n}.nil?\n    @__held_{n} << record\n    if @{n}_loaded && !record.new_record?\n      loaded = @{n}_cache\n      unless loaded.any? {{ |c| c.equal?(record) }}\n        cache = []\n        loaded.each {{ |c| cache << c }}\n        cache << record\n        @{n}_cache = cache\n      end\n    end\n    record\n  end\n\n  def __push_{n}(record)\n    if new_record?\n{set_owner}{set_type}      __hold_{n}(record)\n      {n}\n    else\n      record.{fk} = id\n{set_type}      return nil unless record.save\n      @{n}_loaded = false\n      {n}\n    end\n  end\n\n  def __push_all_{n}(records)\n    if new_record?\n      records.each {{ |record| __push_{n}(record) }}\n      return {n}\n    end\n    pushed = true\n    {owner}.transaction do\n      records.each do |record|\n        next unless __push_{n}(record).nil?\n        pushed = false\n        raise ActiveRecord::Rollback\n      end\n    end\n    pushed ? {n} : nil\n  end\n\n  def __{n}_update(attrs)\n    records = {n}\n    records.each {{ |record| record.update(attrs) }}\n    records\n  end\n\n  def __held_{n}_list\n    @__held_{n}.nil? ? [] : @__held_{n}\n  end\n\n  def __held_{n}_unsaved\n    unsaved = __held_{n}_list.select {{ |record| record.new_record? }}\n    return unsaved unless {n}_loaded?\n    loaded = @{n}_cache\n    unsaved.reject {{ |record| loaded.any? {{ |c| c.equal?(record) }} }}\n  end\n\n  def __{n}_first(rel)\n    return __held_{n}_list.first if new_record?\n    unsaved = __held_{n}_unsaved\n    return rel.first if unsaved.empty?\n    found = rel.first\n    found.nil? ? unsaved.first : found\n  end\n\n  def __{n}_last(rel)\n    return __held_{n}_list.last if new_record?\n    unsaved = __held_{n}_unsaved\n    unsaved.empty? ? rel.last : unsaved.last\n  end\n\n  def __{n}_first_n(rel, count)\n    return __held_{n}_list.first(count < 0 ? 0 : count) if new_record? && id.nil?\n    found = rel.first(count)\n    return found if @__held_{n}.nil?\n    __held_{n}_unsaved.each {{ |record| found << record if found.length < count }}\n    found\n  end\n\n  def __{n}_last_n(rel, count)\n    return __held_{n}_list.last(count) if new_record? && id.nil?\n    return rel.last(count) if @__held_{n}.nil?\n    unsaved = __held_{n}_unsaved\n    return unsaved.last(count) if unsaved.length >= count\n    found = rel.last(count - unsaved.length)\n    unsaved.each {{ |record| found << record }}\n    found\n  end\n\n  def __{n}_size(rel)\n    return __held_{n}_list.size if new_record?\n    rel.size + __held_{n}_unsaved.size\n  end\n\n  def __{n}_length(rel)\n    return __held_{n}_list.size if new_record?\n    rel.length + __held_{n}_unsaved.size\n  end\n\n  def __{n}_empty?(rel)\n    return __held_{n}_list.empty? if new_record?\n    __held_{n}_unsaved.empty? && rel.empty?\n  end\n\n  def __{n}_any?(rel)\n    return !__held_{n}_list.empty? if new_record?\n    !__held_{n}_unsaved.empty? || rel.any?\n  end\n\n  def __{n}_destroy_all(rel)\n    if new_record?\n      destroyed = __held_{n}_list\n      destroyed.each {{ |record| record.destroy }}\n    else\n      unsaved = __held_{n}_unsaved\n      destroyed = rel.destroy_all\n      unsaved.each do |record|\n        record.destroy\n        destroyed << record\n      end\n    end\n    @__held_{n} = nil\n    @{n}_loaded = false\n    destroyed\n  end\n\n  def __{n}_reset\n    @__held_{n} = nil\n    @{n}_loaded = false\n    @{n}_cache = nil\n    nil\n  end\n\n  def __held_{n}_valid\n    return if @__held_{n}.nil?\n    invalid = false\n{added}    __held_{n}_list.each do |child|\n      next if !new_record? && !child.new_record?\n{skip_marked}      next if child.valid?\n{counts}    end\n    errors.add(:{n}, :invalid) if invalid\n  end\n\n  validate :__held_{n}_valid\n\n  def __held_{n}_save\n    return if @__held_{n}.nil? || @__held_{n}_saving\n    @__held_{n}_saving = true\n    begin\n{drop_marked}      __held_{n}_list.each do |child|\n        next if !previously_new_record? && !child.new_record?\n        child.{fk} = id\n        child.save!\n      end\n    ensure\n      @__held_{n}_saving = false\n    end\n  end\n\n  after_create :__held_{n}_save\n\n  after_update :__held_{n}_save\n\n  def __held_{n}_committed\n    @__held_{n} = nil\n  end\n\n  after_save_commit :__held_{n}_committed\nend\n"
            );
            let src = match &adds {
                Some(callbacks) => with_add_callbacks(&src, n, fk, owner, &set_owner, &set_type, callbacks),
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
                    "  def {n}=(records)\n    if new_record?\n      @__held_{n} = nil\n      records.each {{ |record| __push_{n}(record) }}\n      return records\n    end\n    held = __held_{n}_list\n    current = {n}\n    {owner}.transaction do\n      current.each do |old|\n        next if records.any? {{ |record| record.id == old.id }}\n{remove}      end\n      records.each do |record|\n        next if !record.new_record? && current.any? {{ |old| old.id == record.id }}\n        next if record.new_record? && held.any? {{ |h| h.equal?(record) }}\n        if __push_{n}(record).nil?\n          raise ActiveRecord::RecordNotSaved, \"Failed to replace {n} because one or more of the new records could not be saved.\"\n        end\n      end\n    end\n    kept = held.select {{ |h| h.new_record? && records.any? {{ |record| record.equal?(h) }} }}\n    @__held_{n} = kept.empty? ? nil : kept\n    @{n}_cache = records.dup\n    @{n}_loaded = true\n    records\n  end\nend\n"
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
                signatures.push((model.name.clone(), n.to_string(), target.clone()));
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
    for (model, name, target) in builds {
        let record = crate::ty::Ty::Class { id: target, args: vec![].into() };
        app.rbs_signatures.entry(model).or_default().insert(
            crate::ident::Symbol::from(format!("__build_{name}")),
            crate::ty::Ty::Fn(Box::new(crate::ty::FnTy {
                params: vec![crate::ty::Param {
                    name: crate::ident::Symbol::from("record"),
                    ty: record.clone().into(),
                    kind: crate::ty::ParamKind::Required,
                }]
                .into(),
                block: None,
                ret: record.into(),
                effects: Default::default(),
            })),
        );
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
        for kept in ["own", "keep", "create", "create_bang"] {
            table.insert(crate::ident::Symbol::from(format!("__{kept}_{name}")), takes(record.clone()));
        }
        for around in ["adding", "added"] {
            table.insert(crate::ident::Symbol::from(format!("__{around}_{name}")), takes(crate::ty::Ty::Nil));
        }
    }
    for (model, name, target) in signatures {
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
