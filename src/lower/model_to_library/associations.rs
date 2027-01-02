//! Associations: has_many becomes a typed reader returning a where-style
//! query. `dependent: :destroy` generates a `before_destroy` cascade:
//! has_many iterates each child; has_one destroys the single child when
//! present. `has_one` also carries a load-once cache (for `includes` /
//! `preload`) and, when `autosave: true`, a writer plus `after_save`
//! that stamps the child FK and saves.

use crate::det::HashMap;

use crate::dialect::{
    AccessorKind, Association, Dependent, MethodDef, MethodReceiver, Model, Param,
};
use crate::effect::EffectSet;
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::{ClassId, Symbol};
use crate::span::Span;
use crate::ty::Ty;

use super::{class_const, fn_sig, lit_int, lit_sym, nil_lit, seq, var_ref};

/// Join recipe for one `has_many :through`. Reader, writer, and
/// `dependent: :destroy` all read this value. Nothing else decides
/// which join row that association writes.
pub(crate) enum ThroughWriterJoin {
    /// Join class, owner-side fk, target-side fk. The target fk is the
    /// source association's `belongs_to` key (`foreign_key:` included),
    /// found by name the way [`Model::through_source`](crate::dialect::Model::through_source)
    /// finds it — two `belongs_to`s of one class are different joins.
    /// A join model outside the slice falls back to the `<target>_id`
    /// convention. The fourth field is the through association's `as:`
    /// interface: a polymorphic join row also carries `<as>_type`.
    Resolved(ClassId, Symbol, Symbol, Option<Symbol>),
    /// `Resolved`, through a polymorphic source `belongs_to` named by
    /// `source_type:` (lobsters' `ModMail has_many :comment_references,
    /// through: :mod_mail_references, source: :reference, source_type:
    /// "Comment"`): the join row also carries the source's `<name>_type`
    /// (the fifth field, or its `foreign_type:`), set to the target class,
    /// and keys the target by its `primary_key:` (the sixth). Only the
    /// writer and the reader take it.
    ResolvedPolymorphic(ClassId, Symbol, Symbol, Option<Symbol>, Symbol, Symbol),
    /// No join row to write. The first hop is itself `:through`, or the
    /// source association is not a `belongs_to` (`Category has_many
    /// :stories, through: :tags`, where `Tag#stories` goes through
    /// taggings). Rails makes these collections read-only
    /// (HasManyThroughNestedAssociationsAreReadonly).
    Nested(ClassId),
    /// No sibling has_many names the join — nothing to synthesize.
    NoJoin,
}

/// One decision per `has_many :through` on `model`, keyed by the
/// association's own name (`:labels`, not the sibling `:labelings`).
#[derive(Default)]
pub(super) struct ThroughJoins {
    by_name: HashMap<Symbol, ThroughWriterJoin>,
}

impl ThroughJoins {
    pub(super) fn decide(model: &Model, models: &[Model]) -> Self {
        let mut by_name = HashMap::default();
        for assoc in model.associations() {
            if let Association::HasMany { name, through: Some(_), .. } = assoc {
                by_name.insert(name.clone(), through_writer_join(model, models, name));
            }
        }
        Self { by_name }
    }

    pub(super) fn get(&self, name: &Symbol) -> Option<&ThroughWriterJoin> {
        self.by_name.get(name)
    }

    /// A collection writer, and its `_stale` flag, exists for this name.
    pub(super) fn writer(&self, name: &Symbol) -> bool {
        matches!(self.get(name), Some(ThroughWriterJoin::Resolved(..) | ThroughWriterJoin::ResolvedPolymorphic(..)))
    }
}

/// Resolve one through association's join. `through_name` is that
/// association (`:labels`), not the sibling it names (`:labelings`).
pub(crate) fn through_writer_join(
    model: &Model,
    models: &[Model],
    through_name: &Symbol,
) -> ThroughWriterJoin {
    let Some((target, thr_name)) = model.associations().find_map(|a| match a {
        Association::HasMany { name, target, through: Some(thr), .. } if name == through_name => {
            Some((target.clone(), thr.clone()))
        }
        _ => None,
    }) else {
        return ThroughWriterJoin::NoJoin;
    };
    // The last declaration of the name, which replaces an earlier one, as
    // the reader reads it.
    let Some((join_class, owner_fk, thr_through, thr_as)) =
        model.associations().filter(|a| a.name() == &thr_name).last().and_then(|a| match a {
            Association::HasMany { target: jt, foreign_key: jfk, through: jthru, as_interface, .. } => {
                Some((jt.clone(), jfk.clone(), jthru.clone(), as_interface.clone()))
            }
            _ => None,
        })
    else {
        return ThroughWriterJoin::NoJoin;
    };
    // First hop already indirect (`through:` an association that is
    // itself `:through`) — nested regardless of the join model's shape.
    if thr_through.is_some() {
        return ThroughWriterJoin::Nested(join_class);
    }
    // `class_name: "::Admin::Report::Rule"` keeps its leading
    // `::` in the IR; the model's own name never has it. Compare the
    // constant paths, not the spellings, or a top-level-anchored
    // class_name misses its join model and falls to the convention.
    let same = |a: &ClassId, b: &ClassId| {
        a.0.as_str().trim_start_matches("::") == b.0.as_str().trim_start_matches("::")
    };
    let Some(join_model) = models.iter().find(|m| same(&m.name, &join_class)) else {
        // Rails' source `belongs_to` defaults its key from the
        // association name, which is unqualified: `condition_id` for
        // `Admin::Report::Rule`, never a `::`-pathed name.
        let src_fk = Symbol::from(format!(
            "{}_id",
            crate::naming::snake_case(crate::naming::demodulize(
                target.0.as_str().trim_start_matches("::")
            ))
        ));
        return ThroughWriterJoin::Resolved(join_class, owner_fk, src_fk, thr_as);
    };
    // The source association, by name. Matching a `belongs_to` by target
    // class instead picks the wrong key when the join model points at
    // that class twice (`source_article` and `target_article`).
    let src = model.associations().find(|a| a.name() == through_name).and_then(|assoc| {
        match join_model.through_source(assoc) {
            Some(Association::BelongsTo { foreign_key, polymorphic: false, .. }) => {
                Some((foreign_key.clone(), None))
            }
            // Not without `source_type:`: Rails cannot tell which class the rows are (HasManyThroughAssociationPolymorphicSourceError).
            Some(Association::BelongsTo { name: src_name, foreign_key, polymorphic: true, foreign_type, primary_key, .. })
                if matches!(assoc, Association::HasMany { class_explicit: true, .. }) =>
            {
                let type_col = foreign_type.clone().unwrap_or_else(|| Symbol::from(format!("{}_type", src_name.as_str())));
                let pk = primary_key.clone().unwrap_or_else(|| Symbol::from("id"));
                Some((foreign_key.clone(), Some((type_col, pk))))
            }
            _ => None,
        }
    });
    match src {
        Some((src_fk, None)) => ThroughWriterJoin::Resolved(join_class, owner_fk, src_fk, thr_as),
        Some((src_fk, Some((type_col, pk)))) => ThroughWriterJoin::ResolvedPolymorphic(join_class, owner_fk, src_fk, thr_as, type_col, pk),
        None => ThroughWriterJoin::Nested(join_class),
    }
}

/// The "no row" sentinel a foreign-key slot holds: `0` for the integer
/// key every Rails default gives, `""` when the referenced key is a
/// string or uuid (`t.uuid "post_id"`) — the same convention the
/// unsaved record's own `id` uses, read off the owner's attribute row
/// so a uuid foreign key is never compared with, or reset to, an
/// integer it can't hold (#90).
pub(crate) fn fk_sentinel(model: &Model, foreign_key: &Symbol) -> Expr {
    let ty = model.attributes.fields.get(foreign_key);
    let is_str = match ty {
        Some(Ty::Str) => true,
        Some(Ty::Union { variants }) => variants.iter().any(|v| matches!(v, Ty::Str)),
        _ => false,
    };
    if is_str { super::lit_str(String::new()) } else { lit_int(0) }
}

/// Push an `unsupported` error for a `has_many :through` or `has_one
/// :through` whose source association has a scope (`has_many
/// :bo_remarks, -> { limit(3) }`) that is more than conditions and an order
/// (`ingest::through_source_scope`). The through reader, preload and join
/// apply only the scopes of the through association and its hop, so they
/// would return the rows that the source scope filters out. Returns true
/// when it refused: the caller then synthesizes no reader.
fn refuse_scoped_through_source(
    model: &Model,
    models: &[Model],
    assoc: &Association,
    span: Span,
) -> bool {
    let name = assoc.name();
    let Some(source) = crate::ingest::through_source_scope::left_out(model, models, assoc) else { return false };
    crate::emit::diagnostics::push(crate::diagnostic::Diagnostic::unsupported(
        span,
        None,
        "through_source_scope",
        format!(
            "`{}.{name}`: its source association `{}` has a scope that is not only `where` and \
             `order`, and the through reader, preload and join do not apply it, so they would \
             return the rows that the scope filters out",
            model.name.0,
            source.name()
        ),
    ));
    true
}

/// Whether `foreign_key` is a column held unset for its presence check
/// (`validations::hold_unset_presence_columns`).
fn held_key(table: Option<&crate::schema::Table>, foreign_key: &Symbol) -> bool {
    table.is_some_and(|t| t.columns.iter().any(|c| c.name == *foreign_key && c.unset_until_assigned))
}

// A nullable integer has a real absence marker. Zero may identify a
// stored record. A held key instead exposes a scalar through its reader.
pub(super) fn nullable_integer_key(table: Option<&crate::schema::Table>, key: &Symbol) -> bool {
    table.and_then(|t| t.columns.iter().find(|c| c.name == *key)).is_some_and(|c| {
        c.nullable && !c.unset_until_assigned && !c.primary_key && !c.array_stored
            && super::ty_of_column(&c.col_type) == Ty::Int
    })
}

