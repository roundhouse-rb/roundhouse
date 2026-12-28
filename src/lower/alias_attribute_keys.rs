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
//! A call the model writes itself is Ruby's to make, and gets the alias as written: a class method (`def self.where`) on
//! the model's constant or a class object, an attribute or list method (`def pick(list)`) on a record, and either on
//! `self` or an implicit receiver, by the side of the method it is written in (both outside a model's method). A
//! receiver typed as the model is its class or a record by where its value came from ([`receiver_sides`]); one proved
//! neither, where that decides between the model's own method and Rails' query, is reported.
//!
//! A Symbol or a String names the attribute alike, as a Hash key or as an
//! argument, except a String in `order`/`reorder`, which is SQL text there.
//! An Array argument of a column call Rails flattens (`order([:name])`,
//! `pluck([:name])`) lists them the same way.
//! A listed call that names a declared alias on a receiver whose type isn't
//! known is reported ([`unresolved`], in `check`): the column would be one
//! the table doesn't have. A receiver known to be something else (a Hash's
//! `[:name]`, `params[:name]`, a view's own `select`) is left alone.
//!
//! A condition's key nested under a table's (`where(owners: { tag: … })`)
//! is renamed on the model that key names, as Rails' `associated_table`
//! resolves it: the receiver's association, else its own table. A Hash
//! under an alias of the receiver's own (`where(settings: {})`) is the
//! column's value, and one under an alias nested so (`owners: { settings:
//! {} }`) is conditions on a table, both as in Rails. Rows of
//! `insert_all`, `upsert_all` and their kin are Hashes whose keys are names
//! too, and a counter (`increment_counter(:amount, id)`) is named by one. An
//! alias in an insert's or upsert's `unique_by:`, `update_only:` or
//! `returning:` is reported: Rails resolves it there too, and it stays as
//! written.

use crate::app::App;
use crate::det::{HashMap, HashSet};
use crate::diagnostic::Diagnostic;
use crate::dialect::{Association, MethodReceiver};
use crate::expr::{CLASS_OBJECT_VALUE, Expr, ExprNode, INDEXER_CLASS_QUERY_VALUE, INDEXER_INSTANCE_VALUE, Literal};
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
/// Class and relation calls whose first argument names an attribute.
const COUNTERS: &[&str] = &["increment_counter", "decrement_counter", "in_order_of"];
/// The options of a row write that name attributes, which aren't renamed.
const ROW_OPTIONS: &[&str] = &["unique_by", "update_only", "returning"];
/// Calls whose Symbol arguments name attributes, and whose Hash arguments' keys do (`order(name: :desc)`), and that
/// flatten an Array argument into their arguments (`order([:name])`).
pub(super) const LISTS: &[&str] = &["order", "reorder", "pluck", "pick", "select", "group"];
/// Calls whose arguments name attributes as a list's do, but that don't flatten an Array.
const CALCULATIONS: &[&str] = &["minimum", "maximum", "sum", "average", "count"];
/// Chain links that answer a relation of their receiver's model.
pub(super) const RELATIONS: &[&str] = &[
    "where", "not", "rewhere", "in_order_of", "order", "reorder", "select", "group", "all", "limit", "offset", "distinct", "unscope",
    "includes", "joins", "left_joins", "preload", "eager_load",
];
/// Calls on a record whose first argument names an attribute.
const ATTRIBUTE: &[&str] = &[
    "read_attribute", "write_attribute", "[]", "[]=", "update_column", "attribute_present?", "has_attribute?",
];

