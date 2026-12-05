//! `where(name: …)`, `order(:name)`, `pluck(:name)`, `self[:name]` with
//! `alias_attribute :name, :title`: the column the alias stands for.
//!
//! Rails 8.1 resolves an alias wherever an attribute is named
//! (`attribute_aliases`): in a condition hash, an order, a pluck or a
//! calculation, and in `read_attribute`/`[]`/`update_column`. Here those
//! names become SQL and storage slots, so the alias is renamed to its
//! column before any other lowering reads the key, on the model the call
//! is made on:
//!
//! - a receiverless call or `self`, in one of a model's own bodies, or in
//!   an association's scope (its target's);
//! - a constant naming a model, or a subclass of one that isn't a model itself (an STI subclass);
//! - a receiver typed as a model, a relation of one, or an array of one;
//! - the receiver of a chain link whose own type isn't known
//!   (`where.not(name: …)`), by the chain's root.
//!
//! A call the model writes itself (`def self.where`) is Ruby's to make, and gets the alias as written.
//!
//! A Symbol or a String names the attribute alike, as a Hash key or as an
//! argument, except a String in `order`/`reorder`, which is SQL text there.
//! A listed call that names a declared alias on a receiver whose type isn't
//! known is reported ([`unresolved`], in `check`): the column would be one
//! the table doesn't have. A receiver known to be something else (a Hash's
//! `[:name]`, `params[:name]`, a view's own `select`) is left alone.
//!
//! A condition's key nested under a table's (`where(owners: { tag: … })`)
//! is renamed on the model that key names, as Rails' `associated_table`
//! resolves it: the receiver's association, else its own table. Rows of
//! `insert_all`, `upsert_all` and their kin are Hashes whose keys are names
//! too, and a counter (`increment_counter(:amount, id)`) is named by one. An
//! alias in an insert's or upsert's `unique_by:`, `update_only:` or
//! `returning:` is reported: Rails resolves it there too, and it stays as
//! written.

use crate::app::App;
use crate::det::{HashMap, HashSet};
use crate::dialect::{Association, ModelBodyItem};
use crate::diagnostic::Diagnostic;
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};
use crate::ingest::model_macros::interned_name;
use crate::span::Span;
use crate::ty::Ty;

/// Calls whose Hash arguments' keys name attributes, and a Hash under a key a table's (`where(owners: { tag: … })`).
const CONDITIONS: &[&str] = &[
    "where", "not", "rewhere", "find_by", "find_by!", "find_sole_by", "exists?", "destroy_by", "delete_by",
    "find_or_create_by", "find_or_create_by!", "find_or_initialize_by", "create_or_find_by", "create_or_find_by!",
];
/// Writes whose Hash arguments' keys name attributes; a Hash under one is its value.
const WRITES: &[&str] = &["update_columns", "update_all", "update_counters"];
/// Calls whose Array arguments are rows, each Hash's keys naming attributes.
const ROWS: &[&str] = &["insert_all", "insert_all!", "upsert_all"];
/// Calls whose first argument is a row.
const ROW: &[&str] = &["insert", "insert!", "upsert"];
/// Class calls whose first argument names an attribute.
const COUNTERS: &[&str] = &["increment_counter", "decrement_counter"];
/// The options of a row write that name attributes, which aren't renamed.
const ROW_OPTIONS: &[&str] = &["unique_by", "update_only", "returning"];
/// Calls whose Symbol arguments name attributes, and whose Hash arguments' keys do (`order(name: :desc)`).
const COLUMNS: &[&str] = &[
    "order", "reorder", "pluck", "pick", "select", "group", "minimum", "maximum", "sum", "average", "count",
];
/// Chain links that answer a relation of their receiver's model.
const RELATIONS: &[&str] = &[
    "where", "not", "rewhere", "order", "reorder", "select", "group", "all", "limit", "offset", "distinct", "unscope",
    "includes", "joins", "left_joins", "preload", "eager_load",
];
/// Calls on a record whose first argument names an attribute.
const ATTRIBUTE: &[&str] = &[
    "read_attribute", "write_attribute", "[]", "[]=", "update_column", "attribute_present?", "has_attribute?",
];