pub(super) fn push_association_methods(
    methods: &mut Vec<MethodDef>,
    model: &Model,
    models: &[Model],
    through_joins: &ThroughJoins,
    runtime_relation: super::RuntimeRelation,
    table: Option<&crate::schema::Table>,
) {
    // The ruby family's belongs_to writer stores nil for a nil value, as
    // Rails does. Strict targets also keep nil for nullable integer
    // belongs_to keys below. Non-nullable slots still use fk_sentinel.
    let keeps_nil = runtime_relation == super::RuntimeRelation::Present;
    let owner = &model.name;
    for (span, assoc) in model.spanned_associations() {
        let before = methods.len();
        match assoc {
            Association::HasMany {
                name,
                target,
                foreign_key,
                as_interface,
                scope,
                through,
                extension,
                ..
            } => {
                if crate::lower::assoc_primary_key::refuse(model, models, assoc, span) {
                    continue;
                }
                if refuse_scoped_through_source(model, models, assoc, span) {
                    continue;
                }
                let owner_key = assoc.owner_key();
                // A through reader is a Relation. Whether this name is
                // one is the same map the writer and destroy read.
                let through_relation = through_joins.get(name).is_some();
                let mut reader = synth_has_many_reader(
                    owner,
                    name,
                    target,
                    foreign_key,
                    &owner_key,
                    as_interface.as_ref(),
                    scope.as_ref(),
                    through_relation,
                    keeps_nil,
                    !through_relation && model.methods().any(|m| m.name.as_str() == format!("__hold_{name}")),
                    models.iter().find(|m| m.name == *target).is_some_and(|m| crate::lower::default_scope::default_scope(m).is_some()),
                );
                if crate::lower::default_scope::reader_replaces_scope(models, assoc) {
                    reroot_unscoping(&mut reader.body, target, foreign_key);
                }
                // An autosaving association (`ingest::autosave`) keeps what
                // it loads, as Rails' association target does: the owner's
                // validation and save reach the same child objects the app
                // edited. Only the ruby family generates the marker.
                if !through_relation
                    && super::model_defines_instance_method(model, &Symbol::from(format!("__autosave_{}_save", name.as_str())))
                {
                    memoize_reader(&mut reader, name);
                }
                methods.push(reader);
                methods.push(synth_preload_setter(owner, name, target));
                // `<name>_loaded?` / `<name>_target`: the eager-load cache
                // read from outside the record. `scope_chain`'s seed arm
                // hands a relation seeded from `owner.<name>` these two,
                // so a scope reached through a preloaded association
                // (`message.boosts.ordered`) answers from the loaded rows
                // instead of re-querying per record. Rails' spelling is
                // `association(:boosts).loaded?` / `.target`; the flat
                // names here are what every emitter can dispatch.
                methods.push(synth_cache_reader(
                    owner,
                    Symbol::from(format!("{}_loaded?", name.as_str())),
                    loaded_ivar(name),
                    Ty::Bool,
                ));
                {
                    // `reload_<name>` — Rails' `owner.<name>.reload`
                    // (`assoc_loaded` rewrites onto it): forget a
                    // preloaded cache and read the rows again.
                    let reload = Symbol::from(format!("reload_{}", name.as_str()));
                    if !model_defines_instance_method(model, &reload) {
                        let has_held = model_defines_instance_method(
                            model,
                            &Symbol::from(format!("__hold_{}", name.as_str())),
                        );
                        methods.push(synth_has_many_reload(owner, name, target, has_held));
                    }
                }
                methods.push(synth_cache_reader(
                    owner,
                    Symbol::from(format!("{}_target", name.as_str())),
                    cache_ivar(name),
                    Ty::Array { elem: std::sync::Arc::new(Ty::Class { id: target.clone(), args: vec![].into() }) },
                ));
                {
                    // A model that writes its own `<singular>_ids`
                    // wins, same as every other synthesizer here — the
                    // emit drops duplicate definitions, so an
                    // unguarded push would shadow the hand-written one.
                    let ids = synth_has_many_id_reader(owner, name, record_id_ty(models, target));
                    if !model_defines_instance_method(model, &ids.name)
                        && !methods.iter().any(|x| {
                            x.name == ids.name && x.receiver == MethodReceiver::Instance
                        })
                    {
                        methods.push(ids);
                    }
                }
                for m in synth_assoc_extension_methods(owner, name, extension) {
                    if !model_defines_instance_method(model, &m.name)
                        && !methods
                            .iter()
                            .any(|x| x.name == m.name && x.receiver == MethodReceiver::Instance)
                    {
                        methods.push(m);
                    }
                }
                // `has_many :through` collection writer (`story.tags =
                // [tag]` — the factory/edit shape). Stages the target
                // collection and marks it stale. A persisted owner
                // syncs at once, as Rails does; a new owner defers:
                // `_sync_<name>` folds into after_save (before any user
                // callbacks — they run against synced join rows) and
                // replaces the join rows there.
                // The sibling through association names the join class
                // and the owner-side fk; the join model's `belongs_to`
                // matching the target supplies the target-side fk (see
                // `through_writer_join`). A nested chain gets no writer
                // — Rails raises
                // HasManyThroughNestedAssociationsAreReadonly on
                // assignment, so a missing writer (NoMethodError /
                // compile refusal) is the honest equivalent; the skip
                // is ledgered as lower_residue.
                if let Some(thr_name) = through {
                    let writer_name = Symbol::from(format!("{}=", name.as_str()));
                    match through_joins.get(name) {
                        Some(
                            ThroughWriterJoin::Resolved(join_class, owner_fk, src_fk, thr_as)
                            | ThroughWriterJoin::ResolvedPolymorphic(join_class, owner_fk, src_fk, thr_as, _, _),
                        ) => {
                            let source_type = match through_joins.get(name) {
                                Some(ThroughWriterJoin::ResolvedPolymorphic(.., type_col, pk)) => Some((type_col, target, pk)),
                                _ => None,
                            };
                            if let Some(ids_writer) = through_ids_writer(model, name, target, through_joins, runtime_relation) {
                                if !methods.iter().any(|m| m.name == ids_writer.name && m.receiver == MethodReceiver::Instance) {
                                    methods.push(ids_writer);
                                }
                            }
                            if !model_defines_instance_method(model, &writer_name)
                                && !methods.iter().any(|m| {
                                    m.name == writer_name && m.receiver == MethodReceiver::Instance
                                })
                            {
                                methods.push(synth_through_collection_writer(owner, name, target));
                                // The Ruby family's list that holds what app code starts on it saves what it was given
                                // too, in its own place among the callbacks (`ingest::has_many_hold`).
                                if keeps_rows(model, name) {
                                    continue;
                                }
                                methods.push(synth_through_sync(
                                    owner,
                                    name,
                                    join_class,
                                    owner_fk,
                                    src_fk,
                                    thr_as.as_ref(),
                                    source_type,
                                    // No `id`: the rows cannot be destroyed one by one.
                                    join_class.0.as_str().contains(crate::ingest::habtm::JOIN_MARK),
                                    runtime_relation,
                                    scope.is_some(),
                                ));
                                super::markers::fold_into_or_push(
                                    methods,
                                    model,
                                    "after_save",
                                    Expr::new(
                                        Span::synthetic(),
                                        ExprNode::Send {
                                            recv: None,
                                            method: Symbol::from(format!(
                                                "_sync_{}",
                                                name.as_str()
                                            )),
                                            args: vec![],
                                            block: None,
                                            parenthesized: false,
                                        },
                                    ),
                                );
                            }
                        }
                        Some(ThroughWriterJoin::Nested(join_class)) => {
                            let kind = crate::diagnostic::DiagnosticKind::LowerResidue {
                                pass: Symbol::from("through_writer"),
                                construct: Symbol::from("has_many"),
                                reason: Symbol::from("nested through"),
                            };
                            let d = crate::diagnostic::Diagnostic {
                                span: model.span,
                                severity: crate::diagnostic::Diagnostic::default_severity(&kind),
                                kind,
                                message: format!(
                                    "`{owner}#{name}=` not synthesized: `has_many :{name}, \
                                     through: :{thr}` is nested — `{join}` reaches `{target}` \
                                     through another association, not a `belongs_to` — and \
                                     Rails makes nested through collections read-only \
                                     (HasManyThroughNestedAssociationsAreReadonly raises on \
                                     assignment)",
                                    owner = owner.0.as_str(),
                                    name = name.as_str(),
                                    thr = thr_name.as_str(),
                                    join = join_class.0.as_str(),
                                    target = target.0.as_str(),
                                ),
                            };
                            crate::emit::diagnostics::push(d);
                        }
                        Some(ThroughWriterJoin::NoJoin) | None => {}
                    }
                }
            }
            Association::BelongsTo {
                name,
                foreign_key,
                polymorphic: true,
                polymorphic_targets,
                foreign_type,
                primary_key,
                scope,
                ..
            } if !polymorphic_targets.is_empty() => {
                // Polymorphic: the reader dispatches on the type column
                // across the resolved implementor set; the writer
                // stores both halves of the (type, id) pair.
                let type_col = foreign_type
                    .clone()
                    .unwrap_or_else(|| Symbol::from(format!("{}_type", name.as_str())));
                // Each class is read and written by its own key, unless
                // the declaration names one (`primary_key:`), as Rails'
                // `association_primary_key(klass)` answers.
                let key_of = |t: &ClassId| {
                    crate::lower::scope_chain::association_primary_key(models, t, primary_key.as_ref())
                };
                let keys: Vec<Symbol> = polymorphic_targets.iter().map(key_of).collect();
                let scope = belongs_to_scope(scope.as_ref(), &keys, runtime_relation, span, owner, name);
                methods.push(synth_polymorphic_reader(
                    owner,
                    name,
                    polymorphic_targets,
                    foreign_key,
                    &type_col,
                    key_of,
                    &scope,
                ));
                let sentinel = fk_sentinel(model, foreign_key);
                let writer_name = Symbol::from(format!("{}=", name.as_str()));
                if !model_defines_instance_method(model, &writer_name)
                    && !methods
                        .iter()
                        .any(|m| m.name == writer_name && m.receiver == MethodReceiver::Instance)
                {
                    methods.push(synth_polymorphic_writer(
                        owner,
                        name,
                        polymorphic_targets,
                        foreign_key,
                        &type_col,
                        key_of,
                        sentinel,
                        keeps_nil,
                        held_key(table, foreign_key),
                    ));
                }
            }
            // Unresolved polymorphic (`polymorphic: true` with an empty
            // `polymorphic_targets`, which ingest leaves only on the
            // framework records it synthesizes after resolving, as
            // ActionText::RichText's `record`): do **not** fall through
            // to the monomorphic synthesizer. The phantom target is often
            // `Record` (ActionText::RichText / Markdown), and emitting
            // `Record.find_by` is a boot-time `NameError` if the accessor
            // is ever called; the monomorphic writer also drops the
            // `_type` half. Storage via the raw `*_id` / `*_type` columns
            // still works. Same contract as schema.rs: no writer when
            // implementors are unresolved.
            Association::BelongsTo {
                polymorphic: true,
                polymorphic_targets,
                ..
            } if polymorphic_targets.is_empty() => {}
            Association::BelongsTo {
                name,
                target,
                foreign_key,
                polymorphic: false,
                primary_key,
                scope,
                ..
            } => {
                // A presence check can hold an unset key in a nullable raw
                // slot. The lookup goes through its non-null reader, while
                // the writer must still be able to clear the raw slot.
                let held = held_key(table, foreign_key);
                let mut key = Expr::new(Span::synthetic(), ExprNode::Ivar { name: foreign_key.clone() });
                let nil_only = nullable_integer_key(table, foreign_key);
                if !keeps_nil && !held {
                    key.ty = table.and_then(|t| t.columns.iter().find(|c| c.name == *foreign_key))
                        .map(super::ty_of_column_slot)
                        .filter(|ty| *ty != Ty::Int && ty.peel_nilable() == &Ty::Int);
                }
                let keeps_nil = keeps_nil || key.ty.is_some();
                let sentinel = fk_sentinel(model, foreign_key);
                // `primary_key: "uuid"`: the target's key the fk holds; else the
                // target's own primary key.
                let assoc_pk =
                    crate::lower::scope_chain::association_primary_key(models, target, primary_key.as_ref());
                let scope = belongs_to_scope(scope.as_ref(), std::slice::from_ref(&assoc_pk), runtime_relation, span, owner, name);
                let lookup = scoped_find(target, key, &assoc_pk, &scope);
                methods.push(synth_belongs_to_reader(
                    owner, name, target, foreign_key, (!nil_only).then(|| sentinel.clone()), keeps_nil, lookup,
                ));
                // Rails provides the writer alongside the reader
                // (`comment.story = obj` stores the foreign key). A
                // custom writer in the model body must win (Rails: the
                // later `def` overrides the association's), but
                // `push_user_methods` runs after this and drops
                // collisions — so the synthesized writer yields here.
                // Same for a name an earlier synthesizer claimed (a
                // column sharing the association's name).
                let writer_name = Symbol::from(format!("{}=", name.as_str()));
                if !model_defines_instance_method(model, &writer_name)
                    && !methods
                        .iter()
                        .any(|m| m.name == writer_name && m.receiver == MethodReceiver::Instance)
                {
                    methods.push(synth_belongs_to_writer(owner, name, target, foreign_key, &assoc_pk, sentinel, keeps_nil || held));
                }
                push_singular_loaded_reader(methods, model, owner, name);
            }
            Association::HasOne {
                name,
                target,
                foreign_key,
                as_interface,
                scope,
                autosave,
                through,
                ..
            } => {
                if crate::lower::assoc_primary_key::refuse(model, models, assoc, span) {
                    continue;
                }
                if refuse_scoped_through_source(model, models, assoc, span) {
                    continue;
                }
                // The autosave below writes the owner's key on the target,
                // where a through association keeps it on the hop.
                let autosave = if *autosave && through.is_some() {
                    crate::emit::diagnostics::push(crate::diagnostic::Diagnostic::unsupported(
                        span,
                        None,
                        "through_autosave",
                        format!(
                            "`{}.{name}`: `autosave: true` on a has_one :through is not supported: \
                             its save would write the owner's key on the target, not on the hop",
                            model.name.0
                        ),
                    ));
                    &false
                } else {
                    autosave
                };
                let owner_key = assoc.owner_key();
                methods.push(synth_has_one_reader(
                    owner,
                    name,
                    target,
                    foreign_key,
                    &owner_key,
                    as_interface.as_ref(),
                    scope.as_ref(),
                    keeps_nil,
                ));
                methods.push(synth_has_one_preload_setter(owner, name, target));
                push_singular_loaded_reader(methods, model, owner, name);
                // Writer + after_save only when `autosave: true`. A cache-only
                // writer on plain `has_one` would accept `owner.child = …`
                // then drop the child on save (silent data loss vs Rails /
                // vs prior NoMethodError). Implicit `autosave: nil` stays
                // unclaimed.
                let writer_name = Symbol::from(format!("{}=", name.as_str()));
                if *autosave
                    && !model_defines_instance_method(model, &writer_name)
                    && !methods
                        .iter()
                        .any(|m| m.name == writer_name && m.receiver == MethodReceiver::Instance)
                {
                    methods.push(synth_has_one_writer(owner, name, target));
                }
                if *autosave {
                    methods.push(synth_has_one_autosave(
                        owner,
                        name,
                        foreign_key,
                        &owner_key,
                        as_interface.as_ref(),
                        runtime_relation,
                    ));
                    let call = Expr::new(
                        Span::synthetic(),
                        ExprNode::Send {
                            recv: None,
                            method: Symbol::from(format!("_autosave_{}", name.as_str())),
                            args: vec![],
                            block: None,
                            parenthesized: false,
                        },
                    );
                    super::markers::fold_into_or_push(methods, model, "after_save", call);
                }
            }
            // HABTM lands when a fixture demands it.
            _ => {}
        }
        // Every method this declaration synthesized attributes to the
        // `has_many`/`belongs_to` line it came from.
        for m in &mut methods[before..] {
            m.body.inherit_span(span);
        }
    }
    push_association_names(methods, model);
}

/// `def self._association_names; [:room, :creator, …]; end` — the name
/// table `ActiveRecord::Base.reflect_on_association` consults — and, in
/// its order, each association's macro, foreign key and `polymorphic:`
/// (orm_adapter's `belongs_to?` / `foreign_key`). `counter_cache:` is
/// unmodeled, so the reflection always answers `counter_cache_column ==
/// nil` (campfire's `Message.reflect_on_association(:room)` assertion).
fn push_association_names(methods: &mut Vec<MethodDef>, model: &Model) {
    let defines = |methods: &Vec<MethodDef>, name: &Symbol| {
        model.methods().any(|m| m.name == *name && m.receiver == MethodReceiver::Class)
            || methods.iter().any(|m| m.name == *name && m.receiver == MethodReceiver::Class)
    };
    if defines(methods, &Symbol::from("_association_names")) || model.associations().next().is_none() {
        return;
    }
    // In `_association_names`' order: `reflect_on_association` reads each by the name's index.
    // Keep only the final declaration per association name so redeclared associations match
    // Rails' `@reflections` and `scope_chain`'s last-wins registry.
    let all_assocs: Vec<_> = model.associations().collect();
    let mut last_idx_by_name: crate::det::HashMap<&Symbol, usize> = crate::det::HashMap::default();
    for (idx, a) in all_assocs.iter().enumerate() {
        last_idx_by_name.insert(a.name(), idx);
    }
    let assocs: Vec<_> = all_assocs
        .into_iter()
        .enumerate()
        .filter(|(idx, a)| last_idx_by_name.get(a.name()) == Some(idx))
        .map(|(_, a)| a)
        .collect();
    let names: Vec<Expr> = assocs.iter().map(|a| lit_sym(a.name().clone())).collect();
    let macros: Vec<Expr> = assocs
        .iter()
        .map(|a| {
            lit_sym(Symbol::from(match a {
                Association::BelongsTo { .. } => "belongs_to",
                Association::HasMany { .. } => "has_many",
                Association::HasOne { .. } => "has_one",
                Association::HasAndBelongsToMany { .. } => "has_and_belongs_to_many",
            }))
        })
        .collect();
    let foreign_keys: Vec<Expr> = assocs
        .iter()
        .map(|a| {
            let key = match a {
                Association::BelongsTo { foreign_key, .. }
                | Association::HasMany { foreign_key, .. }
                | Association::HasOne { foreign_key, .. } => foreign_key.as_str().to_string(),
                Association::HasAndBelongsToMany { .. } => String::new(),
            };
            let mut e = Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Str { value: key } });
            e.ty = Some(Ty::Str);
            e
        })
        .collect();
    let polymorphic: Vec<Expr> = assocs
        .iter()
        .map(|a| {
            let mut e = Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value: matches!(a, Association::BelongsTo { polymorphic: true, .. }) } });
            e.ty = Some(Ty::Bool);
            e
        })
        .collect();
    let counter_caches: Vec<Expr> = assocs
        .iter()
        .map(|a| {
            let col = match a {
                Association::BelongsTo { counter_cache: Some(crate::dialect::CounterCache::Default), .. } => {
                    format!("{}_count", crate::naming::rails_table_name(model.name.0.as_str()))
                }
                Association::BelongsTo { counter_cache: Some(crate::dialect::CounterCache::Column(c)), .. } => {
                    c.as_str().to_string()
                }
                _ => String::new(),
            };
            let mut e = Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Str { value: col } });
            e.ty = Some(Ty::Str);
            e
        })
        .collect();
    let class_names: Vec<Expr> = assocs
        .iter()
        .map(|a| {
            let cname = match a {
                Association::BelongsTo { polymorphic: true, .. } => String::new(),
                Association::BelongsTo { target, .. }
                | Association::HasMany { target, .. }
                | Association::HasOne { target, .. }
                | Association::HasAndBelongsToMany { target, .. } => target.0.as_str().to_string(),
            };
            let mut e = Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Str { value: cname } });
            e.ty = Some(Ty::Str);
            e
        })
        .collect();
    let direct_joinable: Vec<Expr> = assocs
        .iter()
        .map(|a| {
            let ok = match a {
                Association::BelongsTo { polymorphic: false, scope: None, primary_key: None, .. } => true,
                Association::HasMany { through: None, as_interface: None, scope: None, primary_key: None, .. } => true,
                Association::HasOne { through: None, as_interface: None, scope: None, primary_key: None, .. } => true,
                _ => false,
            };
            let mut e = Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value: ok } });
            e.ty = Some(Ty::Bool);
            e
        })
        .collect();
    for (name, elements, elem) in [
        ("_association_names", names, Ty::Sym),
        ("_association_macros", macros, Ty::Sym),
        ("_association_foreign_keys", foreign_keys, Ty::Str),
        ("_association_polymorphic", polymorphic, Ty::Bool),
        ("_association_counter_caches", counter_caches, Ty::Str),
        ("_association_class_names", class_names, Ty::Str),
        ("_association_direct_joinable", direct_joinable, Ty::Bool),
    ] {
        let name = Symbol::from(name);
        if defines(methods, &name) {
            continue;
        }
        let array = Ty::Array { elem: std::sync::Arc::new(elem) };
        let mut body = Expr::new(Span::synthetic(), ExprNode::Array { elements, style: crate::expr::ArrayStyle::Brackets });
        body.ty = Some(array.clone());
        methods.push(MethodDef {
            visibility: crate::dialect::MethodVisibility::Public,
            unsupported_formals: None,
            has_anonymous_block: false,
            name_span: Span::synthetic(),
            name,
            receiver: MethodReceiver::Class,
            params: Vec::new(),
            body,
            signature: Some(fn_sig(vec![], array)),
            effects: EffectSet::default(),
            enclosing_class: Some(model.name.0.clone()),
            kind: AccessorKind::Method,
            is_async: false,
            mutates_self: false,
            block_param: None,
        });
    }
}