struct Aliases {
    /// Each model's aliases, its ancestors' included (an STI subclass reads its parent's): the column the last
    /// declaration of a name gives it, as Rails resolves a query's.
    of: HashMap<ClassId, HashMap<Symbol, Symbol>>,
    /// Each model's table, and its associations' targets: what a nested condition's key names on it.
    tables: HashMap<ClassId, (String, HashMap<Symbol, ClassId>)>,
    /// The classes a model inherits from that lack some of its aliases (`ApplicationRecord`), and those names: an
    /// instance of one may be that model.
    bases: HashMap<ClassId, HashSet<Symbol>>,
    /// The listed calls each model writes itself, and whether each is an instance method: its class methods
    /// (`def self.where`), and its instance methods of an attribute or list call (`def [](name)`, `def pick(list)`).
    /// Ruby calls those, which receive the alias as written.
    own_calls: HashSet<(ClassId, &'static str, bool)>,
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
            // Rails' `attribute_aliases`: a class's later declaration of a name over its earlier one, and a subclass's
            // over its parent's.
            for class in std::iter::once(name).chain(crate::app::class_ancestors(&parents, name)) {
                for (new, old) in own.get(class).into_iter().flatten().rev() {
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
        let own_calls = own_methods(app, out.keys(), &[CONDITIONS, WRITES, ROWS, ROW, COUNTERS, LISTS, CALCULATIONS, ATTRIBUTE].concat())
            .into_iter()
            .filter(|&(_, name, instance)| {
                if instance { ATTRIBUTE.contains(&name) || LISTS.contains(&name) } else { !ATTRIBUTE.contains(&name) }
            })
            .collect();
        Some(Aliases { of: out, tables, bases, own_calls })
    }

    /// Whether a model writes an instance method of a list call (`def pick(list)`): there a receiver typed as the model
    /// reaches it or the query by whether it is a record or the class, which [`receiver_sides`] reads.
    fn own_instance_list(&self) -> bool {
        self.own_calls.iter().any(|&(_, name, instance)| instance && LISTS.contains(&name))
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

/// The methods of `names` each of `classes` writes (or inherits from a class that does), and whether each is an
/// instance method: Ruby calls those on the model, not the query.
pub(super) fn own_methods<'a>(
    app: &App,
    classes: impl IntoIterator<Item = &'a ClassId>,
    names: &[&'static str],
) -> HashSet<(ClassId, &'static str, bool)> {
    let methods = crate::analyze::SourceMethodIndex::new(app);
    let mut own = HashSet::default();
    for class in classes {
        for &name in names {
            if methods.class_method(class, name) {
                own.insert((class.clone(), name, false));
            }
            if methods.instance_method(class, name) {
                own.insert((class.clone(), name, true));
            }
        }
    }
    own
}

/// Rename every alias a call names on a model it is proved to be made on.
pub fn apply_alias_attribute_keys(app: &mut App) {
    let Some(aliases) = Aliases::of(app) else { return };
    if aliases.own_instance_list() {
        super::attribute_aliases::receiver::prove(app);
    }
    super::for_each_sided_hook_body(app, &mut |owner, side, body| rename(body, owner, side, &aliases));
    super::for_each_view_and_test_body(app, &mut |body| rename(body, None, None, &aliases));
    super::for_each_association_scope(app, &mut |target, scope| rename(scope, Some(target), None, &aliases));
}

/// The sites [`apply_alias_attribute_keys`] cannot rename: a listed call naming a declared alias on a receiver it
/// can't place on a model.
pub(crate) fn unresolved(app: &App) -> Vec<Diagnostic> {
    let Some(aliases) = Aliases::of(app) else { return Vec::new() };
    // As the rename reads them: `check` diagnoses an app no lowering has proved the receivers of.
    let mut proved = std::borrow::Cow::Borrowed(app);
    if aliases.own_instance_list() {
        super::attribute_aliases::receiver::prove(proved.to_mut());
    }
    let app = &*proved;
    let mut sites = Vec::new();
    super::for_each_sided_hook_body_ref(app, &mut |owner, side, body| survey(body, owner, side, &aliases, &mut sites));
    super::for_each_view_and_test_body_ref(app, &mut |body| survey(body, None, None, &aliases, &mut sites));
    for assoc in app.models.iter().flat_map(|m| m.associations()) {
        if let Association::BelongsTo { target, scope: Some(scope), .. }
        | Association::HasMany { target, scope: Some(scope), .. }
        | Association::HasOne { target, scope: Some(scope), .. } = assoc
        {
            survey(scope, Some(target), None, &aliases, &mut sites);
        }
    }
    let mut seen = HashSet::default();
    sites
        .into_iter()
        .filter(|(span, _)| seen.insert(*span))
        .map(|(span, why)| Diagnostic::unsupported(span, None, "alias_attribute", why))
        .collect()
}

/// An attribute a listed call names: its argument, the element within it (an Array argument's: a row, or a listed
/// name), the Hash entry whose key it is, and, for a key nested under a table's (`where(owners: { tag: … })`), that key
/// and the inner entry.
struct Named {
    arg: usize,
    element: Option<usize>,
    entry: Option<usize>,
    nested: Option<(Symbol, usize)>,
    name: Symbol,
}

/// Each attribute name a call's arguments give, when the call is one of the lists.
fn attribute_names(method: &str, args: &[Expr]) -> Vec<Named> {
    let lists = LISTS.contains(&method);
    let (conditions, columns) = (CONDITIONS.contains(&method), lists || CALCULATIONS.contains(&method));
    let first_names = ATTRIBUTE.contains(&method) || COUNTERS.contains(&method);
    let keyed = conditions || columns || WRITES.contains(&method);
    let sql = matches!(method, "order" | "reorder");
    let mut out = Vec::new();
    for (arg, expr) in args.iter().enumerate() {
        // A list's Array argument is flattened into its elements, each named as an argument is.
        let (listed, flattened) = match &*expr.node {
            ExprNode::Array { elements, .. } if lists => (elements.as_slice(), true),
            _ => (std::slice::from_ref(expr), false),
        };
        for (at, expr) in listed.iter().enumerate() {
            let element = flattened.then_some(at);
            match &*expr.node {
                ExprNode::Hash { entries, .. } if keyed => keys(entries, arg, element, conditions, &mut out),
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
                    out.extend(interned_name(expr).map(|name| Named { arg, element, entry: None, nested: None, name }));
                }
                _ => {}
            }
        }
    }
    out
}

/// A Hash's keys, and in a condition the keys of a Hash under one (a table's), but one with a Hash of its own, a further
/// table's name.
fn keys(entries: &[(Expr, Expr)], arg: usize, element: Option<usize>, condition: bool, out: &mut Vec<Named>) {
    for (entry, (key, value)) in entries.iter().enumerate() {
        let Some(key) = interned_name(key) else { continue };
        if let ExprNode::Hash { entries: inner, .. } = &*value.node
            && condition
        {
            for (inner_entry, (inner_key, inner_value)) in inner.iter().enumerate() {
                if matches!(&*inner_value.node, ExprNode::Hash { .. }) {
                    continue;
                }
                out.extend(interned_name(inner_key).map(|name| Named { arg, element, entry: Some(entry), nested: Some((key.clone(), inner_entry)), name }));
            }
        }
        out.push(Named { arg, element, entry: Some(entry), nested: None, name: key });
    }
}

/// The model a call is made on: proved, a class some of whose subclasses' aliases it lacks ([`Aliases::bases`]),
/// proved to be something else, or not known; or a model whose class or record it may be, where that decides between
/// the model's own method and Rails'.
enum Receiver {
    Model(ClassId),
    Base(ClassId),
    Other,
    Unknown,
    EitherSide,
}

/// The sides of its model a call on `recv` may be made on: its class (`false`) or a record (`true`). `self` or an
/// implicit receiver is on the side of the model's method it is written in (`side`), either outside one; a class
/// object (a constant, one the analyzer proved or typed `Class[Widget]`, `x.class`, a local [`receiver::prove`] finds
/// holding one) on the class; a record it finds (`Widget.new`, a finder's, a local holding one) on a record; any other
/// receiver typed as the model on either, as `Ty::Class` types a class object too, and so one that may be the model or
/// a relation of it (a local assigned each in a branch). None for a receiver of another type (a relation's `where` is
/// `Relation#where`).
///
/// [`receiver::prove`]: super::attribute_aliases::receiver::prove
pub(super) fn receiver_sides(recv: Option<&Expr>, side: Option<MethodReceiver>) -> &'static [bool] {
    let Some(r) = recv.filter(|r| !matches!(&*r.node, ExprNode::SelfRef)) else {
        return match side {
            Some(MethodReceiver::Class) => &[false],
            Some(MethodReceiver::Instance) => &[true],
            None => &[false, true],
        };
    };
    let ty = r.ty.as_ref().map(Ty::peel_nilable);
    let class_object = r.decisions & (CLASS_OBJECT_VALUE | INDEXER_CLASS_QUERY_VALUE) != 0
        || crate::analyze::singleton_of(ty).is_some()
        || matches!(&*r.node, ExprNode::Const { .. })
        || matches!(&*r.node, ExprNode::Send { recv: Some(_), method, args, .. } if method.as_str() == "class" && args.is_empty());
    let typed = match ty {
        Some(Ty::Class { .. }) => true,
        Some(Ty::Union { variants }) => {
            variants.iter().any(|v| matches!(v, Ty::Class { .. })) && variants.iter().any(|v| matches!(v, Ty::Relation { .. }))
        }
        _ => false,
    };
    if class_object {
        &[false]
    } else if typed && r.decisions & INDEXER_INSTANCE_VALUE != 0 {
        &[true]
    } else if typed {
        &[false, true]
    } else {
        &[]
    }
}

/// Whether a call of `method` made on `sides` of a model reaches the model's own method of that name (as `own` says of
/// each side) rather than Rails' (the query on the class, an attribute call on a record): `None` where the sides
/// disagree. A side Rails has no such call on (a list on a record, `read_attribute` on the class) raises there, and
/// doesn't count.
pub(super) fn reaches_own(sides: &[bool], method: &str, own: impl Fn(bool) -> bool) -> Option<bool> {
    let answers = |instance: bool| own(instance) || instance == ATTRIBUTE.contains(&method);
    let mut reached = sides.iter().filter(|&&instance| answers(instance)).map(|&instance| own(instance));
    let first = reached.next().unwrap_or(false);
    reached.all(|other| other == first).then_some(first)
}

/// A call that names a declared alias: the names it gives, and what it is made on.
fn site(expr: &Expr, owner: Option<&ClassId>, side: Option<MethodReceiver>, aliases: &Aliases) -> Option<(Vec<Named>, Receiver)> {
    let ExprNode::Send { recv, method, args, .. } = &*expr.node else { return None };
    let names = attribute_names(method.as_str(), args);
    if !names.iter().any(|named| aliases.any(&named.name)) {
        return None;
    }
    let on = model_of(recv.as_ref(), owner, aliases);
    if let Receiver::Model(model) | Receiver::Base(model) = &on {
        let own = |instance| aliases.own_calls.contains(&(model.clone(), method.as_str(), instance));
        match reaches_own(receiver_sides(recv.as_ref(), side), method.as_str(), own) {
            Some(true) => return None,
            None => return Some((names, Receiver::EitherSide)),
            Some(false) => {}
        }
    }
    Some((names, on))
}

fn rename(expr: &mut Expr, owner: Option<&ClassId>, side: Option<MethodReceiver>, aliases: &Aliases) {
    expr.node.for_each_child_mut(&mut |c| rename(c, owner, side, aliases));
    // A base's own aliases are its own on every subclass.
    let Some((names, Receiver::Model(model) | Receiver::Base(model))) = site(expr, owner, side, aliases) else { return };
    let ExprNode::Send { args, .. } = &mut *expr.node else { unreachable!("a site is a call") };
    for named in names {
        // A table no association or the model's own names isn't resolved in Rails either.
        let on = match &named.nested {
            // (an alias's Hash is its column's value, whose keys name nothing)
            Some((table, _)) if aliases.of.get(&model).is_some_and(|own| own.contains_key(table)) => None,
            Some((table, _)) => aliases.nested(&model, table),
            None => Some(model.clone()),
        };
        let Some(column) = on.and_then(|on| aliases.of.get(&on)?.get(&named.name)) else { continue };
        let mut slot = &mut args[named.arg];
        if let Some(element) = named.element {
            let ExprNode::Array { elements, .. } = &mut *slot.node else { unreachable!("an element is an Array's") };
            slot = &mut elements[element];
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

fn survey(
    expr: &Expr,
    owner: Option<&ClassId>,
    side: Option<MethodReceiver>,
    aliases: &Aliases,
    unresolved: &mut Vec<(Span, &'static str)>,
) {
    expr.node.for_each_child(&mut |c| survey(c, owner, side, aliases, unresolved));
    let site = site(expr, owner, side, aliases);
    // Not a record's indexer by a Symbol: each model's `[]`/`[]=` resolves its aliases itself (`model_to_library::schema`'s
    // alias arms), so a receiver of no known type reads as Rails' does, a Hash's key as written. A String key stays
    // refused: a strict target's indexer and every target's `[]=` dispatch on the Symbol.
    let indexer = matches!(&*expr.node, ExprNode::Send { method, args, .. }
        if matches!(method.as_str(), "[]" | "[]=" | "read_attribute" | "write_attribute")
            && matches!(args.first().map(|a| &*a.node), Some(ExprNode::Lit { value: crate::expr::Literal::Sym { .. } })));
    let unknown = match &site {
        Some((_, Receiver::Unknown)) => !indexer,
        Some((names, Receiver::Base(base))) => !indexer && names.iter().any(|named| named.nested.is_none() && aliases.bases[base].contains(&named.name)),
        _ => false,
    };
    if unknown {
        unresolved.push((
            expr.span,
            "an attribute alias named here on a receiver whose model isn't known, so its column can't be put in its place",
        ));
    } else if matches!(site, Some((_, Receiver::EitherSide))) {
        unresolved.push((
            expr.span,
            "an attribute alias named here on a receiver that may be its model's class or a record of it, which writes its own method of this name: the class's query reads the column, the record's method gets the alias as written",
        ));
    } else if row_options_name_an_alias(expr, owner, aliases) {
        unresolved.push((
            expr.span,
            "an attribute alias named in an insert's or upsert's `unique_by:`, `update_only:` or `returning:`, which isn't put in its column's place",
        ));
    }
}

/// A row write's `unique_by:`, `update_only:` or `returning:` naming an alias of the model it is made on: a name, or a
/// list of them. `returning:`'s String is SQL; the others' is a name, as their Symbol is. Any model's alias where that
/// model isn't known; none on a model's own method of that name.
fn row_options_name_an_alias(expr: &Expr, owner: Option<&ClassId>, aliases: &Aliases) -> bool {
    let ExprNode::Send { recv, method, args, .. } = &*expr.node else { return false };
    if !ROWS.contains(&method.as_str()) && !ROW.contains(&method.as_str()) {
        return false;
    }
    let on = model_of(recv.as_ref(), owner, aliases);
    let declares = |class: &ClassId, name: &Symbol| aliases.of.get(class).is_some_and(|own| own.contains_key(name));
    let is_alias = |name: &Symbol| match &on {
        Receiver::Model(model) | Receiver::Base(model) if aliases.own_calls.contains(&(model.clone(), method.as_str(), false)) => {
            false
        }
        Receiver::Model(model) => declares(model, name),
        Receiver::Base(base) => declares(base, name) || aliases.bases[base].contains(name),
        Receiver::Unknown => aliases.any(name),
        Receiver::Other | Receiver::EitherSide => false,
    };
    let names_an_alias = |e: &Expr| interned_name(e).is_some_and(|name| is_alias(&name));
    args.iter().skip(1).any(|arg| {
        let ExprNode::Hash { entries, .. } = &*arg.node else { return false };
        entries.iter().any(|(key, value)| {
            let Some(key) = interned_name(key) else { return false };
            ROW_OPTIONS.contains(&key.as_str())
                && match &*value.node {
                    ExprNode::Array { elements, .. } => elements.iter().any(names_an_alias),
                    ExprNode::Lit { value: Literal::Str { .. } } if key.as_str() == "returning" => false,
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
    let typed = model_ty(recv).map_or(Receiver::Unknown, |ty| of_ty(ty, aliases));
    if !matches!(typed, Receiver::Unknown) {
        return typed;
    }
    // A chain link whose type the analyzer left open (`where.not`): the chain's root, through links that answer a
    // relation. Not past one that answers values (`pluck(:title).count("name")` counts Strings), nor one known to
    // answer something else (a model's own `def group` answering a Hash).
    match &*recv.node {
        ExprNode::Send { recv: inner, method, .. }
            if RELATIONS.contains(&method.as_str()) =>
        {
            model_of(inner.as_ref(), owner, aliases)
        }
        _ => Receiver::Unknown,
    }
}

/// A receiver's type less a `nil` it may be, a class object's (`Class[Widget]`, as the analyzer types a parameter a
/// constant is passed to) read as its class's: the model whose query or record it is.
pub(super) fn model_ty(recv: &Expr) -> Option<&Ty> {
    let ty = recv.ty.as_ref()?.peel_nilable();
    Some(crate::analyze::singleton_of(Some(ty)).unwrap_or(ty))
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