struct Aliases {
    /// Each model's aliases, its ancestors' included (an STI subclass reads its parent's).
    of: HashMap<ClassId, HashMap<Symbol, Symbol>>,
    /// Each model's table, and its associations' targets: what a nested condition's key names on it.
    tables: HashMap<ClassId, (String, HashMap<Symbol, ClassId>)>,
    /// The classes a model inherits from that lack some of its aliases (`ApplicationRecord`), and those names: an
    /// instance of one may be that model.
    bases: HashMap<ClassId, HashSet<Symbol>>,
    /// The listed calls each model writes itself (`def self.where`, `def [](name)`): Ruby calls those, which receive
    /// the alias as written.
    own_calls: HashMap<ClassId, HashSet<&'static str>>,
}

impl Aliases {
    /// `None` for an app that declares no alias: it renames nothing.
    fn of(app: &App) -> Option<Self> {
        let own: HashMap<&str, Vec<(Symbol, Symbol)>> = app
            .models
            .iter()
            .map(|m| (m.name.0.as_str(), crate::ingest::alias_attribute::aliases(m, &app.schema)))
            .collect();
        if own.values().all(Vec::is_empty) {
            return None;
        }
        let parents: HashMap<&str, Option<&str>> =
            app.models.iter().map(|m| (m.name.0.as_str(), m.parent.as_ref().map(|p| p.0.as_str()))).collect();
        let mut out = HashMap::default();
        for model in &app.models {
            let mut map = HashMap::default();
            let name = model.name.0.as_str();
            for class in std::iter::once(name).chain(crate::app::class_ancestors(&parents, name)) {
                for (new, old) in own.get(class).into_iter().flatten() {
                    map.entry(new.clone()).or_insert_with(|| old.clone());
                }
            }
            out.insert(model.name.clone(), map);
        }
        let mut tables: HashMap<_, _> = app
            .models
            .iter()
            .map(|model| {
                let targets = model
                    .associations()
                    .map(|a| match a {
                        Association::BelongsTo { name, target, .. }
                        | Association::HasMany { name, target, .. }
                        | Association::HasOne { name, target, .. }
                        | Association::HasAndBelongsToMany { name, target, .. } => (name.clone(), target.clone()),
                    })
                    .collect();
                (model.name.clone(), (model.table.0.as_str().to_string(), targets))
            })
            .collect();
        // A subclass of a model that isn't one itself (an STI subclass, or one over a table without a `type`
        // column) has its base's attributes, aliases included, and its table.
        for (subclass, base) in super::sti_bases(app).into_iter().chain(super::plain_subclass_bases(app)) {
            if let Some(map) = out.get(&base).cloned() {
                out.entry(subclass.clone()).or_insert(map);
            }
            if let Some(table) = tables.get(&base).cloned() {
                tables.entry(subclass).or_insert(table);
            }
        }
        let mut bases: HashMap<ClassId, HashSet<Symbol>> = HashMap::default();
        for model in &app.models {
            for class in crate::app::class_ancestors(&parents, model.name.0.as_str()) {
                let class = ClassId(Symbol::from(class));
                let lacking = out[&model.name].keys().filter(|name| out.get(&class).is_none_or(|own| !own.contains_key(*name)));
                let lacking: Vec<Symbol> = lacking.cloned().collect();
                if !lacking.is_empty() {
                    bases.entry(class).or_default().extend(lacking);
                }
            }
        }
        let methods = crate::analyze::SourceMethodIndex::new(app);
        let own_calls = out
            .keys()
            .map(|class| {
                let class_side =
                    [CONDITIONS, WRITES, ROWS, ROW, COUNTERS, COLUMNS].concat().into_iter().filter(|name| methods.class_method(class, name));
                let instance_side = ATTRIBUTE.iter().copied().filter(|name| methods.instance_method(class, name));
                (class.clone(), class_side.chain(instance_side).collect())
            })
            .collect();
        Some(Aliases { of: out, tables, bases, own_calls })
    }

    fn any(&self, name: &Symbol) -> bool {
        self.of.values().any(|m| m.contains_key(name))
    }

    fn is_model(&self, class: &ClassId) -> bool {
        self.of.contains_key(class)
    }

    /// The model `key` names in a condition on `model` (`where(owners: { tag: … })`), as Rails' `associated_table`
    /// resolves it: an association, by the key or its singular, else the model's own table.
    fn nested(&self, model: &ClassId, key: &Symbol) -> Option<ClassId> {
        let (table, targets) = self.tables.get(model)?;
        let found = targets.get(key).or_else(|| targets.get(&Symbol::from(crate::naming::singularize(key.as_str()))));
        match found {
            Some(target) => Some(target.clone()),
            None => (table == key.as_str()).then(|| model.clone()),
        }
        .filter(|model| self.is_model(model))
    }
}