/// `return <value> if new_record? && <owner key absent>`: Rails'
/// `find_target?` / `null_scope?`, under which a has_one or has_many of
/// an owner that is a new record without its key doesn't query
/// (`ForeignAssociation#foreign_key_present?`). A strict target's new
/// record holds `id` 0 (the sentinel), so 0 counts as absent for `id`
/// beside nil; a custom key column is absent when nil or empty.
fn unsaved_owner_guard(owner_key: &Symbol, value: Expr) -> Expr {
    let key = || Expr::new(Span::synthetic(), ExprNode::Ivar { name: owner_key.clone() });
    let send = |recv: Expr, method: &str, args: Vec<Expr>| {
        Expr::new(
            Span::synthetic(),
            ExprNode::Send { recv: Some(recv), method: Symbol::from(method), args, block: None, parenthesized: false },
        )
    };
    let or = |left: Expr, right: Expr| {
        Expr::new(
            Span::synthetic(),
            ExprNode::BoolOp {
                op: crate::expr::BoolOpKind::Or,
                surface: crate::expr::BoolOpSurface::default(),
                left,
                right,
            },
        )
    };
    let absent = if owner_key.as_str() == "id" {
        or(send(key(), "nil?", vec![]), send(key(), "==", vec![lit_int(0)]))
    } else {
        or(send(key(), "nil?", vec![]), send(send(key(), "to_s", vec![]), "empty?", vec![]))
    };
    let new_record = Expr::new(
        Span::synthetic(),
        ExprNode::Send { recv: None, method: Symbol::from("new_record?"), args: vec![], block: None, parenthesized: false },
    );
    Expr::new(
        Span::synthetic(),
        ExprNode::If {
            cond: Expr::new(
                Span::synthetic(),
                ExprNode::BoolOp {
                    op: crate::expr::BoolOpKind::And,
                    surface: crate::expr::BoolOpSurface::default(),
                    left: new_record,
                    right: absent,
                },
            ),
            then_branch: Expr::new(Span::synthetic(), ExprNode::Return { value }),
            else_branch: nil_lit(),
        },
    )
}

/// A keyed association (`primary_key:` other than `id`) must not match
/// when the owner's key is NULL: Rails answers nil / empty for it, but
/// `where(fk: nil)` is `fk IS NULL`, which would return every orphan
/// child. The extra predicate makes a nil key match nothing and is
/// redundant otherwise.
fn guard_nil_owner_key(query: Expr, foreign_key: &Symbol, owner_key: &Symbol) -> Expr {
    if owner_key.as_str() == "id" {
        return query;
    }
    Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(query),
            method: Symbol::from("where"),
            args: vec![Expr::new(
                Span::synthetic(),
                ExprNode::Lit {
                    value: Literal::Str { value: format!("{} IS NOT NULL", foreign_key.as_str()) },
                },
            )],
            block: None,
            parenthesized: true,
        },
    )
}

/// `Target.where(fk => @id)` in the reader becomes
/// `Target.unscope(where: :fk).where(fk => @id)`: the default scope's
/// condition on the key goes, the owner's stays.
fn reroot_unscoping(body: &mut Expr, target: &ClassId, foreign_key: &Symbol) {
    fn walk(e: &mut Expr, target: &ClassId, foreign_key: &Symbol) -> bool {
        match &mut *e.node {
            ExprNode::Send { recv: Some(recv), method, .. } if method.as_str() == "where" => {
                let is_target = matches!(&*recv.node, ExprNode::Const { path }
                    if path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::") == target.0.as_str());
                if is_target {
                    let key = Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Sym { value: Symbol::from("where") } });
                    let unscoped = Expr::new(
                        Span::synthetic(),
                        ExprNode::Send {
                            recv: Some(recv.clone()),
                            method: Symbol::from("unscope"),
                            args: vec![Expr::new(
                                Span::synthetic(),
                                ExprNode::Hash { entries: vec![(key, lit_sym(foreign_key.clone()))], kwargs: true },
                            )],
                            block: None,
                            parenthesized: true,
                        },
                    );
                    *recv = unscoped;
                    return true;
                }
                walk(recv, target, foreign_key)
            }
            ExprNode::Send { recv: Some(recv), .. } => walk(recv, target, foreign_key),
            // A held association's reader merges its query's rows with the
            // records it holds: `_merge_target(<query>, @__held_<name>)`.
            ExprNode::Send { recv: None, method, args, .. } if method.as_str() == "_merge_target" => {
                args.first_mut().is_some_and(|query| walk(query, target, foreign_key))
            }
            ExprNode::Seq { exprs } => exprs.iter_mut().any(|x| walk(x, target, foreign_key)),
            _ => false,
        }
    }
    walk(body, target, foreign_key);
}

/// The reader's last statement (the query) becomes
/// `@<name>_cache = <query>; @<name>_loaded = true; @<name>_cache`.
fn memoize_reader(reader: &mut MethodDef, name: &Symbol) {
    let ExprNode::Seq { exprs } = &mut *reader.body.node else { return };
    let Some(query) = exprs.pop() else { return };
    let assign = |target: Symbol, value: Expr| {
        Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Ivar { name: target }, value })
    };
    exprs.push(assign(cache_ivar(name), query));
    exprs.push(assign(
        loaded_ivar(name),
        Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value: true } }),
    ));
    exprs.push(Expr::new(Span::synthetic(), ExprNode::Ivar { name: cache_ivar(name) }));
}

fn synth_has_many_reader(
    owner: &ClassId,
    name: &Symbol,
    target: &ClassId,
    foreign_key: &Symbol,
    owner_key: &Symbol,
    as_interface: Option<&Symbol>,
    scope: Option<&Expr>,
    through: bool,
    unsaved_guard: bool,
    held: bool,
    answers_relation: bool,
) -> MethodDef {
    // def comments; Comment.where(article_id: @id); end
    //
    // With `as: :notifiable` the rows point back through the
    // polymorphic interface columns, so the type half scopes too:
    //   Notification.where(notifiable_id: @id, notifiable_type: "Comment")
    let mut entries = vec![(
        lit_sym(foreign_key.clone()),
        Expr::new(
            Span::synthetic(),
            ExprNode::Ivar { name: owner_key.clone() },
        ),
    )];
    if let Some(intf) = as_interface {
        entries.push((
            lit_sym(Symbol::from(format!("{intf}_type"))),
            Expr::new(
                Span::synthetic(),
                ExprNode::Lit {
                    value: Literal::Str { value: owner.0.as_str().to_string() },
                },
            ),
        ));
    }
    let where_args = vec![Expr::new(
        Span::synthetic(),
        ExprNode::Hash { entries, kwargs: true },
    )];

    let lazy_query = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(class_const(target)),
            method: Symbol::from("where"),
            args: where_args,
            block: None,
            parenthesized: true,
        },
    );
    // Association scope (`has_many :comments, -> { order(created_at:
    // :desc) }` / Sequel's `order:` option) — graft the recorded chain
    // onto the FK query so the reader honors it: re-root the scope
    // expression's leftmost implicit-self Send onto `lazy_query`,
    // yielding `Comment.where(fk: @id).order(created_at: :desc)`. The
    // arel fold then carries the ORDER BY into the compiled SQL (or the
    // chain falls back to the runtime Relation, which evaluates it).
    // A scope whose root isn't an implicit-self call chain is left
    // ungrafted — the previous (scope-ignoring) behavior, never a
    // corrupted query. NOTE: the eager-load path (`includes` →
    // `_preload_comments`) does not apply scopes yet; readers cover
    // the per-record access pattern (show pages), which is where
    // ordering is user-visible today.
    let lazy_query = guard_nil_owner_key(lazy_query, foreign_key, owner_key);
    let lazy_query = match scope {
        Some(scope_expr) => graft_scope(scope_expr, lazy_query),
        None => lazy_query,
    };

    // Cache-aware body (issue #27):
    //   def comments
    //     return @comments_cache if @comments_loaded   # eager-loaded
    //     @comments_cache = Comment.where(article_id: @id)  # lazy + memoize
    //     @comments_loaded = true
    //     @comments_cache
    //   end
    // The lazy fallback MUST stay — paths like `render @article.comments`
    // (show.html.erb) reach the reader with no `includes` upstream, so
    // `@comments_loaded` is unset (false) and the query runs. When a
    // controller's `includes(:comments)` preload ran, the setter
    // `_preload_comments` flipped the flag and the guard short-circuits.
    //
    // Pure-read guard form (no memoize):
    //   return @comments_cache if @comments_loaded
    //   Comment.where(article_id: @id)
    // Crucially the reader does NOT write any ivar, so it stays a read-
    // only method — Rust emits `&self` and the read-only callers (views
    // iterating `@articles` and calling `article.comments()`) borrow
    // immutably. A memoizing variant (`@cache = …` in the reader) would
    // force `&mut self` and break every immutable caller. The guard's
    // early `return @cache` matches the belongs_to reader shape, which
    // every target already compiles; the lazy query stays at statement
    // level so TS doesn't ternary-ize a multi-statement branch.
    let guard = Expr::new(
        Span::synthetic(),
        ExprNode::If {
            cond: Expr::new(Span::synthetic(), ExprNode::Ivar { name: loaded_ivar(name) }),
            then_branch: Expr::new(
                Span::synthetic(),
                ExprNode::Return {
                    value: Expr::new(Span::synthetic(), ExprNode::Ivar { name: cache_ivar(name) }),
                },
            ),
            else_branch: nil_lit(),
        },
    );
    let empty = Expr::new(
        Span::synthetic(),
        ExprNode::Array { elements: vec![], style: crate::expr::ArrayStyle::Brackets },
    );
    // A model that holds what is built on or pushed onto the association
    // (`ingest::has_many_hold`) answers those records before its first
    // save, as Rails' association target does.
    let empty = if held {
        let ivar = || Expr::new(Span::synthetic(), ExprNode::Ivar { name: Symbol::from(format!("__held_{name}")) });
        Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: Expr::new(
                    Span::synthetic(),
                    ExprNode::Send { recv: Some(ivar()), method: Symbol::from("nil?"), args: vec![], block: None, parenthesized: false },
                ),
                then_branch: empty,
                else_branch: ivar(),
            },
        )
    } else {
        empty
    };
    // A model that holds what is created on, built on or pushed onto the
    // association (`ingest::has_many_hold`) merges the rows with those
    // held records, as Rails' `merge_target_lists` merges the query's
    // rows into its memory: a record it already holds stands in for its
    // row (same object, the row's values of the attributes it has not
    // changed) and an unsaved one follows the rows. A pure read — the
    // held list is only read here, so the method stays read-only. Only a
    // reader that materializes its rows merges: a scoped association's
    // reader answers a Relation (the scope's chain), which a merged Array
    // would not be, so it keeps its rows as the query answered them.
    // One whose class has a default scope answers a Relation too, which merges itself; so does a keyed one, by the SQL text
    // `guard_nil_owner_key` adds.
    let answers_relation = answers_relation || owner_key.as_str() != "id";
    let lazy_query = if held && scope.is_none() && answers_relation {
        let span = Span::synthetic();
        let own = Expr::new(span, ExprNode::SelfRef);
        let kept = Expr::new(span, ExprNode::Ivar { name: Symbol::from(format!("__held_{name}")) });
        Expr::new(
            span,
            ExprNode::Send { recv: Some(lazy_query), method: Symbol::from("_merged_with_held"), args: vec![own, kept], block: None, parenthesized: true },
        )
    } else if held && scope.is_none() {
        let span = Span::synthetic();
        Expr::new(
            span,
            ExprNode::Send {
                recv: None,
                method: Symbol::from("_merge_target"),
                args: vec![
                    lazy_query,
                    Expr::new(
                        span,
                        ExprNode::Ivar { name: Symbol::from(format!("__held_{name}")) },
                    ),
                ],
                block: None,
                parenthesized: true,
            },
        )
    } else {
        lazy_query
    };
    let body = match (unsaved_guard && !through).then(|| unsaved_owner_guard(owner_key, empty)) {
        Some(unsaved) => seq(vec![guard, unsaved, lazy_query]),
        None => seq(vec![guard, lazy_query]),
    };

    // has_many reader — body computes (`Comment.where(...)`), so it
    // must remain a Method even though Ruby's `article.comments` reads
    // like an attribute. Marking AttributeReader would cause the TS
    // emitter to drop the body and emit a bare field, which would be
    // assigned undefined at construction.
    // A `through:` reader answers a RELATION, not an Array, and the
    // difference is not cosmetic. The Ruby-family pre-emit pass
    // (`emit::ruby::library::apply_through_assoc_lowering`) rebuilds
    // this body as `ActiveRecord::Relation.new(T).joins(...).where(...)`
    // — the direct-fk query synthesized above is simply wrong when the
    // key lives on the join table — and that rebuilt body returns a
    // live relation. Declaring `Array[T]` here made the signature
    // disagree with what the method returns, and campfire paid for it
    // in a way no error named: `Current.user.rooms` typed `Array[Room]`
    // means `.find_by` is not a known method, so
    // `last_room_visited` registered `-> untyped`, so
    // `apply_route_param_lowering` had no model type to see and left
    // the RECORD in the path — `/rooms/#<Room:0x…>` instead of
    // `/rooms/1`. `Ty::Relation`'s own doc names an association read as
    // one of the three places the variant exists for.
    //
    // Only the `through:` half moves. A direct has_many's body IS
    // materialized (the arel fold turns `Comment.where(article_id: @id)`
    // into an eager row loop), so `Array[T]` states that one correctly.
    let ret = if through {
        Ty::Relation { of: target.clone() }
    } else {
        Ty::Array { elem: std::sync::Arc::new(Ty::Class { id: target.clone(), args: vec![].into() }) }
    };
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: name.clone(),
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body,
        signature: Some(fn_sig(vec![], ret)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
            mutates_self: false,
            block_param: None,
    }
}

/// The `<singular>_ids` names [`through_ids_writer`] synthesizes for
/// `model`, for the permit filter's writable surface.
pub(super) fn through_ids_writer_fields(
    model: &Model,
    through_joins: &ThroughJoins,
    runtime_relation: super::RuntimeRelation,
) -> Vec<Symbol> {
    model
        .associations()
        .filter_map(|a| match a {
            Association::HasMany { name, target, through: Some(_), .. } => {
                through_ids_writer(model, name, target, through_joins, runtime_relation).map(|_| ids_field(name))
            }
            _ => None,
        })
        .collect()
}

fn ids_field(name: &Symbol) -> Symbol {
    Symbol::from(format!("{}_ids", crate::naming::singularize(name.as_str())))
}

/// `<singular>_ids=(ids)` for a `has_many :through` whose collection
/// writer is synthesized: Rails' `collection_singular_ids=`, which drops
/// blank ids (a form's hidden `""`), finds the records in the order the
/// ids name them, raises RecordNotFound when one is missing, and assigns
/// the collection through its writer. The Ruby family only: the body
/// reads the runtime Relation, and elsewhere the field stays without a
/// writer, which the permit filter reports.
fn through_ids_writer(
    model: &Model,
    name: &Symbol,
    target: &ClassId,
    through_joins: &ThroughJoins,
    runtime_relation: super::RuntimeRelation,
) -> Option<MethodDef> {
    if runtime_relation != super::RuntimeRelation::Present || !through_joins.writer(name) {
        return None;
    }
    let field = ids_field(name);
    let writer = Symbol::from(format!("{}=", field.as_str()));
    let collection_writer = Symbol::from(format!("{}=", name.as_str()));
    if model_defines_instance_method(model, &writer) || model_defines_instance_method(model, &collection_writer) {
        return None;
    }
    let target_name = target.0.as_str();
    let plural = crate::naming::pluralize(target_name.rsplit("::").next().unwrap_or(target_name));
    let source = format!(
        "def {field}=(ids)\n  \
           wanted = ids.to_a.map {{ |id| id.to_s }}.reject {{ |id| id.strip.empty? }}\n  \
           found = ::{target_name}.where(id: wanted).to_a\n  \
           records = wanted.map {{ |id| found.find {{ |record| record.id.to_s == id }} }}\n  \
           if records.include?(nil)\n    \
             raise ActiveRecord::RecordNotFound, \"Couldn't find all {plural} with 'id': (#{{wanted.join(', ')}}) (found #{{records.compact.uniq.size}} results, but was looking for #{{wanted.uniq.size}}).\"\n  \
           end\n  \
           self.{name} = records\n  \
           nil\n\
         end\n",
        field = field.as_str(),
        name = name.as_str(),
    );
    let mut method = crate::runtime_src::parse_methods(&source).ok()?.into_iter().next()?;
    method.enclosing_class = Some(model.name.0.clone());
    method.receiver = MethodReceiver::Instance;
    Some(method)
}

/// The type of a record's `id`: a String where the table's key is a uuid, and the key's own where it has another name.
pub(crate) fn record_id_ty(models: &[Model], target: &ClassId) -> Ty {
    let Some(model) = models.iter().find(|m| m.name == *target) else { return Ty::Int };
    // A column named `id` is what `id` reads, whatever `self.primary_key` names.
    let fields = &model.attributes.fields;
    match fields.get(&Symbol::from("id")).or_else(|| fields.get(model.primary_key.as_ref()?)) {
        Some(Ty::Str) => Ty::Str,
        Some(_) => Ty::Int,
        // A key the table alone names.
        None => Ty::Untyped,
    }
}

/// `<singular>_ids` — the id list Rails generates for every has_many
/// (`room.user_ids` for `has_many :users, through: :memberships`).
///
/// Delegates to the association reader rather than composing its own
/// query: the reader already carries the whole recipe — the fk
/// condition, the polymorphic `as:` type half, a `scope:`, and for a
/// `:through` the JOIN — and a second copy of that recipe is the drift
/// this file keeps paying for.
///
/// `map { |r| r.id }`, NOT `pluck(:id)`, and the difference is a target
/// fact: the reader's TYPE is not the same everywhere. Ruby-family
/// targets hand back an `ActiveRecord::Relation` (which has `pluck`,
/// and would project one column server-side), while C# hands back a
/// `List<Comment>` — `Pluck` is not a method on it and the app fails to
/// compile. `map` is defined on both, because Relation is Enumerable,
/// and `scope_chain.rs` already synthesizes this exact records-to-ids
/// shape. The cost is loading whole records where a Relation could have
/// projected; the alternative is a body that only some targets compile.
///
/// Reader-only. Rails also generates `<singular>_ids=`, which assigns
/// the collection by id: [`through_ids_writer`] writes it for a
/// `:through` collection whose writer is synthesized, on the Ruby
/// family; anywhere else it stays a NoMethodError rather than a
/// half-writer.
fn synth_has_many_id_reader(owner: &ClassId, name: &Symbol, id_ty: Ty) -> MethodDef {
    let method_name =
        Symbol::from(format!("{}_ids", crate::naming::singularize(name.as_str())));
    // No leading underscore: Elixir reads `_name` as "deliberately
    // ignored" and warns when the body then uses it, which the elixir
    // toolchain compiles with warnings-as-errors. (`scope_chain.rs`
    // spells its own records-to-ids block `__rh_rec`; that one has not
    // reached the elixir corpus yet.)
    let rec = Symbol::from("rh_id_record");
    let id_read = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(Expr::new(
                Span::synthetic(),
                ExprNode::Var { id: crate::ident::VarId(0), name: rec.clone() },
            )),
            method: Symbol::from("id"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let body = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: None,
                    method: name.clone(),
                    args: vec![],
                    block: None,
                    parenthesized: false,
                },
            )),
            method: Symbol::from("map"),
            args: vec![],
            block: Some(Expr::new(
                Span::synthetic(),
                ExprNode::Lambda { extra_params: Vec::new(), rest_param: None,
                    params: vec![rec],
                    block_param: None,
                    block_locals: Vec::new(),
                    body: id_read,
                    block_style: crate::expr::BlockStyle::Brace,
                },
            )),
            parenthesized: false,
        },
    );
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: method_name,
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body,
        // Unlike `pluck`, whose own RBS hands back `Array[untyped]`, this
        // projection can name the element type it produces.
        signature: Some(fn_sig(vec![], Ty::Array { elem: std::sync::Arc::new(id_ty) })),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

/// Association-extension methods (`has_many :memberships do def
/// grant_to(users) … end end`) FLATTENED onto the owner as
/// `<assoc>_<method>` instance methods.
///
/// Rails mixes an anonymous module into the CollectionProxy, so these
/// live on the relation and reach the record through
/// `proxy_association.owner`. Neither half survives here: the has_many
/// reader hands back an Array, and a per-association anonymous module is
/// not something a strict target can express. But the module's whole
/// purpose is to be a method that knows one owner record — which is
/// exactly an instance method ON that record. So:
///
///   room.memberships.grant_to(users)  ->  room.memberships_grant_to(users)
///   proxy_association.owner           ->  self
///
/// This is the [[has_json]] shape — a per-owner compile-time schema
/// expanded into flat, statically-resolvable methods — and it is
/// collision-free by construction: the name carries the association, so
/// two models declaring `grant_to` on different associations cannot
/// collide the way a shared method on the TARGET model would.
///
/// Inside the body, a bare implicit-self call that names relation
/// surface (`destroy_by user: users`) meant the association's relation,
/// not the owner — re-spell it `self.<assoc>.<method>(…)` so the
/// scope-chain lowering's existing SelfRef arm seeds a Relation from the
/// foreign key. A bare call naming a SIBLING extension method
/// (`revise`'s `grant_to(granted)`) follows the flattening.
fn synth_assoc_extension_methods(
    owner: &ClassId,
    assoc: &Symbol,
    extension: &[MethodDef],
) -> Vec<MethodDef> {
    let flat_name =
        |m: &Symbol| Symbol::from(format!("{}_{}", assoc.as_str(), m.as_str()));
    let siblings: Vec<Symbol> = extension.iter().map(|m| m.name.clone()).collect();
    extension
        .iter()
        .map(|m| {
            let mut body = m.body.clone();
            rewrite_extension_body(&mut body, assoc, &siblings);
            MethodDef {
                visibility: crate::dialect::MethodVisibility::Public,
                unsupported_formals: m.unsupported_formals,
                has_anonymous_block: m.has_anonymous_block,
                name_span: crate::span::Span::synthetic(),
                name: flat_name(&m.name),
                receiver: MethodReceiver::Instance,
                params: m.params.clone(),
                body,
                signature: m.signature.clone(),
                effects: m.effects.clone(),
                enclosing_class: Some(owner.0.clone()),
                kind: AccessorKind::Method,
                is_async: m.is_async,
                mutates_self: m.mutates_self,
                block_param: m.block_param.clone(),
            }
        })
        .collect()
}

/// The three in-body respellings `synth_assoc_extension_methods`
/// documents, applied bottom-up so a rewritten receiver is not
/// re-examined.
fn rewrite_extension_body(e: &mut Expr, assoc: &Symbol, siblings: &[Symbol]) {
    crate::lower::arel::walk_subexprs_mut(e, &mut |c| {
        rewrite_extension_body(c, assoc, siblings)
    });
    let ExprNode::Send { recv, method, args, block, parenthesized } = &*e.node else { return };
    // `proxy_association.owner` -> `self`
    if method.as_str() == "owner" && args.is_empty() {
        if let Some(r) = recv {
            if matches!(&*r.node, ExprNode::Send { recv: None, method: m, .. }
                if m.as_str() == "proxy_association")
            {
                *e = Expr::new(e.span, ExprNode::SelfRef);
                return;
            }
        }
    }
    if recv.is_some() {
        return;
    }
    // Bare sibling extension call -> the flattened name.
    if siblings.contains(method) {
        *e = Expr::new(
            e.span,
            ExprNode::Send {
                recv: None,
                method: Symbol::from(format!("{}_{}", assoc.as_str(), method.as_str())),
                args: args.clone(),
                block: block.clone(),
                parenthesized: *parenthesized,
            },
        );
        return;
    }
    // Bare relation surface -> `self.<assoc>.<method>(…)`, which the
    // scope-chain lowering then seeds from the foreign key.
    // `select(:a)` and `find(id)` are the relation's. Their block forms
    // enumerate the records, which neither `Relation#select` nor
    // `Relation#find` does, so those stay out of the relation vocabulary.
    let relation_call = matches!(method.as_str(), "select" | "find") && !args.is_empty() && block.is_none();
    if extension_relation_method(method.as_str()) || relation_call {
        let assoc_read = Expr::new(
            e.span,
            ExprNode::Send {
                recv: Some(Expr::new(e.span, ExprNode::SelfRef)),
                method: assoc.clone(),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        );
        *e = Expr::new(
            e.span,
            ExprNode::Send {
                recv: Some(assoc_read),
                method: method.clone(),
                args: args.clone(),
                block: block.clone(),
                parenthesized: *parenthesized,
            },
        );
    }
}

/// Relation surface an extension body may call bare. Deliberately NOT
/// the full relation vocabulary: `transaction` and the Ruby built-ins an
/// extension body also calls bare belong to the owner, and re-rooting
/// those onto the association would be wrong. Grown from the shapes a
/// corpus extension actually writes.
fn extension_relation_method(name: &str) -> bool {
    matches!(
        name,
        "where"
            | "unscope"
            | "unscope_where"
            | "unscope_parts"
            | "order"
            | "limit"
            | "count"
            | "destroy_by"
            | "delete_by"
            | "delete_all"
            | "destroy_all"
            | "update_all"
            | "insert_all"
            | "find_by"
            | "exists?"
            | "pluck"
            | "ids"
            | "first"
            | "last"
    )
}

/// Re-root an association-scope chain onto `base`: walk the scope's
/// Send spine to its leftmost implicit-self call and substitute `base`
/// as that call's receiver. Returns `base` unchanged when the scope's
/// root isn't an implicit-self Send (a shape the graft can't express —
/// better the unscoped query than a mangled one; the gap stays visible
/// as a behavioral diff, not a corrupt emit).
fn graft_scope(scope: &Expr, base: Expr) -> Expr {
    fn reroot(e: &Expr, base: Expr) -> Option<Expr> {
        let ExprNode::Send { recv, method, args, block, parenthesized } = &*e.node else {
            return None;
        };
        let new_recv = match recv {
            None => base,
            Some(inner) => reroot(inner, base)?,
        };
        Some(Expr::new(
            e.span,
            ExprNode::Send {
                recv: Some(new_recv),
                method: method.clone(),
                args: args.clone(),
                block: block.clone(),
                parenthesized: *parenthesized,
            },
        ))
    }
    match reroot(scope, base.clone()) {
        Some(grafted) => grafted,
        None => base,
    }
}

/// has_one reader — the has_many query narrowed to one row, with the
/// same load-once cache guard has_many uses so `includes` / `preload`
/// and an assigned writer stash share one contract:
/// `def moderation; return @moderation_cache if @moderation_loaded;
/// Moderation.where(comment_id: @id).first; end`
fn synth_has_one_reader(
    owner: &ClassId,
    name: &Symbol,
    target: &ClassId,
    foreign_key: &Symbol,
    owner_key: &Symbol,
    as_interface: Option<&Symbol>,
    scope: Option<&Expr>,
    unsaved_guard: bool,
) -> MethodDef {
    let mut entries = vec![(
        lit_sym(foreign_key.clone()),
        Expr::new(Span::synthetic(), ExprNode::Ivar { name: owner_key.clone() }),
    )];
    // See `synth_has_many_reader` — `as:` adds the type-half scope.
    if let Some(intf) = as_interface {
        entries.push((
            lit_sym(Symbol::from(format!("{intf}_type"))),
            Expr::new(
                Span::synthetic(),
                ExprNode::Lit {
                    value: Literal::Str { value: owner.0.as_str().to_string() },
                },
            ),
        ));
    }
    let where_args = vec![Expr::new(
        Span::synthetic(),
        ExprNode::Hash { entries, kwargs: true },
    )];
    let query = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(class_const(target)),
            method: Symbol::from("where"),
            args: where_args,
            block: None,
            parenthesized: true,
        },
    );
    let query = guard_nil_owner_key(query, foreign_key, owner_key);
    let query = match scope {
        Some(scope_expr) => graft_scope(scope_expr, query),
        None => query,
    };
    let first = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(query),
            method: Symbol::from("first"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let guard = Expr::new(
        Span::synthetic(),
        ExprNode::If {
            cond: Expr::new(Span::synthetic(), ExprNode::Ivar { name: loaded_ivar(name) }),
            then_branch: Expr::new(
                Span::synthetic(),
                ExprNode::Return {
                    value: Expr::new(Span::synthetic(), ExprNode::Ivar { name: cache_ivar(name) }),
                },
            ),
            else_branch: nil_lit(),
        },
    );
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: name.clone(),
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body: if unsaved_guard {
            seq(vec![guard, unsaved_owner_guard(owner_key, nil_lit()), first])
        } else {
            seq(vec![guard, first])
        },
        signature: Some(fn_sig(
            vec![],
            Ty::Union {
                variants: vec![Ty::Class { id: target.clone(), args: vec![].into() }, Ty::Nil].into(),
            },
        )),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

/// `def _preload_<name>(rec); @<name>_cache = rec; @<name>_loaded = true; end`
/// — belongs_to-shaped (single record or nil), not the has_many list form.
pub(crate) fn synth_has_one_preload_setter(owner: &ClassId, name: &Symbol, target: &ClassId) -> MethodDef {
    let rec = Symbol::from("rec");
    let rec_ty = Ty::Union {
        variants: vec![Ty::Class { id: target.clone(), args: vec![].into() }, Ty::Nil].into(),
    };
    synth_assoc_cache_seed(
        owner,
        Symbol::from(format!("_preload_{}", name.as_str())),
        name,
        rec,
        rec_ty,
    )
}

/// `def <name>=(value); @<name>_cache = value; @<name>_loaded = true; end`
/// — stashes for read-back and for `autosave: true`'s after_save.
fn synth_has_one_writer(owner: &ClassId, name: &Symbol, target: &ClassId) -> MethodDef {
    let value = Symbol::from("value");
    let value_ty = Ty::Union {
        variants: vec![Ty::Class { id: target.clone(), args: vec![].into() }, Ty::Nil].into(),
    };
    synth_assoc_cache_seed(
        owner,
        Symbol::from(format!("{}=", name.as_str())),
        name,
        value,
        value_ty,
    )
}

/// Shared `@<assoc>_cache = param; @<assoc>_loaded = true` body for
/// has_one writer, has_one preload setter, and has_many preload setter.
fn synth_assoc_cache_seed(
    owner: &ClassId,
    method_name: Symbol,
    assoc: &Symbol,
    param: Symbol,
    param_ty: Ty,
) -> MethodDef {
    let body = seq(vec![
        Expr::new(
            Span::synthetic(),
            ExprNode::Assign {
                target: LValue::Ivar { name: cache_ivar(assoc) },
                value: var_ref(param.clone()),
            },
        ),
        Expr::new(
            Span::synthetic(),
            ExprNode::Assign {
                target: LValue::Ivar { name: loaded_ivar(assoc) },
                value: lit_bool(true),
            },
        ),
    ]);
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: method_name,
        receiver: MethodReceiver::Instance,
        params: vec![Param::positional(param.clone())],
        body,
        signature: Some(fn_sig(vec![(param, param_ty)], Ty::Nil)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: true,
        block_param: None,
    }
}

/// `def _autosave_<name>; if @<name>_loaded && !@<name>_cache.nil?;
/// @<name>_cache.<fk> = @id; [@<name>_cache.<as>_type = "Owner";]
/// @<name>_cache.save; end; end`
fn synth_has_one_autosave(
    owner: &ClassId,
    name: &Symbol,
    foreign_key: &Symbol,
    owner_key: &Symbol,
    as_interface: Option<&Symbol>,
    runtime_relation: super::RuntimeRelation,
) -> MethodDef {
    let cache = || Expr::new(Span::synthetic(), ExprNode::Ivar { name: cache_ivar(name) });
    let loaded = Expr::new(Span::synthetic(), ExprNode::Ivar { name: loaded_ivar(name) });
    let not_nil = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(cache()),
                    method: Symbol::from("nil?"),
                    args: vec![],
                    block: None,
                    parenthesized: false,
                },
            )),
            method: Symbol::from("!"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let cond = Expr::new(
        Span::synthetic(),
        ExprNode::BoolOp {
            op: crate::expr::BoolOpKind::And,
            surface: crate::expr::BoolOpSurface::default(),
            left: loaded,
            right: not_nil,
        },
    );
    let mut stmts = vec![Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(cache()),
            method: Symbol::from(format!("{}=", foreign_key.as_str())),
            args: vec![Expr::new(
                Span::synthetic(),
                ExprNode::Ivar { name: owner_key.clone() },
            )],
            block: None,
            parenthesized: false,
        },
    )];
    if let Some(intf) = as_interface {
        stmts.push(Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(cache()),
                method: Symbol::from(format!("{}_type=", intf.as_str())),
                args: vec![Expr::new(
                    Span::synthetic(),
                    ExprNode::Lit {
                        value: Literal::Str { value: owner.0.as_str().to_string() },
                    },
                )],
                block: None,
                parenthesized: false,
            },
        ));
    }
    stmts.push(Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(cache()),
            method: Symbol::from("save"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    ));
    let mut saved = seq(stmts);
    // Not on a strict target, whose runtime has no mark to read (its use is refused there).
    if runtime_relation == super::RuntimeRelation::Present {
        let on_child = |method: &str| {
            Expr::new(
                Span::synthetic(),
                ExprNode::Send { recv: Some(cache()), method: Symbol::from(method), args: vec![], block: None, parenthesized: false },
            )
        };
        saved = Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: on_child("marked_for_destruction?"),
                then_branch: on_child("destroy"),
                else_branch: saved,
            },
        );
    }
    let body = Expr::new(
        Span::synthetic(),
        ExprNode::If {
            cond,
            then_branch: saved,
            else_branch: nil_lit(),
        },
    );
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from(format!("_autosave_{}", name.as_str())),
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body,
        signature: Some(fn_sig(vec![], Ty::Nil)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: true,
        block_param: None,
    }
}