/// Rename every alias a call names on a model it is proved to be made on.
pub fn apply_alias_attribute_keys(app: &mut App) {
    let Some(aliases) = Aliases::of(app) else { return };
    super::for_each_owned_hook_body(app, &mut |owner, body| rename(body, owner, &aliases));
    super::for_each_view_and_test_body(app, &mut |body| rename(body, None, &aliases));
    for model in &mut app.models {
        for item in &mut model.body {
            // Rails evaluates an association's scope on its target's relation.
            if let ModelBodyItem::Association {
                assoc:
                    Association::BelongsTo { target, scope: Some(scope), .. }
                    | Association::HasMany { target, scope: Some(scope), .. }
                    | Association::HasOne { target, scope: Some(scope), .. },
                ..
            } = item
            {
                rename(scope, Some(target), &aliases);
            }
        }
    }
}

/// The sites [`apply_alias_attribute_keys`] cannot rename: a listed call naming a declared alias on a receiver it
/// can't place on a model.
pub(crate) fn unresolved(app: &App) -> Vec<Diagnostic> {
    let Some(aliases) = Aliases::of(app) else { return Vec::new() };
    let mut sites = Vec::new();
    super::for_each_owned_hook_body_ref(app, &mut |owner, body| survey(body, owner, &aliases, &mut sites));
    super::for_each_view_and_test_body_ref(app, &mut |body| survey(body, None, &aliases, &mut sites));
    for assoc in app.models.iter().flat_map(|m| m.associations()) {
        if let Association::BelongsTo { target, scope: Some(scope), .. }
        | Association::HasMany { target, scope: Some(scope), .. }
        | Association::HasOne { target, scope: Some(scope), .. } = assoc
        {
            survey(scope, Some(target), &aliases, &mut sites);
        }
    }
    let mut seen = HashSet::default();
    sites
        .into_iter()
        .filter(|(span, _)| seen.insert(*span))
        .map(|(span, why)| Diagnostic::unsupported(span, None, "alias_attribute", why))
        .collect()
}

/// An attribute a listed call names: its argument, the row within it (an Array argument's), the Hash entry whose key
/// it is, and, for a key nested under a table's (`where(owners: { tag: … })`), that key and the inner entry.
struct Named {
    arg: usize,
    row: Option<usize>,
    entry: Option<usize>,
    nested: Option<(Symbol, usize)>,
    name: Symbol,
}

/// Each attribute name a call's arguments give, when the call is one of the lists.
fn attribute_names(method: &str, args: &[Expr]) -> Vec<Named> {
    let (conditions, columns) = (CONDITIONS.contains(&method), COLUMNS.contains(&method));
    let first_names = ATTRIBUTE.contains(&method) || COUNTERS.contains(&method);
    let keyed = conditions || columns || WRITES.contains(&method);
    let sql = matches!(method, "order" | "reorder");
    let mut out = Vec::new();
    for (arg, expr) in args.iter().enumerate() {
        match &*expr.node {
            ExprNode::Hash { entries, .. } if keyed => keys(entries, arg, None, conditions, &mut out),
            ExprNode::Array { elements, .. } if ROWS.contains(&method) => {
                for (row, element) in elements.iter().enumerate() {
                    if let ExprNode::Hash { entries, .. } = &*element.node {
                        keys(entries, arg, Some(row), false, &mut out);
                    }
                }
            }
            ExprNode::Hash { entries, .. } if arg == 0 && ROW.contains(&method) => keys(entries, arg, None, false, &mut out),
            ExprNode::Lit { value: Literal::Str { .. } } if sql => {}
            _ if columns || (first_names && arg == 0) => {
                out.extend(interned_name(expr).map(|name| Named { arg, row: None, entry: None, nested: None, name }));
            }
            _ => {}
        }
    }
    out
}

/// A Hash's keys, and in a condition the keys of a Hash under one (a table's).
fn keys(entries: &[(Expr, Expr)], arg: usize, row: Option<usize>, condition: bool, out: &mut Vec<Named>) {
    for (entry, (key, value)) in entries.iter().enumerate() {
        let Some(key) = interned_name(key) else { continue };
        match &*value.node {
            ExprNode::Hash { entries: inner, .. } if condition => {
                for (inner_entry, (inner_key, _)) in inner.iter().enumerate() {
                    out.extend(interned_name(inner_key).map(|name| Named { arg, row, entry: Some(entry), nested: Some((key.clone(), inner_entry)), name }));
                }
            }
            _ => out.push(Named { arg, row, entry: Some(entry), nested: None, name: key }),
        }
    }
}