/// `def <name>; @<ivar>; end` — a plain read of one has_many cache ivar,
/// typed as the ivar is (see the call site for why these exist).
/// `<name>_loaded?` for a singular (belongs_to / has_one) association:
/// the flat spelling of Rails' `association(:name).loaded?`, which
/// `assoc_loaded` rewrites onto it. Reads the same `@<name>_loaded`
/// flag the reader sets; a model that defines the name itself wins.
fn push_singular_loaded_reader(
    methods: &mut Vec<MethodDef>,
    model: &Model,
    owner: &ClassId,
    name: &Symbol,
) {
    let flat = Symbol::from(format!("{}_loaded?", name.as_str()));
    if model_defines_instance_method(model, &flat)
        || methods.iter().any(|m| m.name == flat && m.receiver == MethodReceiver::Instance)
    {
        return;
    }
    methods.push(synth_cache_reader(owner, flat, loaded_ivar(name), Ty::Bool));
}

/// `def reload_<name>; @<name>_loaded = false; @__held_<name> = nil; <name>; end`.
fn synth_has_many_reload(owner: &ClassId, name: &Symbol, target: &ClassId, has_held: bool) -> MethodDef {
    let ret = Ty::Array { elem: std::sync::Arc::new(Ty::Class { id: target.clone(), args: vec![].into() }) };
    let reset = Expr::new(
        Span::synthetic(),
        ExprNode::Assign {
            target: LValue::Ivar { name: loaded_ivar(name) },
            value: lit_bool(false),
        },
    );
    let read = Expr::new(
        Span::synthetic(),
        ExprNode::Send { recv: None, method: name.clone(), args: vec![], block: None, parenthesized: false },
    );
    let mut exprs = vec![reset];
    if has_held {
        exprs.push(Expr::new(
            Span::synthetic(),
            ExprNode::Assign {
                target: LValue::Ivar { name: Symbol::from(format!("__held_{}", name.as_str())) },
                value: nil_lit(),
            },
        ));
    }
    exprs.push(read);
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from(format!("reload_{}", name.as_str())),
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body: Expr::new(Span::synthetic(), ExprNode::Seq { exprs }),
        signature: Some(super::fn_sig(vec![], ret)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: true,
        block_param: None,
    }
}

fn synth_cache_reader(owner: &ClassId, name: Symbol, ivar: Symbol, ty: Ty) -> MethodDef {
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name,
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body: Expr::new(Span::synthetic(), ExprNode::Ivar { name: ivar }),
        signature: Some(super::fn_sig(vec![], ty)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

/// Cache + loaded-flag ivar names for a has_many / has_one association.
/// Shared by synthesizers and schema `initialize` so names cannot drift.
pub(in crate::lower::model_to_library) fn cache_ivar(name: &Symbol) -> Symbol {
    Symbol::from(format!("{}_cache", name.as_str()))
}
pub(in crate::lower::model_to_library) fn loaded_ivar(name: &Symbol) -> Symbol {
    Symbol::from(format!("{}_loaded", name.as_str()))
}

/// `@<assoc>_loaded = false` assigns for every association that owns a
/// load-once flag — same kinds as [`assoc_cache_ivar_bindings`]' loaded
/// half. Adapter reload prefixes its body with these so Rails'
/// association cache clears on `reload` (campfire mentionee /
/// `association(:room).loaded?` after `create!.reload`).
pub(in crate::lower::model_to_library) fn clear_loaded_flag_assigns(
    model: &Model,
) -> Vec<Expr> {
    let mut out = Vec::new();
    for assoc in model.associations() {
        let name = match assoc {
            Association::HasMany { name, .. }
            | Association::HasOne { name, .. }
            | Association::BelongsTo {
                name,
                polymorphic: false,
                ..
            } => name,
            _ => continue,
        };
        if keeps_rows(model, name) {
            continue;
        }
        out.push(Expr::new(
            Span::synthetic(),
            ExprNode::Assign {
                target: LValue::Ivar {
                    name: loaded_ivar(name),
                },
                value: lit_bool(false),
            },
        ));
        // And what a has_many holds, built on or pushed onto it
        // (`ingest::has_many_hold`): Rails' reload resets the target, the
        // unsaved records with it.
        if matches!(assoc, Association::HasMany { .. })
            && model.methods().any(|m| m.name.as_str() == format!("__hold_{}", name.as_str()))
        {
            out.push(Expr::new(
                Span::synthetic(),
                ExprNode::Assign {
                    target: LValue::Ivar { name: Symbol::from(format!("__held_{}", name.as_str())) },
                    value: Expr::new(Span::synthetic(), ExprNode::Lit { value: crate::expr::Literal::Nil }),
                },
            ));
        }
    }
    out
}

/// Whether the list `name`, which runs `through:` a join, keeps the rows it has yet to write (`ingest::has_many_hold`).
pub(in crate::lower::model_to_library) fn keeps_rows(model: &Model, name: &Symbol) -> bool {
    model_defines_instance_method(model, &Symbol::from(format!("__let_go_{name}")))
}

/// Such a list, forgotten with its rows by a record whose row was read again; a save of the list that is running keeps them
/// to its end. Not by one whose row was not found: `reload` raises then, and Rails has dropped nothing yet.
pub(in crate::lower::model_to_library) fn forget_kept_list(model: &Model, name: &Symbol) -> Vec<Expr> {
    if !keeps_rows(model, name) {
        return Vec::new();
    }
    let mut out = set_ivars(vec![(loaded_ivar(name), lit_bool(false)), (Symbol::from(format!("__held_{name}")), nil_lit())]);
    out.push(super::with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(Expr::new(Span::synthetic(), ExprNode::SelfRef)),
                method: Symbol::from(format!("__forget_{name}_rows")),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        ),
        Ty::Nil,
    ));
    out
}

/// The same for a copy, which has no row and is in the middle of no save, whatever the record it was made from is.
pub(in crate::lower::model_to_library) fn clear_kept_list(name: &Symbol) -> Vec<Expr> {
    let nils = ["__held", "__rows", "__rowed", "__paired"].map(|kept| (Symbol::from(format!("{kept}_{name}")), nil_lit()));
    let saves = ["__rows", "__held"].map(|kept| (Symbol::from(format!("{kept}_{name}_saving")), lit_bool(false)));
    set_ivars([(loaded_ivar(name), lit_bool(false))].into_iter().chain(nils).chain(saves).collect())
}

fn set_ivars(values: Vec<(Symbol, Expr)>) -> Vec<Expr> {
    let set = |(name, value)| Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Ivar { name }, value });
    values.into_iter().map(set).collect()
}

/// Body-typer ivar bindings for a model's has_many eager-load caches
/// (issue #27): `@<assoc>_cache` is `Array<Target>`, `@<assoc>_loaded`
/// is `Bool`. The reader reads both and the constructor
/// (model_to_library::schema) initializes them to `[]` / `false`, but
/// they aren't schema columns, so the per-method typer must be seeded
/// with them explicitly or the reads stay `Var(0)` (the strict-0
/// untyped residual the lowered_real_blog_typing_residual gate counts).
///
/// Non-nilable on purpose: the constructor always initializes them, and
/// the reader's `return @<assoc>_cache` must match its `Array<Target>`
/// signature — a Nil union would reintroduce the Crystal "returning
/// (Array(Comment)|Nil)" mismatch the eager-load fan-out already closed.
/// Shares `cache_ivar`/`loaded_ivar` with the synthesizers so the names
/// can't drift.
pub(in crate::lower::model_to_library) fn assoc_cache_ivar_bindings(
    model: &Model,
) -> Vec<(Symbol, Ty)> {
    let mut out = Vec::new();
    for assoc in model.associations() {
        match assoc {
            Association::HasMany { name, target, .. } => {
                out.push((
                    cache_ivar(name),
                    Ty::Array { elem: std::sync::Arc::new(Ty::Class { id: target.clone(), args: vec![].into() }) },
                ));
                out.push((loaded_ivar(name), Ty::Bool));
            }
            Association::HasOne { name, target, .. } => {
                out.push((
                    cache_ivar(name),
                    Ty::Union {
                        variants: vec![
                            Ty::Class { id: target.clone(), args: vec![].into() },
                            Ty::Nil,
                        ].into(),
                    },
                ));
                out.push((loaded_ivar(name), Ty::Bool));
            }
            // The belongs_to reader's own load-once flag, which its
            // `<name>_loaded?` reads (`push_singular_loaded_reader`).
            Association::BelongsTo { name, polymorphic: false, .. } => {
                out.push((loaded_ivar(name), Ty::Bool));
            }
            _ => {}
        }
    }
    out
}
fn lit_bool(value: bool) -> Expr {
    let mut e = Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value } });
    e.ty = Some(Ty::Bool);
    e
}

/// `def _preload_comments(list); @comments_cache = list;
/// @comments_loaded = true; end` — the controller's eager-load
/// distribute loop calls this per parent to seed the cache. Owning the
/// ivar writes here (rather than in the controller IR) keeps the cache
/// representation encapsulated in the model lowerer; the only contract
/// the controller side depends on is the `_preload_<assoc>` method name.
fn synth_preload_setter(owner: &ClassId, name: &Symbol, target: &ClassId) -> MethodDef {
    let list = Symbol::from("list");
    let list_ty = Ty::Array { elem: std::sync::Arc::new(Ty::Class { id: target.clone(), args: vec![].into() }) };
    synth_assoc_cache_seed(
        owner,
        Symbol::from(format!("_preload_{}", name.as_str())),
        name,
        list,
        list_ty,
    )
}

/// How a `belongs_to`'s scope reaches its reader.
enum BelongsToScope<'a> {
    None,
    /// Hash `where`s only (`-> { where(active: true) }`): their entries.
    Conditions(Vec<(Expr, Expr)>),
    /// Anything else, chained after the key on the runtime Relation.
    Chain(&'a Expr),
}

/// How a `belongs_to`'s scope reaches its reader, monomorphic or
/// polymorphic. A scope of hash `where`s joins the key in `find_by`, which
/// folds to SQL on every target, when each names its own column: a
/// repeated one (`where(id: 1)` on the key, or `where(kind: "a").where(kind:
/// "b")`) would be one keyword argument, where Rails applies both. Any
/// other scope chains on the runtime Relation, which a strict target lacks:
/// there the reader finds by the key alone, the reported gap. `keys` are
/// the columns the reader finds by: one, or each polymorphic class's.
fn belongs_to_scope<'a>(
    scope: Option<&'a Expr>,
    keys: &[Symbol],
    runtime_relation: super::RuntimeRelation,
    span: Span,
    owner: &ClassId,
    name: &Symbol,
) -> BelongsToScope<'a> {
    match scope.map(|scope| (scope, hash_where_entries(scope))) {
        None => BelongsToScope::None,
        Some((_, Some(entries))) if distinct_columns(&entries, keys) => BelongsToScope::Conditions(entries),
        Some((scope, _)) if runtime_relation == super::RuntimeRelation::Present => BelongsToScope::Chain(scope),
        Some(_) => {
            let kind = crate::diagnostic::DiagnosticKind::LowerResidue {
                pass: Symbol::from("belongs_to_reader"),
                construct: Symbol::from("belongs_to"),
                reason: Symbol::from("scope"),
            };
            crate::emit::diagnostics::push(crate::diagnostic::Diagnostic {
                span,
                severity: crate::diagnostic::Diagnostic::default_severity(&kind),
                kind,
                message: format!(
                    "`belongs_to :{name}`'s scope is not applied: only hash `where`s on \
                     distinct columns fold to SQL, and this target has no runtime Relation \
                     to run the rest on, so `{owner}#{name}` finds by the key alone",
                    name = name.as_str(),
                    owner = owner.0.as_str(),
                ),
            });
            BelongsToScope::None
        }
    }
}

/// The target row a `belongs_to` reads once its key is set:
/// `Author.find_by(id: @author_id)`, with a hash scope's conditions after
/// the key (`find_by(id: @author_id, active: true)`), or any other scope
/// chained after it on the runtime Relation
/// (`Author.where(id: @author_id).unscope(where: :archived).first`), which
/// starts from the target's default scope as Rails' association scope does.
fn scoped_find(target: &ClassId, key: Expr, assoc_pk: &Symbol, scope: &BelongsToScope<'_>) -> Expr {
    let send = |recv: Expr, method: &str, args: Vec<Expr>| {
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(recv),
                method: Symbol::from(method),
                parenthesized: !args.is_empty(),
                args,
                block: None,
            },
        )
    };
    let mut entries = vec![(lit_sym(assoc_pk.clone()), key)];
    match scope {
        BelongsToScope::Chain(scope) => {
            let keyed = send(class_const(target), "where", vec![Expr::new(Span::synthetic(), ExprNode::Hash { entries, kwargs: true })]);
            send(graft_scope(scope, keyed), "first", vec![])
        }
        BelongsToScope::Conditions(conditions) => {
            entries.extend(conditions.iter().cloned());
            send(class_const(target), "find_by", vec![Expr::new(Span::synthetic(), ExprNode::Hash { entries, kwargs: true })])
        }
        BelongsToScope::None => {
            send(class_const(target), "find_by", vec![Expr::new(Span::synthetic(), ExprNode::Hash { entries, kwargs: true })])
        }
    }
}

/// The entries of a scope that is only hash `where`s with symbol keys
/// (`where(active: true).where(kind: "a")`), in order.
fn hash_where_entries(scope: &Expr) -> Option<Vec<(Expr, Expr)>> {
    let ExprNode::Send { recv, method, args, block: None, .. } = &*scope.node else { return None };
    if method.as_str() != "where" {
        return None;
    }
    let [arg] = args.as_slice() else { return None };
    let ExprNode::Hash { entries, .. } = &*arg.node else { return None };
    if entries.is_empty() || !entries.iter().all(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: crate::expr::Literal::Sym { .. } })) {
        return None;
    }
    let mut out = match recv {
        None => Vec::new(),
        Some(inner) => hash_where_entries(inner)?,
    };
    out.extend(entries.iter().cloned());
    Some(out)
}

/// No two of a hash scope's columns are the same, nor is any a key
/// `find_by` reads by (`keys`): each stays its own keyword argument.
fn distinct_columns(entries: &[(Expr, Expr)], keys: &[Symbol]) -> bool {
    let mut seen = std::collections::BTreeSet::new();
    entries.iter().all(|(k, _)| match &*k.node {
        ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => {
            !keys.contains(value) && seen.insert(value.as_str().to_string())
        }
        _ => false,
    })
}

fn synth_belongs_to_reader(
    owner: &ClassId,
    name: &Symbol,
    target: &ClassId,
    foreign_key: &Symbol,
    sentinel: Option<Expr>,
    keeps_nil: bool,
    lookup: Expr,
) -> MethodDef {
    let check = |method: &str, args| Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(Expr::new(Span::synthetic(), ExprNode::Ivar { name: foreign_key.clone() })),
            method: Symbol::from(method),
            args,
            block: None,
            parenthesized: false,
        },
    );
    let cond = match sentinel {
        None => check("nil?", vec![]),
        Some(value) if !keeps_nil => check("==", vec![value]),
        Some(value) => Expr::new(
            Span::synthetic(),
            ExprNode::BoolOp {
                op: crate::expr::BoolOpKind::Or,
                surface: crate::expr::BoolOpSurface::Symbol,
                left: check("nil?", vec![]),
                right: check("==", vec![value]),
            },
        ),
    };

    let body = Expr::new(
        Span::synthetic(),
        ExprNode::If {
            cond,
            then_branch: nil_lit(),
            else_branch: lookup,
        },
    );

    // belongs_to reader — same reasoning as has_many: body computes
    // (`Article.find_by(...)`), Method not AttributeReader.
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: name.clone(),
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body,
        signature: Some(fn_sig(
            vec![],
            Ty::Union {
                variants: vec![
                    Ty::Class { id: target.clone(), args: vec![].into() },
                    Ty::Nil,
                ].into(),
            },
        )),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
            mutates_self: false,
            block_param: None,
    }
}

fn synth_polymorphic_reader(
    owner: &ClassId,
    name: &Symbol,
    targets: &[ClassId],
    foreign_key: &Symbol,
    type_col: &Symbol,
    assoc_pk: impl Fn(&ClassId) -> Symbol,
    scope: &BelongsToScope<'_>,
) -> MethodDef {
    // def notifiable
    //   case @notifiable_type
    //   when "Comment" then Comment.find_by(id: @notifiable_id)
    //   when "Message" then Message.find_by(id: @notifiable_id)
    //   else nil
    //   end
    // end
    //
    // Rails stores the implementor's class name in the type column; the
    // target set was resolved at ingest from `types:` / inverse `as:`.
    // Each arm reads through the association's scope, as Rails builds
    // the polymorphic reader's query on the class the type column names.
    let key = Expr::new(Span::synthetic(), ExprNode::Ivar { name: foreign_key.clone() });
    let mut arms: Vec<crate::expr::Arm> = targets
        .iter()
        .map(|t| crate::expr::Arm {
            pattern: crate::expr::Pattern::Lit {
                value: Literal::Str { value: t.0.as_str().to_string() },
            },
            guard: None,
            body: scoped_find(t, key.clone(), &assoc_pk(t), scope),
        })
        .collect();
    arms.push(crate::expr::Arm {
        pattern: crate::expr::Pattern::Wildcard,
        guard: None,
        body: nil_lit(),
    });
    let body = Expr::new(
        Span::synthetic(),
        ExprNode::Case {
            scrutinee: Expr::new(Span::synthetic(), ExprNode::Ivar { name: type_col.clone() }),
            arms,
        },
    );

    let mut variants: Vec<Ty> = targets
        .iter()
        .map(|t| Ty::Class { id: t.clone(), args: vec![].into() })
        .collect();
    variants.push(Ty::Nil);
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: name.clone(),
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body,
        signature: Some(fn_sig(vec![], Ty::Union { variants: variants.into() })),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

/// `case scrutinee when Target then <arm(Target)> … end` over a polymorphic
/// belongs_to's resolved implementor set. The class-pattern `when` keeps the
/// type string a compile-time constant per arm (no `.class.name`), and an
/// STI subclass instance lands in its implementor's arm — so what the writer
/// stores and what a `where(assoc: record)` condition compares to are the
/// same value by construction. Shared by `synth_polymorphic_writer` and the
/// polymorphic condition lowering in `scope_chain`.
pub(crate) fn polymorphic_type_switch(
    scrutinee: Expr,
    targets: &[ClassId],
    arm_body: impl Fn(&ClassId) -> Expr,
    otherwise: Option<Expr>,
) -> Expr {
    let mut arms: Vec<crate::expr::Arm> = targets
        .iter()
        .map(|t| crate::expr::Arm {
            pattern: crate::expr::Pattern::Expr { expr: class_const(t) },
            guard: None,
            body: arm_body(t),
        })
        .collect();
    if let Some(body) = otherwise {
        arms.push(crate::expr::Arm { pattern: crate::expr::Pattern::Wildcard, guard: None, body });
    }
    Expr::new(Span::synthetic(), ExprNode::Case { scrutinee, arms })
}

fn synth_polymorphic_writer(
    owner: &ClassId,
    name: &Symbol,
    targets: &[ClassId],
    foreign_key: &Symbol,
    type_col: &Symbol,
    assoc_pk: impl Fn(&ClassId) -> Symbol,
    sentinel: Expr,
    keeps_nil: bool,
    key_held: bool,
) -> MethodDef {
    // def notifiable=(value)
    //   if value.nil?
    //     @notifiable_id = 0
    //     @notifiable_type = ""
    //   else
    //     @notifiable_id = value.id
    //     case value
    //     when Comment then @notifiable_type = "Comment"
    //     when Message then @notifiable_type = "Message"
    //     end
    //   end
    // end
    //
    // Both halves of the (type, id) pair, mirroring the plain writer's
    // `@fk == 0` nil sentinel. The class-pattern `when` keeps the type
    // string a compile-time constant per arm (no `.class.name`). When the
    // classes are keyed by different columns, each arm reads its own:
    // `when Ticket then @subject_id = value.code; @subject_type = "Ticket"`.
    let value = Symbol::from("value");
    let type_col = type_col.clone();
    let assign = |target_ivar: &Symbol, v: Expr| {
        Expr::new(
            Span::synthetic(),
            ExprNode::Assign {
                target: LValue::Ivar { name: target_ivar.clone() },
                value: v,
            },
        )
    };
    let lit_str = |s: &str| {
        Expr::new(
            Span::synthetic(),
            ExprNode::Lit { value: Literal::Str { value: s.to_string() } },
        )
    };

    let nil_check = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(var_ref(value.clone())),
            method: Symbol::from("nil?"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let key_read = |key: Symbol| {
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(var_ref(value.clone())),
                method: key,
                args: vec![],
                block: None,
                parenthesized: false,
            },
        )
    };
    let shared_key = targets.first().map(&assoc_pk).filter(|first| targets.iter().all(|t| assoc_pk(t) == *first));
    let assign_present = match shared_key {
        Some(key) => {
            let type_switch = polymorphic_type_switch(var_ref(value.clone()), targets, |t| {
                assign(&type_col, lit_str(t.0.as_str()))
            }, None);
            seq(vec![assign(foreign_key, key_read(key)), type_switch])
        }
        None => polymorphic_type_switch(var_ref(value.clone()), targets, |t| {
            seq(vec![assign(foreign_key, key_read(assoc_pk(t))), assign(&type_col, lit_str(t.0.as_str()))])
        }, None),
    };
    let body = Expr::new(
        Span::synthetic(),
        ExprNode::If {
            cond: nil_check,
            // Rails clears both columns to nil; the ruby family does too.
            // A key held unset for its presence check has a nilable slot
            // on every target, so nil unsets it there too.
            then_branch: if keeps_nil {
                seq(vec![assign(foreign_key, nil_lit()), assign(&type_col, nil_lit())])
            } else if key_held {
                seq(vec![assign(foreign_key, nil_lit()), assign(&type_col, lit_str(""))])
            } else {
                seq(vec![assign(foreign_key, sentinel), assign(&type_col, lit_str(""))])
            },
            else_branch: assign_present,
        },
    );

    let mut variants: Vec<Ty> = targets
        .iter()
        .map(|t| Ty::Class { id: t.clone(), args: vec![].into() })
        .collect();
    variants.push(Ty::Nil);
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from(format!("{}=", name.as_str())),
        receiver: MethodReceiver::Instance,
        params: vec![Param::positional(value.clone())],
        body,
        signature: Some(fn_sig(vec![(value, Ty::Union { variants: variants.into() })], Ty::Nil)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: true,
        block_param: None,
    }
}

/// True when the model's own body defines an instance method `name` —
/// the signal that a synthesized association accessor must yield to
/// the app's definition.
pub(crate) fn model_defines_instance_method(model: &Model, name: &Symbol) -> bool {
    use crate::dialect::ModelBodyItem;
    model.body.iter().any(|item| {
        matches!(item, ModelBodyItem::Method { method, .. }
            if method.name == *name && method.receiver == MethodReceiver::Instance)
    })
}