/// The model a call is made on: proved, a class some of whose subclasses' aliases it lacks ([`Aliases::bases`]),
/// proved to be something else, or not known.
enum Receiver {
    Model(ClassId),
    Base(ClassId),
    Other,
    Unknown,
}

/// A call that names a declared alias: the names it gives, and what it is made on.
fn site(expr: &Expr, owner: Option<&ClassId>, aliases: &Aliases) -> Option<(Vec<Named>, Receiver)> {
    let ExprNode::Send { recv, method, args, .. } = &*expr.node else { return None };
    let names = attribute_names(method.as_str(), args);
    if !names.iter().any(|named| aliases.any(&named.name)) {
        return None;
    }
    let on = model_of(recv.as_ref(), owner, aliases);
    // Ruby reaches the model's own method on the model itself (its constant, `self` or an implicit receiver) or, for
    // `[]` and the like, on a record; a relation's `where` is `Relation#where`.
    let dispatches_to_model = match recv.as_ref().map(|r| (&*r.node, r.ty.as_ref())) {
        None | Some((ExprNode::SelfRef, _)) => true,
        Some((ExprNode::Const { .. }, _)) => !ATTRIBUTE.contains(&method.as_str()),
        Some((_, Some(Ty::Class { .. }))) => ATTRIBUTE.contains(&method.as_str()),
        Some(_) => false,
    };
    if dispatches_to_model
        && let Receiver::Model(model) | Receiver::Base(model) = &on
        && aliases.own_calls.get(model).is_some_and(|calls| calls.contains(method.as_str()))
    {
        return None;
    }
    Some((names, on))
}

fn rename(expr: &mut Expr, owner: Option<&ClassId>, aliases: &Aliases) {
    expr.node.for_each_child_mut(&mut |c| rename(c, owner, aliases));
    // A base's own aliases are its own on every subclass.
    let Some((names, Receiver::Model(model) | Receiver::Base(model))) = site(expr, owner, aliases) else { return };
    let ExprNode::Send { args, .. } = &mut *expr.node else { unreachable!("a site is a call") };
    for named in names {
        // A table no association or the model's own names isn't resolved in Rails either.
        let on = match &named.nested {
            Some((table, _)) => aliases.nested(&model, table),
            None => Some(model.clone()),
        };
        let Some(column) = on.and_then(|on| aliases.of.get(&on)?.get(&named.name)) else { continue };
        let mut slot = &mut args[named.arg];
        if let Some(row) = named.row {
            let ExprNode::Array { elements, .. } = &mut *slot.node else { unreachable!("a row is an Array's") };
            slot = &mut elements[row];
        }
        if let Some(entry) = named.entry {
            let ExprNode::Hash { entries, .. } = &mut *slot.node else { unreachable!("a key is a Hash's") };
            let (key, value) = &mut entries[entry];
            slot = match named.nested {
                Some((_, inner)) => {
                    let ExprNode::Hash { entries, .. } = &mut *value.node else { unreachable!("a nested key is a Hash's") };
                    &mut entries[inner].0
                }
                None => key,
            };
        }
        match &mut *slot.node {
            ExprNode::Lit { value: Literal::Sym { value } } => *value = column.clone(),
            ExprNode::Lit { value: Literal::Str { value } } => *value = column.as_str().to_string(),
            _ => unreachable!("a name is a Symbol or String"),
        }
    }
}