fn synth_belongs_to_writer(
    owner: &ClassId,
    name: &Symbol,
    target: &ClassId,
    foreign_key: &Symbol,
    assoc_pk: &Symbol,
    sentinel: Expr,
    keeps_nil: bool,
) -> MethodDef {
    // def story=(value)
    //   if value.nil?
    //     @story_id = 0
    //   else
    //     @story_id = value.id
    //   end
    // end
    //
    // Stores the foreign key. A nil value stores nil on the ruby family,
    // as Rails does (`@story_id = nil`); a strict target mirrors the
    // reader's `@fk == 0` nil sentinel, its key field being the column's
    // non-nil type.
    // No object cache: the reader re-queries by fk, which matches its
    // existing shape — assigning an UNSAVED record then reading the
    // association back is the one Rails behavior this doesn't cover.
    let value = Symbol::from("value");
    let fk_assign = |v: Expr| {
        Expr::new(
            Span::synthetic(),
            ExprNode::Assign {
                target: LValue::Ivar { name: foreign_key.clone() },
                value: v,
            },
        )
    };
    let nil_check = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(var_ref(value.clone())),
            method: Symbol::from("nil?"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let id_read = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(var_ref(value.clone())),
            method: assoc_pk.clone(),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let body = Expr::new(
        Span::synthetic(),
        ExprNode::If {
            cond: nil_check,
            then_branch: fk_assign(if keeps_nil { nil_lit() } else { sentinel }),
            else_branch: fk_assign(id_read),
        },
    );

    // Void return (Ty::Nil), matching `synth_preload_setter`: callers
    // assign for the side effect, and a void shape keeps the strict
    // targets from having to thread the assign's value out of an
    // if/else statement position.
    let value_ty = Ty::Union {
        variants: vec![Ty::Class { id: target.clone(), args: vec![].into() }, Ty::Nil].into(),
    };
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from(format!("{}=", name.as_str())),
        receiver: MethodReceiver::Instance,
        params: vec![Param::positional(value.clone())],
        body,
        signature: Some(fn_sig(vec![(value, value_ty)], Ty::Nil)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: true,
        block_param: None,
    }
}

/// `has_many :children, dependent: :destroy` lowers to a `before_destroy`
/// callback cascading `destroy` over each child. Multiple dependent
/// has_manys collapse into one `before_destroy` since Ruby allows only
/// one `def` per name — they fold into a single body in source order.
/// `def tags=(values)` — stage the target collection for a `has_many
/// :through` association and mark the join rows stale:
///
///   def tags=(values)
///     @tags_cache = values.to_a
///     @tags_loaded = true
///     @tags_stale = true
///     if self.persisted? then self._sync_tags end
///     nil
///   end
///
/// A persisted owner writes its join rows at once, as Rails does; a new
/// one keeps them staged until `after_save`. Staged-only, code that saves
/// a record and THEN assigns (`entry.save!; entry.tags = tags`) never
/// wrote a join row.
///
/// `.to_a` because the argument is as often a Relation as an Array
/// (lobsters: `self.tags = Tag.where(tag: final_tags)` in Story, and
/// the story factory's `tags { Tag.where(tag: "placeholder") }`).
/// Stored as-is, the cache WAS the Relation, so the reader's
/// `preloaded` handed it back from `to_a` and `tags.to_a.sum { }` hit
/// `Relation#sum(expr)`. Rails' writer materializes too. On an Array
/// it is the identity every strict emitter already renders.
///
/// The cache/loaded pair is the same one the reader and
/// `_preload_<name>` use, so a read-after-write returns the assigned
/// collection without touching the DB (Rails: the writer marks the
/// target loaded). `_sync_<name>` consumes the stale flag at save.
fn synth_through_collection_writer(owner: &ClassId, name: &Symbol, target: &ClassId) -> MethodDef {
    let values = Symbol::from("values");
    let values_ty = Ty::Array { elem: std::sync::Arc::new(Ty::Class { id: target.clone(), args: vec![].into() }) };
    let ivar_assign = |ivar: String, value: Expr| {
        Expr::new(
            Span::synthetic(),
            ExprNode::Assign { target: LValue::Ivar { name: Symbol::from(ivar) }, value },
        )
    };
    let bool_lit = |value: bool| {
        Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value } })
    };
    let body = seq(vec![
        ivar_assign(
            format!("{}_cache", name.as_str()),
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(var_ref(values.clone())),
                    method: Symbol::from("to_a"),
                    args: vec![],
                    block: None,
                    parenthesized: false,
                },
            ),
        ),
        ivar_assign(format!("{}_loaded", name.as_str()), bool_lit(true)),
        ivar_assign(format!("{}_stale", name.as_str()), bool_lit(true)),
        // Persisted owner → write the join rows NOW (Rails' collection
        // writer does; only a new record defers to its save). Same
        // `self.persisted?` spelling markers.rs uses, for the same reason.
        Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: Expr::new(
                    Span::synthetic(),
                    ExprNode::Send {
                        recv: Some(Expr::new(Span::synthetic(), ExprNode::SelfRef)),
                        method: Symbol::from("persisted?"),
                        args: vec![],
                        block: None,
                        parenthesized: false,
                    },
                ),
                then_branch: Expr::new(
                    Span::synthetic(),
                    ExprNode::Send {
                        recv: Some(Expr::new(Span::synthetic(), ExprNode::SelfRef)),
                        method: Symbol::from(format!("_sync_{}", name.as_str())),
                        args: vec![],
                        block: None,
                        parenthesized: false,
                    },
                ),
                else_branch: nil_lit(),
            },
        ),
        Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }),
    ]);
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from(format!("{}=", name.as_str())),
        receiver: MethodReceiver::Instance,
        params: vec![Param::positional(values.clone())],
        body,
        signature: Some(fn_sig(vec![(values, values_ty)], Ty::Nil)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: true,
        block_param: None,
    }
}

/// `def _sync_tags` — replace the join rows with the staged
/// collection, once, at save time (folded into after_save):
///
///   def _sync_tags
///     if @tags_stale
///       @tags_stale = false
///       Tagging.where(story_id: @id).each { |__row| __row.destroy }
///       @tags_cache.each do |__target|
///         __join = Tagging.new
///         __join.story_id = @id
///         __join.tag_id = __target.id
///         __join.save
///       end
///     end
///   end
///
/// Replace-all rather than a diff: unchanged pairs get fresh join
/// rows (new ids), which no corpus spec observes; Rails diffs, and
/// deletes without callbacks — `destroy` here keeps any synthesized
/// join-model cascades honest.
fn synth_through_sync(
    owner: &ClassId,
    name: &Symbol,
    join_class: &ClassId,
    owner_fk: &Symbol,
    src_fk: &Symbol,
    owner_as: Option<&Symbol>,
    source_type: Option<(&Symbol, &ClassId, &Symbol)>,
    keyless: bool,
    runtime_relation: super::RuntimeRelation,
    scoped: bool,
) -> MethodDef {
    use crate::ident::VarId;
    // Not the rows of what the association's scope leaves out: Rails replaces only what it reads.
    let scoped = scoped && runtime_relation == super::RuntimeRelation::Present;

    let stale_ivar = Symbol::from(format!("{}_stale", name.as_str()));
    let id_ivar = || Expr::new(Span::synthetic(), ExprNode::Ivar { name: Symbol::from("id") });
    // `as: :responder` on the through association: Rails scopes and
    // writes the join rows by `responder_type` too (the owner's class
    // name, as the has_many reader's own scope does).
    let owner_type = || {
        Expr::new(
            Span::synthetic(),
            ExprNode::Lit { value: Literal::Str { value: owner.0.as_str().to_string() } },
        )
    };
    let send = |recv: Expr, method: &str, args: Vec<Expr>| {
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(recv),
                method: Symbol::from(method),
                args,
                block: None,
                parenthesized: false,
            },
        )
    };

    // Tagging.where(story_id: @id).each { |__row| __row.destroy }
    let where_call = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(class_const(join_class)),
            method: Symbol::from("where"),
            args: vec![Expr::new(
                Span::synthetic(),
                ExprNode::Hash {
                    entries: {
                        let mut e = vec![(lit_sym(owner_fk.clone()), id_ivar())];
                        if let Some(intf) = owner_as {
                            e.push((
                                lit_sym(Symbol::from(format!("{intf}_type"))),
                                owner_type(),
                            ));
                        }
                        if scoped {
                            e.push((lit_sym(src_fk.clone()), var_ref(Symbol::from("__current"))));
                        }
                        // Not every join row of the owner: its rows of another source type belong to a sibling association.
                        if let Some((type_col, class, _)) = source_type {
                            e.push((lit_sym(type_col.clone()), super::lit_str(class.0.as_str().to_string())));
                        }
                        e
                    },
                    kwargs: true,
                },
            )],
            block: None,
            parenthesized: true,
        },
    );
    let row = Symbol::from("__row");
    let delete_block = Expr::new(
        Span::synthetic(),
        ExprNode::Lambda { extra_params: Vec::new(), rest_param: None,
            params: vec![row.clone()],
            block_param: None,
            block_locals: Vec::new(),
            body: send(var_ref(row), "destroy", vec![]),
            block_style: crate::expr::BlockStyle::Brace,
        },
    );
    let delete_all = if keyless {
        send(where_call, "delete_all", vec![])
    } else {
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(where_call),
                method: Symbol::from("each"),
                args: vec![],
                block: Some(delete_block),
                parenthesized: false,
            },
        )
    };

    // @tags_cache.each { |__target| __join = Join.new; __join.<owner_fk> = @id;
    //                    __join.<src_fk> = __target.id; __join.save }
    let target_var = Symbol::from("__target");
    let join_var = Symbol::from("__join");
    // A staged target not saved yet has no id for the join row: Rails' autosave saves it first.
    let save_new_target = Expr::new(
        Span::synthetic(),
        ExprNode::If {
            cond: send(var_ref(target_var.clone()), "new_record?", vec![]),
            then_branch: send(var_ref(target_var.clone()), "save", vec![]),
            else_branch: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }),
        },
    );
    let mut insert_stmts = vec![
        save_new_target,
        Expr::new(
            Span::synthetic(),
            ExprNode::Assign {
                target: LValue::Var { id: VarId(0), name: join_var.clone() },
                value: Expr::new(
                    Span::synthetic(),
                    ExprNode::Send {
                        recv: Some(class_const(join_class)),
                        method: Symbol::from("new"),
                        args: vec![],
                        block: None,
                        parenthesized: true,
                    },
                ),
            },
        ),
        send(var_ref(join_var.clone()), &format!("{}=", owner_fk.as_str()), vec![id_ivar()]),
    ];
    if let Some(intf) = owner_as {
        insert_stmts.push(send(
            var_ref(join_var.clone()),
            &format!("{intf}_type="),
            vec![owner_type()],
        ));
    }
    if let Some((type_col, class, _)) = source_type {
        insert_stmts.push(send(
            var_ref(join_var.clone()),
            &format!("{}=", type_col.as_str()),
            vec![super::lit_str(class.0.as_str().to_string())],
        ));
    }
    insert_stmts.extend([
        send(
            var_ref(join_var.clone()),
            &format!("{}=", src_fk.as_str()),
            vec![send(var_ref(target_var.clone()), source_type.map_or("id", |(_, _, pk)| pk.as_str()), vec![])],
        ),
        send(var_ref(join_var), "save", vec![]),
    ]);
    let insert_body = seq(insert_stmts);
    let insert_block = Expr::new(
        Span::synthetic(),
        ExprNode::Lambda { extra_params: Vec::new(), rest_param: None,
            params: vec![target_var],
            block_param: None,
            block_locals: Vec::new(),
            body: insert_body,
            block_style: crate::expr::BlockStyle::Do,
        },
    );
    let insert_all = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(Expr::new(
                Span::synthetic(),
                ExprNode::Ivar { name: Symbol::from(format!("{}_cache", name.as_str())) },
            )),
            method: Symbol::from("each"),
            args: vec![],
            block: Some(insert_block),
            parenthesized: false,
        },
    );

    // Ahead of the rows it replaces, which stay when a new target cannot be saved, as Rails' `replace` leaves them.
    let save_first = (runtime_relation == super::RuntimeRelation::Present).then(|| {
        let current = if scoped {
            format!("  __kept = @{name}_cache\n  __current = self.{name}.map {{ |__one| __one.id }}\n  @{name}_cache = __kept\n  @{name}_loaded = false\n")
        } else {
            String::new()
        };
        let src = format!(
            "def sync\n  @{name}_stale = false\n  @{name}_loaded = false\n{current}  @{name}_cache.each {{ |__new| __new.save! if __new.new_record? }}\n  @{name}_loaded = true\nend\n"
        );
        crate::runtime_src::parse_methods(&src).ok()?.pop().map(|m| m.body)
    }).flatten();
    let clear_stale = Expr::new(
        Span::synthetic(),
        ExprNode::Assign {
            target: LValue::Ivar { name: stale_ivar.clone() },
            value: Expr::new(
                Span::synthetic(),
                ExprNode::Lit { value: Literal::Bool { value: false } },
            ),
        },
    );
    let body = Expr::new(
        Span::synthetic(),
        ExprNode::If {
            cond: Expr::new(Span::synthetic(), ExprNode::Ivar { name: stale_ivar }),
            then_branch: seq(save_first.into_iter().chain([clear_stale, delete_all, insert_all]).collect()),
            else_branch: nil_lit(),
        },
    );
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from(format!("_sync_{}", name.as_str())),
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body,
        signature: Some(fn_sig(vec![], Ty::Nil)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: true,
        block_param: None,
    }
}

/// `dependent: :delete_all` / `:delete` / `:nullify`: one statement over
/// the rows the association names, with no callbacks, as Rails' do. The
/// rows are the reader's own query (`Target.where(fk: @key)`, the type
/// column too for `as:`, and the association's scope); `:nullify` clears
/// the key, and the type with it.
fn dependent_rows_statement(model: &Model, assoc: &Association) -> Option<Expr> {
    let (target, foreign_key, as_interface, dependent, through, scope) = match assoc {
        Association::HasMany { target, foreign_key, as_interface, dependent, through, scope, .. }
        | Association::HasOne { target, foreign_key, as_interface, dependent, through, scope, .. } => {
            (target, foreign_key, as_interface.as_ref(), dependent, through, scope.as_ref())
        }
        _ => return None,
    };
    let verb = match (assoc, dependent) {
        (Association::HasMany { .. }, Dependent::DeleteAll) | (Association::HasOne { .. }, Dependent::Delete) => "delete_all",
        (_, Dependent::Nullify) => "update_all",
        _ => return None,
    };
    // Not through the join: Rails deletes or nullifies the join rows for a `through:` association, which this one statement would not.
    if through.is_some() {
        return None;
    }
    let owner_key = assoc.owner_key();
    let mut entries = vec![(lit_sym(foreign_key.clone()), Expr::new(Span::synthetic(), ExprNode::Ivar { name: owner_key.clone() }))];
    if let Some(intf) = as_interface {
        entries.push((
            lit_sym(Symbol::from(format!("{intf}_type"))),
            Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Str { value: model.name.0.as_str().to_string() } }),
        ));
    }
    // Typed as the relation: an untyped `where` folds into its SELECT, and `delete_all` would land on the rows it answered.
    let relation = Ty::Relation { of: target.clone() };
    let mut query = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(class_const(target)),
            method: Symbol::from("where"),
            args: vec![Expr::new(Span::synthetic(), ExprNode::Hash { entries, kwargs: true })],
            block: None,
            parenthesized: true,
        },
    );
    query.ty = Some(relation.clone());
    let rows = guard_nil_owner_key(query, foreign_key, &owner_key);
    // Not the key alone: Rails' `dependent:` acts on the association's rows, so its scope narrows them as the reader's does.
    let mut rows = match scope {
        Some(scope_expr) => graft_scope(scope_expr, rows),
        None => rows,
    };
    rows.ty = Some(relation);
    let args = if verb == "update_all" {
        let mut cleared = vec![(lit_sym(foreign_key.clone()), nil_lit())];
        if let Some(intf) = as_interface {
            cleared.push((lit_sym(Symbol::from(format!("{intf}_type"))), nil_lit()));
        }
        vec![Expr::new(Span::synthetic(), ExprNode::Hash { entries: cleared, kwargs: true })]
    } else {
        Vec::new()
    };
    let mut statement = Expr::new(
        Span::synthetic(),
        ExprNode::Send { recv: Some(rows), method: Symbol::from(verb), args, block: None, parenthesized: true },
    );
    statement.ty = Some(Ty::Int);
    Some(statement)
}

/// Destroy the join rows for the targets the reader returns:
/// `name.each { |__target| Join.where(owner_fk: @id, src_fk: __target.id).each { |__row| __row.destroy } }`.
/// The source key keeps a second through association on the same sibling
/// from deleting the other's rows, and the reader carries the association scope.
fn through_join_destroy(
    owner: &ClassId,
    name: &Symbol,
    join_class: &ClassId,
    owner_fk: &Symbol,
    src_fk: &Symbol,
    owner_as: Option<&Symbol>,
    abort_on_false: bool,
) -> Expr {
    let target = Symbol::from("__target");
    let id_ivar = Expr::new(Span::synthetic(), ExprNode::Ivar { name: Symbol::from("id") });
    let target_id = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(var_ref(target.clone())),
            method: Symbol::from("id"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let mut entries = vec![
        (lit_sym(owner_fk.clone()), id_ivar),
        (lit_sym(src_fk.clone()), target_id),
    ];
    if let Some(intf) = owner_as {
        entries.push((
            lit_sym(Symbol::from(format!("{intf}_type"))),
            Expr::new(
                Span::synthetic(),
                ExprNode::Lit { value: Literal::Str { value: owner.0.as_str().to_string() } },
            ),
        ));
    }
    let where_call = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(class_const(join_class)),
            method: Symbol::from("where"),
            args: vec![Expr::new(Span::synthetic(), ExprNode::Hash { entries, kwargs: true })],
            block: None,
            parenthesized: true,
        },
    );
    let row = Symbol::from("__row");
    let row_destroy = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(var_ref(row.clone())),
            method: Symbol::from("destroy"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let row_body = if abort_on_false {
        Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: row_destroy,
                then_branch: nil_lit(),
                else_branch: Expr::new(
                    Span::synthetic(),
                    ExprNode::Send {
                        recv: None,
                        method: Symbol::from("throw"),
                        args: vec![Expr::new(
                            Span::synthetic(),
                            ExprNode::Lit {
                                value: Literal::Sym { value: Symbol::from("abort") },
                            },
                        )],
                        block: None,
                        parenthesized: true,
                    },
                ),
            },
        )
    } else {
        row_destroy
    };
    let row_block = Expr::new(
        Span::synthetic(),
        ExprNode::Lambda {
            extra_params: Vec::new(),
            rest_param: None,
            params: vec![row],
            block_param: None,
            block_locals: Vec::new(),
            body: row_body,
            block_style: crate::expr::BlockStyle::Brace,
        },
    );
    let rows = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(where_call),
            method: Symbol::from("each"),
            args: vec![],
            block: Some(row_block),
            parenthesized: false,
        },
    );
    let target_block = Expr::new(
        Span::synthetic(),
        ExprNode::Lambda {
            extra_params: Vec::new(),
            rest_param: None,
            params: vec![target],
            block_param: None,
            block_locals: Vec::new(),
            body: seq(vec![rows, nil_lit()]),
            block_style: crate::expr::BlockStyle::Brace,
        },
    );
    let cascade = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: None,
                    method: name.clone(),
                    args: vec![],
                    block: None,
                    parenthesized: false,
                },
            )),
            method: Symbol::from("each"),
            args: vec![],
            block: Some(target_block),
            parenthesized: false,
        },
    );
    seq(vec![cascade, nil_lit()])
}

pub(super) fn dependent_destroy_stmt(
    methods: &[MethodDef],
    model: &Model,
    assoc: &Association,
    span: Span,
    through_joins: &ThroughJoins,
    runtime_relation: super::RuntimeRelation,
) -> Option<Expr> {
    let has_many_non_empty = |name: &Symbol| -> Expr {
        let reader = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: None,
                method: name.clone(),
                args: Vec::new(),
                block: None,
                parenthesized: false,
            },
        );
        match runtime_relation {
            super::RuntimeRelation::Present => Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(reader),
                    method: Symbol::from("exists?"),
                    args: Vec::new(),
                    block: None,
                    parenthesized: false,
                },
            ),
            super::RuntimeRelation::Absent => Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(Expr::new(
                        Span::synthetic(),
                        ExprNode::Send {
                            recv: Some(reader),
                            method: Symbol::from("length"),
                            args: Vec::new(),
                            block: None,
                            parenthesized: false,
                        },
                    )),
                    method: Symbol::from(">"),
                    args: vec![Expr::new(
                        Span::synthetic(),
                        ExprNode::Lit { value: Literal::Int { value: 0 } },
                    )],
                    block: None,
                    parenthesized: false,
                },
            ),
        }
    };
    let restrict_exception_stmt = |name: &Symbol| -> Expr {
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: None,
                method: Symbol::from("raise"),
                args: vec![
                    Expr::new(
                        Span::synthetic(),
                        ExprNode::Const {
                            path: vec![
                                Symbol::from("ActiveRecord"),
                                Symbol::from("DeleteRestrictionError"),
                            ],
                        },
                    ),
                    Expr::new(
                        Span::synthetic(),
                        ExprNode::Lit {
                            value: Literal::Str {
                                value: format!("Cannot delete record because of dependent {}", name.as_str()),
                            },
                        },
                    ),
                ],
                block: None,
                parenthesized: true,
            },
        )
    };
    let restrict_error_stmt = |name: &Symbol, kind: &str| -> Expr {
        let human = name.as_str().replace('_', " ");
        let add_error = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: None,
                method: Symbol::from("_restrict_dependent_destroy_error"),
                args: vec![
                    Expr::new(
                        Span::synthetic(),
                        ExprNode::Lit { value: Literal::Str { value: name.as_str().to_string() } },
                    ),
                    Expr::new(
                        Span::synthetic(),
                        ExprNode::Lit { value: Literal::Str { value: kind.to_string() } },
                    ),
                    Expr::new(
                        Span::synthetic(),
                        ExprNode::Lit { value: Literal::Str { value: human } },
                    ),
                ],
                block: None,
                parenthesized: true,
            },
        );
        let abort = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: None,
                method: Symbol::from("throw"),
                args: vec![Expr::new(
                    Span::synthetic(),
                    ExprNode::Lit { value: Literal::Sym { value: Symbol::from("abort") } },
                )],
                block: None,
                parenthesized: true,
            },
        );
        seq(vec![add_error, abort])
    };

    if let Some(mut statement) = dependent_rows_statement(model, assoc) {
        statement.inherit_span(span);
        return Some(statement);
    }
    if let Association::HasMany { name, dependent, through, .. } = assoc {
        if matches!(dependent, Dependent::RestrictWithException | Dependent::RestrictWithError) {
            if matches!(dependent, Dependent::RestrictWithError)
                && matches!(runtime_relation, super::RuntimeRelation::Absent)
            {
                return None;
            }
            if through.is_some() {
                let has_reader = model_defines_instance_method(model, name)
                    || methods.iter().any(|m| {
                        m.name == *name && m.receiver == MethodReceiver::Instance
                    });
                if !has_reader {
                    return None;
                }
            }
            let then_branch = if matches!(dependent, Dependent::RestrictWithException) {
                restrict_exception_stmt(name)
            } else {
                restrict_error_stmt(name, "has_many")
            };
            let mut check = Expr::new(
                Span::synthetic(),
                ExprNode::If {
                    cond: has_many_non_empty(name),
                    then_branch,
                    else_branch: nil_lit(),
                },
            );
            check.inherit_span(span);
            return Some(check);
        }
        if matches!(dependent, Dependent::Destroy) {
            if through.is_some() {
                // A refused through association has no reader. Cascading
                // anyway would delete rows the refusal exists to avoid.
                let has_reader = model_defines_instance_method(model, name)
                    || methods.iter().any(|m| {
                        m.name == *name && m.receiver == MethodReceiver::Instance
                    });
                if has_reader {
                    if let Some(ThroughWriterJoin::Resolved(
                        join_class,
                        owner_fk,
                        src_fk,
                        thr_as,
                    )) = through_joins.get(name)
                    {
                        let mut cascade = through_join_destroy(
                            &model.name,
                            name,
                            join_class,
                            owner_fk,
                            src_fk,
                            thr_as.as_ref(),
                            matches!(runtime_relation, super::RuntimeRelation::Present),
                        );
                        cascade.inherit_span(span);
                        return Some(cascade);
                    }
                }
                return None;
            }
            // assoc_name.each { |c| c.destroy }
            // On targets with runtime abort semantics, halt parent destruction if a child refuses destroy
            // (e.g. a grandchild `dependent: :restrict_with_error` or halted `before_destroy`) so the parent
            // transaction rolls back instead of deleting the parent while the child remains.
            let destroy_call = Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(var_ref(Symbol::from("c"))),
                    method: Symbol::from("destroy"),
                    args: Vec::new(),
                    block: None,
                    parenthesized: false,
                },
            );
            let iter_body = if matches!(runtime_relation, super::RuntimeRelation::Present) {
                Expr::new(
                    Span::synthetic(),
                    ExprNode::If {
                        cond: destroy_call,
                        then_branch: nil_lit(),
                        else_branch: Expr::new(
                            Span::synthetic(),
                            ExprNode::Send {
                                recv: None,
                                method: Symbol::from("throw"),
                                args: vec![Expr::new(
                                    Span::synthetic(),
                                    ExprNode::Lit {
                                        value: Literal::Sym { value: Symbol::from("abort") },
                                    },
                                )],
                                block: None,
                                parenthesized: true,
                            },
                        ),
                    },
                )
            } else {
                destroy_call
            };
            let block = Expr::new(
                Span::synthetic(),
                ExprNode::Lambda {
                    extra_params: Vec::new(),
                    rest_param: None,
                    params: vec![Symbol::from("c")],
                    block_param: None,
                    block_locals: Vec::new(),
                    body: iter_body,
                    block_style: crate::expr::BlockStyle::Brace,
                },
            );
            let mut cascade = Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(Expr::new(
                        Span::synthetic(),
                        ExprNode::Send {
                            recv: None,
                            method: name.clone(),
                            args: Vec::new(),
                            block: None,
                            parenthesized: false,
                        },
                    )),
                    method: Symbol::from("each"),
                    args: Vec::new(),
                    block: Some(block),
                    parenthesized: false,
                },
            );
            // Each cascade attributes to its `dependent: :destroy` declaration.
            // Trail with `nil` so `each` stays in statement position rather than
            // becoming `before_destroy`'s return expression (Python has no
            // expression form for an `each` block).
            cascade.inherit_span(span);
            return Some(seq(vec![cascade, nil_lit()]));
        }
    } else if let Association::HasOne { name, dependent, .. } = assoc {
        if matches!(dependent, Dependent::RestrictWithException | Dependent::RestrictWithError) {
            if matches!(dependent, Dependent::RestrictWithError)
                && matches!(runtime_relation, super::RuntimeRelation::Absent)
            {
                return None;
            }
            let reader = Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: None,
                    method: name.clone(),
                    args: Vec::new(),
                    block: None,
                    parenthesized: false,
                },
            );
            let then_branch = if matches!(dependent, Dependent::RestrictWithException) {
                restrict_exception_stmt(name)
            } else {
                restrict_error_stmt(name, "has_one")
            };
            let mut check = Expr::new(
                Span::synthetic(),
                ExprNode::If {
                    cond: reader,
                    then_branch,
                    else_branch: nil_lit(),
                },
            );
            check.inherit_span(span);
            return Some(check);
        }
        if matches!(dependent, Dependent::Destroy) {
            let reader = Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: None,
                    method: name.clone(),
                    args: Vec::new(),
                    block: None,
                    parenthesized: false,
                },
            );
            let mut cascade = if matches!(runtime_relation, super::RuntimeRelation::Present) {
                let dep_var = Symbol::from(format!("__rh_dep_{}", name.as_str()));
                let bind = Expr::new(
                    Span::synthetic(),
                    ExprNode::Assign {
                        target: crate::expr::LValue::Var {
                            id: crate::ident::VarId(0),
                            name: dep_var.clone(),
                        },
                        value: reader,
                    },
                );
                let destroy = Expr::new(
                    Span::synthetic(),
                    ExprNode::Send {
                        recv: Some(var_ref(dep_var.clone())),
                        method: Symbol::from("destroy"),
                        args: Vec::new(),
                        block: None,
                        parenthesized: false,
                    },
                );
                let abort_call = Expr::new(
                    Span::synthetic(),
                    ExprNode::Send {
                        recv: None,
                        method: Symbol::from("throw"),
                        args: vec![Expr::new(
                            Span::synthetic(),
                            ExprNode::Lit {
                                value: Literal::Sym { value: Symbol::from("abort") },
                            },
                        )],
                        block: None,
                        parenthesized: true,
                    },
                );
                let check_destroy = Expr::new(
                    Span::synthetic(),
                    ExprNode::If {
                        cond: destroy,
                        then_branch: nil_lit(),
                        else_branch: abort_call,
                    },
                );
                Expr::new(
                    Span::synthetic(),
                    ExprNode::Seq {
                        exprs: vec![
                            bind,
                            Expr::new(
                                Span::synthetic(),
                                ExprNode::If {
                                    cond: var_ref(dep_var),
                                    then_branch: check_destroy,
                                    else_branch: nil_lit(),
                                },
                            ),
                        ],
                    },
                )
            } else {
                let destroy = Expr::new(
                    Span::synthetic(),
                    ExprNode::Send {
                        recv: Some(reader.clone()),
                        method: Symbol::from("destroy"),
                        args: Vec::new(),
                        block: None,
                        parenthesized: false,
                    },
                );
                Expr::new(
                    Span::synthetic(),
                    ExprNode::If {
                        cond: reader,
                        then_branch: destroy,
                        else_branch: nil_lit(),
                    },
                )
            };
            cascade.inherit_span(span);
            return Some(cascade);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The nil branch's assignments, as `(ivar, is_nil)`.
    fn nil_branch(method: &MethodDef) -> Vec<(String, bool)> {
        let ExprNode::If { then_branch, .. } = &*method.body.node else { panic!("{:?}", method.body) };
        let ExprNode::Seq { exprs } = &*then_branch.node else { panic!("{then_branch:?}") };
        exprs
            .iter()
            .map(|e| match &*e.node {
                ExprNode::Assign { target: LValue::Ivar { name }, value } => {
                    (name.as_str().to_string(), matches!(&*value.node, ExprNode::Lit { value: Literal::Nil }))
                }
                other => panic!("{other:?}"),
            })
            .collect()
    }

    /// A strict target's polymorphic writer stores the key's sentinel for
    /// nil, but nil for a key held unset (its slot is nilable), leaving
    /// the type column its `""`.
    #[test]
    fn a_held_polymorphic_key_is_unset_by_nil() {
        let writer = |key_held| {
            synth_polymorphic_writer(
                &ClassId(Symbol::from("Note")),
                &Symbol::from("subject"),
                &[ClassId(Symbol::from("Post"))],
                &Symbol::from("subject_id"),
                &Symbol::from("subject_type"),
                |_: &ClassId| Symbol::from("id"),
                lit_int(0),
                false,
                key_held,
            )
        };
        let s = |n: &str, nil| (n.to_string(), nil);
        assert_eq!(nil_branch(&writer(false)), vec![s("subject_id", false), s("subject_type", false)]);
        assert_eq!(nil_branch(&writer(true)), vec![s("subject_id", true), s("subject_type", false)]);
    }
}