fn survey(expr: &Expr, owner: Option<&ClassId>, aliases: &Aliases, unresolved: &mut Vec<(Span, &'static str)>) {
    expr.node.for_each_child(&mut |c| survey(c, owner, aliases, unresolved));
    let unknown = match site(expr, owner, aliases) {
        Some((_, Receiver::Unknown)) => true,
        Some((names, Receiver::Base(base))) => names.iter().any(|named| named.nested.is_none() && aliases.bases[&base].contains(&named.name)),
        _ => false,
    };
    if unknown {
        unresolved.push((
            expr.span,
            "an attribute alias named here on a receiver whose model isn't known, so its column can't be put in its place",
        ));
    } else if row_options_name_an_alias(expr, owner, aliases) {
        unresolved.push((
            expr.span,
            "an attribute alias named in an insert's or upsert's `unique_by:`, `update_only:` or `returning:`, which isn't put in its column's place",
        ));
    }
}

/// A row write's `unique_by:`, `update_only:` or `returning:` naming an alias of the model it is made on: a name, or a
/// list of them (`returning:`'s String is SQL). Any model's alias where that model isn't known; none on a model's own
/// method of that name.
fn row_options_name_an_alias(expr: &Expr, owner: Option<&ClassId>, aliases: &Aliases) -> bool {
    let ExprNode::Send { recv, method, args, .. } = &*expr.node else { return false };
    if !ROWS.contains(&method.as_str()) && !ROW.contains(&method.as_str()) {
        return false;
    }
    let on = model_of(recv.as_ref(), owner, aliases);
    let declares = |class: &ClassId, name: &Symbol| aliases.of.get(class).is_some_and(|own| own.contains_key(name));
    let is_alias = |name: &Symbol| match &on {
        Receiver::Model(model) | Receiver::Base(model)
            if aliases.own_calls.get(model).is_some_and(|calls| calls.contains(method.as_str())) =>
        {
            false
        }
        Receiver::Model(model) => declares(model, name),
        Receiver::Base(base) => declares(base, name) || aliases.bases[base].contains(name),
        Receiver::Unknown => aliases.any(name),
        Receiver::Other => false,
    };
    let names_an_alias = |e: &Expr| interned_name(e).is_some_and(|name| is_alias(&name));
    args.iter().skip(1).any(|arg| {
        let ExprNode::Hash { entries, .. } = &*arg.node else { return false };
        entries.iter().any(|(key, value)| {
            interned_name(key).is_some_and(|key| ROW_OPTIONS.contains(&key.as_str()))
                && match &*value.node {
                    ExprNode::Array { elements, .. } => elements.iter().any(names_an_alias),
                    ExprNode::Lit { value: Literal::Str { .. } } => false,
                    _ => names_an_alias(value),
                }
        })
    })
}

/// What a call on `recv` is made on.
fn model_of(recv: Option<&Expr>, owner: Option<&ClassId>, aliases: &Aliases) -> Receiver {
    // A receiverless call is made on its body's own `self`: a model's, a view's or a test's, or, in any other
    // class's body, possibly a model's (a concern's method runs on the model including it, a base's on a subclass).
    let own = || match owner {
        Some(id) if aliases.bases.contains_key(id) => Receiver::Base(id.clone()),
        Some(id) if aliases.is_model(id) => Receiver::Model(id.clone()),
        Some(_) => Receiver::Unknown,
        None => Receiver::Other,
    };
    let Some(recv) = recv else { return own() };
    match &*recv.node {
        ExprNode::SelfRef => return own(),
        ExprNode::Const { path } => {
            let name = crate::analyze::mixin_path_id(path);
            return if aliases.is_model(&name) { Receiver::Model(name) } else { Receiver::Other };
        }
        _ => {}
    }
    let typed = recv.ty.as_ref().map_or(Receiver::Unknown, |ty| of_ty(ty, aliases));
    if let Receiver::Model(_) | Receiver::Base(_) = typed {
        return typed;
    }
    // A chain link whose type the analyzer left open (`where.not`): the chain's root, through links that answer a
    // relation. Not past one that answers values (`pluck(:title).count("name")` counts Strings).
    match &*recv.node {
        ExprNode::Send { recv: inner, method, .. }
            if RELATIONS.contains(&method.as_str()) =>
        {
            model_of(inner.as_ref(), owner, aliases)
        }
        _ => typed,
    }
}

fn of_ty(ty: &Ty, aliases: &Aliases) -> Receiver {
    match ty {
        Ty::Class { id, .. } if aliases.bases.contains_key(id) => Receiver::Base(id.clone()),
        Ty::Class { id, .. } | Ty::Relation { of: id } if aliases.is_model(id) => Receiver::Model(id.clone()),
        Ty::Array { elem } => of_ty(elem, aliases),
        Ty::Union { variants } => {
            let mut kinds = variants.iter().filter(|v| !matches!(v, Ty::Nil)).map(|v| of_ty(v, aliases));
            let first = kinds.next().unwrap_or(Receiver::Other);
            kinds.fold(first, |a, b| match (a, b) {
                (Receiver::Model(a), Receiver::Model(b)) if a == b => Receiver::Model(a),
                (Receiver::Base(a), Receiver::Base(b)) if a == b => Receiver::Base(a),
                (Receiver::Other, Receiver::Other) => Receiver::Other,
                _ => Receiver::Unknown,
            })
        }
        Ty::Var { .. } | Ty::Untyped | Ty::SelfInstance => Receiver::Unknown,
        _ => Receiver::Other,
    }
}
